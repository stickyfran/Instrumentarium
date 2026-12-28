use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::models::{ExportFormat, PluginProduct};
use crate::pack::{export_vstpack_with_options, restore_vstpack_with_metadata, unix_now};
use crate::scanner::clean_stem;
use crate::tools::{atomic_write_json, cmd_no_window, effective_temp_dir, safe_remove_path};

static RUNTIME_GH_TOKEN: OnceLock<Mutex<Option<String>>> = OnceLock::new();

pub fn set_runtime_token(token: Option<String>) {
    let cleaned = token
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let slot = RUNTIME_GH_TOKEN.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = slot.lock() {
        *guard = cleaned;
    }
}

pub const VAULT_RELEASE_TAG: &str = "vstpack-vault";
pub const CATALOG_ASSET_NAME: &str = "catalog.json";
/// Conservative chunk threshold under GitHub Releases' 2 GiB per-asset limit.
pub const MAX_PART_BYTES: u64 = 1_850_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogInstallStatus {
    Available,
    UpToDate,
    UpdateAvailable,
}

/// Compares dotted/dashed version strings segment-by-segment, comparing numeric
/// segments as `u64` (so `1.10.0 > 1.2.0`) and falling back to ASCII-CI text.
pub fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let norm = |s: &str| -> Vec<String> {
        s.trim()
            .trim_start_matches(['v', 'V'])
            .split(['.', '-', '_', ' '])
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect()
    };
    let pa = norm(a);
    let pb = norm(b);
    let max_len = pa.len().max(pb.len());
    for i in 0..max_len {
        let sa = pa.get(i).map(String::as_str).unwrap_or("0");
        let sb = pb.get(i).map(String::as_str).unwrap_or("0");
        let ord = match (sa.parse::<u64>(), sb.parse::<u64>()) {
            (Ok(na), Ok(nb)) => na.cmp(&nb),
            _ => sa.to_lowercase().cmp(&sb.to_lowercase()),
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    Ordering::Equal
}

/// Determines whether a catalog entry is missing locally (`Available`),
/// installed and current (`UpToDate`), or has a newer version/timestamp on the
/// remote Source (`UpdateAvailable`).
pub fn catalog_entry_status(
    entry: &GhCatalogEntry,
    installed: &[PluginProduct],
) -> CatalogInstallStatus {
    let target_names: Vec<String> = if !entry.included_plugins.is_empty() {
        entry
            .included_plugins
            .iter()
            .map(|n| n.to_lowercase())
            .collect()
    } else {
        vec![entry.name.to_lowercase()]
    };

    let mut matched: Vec<&PluginProduct> = Vec::new();
    for tname in &target_names {
        let Some(p) = installed.iter().find(|p| p.name.to_lowercase() == *tname) else {
            return CatalogInstallStatus::Available;
        };
        matched.push(p);
    }
    if matched.is_empty() {
        return CatalogInstallStatus::Available;
    }

    if entry.updated_at > 0 {
        let min_local_ts = matched
            .iter()
            .map(|p| p.source_updated_at.unwrap_or(0).max(p.installed_at))
            .min()
            .unwrap_or(0);
        if entry.updated_at > min_local_ts {
            return CatalogInstallStatus::UpdateAvailable;
        }
    }

    if !entry.is_bundle && matched.len() == 1 {
        let rv = entry.version.trim();
        let lv = matched[0].version.trim();
        if !rv.is_empty()
            && rv != "-"
            && !lv.is_empty()
            && lv != "-"
            && compare_versions(rv, lv) == std::cmp::Ordering::Greater
        {
            return CatalogInstallStatus::UpdateAvailable;
        }
    }

    CatalogInstallStatus::UpToDate
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct GhCatalogEntry {
    pub name: String,
    #[serde(default)]
    pub vendor: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub formats: Vec<String>,
    pub asset_name: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(default)]
    pub parts: Vec<String>,
    #[serde(default)]
    pub is_bundle: bool,
    #[serde(default)]
    pub included_plugins: Vec<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct GhCatalog {
    #[serde(default = "default_vault_format")]
    pub format: String,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(default)]
    pub entries: Vec<GhCatalogEntry>,
}

fn default_vault_format() -> String {
    String::from("instrumentarium-vault-1.0")
}

impl Default for GhCatalog {
    fn default() -> Self {
        Self {
            format: default_vault_format(),
            updated_at: 0,
            entries: Vec::new(),
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct GhRepoInfo {
    #[serde(rename = "nameWithOwner")]
    pub name_with_owner: String,
    #[serde(rename = "isPrivate", default)]
    pub is_private: bool,
}

/// Normalizes GitHub repository URLs (`https://github.com/owner/repo.git`,
/// `git@github.com:owner/repo.git`, `github.com/owner/repo/`, etc.) to `owner/repo`.
pub fn normalize_repo_spec(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    for prefix in [
        "https://github.com/",
        "http://github.com/",
        "ssh://git@github.com/",
        "git@github.com:",
        "github.com/",
    ] {
        if let Some(rest) = s
            .get(..prefix.len())
            .filter(|p| p.eq_ignore_ascii_case(prefix))
            .map(|_| &s[prefix.len()..])
        {
            s = rest.to_string();
            break;
        }
    }
    let s = s.trim_matches('/').trim_end_matches(".git").trim_matches('/');
    let parts: Vec<&str> = s.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() >= 2 {
        format!("{}/{}", parts[0], parts[1])
    } else {
        s.to_string()
    }
}

fn github_token_env() -> Option<String> {
    if let Some(slot) = RUNTIME_GH_TOKEN.get() {
        if let Ok(guard) = slot.lock() {
            if let Some(tok) = guard.as_ref().filter(|s| !s.is_empty()) {
                return Some(tok.clone());
            }
        }
    }
    std::env::var("GITHUB_TOKEN")
        .or_else(|_| std::env::var("GH_TOKEN"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn run_curl_text(url: &str, accept_github: bool) -> Result<String, String> {
    let mut cmd = cmd_no_window("curl");
    cmd.args(["-fsSL", "--connect-timeout", "15", "-H", "User-Agent: Instrumentarium"]);
    if accept_github {
        cmd.args(["-H", "Accept: application/vnd.github+json"]);
    }
    if let Some(tok) = github_token_env() {
        cmd.args(["-H", &format!("Authorization: Bearer {}", tok)]);
    }
    cmd.arg(url);
    let out = cmd
        .output()
        .map_err(|e| format!("No se pudo ejecutar 'curl': {}", e))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if stderr.is_empty() {
            format!("curl falló con código {} en {}", out.status, url)
        } else {
            stderr
        })
    }
}

fn run_curl_download(url: &str, dest_path: &Path) -> Result<(), String> {
    let mut cmd = cmd_no_window("curl");
    cmd.args([
        "-fsSL",
        "--connect-timeout",
        "15",
        "--retry",
        "2",
        "-H",
        "User-Agent: Instrumentarium",
    ]);
    if let Some(tok) = github_token_env() {
        cmd.args(["-H", &format!("Authorization: Bearer {}", tok)]);
    }
    cmd.arg("-o").arg(dest_path).arg(url);
    let out = cmd
        .output()
        .map_err(|e| format!("No se pudo ejecutar 'curl': {}", e))?;
    if out.status.success() {
        Ok(())
    } else {
        let _ = fs::remove_file(dest_path);
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if stderr.is_empty() {
            format!("curl falló descargando {} ({})", url, out.status)
        } else {
            stderr
        })
    }
}

fn run_gh(args: &[&str]) -> Result<String, String> {
    let out = cmd_no_window("gh")
        .args(args)
        .output()
        .map_err(|e| format!("No se pudo ejecutar 'gh' (¿GitHub CLI instalado?): {}", e))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let msg = if !stderr.is_empty() { stderr } else { stdout };
        Err(if msg.is_empty() {
            format!("gh falló con código {}", out.status)
        } else {
            msg
        })
    }
}

/// Returns the currently authenticated GitHub login (or an error if not logged in).
pub fn gh_auth_user() -> Result<String, String> {
    let login = run_gh(&["api", "user", "--jq", ".login"])?;
    if login.is_empty() {
        Err(String::from(
            "No hay sesión activa en gh (ejecuta 'gh auth login')",
        ))
    } else {
        Ok(login)
    }
}

/// Lists repositories owned by the authenticated GitHub user.
pub fn list_user_repos() -> Result<Vec<GhRepoInfo>, String> {
    let json = run_gh(&[
        "repo",
        "list",
        "--limit",
        "100",
        "--json",
        "nameWithOwner,isPrivate",
    ])?;
    serde_json::from_str(&json).map_err(|e| format!("Error parseando repos de GitHub: {}", e))
}

/// Creates a new GitHub repository (private by default) and initializes the `vstpack-vault` release.
pub fn create_vault_repo(name: &str, private: bool, description: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(String::from(
            "El nombre del repositorio no puede estar vacío",
        ));
    }
    let visibility = if private { "--private" } else { "--public" };
    let desc = if description.trim().is_empty() {
        "Instrumentarium VSTPack Cloud Vault"
    } else {
        description.trim()
    };
    let out = run_gh(&[
        "repo",
        "create",
        name,
        visibility,
        "--description",
        desc,
        "--add-readme",
    ])?;

    let full_name = if let Some(rest) = out.strip_prefix("https://github.com/") {
        rest.trim_end_matches('/').to_string()
    } else {
        run_gh(&[
            "repo",
            "view",
            name,
            "--json",
            "nameWithOwner",
            "--jq",
            ".nameWithOwner",
        ])
        .unwrap_or_else(|_| name.to_string())
    };
    let mut last_err = None;
    for attempt in 0..3 {
        match ensure_vault_release(&full_name) {
            Ok(()) => {
                last_err = None;
                break;
            }
            Err(e) => {
                last_err = Some(e);
                if attempt < 2 {
                    std::thread::sleep(std::time::Duration::from_millis(1500));
                }
            }
        }
    }
    if let Some(e) = last_err {
        return Err(format!(
            "Repo '{}' creado, pero falló crear el release '{}': {}",
            full_name, VAULT_RELEASE_TAG, e
        ));
    }
    Ok(full_name)
}

/// Ensures the `vstpack-vault` release exists on `repo` (`owner/name`).
pub fn ensure_vault_release(repo: &str) -> Result<(), String> {
    let repo = normalize_repo_spec(repo);
    if run_gh(&["release", "view", VAULT_RELEASE_TAG, "--repo", &repo]).is_ok() {
        return Ok(());
    }
    run_gh(&[
        "release",
        "create",
        VAULT_RELEASE_TAG,
        "--repo",
        &repo,
        "--title",
        "Instrumentarium VSTPack Vault",
        "--notes",
        "Respaldos .vstpack/.vstpack.zst gestionados por Instrumentarium.",
    ])?;
    Ok(())
}

/// Builds a `GhCatalog` from raw release asset `(name, size)` pairs, grouping
/// `.partNNN` chunks into single multi-part entries.
pub fn build_catalog_from_asset_names(assets: &[(String, u64)]) -> GhCatalog {
    let mut singles: Vec<(String, u64)> = Vec::new();
    let mut multipart: BTreeMap<String, Vec<(String, u64)>> = BTreeMap::new();

    for (name, size) in assets {
        let lower = name.to_lowercase();
        if let Some(dot_part) = lower.rfind(".part") {
            let suffix = &lower[dot_part + 5..];
            if !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit()) {
                let base_name = name[..dot_part].to_string();
                let base_lower = base_name.to_lowercase();
                if base_lower.ends_with(".vstpack") || base_lower.ends_with(".vstpack.zst") {
                    multipart
                        .entry(base_name)
                        .or_default()
                        .push((name.clone(), *size));
                    continue;
                }
            }
        }
        if lower.ends_with(".vstpack") || lower.ends_with(".vstpack.zst") {
            singles.push((name.clone(), *size));
        }
    }

    let make_display = |asset_name: &str| -> String {
        let stripped = asset_name
            .strip_suffix(".vstpack.zst")
            .or_else(|| asset_name.strip_suffix(".vstpack"))
            .unwrap_or(asset_name);
        stripped.replace('_', " ")
    };

    let mut entries = Vec::new();
    for (name, size) in singles {
        entries.push(GhCatalogEntry {
            name: make_display(&name),
            vendor: String::from("-"),
            version: String::from("-"),
            formats: Vec::new(),
            asset_name: name,
            size_bytes: size,
            updated_at: 0,
            parts: Vec::new(),
            is_bundle: false,
            included_plugins: Vec::new(),
        });
    }
    for (base_name, mut parts) in multipart {
        parts.sort_by(|a, b| a.0.cmp(&b.0));
        let total_size: u64 = parts.iter().map(|(_, sz)| *sz).sum();
        let part_names: Vec<String> = parts.into_iter().map(|(n, _)| n).collect();
        entries.push(GhCatalogEntry {
            name: make_display(&base_name),
            vendor: String::from("-"),
            version: String::from("-"),
            formats: Vec::new(),
            asset_name: base_name,
            size_bytes: total_size,
            updated_at: 0,
            parts: part_names,
            is_bundle: false,
            included_plugins: Vec::new(),
        });
    }
    entries.sort_by_cached_key(|e| e.name.to_lowercase());
    GhCatalog {
        format: default_vault_format(),
        updated_at: unix_now(),
        entries,
    }
}

/// Downloads and parses `catalog.json` from the repo's vault release, falling back to
/// the public GitHub REST API via `curl` when `gh` is unavailable or unauthenticated,
/// and grouping `.vstpack`/`.vstpack.zst` (including `.partNNN`) assets if `catalog.json` is absent.
pub fn fetch_repo_catalog(repo: &str) -> Result<GhCatalog, String> {
    let repo = normalize_repo_spec(repo);
    if repo.is_empty() {
        return Err(String::from(
            "Especifica un repositorio (ej: usuario/mi-vault)",
        ));
    }
    let tmp_dir = effective_temp_dir().join(format!(
        "instr_gh_cat_{}_{}",
        std::process::id(),
        unix_now()
    ));
    let _ = fs::create_dir_all(&tmp_dir);
    let tmp_str = tmp_dir.to_string_lossy().to_string();

    // 1. Try gh CLI for catalog.json
    let dl_ok = run_gh(&[
        "release",
        "download",
        VAULT_RELEASE_TAG,
        "--repo",
        &repo,
        "-p",
        CATALOG_ASSET_NAME,
        "-D",
        &tmp_str,
        "--clobber",
    ])
    .is_ok();

    let cat_path = tmp_dir.join(CATALOG_ASSET_NAME);
    if dl_ok && cat_path.is_file() {
        let content = fs::read_to_string(&cat_path).map_err(|e| e.to_string())?;
        let _ = safe_remove_path(&tmp_dir);
        let mut cat: GhCatalog =
            serde_json::from_str(&content).map_err(|e| format!("catalog.json inválido: {}", e))?;
        cat.entries.sort_by_cached_key(|e| e.name.to_lowercase());
        return Ok(cat);
    }
    let _ = safe_remove_path(&tmp_dir);

    #[derive(Deserialize)]
    struct ReleaseAssets {
        #[serde(default)]
        assets: Vec<AssetItem>,
    }
    #[derive(Deserialize)]
    struct AssetItem {
        name: String,
        #[serde(default)]
        size: u64,
        #[serde(default)]
        browser_download_url: String,
    }

    // 2. Try gh release view assets
    if let Ok(json) = run_gh(&[
        "release",
        "view",
        VAULT_RELEASE_TAG,
        "--repo",
        &repo,
        "--json",
        "assets",
    ]) {
        if let Ok(parsed) = serde_json::from_str::<ReleaseAssets>(&json) {
            let pairs: Vec<(String, u64)> =
                parsed.assets.into_iter().map(|a| (a.name, a.size)).collect();
            return Ok(build_catalog_from_asset_names(&pairs));
        }
    }

    // 3. Fallback to GitHub REST API via curl (works for public repos without `gh` CLI)
    let api_url = format!(
        "https://api.github.com/repos/{}/releases/tags/{}",
        repo, VAULT_RELEASE_TAG
    );
    let json = run_curl_text(&api_url, true)?;
    let parsed: ReleaseAssets = serde_json::from_str(&json)
        .map_err(|e| format!("Respuesta de GitHub API inválida: {}", e))?;

    if let Some(cat_asset) = parsed
        .assets
        .iter()
        .find(|a| a.name == CATALOG_ASSET_NAME && !a.browser_download_url.is_empty())
    {
        if let Ok(content) = run_curl_text(&cat_asset.browser_download_url, false) {
            if let Ok(mut cat) = serde_json::from_str::<GhCatalog>(&content) {
                cat.entries.sort_by_cached_key(|e| e.name.to_lowercase());
                return Ok(cat);
            }
        }
    }

    let pairs: Vec<(String, u64)> =
        parsed.assets.into_iter().map(|a| (a.name, a.size)).collect();
    Ok(build_catalog_from_asset_names(&pairs))
}

/// Splits `path` into `<filename>.part001`, `.part002`, ... when larger than `max_part_bytes`.
/// Uses streaming I/O (1 MiB buffer) and removes the unsplit source file to free temp disk space.
pub fn split_file_if_needed(path: &Path, max_part_bytes: u64) -> Result<Vec<PathBuf>, String> {
    let total_size = fs::metadata(path).map_err(|e| e.to_string())?.len();
    if max_part_bytes == 0 || total_size <= max_part_bytes {
        return Ok(vec![path.to_path_buf()]);
    }
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let base_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| String::from("Nombre de archivo inválido para dividir"))?;

    let mut src = BufReader::new(File::open(path).map_err(|e| e.to_string())?);
    let mut buf = vec![0u8; 1024 * 1024];
    let mut parts = Vec::new();
    let mut part_idx = 1usize;
    let mut remaining = total_size;

    while remaining > 0 {
        let part_path = parent.join(format!("{}.part{:03}", base_name, part_idx));
        let mut dst = BufWriter::new(File::create(&part_path).map_err(|e| e.to_string())?);
        let mut written_this_part: u64 = 0;
        while written_this_part < max_part_bytes && remaining > 0 {
            let want = buf
                .len()
                .min((max_part_bytes - written_this_part) as usize)
                .min(remaining as usize);
            let n = src.read(&mut buf[..want]).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            dst.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            written_this_part += n as u64;
            remaining -= n as u64;
        }
        dst.flush().map_err(|e| e.to_string())?;
        parts.push(part_path);
        part_idx += 1;
    }
    drop(src);
    let _ = fs::remove_file(path);
    Ok(parts)
}

