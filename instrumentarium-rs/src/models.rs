use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::PathBuf;

#[derive(Clone, PartialEq, Eq)]
pub enum Tab {
    Installed,
    Installer,
    Backup,
    Tools,
}

#[derive(Clone)]
pub struct PluginProduct {
    pub name: String,
    pub vendor: String,
    pub formats: BTreeSet<String>,
    pub version: String,
    pub size_bytes: u64,
    pub bundle_name: Option<String>,
    pub bundle_size_bytes: u64,
    pub source_repo: Option<String>,
    pub installed_at: u64,
    pub source_updated_at: Option<u64>,
    pub tracked: bool,
    pub receipt_count: usize,
    pub standalone: Option<PathBuf>,
    pub files: Vec<PathBuf>,
    pub reg_lines: Vec<String>,
}

#[derive(Clone)]
pub struct QueueItem {
    pub path: PathBuf,
    pub name: String,
    pub vendor: String,
    pub kind: String,
    pub version: String,
    pub size_bytes: u64,
    pub status: String,
    pub skip: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Receipt {
    #[serde(default)]
    pub installer: String,
    #[serde(default)]
    pub installed_at: serde_json::Value,
    #[serde(default)]
    pub new_files: Vec<String>,
    #[serde(default)]
    pub reg_lines_count: usize,
    #[serde(default)]
    pub reg_diff: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_updated_at: Option<u64>,
}

#[derive(Clone)]
pub struct ReceiptEntry {
    pub filename: String,
    pub path: PathBuf,
    pub data: Receipt,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct VstPackManifest {
    pub format: String,
    pub created_at: u64,
    #[serde(default)]
    pub source_os: String,
    #[serde(default)]
    pub compatibility: Vec<String>,
    pub products: Vec<VstPackProductEntry>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct VstPackProductEntry {
    pub name: String,
    pub vendor: String,
    pub version: String,
    pub formats: Vec<String>,
    pub files: Vec<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct AppConfig {
    pub silent_mode: bool,
    #[serde(default = "default_true")]
    pub auto_bridge: bool,
    pub last_prefix: Option<String>,
    #[serde(default)]
    pub maximized: bool,
    #[serde(default)]
    pub window_width: Option<f32>,
    #[serde(default)]
    pub window_height: Option<f32>,
    #[serde(default)]
    pub last_github_repo: Option<String>,
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default)]
    pub theme_mode: u8, // 0 = Graphite, 1 = Claro, 2 = Alto Contraste
    #[serde(default = "default_ui_scale")]
    pub ui_scale: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temp_dir: Option<String>,
}

fn default_ui_scale() -> f32 {
    1.0
}

fn default_true() -> bool {
    true
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            silent_mode: true,
            auto_bridge: true,
            last_prefix: None,
            maximized: false,
            window_width: None,
            window_height: None,
            last_github_repo: None,
            sources: Vec::new(),
            theme_mode: 0,
            ui_scale: 1.0,
            github_token: None,
            temp_dir: None,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum ExportFormat {
    Zstd3,
    Zstd10,
    Zstd19,
    Zip,
    Store,
}

pub struct ExportOptionsModal {
    pub products: Vec<PluginProduct>,
    pub format: ExportFormat,
    pub separate_files: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct PrefixRule {
    pub app_pattern: String,
    pub prefix_path: String,
}

pub enum WorkerEvent {
    Log(String),
    Progress(f32),
    QueueItemStatus { index: usize, status: String },
    QueueAppend(QueueItem),
    SnapshotReady(crate::tools::PrefixSnapshot),
    CaptureDiffReady {
        files: Vec<(String, String, u64, bool)>,
        reg: Vec<(String, String, bool)>,
        target_name: String,
    },
    Finished(String),
    RefreshNeeded,
    ScanReady {
        products: Vec<PluginProduct>,
        available_prefixes: Vec<PathBuf>,
        wine_runtime: String,
    },
    GhAuthReady {
        user: Option<String>,
        repos: Vec<crate::github::GhRepoInfo>,
        error: Option<String>,
    },
    GhRepoCreated(String),
    GhCatalogReady {
        repo: String,
        entries: Vec<(crate::github::GhCatalogEntry, bool)>,
    },
}

#[derive(Clone, PartialEq, Eq)]
pub enum DetailsTab {
    Files,
    Registry,
    History,
    Manifest,
}

pub struct ProductDetailsModal {
    pub is_inspect_mode: bool,
    pub title: String,
    pub subtitle: String,
    pub active_tab: DetailsTab,
    pub search_query: String,
    pub hist_search: String,
    pub product_index: Option<usize>,
    pub pack_path: Option<PathBuf>,
    pub files: Vec<(String, String, u64, PathBuf, bool)>, // rel, cat, size, abs, selected
    pub reg_lines: Vec<String>,
    pub receipts: Vec<ReceiptEntry>,
    pub expanded_receipts: std::collections::HashSet<usize>,
    pub manifest_json: String,
}

#[derive(Clone, PartialEq, Eq)]
pub enum CaptureTab {
    Files,
    Registry,
}

pub struct ManualCaptureModal {
    pub active_tab: CaptureTab,
    pub file_search: String,
    pub reg_search: String,
    pub target_product_name: String,
    pub captured_files: Vec<(String, String, u64, bool)>, // path, kind, size, checked
    pub captured_reg: Vec<(String, String, bool)>,        // line, kind, checked
}
