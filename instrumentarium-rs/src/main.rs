mod dialogs;
mod theme;
use instrumentarium_rs::{github, models, pack, scanner, tools};

use eframe::egui;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread;
use walkdir::WalkDir;

use dialogs::{
    show_export_options_modal, show_live_help_modal, show_manual_capture_modal,
    show_product_details_modal, CaptureAction, DetailsAction, ExportModalAction,
};
use models::{
    AppConfig, CaptureTab, DetailsTab, ExportFormat, ExportOptionsModal, ManualCaptureModal,
    PluginProduct, PrefixRule, ProductDetailsModal, QueueItem, Tab, WorkerEvent,
};
use pack::{
    export_vstpack_with_options, inspect_vstpack_full, merge_vstpacks, restore_vstpack, unix_now,
};
use scanner::{
    detect_wine_prefix, detect_wine_runtime, dir_size, discover_wine_prefixes, format_size,
    load_all_receipts, load_app_config, read_pe_metadata, receipts_for_product, save_app_config,
    scan_installed_plugins, scan_standalone_apps,
};
use tools::{
    add_host_block, atomic_write_json, create_linux_bridge, diff_prefix_snapshot, extract_archive,
    get_drive_c_path, import_hosts_from_file, inject_manual_dna, install_local_path,
    is_offline_mode, kill_wineserver, load_prefix_rules, open_folder_in_fm, read_hosts_entries,
    remove_host_block, run_standalone_exe, run_wine_tool, run_winetricks, safe_remove_path,
    save_prefix_rules, set_offline_mode, take_prefix_snapshot, PrefixSnapshot,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortColumn {
    Name,
    Vendor,
    Formats,
    Tracking,
    Version,
    Size,
}

struct InstrumentariumApp {
    wine_prefix: PathBuf,
    wine_runtime: String,
    available_prefixes: Vec<PathBuf>,
    active_tab: Tab,
    search_query: String,
    products: Vec<PluginProduct>,
    selected_product: Option<usize>,
    selected_receipts_cache: Vec<models::ReceiptEntry>,
    cached_receipts_for_idx: Option<usize>,
    queue: Vec<QueueItem>,
    config: AppConfig,
    status_text: String,
    logs: Vec<String>,
    progress: Option<f32>,
    worker_rx: Option<Receiver<WorkerEvent>>,
    worker_active: bool,
    cancel_flag: Arc<AtomicBool>,
    temp_dirs: Vec<PathBuf>,
    live_help_open: bool,
    details_modal: Option<ProductDetailsModal>,
    capture_modal: Option<ManualCaptureModal>,
    export_modal: Option<ExportOptionsModal>,
    active_snapshot: Option<PrefixSnapshot>,
    host_input: String,
    wt_custom_pkg: String,
    prefix_rules: Vec<PrefixRule>,
    rule_app_input: String,
    rule_prefix_input: String,
    confirm_delete_idx: Option<usize>,
    confirm_delete_shared: Vec<String>,
    close_warning_open: bool,
    applied_initial_maximize: bool,
    sort_col: SortColumn,
    sort_asc: bool,
    filter_vst3: bool,
    filter_vst2: bool,
    filter_clap: bool,
    gh_user: Option<String>,
    gh_repos: Vec<github::GhRepoInfo>,
    gh_repo_input: String,
    gh_token_input: String,
    gh_new_repo_name: String,
    gh_new_repo_private: bool,
    gh_new_repo_desc: String,
    gh_upload_format: ExportFormat,
    gh_upload_filter: String,
    gh_upload_selected: std::collections::HashSet<String>,
    gh_catalog_repo: String,
    gh_catalog_filter: String,
    gh_catalog_entries: Vec<(github::GhCatalogEntry, bool)>,
    gh_mode_upload: bool,
    active_source_view: Option<String>,
    source_filter_local: String,
    add_source_modal_open: bool,
    add_source_existing_input: String,
    gh_group_bundles: bool,
    gh_catalog_cache: std::collections::HashMap<String, Vec<(github::GhCatalogEntry, bool)>>,
    group_bundles_local: bool,
    expanded_bundles_local: std::collections::HashSet<String>,
    collapsed_repos_local: std::collections::HashSet<String>,
    selected_products_multi: std::collections::HashSet<String>,
    logs_drawer_open: bool,
    logs_filter_level: u8, // 0 = Todos, 1 = Avisos, 2 = Errores
    toasts: Vec<(String, egui::Color32, std::time::Instant)>,
    active_op_detail: String,
    prefetched_sources: bool,
    is_admin: bool,
}

impl InstrumentariumApp {
    fn new(cc: &eframe::CreationContext<'_>, initial_files: Vec<PathBuf>) -> Self {
        let mut config = load_app_config();
        github::set_runtime_token(config.github_token.clone());
        tools::set_custom_temp_dir(config.temp_dir.as_ref().map(PathBuf::from));
        let initial_gh_token = config.github_token.clone().unwrap_or_default();
        theme::apply_theme(&cc.egui_ctx, config.theme_mode);
        if (config.ui_scale - 1.0).abs() > 0.01 && (0.75..=1.5).contains(&config.ui_scale) {
            cc.egui_ctx.set_pixels_per_point(config.ui_scale);
        }
        let initial_gh_repo = config.last_github_repo.clone().unwrap_or_default();
        if config.sources.is_empty() && !initial_gh_repo.is_empty() {
            config.sources.push(initial_gh_repo.clone());
        }
        let wine_prefix = config
            .last_prefix
            .as_ref()
            .filter(|p| Path::new(p).exists())
            .map(PathBuf::from)
            .unwrap_or_else(detect_wine_prefix);
        let wine_runtime = String::from("Detectando...");
        let available_prefixes = vec![wine_prefix.clone()];

        let mut app = Self {
            wine_prefix,
            wine_runtime,
            available_prefixes,
            active_tab: Tab::Installed,
            search_query: String::new(),
            products: Vec::new(),
            selected_product: None,
            selected_receipts_cache: Vec::new(),
            cached_receipts_for_idx: None,
            queue: Vec::new(),
            config,
            status_text: String::from("Escaneando plugins..."),
            logs: Vec::new(),
            progress: None,
            worker_rx: None,
            worker_active: false,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            temp_dirs: Vec::new(),
            live_help_open: false,
            details_modal: None,
            capture_modal: None,
            export_modal: None,
            active_snapshot: None,
            host_input: String::new(),
            wt_custom_pkg: String::new(),
            prefix_rules: load_prefix_rules(),
            rule_app_input: String::new(),
            rule_prefix_input: String::new(),
            confirm_delete_idx: None,
            confirm_delete_shared: Vec::new(),
            close_warning_open: false,
            applied_initial_maximize: false,
            sort_col: SortColumn::Name,
            sort_asc: true,
            filter_vst3: true,
            filter_vst2: true,
            filter_clap: true,
            gh_user: None,
            gh_repos: Vec::new(),
            gh_repo_input: initial_gh_repo,
            gh_token_input: initial_gh_token,
            gh_new_repo_name: String::new(),
            gh_new_repo_private: true,
            gh_new_repo_desc: String::new(),
            gh_upload_format: ExportFormat::Zstd3,
            gh_upload_filter: String::new(),
            gh_upload_selected: std::collections::HashSet::new(),
            gh_catalog_repo: String::new(),
            gh_catalog_filter: String::new(),
            gh_catalog_entries: Vec::new(),
            gh_mode_upload: true,
            active_source_view: None,
            source_filter_local: String::new(),
            add_source_modal_open: false,
            add_source_existing_input: String::new(),
            gh_group_bundles: true,
            gh_catalog_cache: std::collections::HashMap::new(),
            group_bundles_local: true,
            expanded_bundles_local: std::collections::HashSet::new(),
            collapsed_repos_local: std::collections::HashSet::new(),
            selected_products_multi: std::collections::HashSet::new(),
            logs_drawer_open: false,
            logs_filter_level: 0,
            toasts: Vec::new(),
            active_op_detail: String::new(),
            prefetched_sources: false,
            is_admin: crate::tools::is_windows_admin(),
        };
        app.start_async_scan();
        if !initial_files.is_empty() {
            app.active_tab = Tab::Installer;
            app.enqueue_paths(initial_files);
        }
        app
    }

    fn request_delete_product(&mut self, idx: usize) {
        let mut shared_names = Vec::new();
        if let Some(target) = self.products.get(idx) {
            let all_rec = load_all_receipts(&self.wine_prefix);
            let index = crate::scanner::build_receipt_index(&all_rec);
            let target_rec_paths: std::collections::HashSet<PathBuf> =
                crate::scanner::receipts_for_product_indexed(target, &all_rec, &index)
                    .into_iter()
                    .map(|r| r.path)
                    .collect();
            if !target_rec_paths.is_empty() {
                for (i, other) in self.products.iter().enumerate() {
                    if i == idx {
                        continue;
                    }
                    let shares = crate::scanner::receipts_for_product_indexed(other, &all_rec, &index)
                        .iter()
                        .any(|r| target_rec_paths.contains(&r.path));
                    if shares {
                        shared_names.push(other.name.clone());
                    }
                }
            }
        }
        self.confirm_delete_shared = shared_names;
        self.confirm_delete_idx = Some(idx);
    }

    fn refresh_ecosystem(&mut self) {
        self.products = scan_installed_plugins(&self.wine_prefix);
        self.sort_products();
        self.available_prefixes = discover_wine_prefixes(&self.wine_prefix);
        self.selected_product = None;
        self.selected_receipts_cache.clear();
        self.cached_receipts_for_idx = None;
        self.status_text = format!("{} plugins detectados", self.products.len());
    }

    fn sort_products(&mut self) {
        let asc = self.sort_asc;
        let col = self.sort_col;
        self.products.sort_by(|a, b| {
            let ord = match col {
                SortColumn::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                SortColumn::Vendor => a.vendor.to_lowercase().cmp(&b.vendor.to_lowercase()),
                SortColumn::Formats => a.formats.cmp(&b.formats),
                SortColumn::Tracking => a.tracked.cmp(&b.tracked).then(a.receipt_count.cmp(&b.receipt_count)),
                SortColumn::Version => a.version.cmp(&b.version),
                SortColumn::Size => a.size_bytes.cmp(&b.size_bytes),
            };
            if asc { ord } else { ord.reverse() }
        });
    }

    fn change_prefix(&mut self, new_prefix: PathBuf) {
        self.wine_prefix = new_prefix.clone();
        self.config.last_prefix = Some(new_prefix.to_string_lossy().to_string());
        save_app_config(&self.config);
        self.refresh_ecosystem();
    }

    fn enqueue_paths(&mut self, paths: Vec<PathBuf>) {
        let mut archives = Vec::new();
        for path in paths {
            let lower = path.to_string_lossy().to_lowercase();
            let ext = path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_lowercase();
            if lower.ends_with(".vstpack.zst")
                || ["exe", "msi", "vst3", "dll", "clap", "vstpack"].contains(&ext.as_str())
                || (path.is_dir() && ext == "vst3")
            {
                self.queue.push(build_queue_item(path, &self.products));
            } else if ["zip", "rar", "7z", "tar", "gz", "xz", "bz2", "tgz"].contains(&ext.as_str()) {
                archives.push(path);
            }
        }

        if !archives.is_empty() && !self.worker_active {
            let (tx, rx) = mpsc::channel();
            self.worker_rx = Some(rx);
            self.worker_active = true;
            let products_clone = self.products.clone();
            let tmp_root = tools::effective_temp_dir().join(format!("instr_ext_{}", unix_now()));
            self.temp_dirs.push(tmp_root.clone());

            thread::spawn(move || {
                for arch in archives {
                    let _ = tx.send(WorkerEvent::Log(format!(
                        "Extrayendo {}...",
                        arch.file_name().and_then(|s| s.to_str()).unwrap_or("")
                    )));
                    let dest = tmp_root.join(arch.file_stem().unwrap_or_default());
                    match extract_archive(&arch, &dest) {
                        Ok(()) => {
                            for entry in WalkDir::new(&dest).into_iter().filter_map(|e| e.ok()) {
                                let p = entry.path();
                                let ext = p
                                    .extension()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or("")
                                    .to_lowercase();
                                if (p.is_file()
                                    && ["exe", "msi", "dll", "clap", "vstpack"]
                                        .contains(&ext.as_str()))
                                    || ext == "vst3"
                                {
                                    let _ = tx.send(WorkerEvent::QueueAppend(build_queue_item(
                                        p.to_path_buf(),
                                        &products_clone,
                                    )));
                                }
                            }
                        }
                        Err(e) => {
                            let _ = tx.send(WorkerEvent::Log(format!("Error extrayendo: {}", e)));
                        }
                    }
                }
                let _ = tx.send(WorkerEvent::Finished(String::from("Extracción completada")));
            });
        }
    }

    fn open_product_details(&mut self, idx: usize) {
        let Some(p) = self.products.get(idx) else {
            return;
        };
        let all_receipts = load_all_receipts(&self.wine_prefix);
        let receipts = receipts_for_product(p, &all_receipts);
        let drive_c = get_drive_c_path(&self.wine_prefix);

        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut all_paths: Vec<PathBuf> = Vec::new();
        for f in &p.files {
            if seen.insert(f.to_string_lossy().to_lowercase()) {
                all_paths.push(f.clone());
            }
        }
        for r in &receipts {
            for nf in &r.data.new_files {
                let np = PathBuf::from(nf);
                if np.exists() && seen.insert(np.to_string_lossy().to_lowercase()) {
                    all_paths.push(np);
                }
            }
        }

        let mut files = Vec::new();
        let mut total_size: u64 = 0;
        for f in all_paths {
            let rel = f
                .strip_prefix(&drive_c)
                .map(|r| r.display().to_string())
                .unwrap_or_else(|_| f.display().to_string());
            let rel_l = rel.replace('\\', "/").to_lowercase();
            let cat = if rel_l.contains(".vst3") || rel_l.contains("/vst3/") {
                "VST3"
            } else if rel_l.contains(".clap") || rel_l.contains("/clap/") {
                "CLAP"
            } else if rel_l.contains("/vstplugins/") {
                "VST2"
            } else if rel_l.contains("/appdata/") {
                "AppData"
            } else if rel_l.contains("/documents/") || rel_l.contains("preset") {
                "Presets / Docs"
            } else if rel_l.contains("programdata/") {
                "ProgramData"
            } else {
                "Otro"
            }
            .to_string();
            let sz = dir_size(&f);
            total_size += sz;
            files.push((rel, cat, sz, f, false));
        }

        self.details_modal = Some(ProductDetailsModal {
            is_inspect_mode: false,
            title: format!("Detalles de {}", p.name),
            subtitle: format!(
                "{} | {} | {} | {} ({} archivos)",
                p.vendor,
                p.formats.iter().cloned().collect::<Vec<_>>().join(", "),
                p.version,
                format_size(total_size),
                files.len()
            ),
            active_tab: DetailsTab::Files,
            search_query: String::new(),
            hist_search: String::new(),
            product_index: Some(idx),
            pack_path: None,
            files,
            reg_lines: p.reg_lines.clone(),
            receipts,
            expanded_receipts: Default::default(),
            manifest_json: String::new(),
        });
    }

    fn open_pack_inspect_modal(&mut self, pack_path: PathBuf) {
        match inspect_vstpack_full(&pack_path) {
            Ok(info) => {
                let files = info
                    .files
                    .into_iter()
                    .map(|(name, size, _)| {
                        (name.clone(), String::from("Paquete"), size, PathBuf::from(name), false)
                    })
                    .collect();
                self.details_modal = Some(ProductDetailsModal {
                    is_inspect_mode: true,
                    title: format!(
                        "Inspeccionar {}",
                        pack_path.file_name().and_then(|s| s.to_str()).unwrap_or("VSTPack")
                    ),
                    subtitle: format!(
                        "Formato: {} | Productos: {} | Origen: {}",
                        info.manifest.format,
                        info.manifest.products.len(),
                        info.manifest.source_os
                    ),
                    active_tab: DetailsTab::Files,
                    search_query: String::new(),
                    hist_search: String::new(),
                    product_index: None,
                    pack_path: Some(pack_path),
                    files,
                    reg_lines: info.reg_lines,
                    receipts: Vec::new(),
                    expanded_receipts: Default::default(),
                    manifest_json: info.manifest_json,
                });
            }
            Err(e) => {
                self.status_text = format!("Error al inspeccionar: {}", e);
            }
        }
    }

    fn start_async_install(&mut self) {
        if self.worker_active || self.queue.is_empty() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.worker_rx = Some(rx);
        self.worker_active = true;
        self.cancel_flag.store(false, Ordering::SeqCst);
        let cancel = Arc::clone(&self.cancel_flag);
        self.progress = Some(0.0);
        let prefix = self.wine_prefix.clone();
        let silent = self.config.silent_mode;
        let auto_bridge = self.config.auto_bridge;
        let items: Vec<(usize, QueueItem)> = self
            .queue
            .iter()
            .enumerate()
            .filter(|(_, q)| !q.skip && q.status != "✓ Completado")
            .map(|(i, q)| (i, q.clone()))
            .collect();
        let total = items.len().max(1) as f32;

        thread::spawn(move || {
            let mut cancelled = false;
            for (pos, (idx, item)) in items.into_iter().enumerate() {
                if cancel.load(Ordering::SeqCst) {
                    let _ = tx.send(WorkerEvent::Log(String::from(
                        "Instalación cancelada por el usuario.",
                    )));
                    cancelled = true;
                    break;
                }
                let _ = tx.send(WorkerEvent::QueueItemStatus {
                    index: idx,
                    status: String::from("Instalando..."),
                });
                let _ = tx.send(WorkerEvent::Log(format!("Procesando {}...", item.name)));
                let log_cb = |msg: &str| {
                    let _ = tx.send(WorkerEvent::Log(msg.to_string()));
                };
                match install_queue_item(&prefix, &item, silent, auto_bridge, log_cb) {
                    Ok(msg) => {
                        let _ = tx.send(WorkerEvent::QueueItemStatus {
                            index: idx,
                            status: msg,
                        });
                    }
                    Err(e) => {
                        let _ = tx.send(WorkerEvent::QueueItemStatus {
                            index: idx,
                            status: format!("Error: {}", e),
                        });
                        let _ = tx.send(WorkerEvent::Log(format!("Error en {}: {}", item.name, e)));
                    }
                }
                let _ = tx.send(WorkerEvent::Progress((pos + 1) as f32 / total));
            }
            let _ = tx.send(WorkerEvent::RefreshNeeded);
            let done_msg = if cancelled {
                String::from("Instalación cancelada")
            } else {
                String::from("✓ Todos los plugins procesados")
            };
            let _ = tx.send(WorkerEvent::Finished(done_msg));
        });
    }

    fn start_async_export_with_options(
        &mut self,
        products: Vec<PluginProduct>,
        out_path: PathBuf,
        format: ExportFormat,
        separate_files: bool,
    ) {
        if self.worker_active {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.worker_rx = Some(rx);
        self.worker_active = true;
        self.progress = Some(0.1);
        let prefix = self.wine_prefix.clone();
        let ext = match format {
            ExportFormat::Zstd3 | ExportFormat::Zstd10 | ExportFormat::Zstd19 => "vstpack.zst",
            ExportFormat::Zip | ExportFormat::Store => "vstpack",
        };

        thread::spawn(move || {
            let msg = if separate_files && products.len() > 1 {
                let total = products.len() as f32;
                let mut ok = 0;
                let mut exported_names: Vec<String> = Vec::new();
                for (i, p) in products.into_iter().enumerate() {
                    let safe_name: String = p
                        .name
                        .chars()
                        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
                        .collect();
                    let fname = format!("{}.{}", safe_name, ext);
                    let dest = out_path.join(&fname);
                    if export_vstpack_with_options(&prefix, &[p], &dest, format.clone()).is_ok() {
                        ok += 1;
                        exported_names.push(fname);
                    }
                    let _ = tx.send(WorkerEvent::Progress((i + 1) as f32 / total));
                }
                let summary = serde_json::json!({
                    "created_at": unix_now(),
                    "format": ext,
                    "count": ok,
                    "packages": exported_names,
                });
                let _ = atomic_write_json(&out_path.join("backup_manifest.json"), &summary);
                format!("✓ Exportados {} paquetes en {}", ok, out_path.display())
            } else {
                match export_vstpack_with_options(&prefix, &products, &out_path, format) {
                    Ok(()) => format!("✓ Respaldo exportado en: {}", out_path.display()),
                    Err(e) => format!("Error al exportar: {}", e),
                }
            };
            let _ = tx.send(WorkerEvent::Progress(1.0));
            let _ = tx.send(WorkerEvent::Finished(msg));
        });
    }

    fn start_async_restore(&mut self, pack_path: PathBuf) {
        if self.worker_active {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.worker_rx = Some(rx);
        self.worker_active = true;
        self.progress = Some(0.1);
        let name = pack_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("vstpack")
            .to_string();
        self.status_text = format!("Restaurando {}...", name);
        let prefix = self.wine_prefix.clone();
        thread::spawn(move || {
            let _ = tx.send(WorkerEvent::Log(format!("Restaurando {}...", name)));
            match restore_vstpack(&pack_path, &prefix) {
                Ok(n) => {
                    let _ = tx.send(WorkerEvent::RefreshNeeded);
                    let _ = tx.send(WorkerEvent::Progress(1.0));
                    let _ = tx.send(WorkerEvent::Finished(format!(
                        "✓ Restaurados {} archivos desde {}",
                        n, name
                    )));
                }
                Err(e) => {
                    let _ = tx.send(WorkerEvent::Log(format!("Error al restaurar {}: {}", name, e)));
                    let _ = tx.send(WorkerEvent::Finished(format!("Error al restaurar: {}", e)));
                }
            }
        });
    }

    fn start_async_merge(&mut self, sources: Vec<PathBuf>, out_path: PathBuf) {
        if self.worker_active || sources.is_empty() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.worker_rx = Some(rx);
        self.worker_active = true;
        self.progress = Some(0.1);
        self.status_text = format!("Fusionando {} paquetes...", sources.len());
        thread::spawn(move || {
            let _ = tx.send(WorkerEvent::Log(format!(
                "Fusionando {} paquetes en {}...",
                sources.len(),
                out_path.display()
            )));
            match merge_vstpacks(&sources, &out_path) {
                Ok(n) => {
                    let _ = tx.send(WorkerEvent::Progress(1.0));
                    let _ = tx.send(WorkerEvent::Finished(format!(
                        "✓ Fusionados {} productos en {}",
                        n,
                        out_path.display()
                    )));
                }
                Err(e) => {
                    let _ = tx.send(WorkerEvent::Log(format!("Error al fusionar: {}", e)));
                    let _ = tx.send(WorkerEvent::Finished(format!("Error al fusionar: {}", e)));
                }
            }
        });
    }

    fn push_toast(&mut self, msg: impl Into<String>, color: egui::Color32) {
        let expires = std::time::Instant::now() + std::time::Duration::from_secs(4);
        self.toasts.push((msg.into(), color, expires));
        if self.toasts.len() > 4 {
            let drop_n = self.toasts.len() - 4;
            self.toasts.drain(0..drop_n);
        }
    }

    fn start_async_scan(&mut self) {
        if self.worker_active {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.worker_rx = Some(rx);
        self.worker_active = true;
        self.status_text = String::from("Escaneando plugins...");
        let prefix = self.wine_prefix.clone();
        thread::spawn(move || {
            let wine_runtime = detect_wine_runtime();
            let available_prefixes = discover_wine_prefixes(&prefix);
            let products = scan_installed_plugins(&prefix);
            let count = products.len();
            let _ = tx.send(WorkerEvent::ScanReady {
                products,
                available_prefixes,
                wine_runtime,
            });
            let _ = tx.send(WorkerEvent::Finished(format!("{} plugins detectados", count)));
        });
    }

    fn gh_refresh_auth(&mut self) {
        if self.worker_active {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.worker_rx = Some(rx);
        self.worker_active = true;
        self.status_text = String::from("Consultando sesión y repositorios de GitHub...");
        thread::spawn(move || {
            match github::gh_auth_user() {
                Ok(user) => match github::list_user_repos() {
                    Ok(repos) => {
                        let count = repos.len();
                        let _ = tx.send(WorkerEvent::GhAuthReady {
                            user: Some(user.clone()),
                            repos,
                            error: None,
                        });
                        let _ = tx.send(WorkerEvent::Finished(format!(
                            "GitHub conectado como @{} ({} repos)",
                            user, count
                        )));
                    }
                    Err(e) => {
                        let _ = tx.send(WorkerEvent::GhAuthReady {
                            user: Some(user),
                            repos: Vec::new(),
                            error: Some(e.clone()),
                        });
                        let _ = tx.send(WorkerEvent::Finished(format!("Error listando repos: {}", e)));
                    }
                },
                Err(e) => {
                    let _ = tx.send(WorkerEvent::GhAuthReady {
                        user: None,
                        repos: Vec::new(),
                        error: Some(e.clone()),
                    });
                    let _ = tx.send(WorkerEvent::Finished(format!("GitHub CLI: {}", e)));
                }
            }
        });
    }

    fn gh_create_repo(&mut self) {
        if self.worker_active {
            return;
        }
        let name = self.gh_new_repo_name.trim().to_string();
        if name.is_empty() {
            self.status_text = String::from("Escribe un nombre para el nuevo repositorio");
            return;
        }
        let private = self.gh_new_repo_private;
        let desc = self.gh_new_repo_desc.clone();
        let (tx, rx) = mpsc::channel();
        self.worker_rx = Some(rx);
        self.worker_active = true;
        self.status_text = format!("Creando repositorio '{}' en GitHub...", name);
        thread::spawn(move || {
            match github::create_vault_repo(&name, private, &desc) {
                Ok(full_name) => {
                    let _ = tx.send(WorkerEvent::Log(format!(
                        "✓ Repositorio GitHub creado: {} (release '{}')",
                        full_name,
                        github::VAULT_RELEASE_TAG
                    )));
                    let _ = tx.send(WorkerEvent::GhRepoCreated(full_name.clone()));
                    let _ = tx.send(WorkerEvent::Finished(format!(
                        "✓ Repo creado: {}",
                        full_name
                    )));
                }
                Err(e) => {
                    let _ = tx.send(WorkerEvent::Log(format!("Error creando repo: {}", e)));
                    let _ = tx.send(WorkerEvent::Finished(format!("Error creando repo: {}", e)));
                }
            }
        });
    }

    fn gh_load_catalog(&mut self) {
        if self.worker_active {
            return;
        }
        let repo = self.gh_repo_input.trim().to_string();
        if repo.is_empty() {
            self.status_text = String::from("Selecciona o escribe un repo (usuario/nombre)");
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.worker_rx = Some(rx);
        self.worker_active = true;
        self.status_text = format!("Cargando catálogo de {}...", repo);
        thread::spawn(move || {
            match github::fetch_repo_catalog(&repo) {
                Ok(cat) => {
                    let n = cat.entries.len();
                    let entries = cat.entries.into_iter().map(|e| (e, false)).collect();
                    let _ = tx.send(WorkerEvent::GhCatalogReady {
                        repo: repo.clone(),
                        entries,
                    });
                    let _ = tx.send(WorkerEvent::Finished(format!(
                        "Catálogo cargado desde {}: {} plugins",
                        repo, n
                    )));
                }
                Err(e) => {
                    let _ = tx.send(WorkerEvent::Log(format!(
                        "No se pudo leer catálogo de {}: {}",
                        repo, e
                    )));
                    let _ = tx.send(WorkerEvent::Finished(format!(
                        "Error cargando catálogo: {}",
                        e
                    )));
                }
            }
        });
    }

    fn gh_upload_selected(&mut self) {
        if self.worker_active {
            return;
        }
        let repo = self.gh_repo_input.trim().to_string();
        if repo.is_empty() {
            self.status_text = String::from("Selecciona o crea un repositorio primero");
            return;
        }
        let selected: Vec<PluginProduct> = self
            .products
            .iter()
            .filter(|p| self.gh_upload_selected.contains(&p.name))
            .cloned()
            .collect();
        if selected.is_empty() {
            self.status_text = String::from("Marca al menos un plugin para subir");
            return;
        }
        self.config.last_github_repo = Some(repo.clone());
        save_app_config(&self.config);

        let (tx, rx) = mpsc::channel();
        self.worker_rx = Some(rx);
        self.worker_active = true;
        self.cancel_flag.store(false, Ordering::SeqCst);
        let cancel = Arc::clone(&self.cancel_flag);
        self.progress = Some(0.0);
        let prefix = self.wine_prefix.clone();
        let format = self.gh_upload_format.clone();
        let group_bundles = self.gh_group_bundles;
        thread::spawn(move || {
            let res = github::upload_products_to_repo(
                &prefix,
                &repo,
                &selected,
                format,
                group_bundles,
                &cancel,
                |p, msg| {
                    let _ = tx.send(WorkerEvent::Progress(p));
                    let _ = tx.send(WorkerEvent::Log(msg.to_string()));
                },
            );
            match res {
                Ok(n) => {
                    if let Ok(cat) = github::fetch_repo_catalog(&repo) {
                        let entries = cat.entries.into_iter().map(|e| (e, false)).collect();
                        let _ = tx.send(WorkerEvent::GhCatalogReady {
                            repo: repo.clone(),
                            entries,
                        });
                    }
                    let _ = tx.send(WorkerEvent::Finished(format!(
                        "✓ {} plugin(s) subidos a {}",
                        n, repo
                    )));
                }
                Err(e) => {
                    let _ = tx.send(WorkerEvent::Log(format!("Error subiendo: {}", e)));
                    let _ = tx.send(WorkerEvent::Finished(format!("Error subiendo: {}", e)));
                }
            }
        });
    }

    fn gh_update_single_entry(&mut self, repo: &str, entry: github::GhCatalogEntry) {
        if self.worker_active {
            return;
        }
        let target_repo = repo.trim().to_string();
        if target_repo.is_empty() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.worker_rx = Some(rx);
        self.worker_active = true;
        self.cancel_flag.store(false, Ordering::SeqCst);
        let cancel = Arc::clone(&self.cancel_flag);
        self.progress = Some(0.0);
        let prefix = self.wine_prefix.clone();
        let entry_name = entry.name.clone();
        self.status_text = format!("Actualizando {} desde {}...", entry_name, target_repo);
        thread::spawn(move || {
            let res = github::download_and_install_from_repo(
                &prefix,
                &target_repo,
                &[entry],
                true,
                None,
                &cancel,
                |p, msg| {
                    let _ = tx.send(WorkerEvent::Progress(p));
                    let _ = tx.send(WorkerEvent::Log(msg.to_string()));
                },
            );
            let _ = tx.send(WorkerEvent::RefreshNeeded);
            match res {
                Ok(_) => {
                    let _ = tx.send(WorkerEvent::Finished(format!(
                        "✓ {} actualizado desde {}",
                        entry_name, target_repo
                    )));
                }
                Err(e) => {
                    let _ = tx.send(WorkerEvent::Log(format!("Error actualizando {}: {}", entry_name, e)));
                    let _ = tx.send(WorkerEvent::Finished(format!(
                        "Error actualizando {}: {}",
                        entry_name, e
                    )));
                }
            }
        });
    }

    fn find_cached_update(&self, p: &PluginProduct) -> Option<(String, github::GhCatalogEntry)> {
        let repo = p.source_repo.as_ref()?;
        let entries = self.gh_catalog_cache.get(repo)?;
        let p_lc = p.name.to_lowercase();
        for (entry, _) in entries {
            let matches = if !entry.included_plugins.is_empty() {
                entry.included_plugins.iter().any(|n| n.to_lowercase() == p_lc)
            } else {
                entry.name.to_lowercase() == p_lc
            };
            if matches
                && github::catalog_entry_status(entry, &self.products)
                    == github::CatalogInstallStatus::UpdateAvailable
            {
                return Some((repo.clone(), entry.clone()));
            }
        }
        None
    }

    fn gh_prefetch_all_sources(&mut self) {
        if self.worker_active || self.config.sources.is_empty() {
            return;
        }
        let repos = self.config.sources.clone();
        let (tx, rx) = mpsc::channel();
        self.worker_rx = Some(rx);
        self.worker_active = true;
        self.progress = Some(0.0);
        self.status_text = format!("Sincronizando {} source(s)...", repos.len());
        thread::spawn(move || {
            let total = repos.len().max(1) as f32;
            let mut synced = 0usize;
            for (i, repo) in repos.into_iter().enumerate() {
                let _ = tx.send(WorkerEvent::Log(format!(
                    "[{}/{}] Consultando catálogo de {}...",
                    i + 1,
                    total as usize,
                    repo
                )));
                match github::fetch_repo_catalog(&repo) {
                    Ok(cat) => {
                        let entries = cat.entries.into_iter().map(|e| (e, false)).collect();
                        let _ = tx.send(WorkerEvent::GhCatalogReady { repo, entries });
                        synced += 1;
                    }
                    Err(e) => {
                        let _ = tx.send(WorkerEvent::Log(format!(
                            "Aviso: no se pudo leer {}: {}",
                            repo, e
                        )));
                    }
                }
                let _ = tx.send(WorkerEvent::Progress((i + 1) as f32 / total));
            }
            let _ = tx.send(WorkerEvent::Finished(format!(
                "✓ {} source(s) sincronizadas",
                synced
            )));
        });
    }

    fn gh_download_selected(&mut self, install_after: bool, keep_dir: Option<PathBuf>) {
        if self.worker_active {
            return;
        }
        let repo = self.gh_catalog_repo.trim().to_string();
        let target_repo = if repo.is_empty() {
            self.gh_repo_input.trim().to_string()
        } else {
            repo
        };
        if target_repo.is_empty() {
            self.status_text = String::from("Carga primero el catálogo de un repositorio");
            return;
        }
        let chosen: Vec<github::GhCatalogEntry> = self
            .gh_catalog_entries
            .iter()
            .filter(|(_, sel)| *sel)
            .map(|(e, _)| e.clone())
            .collect();
        if chosen.is_empty() {
            self.status_text = String::from("Marca al menos un plugin del catálogo");
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.worker_rx = Some(rx);
        self.worker_active = true;
        self.cancel_flag.store(false, Ordering::SeqCst);
        let cancel = Arc::clone(&self.cancel_flag);
        self.progress = Some(0.0);
        let prefix = self.wine_prefix.clone();
        thread::spawn(move || {
            let res = github::download_and_install_from_repo(
                &prefix,
                &target_repo,
                &chosen,
                install_after,
                keep_dir.as_deref(),
                &cancel,
                |p, msg| {
                    let _ = tx.send(WorkerEvent::Progress(p));
                    let _ = tx.send(WorkerEvent::Log(msg.to_string()));
                },
            );
            if install_after {
                let _ = tx.send(WorkerEvent::RefreshNeeded);
            }
            match res {
                Ok(n) => {
                    let verb = if install_after {
                        "instalado(s)"
                    } else {
                        "descargado(s)"
                    };
                    let _ = tx.send(WorkerEvent::Finished(format!(
                        "✓ {} plugin(s) {} desde {}",
                        n, verb, target_repo
                    )));
                }
                Err(e) => {
                    let _ = tx.send(WorkerEvent::Log(format!("Error descargando: {}", e)));
                    let _ = tx.send(WorkerEvent::Finished(format!("Error descargando: {}", e)));
                }
            }
        });
    }

    fn poll_worker(&mut self) {
        let mut events = Vec::new();
        if let Some(rx) = &self.worker_rx {
            while let Ok(ev) = rx.try_recv() {
                events.push(ev);
            }
        }
        let mut finished = false;
        for ev in events {
            match ev {
                WorkerEvent::Log(line) => {
                    self.active_op_detail = line.clone();
                    self.logs.push(line);
                    if self.logs.len() > 500 {
                        let drop_n = self.logs.len() - 500;
                        self.logs.drain(0..drop_n);
                    }
                }
                WorkerEvent::Progress(p) => self.progress = Some(p),
                WorkerEvent::QueueItemStatus { index, status } => {
                    if let Some(item) = self.queue.get_mut(index) {
                        item.status = status;
                    }
                }
                WorkerEvent::QueueAppend(item) => self.queue.push(item),
                WorkerEvent::SnapshotReady(snap) => {
                    self.active_snapshot = Some(snap);
                    self.status_text = String::from("Captura iniciada");
                }
                WorkerEvent::CaptureDiffReady {
                    files,
                    reg,
                    target_name,
                } => {
                    self.capture_modal = Some(ManualCaptureModal {
                        active_tab: CaptureTab::Files,
                        file_search: String::new(),
                        reg_search: String::new(),
                        target_product_name: target_name,
                        captured_files: files,
                        captured_reg: reg,
                    });
                }
                WorkerEvent::RefreshNeeded => self.refresh_ecosystem(),
                WorkerEvent::ScanReady {
                    products,
                    available_prefixes,
                    wine_runtime,
                } => {
                    self.products = products;
                    self.sort_products();
                    self.available_prefixes = available_prefixes;
                    self.wine_runtime = wine_runtime;
                    self.selected_product = None;
                    self.selected_receipts_cache.clear();
                    self.cached_receipts_for_idx = None;
                    self.status_text = format!("{} plugins detectados", self.products.len());
                }
                WorkerEvent::GhAuthReady { user, repos, error } => {
                    self.gh_user = user;
                    self.gh_repos = repos;
                    if let Some(err) = error {
                        self.logs.push(format!("GitHub: {}", err));
                    }
                }
                WorkerEvent::GhRepoCreated(full_name) => {
                    self.gh_repo_input = full_name.clone();
                    self.gh_catalog_repo = full_name.clone();
                    self.gh_new_repo_name.clear();
                    self.gh_new_repo_desc.clear();
                    if !self
                        .gh_repos
                        .iter()
                        .any(|r| r.name_with_owner.eq_ignore_ascii_case(&full_name))
                    {
                        self.gh_repos.insert(
                            0,
                            github::GhRepoInfo {
                                name_with_owner: full_name.clone(),
                                is_private: self.gh_new_repo_private,
                            },
                        );
                    }
                    if !self
                        .config
                        .sources
                        .iter()
                        .any(|s| s.eq_ignore_ascii_case(&full_name))
                    {
                        self.config.sources.insert(0, full_name.clone());
                    }
                    self.config.last_github_repo = Some(full_name.clone());
                    save_app_config(&self.config);
                    self.active_source_view = Some(full_name);
                    self.gh_mode_upload = true;
                    self.add_source_modal_open = false;
                }
                WorkerEvent::GhCatalogReady { repo, entries } => {
                    self.gh_catalog_cache.insert(repo.clone(), entries.clone());
                    if self.active_source_view.as_deref() == Some(repo.as_str())
                        || self.gh_catalog_repo == repo
                    {
                        self.gh_catalog_repo = repo.clone();
                        self.gh_catalog_entries = entries;
                    }
                    self.config.last_github_repo = Some(repo);
                    save_app_config(&self.config);
                }
                WorkerEvent::Finished(msg) => {
                    let color = if msg.to_lowercase().contains("error") {
                        theme::DANGER
                    } else if msg.to_lowercase().contains("cancel") {
                        theme::WARNING
                    } else {
                        theme::SUCCESS
                    };
                    if !msg.is_empty() && !msg.ends_with("detectados") {
                        self.push_toast(msg.clone(), color);
                    }
                    self.status_text = msg;
                    self.active_op_detail.clear();
                    self.progress = None;
                    finished = true;
                }
            }
        }
        if finished {
            self.worker_rx = None;
            self.worker_active = false;
            if !self.prefetched_sources && !self.config.sources.is_empty() {
                self.prefetched_sources = true;
                self.gh_prefetch_all_sources();
            }
        }
    }
}

fn build_queue_item(path: PathBuf, installed: &[PluginProduct]) -> QueueItem {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("archivo")
        .to_string();
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_uppercase();
    let meta = read_pe_metadata(&path);
    let size_bytes = dir_size(&path);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_lowercase();
    let already = installed
        .iter()
        .any(|p| p.name.to_lowercase() == stem || p.name.to_lowercase() == meta.product.to_lowercase());

    QueueItem {
        path,
        name,
        vendor: meta.vendor,
        kind: ext,
        version: meta.version,
        size_bytes,
        status: if already {
            String::from("✓ Ya Instalado")
        } else {
            String::from("Pendiente")
        },
        skip: already,
    }
}

fn install_queue_item<F: Fn(&str)>(
    wine_prefix: &Path,
    item: &QueueItem,
    silent: bool,
    auto_bridge: bool,
    log: F,
) -> Result<String, String> {
    install_local_path(wine_prefix, &item.path, silent, auto_bridge, log)
}

impl eframe::App for InstrumentariumApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if !self.applied_initial_maximize {
            self.applied_initial_maximize = true;
            if self.config.maximized {
                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
            }
        }

        let (vp_max, vp_rect) = ctx.input(|i| (i.viewport().maximized, i.viewport().inner_rect));
        let mut cfg_dirty = false;
        if let Some(m) = vp_max {
            if m != self.config.maximized {
                self.config.maximized = m;
                cfg_dirty = true;
            }
        }
        if !self.config.maximized {
            if let Some(rect) = vp_rect {
                let w = rect.width();
                let h = rect.height();
                if w > 200.0 && h > 200.0
                    && (self.config.window_width != Some(w)
                        || self.config.window_height != Some(h))
                {
                    self.config.window_width = Some(w);
                    self.config.window_height = Some(h);
                    cfg_dirty = true;
                }
            }
        }
        if cfg_dirty {
            save_app_config(&self.config);
        }

        self.poll_worker();

        // Global keyboard shortcuts (skip Enter/Delete when typing in a text field)
        let wants_kb = ctx.wants_keyboard_input();
        let (k_f5, k_esc, k_enter, k_del) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::F5),
                i.key_pressed(egui::Key::Escape),
                i.key_pressed(egui::Key::Enter),
                i.key_pressed(egui::Key::Delete),
            )
        });
        if k_f5 && !self.worker_active {
            if let Some(repo) = self.active_source_view.clone() {
                self.gh_repo_input = repo;
                self.gh_load_catalog();
            } else {
                self.start_async_scan();
            }
        }
        if k_esc {
            if self.add_source_modal_open {
                self.add_source_modal_open = false;
            } else if self.live_help_open {
                self.live_help_open = false;
            } else if self.confirm_delete_idx.is_some() {
                self.confirm_delete_idx = None;
                self.confirm_delete_shared.clear();
            } else if self.active_tab == Tab::Installed && !self.search_query.is_empty() {
                self.search_query.clear();
            }
        }
        if !wants_kb
            && self.active_tab == Tab::Installed
            && self.active_source_view.is_none()
            && self.details_modal.is_none()
            && self.capture_modal.is_none()
            && self.export_modal.is_none()
            && !self.add_source_modal_open
            && self.confirm_delete_idx.is_none()
        {
            if let Some(sel) = self.selected_product {
                if k_enter {
                    self.open_product_details(sel);
                } else if k_del {
                    self.request_delete_product(sel);
                }
            }
        }

        // Global Drag & Drop handling (works from any tab)
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if !dropped.is_empty() {
            self.active_tab = Tab::Installer;
            self.enqueue_paths(dropped);
        }
        let hovering_files = ctx.input(|i| !i.raw.hovered_files.is_empty());
        if hovering_files {
            let screen = ctx.screen_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::new("dnd_overlay"),
            ));
            painter.rect_filled(
                screen,
                0.0,
                egui::Color32::from_rgba_unmultiplied(15, 23, 42, 180),
            );
            painter.text(
                screen.center(),
                egui::Align2::CENTER_CENTER,
                "Suelta los archivos aquí para agregarlos a la cola de instalación",
                egui::FontId::proportional(20.0),
                egui::Color32::WHITE,
            );
        }
        if self.worker_active {
            ctx.request_repaint();
            if ctx.input(|i| i.viewport().close_requested()) {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.close_warning_open = true;
            }
        }

        if self.close_warning_open {
            egui::Window::new("Operación en progreso")
                .open(&mut self.close_warning_open)
                .collapsible(false)
                .show(ctx, |ui| {
                    ui.label("Hay una operación en progreso. Espera a que termine antes de cerrar.");
                });
        }

        // Modals
        show_live_help_modal(ctx, &mut self.live_help_open);
        self.show_add_source_modal(ctx);

        if let ExportModalAction::Confirm {
            products,
            format,
            separate_files,
        } = show_export_options_modal(ctx, &mut self.export_modal)
        {
            if separate_files && products.len() > 1 {
                if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                    self.start_async_export_with_options(products, dir, format, true);
                }
            } else {
                let ext = match format {
                    ExportFormat::Zstd3 | ExportFormat::Zstd10 | ExportFormat::Zstd19 => {
                        "vstpack.zst"
                    }
                    ExportFormat::Zip | ExportFormat::Store => "vstpack",
                };
                let default_name = if products.len() == 1 {
                    format!("{}.{}", products[0].name, ext)
                } else {
                    format!("instrumentarium_backup.{}", ext)
                };
                if let Some(out) = rfd::FileDialog::new()
                    .set_file_name(default_name)
                    .save_file()
                {
                    self.start_async_export_with_options(products, out, format, false);
                }
            }
        }

        match show_product_details_modal(ctx, &mut self.details_modal, &self.wine_prefix) {
            DetailsAction::RefreshNeeded => self.refresh_ecosystem(),
            DetailsAction::ExportProduct(idx) => {
                if let Some(p) = self.products.get(idx).cloned() {
                    self.export_modal = Some(ExportOptionsModal {
                        products: vec![p],
                        format: ExportFormat::Zstd3,
                        separate_files: false,
                    });
                }
            }
            DetailsAction::InstallPack(pack_path) => {
                self.start_async_restore(pack_path);
            }
            _ => {}
        }

        match show_manual_capture_modal(ctx, &mut self.capture_modal, &self.products) {
            CaptureAction::Inject {
                product_name,
                files,
                reg_lines,
            } => {
                let n = files.len();
                if let Err(e) = inject_manual_dna(&self.wine_prefix, &product_name, files, reg_lines)
                {
                    self.status_text = format!("Error al inyectar ADN: {}", e);
                } else {
                    self.refresh_ecosystem();
                    self.status_text = format!("ADN inyectado para {} ({} archivos)", product_name, n);
                }
            }
            CaptureAction::Discard => {
                self.status_text = String::from("Captura manual descartada");
            }
            CaptureAction::None => {}
        }

        if let Some(idx) = self.confirm_delete_idx {
            let name = self
                .products
                .get(idx)
                .map(|p| p.name.clone())
                .unwrap_or_default();
            let mut open = true;
            egui::Window::new("Eliminar Producto")
                .open(&mut open)
                .collapsible(false)
                .show(ctx, |ui| {
                    ui.label(format!(
                        "¿Eliminar '{}' y sus binarios/recibos de ADN del disco?",
                        name
                    ));
                    if !self.confirm_delete_shared.is_empty() {
                        ui.add_space(8.0);
                        let preview_limit = 8;
                        let count = self.confirm_delete_shared.len();
                        let preview = self
                            .confirm_delete_shared
                            .iter()
                            .take(preview_limit)
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(", ");
                        let suffix = if count > preview_limit {
                            format!(" y {} más", count - preview_limit)
                        } else {
                            String::new()
                        };
                        egui::Frame::new()
                            .fill(egui::Color32::from_rgba_unmultiplied(245, 158, 11, 28))
                            .stroke(egui::Stroke::new(
                                1.0_f32,
                                egui::Color32::from_rgb(245, 158, 11),
                            ))
                            .corner_radius(6.0)
                            .inner_margin(egui::Margin::same(8))
                            .show(ui, |ui| {
                                ui.colored_label(
                                    egui::Color32::from_rgb(251, 191, 36),
                                    format!(
                                        "⚠ Suite compartida: este recibo también está vinculado a {} plugin(s) más.",
                                        count
                                    ),
                                );
                                ui.label(format!("También se eliminarán: {}{}", preview, suffix));
                            });
                    }
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if ui.add(theme::danger_button("Eliminar definitivamente")).clicked() {
                            if let Some(p) = self.products.get(idx).cloned() {
                                let prefix = self.wine_prefix.clone();
                                let mut errors: Vec<String> = Vec::new();
                                for f in &p.files {
                                    if let Err(e) = crate::tools::safe_remove_within(&prefix, f) {
                                        errors.push(e);
                                    }
                                }
                                let all_rec = load_all_receipts(&self.wine_prefix);
                                for r in receipts_for_product(&p, &all_rec) {
                                    for nf in &r.data.new_files {
                                        if let Err(e) = crate::tools::safe_remove_within(&prefix, Path::new(nf)) {
                                            errors.push(e);
                                        }
                                    }
                                    let _ = safe_remove_path(&r.path);
                                }
                                self.refresh_ecosystem();
                                self.status_text = if errors.is_empty() {
                                    format!("'{}' eliminado", p.name)
                                } else {
                                    format!("'{}' eliminado con {} aviso(s): {}", p.name, errors.len(), errors[0])
                                };
                            }
                            self.confirm_delete_idx = None;
                            self.confirm_delete_shared.clear();
                        }
                        if ui.button("Cancelar").clicked() {
                            self.confirm_delete_idx = None;
                            self.confirm_delete_shared.clear();
                        }
                    });
                });
            if !open {
                self.confirm_delete_idx = None;
                self.confirm_delete_shared.clear();
            }
        }

        // Top HeaderFrame (unified prefix selector + runtime badge)
        egui::TopBottomPanel::top("header").show(ctx, |ui| {
            ui.add_space(6.0);
            egui::Frame::new()
                .fill(egui::Color32::from_rgb(15, 15, 16)) // #0f0f10
                .stroke(egui::Stroke::new(1.0_f32, theme::BORDER))
                .corner_radius(8.0)
                .inner_margin(egui::Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if cfg!(target_os = "windows") {
                            ui.strong("Sistema: Windows Nativo (C:\\)");
                            if self.is_admin {
                                theme::badge(ui, "Administrador", theme::SUCCESS);
                            } else {
                                theme::badge(
                                    ui,
                                    "⚠ Sin permisos Admin (ejecutar como Admin)",
                                    theme::DANGER,
                                );
                            }
                        } else {
                            ui.strong("Prefijo Wine:");
                            let current_str = self.wine_prefix.display().to_string();
                            let mut chosen: Option<PathBuf> = None;
                            egui::ComboBox::from_id_salt("header_prefix_combo")
                                .selected_text(&current_str)
                                .width(280.0)
                                .show_ui(ui, |ui| {
                                    for p in &self.available_prefixes {
                                        let s = p.display().to_string();
                                        if ui.selectable_label(*p == self.wine_prefix, s).clicked() {
                                            chosen = Some(p.clone());
                                        }
                                    }
                                });
                            if let Some(p) = chosen {
                                self.change_prefix(p);
                            }
                            if ui.button("Examinar...").clicked() {
                                if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                                    self.change_prefix(folder);
                                }
                            }
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.menu_button("⚙", |ui| {
                                ui.strong("Tema");
                                let mut theme_changed = false;
                                theme_changed |= ui
                                    .radio_value(&mut self.config.theme_mode, 0, "Graphite Oscuro")
                                    .changed();
                                theme_changed |= ui
                                    .radio_value(&mut self.config.theme_mode, 1, "Claro")
                                    .changed();
                                theme_changed |= ui
                                    .radio_value(&mut self.config.theme_mode, 2, "Alto Contraste")
                                    .changed();
                                if theme_changed {
                                    theme::apply_theme(ctx, self.config.theme_mode);
                                    save_app_config(&self.config);
                                }
                                ui.separator();
                                ui.strong("Escala UI");
                                for (lbl, val) in [
                                    ("90%", 0.9_f32),
                                    ("100%", 1.0_f32),
                                    ("115%", 1.15_f32),
                                    ("125%", 1.25_f32),
                                ] {
                                    if ui
                                        .selectable_label((self.config.ui_scale - val).abs() < 0.01, lbl)
                                        .clicked()
                                    {
                                        self.config.ui_scale = val;
                                        ctx.set_pixels_per_point(val);
                                        save_app_config(&self.config);
                                    }
                                }
                                ui.separator();
                                ui.strong("Carpeta temporal");
                                let temp_label = self
                                    .config
                                    .temp_dir
                                    .as_deref()
                                    .unwrap_or("Sistema por defecto");
                                ui.label(egui::RichText::new(temp_label).small().weak());
                                ui.horizontal(|ui| {
                                    if ui.small_button("Elegir carpeta...").clicked() {
                                        if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                            let s = dir.to_string_lossy().to_string();
                                            tools::set_custom_temp_dir(Some(dir));
                                            self.config.temp_dir = Some(s);
                                            save_app_config(&self.config);
                                            self.push_toast(
                                                "Carpeta temporal actualizada",
                                                theme::SUCCESS,
                                            );
                                        }
                                    }
                                    if self.config.temp_dir.is_some()
                                        && ui.small_button("Restablecer").clicked()
                                    {
                                        tools::set_custom_temp_dir(None);
                                        self.config.temp_dir = None;
                                        save_app_config(&self.config);
                                        self.push_toast(
                                            "Carpeta temporal restablecida",
                                            theme::ACCENT_SOFT,
                                        );
                                    }
                                });
                            });
                            if ui.button("Detección en Ableton Live").clicked() {
                                self.live_help_open = true;
                            }
                            let rt_color = if self.wine_runtime == "No detectado" {
                                theme::DANGER
                            } else {
                                theme::SUCCESS
                            };
                            theme::badge(ui, &self.wine_runtime, rt_color);
                        });
                    });
                });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.active_tab, Tab::Installed, "Plugins Instalados");
                ui.selectable_value(&mut self.active_tab, Tab::Installer, "Instalador por Lotes");
                ui.selectable_value(&mut self.active_tab, Tab::Backup, "Migración & Respaldo");
                ui.selectable_value(&mut self.active_tab, Tab::Tools, "Herramientas");
            });
            ui.add_space(4.0);
        });

        egui::TopBottomPanel::bottom("footer").show(ctx, |ui| {
            if self.logs_drawer_open {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.strong("Consola de Actividad");
                    ui.selectable_value(&mut self.logs_filter_level, 0, "Todos");
                    ui.selectable_value(&mut self.logs_filter_level, 1, "Avisos");
                    ui.selectable_value(&mut self.logs_filter_level, 2, "Errores");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Limpiar").clicked() {
                            self.logs.clear();
                        }
                        if ui.small_button("Copiar logs").clicked() {
                            ui.ctx().copy_text(self.logs.join("\n"));
                            self.push_toast("Logs copiados al portapapeles", theme::ACCENT_SOFT);
                        }
                    });
                });
                egui::Frame::new()
                    .fill(egui::Color32::from_rgb(15, 15, 16))
                    .stroke(egui::Stroke::new(1.0_f32, theme::BORDER))
                    .corner_radius(6.0)
                    .inner_margin(egui::Margin::same(6))
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("global_logs_drawer")
                            .max_height(120.0)
                            .stick_to_bottom(true)
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                for line in &self.logs {
                                    let low = line.to_lowercase();
                                    let is_err = low.contains("error") || low.contains("falló") || low.contains("fallo");
                                    let is_warn = low.contains("aviso") || low.contains("cancel");
                                    if self.logs_filter_level == 1 && !is_warn && !is_err {
                                        continue;
                                    }
                                    if self.logs_filter_level == 2 && !is_err {
                                        continue;
                                    }
                                    let color = if is_err {
                                        theme::DANGER
                                    } else if is_warn {
                                        theme::WARNING
                                    } else if line.starts_with('✓') {
                                        theme::SUCCESS
                                    } else {
                                        theme::TEXT
                                    };
                                    ui.colored_label(color, egui::RichText::new(line).monospace().small());
                                }
                            });
                    });
                ui.separator();
            }

            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if self.worker_active {
                    ui.spinner();
                    let p = self.progress.unwrap_or(0.0);
                    ui.add(
                        egui::ProgressBar::new(p)
                            .desired_width(220.0)
                            .show_percentage()
                            .animate(true),
                    );
                    let detail = if !self.active_op_detail.is_empty() {
                        self.active_op_detail.as_str()
                    } else {
                        self.status_text.as_str()
                    };
                    ui.add(
                        egui::Label::new(egui::RichText::new(detail).color(theme::ACCENT_SOFT))
                            .truncate(),
                    )
                    .on_hover_text(detail);
                    let cancelling = self.cancel_flag.load(Ordering::SeqCst);
                    if ui
                        .add_enabled(
                            !cancelling,
                            theme::danger_button(if cancelling { "Cancelando..." } else { "Cancelar" }),
                        )
                        .clicked()
                    {
                        self.cancel_flag.store(true, Ordering::SeqCst);
                    }
                } else {
                    let st_color = if self.status_text.to_lowercase().contains("error") {
                        theme::DANGER
                    } else if self.status_text.starts_with('✓') {
                        theme::SUCCESS
                    } else {
                        theme::TEXT
                    };
                    ui.colored_label(st_color, &self.status_text);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let label = format!(
                        "{} Logs ({})",
                        if self.logs_drawer_open { "▾" } else { "▸" },
                        self.logs.len()
                    );
                    if ui.selectable_label(self.logs_drawer_open, label).clicked() {
                        self.logs_drawer_open = !self.logs_drawer_open;
                    }
                });
            });
            ui.add_space(4.0);
        });

        // Floating Toast notifications (bottom-right)
        let now = std::time::Instant::now();
        self.toasts.retain(|(_, _, exp)| *exp > now);
        if !self.toasts.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
            egui::Area::new(egui::Id::new("toast_area"))
                .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-16.0, -44.0))
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    for (msg, color, _) in self.toasts.iter().rev() {
                        let bg = egui::Color32::from_rgb(24, 24, 28);
                        egui::Frame::new()
                            .fill(bg)
                            .stroke(egui::Stroke::new(1.0_f32, *color))
                            .corner_radius(6.0)
                            .inner_margin(egui::Margin::symmetric(12, 8))
                            .show(ui, |ui| {
                                ui.colored_label(*color, msg);
                            });
                        ui.add_space(4.0);
                    }
                });
        }

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_space(8.0);
            match self.active_tab {
                Tab::Installed => self.ui_installed_tab(ui),
                Tab::Installer => self.ui_installer_tab(ui),
                Tab::Backup => self.ui_backup_tab(ui),
                Tab::Tools => self.ui_tools_tab(ui),
            }
        });
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        for d in &self.temp_dirs {
            let _ = safe_remove_path(d);
        }
    }
}