/// Concatenates ordered `.partNNN` files into `out_path` using streaming I/O.
/// When `delete_each` is true, each part is removed right after being copied to reduce peak disk usage.
pub fn reassemble_parts_and_cleanup(
    parts: &[PathBuf],
    out_path: &Path,
    delete_each: bool,
) -> Result<(), String> {
    let mut dst = BufWriter::new(File::create(out_path).map_err(|e| e.to_string())?);
    for p in parts {
        {
            let mut src = BufReader::new(File::open(p).map_err(|e| e.to_string())?);
            std::io::copy(&mut src, &mut dst).map_err(|e| e.to_string())?;
        }
        if delete_each {
            let _ = fs::remove_file(p);
        }
    }
    dst.flush().map_err(|e| e.to_string())?;
    Ok(())
}

/// Concatenates ordered `.partNNN` files into `out_path` using streaming I/O.
#[allow(dead_code)]
pub fn reassemble_parts(parts: &[PathBuf], out_path: &Path) -> Result<(), String> {
    reassemble_parts_and_cleanup(parts, out_path, false)
}

fn download_release_asset(repo: &str, asset_name: &str, dest_dir: &Path) -> Result<PathBuf, String> {
    let dest_str = dest_dir.to_string_lossy().to_string();
    let dest_path = dest_dir.join(asset_name);
    let url = format!(
        "https://github.com/{}/releases/download/{}/{}",
        repo, VAULT_RELEASE_TAG, asset_name
    );

    let mut last_err = String::new();
    for attempt in 0..3 {
        if attempt > 0 {
            let wait_secs = 1u64 << (attempt - 1);
            std::thread::sleep(std::time::Duration::from_secs(wait_secs));
        }
        if run_gh(&[
            "release",
            "download",
            VAULT_RELEASE_TAG,
            "--repo",
            repo,
            "-p",
            asset_name,
            "-D",
            &dest_str,
            "--clobber",
        ])
        .is_ok()
            && dest_path.is_file()
        {
            return Ok(dest_path);
        }
        match run_curl_download(&url, &dest_path) {
            Ok(()) if dest_path.is_file() => return Ok(dest_path),
            Ok(()) => last_err = format!("Descarga vacía para {}", asset_name),
            Err(e) => last_err = e,
        }
    }
    Err(if last_err.is_empty() {
        format!("No se pudo descargar {}", asset_name)
    } else {
        last_err
    })
}

