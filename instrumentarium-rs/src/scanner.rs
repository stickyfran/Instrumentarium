use pelite::pe32::{Pe as Pe32, PeFile as PeFile32};
use pelite::pe64::{Pe as Pe64, PeFile as PeFile64};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use walkdir::WalkDir;

use crate::models::{AppConfig, PluginProduct, Receipt, ReceiptEntry};
use crate::tools::{atomic_write_json, get_drive_c_path, wine_bin};

pub struct PeMeta {
    pub vendor: String,
    pub product: String,
    pub version: String,
}

pub fn detect_wine_prefix() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        return get_drive_c_path(Path::new(""));
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Ok(p) = std::env::var("ABLETON_WINEPREFIX") {
            if !p.trim().is_empty() {
                return PathBuf::from(p);
            }
        }
        if let Ok(p) = std::env::var("WINEPREFIX") {
            if !p.trim().is_empty() {
                return PathBuf::from(p);
            }
        }
        let home = std::env::var("HOME").unwrap_or_else(|_| String::from("."));
        PathBuf::from(home).join(".wine-ableton")
    }
}

pub fn discover_wine_prefixes(current: &Path) -> Vec<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        return vec![current.to_path_buf()];
    }
    #[cfg(not(target_os = "windows"))]
    {
        let mut prefixes = Vec::new();
        prefixes.push(current.to_path_buf());
        if let Ok(home) = std::env::var("HOME") {
            if let Ok(entries) = fs::read_dir(home) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p.is_dir() {
                        if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                            if name.starts_with(".wine") && p != current {
                                prefixes.push(p);
                            }
                        }
                    }
                }
            }
        }
        prefixes
    }
}

pub fn detect_wine_runtime() -> String {
    if cfg!(target_os = "windows") {
        return String::from("Windows Nativo");
    }
    if let Ok(out) = Command::new(wine_bin()).arg("--version").output() {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                return s;
            }
        }
    }
    String::from("No detectado")
}

pub fn dir_size(path: &Path) -> u64 {
    if path.is_file() {
        return fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    }
    WalkDir::new(path)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum()
}

pub fn format_size(bytes: u64) -> String {
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const KB: f64 = 1024.0;
    if bytes as f64 >= GB {
        format!("{:.2} GB", bytes as f64 / GB)
    } else if bytes as f64 >= MB {
        format!("{:.1} MB", bytes as f64 / MB)
    } else if bytes as f64 >= KB {
        format!("{:.0} KB", bytes as f64 / KB)
    } else {
        format!("{} B", bytes)
    }
}

fn find_pe_binary(path: &Path) -> Option<PathBuf> {
    if path.is_file() {
        return Some(path.to_path_buf());
    }
    for entry in WalkDir::new(path).into_iter().filter_map(|e| e.ok()) {
        let p = entry.path();
        if p.is_file() {
            if let Some(ext) = p.extension().and_then(|s| s.to_str()) {
                if ext.eq_ignore_ascii_case("vst3")
                    || ext.eq_ignore_ascii_case("dll")
                    || ext.eq_ignore_ascii_case("clap")
                {
                    return Some(p.to_path_buf());
                }
            }
        }
    }
    None
}

pub fn read_pe_metadata(path: &Path) -> PeMeta {
    let fallback_name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Unknown")
        .to_string();
    let mut meta = PeMeta {
        vendor: String::from("Desconocido"),
        product: fallback_name,
        version: String::from("-"),
    };

    let Some(bin_path) = find_pe_binary(path) else {
        return meta;
    };
    let Ok(map) = pelite::FileMap::open(&bin_path) else {
        return meta;
    };

    let extract_from_ver = |ver: pelite::resources::version_info::VersionInfo<'_>, meta: &mut PeMeta| {
        for lang in ver.translation() {
            ver.strings(*lang, |k, v| {
                let val = v.trim();
                if val.is_empty() {
                    return;
                }
                match k {
                    "CompanyName" if meta.vendor == "Desconocido" => meta.vendor = val.to_string(),
                    "ProductName" => meta.product = val.to_string(),
                    "FileVersion" | "ProductVersion" if meta.version == "-" => {
                        meta.version = val.to_string()
                    }
                    _ => {}
                }
            });
        }
    };

    if let Ok(pe) = PeFile64::from_bytes(map.as_ref()) {
        if let Ok(res) = pe.resources() {
            if let Ok(ver) = res.version_info() {
                extract_from_ver(ver, &mut meta);
            }
        }
    } else if let Ok(pe) = PeFile32::from_bytes(map.as_ref()) {
        if let Ok(res) = pe.resources() {
            if let Ok(ver) = res.version_info() {
                extract_from_ver(ver, &mut meta);
            }
        }
    }
    meta
}