impl InstrumentariumApp {
    fn show_add_source_modal(&mut self, ctx: &egui::Context) {
        if !self.add_source_modal_open {
            return;
        }
        let mut open = true;
        let mut close_now = false;
        egui::Window::new("Add Source (Repositorio GitHub)")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(500.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if let Some(user) = &self.gh_user {
                        ui.colored_label(theme::SUCCESS, format!("● Conectado como @{}", user));
                    } else {
                        ui.colored_label(theme::MUTED, "gh CLI sin conectar");
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(!self.worker_active, egui::Button::new("↻ Actualizar repos"))
                            .clicked()
                        {
                            self.gh_refresh_auth();
                        }
                    });
                });
                if self.gh_user.is_none() {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("¿No iniciaste sesión? Ejecuta:").small().weak());
                        ui.monospace("gh auth login");
                        if ui.small_button("Copiar").clicked() {
                            ui.ctx().copy_text(String::from("gh auth login"));
                            self.push_toast("Comando 'gh auth login' copiado", theme::ACCENT_SOFT);
                        }
                    });
                }

                ui.add_space(6.0);
                egui::Frame::new()
                    .fill(theme::SURFACE)
                    .stroke(egui::Stroke::new(1.0_f32, theme::BORDER))
                    .corner_radius(8.0)
                    .inner_margin(egui::Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.strong("Token GitHub (opcional)");
                        ui.label(
                            egui::RichText::new(
                                "Para descargar/leer repos privados sin 'gh' CLI (usa Personal Access Token).",
                            )
                            .small()
                            .weak(),
                        );
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.gh_token_input)
                                    .password(true)
                                    .hint_text("ghp_... o github_pat_...")
                                    .desired_width(280.0),
                            );
                            if ui.button("Guardar Token").clicked() {
                                let trimmed = self.gh_token_input.trim().to_string();
                                let next = if trimmed.is_empty() {
                                    None
                                } else {
                                    Some(trimmed)
                                };
                                github::set_runtime_token(next.clone());
                                self.config.github_token = next;
                                save_app_config(&self.config);
                                self.push_toast(
                                    if self.config.github_token.is_some() {
                                        "Token de GitHub guardado"
                                    } else {
                                        "Token de GitHub eliminado"
                                    },
                                    theme::SUCCESS,
                                );
                            }
                            if self.config.github_token.is_some() && ui.button("Limpiar").clicked() {
                                self.gh_token_input.clear();
                                github::set_runtime_token(None);
                                self.config.github_token = None;
                                save_app_config(&self.config);
                                self.push_toast("Token de GitHub eliminado", theme::ACCENT_SOFT);
                            }
                        });
                    });

                ui.add_space(8.0);

                // Card 1: Add existing repo
                egui::Frame::new()
                    .fill(theme::SURFACE)
                    .stroke(egui::Stroke::new(1.0_f32, theme::BORDER))
                    .corner_radius(8.0)
                    .inner_margin(egui::Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.strong("1. Agregar repositorio existente");
                        ui.label(egui::RichText::new("Conecta un repo tuyo o de otra cuenta para descargar e instalar plugins.").small().weak());
                        ui.add_space(6.0);
                        if !self.gh_repos.is_empty() {
                            let sel_label = if self.add_source_existing_input.is_empty() {
                                "Elegir de mis repos..."
                            } else {
                                self.add_source_existing_input.as_str()
                            };
                            egui::ComboBox::from_id_salt("add_source_repo_combo")
                                .selected_text(sel_label)
                                .width(340.0)
                                .show_ui(ui, |ui| {
                                    for r in &self.gh_repos {
                                        let label = if r.is_private {
                                            format!("{} (privado)", r.name_with_owner)
                                        } else {
                                            r.name_with_owner.clone()
                                        };
                                        if ui
                                            .selectable_label(
                                                self.add_source_existing_input == r.name_with_owner,
                                                label,
                                            )
                                            .clicked()
                                        {
                                            self.add_source_existing_input = r.name_with_owner.clone();
                                        }
                                    }
                                });
                            ui.add_space(4.0);
                        }
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.add_source_existing_input)
                                    .hint_text("usuario/repositorio")
                                    .desired_width(300.0),
                            );
                            if ui
                                .add_enabled(
                                    !self.add_source_existing_input.trim().is_empty(),
                                    theme::primary_button("Agregar Source"),
                                )
                                .clicked()
                            {
                                let repo = github::normalize_repo_spec(&self.add_source_existing_input);
                                if repo.is_empty() {
                                    return;
                                }
                                if !self
                                    .config
                                    .sources
                                    .iter()
                                    .any(|s| s.eq_ignore_ascii_case(&repo))
                                {
                                    self.config.sources.push(repo.clone());
                                }
                                self.config.last_github_repo = Some(repo.clone());
                                save_app_config(&self.config);
                                self.gh_repo_input = repo.clone();
                                self.active_source_view = Some(repo.clone());
                                self.gh_mode_upload = false;
                                self.add_source_existing_input.clear();
                                self.gh_load_catalog();
                                close_now = true;
                            }
                        });
                    });

                ui.add_space(8.0);

                // Card 2: Create new backup repo
                egui::Frame::new()
                    .fill(theme::SURFACE)
                    .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgba_unmultiplied(59, 130, 246, 95)))
                    .corner_radius(8.0)
                    .inner_margin(egui::Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.strong("2. Crear nueva Source (Repo de Backup)");
                        ui.label(egui::RichText::new("Ideal para resguardar tus plugins en GitHub Releases (hasta 2 GB por parte; división automática).").small().weak());
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.label("Nombre:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.gh_new_repo_name)
                                    .hint_text("ej: vst-vault-mixing")
                                    .desired_width(240.0),
                            );
                        });
                        ui.horizontal(|ui| {
                            ui.label("Descripción:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.gh_new_repo_desc)
                                    .hint_text("Opcional")
                                    .desired_width(240.0),
                            );
                        });
                        ui.checkbox(&mut self.gh_new_repo_private, "Privado (recomendado)");
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(
                                    !self.worker_active && !self.gh_new_repo_name.trim().is_empty(),
                                    theme::primary_button("Crear y Agregar Source"),
                                )
                                .clicked()
                            {
                                self.gh_create_repo();
                            }
                            if ui.button("Cerrar").clicked() {
                                close_now = true;
                            }
                        });
                    });
            });
        if !open || close_now {
            self.add_source_modal_open = false;
        }
    }

    fn ui_installed_tab(&mut self, ui: &mut egui::Ui) {
        let mut remove_source_idx: Option<usize> = None;
        let mut select_source: Option<Option<String>> = None;

        ui.horizontal_top(|ui| {
            // SIDEBAR: Sources (estilo Add Sources)
            let sidebar_w = 216.0;
            let full_h = ui.available_height().max(260.0);
            egui::Frame::new()
                .fill(egui::Color32::from_rgb(17, 17, 19))
                .stroke(egui::Stroke::new(
                    1.0_f32,
                    egui::Color32::from_rgba_unmultiplied(237, 237, 237, 20),
                ))
                .corner_radius(8.0)
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    ui.set_min_size(egui::vec2(sidebar_w - 20.0, full_h - 20.0));
                    ui.set_max_width(sidebar_w - 20.0);

                    let local_active = self.active_source_view.is_none();
                    if ui
                        .selectable_label(
                            local_active,
                            format!("Instalados (Local) ({})", self.products.len()),
                        )
                        .clicked()
                    {
                        select_source = Some(None);
                    }

                    ui.add_space(10.0);
                    ui.separator();
                    ui.add_space(6.0);

                    ui.horizontal(|ui| {
                        ui.strong("Sources");
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add_enabled(!self.worker_active, egui::Button::new("↻").small())
                                .on_hover_text("Actualizar sesión gh y repos")
                                .clicked()
                            {
                                self.gh_refresh_auth();
                            }
                            if ui
                                .small_button("+ Add")
                                .on_hover_text("Agregar o crear una Source de GitHub")
                                .clicked()
                            {
                                self.add_source_modal_open = true;
                                if self.gh_user.is_none() && !self.worker_active {
                                    self.gh_refresh_auth();
                                }
                            }
                        });
                    });

                    if let Some(user) = &self.gh_user {
                        ui.colored_label(
                            egui::Color32::from_rgb(74, 222, 128),
                            egui::RichText::new(format!("● @{}", user)).small(),
                        );
                    } else {
                        ui.label(egui::RichText::new("gh CLI sin conectar").small().weak());
                    }
                    ui.add_space(6.0);

                    if self.config.sources.is_empty() {
                        ui.label(
                            egui::RichText::new("Sin Sources configuradas.")
                                .small()
                                .weak(),
                        );
                        ui.add_space(4.0);
                        if ui.add(theme::primary_button("+ Conectar Source")).clicked() {
                            self.add_source_modal_open = true;
                            if self.gh_user.is_none() && !self.worker_active {
                                self.gh_refresh_auth();
                            }
                        }
                    } else {
                        egui::ScrollArea::vertical()
                            .id_salt("sources_sidebar_scroll")
                            .max_height((full_h - 140.0).max(100.0))
                            .show(ui, |ui| {
                                for (si, src) in self.config.sources.iter().enumerate() {
                                    let is_active =
                                        self.active_source_view.as_deref() == Some(src.as_str());
                                    let short = src.split('/').next_back().unwrap_or(src);
                                    let is_priv = self
                                        .gh_repos
                                        .iter()
                                        .find(|r| r.name_with_owner.eq_ignore_ascii_case(src))
                                        .map(|r| r.is_private);
                                    let vis_prefix = match is_priv {
                                        Some(true) => "🔒 ",
                                        Some(false) => "🌐 ",
                                        None => "",
                                    };
                                    ui.vertical(|ui| {
                                        ui.horizontal(|ui| {
                                            let label_resp = ui
                                                .selectable_label(is_active, format!("{}{}", vis_prefix, short))
                                                .on_hover_text(src);
                                            if label_resp.clicked() {
                                                select_source = Some(Some(src.clone()));
                                            }
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    if ui
                                                        .small_button("✕")
                                                        .on_hover_text("Quitar Source de la lista")
                                                        .clicked()
                                                    {
                                                        remove_source_idx = Some(si);
                                                    }
                                                },
                                            );
                                        });
                                        if let Some(entries) = self.gh_catalog_cache.get(src) {
                                            let mut missing = 0usize;
                                            let mut updates = 0usize;
                                            for (e, _) in entries {
                                                match github::catalog_entry_status(e, &self.products) {
                                                    github::CatalogInstallStatus::Available => {
                                                        missing += 1;
                                                    }
                                                    github::CatalogInstallStatus::UpdateAvailable => {
                                                        updates += 1;
                                                    }
                                                    github::CatalogInstallStatus::UpToDate => {}
                                                }
                                            }
                                            ui.horizontal(|ui| {
                                                ui.add_space(6.0);
                                                ui.label(
                                                    egui::RichText::new(format!("{} items", entries.len()))
                                                        .small()
                                                        .weak(),
                                                );
                                                if updates > 0 {
                                                    theme::badge(
                                                        ui,
                                                        &format!("↑ {} actualiz.", updates),
                                                        theme::WARNING,
                                                    );
                                                }
                                                if missing > 0 {
                                                    theme::badge(
                                                        ui,
                                                        &format!("{} nuevos", missing),
                                                        theme::ACCENT_SOFT,
                                                    );
                                                }
                                                if missing == 0 && updates == 0 && !entries.is_empty() {
                                                    theme::badge(ui, "✓ al día", theme::SUCCESS);
                                                }
                                            });
                                        }
                                        ui.add_space(2.0);
                                    });
                                }
                            });
                    }
                });

            ui.add_space(10.0);

            // MAIN RIGHT AREA
            ui.vertical(|ui| {
                if let Some(repo) = self.active_source_view.clone() {
                    self.ui_source_view(ui, &repo);
                } else {
                    self.ui_local_installed_view(ui);
                }
            });
        });

        if let Some(si) = remove_source_idx {
            let removed = self.config.sources.remove(si);
            if self.active_source_view.as_deref() == Some(removed.as_str()) {
                self.active_source_view = None;
            }
            save_app_config(&self.config);
        }
        if let Some(next_view) = select_source {
            match next_view {
                None => self.active_source_view = None,
                Some(repo) => {
                    self.active_source_view = Some(repo.clone());
                    self.gh_repo_input = repo.clone();
                    if let Some(cached) = self.gh_catalog_cache.get(&repo) {
                        self.gh_catalog_repo = repo;
                        self.gh_catalog_entries = cached.clone();
                    } else if !self.worker_active {
                        self.gh_catalog_entries.clear();
                        self.gh_catalog_repo = repo;
                        self.gh_load_catalog();
                    }
                }
            }
        }
    }

    fn ui_source_view(&mut self, ui: &mut egui::Ui, repo: &str) {
        // Distinctive Source Banner
        egui::Frame::new()
            .fill(egui::Color32::from_rgba_unmultiplied(30, 58, 138, 60))
            .stroke(egui::Stroke::new(
                1.0_f32,
                egui::Color32::from_rgba_unmultiplied(96, 165, 250, 120),
            ))
            .corner_radius(8.0)
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.colored_label(
                        egui::Color32::from_rgb(147, 197, 253),
                        egui::RichText::new(format!("Source: {}", repo)).strong(),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("← Volver a Instalados").clicked() {
                            self.active_source_view = None;
                        }
                        if ui
                            .add_enabled(!self.worker_active, egui::Button::new("↻ Recargar"))
                            .clicked()
                        {
                            self.gh_repo_input = repo.to_string();
                            self.gh_load_catalog();
                        }
                    });
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.selectable_value(
                        &mut self.gh_mode_upload,
                        false,
                        format!(
                            "⬇ Instalar desde Source ({} en catálogo)",
                            self.gh_catalog_entries.len()
                        ),
                    );
                    ui.selectable_value(
                        &mut self.gh_mode_upload,
                        true,
                        format!("⬆ Subir Backup a esta Source ({} locales)", self.products.len()),
                    );
                });
            });

        ui.add_space(8.0);
        let list_h = (ui.available_height() - 120.0).max(160.0);

        if self.gh_mode_upload {
            ui.horizontal(|ui| {
                ui.label("Filtrar:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.gh_upload_filter).desired_width(170.0),
                );
                let q = self.gh_upload_filter.to_lowercase();
                if ui.small_button("Todos").clicked() {
                    for p in &self.products {
                        if q.is_empty()
                            || p.name.to_lowercase().contains(&q)
                            || p.vendor.to_lowercase().contains(&q)
                        {
                            self.gh_upload_selected.insert(p.name.clone());
                        }
                    }
                }
                if ui.small_button("Ninguno").clicked() {
                    self.gh_upload_selected.clear();
                }
                if ui.small_button("Invertir").clicked() {
                    for p in &self.products {
                        if q.is_empty()
                            || p.name.to_lowercase().contains(&q)
                            || p.vendor.to_lowercase().contains(&q)
                        {
                            if !self.gh_upload_selected.remove(&p.name) {
                                self.gh_upload_selected.insert(p.name.clone());
                            }
                        }
                    }
                }
                ui.checkbox(&mut self.gh_group_bundles, "Agrupar bundles");
                egui::ComboBox::from_id_salt("src_up_fmt")
                    .selected_text(match self.gh_upload_format {
                        ExportFormat::Zstd3 => "Zstd3",
                        ExportFormat::Zstd10 => "Zstd10",
                        ExportFormat::Zstd19 => "Zstd19",
                        ExportFormat::Zip => "ZIP",
                        ExportFormat::Store => "Store",
                    })
                    .width(72.0)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.gh_upload_format, ExportFormat::Zstd3, "Zstd3");
                        ui.selectable_value(&mut self.gh_upload_format, ExportFormat::Zstd10, "Zstd10");
                        ui.selectable_value(&mut self.gh_upload_format, ExportFormat::Zip, "ZIP");
                    });
                let sel_count = self
                    .products
                    .iter()
                    .filter(|p| self.gh_upload_selected.contains(&p.name))
                    .count();
                ui.label(format!("{} / {} sel.", sel_count, self.products.len()));
            });
            ui.add_space(6.0);
            let q = self.gh_upload_filter.to_lowercase();
            egui::ScrollArea::vertical()
                .id_salt("src_upload_list")
                .max_height(list_h)
                .show(ui, |ui| {
                    egui::Grid::new("src_upload_grid")
                        .striped(true)
                        .spacing([12.0, 5.0])
                        .show(ui, |ui| {
                            ui.strong("Sel");
                            ui.strong("Plugin");
                            ui.strong("Fabricante");
                            ui.strong("Bundle");
                            ui.strong("Tamaño propio");
                            ui.end_row();
                            for p in &self.products {
                                if !q.is_empty()
                                    && !p.name.to_lowercase().contains(&q)
                                    && !p.vendor.to_lowercase().contains(&q)
                                {
                                    continue;
                                }
                                let mut checked = self.gh_upload_selected.contains(&p.name);
                                if ui.checkbox(&mut checked, "").changed() {
                                    if checked {
                                        self.gh_upload_selected.insert(p.name.clone());
                                    } else {
                                        self.gh_upload_selected.remove(&p.name);
                                    }
                                }
                                ui.label(&p.name);
                                ui.label(&p.vendor);
                                if let Some(b) = &p.bundle_name {
                                    ui.colored_label(
                                        egui::Color32::from_rgb(251, 191, 36),
                                        format!("{} ({})", b, format_size(p.bundle_size_bytes)),
                                    );
                                } else {
                                    ui.label("-");
                                }
                                ui.monospace(format_size(p.size_bytes));
                                ui.end_row();
                            }
                        });
                });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let sel_count = self
                    .products
                    .iter()
                    .filter(|p| self.gh_upload_selected.contains(&p.name))
                    .count();
                if self.worker_active {
                    if ui.button("Cancelar").clicked() {
                        self.cancel_flag.store(true, Ordering::SeqCst);
                    }
                } else if ui
                    .add_enabled(
                        sel_count > 0,
                        theme::primary_button("Subir Seleccionados a esta Source"),
                    )
                    .clicked()
                {
                    self.gh_repo_input = repo.to_string();
                    self.gh_upload_selected();
                }
            });
        } else {
            let mut single_update_req: Option<github::GhCatalogEntry> = None;
            ui.horizontal(|ui| {
                ui.label("Filtrar:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.gh_catalog_filter).desired_width(180.0),
                );
                let q = self.gh_catalog_filter.to_lowercase();
                if ui.small_button("Todos").clicked() {
                    for (entry, sel) in &mut self.gh_catalog_entries {
                        if q.is_empty()
                            || entry.name.to_lowercase().contains(&q)
                            || entry.vendor.to_lowercase().contains(&q)
                        {
                            *sel = true;
                        }
                    }
                }
                if ui.small_button("Solo faltantes").clicked() {
                    for (entry, sel) in &mut self.gh_catalog_entries {
                        *sel = github::catalog_entry_status(entry, &self.products)
                            == github::CatalogInstallStatus::Available;
                    }
                }
                if ui.small_button("Solo actualizaciones").clicked() {
                    for (entry, sel) in &mut self.gh_catalog_entries {
                        *sel = github::catalog_entry_status(entry, &self.products)
                            == github::CatalogInstallStatus::UpdateAvailable;
                    }
                }
                if ui.small_button("Ninguno").clicked() {
                    for (_, sel) in &mut self.gh_catalog_entries {
                        *sel = false;
                    }
                }
                if ui.small_button("Invertir").clicked() {
                    for (entry, sel) in &mut self.gh_catalog_entries {
                        if q.is_empty()
                            || entry.name.to_lowercase().contains(&q)
                            || entry.vendor.to_lowercase().contains(&q)
                        {
                            *sel = !*sel;
                        }
                    }
                }
                let sel_count = self.gh_catalog_entries.iter().filter(|(_, s)| *s).count();
                ui.label(format!(
                    "{} / {} sel.",
                    sel_count,
                    self.gh_catalog_entries.len()
                ));
            });
            ui.add_space(6.0);
            if self.gh_catalog_entries.is_empty() {
                ui.label("Esta Source todavía no tiene plugins en su catálogo. Usa 'Subir Backup' o pulsa '↻ Recargar'.");
            } else {
                let q = self.gh_catalog_filter.to_lowercase();
                egui::ScrollArea::vertical()
                    .id_salt("src_catalog_list")
                    .max_height(list_h)
                    .show(ui, |ui| {
                        egui::Grid::new("src_catalog_grid")
                            .striped(true)
                            .spacing([12.0, 5.0])
                            .show(ui, |ui| {
                                ui.strong("Sel");
                                ui.strong("Plugin / Bundle");
                                ui.strong("Fabricante");
                                ui.strong("Tipo");
                                ui.strong("Tamaño");
                                ui.strong("Estado");
                                ui.end_row();
                                for (entry, sel) in &mut self.gh_catalog_entries {
                                    if !q.is_empty()
                                        && !entry.name.to_lowercase().contains(&q)
                                        && !entry.vendor.to_lowercase().contains(&q)
                                    {
                                        continue;
                                    }
                                    let status = github::catalog_entry_status(entry, &self.products);
                                    ui.checkbox(sel, "");
                                    ui.label(&entry.name);
                                    ui.label(&entry.vendor);
                                    let mut badges = Vec::new();
                                    if entry.is_bundle {
                                        badges.push("[Bundle]".to_string());
                                    }
                                    if !entry.parts.is_empty() {
                                        badges.push(format!("[{} partes]", entry.parts.len()));
                                    }
                                    if badges.is_empty() {
                                        ui.monospace("-");
                                    } else {
                                        ui.colored_label(
                                            egui::Color32::from_rgb(147, 197, 253),
                                            badges.join(" "),
                                        );
                                    }
                                    ui.monospace(format_size(entry.size_bytes));
                                    match status {
                                        github::CatalogInstallStatus::UpToDate => {
                                            ui.colored_label(
                                                egui::Color32::from_rgb(74, 222, 128),
                                                "✓ Ya instalado",
                                            );
                                        }
                                        github::CatalogInstallStatus::UpdateAvailable => {
                                            ui.horizontal(|ui| {
                                                ui.colored_label(
                                                    theme::WARNING,
                                                    "↑ Actualización",
                                                );
                                                if ui
                                                    .add_enabled(
                                                        !self.worker_active,
                                                        egui::Button::new("↻ Actualizar").small(),
                                                    )
                                                    .clicked()
                                                {
                                                    single_update_req = Some(entry.clone());
                                                }
                                            });
                                        }
                                        github::CatalogInstallStatus::Available => {
                                            ui.label("Disponible");
                                        }
                                    }
                                    ui.end_row();
                                }
                            });
                    });
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let sel_count = self.gh_catalog_entries.iter().filter(|(_, s)| *s).count();
                let missing_count = self
                    .gh_catalog_entries
                    .iter()
                    .filter(|(entry, _)| {
                        github::catalog_entry_status(entry, &self.products)
                            == github::CatalogInstallStatus::Available
                    })
                    .count();
                let updates_count = self
                    .gh_catalog_entries
                    .iter()
                    .filter(|(entry, _)| {
                        github::catalog_entry_status(entry, &self.products)
                            == github::CatalogInstallStatus::UpdateAvailable
                    })
                    .count();
                if self.worker_active {
                    if ui.button("Cancelar").clicked() {
                        self.cancel_flag.store(true, Ordering::SeqCst);
                    }
                } else {
                    if updates_count > 0
                        && ui
                            .add(theme::primary_button(format!(
                                "↻ Actualizar Todos ({})",
                                updates_count
                            )))
                            .clicked()
                    {
                        for (entry, sel) in &mut self.gh_catalog_entries {
                            *sel = github::catalog_entry_status(entry, &self.products)
                                == github::CatalogInstallStatus::UpdateAvailable;
                        }
                        self.gh_catalog_repo = repo.to_string();
                        self.gh_download_selected(true, None);
                    }
                    if ui
                        .add_enabled(
                            missing_count > 0,
                            theme::primary_button(format!(
                                "Instalar Todos los Faltantes ({})",
                                missing_count
                            )),
                        )
                        .clicked()
                    {
                        for (entry, sel) in &mut self.gh_catalog_entries {
                            *sel = github::catalog_entry_status(entry, &self.products)
                                == github::CatalogInstallStatus::Available;
                        }
                        self.gh_catalog_repo = repo.to_string();
                        self.gh_download_selected(true, None);
                    }
                    if ui
                        .add_enabled(
                            sel_count > 0,
                            egui::Button::new("Descargar e Instalar Seleccionados"),
                        )
                        .clicked()
                    {
                        self.gh_catalog_repo = repo.to_string();
                        self.gh_download_selected(true, None);
                    }
                    if ui
                        .add_enabled(
                            sel_count > 0,
                            egui::Button::new("Solo Descargar a Carpeta..."),
                        )
                        .clicked()
                    {
                        if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                            self.gh_catalog_repo = repo.to_string();
                            self.gh_download_selected(false, Some(dir));
                        }
                    }
                }
            });
            if let Some(entry) = single_update_req {
                self.gh_update_single_entry(repo, entry);
            }
        }

        if self.worker_active || !self.logs.is_empty() {
            ui.add_space(6.0);
            egui::Frame::new()
                .fill(egui::Color32::from_rgb(15, 15, 16))
                .stroke(egui::Stroke::new(
                    1.0_f32,
                    egui::Color32::from_rgba_unmultiplied(237, 237, 237, 20),
                ))
                .corner_radius(6.0)
                .inner_margin(egui::Margin::same(6))
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("src_logs_scroll")
                        .max_height(64.0)
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            for line in self.logs.iter().rev().take(15).rev() {
                                ui.monospace(line);
                            }
                        });
                });
        }
    }

    fn ui_local_installed_view(&mut self, ui: &mut egui::Ui) {
        // Filter & Source Filter & Group Bundles & Top Controls
        let mut known_sources: Vec<String> = self.config.sources.clone();
        for p in &self.products {
            if let Some(sr) = &p.source_repo {
                if !known_sources.iter().any(|s| s.eq_ignore_ascii_case(sr)) {
                    known_sources.push(sr.clone());
                }
            }
        }
        known_sources.sort();
        known_sources.dedup();

        let mut reload_repo_req: Option<String> = None;

        ui.horizontal_wrapped(|ui| {
            ui.label("Filtrar:");
            ui.add(egui::TextEdit::singleline(&mut self.search_query).desired_width(160.0));
            if !self.search_query.is_empty() && ui.button("✕").clicked() {
                self.search_query.clear();
            }
            let src_label = match self.source_filter_local.as_str() {
                "" => "Todas las Sources",
                "__local__" => "Local",
                other => other,
            };
            egui::ComboBox::from_id_salt("local_source_filter")
                .selected_text(src_label)
                .width(135.0)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.source_filter_local, String::new(), "Todas las Sources");
                    ui.selectable_value(&mut self.source_filter_local, String::from("__local__"), "Local");
                    for s in &known_sources {
                        ui.selectable_value(&mut self.source_filter_local, s.clone(), s);
                    }
                });
            ui.checkbox(&mut self.group_bundles_local, "Agrupar bundles");
            if !known_sources.is_empty() {
                let any_expanded = known_sources
                    .iter()
                    .any(|s| !self.collapsed_repos_local.contains(s))
                    || !self.collapsed_repos_local.contains("__local__");
                if ui
                    .button(if any_expanded {
                        "▸ Colapsar repos"
                    } else {
                        "▾ Desplegar repos"
                    })
                    .clicked()
                {
                    if any_expanded {
                        for s in &known_sources {
                            self.collapsed_repos_local.insert(s.clone());
                        }
                        self.collapsed_repos_local.insert(String::from("__local__"));
                    } else {
                        self.collapsed_repos_local.clear();
                    }
                }
                if ui
                    .add_enabled(!self.worker_active, egui::Button::new("↻ Sync Sources"))
                    .clicked()
                {
                    self.gh_prefetch_all_sources();
                }
            }
            if ui.button("Carpeta VST3").clicked() {
                open_folder_in_fm(
                    &get_drive_c_path(&self.wine_prefix).join("Program Files/Common Files/VST3"),
                );
            }
            if ui.button("Carpeta VST2").clicked() {
                open_folder_in_fm(
                    &get_drive_c_path(&self.wine_prefix).join("Program Files/VSTPlugins"),
                );
            }
            if ui.button("Actualizar").clicked() {
                self.start_async_scan();
            }
        });
        ui.add_space(6.0);

        let tokens: Vec<String> = self
            .search_query
            .to_lowercase()
            .split_whitespace()
            .map(String::from)
            .collect();

        // Collect visible local product indices
        let mut visible_indices: Vec<usize> = Vec::new();
        for (idx, p) in self.products.iter().enumerate() {
            let has_fmt = (self.filter_vst3 && p.formats.contains("VST3"))
                || (self.filter_vst2 && p.formats.contains("VST2"))
                || (self.filter_clap && p.formats.contains("CLAP"))
                || p.formats.contains("Standalone");
            if !has_fmt {
                continue;
            }
            if !self.source_filter_local.is_empty() {
                if self.source_filter_local == "__local__" {
                    if p.source_repo.is_some() {
                        continue;
                    }
                } else if p.source_repo.as_deref() != Some(self.source_filter_local.as_str()) {
                    continue;
                }
            }
            if !tokens.is_empty() {
                let fmts = p.formats.iter().cloned().collect::<Vec<_>>().join(" ");
                let haystack = format!("{} {} {}", p.name, p.vendor, fmts).to_lowercase();
                if !tokens.iter().all(|t| haystack.contains(t)) {
                    continue;
                }
            }
            visible_indices.push(idx);
        }

        // Build rows folded by Repo/Source, then Local (Sin Source)
        enum TableRow {
            RepoHeader {
                key: String,
                label: String,
                is_source: bool,
                installed_count: usize,
                total_count: usize,
                updates_count: usize,
                collapsed: bool,
            },
            BundleHeader {
                key: String,
                indices: Vec<usize>,
                total_size: u64,
                expanded: bool,
            },
            Plugin {
                idx: usize,
                indented: bool,
            },
            RemoteCatalogItem {
                repo: String,
                entry: github::GhCatalogEntry,
                status: github::CatalogInstallStatus,
                installed_idx: Option<usize>,
            },
        }
        let mut rows: Vec<TableRow> = Vec::new();
        let mut shown_product_indices: std::collections::HashSet<usize> =
            std::collections::HashSet::new();

        // 1. Source / Repo sections
        for repo in &known_sources {
            if !self.source_filter_local.is_empty()
                && self.source_filter_local != *repo
            {
                continue;
            }
            let repo_short = repo.split('/').next_back().unwrap_or(repo);
            let collapsed = self.collapsed_repos_local.contains(repo);
            let cached_entries: Vec<github::GhCatalogEntry> = self
                .gh_catalog_cache
                .get(repo)
                .map(|v| v.iter().map(|(e, _)| e.clone()).collect())
                .unwrap_or_default();

            let mut sec_rows: Vec<TableRow> = Vec::new();
            let mut installed_in_sec = 0usize;
            let mut updates_in_sec = 0usize;
            let mut matched_from_repo: std::collections::HashSet<usize> =
                std::collections::HashSet::new();

            for entry in cached_entries {
                if !tokens.is_empty() {
                    let hay = format!(
                        "{} {} {}",
                        entry.name,
                        entry.vendor,
                        entry.formats.join(" ")
                    )
                    .to_lowercase();
                    if !tokens.iter().all(|t| hay.contains(t)) {
                        continue;
                    }
                }
                let status = github::catalog_entry_status(&entry, &self.products);
                let target_match_lc = entry.name.to_lowercase();
                let inst_idx = self.products.iter().position(|p| {
                    let p_lc = p.name.to_lowercase();
                    if !entry.included_plugins.is_empty() {
                        entry.included_plugins.iter().any(|n| n.to_lowercase() == p_lc)
                    } else {
                        p_lc == target_match_lc
                    }
                });
                if let Some(ii) = inst_idx {
                    matched_from_repo.insert(ii);
                    shown_product_indices.insert(ii);
                }
                if status != github::CatalogInstallStatus::Available {
                    installed_in_sec += 1;
                }
                if status == github::CatalogInstallStatus::UpdateAvailable {
                    updates_in_sec += 1;
                }
                sec_rows.push(TableRow::RemoteCatalogItem {
                    repo: repo.clone(),
                    entry,
                    status,
                    installed_idx: inst_idx,
                });
            }

            // Include any locally installed products tagged with this repo not listed in catalog
            for &idx in &visible_indices {
                if matched_from_repo.contains(&idx) {
                    continue;
                }
                if self.products[idx]
                    .source_repo
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case(repo))
                {
                    shown_product_indices.insert(idx);
                    installed_in_sec += 1;
                    sec_rows.push(TableRow::Plugin { idx, indented: true });
                }
            }

            let total_in_sec = sec_rows.len();
            if total_in_sec == 0 && !tokens.is_empty() {
                continue;
            }
            rows.push(TableRow::RepoHeader {
                key: repo.clone(),
                label: repo_short.to_string(),
                is_source: true,
                installed_count: installed_in_sec,
                total_count: total_in_sec,
                updates_count: updates_in_sec,
                collapsed,
            });
            if !collapsed {
                rows.extend(sec_rows);
            }
        }

        // 2. Local (Sin Source) section
        if self.source_filter_local.is_empty() || self.source_filter_local == "__local__" {
            let local_indices: Vec<usize> = visible_indices
                .iter()
                .copied()
                .filter(|idx| {
                    !shown_product_indices.contains(idx)
                        && self.products[*idx].source_repo.is_none()
                })
                .collect();
            if !local_indices.is_empty() {
                let local_key = String::from("__local__");
                let collapsed = self.collapsed_repos_local.contains(&local_key);
                rows.push(TableRow::RepoHeader {
                    key: local_key,
                    label: String::from("Local (Sin Source)"),
                    is_source: false,
                    installed_count: local_indices.len(),
                    total_count: local_indices.len(),
                    updates_count: 0,
                    collapsed,
                });
                if !collapsed {
                    if self.group_bundles_local && tokens.is_empty() {
                        let mut bundle_groups: std::collections::BTreeMap<String, Vec<usize>> =
                            std::collections::BTreeMap::new();
                        let mut standalone_rows: Vec<usize> = Vec::new();
                        for idx in local_indices {
                            if let Some(bname) = &self.products[idx].bundle_name {
                                bundle_groups.entry(bname.clone()).or_default().push(idx);
                            } else {
                                standalone_rows.push(idx);
                            }
                        }
                        for (bname, group) in bundle_groups {
                            if group.len() >= 2 {
                                let own_sum: u64 =
                                    group.iter().map(|&i| self.products[i].size_bytes).sum();
                                let shared_sz = self.products[group[0]].bundle_size_bytes;
                                let expanded = self.expanded_bundles_local.contains(&bname);
                                rows.push(TableRow::BundleHeader {
                                    key: bname,
                                    total_size: own_sum.saturating_add(shared_sz),
                                    indices: group.clone(),
                                    expanded,
                                });
                                if expanded {
                                    for idx in group {
                                        rows.push(TableRow::Plugin { idx, indented: true });
                                    }
                                }
                            } else {
                                standalone_rows.extend(group);
                            }
                        }
                        for idx in standalone_rows {
                            rows.push(TableRow::Plugin { idx, indented: true });
                        }
                    } else {
                        for idx in local_indices {
                            rows.push(TableRow::Plugin { idx, indented: true });
                        }
                    }
                }
            }
        }
        let visible_count = rows.len();

        let mut open_idx: Option<usize> = None;
        let mut delete_idx: Option<usize> = None;
        let mut export_idx: Option<usize> = None;
        let mut bridge_idx: Option<usize> = None;
        let mut upload_idx: Option<usize> = None;
        let mut goto_source: Option<String> = None;
        let mut update_from_source_req: Option<(String, github::GhCatalogEntry)> = None;

        let panel_height = (ui.available_height() - 50.0).max(220.0);
        let total_w = ui.available_width().max(480.0);
        let right_w = (total_w * 0.31).clamp(260.0, 380.0);
        let left_w = (total_w - right_w - 12.0).max(220.0);

        ui.horizontal_top(|ui| {
            // LEFT: Master Table (explicit max_width prevents overflowing onto Inspector)
            ui.allocate_ui_with_layout(
                egui::vec2(left_w, panel_height),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_max_width(left_w);
                    ui.set_clip_rect(ui.max_rect());
                    if visible_count == 0 && !self.products.is_empty() {
                        ui.add_space(40.0);
                        ui.vertical_centered(|ui| {
                            ui.strong(format!("Sin coincidencias para '{}'", self.search_query));
                            ui.add_space(6.0);
                            if ui.button("Limpiar filtros").clicked() {
                                self.search_query.clear();
                                self.source_filter_local.clear();
                                self.filter_vst3 = true;
                                self.filter_vst2 = true;
                                self.filter_clap = true;
                            }
                        });
                    } else {
                    egui::ScrollArea::both()
                        .id_salt("plugins_table_scroll")
                        .max_width(left_w)
                        .max_height(panel_height)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            egui::Grid::new("plugins_grid")
                                .striped(true)
                                .spacing([10.0, 5.0])
                                .show(ui, |ui| {
                                    let mut sort_clicked: Option<SortColumn> = None;
                                    let mut header_btn = |ui: &mut egui::Ui, label: &str, col: SortColumn| {
                                        let arrow = if self.sort_col == col {
                                            if self.sort_asc { " ▲" } else { " ▼" }
                                        } else {
                                            ""
                                        };
                                        if ui
                                            .button(egui::RichText::new(format!("{}{}", label, arrow)).strong())
                                            .clicked()
                                        {
                                            sort_clicked = Some(col);
                                        }
                                    };

                                    ui.strong("Inst.")
                                        .on_hover_text("Marcar para instalar / Desmarcar para desinstalar");
                                    header_btn(ui, "Producto / Plugin", SortColumn::Name);
                                    header_btn(ui, "Fabricante", SortColumn::Vendor);
                                    ui.horizontal(|ui| {
                                        header_btn(ui, "Formatos", SortColumn::Formats);
                                        ui.menu_button("▾", |ui| {
                                            ui.checkbox(&mut self.filter_vst3, "VST3");
                                            ui.checkbox(&mut self.filter_vst2, "VST2");
                                            ui.checkbox(&mut self.filter_clap, "CLAP");
                                        });
                                    });
                                    ui.strong("App");
                                    ui.strong("Source");
                                    header_btn(ui, "Tracking", SortColumn::Tracking);
                                    header_btn(ui, "Versión", SortColumn::Version);
                                    header_btn(ui, "Tamaño", SortColumn::Size);
                                    ui.end_row();

                                    if let Some(col) = sort_clicked {
                                        if self.sort_col == col {
                                            self.sort_asc = !self.sort_asc;
                                        } else {
                                            self.sort_col = col;
                                            self.sort_asc = true;
                                        }
                                        self.sort_products();
                                        self.selected_product = None;
                                        self.cached_receipts_for_idx = None;
                                    }

                                    for row in rows {
                                        match row {
                                            TableRow::RepoHeader {
                                                key,
                                                label,
                                                is_source,
                                                installed_count,
                                                total_count,
                                                updates_count,
                                                collapsed,
                                            } => {
                                                if is_source {
                                                    if ui
                                                        .add_enabled(
                                                            !self.worker_active,
                                                            egui::Button::new("↻").small(),
                                                        )
                                                        .on_hover_text(format!("Recargar catálogo de {}", key))
                                                        .clicked()
                                                    {
                                                        reload_repo_req = Some(key.clone());
                                                    }
                                                } else {
                                                    ui.label("");
                                                }
                                                let arrow = if collapsed { "▸" } else { "▾" };
                                                let header_text = if is_source {
                                                    format!("{} {} ({}/{})", arrow, label, installed_count, total_count)
                                                } else {
                                                    format!("{} {} ({})", arrow, label, total_count)
                                                };
                                                if ui
                                                    .selectable_label(
                                                        false,
                                                        egui::RichText::new(header_text)
                                                            .strong()
                                                            .color(if is_source {
                                                                theme::ACCENT_SOFT
                                                            } else {
                                                                theme::TEXT
                                                            }),
                                                    )
                                                    .on_hover_text(&key)
                                                    .clicked()
                                                {
                                                    if collapsed {
                                                        self.collapsed_repos_local.remove(&key);
                                                    } else {
                                                        self.collapsed_repos_local.insert(key);
                                                    }
                                                }
                                                ui.label(
                                                    egui::RichText::new(if is_source {
                                                        "Repo / Source"
                                                    } else {
                                                        "Local"
                                                    })
                                                    .small()
                                                    .weak(),
                                                );
                                                if updates_count > 0 {
                                                    theme::badge(
                                                        ui,
                                                        &format!("↑ {} act.", updates_count),
                                                        theme::WARNING,
                                                    );
                                                } else {
                                                    theme::badge(
                                                        ui,
                                                        if is_source { "REPO" } else { "LOCAL" },
                                                        if is_source {
                                                            theme::ACCENT_SOFT
                                                        } else {
                                                            theme::MUTED
                                                        },
                                                    );
                                                }
                                                ui.label("-");
                                                if is_source {
                                                    ui.monospace(if total_count == 0 {
                                                        "sin cache"
                                                    } else {
                                                        &label
                                                    });
                                                } else {
                                                    ui.label("-");
                                                }
                                                ui.label("-");
                                                ui.label("-");
                                                ui.label("-");
                                                ui.end_row();
                                            }
                                            TableRow::RemoteCatalogItem {
                                                repo,
                                                entry,
                                                status,
                                                installed_idx,
                                            } => {
                                                let is_inst = status
                                                    != github::CatalogInstallStatus::Available;
                                                let mut checked = is_inst;
                                                let tip = if is_inst {
                                                    "Desmarcar para desinstalar"
                                                } else {
                                                    "Marcar para descargar e instalar"
                                                };
                                                if ui
                                                    .add_enabled(
                                                        !self.worker_active,
                                                        egui::Checkbox::new(&mut checked, ""),
                                                    )
                                                    .on_hover_text(tip)
                                                    .changed()
                                                {
                                                    if checked && !is_inst {
                                                        update_from_source_req =
                                                            Some((repo.clone(), entry.clone()));
                                                    } else if !checked && is_inst {
                                                        if let Some(ii) = installed_idx {
                                                            delete_idx = Some(ii);
                                                        }
                                                    }
                                                }
                                                let selected = installed_idx.is_some()
                                                    && self.selected_product == installed_idx;
                                                let name_resp = ui.selectable_label(
                                                    selected,
                                                    format!("   {}", entry.name),
                                                );
                                                if name_resp.clicked() {
                                                    if let Some(ii) = installed_idx {
                                                        self.selected_product = Some(ii);
                                                    }
                                                }
                                                if name_resp.double_clicked() {
                                                    if let Some(ii) = installed_idx {
                                                        open_idx = Some(ii);
                                                    }
                                                }
                                                ui.label(&entry.vendor);
                                                ui.horizontal(|ui| {
                                                    ui.spacing_mut().item_spacing.x = 4.0;
                                                    if entry.is_bundle {
                                                        theme::badge(ui, "BUNDLE", theme::WARNING);
                                                    } else if entry.formats.is_empty() {
                                                        ui.label("-");
                                                    } else {
                                                        for fmt in &entry.formats {
                                                            theme::badge(
                                                                ui,
                                                                fmt,
                                                                theme::format_badge_color(fmt),
                                                            );
                                                        }
                                                    }
                                                });
                                                ui.label("-");
                                                match status {
                                                    github::CatalogInstallStatus::UpToDate => {
                                                        ui.colored_label(
                                                            theme::SUCCESS,
                                                            "✓ Instalado",
                                                        );
                                                    }
                                                    github::CatalogInstallStatus::UpdateAvailable => {
                                                        ui.horizontal(|ui| {
                                                            ui.colored_label(
                                                                theme::WARNING,
                                                                "↑ Actualiz.",
                                                            );
                                                            if ui
                                                                .add_enabled(
                                                                    !self.worker_active,
                                                                    egui::Button::new("↻").small(),
                                                                )
                                                                .on_hover_text("Actualizar ahora")
                                                                .clicked()
                                                            {
                                                                update_from_source_req = Some((
                                                                    repo.clone(),
                                                                    entry.clone(),
                                                                ));
                                                            }
                                                        });
                                                    }
                                                    github::CatalogInstallStatus::Available => {
                                                        ui.label(
                                                            egui::RichText::new("Disponible")
                                                                .weak(),
                                                        );
                                                    }
                                                }
                                                ui.label(if is_inst { "ADN" } else { "-" });
                                                ui.monospace(&entry.version);
                                                ui.monospace(format_size(entry.size_bytes));
                                                ui.end_row();
                                            }
                                            TableRow::BundleHeader {
                                                key,
                                                indices,
                                                total_size,
                                                expanded,
                                            } => {
                                                let all_sel = indices.iter().all(|&i| {
                                                    self.selected_products_multi
                                                        .contains(&self.products[i].name)
                                                });
                                                let mut checked = all_sel;
                                                if ui.checkbox(&mut checked, "").changed() {
                                                    for &i in &indices {
                                                        let name = self.products[i].name.clone();
                                                        if checked {
                                                            self.selected_products_multi.insert(name);
                                                        } else {
                                                            self.selected_products_multi.remove(&name);
                                                        }
                                                    }
                                                }
                                                let arrow = if expanded { "▾" } else { "▸" };
                                                if ui
                                                    .selectable_label(
                                                        false,
                                                        egui::RichText::new(format!(
                                                            "{} {} ({} plugins)",
                                                            arrow,
                                                            key,
                                                            indices.len()
                                                        ))
                                                        .strong()
                                                        .color(theme::WARNING),
                                                    )
                                                    .clicked()
                                                {
                                                    if expanded {
                                                        self.expanded_bundles_local.remove(&key);
                                                    } else {
                                                        self.expanded_bundles_local.insert(key);
                                                    }
                                                }
                                                ui.label(egui::RichText::new("Suite / Bundle").small().weak());
                                                theme::badge(ui, "BUNDLE", theme::WARNING);
                                                ui.label("-");
                                                ui.label("-");
                                                ui.label("-");
                                                ui.label("-");
                                                ui.monospace(format_size(total_size));
                                                ui.end_row();
                                            }
                                            TableRow::Plugin { idx, indented } => {
                                                let p = &self.products[idx];
                                                let mut inst_checked = true;
                                                if ui
                                                    .checkbox(&mut inst_checked, "")
                                                    .on_hover_text("Desmarcar para desinstalar")
                                                    .changed()
                                                    && !inst_checked
                                                {
                                                    delete_idx = Some(idx);
                                                }
                                                let selected = self.selected_product == Some(idx);
                                                let display_name = if indented {
                                                    format!("   {}", p.name)
                                                } else {
                                                    p.name.clone()
                                                };
                                                let track_str = if p.tracked {
                                                    format!("ADN ({})", p.receipt_count)
                                                } else {
                                                    String::from("-")
                                                };
                                                let size_str = if p.bundle_size_bytes > 0 && !indented {
                                                    format!("{} (+suite)", format_size(p.size_bytes))
                                                } else {
                                                    format_size(p.size_bytes)
                                                };
                                                let cached_upd = self.find_cached_update(p);
                                                let src_base = p
                                                    .source_repo
                                                    .as_deref()
                                                    .map(|s| s.split('/').next_back().unwrap_or(s))
                                                    .unwrap_or("Local");
                                                let src_short = if cached_upd.is_some() {
                                                    format!("{} ↑", src_base)
                                                } else {
                                                    src_base.to_string()
                                                };
                                                let src_color = if cached_upd.is_some() {
                                                    Some(theme::WARNING)
                                                } else if p.source_repo.is_some() {
                                                    Some(theme::ACCENT_SOFT)
                                                } else {
                                                    None
                                                };
                                                let size_tip = if p.bundle_size_bytes > 0 {
                                                    Some(format!(
                                                        "Tamaño propio: {} | Suite compartida '{}': {}",
                                                        format_size(p.size_bytes),
                                                        p.bundle_name.as_deref().unwrap_or("Bundle"),
                                                        format_size(p.bundle_size_bytes)
                                                    ))
                                                } else {
                                                    None
                                                };

                                                let mut cell_interact =
                                                    |ui: &mut egui::Ui,
                                                     text: &str,
                                                     mono: bool,
                                                     color: Option<egui::Color32>,
                                                     hover: Option<&str>| {
                                                        let mut rt = egui::RichText::new(text);
                                                        if mono {
                                                            rt = rt.monospace();
                                                        }
                                                        if let Some(c) = color {
                                                            rt = rt.color(c);
                                                        }
                                                        let mut resp = ui
                                                            .with_layout(
                                                                egui::Layout::top_down_justified(
                                                                    egui::Align::LEFT,
                                                                ),
                                                                |ui| {
                                                                    ui.style_mut().wrap_mode =
                                                                        Some(egui::TextWrapMode::Extend);
                                                                    ui.selectable_label(selected, rt)
                                                                },
                                                            )
                                                            .inner;
                                                        if let Some(h) = hover {
                                                            resp = resp.on_hover_text(h);
                                                        }
                                                        if resp.clicked() {
                                                            self.selected_product = Some(idx);
                                                        }
                                                        if resp.double_clicked() {
                                                            open_idx = Some(idx);
                                                        }
                                                        resp.context_menu(|ui| {
                                                            if ui.button(format!("Copiar \"{}\"", text)).clicked() {
                                                                ui.ctx().copy_text(text.to_string());
                                                                self.status_text = format!("Copiado: {}", text);
                                                                ui.close_menu();
                                                            }
                                                            ui.separator();
                                                            if ui.button("Ver Detalles / Archivos Instalados").clicked() {
                                                                open_idx = Some(idx);
                                                                ui.close_menu();
                                                            }
                                                            if let Some((u_repo, u_entry)) = &cached_upd {
                                                                if ui.button("↻ Actualizar desde Source").clicked() {
                                                                    update_from_source_req =
                                                                        Some((u_repo.clone(), u_entry.clone()));
                                                                    ui.close_menu();
                                                                }
                                                            }
                                                            if ui.button("Subir a Source...").clicked() {
                                                                upload_idx = Some(idx);
                                                                ui.close_menu();
                                                            }
                                                            if ui.button(format!("Exportar '{}' a .vstpack", p.name)).clicked() {
                                                                export_idx = Some(idx);
                                                                ui.close_menu();
                                                            }
                                                            if !cfg!(target_os = "windows")
                                                                && ui.button("Enlazar a Linux (~/.vst3 / ~/.vst)").clicked()
                                                            {
                                                                bridge_idx = Some(idx);
                                                                ui.close_menu();
                                                            }
                                                            if ui.button("Abrir Carpeta Contenedora").clicked() {
                                                                if let Some(first) = p.files.first() {
                                                                    if let Some(parent) = first.parent() {
                                                                        open_folder_in_fm(parent);
                                                                    }
                                                                }
                                                                ui.close_menu();
                                                            }
                                                            ui.separator();
                                                            if ui.button("Eliminar Plugin...").clicked() {
                                                                delete_idx = Some(idx);
                                                                ui.close_menu();
                                                            }
                                                        });
                                                    };

                                                cell_interact(ui, &display_name, false, None, None);
                                                cell_interact(ui, &p.vendor, false, None, None);
                                                ui.horizontal(|ui| {
                                                    ui.spacing_mut().item_spacing.x = 4.0;
                                                    for fmt in &p.formats {
                                                        theme::badge(ui, fmt, theme::format_badge_color(fmt));
                                                    }
                                                });
                                                let mut standalone_status: Option<String> = None;
                                                if let Some(exe) = &p.standalone {
                                                    let exe_name = exe
                                                        .file_name()
                                                        .and_then(|s| s.to_str())
                                                        .unwrap_or("app.exe");
                                                    if ui
                                                        .small_button("▶")
                                                        .on_hover_text(format!("Ejecutar {}", exe_name))
                                                        .clicked()
                                                    {
                                                        standalone_status = Some(
                                                            match run_standalone_exe(&self.wine_prefix, exe) {
                                                                Ok(()) => format!("Ejecutando {}", exe_name),
                                                                Err(e) => format!("Error ejecutando {}: {}", exe_name, e),
                                                            },
                                                        );
                                                    }
                                                } else {
                                                    ui.label("-");
                                                }
                                                cell_interact(ui, &src_short, false, src_color, p.source_repo.as_deref());
                                                cell_interact(ui, &track_str, false, None, None);
                                                cell_interact(ui, &p.version, true, None, None);
                                                cell_interact(ui, &size_str, true, None, size_tip.as_deref());
                                                drop(cell_interact);
                                                if let Some(msg) = standalone_status {
                                                    self.status_text = msg;
                                                }
                                                ui.end_row();
                                            }
                                        }
                                    }
                                });
                        });
                    }
                },
            );

            ui.add_space(10.0);

            // RIGHT: Carded Detail & DNA Inspector Panel (clipped to right_w)
            ui.allocate_ui_with_layout(
                egui::vec2(right_w, panel_height),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_max_width(right_w);
                    ui.set_clip_rect(ui.max_rect());
                    egui::ScrollArea::vertical()
                        .id_salt("inspector_outer_scroll")
                        .max_height(panel_height)
                        .show(ui, |ui| {
                            ui.set_max_width(right_w - 6.0);
                            if let Some(sel_idx) = self.selected_product {
                                if let Some(p) = self.products.get(sel_idx).cloned() {
                                    // Card 1: Summary
                                    egui::Frame::new()
                                        .fill(theme::SURFACE)
                                        .stroke(egui::Stroke::new(1.0_f32, theme::BORDER))
                                        .corner_radius(8.0)
                                        .inner_margin(egui::Margin::same(12))
                                        .show(ui, |ui| {
                                            ui.set_min_width(ui.available_width());
                                            ui.heading(&p.name);
                                            ui.label(egui::RichText::new(format!("{} · v{}", p.vendor, p.version)).color(theme::MUTED));
                                            ui.add_space(6.0);
                                            ui.horizontal_wrapped(|ui| {
                                                ui.spacing_mut().item_spacing.x = 4.0;
                                                for fmt in &p.formats {
                                                    theme::badge(ui, fmt, theme::format_badge_color(fmt));
                                                }
                                                theme::badge(ui, &format_size(p.size_bytes), theme::TEXT);
                                                if p.bundle_size_bytes > 0 {
                                                    theme::badge(
                                                        ui,
                                                        &format!(
                                                            "Suite '{}': {}",
                                                            p.bundle_name.as_deref().unwrap_or("Bundle"),
                                                            format_size(p.bundle_size_bytes)
                                                        ),
                                                        theme::WARNING,
                                                    );
                                                }
                                            });
                                            ui.add_space(6.0);
                                            ui.horizontal(|ui| {
                                                ui.strong("Source:");
                                                if let Some(sr) = &p.source_repo {
                                                    if ui.link(sr).clicked() {
                                                        goto_source = Some(sr.clone());
                                                    }
                                                } else {
                                                    ui.label("Local");
                                                }
                                            });
                                        });

                                    ui.add_space(8.0);

                                    // Card 2: Quick Actions
                                    egui::Frame::new()
                                        .fill(theme::SURFACE)
                                        .stroke(egui::Stroke::new(1.0_f32, theme::BORDER))
                                        .corner_radius(8.0)
                                        .inner_margin(egui::Margin::same(12))
                                        .show(ui, |ui| {
                                            ui.set_min_width(ui.available_width());
                                            ui.strong("Acciones rápidas");
                                            ui.add_space(6.0);
                                            ui.horizontal_wrapped(|ui| {
                                                if ui.button("Ver Detalles / ADN").clicked() {
                                                    open_idx = Some(sel_idx);
                                                }
                                                if let Some((u_repo, u_entry)) = self.find_cached_update(&p) {
                                                    if ui
                                                        .add_enabled(
                                                            !self.worker_active,
                                                            theme::primary_button("↻ Actualizar desde Source"),
                                                        )
                                                        .clicked()
                                                    {
                                                        update_from_source_req = Some((u_repo, u_entry));
                                                    }
                                                }
                                                if ui.add(theme::primary_button("Subir a Source...")).clicked() {
                                                    upload_idx = Some(sel_idx);
                                                }
                                                if ui.button("Exportar .vstpack").clicked() {
                                                    export_idx = Some(sel_idx);
                                                }
                                                if !cfg!(target_os = "windows")
                                                    && ui.button("Enlazar a Linux").clicked()
                                                {
                                                    bridge_idx = Some(sel_idx);
                                                }
                                                if ui.button("Abrir Carpeta").clicked() {
                                                    if let Some(first) = p.files.first() {
                                                        if let Some(parent) = first.parent() {
                                                            open_folder_in_fm(parent);
                                                        }
                                                    }
                                                }
                                                if let Some(exe) = &p.standalone {
                                                    if ui.button("▶ Standalone").clicked() {
                                                        let _ = run_standalone_exe(&self.wine_prefix, exe);
                                                    }
                                                }
                                                if ui.add(theme::danger_button("Eliminar...")).clicked() {
                                                    delete_idx = Some(sel_idx);
                                                }
                                            });
                                        });

                                    ui.add_space(8.0);

                                    // Card 3: DNA & Files
                                    if self.cached_receipts_for_idx != Some(sel_idx) {
                                        let all_receipts = load_all_receipts(&self.wine_prefix);
                                        self.selected_receipts_cache =
                                            receipts_for_product(&p, &all_receipts);
                                        self.cached_receipts_for_idx = Some(sel_idx);
                                    }
                                    egui::Frame::new()
                                        .fill(theme::SURFACE)
                                        .stroke(egui::Stroke::new(1.0_f32, theme::BORDER))
                                        .corner_radius(8.0)
                                        .inner_margin(egui::Margin::same(12))
                                        .show(ui, |ui| {
                                            ui.set_min_width(ui.available_width());
                                            ui.strong(format!(
                                                "ADN y Archivos ({} recibos · {} binarios)",
                                                self.selected_receipts_cache.len(),
                                                p.files.len()
                                            ));
                                            ui.add_space(6.0);
                                            egui::CollapsingHeader::new(format!("Binarios ({})", p.files.len()))
                                                .default_open(true)
                                                .show(ui, |ui| {
                                                    for f in &p.files {
                                                        let s = f.display().to_string();
                                                        let short_name = f
                                                            .file_name()
                                                            .and_then(|n| n.to_str())
                                                            .unwrap_or(&s);
                                                        ui.horizontal(|ui| {
                                                            ui.add(
                                                                egui::Label::new(
                                                                    egui::RichText::new(short_name)
                                                                        .monospace()
                                                                        .small(),
                                                                )
                                                                .truncate(),
                                                            )
                                                            .on_hover_text(&s);
                                                            if ui.small_button("Copiar").clicked() {
                                                                ui.ctx().copy_text(s.clone());
                                                            }
                                                        });
                                                    }
                                                });
                                            egui::CollapsingHeader::new(format!(
                                                "Recibos ADN ({})",
                                                self.selected_receipts_cache.len()
                                            ))
                                            .default_open(true)
                                            .show(ui, |ui| {
                                                if self.selected_receipts_cache.is_empty() {
                                                    ui.label("Sin recibos de instalación asociados.");
                                                } else {
                                                    for r in &self.selected_receipts_cache {
                                                        ui.horizontal(|ui| {
                                                            ui.add(
                                                                egui::Label::new(
                                                                    egui::RichText::new(&r.filename)
                                                                        .monospace()
                                                                        .small(),
                                                                )
                                                                .truncate(),
                                                            )
                                                            .on_hover_text(&r.filename);
                                                            ui.label(
                                                                egui::RichText::new(format!(
                                                                    "({} arch, {} reg)",
                                                                    r.data.new_files.len(),
                                                                    r.data.reg_diff.len()
                                                                ))
                                                                .small()
                                                                .weak(),
                                                            );
                                                        });
                                                    }
                                                }
                                            });
                                            if !p.reg_lines.is_empty() {
                                                egui::CollapsingHeader::new(format!(
                                                    "Registro ({} líneas)",
                                                    p.reg_lines.len()
                                                ))
                                                .default_open(false)
                                                .show(ui, |ui| {
                                                    for line in p.reg_lines.iter().take(20) {
                                                        ui.monospace(line);
                                                    }
                                                });
                                            }
                                        });
                                }
                            } else {
                                egui::Frame::new()
                                    .fill(theme::SURFACE)
                                    .stroke(egui::Stroke::new(1.0_f32, theme::BORDER))
                                    .corner_radius(8.0)
                                    .inner_margin(egui::Margin::same(16))
                                    .show(ui, |ui| {
                                        ui.set_min_size(egui::vec2(right_w - 32.0, panel_height - 32.0));
                                        ui.vertical_centered(|ui| {
                                            ui.add_space(80.0);
                                            ui.strong("Inspector de Plugin y ADN");
                                            ui.add_space(6.0);
                                            ui.label("Haz clic en cualquier fila para ver su resumen, acciones y ADN.");
                                        });
                                    });
                            }
                        });
                },
            );
        });

        if let Some(rr) = reload_repo_req {
            self.gh_repo_input = rr;
            self.gh_load_catalog();
        }

        if let Some((u_repo, u_entry)) = update_from_source_req {
            self.gh_update_single_entry(&u_repo, u_entry);
        }

        if let Some(sr) = goto_source {
            self.active_source_view = Some(sr.clone());
            self.gh_repo_input = sr.clone();
            if let Some(cached) = self.gh_catalog_cache.get(&sr) {
                self.gh_catalog_repo = sr;
                self.gh_catalog_entries = cached.clone();
            } else if !self.worker_active {
                self.gh_catalog_entries.clear();
                self.gh_catalog_repo = sr;
                self.gh_load_catalog();
            }
        }

        if let Some(i) = bridge_idx {
            if let Some(p) = self.products.get(i) {
                for f in &p.files {
                    let fmt = if f.to_string_lossy().to_lowercase().contains("vst3") {
                        "VST3"
                    } else if f.to_string_lossy().to_lowercase().contains("clap") {
                        "CLAP"
                    } else {
                        "VST2"
                    };
                    let _ = create_linux_bridge(&self.wine_prefix, f, fmt);
                }
                self.status_text = format!("Enlazado {} a Linux", p.name);
            }
        }

        if let Some(i) = upload_idx {
            if let Some(p) = self.products.get(i) {
                self.gh_upload_selected.clear();
                self.gh_upload_selected.insert(p.name.clone());
                if let Some(first_src) = self.config.sources.first().cloned() {
                    self.active_source_view = Some(first_src);
                    self.gh_mode_upload = true;
                } else {
                    self.add_source_modal_open = true;
                }
            }
        }

        if let Some(i) = open_idx {
            self.open_product_details(i);
        }
        if let Some(i) = delete_idx {
            self.request_delete_product(i);
        }
        if let Some(i) = export_idx {
            if let Some(p) = self.products.get(i).cloned() {
                self.export_modal = Some(ExportOptionsModal {
                    products: vec![p],
                    format: ExportFormat::Zstd3,
                    separate_files: false,
                });
            }
        }

        // Bottom Actions Bar (contextual batch actions when multi-selected, else global actions)
        ui.add_space(6.0);
        ui.separator();
        ui.horizontal(|ui| {
            let multi_count = self
                .products
                .iter()
                .filter(|p| self.selected_products_multi.contains(&p.name))
                .count();
            if multi_count > 0 {
                theme::badge(ui, &format!("{} seleccionados", multi_count), theme::ACCENT_SOFT);
                if ui.add(theme::primary_button("Subir selección a Source")).clicked() {
                    self.gh_upload_selected = self.selected_products_multi.clone();
                    if let Some(first_src) = self.config.sources.first().cloned() {
                        self.active_source_view = Some(first_src);
                        self.gh_mode_upload = true;
                    } else {
                        self.add_source_modal_open = true;
                    }
                }
                if ui.button("Exportar .vstpack").clicked() {
                    let chosen: Vec<PluginProduct> = self
                        .products
                        .iter()
                        .filter(|p| self.selected_products_multi.contains(&p.name))
                        .cloned()
                        .collect();
                    if !chosen.is_empty() {
                        self.export_modal = Some(ExportOptionsModal {
                            products: chosen,
                            format: ExportFormat::Zstd3,
                            separate_files: false,
                        });
                    }
                }
                if !cfg!(target_os = "windows") && ui.button("Enlazar a Linux").clicked() {
                    for p in &self.products {
                        if self.selected_products_multi.contains(&p.name) {
                            for f in &p.files {
                                let fmt = if f.to_string_lossy().to_lowercase().contains("vst3") {
                                    "VST3"
                                } else if f.to_string_lossy().to_lowercase().contains("clap") {
                                    "CLAP"
                                } else {
                                    "VST2"
                                };
                                let _ = create_linux_bridge(&self.wine_prefix, f, fmt);
                            }
                        }
                    }
                    self.status_text = format!("Enlazados {} plugins a Linux", multi_count);
                }
                if ui.button("Limpiar selección").clicked() {
                    self.selected_products_multi.clear();
                }
            } else if self.active_snapshot.is_some() {
                ui.colored_label(
                    theme::DANGER,
                    "ESCUCHANDO... Aplica tus cambios y presiona Finalizar",
                );
                if ui.button("Finalizar y Asignar Captura").clicked() && !self.worker_active {
                    if let Some(before) = self.active_snapshot.take() {
                        let (tx, rx) = mpsc::channel();
                        self.worker_rx = Some(rx);
                        self.worker_active = true;
                        let prefix = self.wine_prefix.clone();
                        let target_name = self
                            .selected_product
                            .and_then(|i| self.products.get(i))
                            .map(|p| p.name.clone())
                            .unwrap_or_default();
                        self.status_text = String::from("Analizando cambios en el prefijo...");
                        thread::spawn(move || {
                            let (files, reg) = diff_prefix_snapshot(&prefix, &before);
                            let _ = tx.send(WorkerEvent::CaptureDiffReady {
                                files,
                                reg,
                                target_name,
                            });
                            let _ = tx.send(WorkerEvent::Finished(String::from("Captura lista para revisar")));
                        });
                    }
                }
            } else {
                ui.label(format!("{} plugins detectados", self.products.len()));
                if ui.button("Capturar Cambios Manuales").clicked() && !self.worker_active {
                    let (tx, rx) = mpsc::channel();
                    self.worker_rx = Some(rx);
                    self.worker_active = true;
                    let prefix = self.wine_prefix.clone();
                    self.status_text = String::from("Tomando snapshot del prefijo...");
                    thread::spawn(move || {
                        let snap = take_prefix_snapshot(&prefix);
                        let _ = tx.send(WorkerEvent::SnapshotReady(snap));
                        let _ = tx.send(WorkerEvent::Finished(String::from("Snapshot listo: aplica cambios y presiona Finalizar")));
                    });
                }
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Instalar Pack (.vstpack)").clicked() {
                    if let Some(pack) = rfd::FileDialog::new()
                        .add_filter("VSTPack", &["vstpack", "zip", "zst"])
                        .pick_file()
                    {
                        self.start_async_restore(pack);
                    }
                }
            });
        });
    }

    fn ui_installer_tab(&mut self, ui: &mut egui::Ui) {
        // DropArea frame
        egui::Frame::new()
            .fill(egui::Color32::from_rgb(35, 35, 37)) // #232325
            .stroke(egui::Stroke::new(
                1.0_f32,
                egui::Color32::from_rgba_unmultiplied(237, 237, 237, 45),
            ))
            .corner_radius(8.0)
            .inner_margin(egui::Margin::symmetric(16, 16))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.vertical_centered(|ui| {
                    ui.label("Arrastra instaladores (.exe, .msi), paquetes (.vstpack), bundles (.vst3), DLLs (.dll) o archivos (.rar, .zip, .7z) aquí");
                });
            });
        ui.add_space(8.0);

        // Action Toolbar
        ui.horizontal(|ui| {
            if ui.button("Agregar Archivos...").clicked() {
                if let Some(files) = rfd::FileDialog::new()
                    .add_filter(
                        "Plugins / Instaladores",
                        &["exe", "msi", "vst3", "dll", "clap", "vstpack", "zst", "zip", "rar", "7z"],
                    )
                    .pick_files()
                {
                    self.enqueue_paths(files);
                }
            }
            if ui.button("Agregar Carpeta...").clicked() {
                if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                    let mut found = Vec::new();
                    for entry in WalkDir::new(folder).into_iter().filter_map(|e| e.ok()) {
                        let p = entry.path();
                        let ext = p
                            .extension()
                            .and_then(|s| s.to_str())
                            .unwrap_or("")
                            .to_lowercase();
                        let lower = p.to_string_lossy().to_lowercase();
                        if lower.ends_with(".vstpack.zst")
                            || [
                                "exe", "msi", "dll", "clap", "vstpack", "zip", "rar", "7z", "tar",
                                "gz", "xz", "bz2", "tgz",
                            ]
                            .contains(&ext.as_str())
                            || ext == "vst3"
                        {
                            found.push(p.to_path_buf());
                        }
                    }
                    self.enqueue_paths(found);
                }
            }
            if ui.button("Limpiar Lista").clicked() {
                self.queue.clear();
            }
            if ui.button("Reintentar / Forzar").clicked() {
                for item in &mut self.queue {
                    if item.skip || item.status.starts_with("Error") || item.status == "✓ Ya Instalado" {
                        item.skip = false;
                        item.status = String::from("Pendiente");
                    }
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .checkbox(
                        &mut self.config.silent_mode,
                        "Modo Silencioso (/VERYSILENT, /S, /qn)",
                    )
                    .changed()
                {
                    save_app_config(&self.config);
                }
                if !cfg!(target_os = "windows")
                    && ui
                        .checkbox(&mut self.config.auto_bridge, "Auto-enlazar a Ableton (Symlinks)")
                        .changed()
                {
                    save_app_config(&self.config);
                }
            });
        });
        ui.add_space(8.0);

        // Queue Table with explicit Include checkbox & semantic status colors
        egui::ScrollArea::vertical()
            .max_height((ui.available_height() - 140.0).max(160.0))
            .show(ui, |ui| {
                if self.queue.is_empty() {
                    ui.add_space(28.0);
                    ui.vertical_centered(|ui| {
                        ui.strong("La cola de instalación está vacía");
                        ui.add_space(4.0);
                        ui.label(
                            egui::RichText::new("Formatos soportados: .exe · .msi · .vst3 · .dll · .clap · .vstpack · .vstpack.zst · .zip · .rar · .7z")
                                .small()
                                .weak(),
                        );
                    });
                    return;
                }
                egui::Grid::new("queue_grid")
                    .striped(true)
                    .spacing([12.0, 6.0])
                    .show(ui, |ui| {
                        ui.strong("Incluir");
                        ui.strong("Producto / Plugin");
                        ui.strong("Fabricante");
                        ui.strong("Tipo");
                        ui.strong("Versión");
                        ui.strong("Tamaño Total");
                        ui.strong("Ruta de Origen");
                        ui.strong("Estado");
                        ui.end_row();

                        for item in &mut self.queue {
                            let mut include = !item.skip;
                            if ui.checkbox(&mut include, "").changed() {
                                item.skip = !include;
                                if item.skip {
                                    item.status = String::from("Omitido");
                                } else if item.status == "Omitido" || item.status == "✓ Ya Instalado" {
                                    item.status = String::from("Pendiente");
                                }
                            }
                            ui.label(&item.name);
                            ui.label(&item.vendor);
                            theme::badge(ui, &item.kind, theme::format_badge_color(&item.kind));
                            ui.monospace(&item.version);
                            ui.monospace(format_size(item.size_bytes));
                            ui.monospace(item.path.display().to_string());
                            let st_color = theme::queue_status_color(&item.status);
                            let resp = ui.colored_label(st_color, &item.status);
                            if item.status.starts_with("Error") || item.status == "Omitido" {
                                resp.on_hover_text(&item.status);
                            }
                            ui.end_row();
                        }
                    });
            });

        ui.add_space(8.0);
        // Log Console
        egui::Frame::new()
            .fill(egui::Color32::from_rgb(15, 15, 16))
            .stroke(egui::Stroke::new(
                1.0_f32,
                egui::Color32::from_rgba_unmultiplied(237, 237, 237, 20),
            ))
            .corner_radius(6.0)
            .inner_margin(egui::Margin::same(8))
            .show(ui, |ui| {
                egui::ScrollArea::vertical().max_height(72.0).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    for line in &self.logs {
                        ui.monospace(line);
                    }
                });
            });

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if !self.logs.is_empty() && ui.small_button("Limpiar Log").clicked() {
                self.logs.clear();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.worker_active {
                    let cancelling = self.cancel_flag.load(Ordering::SeqCst);
                    if ui
                        .add_enabled(
                            !cancelling,
                            egui::Button::new(if cancelling {
                                "Cancelando..."
                            } else {
                                "Cancelar Instalación"
                            }),
                        )
                        .clicked()
                    {
                        self.cancel_flag.store(true, Ordering::SeqCst);
                    }
                } else if ui
                    .add_enabled(
                        !self.queue.is_empty(),
                        theme::primary_button("Instalar Todo en Ableton"),
                    )
                    .clicked()
                {
                    self.start_async_install();
                }
            });
        });
    }

    fn ui_backup_tab(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("backup_tab_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // IntroFrame
                egui::Frame::new()
                    .fill(egui::Color32::from_rgb(25, 25, 27))
                    .stroke(egui::Stroke::new(
                        1.0_f32,
                        egui::Color32::from_rgba_unmultiplied(237, 237, 237, 20),
                    ))
                    .corner_radius(8.0)
                    .inner_margin(egui::Margin::same(16))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.strong("Centro de Migración y Respaldo Multiplataforma (.vstpack)");
                        ui.add_space(4.0);
                        ui.label("Los paquetes .vstpack son compatibles con Linux (Wine) y Windows nativo. Incluyen install_windows.bat, install_linux.sh y claves de registro.");
                    });
                ui.add_space(12.0);

                // Primary 2-card row
                ui.columns(2, |cols| {
                    egui::Frame::new()
                        .fill(egui::Color32::from_rgb(25, 25, 27))
                        .stroke(egui::Stroke::new(
                            1.0_f32,
                            egui::Color32::from_rgba_unmultiplied(237, 237, 237, 20),
                        ))
                        .corner_radius(8.0)
                        .inner_margin(egui::Margin::same(16))
                        .show(&mut cols[0], |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.strong("Crear respaldo completo");
                            ui.add_space(6.0);
                            ui.label("Exporta todos los plugins instalados, configuraciones y registros en un archivo .vstpack o .vstpack.zst.");
                            ui.add_space(10.0);
                            if ui.button("Exportar todo el stack (.vstpack)").clicked() {
                                self.export_modal = Some(ExportOptionsModal {
                                    products: self.products.clone(),
                                    format: ExportFormat::Zstd3,
                                    separate_files: false,
                                });
                            }
                        });

                    egui::Frame::new()
                        .fill(egui::Color32::from_rgb(25, 25, 27))
                        .stroke(egui::Stroke::new(
                            1.0_f32,
                            egui::Color32::from_rgba_unmultiplied(237, 237, 237, 20),
                        ))
                        .corner_radius(8.0)
                        .inner_margin(egui::Margin::same(16))
                        .show(&mut cols[1], |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.strong("Restaurar respaldo");
                            ui.add_space(6.0);
                            ui.label("Carga un archivo .vstpack o .vstpack.zst generado en Linux o Windows para restaurar archivos y fusionar el registro.");
                            ui.add_space(10.0);
                            if ui.button("Restaurar paquete .vstpack").clicked() {
                                if let Some(pack) = rfd::FileDialog::new()
                                    .add_filter("VSTPack", &["vstpack", "zip", "zst"])
                                    .pick_file()
                                {
                                    self.start_async_restore(pack);
                                }
                            }
                        });
                });

                ui.add_space(12.0);

                // Secondary compact utility row
                ui.columns(2, |cols| {
                    egui::Frame::new()
                        .fill(egui::Color32::from_rgb(25, 25, 27))
                        .stroke(egui::Stroke::new(
                            1.0_f32,
                            egui::Color32::from_rgba_unmultiplied(237, 237, 237, 20),
                        ))
                        .corner_radius(8.0)
                        .inner_margin(egui::Margin::same(14))
                        .show(&mut cols[0], |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.strong("Inspeccionar paquete");
                                    ui.label("Examina manifiesto, binarios y registro sin instalar.");
                                });
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if ui.button("Inspeccionar archivo .vstpack").clicked() {
                                        if let Some(pack) = rfd::FileDialog::new()
                                            .add_filter("VSTPack", &["vstpack", "zip", "zst"])
                                            .pick_file()
                                        {
                                            self.open_pack_inspect_modal(pack);
                                        }
                                    }
                                });
                            });
                        });

                    egui::Frame::new()
                        .fill(egui::Color32::from_rgb(25, 25, 27))
                        .stroke(egui::Stroke::new(
                            1.0_f32,
                            egui::Color32::from_rgba_unmultiplied(237, 237, 237, 20),
                        ))
                        .corner_radius(8.0)
                        .inner_margin(egui::Margin::same(14))
                        .show(&mut cols[1], |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.strong("Fusionar paquetes (Merge)");
                                    ui.label("Combina múltiples .vstpack en uno consolidado.");
                                });
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if ui.button("Fusionar VSTPacks...").clicked() {
                                        if let Some(sources) = rfd::FileDialog::new()
                                            .add_filter("VSTPack", &["vstpack", "zip", "zst"])
                                            .pick_files()
                                        {
                                            if !sources.is_empty() {
                                                if let Some(out) = rfd::FileDialog::new()
                                                    .set_file_name("merged_stack.vstpack")
                                                    .save_file()
                                                {
                                                    self.start_async_merge(sources, out);
                                                }
                                            }
                                        }
                                    }
                                });
                            });
                        });
                });

                ui.add_space(16.0);

                // Shortcut to GitHub Sources in the main screen
                egui::Frame::new()
                    .fill(egui::Color32::from_rgba_unmultiplied(30, 58, 138, 45))
                    .stroke(egui::Stroke::new(
                        1.0_f32,
                        egui::Color32::from_rgba_unmultiplied(96, 165, 250, 90),
                    ))
                    .corner_radius(8.0)
                    .inner_margin(egui::Margin::same(16))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.strong("Sources de GitHub (Backup en la Nube e Instalación Masiva)");
                                ui.label("Administra tus repositorios privados/públicos, sube bundles (con división automática >1.85 GB) e instala plugins desde la barra lateral 'Sources' en la pantalla principal.");
                            });
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.button("+ Add Source").clicked() {
                                    self.active_tab = Tab::Installed;
                                    self.add_source_modal_open = true;
                                    if self.gh_user.is_none() && !self.worker_active {
                                        self.gh_refresh_auth();
                                    }
                                }
                                if ui.button("Ir a Sources").clicked() {
                                    self.active_tab = Tab::Installed;
                                }
                            });
                        });
                    });
            });
    }

    fn ui_tools_tab(&mut self, ui: &mut egui::Ui) {
        if cfg!(target_os = "windows") {
            ui.strong("Herramientas de Sistema (Windows)");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                for (label, cmd) in [("regedit", "regedit"), ("cmd", "cmd")] {
                    if ui.button(label).clicked() {
                        if let Err(e) = Command::new(cmd).spawn() {
                            self.status_text = format!("Error al abrir {}: {}", label, e);
                        }
                    }
                }
            });
        } else {
            ui.strong("Herramientas de prefijo Wine");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                for (label, cmd) in [
                    ("winecfg", "winecfg"),
                    ("regedit", "regedit"),
                    ("uninstaller", "uninstaller"),
                    ("cmd", "cmd"),
                ] {
                    if ui.button(label).clicked() {
                        if let Err(e) = run_wine_tool(&self.wine_prefix, cmd) {
                            self.status_text = format!("Error al abrir {}: {}", label, e);
                        }
                    }
                }
                if ui.add(theme::danger_button("Detener Wine (wineserver -k)")).clicked() {
                    match kill_wineserver(&self.wine_prefix) {
                        Ok(()) => self.status_text = String::from("Procesos de Wine detenidos"),
                        Err(e) => self.status_text = format!("Error: {}", e),
                    }
                }
            });

            ui.add_space(16.0);
            ui.separator();
            ui.add_space(8.0);
            ui.strong("Kits y Componentes Winetricks");
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.button("Reparar Fuentes (Synthesia & VSTs)").clicked() {
                    if let Err(e) = run_winetricks(&self.wine_prefix, &["corefonts", "tahoma"]) {
                        self.status_text = format!("Error winetricks: {}", e);
                    } else {
                        self.status_text = String::from("Instalando corefonts y tahoma con winetricks...");
                    }
                }
                if ui.button("Kit Esencial Producción Musical").clicked() {
                    if let Err(e) = run_winetricks(&self.wine_prefix, &["vcrun2022", "dxvk"]) {
                        self.status_text = format!("Error winetricks: {}", e);
                    } else {
                        self.status_text = String::from("Instalando vcrun2022 y dxvk con winetricks...");
                    }
                }
                ui.text_edit_singleline(&mut self.wt_custom_pkg);
                if ui.button("Instalar paquete").clicked() && !self.wt_custom_pkg.trim().is_empty() {
                    let pkg = self.wt_custom_pkg.trim().to_string();
                    if let Err(e) = run_winetricks(&self.wine_prefix, &[pkg.as_str()]) {
                        self.status_text = format!("Error winetricks: {}", e);
                    } else {
                        self.wt_custom_pkg.clear();
                    }
                }
            });
        }

        ui.add_space(16.0);
        ui.separator();
        ui.add_space(8.0);
        ui.strong("Bloqueo de hosts y Modo Offline");
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let mut offline = is_offline_mode(&self.wine_prefix);
            if ui.checkbox(&mut offline, "Bloqueo Total de Internet (Modo Offline)").changed() {
                let _ = set_offline_mode(&self.wine_prefix, offline);
            }
            if ui.button("Importar .BAT / .TXT...").clicked() {
                if let Some(f) = rfd::FileDialog::new()
                    .add_filter("Scripts / Texto", &["bat", "cmd", "txt"])
                    .pick_file()
                {
                    match import_hosts_from_file(&self.wine_prefix, &f) {
                        Ok(n) => self.status_text = format!("Importados {} dominios al hosts", n),
                        Err(e) => self.status_text = format!("Error: {}", e),
                    }
                }
            }
        });
        ui.horizontal(|ui| {
            ui.text_edit_singleline(&mut self.host_input);
            if ui.button("Bloquear dominio").clicked() {
                if let Err(e) = add_host_block(&self.wine_prefix, &self.host_input) {
                    self.status_text = format!("Error: {}", e);
                } else {
                    self.host_input.clear();
                }
            }
        });
        ui.add_space(8.0);
        let entries = read_hosts_entries(&self.wine_prefix);
        egui::ScrollArea::vertical()
            .id_salt("hosts_scroll")
            .max_height(120.0)
            .show(ui, |ui| {
                for entry in entries {
                    ui.horizontal(|ui| {
                        ui.monospace(&entry);
                        if ui.button("Quitar").clicked() {
                            let _ = remove_host_block(&self.wine_prefix, &entry);
                        }
                    });
                }
            });

        ui.add_space(16.0);
        ui.separator();
        ui.add_space(8.0);
        ui.strong("Excepciones y Reglas de Prefijo por App");
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label("App:");
            ui.text_edit_singleline(&mut self.rule_app_input);
            ui.label("Prefijo:");
            ui.text_edit_singleline(&mut self.rule_prefix_input);
            if ui.button("Agregar Regla").clicked()
                && !self.rule_app_input.trim().is_empty()
                && !self.rule_prefix_input.trim().is_empty()
            {
                self.prefix_rules.push(PrefixRule {
                    app_pattern: self.rule_app_input.trim().to_string(),
                    prefix_path: self.rule_prefix_input.trim().to_string(),
                });
                save_prefix_rules(&self.prefix_rules);
                self.rule_app_input.clear();
                self.rule_prefix_input.clear();
            }
        });
        let mut del_rule = None;
        for (ri, r) in self.prefix_rules.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.monospace(format!("{} -> {}", r.app_pattern, r.prefix_path));
                if ui.small_button("Quitar").clicked() {
                    del_rule = Some(ri);
                }
            });
        }
        if let Some(ri) = del_rule {
            self.prefix_rules.remove(ri);
            save_prefix_rules(&self.prefix_rules);
        }

        ui.add_space(16.0);
        ui.separator();
        ui.add_space(8.0);
        ui.strong("Aplicaciones Standalone en el Prefijo (Synthesia, Editores, etc.)");
        ui.add_space(4.0);
        let standalones = scan_standalone_apps(&self.wine_prefix);
        egui::ScrollArea::vertical()
            .id_salt("standalones_scroll")
            .max_height(200.0)
            .show(ui, |ui| {
                for (name, exe_path) in standalones {
                    ui.horizontal(|ui| {
                        if ui.button(format!("▶ {}", name)).clicked() {
                            let _ = run_standalone_exe(&self.wine_prefix, &exe_path);
                        }
                        ui.monospace(exe_path.display().to_string());
                    });
                }
            });
    }
}

fn main() -> eframe::Result<()> {
    let initial_files: Vec<PathBuf> = std::env::args().skip(1).map(PathBuf::from).collect();
    let cfg = load_app_config();
    let w = cfg.window_width.unwrap_or(1150.0);
    let h = cfg.window_height.unwrap_or(750.0);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([w, h])
            .with_maximized(cfg.maximized)
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "Instrumentarium",
        options,
        Box::new(move |cc| Ok(Box::new(InstrumentariumApp::new(cc, initial_files)))),
    )
}

