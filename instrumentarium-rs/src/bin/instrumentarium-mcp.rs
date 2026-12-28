use instrumentarium_rs::github::{
    create_vault_repo, download_and_install_from_repo, fetch_repo_catalog, normalize_repo_spec,
    set_runtime_token, upload_products_to_repo, GhCatalogEntry,
};
use instrumentarium_rs::models::{AppConfig, ExportFormat, PluginProduct};
use instrumentarium_rs::pack::{export_vstpack_with_options, inspect_vstpack_full, restore_vstpack};
use instrumentarium_rs::scanner::{
    build_receipt_index, config_path, detect_wine_prefix, detect_wine_runtime, format_size,
    load_all_receipts, load_app_config, receipts_for_product_indexed, save_app_config,
    scan_installed_plugins,
};
use instrumentarium_rs::tools::{
    effective_temp_dir, get_drive_c_path, is_windows_admin, set_custom_temp_dir,
};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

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
        {
            "name": "get_system_info",
            "description": "Returns OS, active prefix/drive_c path, admin status, Wine runtime, installed plugin count, sources count, config path, and effective temp directory.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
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
                "properties": {
                    "name": { "type": "string", "description": "Plugin name (case-insensitive)." }
                },
                "required": ["name"],
                "additionalProperties": false
            }
        },
        {
            "name": "list_sources",
            "description": "Lists configured GitHub source repositories.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "add_source",
            "description": "Adds a GitHub repository (URL or owner/repo) to Instrumentarium sources.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo": { "type": "string", "description": "GitHub repo URL or owner/repo." }
                },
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
                    "name": { "type": "string", "description": "Repository name." },
                    "private": { "type": "boolean", "description": "Create as private repo (default true)." },
                    "description": { "type": "string", "description": "Optional repository description." }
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
                "properties": {
                    "repo": { "type": "string", "description": "GitHub repo URL or owner/repo." }
                },
                "required": ["repo"],
                "additionalProperties": false
            }
        },
        {
            "name": "install_from_source",
            "description": "Downloads and installs plugins from a GitHub source repository into the active prefix or Windows system.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo": { "type": "string", "description": "GitHub repo URL or owner/repo." },
                    "names": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional list of entry names (or asset names) to install."
                    },
                    "only_missing": { "type": "boolean", "description": "When true (default if names omitted), install only entries not yet present locally." }
                },
                "required": ["repo"],
                "additionalProperties": false
            }
        },
        {
            "name": "upload_to_source",
            "description": "Exports selected local plugins to .vstpack/.vstpack.zst (auto-splitting >1.85 GB) and uploads them to a GitHub source repository.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo": { "type": "string", "description": "Target GitHub repo URL or owner/repo." },
                    "names": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Installed plugin names to export and upload."
                    },
                    "format": { "type": "string", "description": "Export format: zstd3 (default), zstd10, zstd19, zip, or store." },
                    "group_bundles": { "type": "boolean", "description": "Group plugins sharing the same bundle into a single archive (default true)." }
                },
                "required": ["repo", "names"],
                "additionalProperties": false
            }
        },
        {
            "name": "export_vstpack",
            "description": "Exports one or more installed plugins into a local .vstpack or .vstpack.zst archive.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "names": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Installed plugin names to include."
                    },
                    "output_path": { "type": "string", "description": "Destination file path (.vstpack or .vstpack.zst)." },
                    "format": { "type": "string", "description": "Export format: zstd3 (default), zstd10, zstd19, zip, or store." }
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
                "properties": {
                    "pack_path": { "type": "string", "description": "Path to .vstpack or .vstpack.zst file." }
                },
                "required": ["pack_path"],
                "additionalProperties": false
            }
        },
        {
            "name": "restore_vstpack",
            "description": "Restores a local .vstpack or .vstpack.zst archive into the active Wine prefix or native Windows system.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "pack_path": { "type": "string", "description": "Path to .vstpack or .vstpack.zst file." }
                },
                "required": ["pack_path"],
                "additionalProperties": false
            }
        }
    ])
}

fn call_tool(name: &str, args: &Value) -> Value {
    let mut cfg = load_app_config();
    let prefix = resolve_prefix(&cfg);

    match name {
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
            match fetch_repo_catalog(&repo) {
                Ok(cat) => ok_result(json!({
                    "repo": repo,
                    "format": cat.format,
                    "updated_at": cat.updated_at,
                    "count": cat.entries.len(),
                    "entries": cat.entries
                })),
                Err(e) => err_result(e),
            }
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
            let only_missing = args
                .get("only_missing")
                .and_then(Value::as_bool)
                .unwrap_or(requested.is_none());

            let installed_lc: HashSet<String> = scan_installed_plugins(&prefix)
                .into_iter()
                .map(|p| p.name.to_lowercase())
                .collect();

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
                    if only_missing {
                        let all_present = if !e.included_plugins.is_empty() {
                            e.included_plugins
                                .iter()
                                .all(|n| installed_lc.contains(&n.to_lowercase()))
                        } else {
                            installed_lc.contains(&e.name.to_lowercase())
                        };
                        return !all_present;
                    }
                    true
                })
                .collect();

            if chosen.is_empty() {
                return ok_result(json!({ "repo": repo, "installed": 0, "message": "Nothing to install" }));
            }

            let cancel = AtomicBool::new(false);
            match download_and_install_from_repo(
                &prefix,
                &repo,
                &chosen,
                true,
                None,
                &cancel,
                |_p, msg| eprintln!("[mcp install] {}", msg),
            ) {
                Ok(n) => ok_result(json!({ "repo": repo, "installed": n })),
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
        other => err_result(format!("Unknown tool: {}", other)),
    }
}

pub fn handle_jsonrpc_request(req: &Value) -> Option<Value> {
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
                "result": call_tool(tool_name, args)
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
        if let Some(resp) = handle_jsonrpc_request(&req) {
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
    fn test_mcp_initialize_and_tools_list() {
        let init_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {}
        });
        let init_resp = handle_jsonrpc_request(&init_req).unwrap();
        assert_eq!(init_resp["result"]["protocolVersion"], "2024-11-05");
        assert_eq!(init_resp["result"]["serverInfo"]["name"], "instrumentarium-mcp");

        // Notification must produce no response.
        let notif = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        });
        assert!(handle_jsonrpc_request(&notif).is_none());

        let list_req = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {}
        });
        let list_resp = handle_jsonrpc_request(&list_req).unwrap();
        let tools = list_resp["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 12);
    }

    #[test]
    fn test_mcp_system_info_list_sources_and_unknown_tool() {
        let info_req = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "get_system_info", "arguments": {} }
        });
        let info_resp = handle_jsonrpc_request(&info_req).unwrap();
        assert_eq!(info_resp["result"]["isError"], false);
        let text = info_resp["result"]["content"][0]["text"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(text).unwrap();
        assert!(parsed.get("os").is_some());
        assert!(parsed.get("prefix").is_some());

        let src_req = json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": { "name": "list_sources", "arguments": {} }
        });
        let src_resp = handle_jsonrpc_request(&src_req).unwrap();
        assert_eq!(src_resp["result"]["isError"], false);

        let bad_req = json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": { "name": "does_not_exist", "arguments": {} }
        });
        let bad_resp = handle_jsonrpc_request(&bad_req).unwrap();
        assert_eq!(bad_resp["result"]["isError"], true);
    }
}
