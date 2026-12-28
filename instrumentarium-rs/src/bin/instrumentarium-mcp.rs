use instrumentarium_rs::github::{
    catalog_entry_status, create_vault_repo, download_and_install_from_repo, fetch_repo_catalog,
    normalize_repo_spec, set_runtime_token, upload_products_to_repo, CatalogInstallStatus,
    GhCatalogEntry,
};
use instrumentarium_rs::models::{AppConfig, ExportFormat, PluginProduct, PrefixRule};
use instrumentarium_rs::pack::{
    export_vstpack_with_options, inspect_vstpack_full, merge_vstpacks, restore_vstpack,
};
use instrumentarium_rs::scanner::{
    build_receipt_index, config_path, detect_wine_prefix, detect_wine_runtime,
    discover_wine_prefixes, format_size, load_all_receipts, load_app_config,
    receipts_for_product_indexed, save_app_config, scan_installed_plugins, scan_standalone_apps,
};
use instrumentarium_rs::tools::{
    add_host_block, create_linux_bridge, diff_prefix_snapshot, effective_temp_dir,
    get_drive_c_path, import_hosts_from_file, inject_manual_dna, install_local_path,
    is_offline_mode, is_windows_admin, kill_wineserver, load_prefix_rules, read_hosts_entries,
    remove_host_block, run_standalone_exe, run_winetricks, safe_remove_path, safe_remove_within,
    save_prefix_rules, set_custom_temp_dir, set_offline_mode, take_prefix_snapshot, tracker_dir,
    PrefixSnapshot,
};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

#[derive(Default)]
pub struct McpState {
    pub active_snapshot: Option<PrefixSnapshot>,
}

fn resolve_prefix(cfg: &AppConfig) -> PathBuf {
    if cfg!(target_os = "windows") {
        return get_drive_c_path(Path::new(""));
    }
    cfg.last_prefix
        .as_ref()
        .filter(|p| Path::new(p).exists())
        .map(PathBuf::from)
        .unwrap_or_else(detect_wine_prefix)
}

fn parse_export_format(s: Option<&str>) -> ExportFormat {
    match s.unwrap_or("zstd3").to_lowercase().as_str() {
        "zstd10" => ExportFormat::Zstd10,
        "zstd19" => ExportFormat::Zstd19,
        "zip" => ExportFormat::Zip,
        "store" => ExportFormat::Store,
        _ => ExportFormat::Zstd3,
    }
}

fn ok_result(payload: Value) -> Value {
    let text = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string());
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": false
    })
}

fn err_result(msg: impl Into<String>) -> Value {
    json!({
        "content": [{ "type": "text", "text": msg.into() }],
        "isError": true
    })
}

