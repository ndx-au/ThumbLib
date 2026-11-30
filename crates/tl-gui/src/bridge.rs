//! Engine bridge: pure-data boundary between `tl-gui` presentation and `tl-core` storage/config.

use std::path::{Path, PathBuf};

use thiserror::Error;
use tl_core::config::{AppConfig, AppPaths, ConfigError, SortOrder, UiPreferences};
use tl_core::storage::{
    AssetQuery, AssetQueryHit, LibraryDb, RootRecord, ShadowBackupReport, StorageError,
    shadow_backup,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineMode {
    Standalone,
}

impl EngineMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Standalone => "Standalone",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncStatus {
    Synced,
    Dirty,
    Error(String),
}

impl SyncStatus {
    pub fn label(&self) -> &str {
        match self {
            Self::Synced => "Synced",
            Self::Dirty => "Unsaved shadow",
            Self::Error(_) => "Sync error",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShadowFlushOutcome {
    SkippedClean,
    SkippedDisabled,
    Flushed(ShadowBackupReport),
}

#[derive(Debug, Error)]
pub enum BridgeError {
    #[error("configuration error: {0}")]
    Config(#[from] ConfigError),
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),
}

/// Pure-data snapshot returned by [`EngineBridge::load_snapshot`].
#[derive(Debug, Clone, Default)]
pub struct StudioSnapshot {
    pub total_assets: usize,
    pub roots: Vec<RootRecord>,
    pub assets: Vec<AssetQueryHit>,
}

/// Owns the in-process `tl-core` database, configuration, paths, and dirty-state tracking.
pub struct EngineBridge {
    paths: AppPaths,
    config: AppConfig,
    db: LibraryDb,
    dirty: bool,
    mode: EngineMode,
}

impl EngineBridge {
    /// Open (or initialize) the isolated ThumbLib config and SQLite database.
    pub fn open(config_dir: Option<PathBuf>) -> Result<Self, BridgeError> {
        let paths = AppPaths::resolve(config_dir)?;
        let config = AppConfig::load_or_create(&paths)?;
        let db = LibraryDb::open(&paths)?;
        Ok(Self {
            paths,
            config,
            db,
            dirty: false,
            mode: EngineMode::Standalone,
        })
    }

    pub fn paths(&self) -> &AppPaths {
        &self.paths
    }

    pub fn config(&self) -> &AppConfig {
        &self.config
    }

    pub fn db(&self) -> &LibraryDb {
        &self.db
    }

    pub fn db_mut(&mut self) -> &mut LibraryDb {
        &mut self.db
    }

    pub fn mode(&self) -> EngineMode {
        self.mode
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Persist updated UI preferences atomically to `config.json` via `craft-settings`/`craft-atomic`.
    pub fn save_ui_preferences(&mut self, ui: UiPreferences) -> Result<(), BridgeError> {
        self.config.ui = ui;
        self.config.save(&self.paths)?;
        Ok(())
    }

    /// Persist full `AppConfig` atomically to `config.json`.
    pub fn save_config(&mut self, config: AppConfig) -> Result<(), BridgeError> {
        config.save(&self.paths)?;
        self.config = config;
        Ok(())
    }

    /// Load an initial or refreshed pure-data snapshot for the studio shell.
    pub fn load_snapshot(
        &self,
        query: &AssetQuery,
        sort_order: SortOrder,
    ) -> Result<StudioSnapshot, BridgeError> {
        let total_assets = self.count_all_assets()?;
        let roots = self.db.list_roots()?;
        let mut assets = self.db.query_assets(query)?;
        sort_hits(&mut assets, sort_order);
        Ok(StudioSnapshot {
            total_assets,
            roots,
            assets,
        })
    }

    /// Query assets using `AssetQuery` and apply the requested UI sort order.
    pub fn query_assets(
        &self,
        query: &AssetQuery,
        sort_order: SortOrder,
    ) -> Result<Vec<AssetQueryHit>, BridgeError> {
        let mut assets = self.db.query_assets(query)?;
        sort_hits(&mut assets, sort_order);
        Ok(assets)
    }

    /// Total number of indexed logical assets in SQLite.
    pub fn count_all_assets(&self) -> Result<usize, BridgeError> {
        let count: i64 = self
            .db
            .connection()
            .query_row("SELECT COUNT(*) FROM assets", [], |row| row.get(0))
            .map_err(StorageError::from)?;
        Ok(usize::try_from(count).unwrap_or(0))
    }

    /// Flush a `PRAGMA quick_check`-validated rolling shadow backup if the DB is marked dirty
    /// and `shadow_backups.on_clean_exit` is enabled.
    pub fn flush_shadow_if_dirty(&mut self) -> Result<ShadowFlushOutcome, BridgeError> {
        if !self.dirty {
            return Ok(ShadowFlushOutcome::SkippedClean);
        }
        if !self.config.shadow_backups.on_clean_exit {
            return Ok(ShadowFlushOutcome::SkippedDisabled);
        }
        let report = shadow_backup(&self.paths, self.config.shadow_backups.keep)?;
        self.dirty = false;
        Ok(ShadowFlushOutcome::Flushed(report))
    }

    /// Resolve a user-supplied `--open <path>` to a relative folder filter if it lies inside a root.
    pub fn resolve_open_folder(&self, path: &Path) -> Option<String> {
        let canonical = std::fs::canonicalize(path).ok()?;
        let roots = self.db.list_roots().ok()?;
        for root in roots {
            if let Ok(rel) = canonical.strip_prefix(&root.abs_path) {
                let normalized = rel
                    .components()
                    .filter_map(|c| match c {
                        std::path::Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("/");
                return Some(normalized);
            }
        }
        None
    }
}

/// Deterministically sort query hits according to the active UI [`SortOrder`].
pub fn sort_hits(hits: &mut [AssetQueryHit], order: SortOrder) {
    match order {
        SortOrder::UpdatedDesc => hits.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.stem.cmp(&b.stem))
                .then_with(|| a.asset_id.cmp(&b.asset_id))
        }),
        SortOrder::UpdatedAsc => hits.sort_by(|a, b| {
            a.updated_at
                .cmp(&b.updated_at)
                .then_with(|| a.stem.cmp(&b.stem))
                .then_with(|| a.asset_id.cmp(&b.asset_id))
        }),
        SortOrder::NameAsc => hits.sort_by(|a, b| {
            a.stem
                .to_lowercase()
                .cmp(&b.stem.to_lowercase())
                .then_with(|| a.asset_id.cmp(&b.asset_id))
        }),
        SortOrder::NameDesc => hits.sort_by(|a, b| {
            b.stem
                .to_lowercase()
                .cmp(&a.stem.to_lowercase())
                .then_with(|| a.asset_id.cmp(&b.asset_id))
        }),
        SortOrder::FolderAsc => hits.sort_by(|a, b| {
            a.folder
                .as_str()
                .cmp(b.folder.as_str())
                .then_with(|| a.stem.to_lowercase().cmp(&b.stem.to_lowercase()))
                .then_with(|| a.asset_id.cmp(&b.asset_id))
        }),
    }
}
