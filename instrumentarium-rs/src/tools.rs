use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use walkdir::WalkDir;
use zip::ZipArchive;

use crate::models::{PrefixRule, Receipt};
use crate::pack::unix_now;
use crate::scanner::clean_stem;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct FileStamp {
    pub size: u64,
    pub mtime_ms: u64,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct PrefixSnapshot {
    pub files: HashMap<String, FileStamp>,
    /// Registry snapshot keyed by canonical `[HKEY_...]` section header -> set of raw lines.
    pub reg_sections: HashMap<String, HashSet<String>>,
}

static CUSTOM_TEMP_DIR: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();

pub fn set_custom_temp_dir(dir: Option<PathBuf>) {
    let normalized = dir.filter(|p| !p.as_os_str().is_empty());
    let slot = CUSTOM_TEMP_DIR.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = slot.lock() {
        *guard = normalized;
    }
}

pub fn effective_temp_dir() -> PathBuf {
    if let Some(slot) = CUSTOM_TEMP_DIR.get() {
        if let Ok(guard) = slot.lock() {
            if let Some(dir) = guard.as_ref() {
                if dir.is_dir() || fs::create_dir_all(dir).is_ok() {
                    return dir.clone();
                }
            }
        }
    }
    std::env::temp_dir()
}

pub fn cmd_no_window(prog: impl AsRef<std::ffi::OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(prog);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

pub fn app_data_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        let base = std::env::var("LOCALAPPDATA")
            .or_else(|_| std::env::var("APPDATA"))
            .unwrap_or_else(|_| String::from("."));
        return PathBuf::from(base).join("Instrumentarium");
    }
    #[cfg(not(target_os = "windows"))]
    {
        let home = std::env::var("HOME").unwrap_or_else(|_| String::from("."));
        PathBuf::from(home).join(".config/instrumentarium")
    }
}

pub fn tracker_dir(wine_prefix: &Path) -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        let _ = wine_prefix;
        return app_data_dir().join("tracker");
    }
    #[cfg(not(target_os = "windows"))]
    {
        wine_prefix.join(".vst_tracker")
    }
}

pub fn is_windows_admin() -> bool {
    #[cfg(target_os = "windows")]
    {
        return cmd_no_window("net")
            .arg("session")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
    }
    #[cfg(not(target_os = "windows"))]
    {
        true
    }
}

pub fn atomic_write_json<T: Serialize>(path: &Path, data: &T) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp_path = path.with_extension(format!("tmp.{}", std::process::id()));
    let json = serde_json::to_string_pretty(data)
        .map_err(|e| std::io::Error::other(e))?;
    {
        let mut f = File::create(&tmp_path)?;
        f.write_all(json.as_bytes())?;
        f.sync_all()?;
    }
    fs::rename(&tmp_path, path)?;
    Ok(())
}

pub fn safe_remove_path(path: &Path) -> std::io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || meta.is_file() {
        fs::remove_file(path)
    } else if meta.is_dir() {
        fs::remove_dir_all(path)
    } else {
        Ok(())
    }
}

/// Locates the Wine root directory: honors `ABLETON_WINE_ROOT`, then picks the
/// newest `~/.local/opt/wine-d2d1-nspa-*` (excluding rollback/failed), else empty.
pub fn find_wine_root() -> Option<PathBuf> {
    if let Ok(root) = std::env::var("ABLETON_WINE_ROOT") {
        let p = PathBuf::from(root.trim());
        if p.join("bin").join("wine").is_file() {
            return Some(p);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let opt_dir = PathBuf::from(home).join(".local").join("opt");
        if let Ok(entries) = fs::read_dir(&opt_dir) {
            let mut candidates: Vec<(Vec<u64>, PathBuf)> = Vec::new();
            for entry in entries.flatten() {
                let p = entry.path();
                if !p.is_dir() {
                    continue;
                }
                let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
                if !name.starts_with("wine-d2d1-nspa-")
                    || name.contains("rollback")
                    || name.contains("failed")
                {
                    continue;
                }
                if p.join("bin").join("wine").is_file() {
                    let nums: Vec<u64> = name
                        .split(|c: char| !c.is_ascii_digit())
                        .filter(|s| !s.is_empty())
                        .filter_map(|s| s.parse::<u64>().ok())
                        .collect();
                    candidates.push((nums, p));
                }
            }
            candidates.sort_by(|a, b| a.0.cmp(&b.0));
            if let Some((_, best)) = candidates.pop() {
                return Some(best);
            }
        }
    }
    None
}

/// Wine binary, honoring ABLETON_WINE_ROOT and `~/.local/opt/wine-d2d1-nspa-*`.
pub fn wine_bin() -> PathBuf {
    if let Some(root) = find_wine_root() {
        let p = root.join("bin").join("wine");
        if p.is_file() {
            return p;
        }
    }
    PathBuf::from("wine")
}

/// Wineserver binary, honoring ABLETON_WINE_ROOT and `~/.local/opt/wine-d2d1-nspa-*`.
pub fn wineserver_bin() -> PathBuf {
    if let Some(root) = find_wine_root() {
        let p = root.join("bin").join("wineserver");
        if p.is_file() {
            return p;
        }
    }
    PathBuf::from("wineserver")
}

/// Flushes wine registry state to disk with a short timeout so an already-running
/// DAW/Wine session never hangs Instrumentarium.
pub fn sync_wineserver(wine_prefix: &Path) {
    #[cfg(not(target_os = "windows"))]
    {
        let Ok(mut child) = Command::new(wineserver_bin())
            .env("WINEPREFIX", wine_prefix)
            .arg("-w")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        else {
            return;
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) => {
                    if std::time::Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                Err(_) => break,
            }
        }
    }
    #[cfg(target_os = "windows")]
    let _ = wine_prefix;
}

/// Returns the drive_c path (or SystemDrive root on native Windows).
pub fn get_drive_c_path(wine_prefix: &Path) -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        let _ = wine_prefix;
        let sd = std::env::var("SystemDrive").unwrap_or_else(|_| String::from("C:"));
        return PathBuf::from(format!("{}\\", sd));
    }
    #[cfg(not(target_os = "windows"))]
    wine_prefix.join("drive_c")
}

/// Lists real user profile folders inside `drive_c/users`.
pub fn get_wine_users(drive_c: &Path) -> Vec<String> {
    let mut users = Vec::new();
    let users_dir = drive_c.join("users");
    if let Ok(entries) = fs::read_dir(&users_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                    let lower = name.to_lowercase();
                    if !matches!(
                        lower.as_str(),
                        "public" | "default" | "default user" | "all users"
                    ) {
                        users.push(name.to_string());
                    }
                }
            }
        }
    }
    if users.is_empty() {
        let fallback = std::env::var("USER")
            .or_else(|_| std::env::var("USERNAME"))
            .unwrap_or_else(|_| String::from("user"));
        users.push(fallback);
    }
    users
}