fn tools_schema() -> Value {
    json!([
        // --- Sistema y Configuración (5) ---
        {
            "name": "get_system_info",
            "description": "Returns OS, active prefix/drive_c path, admin status, Wine runtime, installed plugin count, sources count, config path, and effective temp directory.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        },
        {
            "name": "get_config",
            "description": "Returns Instrumentarium configuration (masks github_token as has_github_token boolean).",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        },
        {
            "name": "set_config",
            "description": "Updates Instrumentarium configuration fields (silent_mode, auto_bridge, temp_dir, github_token, last_prefix) and applies runtime overrides immediately.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "silent_mode": { "type": "boolean" },
                    "auto_bridge": { "type": "boolean" },
                    "temp_dir": { "type": ["string", "null"], "description": "Custom temp directory path, or null/empty to reset to OS default." },
                    "github_token": { "type": ["string", "null"], "description": "GitHub Personal Access Token for private repos without gh CLI, or null/empty to clear." },
                    "last_prefix": { "type": "string" }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "list_wine_prefixes",
            "description": "Discovers available Wine prefixes (or returns C:\\ on native Windows).",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        },
        {
            "name": "set_active_prefix",
            "description": "Changes and persists the active Wine prefix directory.",
            "inputSchema": {
                "type": "object",
                "properties": { "prefix_path": { "type": "string" } },
                "required": ["prefix_path"],
                "additionalProperties": false
            }
        },
        // --- Plugins, ADN y Standalone (10) ---
        {
            "name": "list_installed_plugins",
            "description": "Lists installed VST3/VST2/CLAP/Standalone plugins with optional text, format, or source repository filters.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Optional case-insensitive filter matched against name, vendor, or format." },
                    "format": { "type": "string", "description": "Optional format filter (VST3, VST2, CLAP, Standalone)." },
                    "source": { "type": "string", "description": "Optional source repo filter (owner/repo) or 'local'." }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "get_plugin_details",
            "description": "Returns full details (files, formats, size, bundle info, DNA receipts, and registry lines) for an installed plugin.",
            "inputSchema": {
                "type": "object",
                "properties": { "name": { "type": "string", "description": "Plugin name (case-insensitive)." } },
                "required": ["name"],
                "additionalProperties": false
            }
        },
        {
            "name": "delete_plugin",
            "description": "Deletes an installed plugin's files and associated DNA receipts inside allowed paths. Requires confirm=true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "confirm": { "type": "boolean", "description": "Must be true to actually delete files." }
                },
                "required": ["name", "confirm"],
                "additionalProperties": false
            }
        },
        {
            "name": "list_standalone_apps",
            "description": "Lists standalone audio executables detected inside Program Files / Program Files (x86).",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        },
        {
            "name": "launch_standalone",
            "description": "Launches a standalone executable by detected app name or direct file path.",
            "inputSchema": {
                "type": "object",
                "properties": { "name_or_path": { "type": "string" } },
                "required": ["name_or_path"],
                "additionalProperties": false
            }
        },
        {
            "name": "create_linux_bridge",
            "description": "Creates symlinks in ~/.vst3, ~/.vst, or ~/.clap pointing to a plugin's binaries (Linux/Wine only).",
            "inputSchema": {
                "type": "object",
                "properties": { "name": { "type": "string", "description": "Installed plugin name." } },
                "required": ["name"],
                "additionalProperties": false
            }
        },
        {
            "name": "capture_snapshot_start",
            "description": "Starts manual DNA tracking by taking a baseline snapshot of files and registry in memory.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        },
        {
            "name": "capture_snapshot_finish",
            "description": "Computes diff against the active snapshot. Optionally injects captured DNA into a receipt when inject=true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target_product_name": { "type": "string" },
                    "inject": { "type": "boolean", "description": "If true, writes captured files and registry lines to a manual DNA receipt." }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "inject_manual_dna",
            "description": "Directly injects a manual DNA receipt associating files and registry lines with a product name.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "product_name": { "type": "string" },
                    "files": { "type": "array", "items": { "type": "string" } },
                    "reg_lines": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["product_name", "files", "reg_lines"],
                "additionalProperties": false
            }
        },
        {
            "name": "remove_receipt",
            "description": "Removes a specific DNA receipt JSON file by basename from the tracker directory.",
            "inputSchema": {
                "type": "object",
                "properties": { "filename": { "type": "string", "description": "Receipt JSON filename (no path separators)." } },
                "required": ["filename"],
                "additionalProperties": false
            }
        },
        // --- Instalación Local y VSTPacks (5) ---
        {
            "name": "install_local_file",
            "description": "Installs a local .exe, .msi, .vst3, .dll, .clap, .vstpack, .vstpack.zst, or archive (.zip, .rar, .7z, .tar.*).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "silent": { "type": "boolean", "description": "Defaults to app config silent_mode." },
                    "auto_bridge": { "type": "boolean", "description": "Defaults to app config auto_bridge." }
                },
                "required": ["path"],
                "additionalProperties": false
            }
        },
        {
            "name": "export_vstpack",
            "description": "Exports one or more installed plugins into a local .vstpack or .vstpack.zst archive.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "names": { "type": "array", "items": { "type": "string" } },
                    "output_path": { "type": "string" },
                    "format": { "type": "string", "description": "zstd3 (default), zstd10, zstd19, zip, or store." }
                },
                "required": ["names", "output_path"],
                "additionalProperties": false
            }
        },
        {
            "name": "inspect_vstpack",
            "description": "Inspects manifest, file list, sizes, and registry lines inside a .vstpack or .vstpack.zst archive without installing it.",
            "inputSchema": {
                "type": "object",
                "properties": { "pack_path": { "type": "string" } },
                "required": ["pack_path"],
                "additionalProperties": false
            }
        },
        {
            "name": "restore_vstpack",
            "description": "Restores a local .vstpack or .vstpack.zst archive into the active Wine prefix or native Windows system.",
            "inputSchema": {
                "type": "object",
                "properties": { "pack_path": { "type": "string" } },
                "required": ["pack_path"],
                "additionalProperties": false
            }
        },
        {
            "name": "merge_vstpacks",
            "description": "Merges multiple .vstpack/.vstpack.zst archives into a single consolidated .vstpack archive.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "sources": { "type": "array", "items": { "type": "string" } },
                    "output_path": { "type": "string" }
                },
                "required": ["sources", "output_path"],
                "additionalProperties": false
            }
        },
        // --- Sources Git / GitHub (7) ---
        {
            "name": "list_sources",
            "description": "Lists configured GitHub source repositories.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        },
        {
            "name": "add_source",
            "description": "Adds a GitHub repository (URL or owner/repo) to Instrumentarium sources.",
            "inputSchema": {
                "type": "object",
                "properties": { "repo": { "type": "string" } },
                "required": ["repo"],
                "additionalProperties": false
            }
        },
        {
            "name": "remove_source",
            "description": "Removes a GitHub repository from Instrumentarium sources.",
            "inputSchema": {
                "type": "object",
                "properties": { "repo": { "type": "string" } },
                "required": ["repo"],
                "additionalProperties": false
            }
        },
        {
            "name": "create_source_repo",
            "description": "Creates a new GitHub vault repository via gh CLI, initializes the vstpack-vault release, and adds it to sources.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "private": { "type": "boolean" },
                    "description": { "type": "string" }
                },
                "required": ["name"],
                "additionalProperties": false
            }
        },
        {
            "name": "get_source_catalog",
            "description": "Fetches the catalog of .vstpack/.vstpack.zst packages available in a GitHub source repository.",
            "inputSchema": {
                "type": "object",
                "properties": { "repo": { "type": "string" } },
                "required": ["repo"],
                "additionalProperties": false
            }
        },
        {
            "name": "install_from_source",
            "description": "Downloads (and optionally installs/updates) plugins from a GitHub source repository.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo": { "type": "string" },
                    "names": { "type": "array", "items": { "type": "string" } },
                    "only_missing": { "type": "boolean" },
                    "only_updates": { "type": "boolean", "description": "When true, process only entries with a newer remote version/timestamp." },
                    "include_updates": { "type": "boolean", "description": "When only_missing is true, also include updates (default true)." },
                    "install_after": { "type": "boolean", "description": "Default true; set false to only download." },
                    "download_dir": { "type": "string", "description": "Optional directory to keep downloaded archives." }
                },
                "required": ["repo"],
                "additionalProperties": false
            }
        },
        {
            "name": "check_source_updates",
            "description": "Checks one GitHub source (or all configured sources if repo is omitted) for plugins with newer remote versions or timestamps.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo": { "type": "string", "description": "Optional GitHub repo URL or owner/repo." }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "upload_to_source",
            "description": "Exports selected local plugins to .vstpack/.vstpack.zst (auto-splitting >1.85 GB) and uploads them to a GitHub source repository.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo": { "type": "string" },
                    "names": { "type": "array", "items": { "type": "string" } },
                    "format": { "type": "string", "description": "zstd3 (default), zstd10, zstd19, zip, or store." },
                    "group_bundles": { "type": "boolean" }
                },
                "required": ["repo", "names"],
                "additionalProperties": false
            }
        },
        // --- Herramientas Wine / Hosts / Reglas (4) ---
        {
            "name": "manage_hosts",
            "description": "Manages the prefix/system hosts file and offline mode.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "add", "remove", "import_file", "set_offline"] },
                    "domain_or_line": { "type": "string" },
                    "file_path": { "type": "string" },
                    "offline": { "type": "boolean" }
                },
                "required": ["action"],
                "additionalProperties": false
            }
        },
        {
            "name": "manage_prefix_rules",
            "description": "Manages per-application Wine prefix rules.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "add", "remove"] },
                    "app_pattern": { "type": "string" },
                    "prefix_path": { "type": "string" },
                    "index": { "type": "integer" }
                },
                "required": ["action"],
                "additionalProperties": false
            }
        },
        {
            "name": "run_winetricks",
            "description": "Installs Winetricks packages into the active Wine prefix (Linux/Wine only).",
            "inputSchema": {
                "type": "object",
                "properties": { "packages": { "type": "array", "items": { "type": "string" } } },
                "required": ["packages"],
                "additionalProperties": false
            }
        },
        {
            "name": "kill_wineserver",
            "description": "Terminates running Wine processes for the active prefix (wineserver -k; Linux/Wine only).",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        }
    ])
}