pub fn is_vst2_plugin_dll(path: &Path) -> bool {
    let fname = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_lowercase();
    const DENY_PREFIXES: &[&str] = &[
        "sqlite", "vcruntime", "msvcp", "msvcr", "ucrtbase", "api-ms-",
        "qt5", "qt6", "libcurl", "libssl", "libcrypto", "zlib", "avcodec",
        "avformat", "avutil", "swresample", "d3d", "dxgi", "dxcompiler",
        "icu", "webview2", "unins",
    ];
    if DENY_PREFIXES.iter().any(|p| fname.starts_with(p)) {
        return false;
    }
    let Ok(map) = pelite::FileMap::open(path) else {
        return false;
    };
    if let Ok(pe) = PeFile64::from_bytes(map.as_ref()) {
        if let Ok(exp) = pe.exports() {
            if let Ok(by) = exp.by() {
                return by.name("VSTPluginMain").is_ok()
                    || by.name("main").is_ok()
                    || by.name("MAIN").is_ok();
            }
        }
        return false;
    }
    if let Ok(pe) = PeFile32::from_bytes(map.as_ref()) {
        if let Ok(exp) = pe.exports() {
            if let Ok(by) = exp.by() {
                return by.name("VSTPluginMain").is_ok()
                    || by.name("main").is_ok()
                    || by.name("MAIN").is_ok();
            }
        }
        return false;
    }
    false
}

pub fn clean_stem(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
        .collect::<String>()
        .to_lowercase()
}

pub fn load_all_receipts(wine_prefix: &Path) -> Vec<ReceiptEntry> {
    let tracker_dir = crate::tools::tracker_dir(wine_prefix);
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(&tracker_dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension().and_then(|s| s.to_str()) == Some("json") {
            let fname = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if fname == "bridges.json" {
                continue;
            }
            if let Ok(content) = fs::read_to_string(&p) {
                if let Ok(data) = serde_json::from_str::<Receipt>(&content) {
                    out.push(ReceiptEntry {
                        filename: fname.to_string(),
                        path: p,
                        data,
                    });
                }
            }
        }
    }
    out
}

pub fn receipts_for_product(product: &PluginProduct, all_receipts: &[ReceiptEntry]) -> Vec<ReceiptEntry> {
    let index = build_receipt_index(all_receipts);
    receipts_for_product_indexed(product, all_receipts, &index)
}

pub struct ReceiptIndex {
    pub path_to_receipts: HashMap<String, Vec<usize>>,
    pub stems: Vec<String>,
}

pub fn build_receipt_index(all_receipts: &[ReceiptEntry]) -> ReceiptIndex {
    let mut path_to_receipts: HashMap<String, Vec<usize>> = HashMap::new();
    let mut stems = Vec::with_capacity(all_receipts.len());

    for (idx, r) in all_receipts.iter().enumerate() {
        let stem = Path::new(&r.filename)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_lowercase();
        stems.push(stem);

        for nf in &r.data.new_files {
            let nf_l = nf.to_lowercase();
            path_to_receipts.entry(nf_l.clone()).or_default().push(idx);
            // Also index parent directory up to 2 levels for .vst3/.clap bundles
            let mut cur = Path::new(&nf_l);
            for _ in 0..3 {
                if let Some(parent) = cur.parent() {
                    let ps = parent.to_string_lossy().to_string();
                    if ps.ends_with(".vst3") || ps.ends_with(".clap") {
                        path_to_receipts.entry(ps).or_default().push(idx);
                        break;
                    }
                    cur = parent;
                } else {
                    break;
                }
            }
        }
    }

    ReceiptIndex {
        path_to_receipts,
        stems,
    }
}