/// Returns the primary non-system user folder in `drive_c/users`.
pub fn get_primary_wine_user(drive_c: &Path) -> String {
    let users = get_wine_users(drive_c);
    let host_user = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_default();
    for u in &users {
        if u.eq_ignore_ascii_case(&host_user) {
            return u.clone();
        }
    }
    users.into_iter().next().unwrap_or_else(|| String::from("user"))
}

/// Maps `drive_c/users/<any_user>/...` (or `users/<any_user>/...`) to `target_user`,
/// preserving `Public`, `Default`, `Default User`, and `All Users`.
pub fn map_user_relpath(rel_path: &Path, target_user: &str) -> PathBuf {
    use std::path::Component;
    let comps: Vec<Component<'_>> = rel_path.components().collect();
    let mut out = PathBuf::new();
    for (i, c) in comps.iter().enumerate() {
        let s = c.as_os_str().to_string_lossy();
        let is_user_slot = (i == 1 && comps[0].as_os_str().to_string_lossy().eq_ignore_ascii_case("users"))
            || (i == 2
                && comps[0].as_os_str().to_string_lossy().eq_ignore_ascii_case("drive_c")
                && comps[1].as_os_str().to_string_lossy().eq_ignore_ascii_case("users"));
        if is_user_slot {
            let lower = s.to_lowercase();
            if !matches!(
                lower.as_str(),
                "public" | "all users" | "default" | "default user"
            ) {
                out.push(target_user);
                continue;
            }
        }
        out.push(c.as_os_str());
    }
    out
}