fn call_tool(name: &str, args: &Value, state: &mut McpState) -> Value {
    let mut cfg = load_app_config();
    let prefix = resolve_prefix(&cfg);

    match name {
        // --- Sistema y Configuración ---
        "get_system_info" => {
            let products = scan_installed_plugins(&prefix);
            ok_result(json!({
                "os": std::env::consts::OS,
                "arch": std::env::consts::ARCH,
                "prefix": prefix.to_string_lossy(),
                "drive_c": get_drive_c_path(&prefix).to_string_lossy(),
                "is_admin": is_windows_admin(),
                "wine_runtime": detect_wine_runtime(),
                "plugin_count": products.len(),
                "sources_count": cfg.sources.len(),
                "config_path": config_path().to_string_lossy(),
                "temp_dir": effective_temp_dir().to_string_lossy()
            }))
        }
        "get_config" => ok_result(json!({
            "silent_mode": cfg.silent_mode,
            "auto_bridge": cfg.auto_bridge,
            "last_prefix": cfg.last_prefix,
            "last_github_repo": cfg.last_github_repo,
            "sources": cfg.sources,
            "theme_mode": cfg.theme_mode,
            "ui_scale": cfg.ui_scale,
            "has_github_token": cfg.github_token.is_some(),
            "temp_dir": cfg.temp_dir,
            "effective_temp_dir": effective_temp_dir().to_string_lossy(),
            "config_path": config_path().to_string_lossy()
        })),
        "set_config" => {
            if let Some(v) = args.get("silent_mode").and_then(Value::as_bool) {
                cfg.silent_mode = v;
            }
            if let Some(v) = args.get("auto_bridge").and_then(Value::as_bool) {
                cfg.auto_bridge = v;
            }
            if let Some(v) = args.get("last_prefix").and_then(Value::as_str) {
                cfg.last_prefix = Some(v.to_string());
            }
            if let Some(v) = args.get("temp_dir") {
                let next = v
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                set_custom_temp_dir(next.as_ref().map(PathBuf::from));
                cfg.temp_dir = next;
            }
            if let Some(v) = args.get("github_token") {
                let next = v
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                set_runtime_token(next.clone());
                cfg.github_token = next;
            }
            save_app_config(&cfg);
            ok_result(json!({
                "updated": true,
                "silent_mode": cfg.silent_mode,
                "auto_bridge": cfg.auto_bridge,
                "last_prefix": cfg.last_prefix,
                "has_github_token": cfg.github_token.is_some(),
                "temp_dir": cfg.temp_dir,
                "effective_temp_dir": effective_temp_dir().to_string_lossy()
            }))
        }
        "list_wine_prefixes" => {
            let prefixes: Vec<String> = discover_wine_prefixes(&prefix)
                .into_iter()
                .map(|p| p.to_string_lossy().to_string())
                .collect();
            ok_result(json!({ "active": prefix.to_string_lossy(), "prefixes": prefixes }))
        }
        "set_active_prefix" => {
            let Some(p_str) = args.get("prefix_path").and_then(Value::as_str) else {
                return err_result("Missing required parameter: prefix_path");
            };
            let p = PathBuf::from(p_str);
            if !p.exists() {
                return err_result(format!("Prefix path does not exist: {}", p_str));
            }
            cfg.last_prefix = Some(p_str.to_string());
            save_app_config(&cfg);
            ok_result(json!({ "active_prefix": p_str }))
        }

        // --- Plugins, ADN y Standalone ---
        "list_installed_plugins" => {
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .map(|s| s.to_lowercase());
            let fmt_filter = args
                .get("format")
                .and_then(Value::as_str)
                .map(|s| s.to_lowercase());
            let src_filter = args
                .get("source")
                .and_then(Value::as_str)
                .map(|s| s.to_lowercase());

            let items: Vec<Value> = scan_installed_plugins(&prefix)
                .into_iter()
                .filter(|p| {
                    if let Some(q) = &query {
                        let hay = format!(
                            "{} {} {}",
                            p.name,
                            p.vendor,
                            p.formats.iter().cloned().collect::<Vec<_>>().join(" ")
                        )
                        .to_lowercase();
                        if !q.split_whitespace().all(|tok| hay.contains(tok)) {
                            return false;
                        }
                    }
                    if let Some(ff) = &fmt_filter {
                        if !p.formats.iter().any(|f| f.to_lowercase() == *ff) {
                            return false;
                        }
                    }
                    if let Some(sf) = &src_filter {
                        if sf == "local" {
                            if p.source_repo.is_some() {
                                return false;
                            }
                        } else if p.source_repo.as_deref().map(|s| s.to_lowercase())
                            != Some(sf.clone())
                        {
                            return false;
                        }
                    }
                    true
                })
                .map(|p| {
                    json!({
                        "name": p.name,
                        "vendor": p.vendor,
                        "version": p.version,
                        "formats": p.formats.into_iter().collect::<Vec<_>>(),
                        "size_bytes": p.size_bytes,
                        "size_human": format_size(p.size_bytes),
                        "bundle_name": p.bundle_name,
                        "bundle_size_bytes": p.bundle_size_bytes,
                        "source_repo": p.source_repo,
                        "tracked": p.tracked,
                        "receipt_count": p.receipt_count
                    })
                })
                .collect();
            ok_result(json!({ "count": items.len(), "plugins": items }))
        }
        "get_plugin_details" => {
            let Some(target_name) = args.get("name").and_then(Value::as_str) else {
                return err_result("Missing required parameter: name");
            };
            let products = scan_installed_plugins(&prefix);
            let Some(prod) = products
                .iter()
                .find(|p| p.name.eq_ignore_ascii_case(target_name))
            else {
                return err_result(format!("Plugin not found: {}", target_name));
            };
            let all_receipts = load_all_receipts(&prefix);
            let index = build_receipt_index(&all_receipts);
            let recs = receipts_for_product_indexed(prod, &all_receipts, &index);
            ok_result(json!({
                "name": prod.name,
                "vendor": prod.vendor,
                "version": prod.version,
                "formats": prod.formats.iter().cloned().collect::<Vec<_>>(),
                "size_bytes": prod.size_bytes,
                "size_human": format_size(prod.size_bytes),
                "bundle_name": prod.bundle_name,
                "bundle_size_bytes": prod.bundle_size_bytes,
                "source_repo": prod.source_repo,
                "files": prod.files.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>(),
                "reg_lines_count": prod.reg_lines.len(),
                "reg_lines": prod.reg_lines.iter().take(200).cloned().collect::<Vec<_>>(),
                "receipts": recs.iter().map(|r| json!({
                    "filename": r.filename,
                    "installer": r.data.installer,
                    "new_files_count": r.data.new_files.len(),
                    "reg_lines_count": r.data.reg_diff.len(),
                    "source_repo": r.data.source_repo
                })).collect::<Vec<_>>()
            }))
        }
        "delete_plugin" => {
            let Some(target_name) = args.get("name").and_then(Value::as_str) else {
                return err_result("Missing required parameter: name");
            };
            let confirm = args.get("confirm").and_then(Value::as_bool).unwrap_or(false);
            if !confirm {
                return err_result("Deletion aborted: pass confirm=true to delete this plugin.");
            }
            let products = scan_installed_plugins(&prefix);
            let Some(prod) = products
                .iter()
                .find(|p| p.name.eq_ignore_ascii_case(target_name))
            else {
                return err_result(format!("Plugin not found: {}", target_name));
            };
            let all_receipts = load_all_receipts(&prefix);
            let index = build_receipt_index(&all_receipts);
            let prod_recs = receipts_for_product_indexed(prod, &all_receipts, &index);
            let prod_rec_paths: HashSet<PathBuf> = prod_recs.iter().map(|r| r.path.clone()).collect();
            let shared_with: Vec<String> = products
                .iter()
                .filter(|other| !other.name.eq_ignore_ascii_case(&prod.name))
                .filter(|other| {
                    receipts_for_product_indexed(other, &all_receipts, &index)
                        .iter()
                        .any(|r| prod_rec_paths.contains(&r.path))
                })
                .map(|o| o.name.clone())
                .collect();

            let mut errors = Vec::new();
            for f in &prod.files {
                if let Err(e) = safe_remove_within(&prefix, f) {
                    errors.push(e);
                }
            }
            for r in &prod_recs {
                for nf in &r.data.new_files {
                    if let Err(e) = safe_remove_within(&prefix, Path::new(nf)) {
                        errors.push(e);
                    }
                }
                if let Err(e) = safe_remove_path(&r.path) {
                    errors.push(format!("{}: {}", r.path.display(), e));
                }
            }
            ok_result(json!({
                "deleted": prod.name,
                "receipts_removed": prod_recs.len(),
                "shared_suite_plugins_affected": shared_with,
                "errors": errors
            }))
        }
        "list_standalone_apps" => {
            let apps: Vec<Value> = scan_standalone_apps(&prefix)
                .into_iter()
                .map(|(n, p)| json!({ "name": n, "path": p.to_string_lossy() }))
                .collect();
            ok_result(json!({ "count": apps.len(), "apps": apps }))
        }
        "launch_standalone" => {
            let Some(query) = args.get("name_or_path").and_then(Value::as_str) else {
                return err_result("Missing required parameter: name_or_path");
            };
            let direct = PathBuf::from(query);
            let target_path = if direct.is_file() {
                direct
            } else {
                let apps = scan_standalone_apps(&prefix);
                let Some((_, found)) = apps
                    .into_iter()
                    .find(|(n, _)| n.eq_ignore_ascii_case(query) || n.to_lowercase().contains(&query.to_lowercase()))
                else {
                    return err_result(format!("Standalone app not found: {}", query));
                };
                found
            };
            match run_standalone_exe(&prefix, &target_path) {
                Ok(()) => ok_result(json!({ "launched": target_path.to_string_lossy() })),
                Err(e) => err_result(e),
            }
        }
        "create_linux_bridge" => {
            if cfg!(target_os = "windows") {
                return err_result("create_linux_bridge is only supported on Linux/Wine.");
            }
            let Some(target_name) = args.get("name").and_then(Value::as_str) else {
                return err_result("Missing required parameter: name");
            };
            let products = scan_installed_plugins(&prefix);
            let Some(prod) = products
                .iter()
                .find(|p| p.name.eq_ignore_ascii_case(target_name))
            else {
                return err_result(format!("Plugin not found: {}", target_name));
            };
            let mut links = Vec::new();
            for f in &prod.files {
                let fmt = if f.to_string_lossy().to_lowercase().contains("vst3") {
                    "VST3"
                } else if f.to_string_lossy().to_lowercase().contains("clap") {
                    "CLAP"
                } else {
                    "VST2"
                };
                match create_linux_bridge(&prefix, f, fmt) {
                    Ok(lp) => links.push(lp.to_string_lossy().to_string()),
                    Err(e) => return err_result(e),
                }
            }
            ok_result(json!({ "plugin": prod.name, "symlinks": links }))
        }
        "capture_snapshot_start" => {
            let snap = take_prefix_snapshot(&prefix);
            let file_count = snap.files.len();
            let reg_sections = snap.reg_sections.len();
            state.active_snapshot = Some(snap);
            ok_result(json!({
                "status": "snapshot_started",
                "baseline_files": file_count,
                "baseline_reg_sections": reg_sections
            }))
        }
        "capture_snapshot_finish" => {
            let Some(before) = state.active_snapshot.take() else {
                return err_result("No active snapshot. Call capture_snapshot_start first.");
            };
            let (files, reg) = diff_prefix_snapshot(&prefix, &before);
            let inject = args.get("inject").and_then(Value::as_bool).unwrap_or(false);
            let target_name = args
                .get("target_product_name")
                .and_then(Value::as_str)
                .unwrap_or("manual_capture")
                .to_string();
            let file_paths: Vec<String> = files.iter().map(|(p, _, _, _)| p.clone()).collect();
            let reg_lines: Vec<String> = reg.iter().map(|(l, _, _)| l.clone()).collect();
            if inject {
                if let Err(e) =
                    inject_manual_dna(&prefix, &target_name, file_paths.clone(), reg_lines.clone())
                {
                    return err_result(format!("Failed to inject DNA: {}", e));
                }
            }
            ok_result(json!({
                "injected": inject,
                "target_product_name": target_name,
                "files_count": file_paths.len(),
                "files": file_paths.iter().take(200).collect::<Vec<_>>(),
                "reg_lines_count": reg_lines.len(),
                "reg_lines": reg_lines.iter().take(200).collect::<Vec<_>>()
            }))
        }
        "inject_manual_dna" => {
            let Some(product_name) = args.get("product_name").and_then(Value::as_str) else {
                return err_result("Missing required parameter: product_name");
            };
            let files: Vec<String> = args
                .get("files")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect())
                .unwrap_or_default();
            let reg_lines: Vec<String> = args
                .get("reg_lines")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect())
                .unwrap_or_default();
            match inject_manual_dna(&prefix, product_name, files.clone(), reg_lines.clone()) {
                Ok(()) => ok_result(json!({
                    "product_name": product_name,
                    "files_count": files.len(),
                    "reg_lines_count": reg_lines.len()
                })),
                Err(e) => err_result(e.to_string()),
            }
        }
        "remove_receipt" => {
            let Some(filename) = args.get("filename").and_then(Value::as_str) else {
                return err_result("Missing required parameter: filename");
            };
            if filename.contains('/')
                || filename.contains('\\')
                || filename.contains("..")
                || !filename.ends_with(".json")
                || filename == "bridges.json"
            {
                return err_result("Invalid receipt filename (must be a .json basename).");
            }
            let path = tracker_dir(&prefix).join(filename);
            if !path.is_file() {
                return err_result(format!("Receipt not found: {}", filename));
            }
            match safe_remove_path(&path) {
                Ok(()) => ok_result(json!({ "removed": filename })),
                Err(e) => err_result(e.to_string()),
            }
        }

        // --- Instalación Local y VSTPacks ---
        "install_local_file" => {
            let Some(path_str) = args.get("path").and_then(Value::as_str) else {
                return err_result("Missing required parameter: path");
            };
            let silent = args
                .get("silent")
                .and_then(Value::as_bool)
                .unwrap_or(cfg.silent_mode);
            let auto_bridge = args
                .get("auto_bridge")
                .and_then(Value::as_bool)
                .unwrap_or(cfg.auto_bridge);
            let mut logs = Vec::new();
            let res = install_local_path(
                &prefix,
                Path::new(path_str),
                silent,
                auto_bridge,
                |msg| logs.push(msg.to_string()),
            );
            match res {
                Ok(status) => ok_result(json!({ "status": status, "logs": logs })),
                Err(e) => err_result(format!("{} (logs: {})", e, logs.join(" | "))),
            }
        }
        "export_vstpack" => {
            let Some(names_arr) = args.get("names").and_then(Value::as_array) else {
                return err_result("Missing required parameter: names");
            };
            let Some(out_str) = args.get("output_path").and_then(Value::as_str) else {
                return err_result("Missing required parameter: output_path");
            };
            let wanted: HashSet<String> = names_arr
                .iter()
                .filter_map(Value::as_str)
                .map(|s| s.to_lowercase())
                .collect();
            let selected: Vec<PluginProduct> = scan_installed_plugins(&prefix)
                .into_iter()
                .filter(|p| wanted.contains(&p.name.to_lowercase()))
                .collect();
            if selected.is_empty() {
                return err_result("No matching installed plugins found for 'names'");
            }
            let format = parse_export_format(args.get("format").and_then(Value::as_str));
            let out_path = PathBuf::from(out_str);
            match export_vstpack_with_options(&prefix, &selected, &out_path, format) {
                Ok(()) => ok_result(json!({
                    "output_path": out_path.to_string_lossy(),
                    "product_count": selected.len()
                })),
                Err(e) => err_result(e),
            }
        }
        "inspect_vstpack" => {
            let Some(pack_str) = args.get("pack_path").and_then(Value::as_str) else {
                return err_result("Missing required parameter: pack_path");
            };
            match inspect_vstpack_full(Path::new(pack_str)) {
                Ok(info) => ok_result(json!({
                    "manifest": info.manifest,
                    "file_count": info.files.len(),
                    "files": info.files.iter().take(200).map(|(n, sz, csz)| json!({
                        "name": n,
                        "size": sz,
                        "compressed_size": csz
                    })).collect::<Vec<_>>(),
                    "reg_lines_count": info.reg_lines.len()
                })),
                Err(e) => err_result(e),
            }
        }
        "restore_vstpack" => {
            let Some(pack_str) = args.get("pack_path").and_then(Value::as_str) else {
                return err_result("Missing required parameter: pack_path");
            };
            match restore_vstpack(Path::new(pack_str), &prefix) {
                Ok(n) => ok_result(json!({
                    "pack_path": pack_str,
                    "restored_files": n,
                    "prefix": prefix.to_string_lossy()
                })),
                Err(e) => err_result(e),
            }
        }
        "merge_vstpacks" => {
            let Some(sources_arr) = args.get("sources").and_then(Value::as_array) else {
                return err_result("Missing required parameter: sources");
            };
            let Some(out_str) = args.get("output_path").and_then(Value::as_str) else {
                return err_result("Missing required parameter: output_path");
            };
            let sources: Vec<PathBuf> = sources_arr
                .iter()
                .filter_map(Value::as_str)
                .map(PathBuf::from)
                .collect();
            if sources.is_empty() {
                return err_result("'sources' must contain at least one path.");
            }
            match merge_vstpacks(&sources, Path::new(out_str)) {
                Ok(n) => ok_result(json!({ "output_path": out_str, "product_count": n })),
                Err(e) => err_result(e),
            }
        }

        // --- Sources Git / GitHub ---
        "list_sources" => ok_result(json!({
            "sources": cfg.sources,
            "last_github_repo": cfg.last_github_repo,
            "has_token": cfg.github_token.is_some()
        })),
        "add_source" => {
            let Some(raw_repo) = args.get("repo").and_then(Value::as_str) else {
                return err_result("Missing required parameter: repo");
            };
            let repo = normalize_repo_spec(raw_repo);
            if repo.is_empty() || !repo.contains('/') {
                return err_result("Invalid repository format (expected owner/repo or GitHub URL)");
            }
            let added = if !cfg.sources.iter().any(|s| s.eq_ignore_ascii_case(&repo)) {
                cfg.sources.push(repo.clone());
                true
            } else {
                false
            };
            cfg.last_github_repo = Some(repo.clone());
            save_app_config(&cfg);
            ok_result(json!({ "repo": repo, "added": added, "sources": cfg.sources }))
        }
        "remove_source" => {
            let Some(raw_repo) = args.get("repo").and_then(Value::as_str) else {
                return err_result("Missing required parameter: repo");
            };
            let repo = normalize_repo_spec(raw_repo);
            let before = cfg.sources.len();
            cfg.sources.retain(|s| !s.eq_ignore_ascii_case(&repo));
            let removed = cfg.sources.len() < before;
            if removed {
                save_app_config(&cfg);
            }
            ok_result(json!({ "repo": repo, "removed": removed, "sources": cfg.sources }))
        }
        "create_source_repo" => {
            let Some(repo_name) = args.get("name").and_then(Value::as_str) else {
                return err_result("Missing required parameter: name");
            };
            let private = args.get("private").and_then(Value::as_bool).unwrap_or(true);
            let description = args
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("");
            match create_vault_repo(repo_name, private, description) {
                Ok(full_name) => {
                    if !cfg.sources.iter().any(|s| s.eq_ignore_ascii_case(&full_name)) {
                        cfg.sources.insert(0, full_name.clone());
                    }
                    cfg.last_github_repo = Some(full_name.clone());
                    save_app_config(&cfg);
                    ok_result(json!({ "repo": full_name, "private": private }))
                }
                Err(e) => err_result(e),
            }
        }
        "get_source_catalog" => {
            let Some(raw_repo) = args.get("repo").and_then(Value::as_str) else {
                return err_result("Missing required parameter: repo");
            };
            let repo = normalize_repo_spec(raw_repo);
            let installed = scan_installed_plugins(&prefix);
            match fetch_repo_catalog(&repo) {
                Ok(cat) => {
                    let mut missing_count = 0usize;
                    let mut updates_available_count = 0usize;
                    let enriched: Vec<Value> = cat
                        .entries
                        .into_iter()
                        .map(|e| {
                            let st = match catalog_entry_status(&e, &installed) {
                                CatalogInstallStatus::Available => {
                                    missing_count += 1;
                                    "available"
                                }
                                CatalogInstallStatus::UpdateAvailable => {
                                    updates_available_count += 1;
                                    "update_available"
                                }
                                CatalogInstallStatus::UpToDate => "up_to_date",
                            };
                            let mut obj = serde_json::to_value(&e).unwrap_or(json!({}));
                            if let Some(map) = obj.as_object_mut() {
                                map.insert("status".to_string(), json!(st));
                            }
                            obj
                        })
                        .collect();
                    ok_result(json!({
                        "repo": repo,
                        "format": cat.format,
                        "updated_at": cat.updated_at,
                        "count": enriched.len(),
                        "missing_count": missing_count,
                        "updates_available_count": updates_available_count,
                        "entries": enriched
                    }))
                }
                Err(e) => err_result(e),
            }
        }
        "check_source_updates" => {
            let repos: Vec<String> = if let Some(raw) = args.get("repo").and_then(Value::as_str) {
                vec![normalize_repo_spec(raw)]
            } else {
                cfg.sources.clone()
            };
            if repos.is_empty() {
                return ok_result(json!({ "updates_count": 0, "updates": [], "errors": [] }));
            }
            let installed = scan_installed_plugins(&prefix);
            let mut updates = Vec::new();
            let mut errors = Vec::new();
            for repo in repos {
                match fetch_repo_catalog(&repo) {
                    Ok(cat) => {
                        for e in cat.entries {
                            if catalog_entry_status(&e, &installed)
                                == CatalogInstallStatus::UpdateAvailable
                            {
                                updates.push(json!({
                                    "repo": repo,
                                    "name": e.name,
                                    "remote_version": e.version,
                                    "updated_at": e.updated_at,
                                    "asset_name": e.asset_name,
                                    "size_bytes": e.size_bytes
                                }));
                            }
                        }
                    }
                    Err(e) => errors.push(json!({ "repo": repo, "error": e })),
                }
            }
            ok_result(json!({
                "updates_count": updates.len(),
                "updates": updates,
                "errors": errors
            }))
        }
        "install_from_source" => {
            let Some(raw_repo) = args.get("repo").and_then(Value::as_str) else {
                return err_result("Missing required parameter: repo");
            };
            let repo = normalize_repo_spec(raw_repo);
            let catalog = match fetch_repo_catalog(&repo) {
                Ok(c) => c,
                Err(e) => return err_result(e),
            };
            let requested: Option<HashSet<String>> = args
                .get("names")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(|s| s.to_lowercase())
                        .collect()
                });
            let only_updates = args
                .get("only_updates")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let only_missing = args
                .get("only_missing")
                .and_then(Value::as_bool)
                .unwrap_or(requested.is_none() && !only_updates);
            let include_updates = args
                .get("include_updates")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let install_after = args
                .get("install_after")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let keep_dir = args
                .get("download_dir")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from);

            let installed = scan_installed_plugins(&prefix);

            let chosen: Vec<GhCatalogEntry> = catalog
                .entries
                .into_iter()
                .filter(|e| {
                    if let Some(req) = &requested {
                        if !req.contains(&e.name.to_lowercase())
                            && !req.contains(&e.asset_name.to_lowercase())
                        {
                            return false;
                        }
                    }
                    let st = catalog_entry_status(e, &installed);
                    if only_updates {
                        return st == CatalogInstallStatus::UpdateAvailable;
                    }
                    if only_missing && install_after {
                        return st == CatalogInstallStatus::Available
                            || (include_updates && st == CatalogInstallStatus::UpdateAvailable);
                    }
                    true
                })
                .collect();

            if chosen.is_empty() {
                return ok_result(json!({ "repo": repo, "processed": 0, "message": "Nothing to process" }));
            }

            let cancel = AtomicBool::new(false);
            match download_and_install_from_repo(
                &prefix,
                &repo,
                &chosen,
                install_after,
                keep_dir.as_deref(),
                &cancel,
                |_p, msg| eprintln!("[mcp install] {}", msg),
            ) {
                Ok(n) => ok_result(json!({
                    "repo": repo,
                    "processed": n,
                    "installed": install_after,
                    "download_dir": keep_dir.map(|d| d.to_string_lossy().to_string())
                })),
                Err(e) => err_result(e),
            }
        }
        "upload_to_source" => {
            let Some(raw_repo) = args.get("repo").and_then(Value::as_str) else {
                return err_result("Missing required parameter: repo");
            };
            let Some(names_arr) = args.get("names").and_then(Value::as_array) else {
                return err_result("Missing required parameter: names");
            };
            let wanted: HashSet<String> = names_arr
                .iter()
                .filter_map(Value::as_str)
                .map(|s| s.to_lowercase())
                .collect();
            let repo = normalize_repo_spec(raw_repo);
            let format = parse_export_format(args.get("format").and_then(Value::as_str));
            let group_bundles = args
                .get("group_bundles")
                .and_then(Value::as_bool)
                .unwrap_or(true);

            let selected: Vec<PluginProduct> = scan_installed_plugins(&prefix)
                .into_iter()
                .filter(|p| wanted.contains(&p.name.to_lowercase()))
                .collect();
            if selected.is_empty() {
                return err_result("No matching installed plugins found for 'names'");
            }

            let cancel = AtomicBool::new(false);
            match upload_products_to_repo(
                &prefix,
                &repo,
                &selected,
                format,
                group_bundles,
                &cancel,
                |_p, msg| eprintln!("[mcp upload] {}", msg),
            ) {
                Ok(n) => ok_result(json!({ "repo": repo, "uploaded": n })),
                Err(e) => err_result(e),
            }
        }

        // --- Herramientas Wine / Hosts / Reglas ---
        "manage_hosts" => {
            let Some(action) = args.get("action").and_then(Value::as_str) else {
                return err_result("Missing required parameter: action");
            };
            match action {
                "list" => ok_result(json!({
                    "offline": is_offline_mode(&prefix),
                    "entries": read_hosts_entries(&prefix)
                })),
                "add" => {
                    let Some(domain) = args.get("domain_or_line").and_then(Value::as_str) else {
                        return err_result("Missing required parameter: domain_or_line");
                    };
                    match add_host_block(&prefix, domain) {
                        Ok(()) => ok_result(json!({ "added": domain })),
                        Err(e) => err_result(e.to_string()),
                    }
                }
                "remove" => {
                    let Some(line) = args.get("domain_or_line").and_then(Value::as_str) else {
                        return err_result("Missing required parameter: domain_or_line");
                    };
                    match remove_host_block(&prefix, line) {
                        Ok(()) => ok_result(json!({ "removed": line })),
                        Err(e) => err_result(e.to_string()),
                    }
                }
                "import_file" => {
                    let Some(fp) = args.get("file_path").and_then(Value::as_str) else {
                        return err_result("Missing required parameter: file_path");
                    };
                    match import_hosts_from_file(&prefix, Path::new(fp)) {
                        Ok(n) => ok_result(json!({ "imported_count": n })),
                        Err(e) => err_result(e),
                    }
                }
                "set_offline" => {
                    let Some(enable) = args.get("offline").and_then(Value::as_bool) else {
                        return err_result("Missing required parameter: offline");
                    };
                    match set_offline_mode(&prefix, enable) {
                        Ok(()) => ok_result(json!({ "offline": enable })),
                        Err(e) => err_result(e.to_string()),
                    }
                }
                other => err_result(format!("Invalid action for manage_hosts: {}", other)),
            }
        }
        "manage_prefix_rules" => {
            let Some(action) = args.get("action").and_then(Value::as_str) else {
                return err_result("Missing required parameter: action");
            };
            let mut rules = load_prefix_rules();
            match action {
                "list" => ok_result(json!({ "rules": rules })),
                "add" => {
                    let (Some(app), Some(pp)) = (
                        args.get("app_pattern").and_then(Value::as_str),
                        args.get("prefix_path").and_then(Value::as_str),
                    ) else {
                        return err_result("Missing required parameters: app_pattern, prefix_path");
                    };
                    rules.push(PrefixRule {
                        app_pattern: app.to_string(),
                        prefix_path: pp.to_string(),
                    });
                    save_prefix_rules(&rules);
                    ok_result(json!({ "count": rules.len(), "rules": rules }))
                }
                "remove" => {
                    let Some(idx) = args.get("index").and_then(Value::as_u64).map(|u| u as usize) else {
                        return err_result("Missing required parameter: index");
                    };
                    if idx >= rules.len() {
                        return err_result(format!("Index out of range: {}", idx));
                    }
                    let removed = rules.remove(idx);
                    save_prefix_rules(&rules);
                    ok_result(json!({ "removed": removed, "rules": rules }))
                }
                other => err_result(format!("Invalid action for manage_prefix_rules: {}", other)),
            }
        }
        "run_winetricks" => {
            if cfg!(target_os = "windows") {
                return err_result("run_winetricks is only supported on Linux/Wine.");
            }
            let Some(pkgs_arr) = args.get("packages").and_then(Value::as_array) else {
                return err_result("Missing required parameter: packages");
            };
            let pkgs: Vec<&str> = pkgs_arr.iter().filter_map(Value::as_str).collect();
            if pkgs.is_empty() {
                return err_result("'packages' must contain at least one package name.");
            }
            match run_winetricks(&prefix, &pkgs) {
                Ok(()) => ok_result(json!({ "started": pkgs })),
                Err(e) => err_result(e),
            }
        }
        "kill_wineserver" => {
            if cfg!(target_os = "windows") {
                return err_result("kill_wineserver is only supported on Linux/Wine.");
            }
            match kill_wineserver(&prefix) {
                Ok(()) => ok_result(json!({ "killed": true, "prefix": prefix.to_string_lossy() })),
                Err(e) => err_result(e),
            }
        }
        other => err_result(format!("Unknown tool: {}", other)),
    }
}