pub fn receipts_for_product_indexed(
    product: &PluginProduct,
    all_receipts: &[ReceiptEntry],
    index: &ReceiptIndex,
) -> Vec<ReceiptEntry> {
    const GENERIC_TOKENS: &[&str] = &[
        "analog", "audio", "bundle", "clap", "free", "install", "installer", "lite",
        "master", "mini", "mix", "pack", "plugin", "plus", "pro", "setup", "sound",
        "studio", "synth", "vst", "vst2", "vst3",
    ];
    let p_clean = clean_stem(&product.name);
    let first_token = p_clean
        .split('_')
        .find(|t| t.len() >= 5 && !GENERIC_TOKENS.contains(t))
        .unwrap_or("");
    let mut matched_indices: BTreeSet<usize> = BTreeSet::new();

    // 1. Fast path lookup via pre-built index
    for f in &product.files {
        let pf_l = f.to_string_lossy().to_lowercase();
        if let Some(list) = index.path_to_receipts.get(&pf_l) {
            matched_indices.extend(list.iter().copied());
        }
    }

    // 2. Stem / token matching
    let prefix_match = if p_clean.len() >= 3 {
        Some(format!("{}_", p_clean))
    } else {
        None
    };
    for (idx, stem) in index.stems.iter().enumerate() {
        if !p_clean.is_empty()
            && (stem == &p_clean
                || prefix_match.as_deref().is_some_and(|pm| stem.starts_with(pm))
                || (!first_token.is_empty() && stem.contains(first_token)))
        {
            matched_indices.insert(idx);
        }
    }

    matched_indices
        .into_iter()
        .filter_map(|i| all_receipts.get(i).cloned())
        .collect()
}

pub fn scan_standalone_apps(wine_prefix: &Path) -> Vec<(String, PathBuf)> {
    let drive_c = get_drive_c_path(wine_prefix);
    const SKIP_DIRS: &[&str] = &[
        "common files",
        "vstplugins",
        "steinberg",
        "windowsapps",
        "reference assemblies",
    ];
    let mut apps = Vec::new();
    for pf in [
        drive_c.join("Program Files"),
        drive_c.join("Program Files (x86)"),
    ] {
        if !pf.exists() {
            continue;
        }
        let walker = WalkDir::new(&pf).max_depth(3).into_iter().filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            if e.file_type().is_dir() {
                let name = e.file_name().to_string_lossy().to_lowercase();
                return !SKIP_DIRS.contains(&name.as_str());
            }
            true
        });
        for entry in walker.filter_map(|e| e.ok()) {
            let p = entry.path();
            if p.is_file() {
                if let Some(fname) = p.file_name().and_then(|s| s.to_str()) {
                    let lower = fname.to_lowercase();
                    if lower.ends_with(".exe")
                        && !["unins", "setup", "install", "update", "helper", "crash"]
                            .iter()
                            .any(|k| lower.contains(k))
                    {
                        apps.push((fname.trim_end_matches(".exe").to_string(), p.to_path_buf()));
                    }
                }
            }
        }
    }
    apps.sort_by_cached_key(|a| a.0.to_lowercase());
    apps
}

