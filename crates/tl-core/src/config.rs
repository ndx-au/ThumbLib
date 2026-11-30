//! Platform paths and the versioned ThumbLib JSON settings file.

mod paths;

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use craft_settings::{DiskFiles, Settings, SettingsFiles};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::domain::{CustomFieldDef, CustomFieldType};

pub use craft_settings::store::MAX_CONFIG_BYTES;
pub use paths::{AppPaths, CONFIG_DIR_ENV};

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("{0} is empty; supply a config directory or unset the override")]
    EmptyOverride(&'static str),
    #[error("could not locate the platform {0} directory; set --config-dir")]
    MissingPlatformDir(&'static str),
    #[error("could not access {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error("config file {0} must be a regular file")]
    InvalidFile(PathBuf),
    #[error("config file exceeds {MAX_CONFIG_BYTES} bytes: {0}")]
    TooLarge(PathBuf),
    #[error("invalid config JSON at {path}: {source}")]
    Json {
        path: PathBuf,
        source: serde_json::Error,
    },
    #[error("unsupported config schema version {0}")]
    UnsupportedVersion(u32),
}

impl ConfigError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::EmptyOverride(_) => "empty_config_override",
            Self::MissingPlatformDir(_) => "missing_platform_directory",
            Self::Io { .. } => "config_io",
            Self::InvalidFile(_) => "invalid_config_file",
            Self::TooLarge(_) => "config_too_large",
            Self::Json { .. } => "invalid_config_json",
            Self::UnsupportedVersion(_) => "unsupported_config_schema",
        }
    }

    fn io(path: &Path, source: io::Error) -> Self {
        if source.kind() == io::ErrorKind::FileTooLarge {
            return Self::TooLarge(path.to_owned());
        }
        Self::Io {
            path: path.to_owned(),
            source,
        }
    }

    fn json(path: &Path, source: serde_json::Error) -> Self {
        Self::Json {
            path: path.to_owned(),
            source,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppConfig {
    schema_version: u32,
    #[serde(default)]
    pub watch_roots: Vec<PathBuf>,
    #[serde(default)]
    pub conflict_policy: SyncConflictPolicy,
    #[serde(default)]
    pub editor: EditorSettings,
    #[serde(default)]
    pub shadow_backups: ShadowSettings,
    #[serde(default)]
    pub cache: CacheSettings,
    #[serde(default)]
    pub custom_field_defs: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub ui: UiPreferences,
    #[serde(default)]
    pub keybindings: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub import: ImportSettings,
    #[serde(default)]
    pub daemon: DaemonSettings,
}

impl Settings for AppConfig {
    const APP_ID: &'static str = "thumblib";
    const FOLDER_NAME: &'static str = "ThumbLib";
    const SCHEMA_VERSION: u32 = 1;
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            schema_version: Self::SCHEMA_VERSION,
            watch_roots: Vec::new(),
            conflict_policy: SyncConflictPolicy::default(),
            editor: EditorSettings::default(),
            shadow_backups: ShadowSettings::default(),
            cache: CacheSettings::default(),
            custom_field_defs: BTreeMap::new(),
            ui: UiPreferences::default(),
            keybindings: BTreeMap::new(),
            import: ImportSettings::default(),
            daemon: DaemonSettings::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncConflictPolicy {
    #[default]
    AutoApplyNewest,
    ConfirmBeforeOverwritingSqlite,
}

fn default_editor_args() -> Vec<String> {
    vec!["{file}".to_owned()]
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EditorSettings {
    pub photocraft_path: Option<PathBuf>,
    pub custom_editor_path: Option<PathBuf>,
    #[serde(default = "default_editor_args")]
    pub custom_editor_args: Vec<String>,
}

impl Default for EditorSettings {
    fn default() -> Self {
        Self {
            photocraft_path: None,
            custom_editor_path: None,
            custom_editor_args: default_editor_args(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShadowSettings {
    pub on_clean_exit: bool,
    pub interval_minutes: u32,
    pub keep: u8,
}

impl Default for ShadowSettings {
    fn default() -> Self {
        Self {
            on_clean_exit: true,
            interval_minutes: 30,
            keep: 7,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CacheSettings {
    pub directory: Option<PathBuf>,
    #[serde(alias = "preview_cache_max_bytes")]
    pub quota_bytes: u64,
}

impl Default for CacheSettings {
    fn default() -> Self {
        Self {
            directory: None,
            quota_bytes: 2_000_000_000,
        }
    }
}

pub const DEFAULT_GALLERY_TILE_SIZE: u16 = 220;
pub const MIN_GALLERY_TILE_SIZE: u16 = 120;
pub const MAX_GALLERY_TILE_SIZE: u16 = 380;
pub const DEFAULT_SIDEBAR_WIDTH: u16 = 260;
pub const DEFAULT_INSPECTOR_WIDTH: u16 = 320;
pub const DEFAULT_YOUTUBE_MAX_BYTES: u64 = 2_000_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiPreferences {
    pub theme: ThemePreference,
    pub gallery_tile_size: Option<u16>,
    pub sidebar_open: bool,
    pub sidebar_width: u16,
    pub inspector_open: bool,
    pub inspector_width: u16,
    pub sort_order: SortOrder,
    pub include_subfolders: bool,
    pub copy_path_modifier: CopyPathModifier,
    pub shell_quote_copied_paths: bool,
    pub show_stack_badge: bool,
    pub show_state_pill: bool,
    pub show_rendition_pill: bool,
    pub show_size_warning: bool,
    pub youtube_max_bytes: u64,
}

impl Default for UiPreferences {
    fn default() -> Self {
        Self {
            theme: ThemePreference::default(),
            gallery_tile_size: None,
            sidebar_open: true,
            sidebar_width: DEFAULT_SIDEBAR_WIDTH,
            inspector_open: true,
            inspector_width: DEFAULT_INSPECTOR_WIDTH,
            sort_order: SortOrder::default(),
            include_subfolders: true,
            copy_path_modifier: CopyPathModifier::default(),
            shell_quote_copied_paths: false,
            show_stack_badge: true,
            show_state_pill: true,
            show_rendition_pill: true,
            show_size_warning: true,
            youtube_max_bytes: DEFAULT_YOUTUBE_MAX_BYTES,
        }
    }
}

impl UiPreferences {
    /// Effective tile size in logical pixels, clamped to valid grid bounds.
    pub fn effective_tile_size(&self) -> u16 {
        self.gallery_tile_size
            .unwrap_or(DEFAULT_GALLERY_TILE_SIZE)
            .clamp(MIN_GALLERY_TILE_SIZE, MAX_GALLERY_TILE_SIZE)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortOrder {
    #[default]
    UpdatedDesc,
    UpdatedAsc,
    NameAsc,
    NameDesc,
    FolderAsc,
}

impl SortOrder {
    pub const ALL: [Self; 5] = [
        Self::UpdatedDesc,
        Self::UpdatedAsc,
        Self::NameAsc,
        Self::NameDesc,
        Self::FolderAsc,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::UpdatedDesc => "Recently Updated",
            Self::UpdatedAsc => "Oldest Updated",
            Self::NameAsc => "Name (A–Z)",
            Self::NameDesc => "Name (Z–A)",
            Self::FolderAsc => "Folder Path",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CopyPathModifier {
    #[default]
    AltClick,
    CtrlShiftClick,
    SuperClick,
}

impl CopyPathModifier {
    pub const ALL: [Self; 3] = [Self::AltClick, Self::CtrlShiftClick, Self::SuperClick];

    pub const fn label(self) -> &'static str {
        match self {
            Self::AltClick => "Alt+Click",
            Self::CtrlShiftClick => "Ctrl+Shift+Click",
            Self::SuperClick => "Super+Click",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ImportSettings {
    pub xmp_label_map: BTreeMap<String, String>,
    pub xmp_collection_prefixes: Vec<String>,
}

impl Default for ImportSettings {
    fn default() -> Self {
        let mut xmp_label_map = BTreeMap::new();
        xmp_label_map.insert("Red".into(), "wip".into());
        xmp_label_map.insert("Green".into(), "candidate".into());
        xmp_label_map.insert("Blue".into(), "testing".into());
        xmp_label_map.insert("Yellow".into(), "inbox".into());
        xmp_label_map.insert("Purple".into(), "published".into());
        Self {
            xmp_label_map,
            xmp_collection_prefixes: vec![
                "collection/".into(),
                "collection:".into(),
                "Collection|".into(),
            ],
        }
    }
}

impl ImportSettings {
    /// Resolve an `xmp:Label` value to a ThumbLib `state` tag using case-insensitive lookup.
    pub fn map_xmp_label(&self, label: &str) -> Option<String> {
        let trimmed = label.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(mapped) = self.xmp_label_map.get(trimmed) {
            return Some(mapped.clone());
        }
        self.xmp_label_map
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(trimmed))
            .map(|(_, v)| v.clone())
    }

    /// Split a subject into `(is_collection, tag_name)` using configured prefixes.
    pub fn classify_subject(&self, raw: &str) -> Option<(bool, String)> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        for prefix in &self.xmp_collection_prefixes {
            if trimmed.len() > prefix.len()
                && trimmed
                    .get(..prefix.len())
                    .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
            {
                let rest = trimmed[prefix.len()..].trim();
                if !rest.is_empty() {
                    return Some((true, rest.to_owned()));
                }
            }
        }
        Some((false, trimmed.to_owned()))
    }
}

/// Default loopback HTTP bind address for `tl daemon` (PRD §6.4).
pub const DEFAULT_DAEMON_BIND_ADDR: &str = "127.0.0.1:47821";
/// Default debounce window for the daemon-owned `notify` watcher in milliseconds.
pub const DEFAULT_DAEMON_WATCHER_DEBOUNCE_MS: u64 = 250;

fn default_daemon_bind_addr() -> String {
    DEFAULT_DAEMON_BIND_ADDR.to_owned()
}

fn default_true() -> bool {
    true
}

fn default_daemon_watcher_debounce_ms() -> u64 {
    DEFAULT_DAEMON_WATCHER_DEBOUNCE_MS
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DaemonSettings {
    /// Loopback-only HTTP bind address (`127.0.0.1:<port>` or `[::1]:<port>`).
    #[serde(default = "default_daemon_bind_addr")]
    pub bind_addr: String,
    /// Enable the local IPC socket (Unix domain socket on Unix; Named Pipe on Windows).
    #[serde(default = "default_true")]
    pub enable_ipc_socket: bool,
    /// Optional custom Unix domain socket path; defaults to `<config-dir>/daemon.sock`.
    pub ipc_socket_path: Option<PathBuf>,
    /// Optional Windows Named Pipe name override (e.g. `\\.\pipe\thumblib`).
    pub named_pipe_name: Option<String>,
    /// Debounce window in milliseconds for the daemon-owned `notify` watcher.
    #[serde(default = "default_daemon_watcher_debounce_ms")]
    pub watcher_debounce_ms: u64,
    /// Optional preview worker thread count override (defaults to `max(1, num_cpus - 1)`).
    pub preview_workers: Option<usize>,
}

impl Default for DaemonSettings {
    fn default() -> Self {
        Self {
            bind_addr: default_daemon_bind_addr(),
            enable_ipc_socket: true,
            ipc_socket_path: None,
            named_pipe_name: None,
            watcher_debounce_ms: DEFAULT_DAEMON_WATCHER_DEBOUNCE_MS,
            preview_workers: None,
        }
    }
}

impl DaemonSettings {
    /// Effective Unix domain socket path for local IPC, if enabled.
    pub fn effective_ipc_socket(&self, paths: &AppPaths) -> Option<PathBuf> {
        if !self.enable_ipc_socket {
            return None;
        }
        Some(
            self.ipc_socket_path
                .clone()
                .unwrap_or_else(|| paths.daemon_socket.clone()),
        )
    }

    /// Deterministic Windows Named Pipe name for this config directory.
    pub fn effective_named_pipe_name(&self, paths: &AppPaths) -> String {
        if let Some(custom) = &self.named_pipe_name
            && !custom.trim().is_empty()
        {
            return custom.clone();
        }
        let digest = blake3::hash(paths.config_dir.to_string_lossy().as_bytes()).to_hex();
        format!(r"\\.\pipe\thumblib-{}", &digest[..16])
    }

    /// Effective bounded preview worker count (`max(1, available_parallelism - 1)` by default).
    pub fn effective_preview_workers(&self) -> usize {
        self.preview_workers
            .unwrap_or_else(|| {
                std::thread::available_parallelism()
                    .map(|n| n.get().saturating_sub(1))
                    .unwrap_or(1)
            })
            .max(1)
    }
}

/// Parse and strictly validate that a daemon bind address is a loopback IP socket address.
///
/// Rejects `0.0.0.0`, `::`, LAN/public IPs, and hostnames before any socket is opened.
pub fn parse_loopback_bind_addr(raw: &str) -> Result<std::net::SocketAddr, String> {
    let trimmed = raw.trim();
    let addr: std::net::SocketAddr = trimmed.parse().map_err(|err| {
        format!(
            "invalid daemon bind address `{trimmed}`: {err}; expected a loopback IP:port such as 127.0.0.1:47821 or [::1]:47821"
        )
    })?;
    if !addr.ip().is_loopback() {
        return Err(format!(
            "refusing non-loopback daemon bind address `{addr}`: ThumbLib daemon binds strictly to loopback (127.0.0.1 or ::1)"
        ));
    }
    Ok(addr)
}

impl AppConfig {
    /// Load trusted-version settings or atomically create defaults when the file is absent.
    /// If another ThumbLib writer creates the file first, load its settings.
    pub fn load_or_create(paths: &AppPaths) -> Result<Self, ConfigError> {
        let path = &paths.config_file;
        if let Some(config) = Self::load(path)? {
            return Ok(config);
        }
        let _lock = lock_config_writer(paths)?;
        if let Some(config) = Self::load(path)? {
            return Ok(config);
        }
        let config = Self::default();
        DiskFiles
            .write(path, &config.to_json(path)?)
            .map_err(|source| ConfigError::io(path, source))?;
        Ok(config)
    }

    /// Persist the whole settings document atomically via the Craft disk backend.
    pub fn save(&self, paths: &AppPaths) -> Result<(), ConfigError> {
        let path = &paths.config_file;
        let json = self.to_json(path)?;
        let _lock = lock_config_writer(paths)?;
        regular_file_exists(path)?;
        DiskFiles
            .write(path, &json)
            .map_err(|source| ConfigError::io(path, source))
    }

    fn load(path: &Path) -> Result<Option<Self>, ConfigError> {
        if !regular_file_exists(path)? {
            return Ok(None);
        }
        let Some(json) = DiskFiles
            .read(path)
            .map_err(|source| ConfigError::io(path, source))?
        else {
            return Ok(None);
        };
        let config: Self =
            serde_json::from_str(&json).map_err(|source| ConfigError::json(path, source))?;
        config.validate_version()?;
        Ok(Some(config))
    }

    fn to_json(&self, path: &Path) -> Result<String, ConfigError> {
        self.validate_version()?;
        let mut json =
            serde_json::to_string_pretty(self).map_err(|source| ConfigError::json(path, source))?;
        json.push('\n');
        if json.len() as u64 > MAX_CONFIG_BYTES {
            return Err(ConfigError::TooLarge(path.to_owned()));
        }
        Ok(json)
    }

    fn validate_version(&self) -> Result<(), ConfigError> {
        if self.schema_version != Self::SCHEMA_VERSION {
            return Err(ConfigError::UnsupportedVersion(self.schema_version));
        }
        Ok(())
    }

    /// Parse structured custom field definitions from `config.json`.
    pub fn parsed_custom_field_defs(&self) -> Vec<CustomFieldDef> {
        let mut defs = Vec::new();
        for (idx, (key, value)) in self.custom_field_defs.iter().enumerate() {
            if let Ok(mut def) = serde_json::from_value::<CustomFieldDef>(value.clone()) {
                if def.key.is_empty() {
                    def.key = key.clone();
                }
                defs.push(def);
                continue;
            }
            let field_type_str = value
                .get("field_type")
                .or_else(|| value.get("type"))
                .and_then(|v| v.as_str())
                .unwrap_or("text");
            let field_type = field_type_str.parse().unwrap_or(CustomFieldType::Text);
            let label = value
                .get("label")
                .and_then(|v| v.as_str())
                .unwrap_or(key)
                .to_owned();
            let options = value
                .get("options")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|item| item.as_str().map(ToOwned::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            let sort_order = value
                .get("sort_order")
                .and_then(|v| v.as_i64())
                .and_then(|v| i32::try_from(v).ok())
                .unwrap_or(i32::try_from(idx).unwrap_or(0));
            defs.push(CustomFieldDef {
                key: key.clone(),
                label,
                field_type,
                options,
                sort_order,
            });
        }
        defs
    }

    pub fn upsert_custom_field_def(&mut self, def: &CustomFieldDef) {
        if let Ok(val) = serde_json::to_value(def) {
            self.custom_field_defs.insert(def.key.clone(), val);
        }
    }

    pub fn add_watch_root(&mut self, abs_path: &Path) {
        if !self.watch_roots.iter().any(|existing| existing == abs_path) {
            self.watch_roots.push(abs_path.to_path_buf());
        }
    }

    pub fn remove_watch_root(&mut self, abs_path: &Path) {
        self.watch_roots.retain(|existing| existing != abs_path);
    }
}

const CONFIG_LOCK_NAME: &str = ".config.json.lock";
const CONFIG_LOCK_WAIT: Duration = Duration::from_secs(2);
const CONFIG_LOCK_POLL: Duration = Duration::from_millis(10);

fn lock_config_writer(paths: &AppPaths) -> Result<fs::File, ConfigError> {
    DiskFiles
        .create_dir(&paths.config_dir)
        .map_err(|source| ConfigError::io(&paths.config_dir, source))?;
    let path = paths.config_dir.join(CONFIG_LOCK_NAME);
    regular_file_exists(&path)?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    // Keep one lock file across writes. Unlinking it could let a second process
    // lock a different inode while another writer still holds the original lock.
    let lock = options
        .open(&path)
        .map_err(|source| ConfigError::io(&path, source))?;
    let start = Instant::now();
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(fs::TryLockError::WouldBlock) if start.elapsed() < CONFIG_LOCK_WAIT => {
                std::thread::sleep(CONFIG_LOCK_POLL);
            }
            Err(error) => return Err(ConfigError::io(&path, error.into())),
        }
    }
}

// DiskFiles uses craft-atomic, which follows symlinks. A config symlink could lead outside
// the selected directory, and a non-regular file could block a bounded read.
fn regular_file_exists(path: &Path) -> Result<bool, ConfigError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(true),
        Ok(_) => Err(ConfigError::InvalidFile(path.to_owned())),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(ConfigError::io(path, source)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_save_and_reload_preserves_every_field() {
        let temp = tempfile::tempdir().expect("temp config");
        let paths = AppPaths::resolve(Some(temp.path().to_owned())).expect("paths");
        let mut config = AppConfig::load_or_create(&paths).expect("create config");
        assert_eq!(config, AppConfig::default());
        assert_eq!(config.cache.quota_bytes, 2_000_000_000);

        config.watch_roots.push(temp.path().join("images"));
        config.conflict_policy = SyncConflictPolicy::ConfirmBeforeOverwritingSqlite;
        config.editor = EditorSettings {
            photocraft_path: Some("editors/PhotoCraft".into()),
            custom_editor_path: Some("editors/custom".into()),
            custom_editor_args: vec!["--edit".into(), "{file}".into()],
        };
        config.shadow_backups = ShadowSettings {
            on_clean_exit: false,
            interval_minutes: 15,
            keep: 5,
        };
        config.cache = CacheSettings {
            directory: Some("fast-cache".into()),
            quota_bytes: 100_000,
        };
        config
            .custom_field_defs
            .insert("reviewed".into(), serde_json::json!({"type": "boolean"}));
        config.ui = UiPreferences {
            theme: ThemePreference::Dark,
            gallery_tile_size: Some(192),
            ..UiPreferences::default()
        };
        config.keybindings.insert(
            "copy-path".into(),
            vec!["Alt+C".into(), "Ctrl+Shift+C".into()],
        );

        config.save(&paths).expect("save config");
        assert_eq!(
            AppConfig::load_or_create(&paths).expect("reload config"),
            config
        );
        assert_eq!(fs::read_dir(temp.path()).expect("config files").count(), 2);
        assert!(temp.path().join(CONFIG_LOCK_NAME).is_file());

        let mut paths = paths;
        paths.apply_cache_settings(&config);
        assert_eq!(paths.preview_cache, temp.path().join("fast-cache/previews"));
    }

    #[test]
    fn config_concurrent_initializers_observe_one_complete_file() {
        let temp = tempfile::tempdir().expect("temp config");
        let paths = AppPaths::resolve(Some(temp.path().join("config"))).expect("paths");
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let worker = || {
                barrier.wait();
                AppConfig::load_or_create(&paths).expect("create or load")
            };
            let first = scope.spawn(worker);
            let second = scope.spawn(worker);
            assert_eq!(first.join().expect("first result"), AppConfig::default());
            assert_eq!(second.join().expect("second result"), AppConfig::default());
        });
        assert_eq!(
            fs::read_dir(&paths.config_dir)
                .expect("config files")
                .count(),
            2
        );
        assert!(paths.config_dir.join(CONFIG_LOCK_NAME).is_file());
    }

    #[test]
    fn config_concurrent_initialize_and_save_preserve_the_explicit_settings() {
        let temp = tempfile::tempdir().expect("temp config");
        let paths = AppPaths::resolve(Some(temp.path().join("config"))).expect("paths");
        let mut saved = AppConfig::default();
        saved.ui.theme = ThemePreference::Dark;
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let initializer = scope.spawn(|| {
                barrier.wait();
                AppConfig::load_or_create(&paths).expect("initialize or read config")
            });
            barrier.wait();
            saved.save(&paths).expect("save explicit preferences");
            let loaded = initializer.join().expect("initializer result");
            assert!(loaded == AppConfig::default() || loaded == saved);
        });
        assert_eq!(
            AppConfig::load_or_create(&paths).expect("load config"),
            saved
        );
    }

    #[cfg(unix)]
    #[test]
    fn config_rejects_a_symlink_to_another_directory() {
        let temp = tempfile::tempdir().expect("temp config");
        let paths = AppPaths::resolve(Some(temp.path().join("config"))).expect("paths");
        let outside = temp.path().join("external.json");
        fs::write(&outside, b"untouched").expect("create sentinel");
        fs::create_dir(&paths.config_dir).expect("create config directory");
        std::os::unix::fs::symlink(&outside, &paths.config_file).expect("symlink config");

        assert!(matches!(
            AppConfig::load_or_create(&paths),
            Err(ConfigError::InvalidFile(_))
        ));
        assert!(matches!(
            AppConfig::default().save(&paths),
            Err(ConfigError::InvalidFile(_))
        ));
        assert_eq!(fs::read(outside).expect("read sentinel"), b"untouched");
    }
}