fn upload_release_asset_with_retry(repo: &str, file_path: &Path) -> Result<(), String> {
    let file_str = file_path.to_string_lossy().to_string();
    let mut last_err = String::new();
    for attempt in 0..3 {
        if attempt > 0 {
            let wait_secs = if attempt == 1 { 2 } else { 5 };
            std::thread::sleep(std::time::Duration::from_secs(wait_secs));
        }
        match run_gh(&[
            "release",
            "upload",
            VAULT_RELEASE_TAG,
            &file_str,
            "--repo",
            repo,
            "--clobber",
        ]) {
            Ok(_) => return Ok(()),
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

fn upload_catalog(repo: &str, tmp_dir: &Path, catalog: &mut GhCatalog) -> Result<(), String> {
    catalog.updated_at = unix_now();
    catalog.entries.sort_by_cached_key(|e| e.name.to_lowercase());
    let cat_path = tmp_dir.join(CATALOG_ASSET_NAME);
    atomic_write_json(&cat_path, catalog).map_err(|e| e.to_string())?;
    upload_release_asset_with_retry(repo, &cat_path)
}

struct UploadUnit {
    display_name: String,
    vendor: String,
    version: String,
    formats: Vec<String>,
    products: Vec<PluginProduct>,
    is_bundle: bool,
}

/// Exports and uploads the selected products (partial or full backup) to a GitHub repo's
/// `vstpack-vault` release, optionally grouping bundles/suites and auto-splitting archives
/// larger than `MAX_PART_BYTES`.
pub fn upload_products_to_repo<F: Fn(f32, &str)>(
    wine_prefix: &Path,
    repo: &str,
    products: &[PluginProduct],
    format: ExportFormat,
    group_bundles: bool,
    cancel: &AtomicBool,
    on_progress: F,
) -> Result<usize, String> {
    if products.is_empty() {
        return Err(String::from("No hay productos seleccionados para subir"));
    }
    let repo_norm = normalize_repo_spec(repo);
    let repo = repo_norm.as_str();
    on_progress(
        0.02,
        &format!("Preparando release '{}' en {}...", VAULT_RELEASE_TAG, repo),
    );
    ensure_vault_release(repo)?;

    let mut catalog = fetch_repo_catalog(repo).unwrap_or_default();
    let tmp_dir = effective_temp_dir().join(format!(
        "instr_gh_up_{}_{}",
        std::process::id(),
        unix_now()
    ));
    fs::create_dir_all(&tmp_dir).map_err(|e| e.to_string())?;

    let ext = match format {
        ExportFormat::Zstd3 | ExportFormat::Zstd10 | ExportFormat::Zstd19 => "vstpack.zst",
        ExportFormat::Zip | ExportFormat::Store => "vstpack",
    };

    // Build upload units (grouping selected modules from the same bundle when enabled)
    let mut units: Vec<UploadUnit> = Vec::new();
    if group_bundles {
        let mut by_bundle: BTreeMap<String, Vec<PluginProduct>> = BTreeMap::new();
        let mut standalone: Vec<PluginProduct> = Vec::new();
        for p in products {
            if let Some(bname) = &p.bundle_name {
                by_bundle.entry(bname.clone()).or_default().push(p.clone());
            } else {
                standalone.push(p.clone());
            }
        }
        for (bname, group) in by_bundle {
            if group.len() >= 2 {
                let mut fmts = BTreeSet::new();
                for g in &group {
                    for f in &g.formats {
                        fmts.insert(f.clone());
                    }
                }
                let vendor = group[0].vendor.clone();
                units.push(UploadUnit {
                    display_name: format!("{} (Bundle)", bname),
                    vendor,
                    version: format!("{} plugins", group.len()),
                    formats: fmts.into_iter().collect(),
                    products: group,
                    is_bundle: true,
                });
            } else {
                standalone.extend(group);
            }
        }
        for p in standalone {
            units.push(UploadUnit {
                display_name: p.name.clone(),
                vendor: p.vendor.clone(),
                version: p.version.clone(),
                formats: p.formats.iter().cloned().collect(),
                products: vec![p],
                is_bundle: false,
            });
        }
    } else {
        for p in products {
            units.push(UploadUnit {
                display_name: p.name.clone(),
                vendor: p.vendor.clone(),
                version: p.version.clone(),
                formats: p.formats.iter().cloned().collect(),
                products: vec![p.clone()],
                is_bundle: false,
            });
        }
    }

    let total = units.len() as f32;
    let mut uploaded = 0usize;
    let mut failed: Vec<(String, String)> = Vec::new();

    let result: Result<usize, String> = (|| {
        'outer: for (idx, unit) in units.iter().enumerate() {
            if cancel.load(Ordering::SeqCst) {
                on_progress(
                    idx as f32 / total,
                    "Subida a GitHub cancelada por el usuario.",
                );
                break;
            }
            let stem = clean_stem(&unit.display_name);
            let asset_name = format!("{}.{}", stem, ext);
            let local_path = tmp_dir.join(&asset_name);

            on_progress(
                (idx as f32 + 0.15) / total,
                &format!(
                    "[{}/{}] Empaquetando {} ({} plugin/s)...",
                    idx + 1,
                    units.len(),
                    unit.display_name,
                    unit.products.len()
                ),
            );
            if let Err(e) = export_vstpack_with_options(
                wine_prefix,
                &unit.products,
                &local_path,
                format.clone(),
            ) {
                let _ = fs::remove_file(&local_path);
                on_progress(
                    (idx + 1) as f32 / total,
                    &format!("✗ Error empaquetando {}: {}", unit.display_name, e),
                );
                failed.push((unit.display_name.clone(), e));
                continue;
            }
            let total_file_size = fs::metadata(&local_path).map(|m| m.len()).unwrap_or(0);

            let parts = match split_file_if_needed(&local_path, MAX_PART_BYTES) {
                Ok(p) => p,
                Err(e) => {
                    let _ = fs::remove_file(&local_path);
                    on_progress(
                        (idx + 1) as f32 / total,
                        &format!("✗ Error dividiendo {}: {}", unit.display_name, e),
                    );
                    failed.push((unit.display_name.clone(), e));
                    continue;
                }
            };
            let is_multipart = parts.len() > 1;
            let part_names: Vec<String> = if is_multipart {
                on_progress(
                    (idx as f32 + 0.4) / total,
                    &format!(
                        "Archivo grande ({:.2} GB): dividido en {} partes para GitHub Releases.",
                        total_file_size as f64 / (1024.0 * 1024.0 * 1024.0),
                        parts.len()
                    ),
                );
                parts
                    .iter()
                    .filter_map(|p| p.file_name().and_then(|s| s.to_str()).map(String::from))
                    .collect()
            } else {
                Vec::new()
            };

            let mut cancelled_mid_unit = false;
            let mut unit_err: Option<String> = None;
            for (pi, part_path) in parts.iter().enumerate() {
                if cancel.load(Ordering::SeqCst) {
                    cancelled_mid_unit = true;
                    break;
                }
                let p_name = part_path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(&asset_name);
                let p_size = fs::metadata(part_path).map(|m| m.len()).unwrap_or(0);
                on_progress(
                    (idx as f32 + 0.5 + 0.4 * ((pi + 1) as f32 / parts.len() as f32)) / total,
                    &format!(
                        "[{}/{}] Subiendo {} ({:.1} MB) a {}...",
                        idx + 1,
                        units.len(),
                        p_name,
                        p_size as f64 / (1024.0 * 1024.0),
                        repo
                    ),
                );
                if let Err(e) = upload_release_asset_with_retry(repo, part_path) {
                    unit_err = Some(e);
                    break;
                }
                let _ = fs::remove_file(part_path);
            }

            if cancelled_mid_unit {
                for pp in &parts {
                    let _ = fs::remove_file(pp);
                }
                on_progress(
                    idx as f32 / total,
                    &format!(
                        "Subida cancelada durante {}. No se actualizó el catálogo para esta entrada.",
                        unit.display_name
                    ),
                );
                break 'outer;
            }
            if let Some(e) = unit_err {
                for pp in &parts {
                    let _ = fs::remove_file(pp);
                }
                on_progress(
                    (idx + 1) as f32 / total,
                    &format!("✗ Error subiendo {}: {}", unit.display_name, e),
                );
                failed.push((unit.display_name.clone(), e));
                continue;
            }

            let included_plugins: Vec<String> =
                unit.products.iter().map(|p| p.name.clone()).collect();
            let new_assets: HashSet<String> = if part_names.is_empty() {
                std::iter::once(asset_name.clone()).collect()
            } else {
                part_names.iter().cloned().collect()
            };
            let entry = GhCatalogEntry {
                name: unit.display_name.clone(),
                vendor: unit.vendor.clone(),
                version: unit.version.clone(),
                formats: unit.formats.clone(),
                asset_name: asset_name.clone(),
                size_bytes: total_file_size,
                updated_at: unix_now(),
                parts: part_names,
                is_bundle: unit.is_bundle,
                included_plugins,
            };
            let mut stale_assets: Vec<String> = Vec::new();
            if let Some(existing) = catalog
                .entries
                .iter_mut()
                .find(|e| e.name.eq_ignore_ascii_case(&unit.display_name) || e.asset_name == asset_name)
            {
                if existing.parts.is_empty() {
                    if !new_assets.contains(&existing.asset_name) {
                        stale_assets.push(existing.asset_name.clone());
                    }
                } else {
                    for old_part in &existing.parts {
                        if !new_assets.contains(old_part) {
                            stale_assets.push(old_part.clone());
                        }
                    }
                }
                *existing = entry;
            } else {
                catalog.entries.push(entry);
            }
            // Best-effort cleanup of stale remote assets (e.g. chunk count changed).
            for stale in stale_assets {
                let _ = run_gh(&[
                    "release",
                    "delete-asset",
                    VAULT_RELEASE_TAG,
                    &stale,
                    "--repo",
                    repo,
                    "--yes",
                ]);
            }
            uploaded += 1;
            // Persist catalog incrementally so progress is not lost if a later upload fails.
            if let Err(e) = upload_catalog(repo, &tmp_dir, &mut catalog) {
                on_progress(
                    (idx + 1) as f32 / total,
                    &format!("Aviso: no se pudo actualizar catalog.json tras {}: {}", unit.display_name, e),
                );
            }
            on_progress(
                (idx + 1) as f32 / total,
                &format!("✓ Subido: {}", unit.display_name),
            );
        }

        if !failed.is_empty() {
            let names: Vec<&str> = failed.iter().map(|(n, _)| n.as_str()).collect();
            on_progress(
                1.0,
                &format!(
                    "Aviso: {} paquete(s) fallaron al subir: {}",
                    failed.len(),
                    names.join(", ")
                ),
            );
        }
        if uploaded == 0 && !failed.is_empty() {
            return Err(format!(
                "Todos los paquetes fallaron ({}): {}",
                failed.len(),
                failed[0].1
            ));
        }
        Ok(uploaded)
    })();

    let _ = safe_remove_path(&tmp_dir);
    result
}

/// Downloads selected entries (reassembling multi-part assets automatically) from a GitHub repo's
/// vault release and optionally installs them into `wine_prefix`, recording `source_repo`.
pub fn download_and_install_from_repo<F: Fn(f32, &str)>(
    wine_prefix: &Path,
    repo: &str,
    entries: &[GhCatalogEntry],
    install_after: bool,
    keep_dir: Option<&Path>,
    cancel: &AtomicBool,
    on_progress: F,
) -> Result<usize, String> {
    if entries.is_empty() {
        return Err(String::from(
            "No hay plugins seleccionados para descargar",
        ));
    }
    let repo_norm = normalize_repo_spec(repo);
    let repo = repo_norm.as_str();
    let tmp_dir: Option<PathBuf> = if keep_dir.is_none() {
        let d = effective_temp_dir().join(format!(
            "instr_gh_dl_{}_{}",
            std::process::id(),
            unix_now()
        ));
        fs::create_dir_all(&d).map_err(|e| e.to_string())?;
        Some(d)
    } else {
        if let Some(kd) = keep_dir {
            fs::create_dir_all(kd).map_err(|e| e.to_string())?;
        }
        None
    };
    let dest_dir = keep_dir.unwrap_or_else(|| tmp_dir.as_deref().unwrap());

    let total = entries.len() as f32;
    let mut processed = 0usize;
    let mut failed: Vec<(String, String)> = Vec::new();

    let result: Result<usize, String> = (|| {
        'outer: for (idx, entry) in entries.iter().enumerate() {
            if cancel.load(Ordering::SeqCst) {
                on_progress(
                    idx as f32 / total,
                    "Descarga desde GitHub cancelada por el usuario.",
                );
                break;
            }
            let pack_path = dest_dir.join(&entry.asset_name);

            if entry.parts.is_empty() {
                on_progress(
                    (idx as f32 + 0.2) / total,
                    &format!(
                        "[{}/{}] Descargando {} desde {}...",
                        idx + 1,
                        entries.len(),
                        entry.asset_name,
                        repo
                    ),
                );
                if let Err(e) = download_release_asset(repo, &entry.asset_name, dest_dir) {
                    on_progress(
                        (idx + 1) as f32 / total,
                        &format!("✗ Error descargando {}: {}", entry.name, e),
                    );
                    failed.push((entry.name.clone(), e));
                    continue;
                }
            } else {
                let mut part_paths = Vec::with_capacity(entry.parts.len());
                let mut cancelled_parts = false;
                let mut part_err: Option<String> = None;
                for (pi, part_name) in entry.parts.iter().enumerate() {
                    if cancel.load(Ordering::SeqCst) {
                        cancelled_parts = true;
                        break;
                    }
                    on_progress(
                        (idx as f32 + 0.1 + 0.5 * ((pi + 1) as f32 / entry.parts.len() as f32))
                            / total,
                        &format!(
                            "[{}/{}] Descargando parte {}/{} ({})...",
                            idx + 1,
                            entries.len(),
                            pi + 1,
                            entry.parts.len(),
                            part_name
                        ),
                    );
                    match download_release_asset(repo, part_name, dest_dir) {
                        Ok(pp) => part_paths.push(pp),
                        Err(e) => {
                            part_err = Some(e);
                            break;
                        }
                    }
                }
                if cancelled_parts {
                    for pp in part_paths {
                        let _ = fs::remove_file(pp);
                    }
                    on_progress(
                        idx as f32 / total,
                        "Descarga multipart cancelada por el usuario.",
                    );
                    break 'outer;
                }
                if let Some(e) = part_err {
                    for pp in part_paths {
                        let _ = fs::remove_file(pp);
                    }
                    on_progress(
                        (idx + 1) as f32 / total,
                        &format!("✗ Error descargando partes de {}: {}", entry.name, e),
                    );
                    failed.push((entry.name.clone(), e));
                    continue;
                }
                on_progress(
                    (idx as f32 + 0.65) / total,
                    &format!("Reensamblando {} partes de {}...", part_paths.len(), entry.name),
                );
                if let Err(e) = reassemble_parts_and_cleanup(&part_paths, &pack_path, true) {
                    for pp in &part_paths {
                        let _ = fs::remove_file(pp);
                    }
                    let _ = fs::remove_file(&pack_path);
                    on_progress(
                        (idx + 1) as f32 / total,
                        &format!("✗ Error reensamblando {}: {}", entry.name, e),
                    );
                    failed.push((entry.name.clone(), e));
                    continue;
                }
            }

            if install_after {
                on_progress(
                    (idx as f32 + 0.8) / total,
                    &format!(
                        "[{}/{}] Instalando {}...",
                        idx + 1,
                        entries.len(),
                        entry.name
                    ),
                );
                let src_ts = (entry.updated_at > 0).then_some(entry.updated_at);
                let install_res =
                    restore_vstpack_with_metadata(&pack_path, wine_prefix, Some(repo), src_ts);
                if keep_dir.is_none() {
                    let _ = fs::remove_file(&pack_path);
                }
                if let Err(e) = install_res {
                    on_progress(
                        (idx + 1) as f32 / total,
                        &format!("✗ Error instalando {}: {}", entry.name, e),
                    );
                    failed.push((entry.name.clone(), e));
                    continue;
                }
            }
            processed += 1;
            on_progress(
                (idx + 1) as f32 / total,
                &format!(
                    "✓ {}: {}",
                    if install_after {
                        "Instalado"
                    } else {
                        "Descargado"
                    },
                    entry.name
                ),
            );
        }
        if !failed.is_empty() {
            let names: Vec<&str> = failed.iter().map(|(n, _)| n.as_str()).collect();
            on_progress(
                1.0,
                &format!(
                    "Aviso: {} paquete(s) fallaron: {}",
                    failed.len(),
                    names.join(", ")
                ),
            );
        }
        if processed == 0 && !failed.is_empty() {
            return Err(format!(
                "Todos los paquetes fallaron ({}): {}",
                failed.len(),
                failed[0].1
            ));
        }
        Ok(processed)
    })();

    if let Some(td) = tmp_dir {
        let _ = safe_remove_path(&td);
    }
    result
}