pub fn scan_installed_plugins(wine_prefix: &Path) -> Vec<PluginProduct> {
    let drive_c = get_drive_c_path(wine_prefix);
    let vst3_dirs = [
        drive_c.join("Program Files/Common Files/VST3"),
        drive_c.join("Program Files (x86)/Common Files/VST3"),
    ];
    let vst2_dirs = [
        drive_c.join("Program Files/VSTPlugins"),
        drive_c.join("Program Files/Steinberg/VSTPlugins"),
        drive_c.join("Program Files (x86)/VSTPlugins"),
        drive_c.join("Program Files (x86)/Steinberg/VSTPlugins"),
    ];
    let clap_dirs = [
        drive_c.join("Program Files/Common Files/CLAP"),
        drive_c.join("Program Files (x86)/Common Files/CLAP"),
    ];

    // Standalone executables map (both Program Files and Program Files (x86))
    let mut standalone_map: HashMap<String, PathBuf> = HashMap::new();
    for (name, p) in scan_standalone_apps(wine_prefix) {
        standalone_map.insert(name.to_lowercase(), p);
    }

    let all_receipts = load_all_receipts(wine_prefix);
    let mut seen_paths: HashSet<String> = HashSet::new();
    let mut products: HashMap<String, PluginProduct> = HashMap::new();

    let mut add_item = |path: PathBuf, fmt: &str, base_dir: &Path| {
        let norm = path.to_string_lossy().to_lowercase();
        if !seen_paths.insert(norm) {
            return;
        }
        let pe_meta = read_pe_metadata(&path);
        let rel = path.strip_prefix(base_dir).unwrap_or(&path);
        let folder_vendor = rel.components().next().and_then(|c| {
            if rel.components().count() > 1 {
                Some(c.as_os_str().to_string_lossy().to_string())
            } else {
                None
            }
        });

        let vendor = if pe_meta.vendor != "Desconocido" {
            pe_meta.vendor
        } else {
            folder_vendor.unwrap_or_else(|| String::from("Desconocido"))
        };

        let key = pe_meta.product.to_lowercase();
        let size = dir_size(&path);
        let standalone = standalone_map
            .iter()
            .find(|(exe_k, _)| key.contains(exe_k.as_str()) || exe_k.contains(key.as_str()))
            .map(|(_, p)| p.clone());

        let entry = products.entry(key).or_insert_with(|| PluginProduct {
            name: pe_meta.product.clone(),
            vendor: vendor.clone(),
            formats: BTreeSet::new(),
            version: pe_meta.version.clone(),
            size_bytes: 0,
            bundle_name: None,
            bundle_size_bytes: 0,
            source_repo: None,
            installed_at: 0,
            source_updated_at: None,
            tracked: false,
            receipt_count: 0,
            standalone,
            files: Vec::new(),
            reg_lines: Vec::new(),
        });
        entry.formats.insert(fmt.to_string());
        entry.size_bytes += size;
        if entry.vendor == "Desconocido" && vendor != "Desconocido" {
            entry.vendor = vendor;
        }
        if entry.version == "-" && pe_meta.version != "-" {
            entry.version = pe_meta.version;
        }
        entry.files.push(path);
    };

    for dir in &vst3_dirs {
        if !dir.exists() {
            continue;
        }
        for entry in WalkDir::new(dir).into_iter().filter_map(|e| e.ok()) {
            let p = entry.path();
            if p.extension()
                .and_then(|s| s.to_str())
                .map(|s| s.eq_ignore_ascii_case("vst3"))
                == Some(true)
            {
                add_item(p.to_path_buf(), "VST3", dir);
            }
        }
    }

    for dir in &vst2_dirs {
        if !dir.exists() {
            continue;
        }
        for entry in WalkDir::new(dir).into_iter().filter_map(|e| e.ok()) {
            let p = entry.path();
            if p.is_file()
                && p.extension()
                    .and_then(|s| s.to_str())
                    .map(|s| s.eq_ignore_ascii_case("dll"))
                    == Some(true)
                && is_vst2_plugin_dll(p)
            {
                add_item(p.to_path_buf(), "VST2", dir);
            }
        }
    }

    for dir in &clap_dirs {
        if !dir.exists() {
            continue;
        }
        for entry in WalkDir::new(dir).into_iter().filter_map(|e| e.ok()) {
            let p = entry.path();
            if p.extension()
                .and_then(|s| s.to_str())
                .map(|s| s.eq_ignore_ascii_case("clap"))
                == Some(true)
            {
                add_item(p.to_path_buf(), "CLAP", dir);
            }
        }
    }

    // Expose Synthesia as a standalone product when installed in the prefix
    if let Some(exe_path) = standalone_map.get("synthesia") {
        if !products.contains_key("synthesia") {
            let pe_meta = read_pe_metadata(exe_path);
            let name = if pe_meta.product.is_empty() || pe_meta.product == "Desconocido" {
                String::from("Synthesia")
            } else {
                pe_meta.product
            };
            let vendor = if pe_meta.vendor != "Desconocido" {
                pe_meta.vendor
            } else {
                String::from("Synthesia LLC")
            };
            let size = exe_path
                .parent()
                .map(dir_size)
                .unwrap_or_else(|| dir_size(exe_path));
            let mut formats = BTreeSet::new();
            formats.insert(String::from("Standalone"));
            products.insert(
                String::from("synthesia"),
                PluginProduct {
                    name,
                    vendor,
                    formats,
                    version: pe_meta.version,
                    size_bytes: size,
                    bundle_name: None,
                    bundle_size_bytes: 0,
                    source_repo: None,
                    installed_at: 0,
                    source_updated_at: None,
                    tracked: false,
                    receipt_count: 0,
                    standalone: Some(exe_path.clone()),
                    files: vec![exe_path.clone()],
                    reg_lines: Vec::new(),
                },
            );
        }
    }

    let receipt_index = build_receipt_index(&all_receipts);
    let mut prod_receipts_pairs: Vec<(PluginProduct, Vec<ReceiptEntry>)> = products
        .into_values()
        .map(|p| {
            let recs = receipts_for_product_indexed(&p, &all_receipts, &receipt_index);
            (p, recs)
        })
        .collect();

    // Count how many products share each receipt (to detect bundles/suites)
    let mut receipt_product_counts: HashMap<PathBuf, usize> = HashMap::new();
    for (_, recs) in &prod_receipts_pairs {
        for r in recs {
            *receipt_product_counts.entry(r.path.clone()).or_insert(0) += 1;
        }
    }

    // Cache file sizes so shared bundle files are stat()'d at most once
    let mut size_cache: HashMap<String, u64> = HashMap::new();
    let mut cached_file_size = |nf: &str, nf_l: &str| -> Option<u64> {
        if let Some(&sz) = size_cache.get(nf_l) {
            return Some(sz);
        }
        let np = Path::new(nf);
        if np.is_file() {
            if let Ok(meta) = fs::metadata(np) {
                let sz = meta.len();
                size_cache.insert(nf_l.to_string(), sz);
                return Some(sz);
            }
        }
        None
    };

    let mut list: Vec<PluginProduct> = prod_receipts_pairs
        .drain(..)
        .map(|(mut p, recs)| {
            p.receipt_count = recs.len();
            p.tracked = !recs.is_empty();
            let mut counted: HashSet<String> = p
                .files
                .iter()
                .map(|f| f.to_string_lossy().to_lowercase())
                .collect();
            let bundle_dirs: Vec<String> = p
                .files
                .iter()
                .filter(|f| f.is_dir())
                .map(|f| {
                    let s = f.to_string_lossy().to_lowercase();
                    if s.ends_with(std::path::MAIN_SEPARATOR) {
                        s
                    } else {
                        format!("{}{}", s, std::path::MAIN_SEPARATOR)
                    }
                })
                .collect();
            let mut bundle_counted: HashSet<String> = HashSet::new();
            for r in recs {
                let shared_count = receipt_product_counts.get(&r.path).copied().unwrap_or(1);
                let is_shared = shared_count > 1;
                if let Some(src) = r.data.source_repo.as_ref().filter(|s| !s.is_empty()) {
                    p.source_repo = Some(src.clone());
                }
                let rec_ts = r
                    .data
                    .installed_at
                    .as_u64()
                    .or_else(|| r.data.installed_at.as_str().and_then(|s| s.parse::<u64>().ok()))
                    .unwrap_or(0);
                p.installed_at = p.installed_at.max(rec_ts);
                if let Some(su) = r.data.source_updated_at {
                    p.source_updated_at = Some(p.source_updated_at.map_or(su, |old| old.max(su)));
                }
                if is_shared && p.bundle_name.is_none() {
                    let bname = if p.vendor != "Desconocido" && !p.vendor.is_empty() {
                        p.vendor.clone()
                    } else {
                        Path::new(&r.filename)
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or(&r.filename)
                            .to_string()
                    };
                    p.bundle_name = Some(bname);
                }
                for nf in &r.data.new_files {
                    let nf_l = nf.to_lowercase();
                    if counted.contains(&nf_l)
                        || bundle_dirs.iter().any(|d| nf_l.starts_with(d))
                    {
                        continue;
                    }
                    if is_shared {
                        if bundle_counted.contains(&nf_l) {
                            continue;
                        }
                        if let Some(sz) = cached_file_size(nf, &nf_l) {
                            p.bundle_size_bytes = p.bundle_size_bytes.saturating_add(sz);
                            bundle_counted.insert(nf_l);
                        }
                    } else if let Some(sz) = cached_file_size(nf, &nf_l) {
                        p.size_bytes = p.size_bytes.saturating_add(sz);
                        counted.insert(nf_l);
                    }
                }
                p.reg_lines.extend(r.data.reg_diff);
            }
            p
        })
        .collect();
    list.sort_by_cached_key(|a| a.name.to_lowercase());
    list
}

pub fn config_path() -> PathBuf {
    crate::tools::app_data_dir().join("config.json")
}

pub fn load_app_config() -> AppConfig {
    let p = config_path();
    fs::read_to_string(p)
        .ok()
        .and_then(|s| serde_json::from_str::<AppConfig>(&s).ok())
        .unwrap_or_default()
}

pub fn save_app_config(cfg: &AppConfig) {
    let _ = atomic_write_json(&config_path(), cfg);
}