/// Case-insensitive ASCII substring replacement that never slices `input`
/// using byte offsets computed from a lowercased copy (safe for Unicode).
fn replace_ascii_ci_path_segment(input: &str, needle_ascii_lower: &str, replacement: &str) -> String {
    let needle_bytes = needle_ascii_lower.as_bytes();
    let nlen = needle_bytes.len();
    if nlen == 0 || input.len() < nlen {
        return input.to_string();
    }
    let in_bytes = input.as_bytes();
    let mut result = String::with_capacity(input.len());
    let mut last = 0usize;
    let mut i = 0usize;
    while i + nlen <= in_bytes.len() {
        let end = i + nlen;
        let is_match = input.is_char_boundary(i)
            && input.is_char_boundary(end)
            && in_bytes[i..end].eq_ignore_ascii_case(needle_bytes);
        if is_match {
            let next_ok = end == in_bytes.len()
                || in_bytes[end] == b'\\'
                || in_bytes[end] == b'/';
            if next_ok {
                result.push_str(&input[last..i]);
                result.push_str(replacement);
                last = end;
                i = end;
                continue;
            }
        }
        // Advance to next UTF-8 character boundary.
        let ch_len = input[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
        i += ch_len;
    }
    result.push_str(&input[last..]);
    result
}

/// Replaces `C:\users\User\...` placeholders in a `.reg` text with `target_user`.
pub fn patch_reg_user_placeholder(reg_text: &str, target_user: &str) -> String {
    let mut out = reg_text.to_string();
    for sep in ["\\\\", "\\", "/"] {
        let needle_l = format!("users{}user", sep);
        let replacement = format!("users{}{}", sep, target_user);
        out = replace_ascii_ci_path_segment(&out, &needle_l, &replacement);
    }
    out
}

/// Encodes text as UTF-16LE with BOM (the format Windows `regedit` expects).
pub fn encode_utf16le_bom(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(2 + text.len() * 2);
    bytes.extend_from_slice(&[0xFF, 0xFE]);
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

/// Decodes a `.reg` buffer from UTF-16LE (with BOM) or UTF-8.
pub fn decode_reg_bytes(raw: &[u8]) -> String {
    if raw.len() >= 2 && raw[0] == 0xFF && raw[1] == 0xFE {
        let u16s: Vec<u16> = raw[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else {
        String::from_utf8_lossy(raw).into_owned()
    }
}

/// Converts local user paths (`users/alice/...`) to neutral agnostic paths (`users/User/...`)
/// so host profile names are never leaked into `.vstpack` bundles.
pub fn to_agnostic_relpath(rel_path: &str) -> String {
    if rel_path.is_empty() {
        return String::new();
    }
    let norm = rel_path.replace('\\', "/");
    let mut parts: Vec<&str> = norm.split('/').collect();
    if parts.len() >= 2 && parts[0].eq_ignore_ascii_case("users") {
        let user_l = parts[1].to_lowercase();
        if !matches!(
            user_l.as_str(),
            "public" | "all users" | "default" | "default user"
        ) {
            parts[1] = "User";
            return parts.join("/");
        }
    }
    norm
}

/// Filters noisy Wine cache/temp files from prefix snapshots.
pub fn should_ignore_snapshot_path(path: &Path) -> bool {
    let norm = path.to_string_lossy().replace('\\', "/").to_lowercase();
    if norm.contains("/inetcache/")
        || norm.contains("/crashdumps/")
        || norm.contains("/cryptneturlcache/")
        || norm.contains("/throttle_store/")
        || norm.ends_with("throttle_store")
    {
        return true;
    }
    norm.ends_with(".tmp")
        || norm.ends_with(".log")
        || norm.ends_with("wineserver.pid")
        || norm.ends_with("wine_server_lock")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallerKind {
    Inno,
    Nsis,
    InstallShield,
    Unknown,
}

impl InstallerKind {
    pub fn label(self) -> &'static str {
        match self {
            InstallerKind::Inno => "Inno Setup",
            InstallerKind::Nsis => "NSIS",
            InstallerKind::InstallShield => "InstallShield",
            InstallerKind::Unknown => "Genérico",
        }
    }

    pub fn silent_args(self) -> &'static [&'static str] {
        match self {
            InstallerKind::Inno => &["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/SP-"],
            InstallerKind::Nsis => &["/S"],
            InstallerKind::InstallShield => &["/s", "/v\"/qn\""],
            InstallerKind::Unknown => &["/S", "/q"],
        }
    }
}

/// Detects the Windows installer engine by inspecting header signatures.
pub fn detect_installer_type(exe_path: &Path) -> InstallerKind {
    use std::io::Read;
    let Ok(mut f) = File::open(exe_path) else {
        return InstallerKind::Unknown;
    };
    let mut buf = vec![0u8; 256 * 1024];
    let n = f.read(&mut buf).unwrap_or(0);
    let head = &buf[..n];
    let contains = |needle: &[u8]| head.windows(needle.len()).any(|w| w == needle);
    if contains(b"Inno Setup") {
        InstallerKind::Inno
    } else if contains(b"Nullsoft") || contains(b"NSIS Error") {
        InstallerKind::Nsis
    } else if contains(b"InstallShield") {
        InstallerKind::InstallShield
    } else {
        InstallerKind::Unknown
    }
}

fn sanitize_reg_user_paths(line: &str, wine_users: &[String]) -> String {
    let mut out = line.to_string();
    for u in wine_users {
        if u.is_empty() || u.eq_ignore_ascii_case("User") {
            continue;
        }
        // Replace common Wine/Windows path patterns containing users/<name>
        for sep in ["\\\\", "\\", "/"] {
            let needle_l = format!("users{}{}", sep, u).to_lowercase();
            let replacement = format!("users{}User", sep);
            out = replace_ascii_ci_path_segment(&out, &needle_l, &replacement);
        }
    }
    out
}

fn unescape_reg_quoted_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some('0') => out.push('\0'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Converts Wine-specific `str(2):"..."` (REG_EXPAND_SZ) and `str(7):"..."`
/// (REG_MULTI_SZ) syntax into standard Windows `hex(2):...` / `hex(7):...`
/// UTF-16LE format so `regedit.exe` / `reg.exe import` accept it natively.
pub fn wine_reg_line_to_windows_reg(line: &str) -> String {
    let trimmed = line.trim();
    for (tag, hex_kind, is_multi) in [
        ("=str(2):\"", "hex(2):", false),
        ("=str(7):\"", "hex(7):", true),
    ] {
        if let Some(pos) = trimmed.find(tag) {
            let name_part = &trimmed[..pos];
            let val_part = &trimmed[pos + tag.len()..];
            if let Some(inner) = val_part.strip_suffix('"') {
                let unescaped = unescape_reg_quoted_str(inner);
                let mut units: Vec<u16> = unescaped.encode_utf16().collect();
                if is_multi {
                    // REG_MULTI_SZ ends with double null terminator (00,00,00,00).
                    while units.ends_with(&[0]) {
                        units.pop();
                    }
                    units.push(0);
                    units.push(0);
                } else {
                    // REG_EXPAND_SZ ends with single null terminator (00,00).
                    if !units.ends_with(&[0]) {
                        units.push(0);
                    }
                }
                let hex_bytes: Vec<String> = units
                    .iter()
                    .flat_map(|u| u.to_le_bytes())
                    .map(|b| format!("{:02x}", b))
                    .collect();
                return format!("{}={}{}", name_part, hex_kind, hex_bytes.join(","));
            }
        }
    }
    line.to_string()
}

fn unescape_wine_hex(input: &str) -> String {
    let bytes_in = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes_in.len() {
        if bytes_in[i] == b'\\' && i + 3 < bytes_in.len() && bytes_in[i + 1] == b'x' {
            let mut raw = Vec::new();
            let mut j = i;
            while j + 3 < bytes_in.len() && bytes_in[j] == b'\\' && bytes_in[j + 1] == b'x' {
                if let Ok(hex_str) = std::str::from_utf8(&bytes_in[j + 2..j + 4]) {
                    if let Ok(b) = u8::from_str_radix(hex_str, 16) {
                        raw.push(b);
                        j += 4;
                        continue;
                    }
                }
                break;
            }
            if !raw.is_empty() {
                out.push_str(&String::from_utf8_lossy(&raw));
                i = j;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Extracts Windows Registry keys from Wine's `user.reg` and `system.reg` matching
/// `keys_to_export`, merges receipt `reg_diff` lines, sanitizes user profile names,
/// and decodes Wine `\xNN` escapes.
pub fn extract_wine_registry_keys(
    wine_prefix: &Path,
    keys_to_export: &[String],
    receipt_reg_lines: &[String],
) -> String {
    let mut out = String::from("Windows Registry Editor Version 5.00\r\n");
    let mut seen_sections: HashSet<String> = HashSet::new();
    let drive_c = get_drive_c_path(wine_prefix);
    let wine_users = get_wine_users(&drive_c);

    // 1. Merge explicit reg_diff lines captured in receipts (ignoring legacy non-.reg format)
    let mut in_valid_section = false;
    for line in receipt_reg_lines {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("Windows Registry Editor") {
            continue;
        }
        if trimmed.starts_with("user.reg:") || trimmed.starts_with("system.reg:") {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let mut sec = trimmed[1..trimmed.len() - 1].replace('/', "\\");
            if !sec.starts_with("HKEY_") {
                sec = format!("HKEY_CURRENT_USER\\{}", sec);
            }
            while sec.contains("\\\\") {
                sec = sec.replace("\\\\", "\\");
            }
            in_valid_section = seen_sections.insert(sec.clone());
            if in_valid_section {
                out.push_str(&format!("\r\n[{}]\r\n", sec));
            }
        } else if in_valid_section && !trimmed.starts_with('#') && !trimmed.starts_with(';') {
            let converted = wine_reg_line_to_windows_reg(trimmed);
            out.push_str(&sanitize_reg_user_paths(&converted, &wine_users));
            out.push_str("\r\n");
        }
    }

    // 2. Scan user.reg (HKCU) and system.reg (HKLM) on Wine, or live registry on Windows.
    let targets: Vec<String> = keys_to_export
        .iter()
        .map(|k| k.replace('/', "\\").trim().to_lowercase())
        .filter(|k| !k.is_empty())
        .collect();

    if targets.is_empty() {
        return out;
    }

    let match_target = |sec_l: &str, target: &str| -> bool {
        let sub = target.strip_prefix("software\\").unwrap_or(target);
        if sub.is_empty() || matches!(sub, "classes" | "microsoft" | "wine" | "wow6432node") {
            return false;
        }
        if sec_l == target || sec_l.starts_with(&format!("{}\\", target)) {
            return true;
        }
        let wow = format!("software\\wow6432node\\{}", sub);
        sec_l == wow || sec_l.starts_with(&format!("{}\\", wow))
    };

    #[cfg(target_os = "windows")]
    {
        let mut unique_subs: HashSet<String> = HashSet::new();
        for t in &targets {
            let sub = t.strip_prefix("software\\").unwrap_or(t);
            if !sub.is_empty() && !matches!(sub, "classes" | "microsoft" | "wine" | "wow6432node") {
                unique_subs.insert(sub.to_string());
            }
        }
        let tmp_reg = effective_temp_dir().join(format!(
            "instr_win_export_{}_{}.reg",
            std::process::id(),
            unix_now()
        ));
        let tmp_str = tmp_reg.to_string_lossy().to_string();
        for sub in unique_subs {
            for full_key in [
                format!("HKCU\\Software\\{}", sub),
                format!("HKLM\\Software\\{}", sub),
                format!("HKLM\\Software\\WOW6432Node\\{}", sub),
            ] {
                let _ = fs::remove_file(&tmp_reg);
                let ok = cmd_no_window("reg")
                    .args(["export", &full_key, &tmp_str, "/y"])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false);
                if !ok {
                    continue;
                }
                if let Ok(raw) = fs::read(&tmp_reg) {
                    let decoded = decode_reg_bytes(&raw);
                    let mut emitting = false;
                    for line in decoded.lines() {
                        let t = line.trim();
                        if t.is_empty() || t.starts_with("Windows Registry Editor") {
                            continue;
                        }
                        if t.starts_with('[') && t.ends_with(']') {
                            let sec = t[1..t.len() - 1].to_string();
                            emitting = seen_sections.insert(sec.clone());
                            if emitting {
                                out.push_str(&format!("\r\n[{}]\r\n", sec));
                            }
                        } else if emitting {
                            out.push_str(&sanitize_reg_user_paths(line.trim_end_matches('\r'), &wine_users));
                            out.push_str("\r\n");
                        }
                    }
                }
            }
        }
        let _ = fs::remove_file(&tmp_reg);
    }

    for (reg_name, default_hive) in [
        ("user.reg", "HKEY_CURRENT_USER"),
        ("system.reg", "HKEY_LOCAL_MACHINE"),
    ] {
        let reg_path = wine_prefix.join(reg_name);
        let Ok(content) = fs::read_to_string(&reg_path) else {
            continue;
        };
        let mut section_matches = false;
        let mut in_continuation = false;
        for line in content.lines() {
            let stripped = line.trim();
            if in_continuation {
                if section_matches {
                    out.push_str(line.trim_end_matches('\r'));
                    out.push_str("\r\n");
                }
                in_continuation = stripped.ends_with('\\');
                continue;
            }
            if stripped.starts_with('[') && stripped.contains(']') {
                let end = stripped.find(']').unwrap();
                let mut raw_sec = stripped[1..end].replace('/', "\\").trim().to_string();
                while raw_sec.contains("\\\\") {
                    raw_sec = raw_sec.replace("\\\\", "\\");
                }
                let full_sec = if raw_sec.starts_with("HKEY_") {
                    raw_sec.clone()
                } else {
                    format!("{}\\{}", default_hive, raw_sec)
                };
                let sec_lower = raw_sec.to_lowercase();
                section_matches = targets.iter().any(|t| match_target(&sec_lower, t));
                if section_matches {
                    if seen_sections.insert(full_sec.clone()) {
                        out.push_str(&format!("\r\n[{}]\r\n", full_sec));
                    } else {
                        section_matches = false;
                    }
                }
            } else if section_matches && !stripped.is_empty() && !stripped.starts_with('#') && !stripped.starts_with(';') {
                if stripped.ends_with('\\') {
                    in_continuation = true;
                    let decoded = unescape_wine_hex(stripped);
                    let sanitized = sanitize_reg_user_paths(&decoded, &wine_users);
                    out.push_str(&sanitized);
                    out.push_str("\r\n");
                } else {
                    let decoded = unescape_wine_hex(stripped);
                    let converted = wine_reg_line_to_windows_reg(&decoded);
                    let sanitized = sanitize_reg_user_paths(&converted, &wine_users);
                    out.push_str(&sanitized);
                    out.push_str("\r\n");
                }
            }
        }
    }

    out
}

/// True only if `path` is absolute, has no `..`, and lies strictly inside the
/// prefix (or allowed plugin/data roots on native Windows).
pub fn is_safe_delete_target(prefix: &Path, path: &Path) -> bool {
    use std::path::Component;
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return false;
    }
    #[cfg(target_os = "windows")]
    {
        let drive_c = get_drive_c_path(prefix);
        let p_norm = path.to_string_lossy().replace('/', "\\").to_lowercase();
        let win_dir = drive_c.join("Windows").to_string_lossy().replace('/', "\\").to_lowercase();
        if p_norm == win_dir || p_norm.starts_with(&format!("{}\\", win_dir)) {
            return false;
        }
        let mut allowed_bases: Vec<PathBuf> = vec![
            drive_c.join("Program Files\\Common Files\\VST3"),
            drive_c.join("Program Files\\Common Files\\CLAP"),
            drive_c.join("Program Files\\VSTPlugins"),
            drive_c.join("Program Files\\Steinberg\\VSTPlugins"),
            drive_c.join("Program Files (x86)\\Common Files\\VST3"),
            drive_c.join("Program Files (x86)\\Common Files\\CLAP"),
            drive_c.join("Program Files (x86)\\VSTPlugins"),
            drive_c.join("Program Files (x86)\\Steinberg\\VSTPlugins"),
            drive_c.join("ProgramData"),
            drive_c.join("Users\\Public\\Documents"),
            tracker_dir(prefix),
        ];
        if let Ok(up) = std::env::var("USERPROFILE") {
            let up_p = PathBuf::from(up);
            allowed_bases.push(up_p.join("AppData"));
            allowed_bases.push(up_p.join("Documents"));
            allowed_bases.push(up_p.join("Music"));
        }
        if let Ok(ad) = std::env::var("APPDATA") {
            allowed_bases.push(PathBuf::from(ad));
        }
        if let Ok(lad) = std::env::var("LOCALAPPDATA") {
            allowed_bases.push(PathBuf::from(lad));
        }
        return allowed_bases.into_iter().any(|base| {
            let b_norm = base
                .to_string_lossy()
                .replace('/', "\\")
                .trim_end_matches('\\')
                .to_lowercase();
            p_norm.starts_with(&format!("{}\\", b_norm))
        });
    }
    #[cfg(not(target_os = "windows"))]
    {
        let Ok(rel) = path.strip_prefix(prefix) else {
            return false;
        };
        let mut comps = rel.components();
        match (comps.next(), comps.next()) {
            (None, _) => false,
            (Some(Component::Normal(a)), None) => {
                let a = a.to_string_lossy().to_lowercase();
                a != "drive_c" && a != ".vst_tracker" && !a.ends_with(".reg")
            }
            _ => true,
        }
    }
}

/// Removes `path` only if it is inside `prefix`. Missing paths count as success.
pub fn safe_remove_within(prefix: &Path, path: &Path) -> Result<(), String> {
    let canon = fs::canonicalize(prefix).unwrap_or_else(|_| prefix.to_path_buf());
    if !is_safe_delete_target(prefix, path) && !is_safe_delete_target(&canon, path) {
        return Err(format!("Ruta fuera del prefix, omitida: {}", path.display()));
    }
    match safe_remove_path(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{}: {}", path.display(), e)),
    }
}

pub fn open_folder_in_fm(path: &Path) {
    let _ = fs::create_dir_all(path);
    #[cfg(target_os = "linux")]
    let _ = Command::new("xdg-open").arg(path).spawn();
    #[cfg(target_os = "macos")]
    let _ = Command::new("open").arg(path).spawn();
    #[cfg(target_os = "windows")]
    let _ = Command::new("explorer").arg(path).spawn();
}

pub fn extract_archive(archive_path: &Path, target_dir: &Path) -> Result<(), String> {
    fs::create_dir_all(target_dir).map_err(|e| e.to_string())?;
    let ext = archive_path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_lowercase();

    if ext == "zip" || ext == "vstpack" {
        let f = File::open(archive_path).map_err(|e| e.to_string())?;
        let mut archive = ZipArchive::new(f).map_err(|e| e.to_string())?;
        let base_real = fs::canonicalize(target_dir).unwrap_or_else(|_| target_dir.to_path_buf());
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
            let Some(enclosed) = entry.enclosed_name() else {
                continue;
            };
            let dest = base_real.join(enclosed);
            if entry.is_dir() {
                fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
            } else {
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                let mut out = File::create(&dest).map_err(|e| e.to_string())?;
                std::io::copy(&mut entry, &mut out).map_err(|e| e.to_string())?;
            }
        }
        return Ok(());
    }

    let run_cmd = |prog: &str, args: &[&str], extra: &[&std::ffi::OsStr]| -> bool {
        let mut cmd = cmd_no_window(prog);
        cmd.args(args).args(extra);
        cmd.status().map(|s| s.success()).unwrap_or(false)
    };

    let seven_zip_bins = [
        "7z",
        "7za",
        "C:\\Program Files\\7-Zip\\7z.exe",
        "C:\\Program Files (x86)\\7-Zip\\7z.exe",
    ];

    let ok = if ext == "rar" {
        let dest_slash = format!("{}/", target_dir.display());
        let out_flag = format!("-o{}", target_dir.display());
        run_cmd("unrar", &["x", "-p-", "-inul", "-y"], &[archive_path.as_os_str(), dest_slash.as_ref()])
            || seven_zip_bins
                .iter()
                .any(|b| run_cmd(b, &["x", "-p-", "-y", &out_flag], &[archive_path.as_os_str()]))
            || run_cmd("unar", &["-p", "-", "-q", "-f", "-o"], &[target_dir.as_os_str(), archive_path.as_os_str()])
    } else if ext == "7z" {
        let out_flag = format!("-o{}", target_dir.display());
        run_cmd("tar", &["-xf"], &[archive_path.as_os_str(), "-C".as_ref(), target_dir.as_os_str()])
            || run_cmd("bsdtar", &["-xf"], &[archive_path.as_os_str(), "-C".as_ref(), target_dir.as_os_str()])
            || seven_zip_bins
                .iter()
                .any(|b| run_cmd(b, &["x", "-p-", "-y", &out_flag], &[archive_path.as_os_str()]))
            || run_cmd("unar", &["-p", "-", "-q", "-f", "-o"], &[target_dir.as_os_str(), archive_path.as_os_str()])
    } else {
        let out_flag = format!("-o{}", target_dir.display());
        run_cmd("bsdtar", &["-xf"], &[archive_path.as_os_str(), "-C".as_ref(), target_dir.as_os_str()])
            || run_cmd("tar", &["-xf"], &[archive_path.as_os_str(), "-C".as_ref(), target_dir.as_os_str()])
            || seven_zip_bins
                .iter()
                .any(|b| run_cmd(b, &["x", "-p-", "-y", &out_flag], &[archive_path.as_os_str()]))
            || run_cmd("unar", &["-p", "-", "-q", "-f", "-o"], &[target_dir.as_os_str(), archive_path.as_os_str()])
    };

    if ok {
        Ok(())
    } else {
        Err(format!("Error al extraer {}", archive_path.display()))
    }
}

pub fn get_hosts_path(wine_prefix: &Path) -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        return get_drive_c_path(wine_prefix).join("Windows\\System32\\drivers\\etc\\hosts");
    }
    #[cfg(not(target_os = "windows"))]
    {
        wine_prefix.join("drive_c/windows/system32/drivers/etc/hosts")
    }
}

pub fn read_hosts_entries(wine_prefix: &Path) -> Vec<String> {
    let path = get_hosts_path(wine_prefix);
    let Ok(content) = fs::read_to_string(path) else {
        return Vec::new();
    };
    content
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect()
}

pub fn add_host_block(wine_prefix: &Path, domain: &str) -> std::io::Result<()> {
    let domain = domain.trim();
    if domain.is_empty() {
        return Ok(());
    }
    let path = get_hosts_path(wine_prefix);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let existing = fs::read_to_string(&path).unwrap_or_default();
    let entry = format!("0.0.0.0 {}", domain);
    if existing.lines().any(|l| l.trim() == entry) {
        return Ok(());
    }
    let mut out = existing;
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&entry);
    out.push('\n');
    fs::write(path, out)
}

pub fn remove_host_block(wine_prefix: &Path, line_to_remove: &str) -> std::io::Result<()> {
    let path = get_hosts_path(wine_prefix);
    let existing = fs::read_to_string(&path).unwrap_or_default();
    let filtered: Vec<&str> = existing
        .lines()
        .filter(|l| l.trim() != line_to_remove.trim())
        .collect();
    let mut out = filtered.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    fs::write(path, out)
}

fn read_file_stamp(meta: &fs::Metadata) -> FileStamp {
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    FileStamp {
        size: meta.len(),
        mtime_ms,
    }
}

/// Walks all files under `drive_c` (on Wine) or bounded plugin/data folders
/// (on native Windows), plus symlinked `Documents`/`Music` user folders.
pub fn walk_prefix_files(drive_c: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if !drive_c.is_dir() {
        return out;
    }

    #[cfg(target_os = "windows")]
    {
        const WIN_SKIP_DIRS: &[&str] = &[
            "temp",
            "cache",
            "caches",
            "microsoft",
            "packages",
            "google",
            "mozilla",
            "crashdumps",
            "inetcache",
            "windows",
            "winsxs",
            "node_modules",
            ".git",
        ];
        let mut roots: Vec<PathBuf> = vec![
            drive_c.join("Program Files\\Common Files\\VST3"),
            drive_c.join("Program Files\\Common Files\\CLAP"),
            drive_c.join("Program Files\\VSTPlugins"),
            drive_c.join("Program Files\\Steinberg\\VSTPlugins"),
            drive_c.join("Program Files (x86)\\Common Files\\VST3"),
            drive_c.join("Program Files (x86)\\Common Files\\CLAP"),
            drive_c.join("Program Files (x86)\\VSTPlugins"),
            drive_c.join("Program Files (x86)\\Steinberg\\VSTPlugins"),
            drive_c.join("ProgramData"),
            drive_c.join("Users\\Public\\Documents"),
        ];
        if let Ok(ad) = std::env::var("APPDATA") {
            roots.push(PathBuf::from(ad));
        }
        if let Ok(lad) = std::env::var("LOCALAPPDATA") {
            roots.push(PathBuf::from(lad));
        }
        if let Ok(up) = std::env::var("USERPROFILE") {
            let up_p = PathBuf::from(up);
            roots.push(up_p.join("Documents"));
            roots.push(up_p.join("Music"));
        }
        for root in roots {
            if !root.is_dir() {
                continue;
            }
            let walker = WalkDir::new(&root).into_iter().filter_entry(|e| {
                if e.depth() == 0 {
                    return true;
                }
                if e.file_type().is_dir() {
                    let name = e.file_name().to_string_lossy().to_lowercase();
                    return !WIN_SKIP_DIRS.contains(&name.as_str());
                }
                true
            });
            for entry in walker.filter_map(|e| e.ok()) {
                let p = entry.path();
                if p.is_file() {
                    out.push(p.to_path_buf());
                }
            }
        }
        return out;
    }

    #[cfg(not(target_os = "windows"))]
    {
        for entry in WalkDir::new(drive_c).into_iter().filter_map(|e| e.ok()) {
            let p = entry.path();
            if p.is_file() {
                out.push(p.to_path_buf());
            }
        }

        let home_real = std::env::var("HOME")
            .ok()
            .and_then(|h| fs::canonicalize(h).ok());
        const SKIP_DIRS: &[&str] = &[
            ".git",
            "node_modules",
            "target",
            "programando",
            "venv",
            ".venv",
            "__pycache__",
            "build",
            "dist",
        ];
        for u in get_wine_users(drive_c) {
            let u_dir = drive_c.join("users").join(&u);
            let Ok(entries) = fs::read_dir(&u_dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let sub = entry.path();
                let sub_name = sub
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_lowercase();
                // Only follow Documents / Music symlinks (where VST presets live), never Downloads/Videos/Pictures/Desktop.
                if !matches!(sub_name.as_str(), "documents" | "music") {
                    continue;
                }
                let is_link = fs::symlink_metadata(&sub)
                    .map(|m| m.file_type().is_symlink())
                    .unwrap_or(false);
                if !is_link || !sub.is_dir() {
                    continue;
                }
                let Ok(real_target) = fs::canonicalize(&sub) else {
                    continue;
                };
                if home_real.as_deref() == Some(real_target.as_path()) {
                    continue;
                }
                let walker = WalkDir::new(&real_target)
                    .max_depth(12)
                    .into_iter()
                    .filter_entry(|e| {
                        if e.depth() == 0 {
                            return true;
                        }
                        let name = e.file_name().to_string_lossy().to_lowercase();
                        !SKIP_DIRS.contains(&name.as_str())
                    });
                for e in walker.filter_map(|e| e.ok()) {
                    let p = e.path();
                    if p.is_file() {
                        if let Ok(rel) = p.strip_prefix(&real_target) {
                            out.push(sub.join(rel));
                        }
                    }
                }
            }
        }
        out
    }
}

fn snapshot_registry_sections(wine_prefix: &Path) -> HashMap<String, HashSet<String>> {
    let mut map: HashMap<String, HashSet<String>> = HashMap::new();
    for (reg_name, default_hive) in [
        ("user.reg", "HKEY_CURRENT_USER"),
        ("system.reg", "HKEY_LOCAL_MACHINE"),
    ] {
        let p = wine_prefix.join(reg_name);
        let Ok(content) = fs::read_to_string(p) else {
            continue;
        };
        let mut current_key = String::new();
        let mut pending_entry: Option<String> = None;
        let flush_pending = |map: &mut HashMap<String, HashSet<String>>,
                             key: &str,
                             pending: &mut Option<String>| {
            if let Some(entry) = pending.take() {
                if !key.is_empty() && !entry.is_empty() {
                    map.entry(key.to_string()).or_default().insert(entry);
                }
            }
        };
        for line in content.lines() {
            let t = line.trim();
            if let Some(buf) = pending_entry.as_mut() {
                buf.push_str("\r\n");
                buf.push_str(line.trim_end_matches('\r'));
                if !t.ends_with('\\') {
                    flush_pending(&mut map, &current_key, &mut pending_entry);
                }
                continue;
            }
            if t.starts_with('[') && t.contains(']') {
                flush_pending(&mut map, &current_key, &mut pending_entry);
                let end = t.find(']').unwrap();
                let mut raw_sec = t[1..end].replace('/', "\\").trim().to_string();
                while raw_sec.contains("\\\\") {
                    raw_sec = raw_sec.replace("\\\\", "\\");
                }
                let full_sec = if raw_sec.starts_with("HKEY_") {
                    raw_sec
                } else {
                    format!("{}\\{}", default_hive, raw_sec)
                };
                current_key = format!("[{}]", full_sec);
                map.entry(current_key.clone()).or_default();
            } else if !t.is_empty()
                && !t.starts_with('#')
                && !t.starts_with(';')
                && !t.starts_with("\"#time\"=")
                && !current_key.is_empty()
            {
                if t.ends_with('\\') {
                    pending_entry = Some(line.trim_end_matches('\r').to_string());
                } else {
                    map.entry(current_key.clone())
                        .or_default()
                        .insert(t.to_string());
                }
            }
        }
        flush_pending(&mut map, &current_key, &mut pending_entry);
    }
    map
}

pub fn take_prefix_snapshot(wine_prefix: &Path) -> PrefixSnapshot {
    let drive_c = get_drive_c_path(wine_prefix);
    let mut files = HashMap::new();
    for p in walk_prefix_files(&drive_c) {
        if should_ignore_snapshot_path(&p) {
            continue;
        }
        if let Ok(meta) = fs::metadata(&p) {
            files.insert(p.to_string_lossy().to_string(), read_file_stamp(&meta));
        }
    }
    let reg_sections = snapshot_registry_sections(wine_prefix);
    PrefixSnapshot {
        files,
        reg_sections,
    }
}

pub fn diff_prefix_snapshot(
    wine_prefix: &Path,
    before: &PrefixSnapshot,
) -> (Vec<(String, String, u64, bool)>, Vec<(String, String, bool)>) {
    let after = take_prefix_snapshot(wine_prefix);
    let mut files = Vec::new();
    for (path, stamp) in &after.files {
        let kind = match before.files.get(path) {
            None => Some("Nuevo"),
            Some(old) if old.size != stamp.size || old.mtime_ms != stamp.mtime_ms => {
                Some("Modificado")
            }
            _ => None,
        };
        if let Some(k) = kind {
            files.push((path.clone(), k.to_string(), stamp.size, true));
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));

    // Emit valid `.reg` sections: `[HKEY_...]` followed by new value lines.
    let mut section_names: Vec<&String> = after.reg_sections.keys().collect();
    section_names.sort();
    let mut reg = Vec::new();
    for sec in section_names {
        let after_vals = &after.reg_sections[sec];
        let before_vals = before.reg_sections.get(sec);
        let mut new_vals: Vec<&String> = after_vals
            .iter()
            .filter(|v| before_vals.map(|b| !b.contains(*v)).unwrap_or(true))
            .collect();
        if before_vals.is_none() || !new_vals.is_empty() {
            new_vals.sort();
            reg.push((sec.clone(), String::from("Nuevo"), true));
            for v in new_vals {
                reg.push((v.clone(), String::from("Nuevo"), true));
            }
        }
    }
    (files, reg)
}

pub fn inject_manual_dna(
    wine_prefix: &Path,
    product_name: &str,
    files: Vec<String>,
    reg_lines: Vec<String>,
) -> std::io::Result<()> {
    let clean = clean_stem(product_name);
    let ts = unix_now();
    let tracker_dir = tracker_dir(wine_prefix);
    let mut receipt_path = tracker_dir.join(format!("{}_manual_{}.json", clean, ts));
    let mut seq = 1u32;
    while receipt_path.exists() {
        receipt_path = tracker_dir.join(format!("{}_manual_{}_{}.json", clean, ts, seq));
        seq += 1;
    }
    let receipt = Receipt {
        installer: format!("Manual DNA: {}", product_name),
        installed_at: serde_json::json!(ts),
        new_files: files,
        reg_lines_count: reg_lines.len(),
        reg_diff: reg_lines,
        source_repo: None,
        source_updated_at: None,
    };
    atomic_write_json(&receipt_path, &receipt)
}

pub fn run_wine_tool(wine_prefix: &Path, tool: &str) -> Result<(), String> {
    Command::new(wine_bin())
        .env("WINEPREFIX", wine_prefix)
        .env("WINEDEBUG", "-all")
        .arg(tool)
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn run_standalone_exe(wine_prefix: &Path, exe_path: &Path) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        let _ = wine_prefix;
        let mut cmd = Command::new(exe_path);
        if let Some(parent) = exe_path.parent() {
            cmd.current_dir(parent);
        }
        cmd.spawn().map_err(|e| e.to_string())?;
        return Ok(());
    }
    #[cfg(not(target_os = "windows"))]
    {
        let mut cmd = Command::new(wine_bin());
        cmd.env("WINEPREFIX", wine_prefix)
            .env("WINEDEBUG", "-all")
            .arg(exe_path);
        if let Some(parent) = exe_path.parent() {
            cmd.current_dir(parent);
        }
        cmd.spawn().map_err(|e| e.to_string())?;
        Ok(())
    }
}

pub fn kill_wineserver(wine_prefix: &Path) -> Result<(), String> {
    Command::new(wineserver_bin())
        .env("WINEPREFIX", wine_prefix)
        .arg("-k")
        .status()
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn create_linux_bridge(wine_prefix: &Path, source: &Path, fmt: &str) -> Result<PathBuf, String> {
    let home = std::env::var("HOME").unwrap_or_else(|_| String::from("."));
    let dest_dir = match fmt.to_uppercase().as_str() {
        "VST3" => PathBuf::from(&home).join(".vst3"),
        "CLAP" => PathBuf::from(&home).join(".clap"),
        _ => PathBuf::from(&home).join(".vst"),
    };
    fs::create_dir_all(&dest_dir).map_err(|e| e.to_string())?;
    let fname = source.file_name().ok_or("Nombre inválido")?;
    let link_path = dest_dir.join(fname);
    if link_path.exists() || fs::symlink_metadata(&link_path).is_ok() {
        safe_remove_path(&link_path).map_err(|e| e.to_string())?;
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(source, &link_path).map_err(|e| e.to_string())?;

    let bridges_path = wine_prefix.join(".vst_tracker/bridges.json");
    let mut map: HashMap<String, String> = fs::read_to_string(&bridges_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    map.insert(
        link_path.to_string_lossy().to_string(),
        source.to_string_lossy().to_string(),
    );
    let _ = atomic_write_json(&bridges_path, &map);
    Ok(link_path)
}

pub fn run_winetricks(wine_prefix: &Path, packages: &[&str]) -> Result<(), String> {
    if packages.is_empty() {
        return Ok(());
    }
    Command::new("winetricks")
        .env("WINEPREFIX", wine_prefix)
        .arg("-q")
        .args(packages)
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn import_hosts_from_file(wine_prefix: &Path, file_path: &Path) -> Result<usize, String> {
    let content = fs::read_to_string(file_path).map_err(|e| e.to_string())?;
    let mut count = 0;
    for line in content.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') || t.starts_with("REM ") || t.starts_with("::") {
            continue;
        }
        // Extract domain tokens from lines like "0.0.0.0 domain.com" or "echo 127.0.0.1 domain.com >> ..."
        for tok in t.split_whitespace() {
            let clean = tok.trim_matches(|c| c == '"' || c == '\'' || c == ';');
            if clean.contains('.')
                && !clean.starts_with("127.")
                && !clean.starts_with("0.")
                && !clean.contains('\\')
                && !clean.contains('/')
                && !clean.ends_with(".bat")
                && !clean.ends_with(".cmd")
            {
                if add_host_block(wine_prefix, clean).is_ok() {
                    count += 1;
                }
            }
        }
    }
    Ok(count)
}

pub fn is_offline_mode(wine_prefix: &Path) -> bool {
    let path = get_hosts_path(wine_prefix);
    fs::read_to_string(path)
        .map(|c| c.contains("# INSTRUMENTARIUM_OFFLINE"))
        .unwrap_or(false)
}

pub fn set_offline_mode(wine_prefix: &Path, enable: bool) -> std::io::Result<()> {
    let path = get_hosts_path(wine_prefix);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let existing = fs::read_to_string(&path).unwrap_or_default();
    let mut lines: Vec<&str> = existing
        .lines()
        .filter(|l| !l.contains("INSTRUMENTARIUM_OFFLINE"))
        .collect();
    if enable {
        lines.push("# INSTRUMENTARIUM_OFFLINE");
    }
    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    fs::write(path, out)
}

fn prefix_rules_path() -> PathBuf {
    app_data_dir().join("prefix_rules.json")
}

pub fn load_prefix_rules() -> Vec<PrefixRule> {
    fs::read_to_string(prefix_rules_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_prefix_rules(rules: &[PrefixRule]) {
    let _ = atomic_write_json(&prefix_rules_path(), &rules);
}

/// Shared local installation engine used by both the GUI queue and the MCP server.
/// Supports `.vstpack`/`.vstpack.zst`, `.exe`/`.msi` (with snapshot DNA tracking and
/// silent-mode auto-detection), `.vst3`/`.clap`/`.dll`, and compressed archives
/// (`.zip`, `.rar`, `.7z`, `.tar.*`).
pub fn install_local_path<F: FnMut(&str)>(
    wine_prefix: &Path,
    path: &Path,
    silent: bool,
    auto_bridge: bool,
    mut log: F,
) -> Result<String, String> {
    install_local_path_dyn(wine_prefix, path, silent, auto_bridge, &mut log)
}

fn install_local_path_dyn(
    wine_prefix: &Path,
    path: &Path,
    silent: bool,
    auto_bridge: bool,
    log: &mut dyn FnMut(&str),
) -> Result<String, String> {
    if !path.exists() {
        return Err(format!("Ruta no encontrada: {}", path.display()));
    }
    let item_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("archivo")
        .to_string();
    let lower = path.to_string_lossy().to_lowercase();
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_lowercase();

    if ext == "vstpack" || lower.ends_with(".vstpack.zst") {
        log("Restaurando paquete de migración .vstpack...");
        crate::pack::restore_vstpack(path, wine_prefix)?;
        return Ok(String::from("✓ Stack Restaurado"));
    }

    if ["zip", "rar", "7z", "tar", "gz", "xz", "bz2", "tgz"].contains(&ext.as_str()) {
        let tmp_dir = effective_temp_dir().join(format!(
            "instr_arch_{}_{}",
            std::process::id(),
            unix_now()
        ));
        log(&format!("Extrayendo archivo comprimido {}...", item_name));
        extract_archive(path, &tmp_dir)?;
        let mut found = Vec::new();
        for entry in WalkDir::new(&tmp_dir).into_iter().filter_map(|e| e.ok()) {
            let p = entry.path();
            let p_ext = p
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_lowercase();
            let p_lower = p.to_string_lossy().to_lowercase();
            if p_lower.ends_with(".vstpack.zst")
                || (p.is_file()
                    && ["exe", "msi", "dll", "clap", "vstpack"].contains(&p_ext.as_str()))
                || p_ext == "vst3"
            {
                found.push(p.to_path_buf());
            }
        }
        let mut ok_count = 0usize;
        let mut last_err = None;
        for f in found {
            match install_local_path_dyn(wine_prefix, &f, silent, auto_bridge, log) {
                Ok(_) => ok_count += 1,
                Err(e) => {
                    log(&format!("Error instalando {}: {}", f.display(), e));
                    last_err = Some(e);
                }
            }
        }
        let _ = safe_remove_path(&tmp_dir);
        if ok_count == 0 {
            return Err(last_err.unwrap_or_else(|| {
                String::from("No se encontraron instaladores ni plugins dentro del archivo")
            }));
        }
        return Ok(format!("✓ {} item(s) instalados desde archivo", ok_count));
    }

    if ext == "exe" || ext == "msi" {
        log("Tomando snapshot del prefijo antes de instalar...");
        let before = take_prefix_snapshot(wine_prefix);
        let cwd = path.parent();
        let is_windows = cfg!(target_os = "windows");

        let make_cmd = |silent_args: &[&str]| -> Command {
            let mut cmd = if is_windows {
                if ext == "msi" {
                    let mut c = Command::new("msiexec");
                    c.arg("/i").arg(path);
                    c
                } else {
                    Command::new(path)
                }
            } else {
                let mut c = Command::new(wine_bin());
                c.env("WINEPREFIX", wine_prefix).env("WINEDEBUG", "-all");
                if ext == "msi" {
                    c.arg("msiexec").arg("/i").arg(path);
                } else {
                    c.arg(path);
                }
                c
            };
            for a in silent_args {
                cmd.arg(a);
            }
            if let Some(dir) = cwd {
                cmd.current_dir(dir);
            }
            cmd
        };

        let status = if silent {
            let flags: &[&str] = if ext == "msi" {
                log("Instalador MSI detectado. Flags: /qn");
                &["/qn"]
            } else {
                let kind = detect_installer_type(path);
                let args = kind.silent_args();
                log(&format!(
                    "Firma detectada: {}. Flags: {}",
                    kind.label(),
                    args.join(" ")
                ));
                args
            };
            let s = make_cmd(flags).status().map_err(|e| e.to_string())?;
            if !s.success() {
                log(&format!(
                    "Instalación silenciosa falló ({}). Reintentando en modo interactivo...",
                    s
                ));
                make_cmd(&[]).status().map_err(|e| e.to_string())?
            } else {
                s
            }
        } else {
            log(&format!("Lanzando instalador interactivo: {}", item_name));
            make_cmd(&[]).status().map_err(|e| e.to_string())?
        };

        sync_wineserver(wine_prefix);
        let (new_files, reg) = diff_prefix_snapshot(wine_prefix, &before);
        let file_paths: Vec<String> = new_files.into_iter().map(|(p, _, _, _)| p).collect();
        let reg_lines: Vec<String> = reg.into_iter().map(|(r, _, _)| r).collect();
        if !file_paths.is_empty() || !reg_lines.is_empty() {
            let stem = clean_stem(path.file_stem().and_then(|s| s.to_str()).unwrap_or("installer"));
            let receipt_path =
                tracker_dir(wine_prefix).join(format!("{}_{}_{}.json", stem, ext, unix_now()));
            let receipt = Receipt {
                installer: item_name,
                installed_at: serde_json::json!(unix_now()),
                new_files: file_paths.clone(),
                reg_lines_count: reg_lines.len(),
                reg_diff: reg_lines.clone(),
                source_repo: None,
                source_updated_at: None,
            };
            let _ = atomic_write_json(&receipt_path, &receipt);
            log(&format!(
                "Recibo guardado: {} archivos, {} claves de registro",
                file_paths.len(),
                reg_lines.len()
            ));
        }
        if status.success() {
            return Ok(String::from("✓ Completado"));
        }
        return Err(format!("Código: {}", status));
    }

    let drive_c = get_drive_c_path(wine_prefix);
    let dest_dir = match ext.as_str() {
        "vst3" => drive_c.join("Program Files/Common Files/VST3"),
        "clap" => drive_c.join("Program Files/Common Files/CLAP"),
        "dll" => drive_c.join("Program Files/VSTPlugins"),
        _ => return Err(format!("Formato no soportado: .{}", ext)),
    };
    fs::create_dir_all(&dest_dir).map_err(|e| e.to_string())?;
    let dest = dest_dir.join(path.file_name().unwrap_or_default());
    if dest.exists() {
        safe_remove_path(&dest).map_err(|e| e.to_string())?;
    }
    if path.is_dir() {
        for entry in WalkDir::new(path).into_iter().filter_map(|e| e.ok()) {
            let p = entry.path();
            let rel = p.strip_prefix(path).map_err(|e| e.to_string())?;
            let target = dest.join(rel);
            if p.is_dir() {
                fs::create_dir_all(&target).map_err(|e| e.to_string())?;
            } else {
                fs::copy(p, &target).map_err(|e| e.to_string())?;
            }
        }
    } else {
        fs::copy(path, &dest).map_err(|e| e.to_string())?;
    }

    let stem = clean_stem(path.file_stem().and_then(|s| s.to_str()).unwrap_or("plugin"));
    let receipt_tag = if ext == "dll" { "vst2" } else { ext.as_str() };
    let receipt_path =
        tracker_dir(wine_prefix).join(format!("{}_{}_{}.json", stem, receipt_tag, unix_now()));
    let mut tracked_files = Vec::new();
    if dest.is_dir() {
        for entry in WalkDir::new(&dest).into_iter().filter_map(|e| e.ok()) {
            let p = entry.path();
            if p.is_file() {
                tracked_files.push(p.to_string_lossy().to_string());
            }
        }
        if tracked_files.is_empty() {
            tracked_files.push(dest.to_string_lossy().to_string());
        }
    } else {
        tracked_files.push(dest.to_string_lossy().to_string());
    }
    let receipt = Receipt {
        installer: item_name,
        installed_at: serde_json::json!(unix_now()),
        new_files: tracked_files,
        reg_lines_count: 0,
        reg_diff: Vec::new(),
        source_repo: None,
        source_updated_at: None,
    };
    atomic_write_json(&receipt_path, &receipt).map_err(|e| e.to_string())?;
    #[cfg(not(target_os = "windows"))]
    if auto_bridge {
        let _ = create_linux_bridge(wine_prefix, &dest, &ext);
    }
    #[cfg(target_os = "windows")]
    let _ = auto_bridge;
    Ok(format!("✓ {} Instalado", ext.to_uppercase()))
}