pub fn handle_jsonrpc_request(req: &Value, state: &mut McpState) -> Option<Value> {
    let id = req.get("id").cloned();
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let params = req.get("params").unwrap_or(&Value::Null);

    // Notifications carry no `id` and expect no response.
    if id.is_none() || method == "notifications/initialized" {
        return None;
    }
    let id = id.unwrap();

    let response = match method {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": {
                    "name": "instrumentarium-mcp",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }
        }),
        "ping" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {}
        }),
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "tools": tools_schema() }
        }),
        "tools/call" => {
            let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").unwrap_or(&Value::Null);
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": call_tool(tool_name, args, state)
            })
        }
        _ => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": -32601,
                "message": format!("Method not found: {}", method)
            }
        }),
    };
    Some(response)
}

fn main() {
    let cfg = load_app_config();
    set_runtime_token(cfg.github_token);
    set_custom_temp_dir(cfg.temp_dir.map(PathBuf::from));
    let mut state = McpState::default();

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());

    for line in stdin.lock().lines() {
        let Ok(line) = line else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {}", e) }
                });
                let _ = writeln!(out, "{}", err);
                let _ = out.flush();
                continue;
            }
        };
        if let Some(resp) = handle_jsonrpc_request(&req, &mut state) {
            if let Ok(serialized) = serde_json::to_string(&resp) {
                let _ = writeln!(out, "{}", serialized);
                let _ = out.flush();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_mcp_initialize_and_tools_list_count() {
        let mut state = McpState::default();
        let init_req = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} });
        let init_resp = handle_jsonrpc_request(&init_req, &mut state).unwrap();
        assert_eq!(init_resp["result"]["protocolVersion"], "2024-11-05");
        assert_eq!(init_resp["result"]["serverInfo"]["name"], "instrumentarium-mcp");

        let notif = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        assert!(handle_jsonrpc_request(&notif, &mut state).is_none());

        let list_req = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} });
        let list_resp = handle_jsonrpc_request(&list_req, &mut state).unwrap();
        let tools = list_resp["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 32);
    }

    #[test]
    fn test_mcp_parity_every_listed_tool_is_dispatched() {
        let mut state = McpState::default();
        let list_req = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} });
        let tools = handle_jsonrpc_request(&list_req, &mut state).unwrap()["result"]["tools"]
            .as_array()
            .unwrap()
            .clone();
        // Skip invoking side-effect tools with `{}` in unit tests, still verifying schema presence.
        let skip_invoke = [
            "kill_wineserver",
            "capture_snapshot_start",
            "set_config",
            "get_system_info",
            "list_installed_plugins",
            "list_standalone_apps",
            "check_source_updates",
        ];
        for t in &tools {
            let name = t["name"].as_str().expect("tool name must be string");
            assert!(t["description"].as_str().is_some_and(|s| !s.is_empty()));
            assert!(t["inputSchema"].is_object());
            if skip_invoke.contains(&name) {
                continue;
            }
            let resp = call_tool(name, &json!({}), &mut state);
            let txt = resp["content"][0]["text"].as_str().unwrap_or("");
            assert!(
                !txt.starts_with("Unknown tool:"),
                "Tool '{}' is listed in tools/list but missing in call_tool!",
                name
            );
        }
    }

    #[test]
    fn test_mcp_safe_queries_and_unknown_tool() {
        let mut state = McpState::default();
        for tool in [
            "get_config",
            "list_wine_prefixes",
            "list_sources",
        ] {
            let req = json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "tools/call",
                "params": { "name": tool, "arguments": {} }
            });
            let resp = handle_jsonrpc_request(&req, &mut state).unwrap();
            assert_eq!(resp["result"]["isError"], false, "Tool {} failed", tool);
        }

        let hosts = call_tool("manage_hosts", &json!({ "action": "list" }), &mut state);
        assert_eq!(hosts["isError"], false);

        let rules = call_tool("manage_prefix_rules", &json!({ "action": "list" }), &mut state);
        assert_eq!(rules["isError"], false);

        let bad_resp = call_tool("does_not_exist", &json!({}), &mut state);
        assert_eq!(bad_resp["isError"], true);
    }
}
