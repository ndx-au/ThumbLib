//! Engine bridge: pure-data boundary between `tl-gui` presentation and `tl-core` storage/config.

use std::path::{Path, PathBuf};

use thiserror::Error;
use tl_core::config::{
    AppConfig, AppPaths, ConfigError, EditorSettings, SortOrder, SyncConflictPolicy, UiPreferences,
};
use tl_core::domain::{AgentNote, AssetId, CustomFieldDef, NoteId, TagNamespace};
use tl_core::editor::{EditorError, ReleaseDownloadOutcome, download_photocraft_release};
use tl_core::import::{ImportError, ImportOptions, ImportReport, import_folder};
use tl_core::ops::{
    ConvertRequest, CropRequest, OpResult, OpsError, ResizeRequest, SystemTrash, TrashPort,
    op_convert, op_crop, op_resize,
};
use tl_core::preview::DiskPreviewCache;
use tl_core::stacks::{create_stack, remove_from_stack, set_stack_cover, write_through_asset};
use tl_core::storage::{
    AssetQuery, AssetQueryHit, EntityKind, FolderCountSummary, LibraryDb, RebuildReport,
    RootRecord, ShadowBackupReport, StackDetail, StorageError, TaxonomyCount,
    rebuild_from_sidecars, shadow_backup,
};
use tl_core::sync::SyncError;
use tl_core::watcher::{
    DirtyShadowScheduler, PendingSidecarConflict, WatchBatch, WatchReconcileReport, WatcherError,
    WriteSuppressor, apply_sidecar_conflict, reconcile_watch_batch,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineMode {
    Standalone,
    DaemonConnected,
    DaemonDisconnected,
}

impl EngineMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Standalone => "Standalone",
            Self::DaemonConnected => "Daemon",
            Self::DaemonDisconnected => "Daemon (Disconnected)",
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
    #[error("import error: {0}")]
    Import(#[from] ImportError),
    #[error("sync/stack error: {0}")]
    Sync(#[from] SyncError),
    #[error("image operation error: {0}")]
    Ops(#[from] OpsError),
    #[error("watcher error: {0}")]
    Watcher(#[from] WatcherError),
    #[error("editor error: {0}")]
    Editor(#[from] EditorError),
    #[error("trash error: {0}")]
    Trash(String),
    #[error("validation error: {0}")]
    Validation(String),
}

/// Pure-data snapshot returned by [`EngineBridge::load_snapshot`].
#[derive(Debug, Clone, Default)]
pub struct StudioSnapshot {
    pub total_assets: usize,
    pub roots: Vec<RootRecord>,
    pub folder_counts: Vec<FolderCountSummary>,
    pub taxonomy_counts: Vec<TaxonomyCount>,
    pub assets: Vec<AssetQueryHit>,
}

/// Owns the in-process `tl-core` database, configuration, paths, dirty-state tracking,
/// and optional `tl-daemon` SSE client attachment.
pub struct EngineBridge {
    paths: AppPaths,
    config: AppConfig,
    db: LibraryDb,
    dirty: bool,
    mode: EngineMode,
    daemon_sse: Option<tl_daemon::SseSubscriber>,
    daemon_disconnect_reason: Option<String>,
    trash_port: Box<dyn TrashPort + Send>,
}

impl EngineBridge {
    /// Open (or initialize) the isolated ThumbLib config and SQLite database.
    /// Automatically attaches to a running `tl-daemon` when present; otherwise runs standalone.
    pub fn open(config_dir: Option<PathBuf>) -> Result<Self, BridgeError> {
        let paths = AppPaths::resolve(config_dir)?;
        let config = AppConfig::load_or_create(&paths)?;
        let db = LibraryDb::open(&paths)?;
        let (mode, daemon_sse) = if tl_daemon::DaemonClient::discover(&paths).is_some() {
            (
                EngineMode::DaemonConnected,
                Some(tl_daemon::SseSubscriber::start(paths.clone())),
            )
        } else {
            (EngineMode::Standalone, None)
        };
        Ok(Self {
            paths,
            config,
            db,
            dirty: false,
            mode,
            daemon_sse,
            daemon_disconnect_reason: None,
            trash_port: Box::new(SystemTrash),
        })
    }

    /// Explicitly attempt to attach to a running `tl-daemon` for this config directory.
    pub fn attach_daemon(&mut self) -> bool {
        if tl_daemon::DaemonClient::discover(&self.paths).is_some() {
            self.daemon_sse = Some(tl_daemon::SseSubscriber::start(self.paths.clone()));
            self.mode = EngineMode::DaemonConnected;
            self.daemon_disconnect_reason = None;
            true
        } else {
            false
        }
    }

    /// Drain pending `/v1/events` SSE notifications and update [`EngineMode`] cleanly.
    pub fn poll_daemon_sse(&mut self) -> Vec<tl_daemon::SseNotification> {
        let mut out = Vec::new();
        if let Some(sub) = &self.daemon_sse {
            while let Some(note) = sub.try_recv() {
                match &note {
                    tl_daemon::SseNotification::Connected { .. } => {
                        self.mode = EngineMode::DaemonConnected;
                        self.daemon_disconnect_reason = None;
                    }
                    tl_daemon::SseNotification::Disconnected { reason } => {
                        self.mode = EngineMode::DaemonDisconnected;
                        self.daemon_disconnect_reason = Some(reason.clone());
                    }
                    tl_daemon::SseNotification::Event(_) => {}
                }
                out.push(note);
            }
        }
        out
    }

    pub fn daemon_disconnect_reason(&self) -> Option<&str> {
        self.daemon_disconnect_reason.as_deref()
    }

    pub fn with_trash_port(mut self, trash: Box<dyn TrashPort + Send>) -> Self {
        self.trash_port = trash;
        self
    }

    pub fn run_resize_op(
        &mut self,
        asset_id: AssetId,
        req: &ResizeRequest,
    ) -> Result<OpResult, BridgeError> {
        let res = op_resize(&mut self.db, asset_id, req, self.trash_port.as_ref())?;
        self.dirty = true;
        Ok(res)
    }

    pub fn run_crop_op(
        &mut self,
        asset_id: AssetId,
        req: &CropRequest,
    ) -> Result<OpResult, BridgeError> {
        let res = op_crop(&mut self.db, asset_id, req, self.trash_port.as_ref())?;
        self.dirty = true;
        Ok(res)
    }

    pub fn run_convert_op(
        &mut self,
        asset_id: AssetId,
        req: &ConvertRequest,
    ) -> Result<OpResult, BridgeError> {
        let res = op_convert(&mut self.db, asset_id, req, self.trash_port.as_ref())?;
        self.dirty = true;
        Ok(res)
    }

    pub fn set_conflict_policy(&mut self, policy: SyncConflictPolicy) -> Result<(), BridgeError> {
        let mut next = self.config.clone();
        next.conflict_policy = policy;
        self.save_config(next)
    }

    pub fn save_editor_settings(&mut self, editor: EditorSettings) -> Result<(), BridgeError> {
        let mut next = self.config.clone();
        next.editor = editor;
        self.save_config(next)
    }

    pub fn download_photocraft(
        &mut self,
        endpoint_url: &str,
        install_dir: &Path,
    ) -> Result<ReleaseDownloadOutcome, BridgeError> {
        let outcome = download_photocraft_release(endpoint_url, install_dir, &self.paths)?;
        if matches!(outcome, ReleaseDownloadOutcome::Installed { .. }) {
            self.config = AppConfig::load_or_create(&self.paths)?;
        }
        Ok(outcome)
    }

    pub fn rebuild_database_from_sidecars(&mut self) -> Result<RebuildReport, BridgeError> {
        let report = rebuild_from_sidecars(&self.paths)?;
        self.db = LibraryDb::open(&self.paths)?;
        self.dirty = true;
        Ok(report)
    }

    pub fn reconcile_watch_batch(
        &mut self,
        batch: &WatchBatch,
        suppressor: &mut WriteSuppressor,
        disk_cache: Option<&DiskPreviewCache>,
    ) -> Result<WatchReconcileReport, BridgeError> {
        let report =
            reconcile_watch_batch(&mut self.db, &self.paths, batch, suppressor, disk_cache)?;
        if report.assets_updated > 0 || report.assets_imported > 0 || report.renditions_removed > 0
        {
            self.dirty = true;
        }
        Ok(report)
    }

    pub fn apply_sidecar_conflict(
        &mut self,
        pending: &PendingSidecarConflict,
        suppressor: &mut WriteSuppressor,
    ) -> Result<(), BridgeError> {
        apply_sidecar_conflict(&mut self.db, &self.paths, pending, suppressor)?;
        self.dirty = true;
        Ok(())
    }

    pub fn tick_shadow_scheduler(
        &mut self,
        scheduler: &mut DirtyShadowScheduler,
        now: std::time::Instant,
    ) -> Result<Option<ShadowBackupReport>, BridgeError> {
        let keep = self.config.shadow_backups.keep;
        let report = scheduler.tick(self.dirty, now, &self.db, &self.paths, keep)?;
        if report.is_some() {
            self.dirty = false;
        }
        Ok(report)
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

    /// Persist updated UI preferences atomically to `config.json` via `craft-settings`/`craft-atomic`,
    /// preserving any `watch_roots` or schema edits written to `config.json`.
    pub fn save_ui_preferences(&mut self, ui: UiPreferences) -> Result<(), BridgeError> {
        let mut latest = AppConfig::load_or_create(&self.paths)?;
        latest.ui = ui;
        latest.save(&self.paths)?;
        self.config = latest;
        Ok(())
    }

    /// Persist craft-keymap chord overrides atomically without wiping unrelated Preferences.
    pub fn save_keybindings(
        &mut self,
        keybindings: std::collections::BTreeMap<String, Vec<String>>,
    ) -> Result<(), BridgeError> {
        let mut latest = AppConfig::load_or_create(&self.paths)?;
        latest.keybindings = keybindings;
        latest.save(&self.paths)?;
        self.config = latest;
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
        let folder_counts = self.db.list_folder_counts()?;
        let taxonomy_counts = self.db.list_taxonomy_counts()?;
        let mut assets = self.db.query_assets(query)?;
        sort_hits(&mut assets, sort_order);
        Ok(StudioSnapshot {
            total_assets,
            roots,
            folder_counts,
            taxonomy_counts,
            assets,
        })
    }

    /// Register a new Library Root in SQLite and `config.json`, then import its contents.
    pub fn add_and_import_root(&mut self, abs_path: &Path) -> Result<ImportReport, BridgeError> {
        let canonical = std::fs::canonicalize(abs_path).unwrap_or_else(|_| abs_path.to_owned());
        self.db.add_root(Some(&self.paths), &canonical, None)?;
        self.config = AppConfig::load_or_create(&self.paths)?;
        let report = import_folder(
            &mut self.db,
            &self.paths,
            &canonical,
            ImportOptions {
                parse_xmp: true,
                dry_run: false,
            },
        )?;
        self.dirty = true;
        Ok(report)
    }

    /// Rescan/import a folder inside an existing Library Root.
    pub fn import_folder(&mut self, folder_path: &Path) -> Result<ImportReport, BridgeError> {
        let report = import_folder(
            &mut self.db,
            &self.paths,
            folder_path,
            ImportOptions {
                parse_xmp: true,
                dry_run: false,
            },
        )?;
        self.dirty = true;
        Ok(report)
    }

    /// Remove a Library Root from SQLite and `config.json` non-destructively (files on disk stay untouched).
    pub fn remove_root(&mut self, abs_path: &Path) -> Result<bool, BridgeError> {
        let removed = self.db.remove_root(Some(&self.paths), abs_path)?;
        self.config = AppConfig::load_or_create(&self.paths)?;
        if removed {
            self.dirty = true;
        }
        Ok(removed)
    }

    /// Group selected assets into a new stack, persisting atomically to SQLite and sidecars.
    pub fn group_into_stack(&mut self, asset_ids: &[AssetId]) -> Result<StackDetail, BridgeError> {
        let detail = create_stack(&mut self.db, asset_ids, None, None, None)?;
        self.dirty = true;
        Ok(detail)
    }

    /// Promote `asset_id` to be the cover of its containing stack.
    pub fn set_asset_as_stack_cover(
        &mut self,
        asset_id: AssetId,
    ) -> Result<StackDetail, BridgeError> {
        let detail = self.db.get_asset_detail(asset_id, false, false)?;
        let Some(stack_id) = detail.stack_id else {
            return Err(BridgeError::Storage(StorageError::InvalidArgument(
                "asset is not a member of a stack".to_owned(),
            )));
        };
        let updated = set_stack_cover(&mut self.db, stack_id, asset_id)?;
        self.dirty = true;
        Ok(updated)
    }

    /// Remove `asset_id` from its stack (promoting merged metadata into `<stem>.tl.json`).
    /// Returns `Ok(None)` if the stack dissolved.
    pub fn remove_asset_from_stack(
        &mut self,
        asset_id: AssetId,
    ) -> Result<Option<StackDetail>, BridgeError> {
        let detail = self.db.get_asset_detail(asset_id, false, false)?;
        let Some(stack_id) = detail.stack_id else {
            return Err(BridgeError::Storage(StorageError::InvalidArgument(
                "asset is not a member of a stack".to_owned(),
            )));
        };
        let remaining = remove_from_stack(&mut self.db, stack_id, asset_id)?;
        self.dirty = true;
        Ok(remaining)
    }

    /// Explicitly move selected assets' rendition files (and standalone sidecars) to the OS Trash
    /// via the `trash` crate and remove them from SQLite. Never invoked automatically.
    pub fn trash_assets(&mut self, asset_ids: &[AssetId]) -> Result<usize, BridgeError> {
        let mut trashed_assets = 0_usize;
        for &asset_id in asset_ids {
            let detail = self.db.get_asset_detail(asset_id, false, false)?;
            if let Some(stack_id) = detail.stack_id {
                let _ = remove_from_stack(&mut self.db, stack_id, asset_id)?;
            }
            let folder_dir = detail.folder.under(&detail.root_path);
            let mut to_trash: Vec<PathBuf> = detail
                .renditions
                .iter()
                .map(|r| r.filename.under(&folder_dir))
                .filter(|p| p.exists())
                .collect();
            let sidecar_path = detail.sidecar_rel_path.under(&folder_dir);
            if sidecar_path.exists()
                && sidecar_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with(".tl.json"))
            {
                to_trash.push(sidecar_path);
            }
            if !to_trash.is_empty() {
                trash::delete_all(&to_trash).map_err(|e| BridgeError::Trash(e.to_string()))?;
            }
            if self.db.delete_asset(asset_id)? {
                trashed_assets += 1;
            }
        }
        if trashed_assets > 0 {
            self.dirty = true;
        }
        Ok(trashed_assets)
    }

    /// Execute `mutate` + sidecar write-through for `asset_ids` inside a SQLite `SAVEPOINT`.
    /// If any sidecar write fails (e.g. read-only directory), rolls back the SQLite changes
    /// so SQLite stays 100% consistent with on-disk sidecars.
    fn with_transactional_write_through<F>(
        &mut self,
        asset_ids: &[AssetId],
        mutate: F,
    ) -> Result<(), BridgeError>
    where
        F: FnOnce(&mut LibraryDb) -> Result<(), BridgeError>,
    {
        self.db
            .connection()
            .execute_batch("SAVEPOINT tl_inspector_tx;")
            .map_err(StorageError::from)?;

        let result = (|| -> Result<(), BridgeError> {
            mutate(&mut self.db)?;
            let mut flushed_stacks = std::collections::BTreeSet::new();
            for &aid in asset_ids {
                let detail = self.db.get_asset_detail(aid, false, false)?;
                if let Some(sid) = detail.stack_id
                    && !flushed_stacks.insert(sid)
                {
                    continue;
                }
                write_through_asset(&mut self.db, aid)?;
            }
            Ok(())
        })();

        match result {
            Ok(()) => {
                self.db
                    .connection()
                    .execute_batch("RELEASE SAVEPOINT tl_inspector_tx;")
                    .map_err(StorageError::from)?;
                self.dirty = true;
                Ok(())
            }
            Err(err) => {
                let _ = self.db.connection().execute_batch(
                    "ROLLBACK TO SAVEPOINT tl_inspector_tx; RELEASE SAVEPOINT tl_inspector_tx;",
                );
                Err(err)
            }
        }
    }

    pub fn set_primary_rendition_tx(
        &mut self,
        asset_id: AssetId,
        filename: &str,
    ) -> Result<(), BridgeError> {
        self.with_transactional_write_through(&[asset_id], |db| {
            db.set_primary_rendition(asset_id, filename)?;
            Ok(())
        })
    }

    pub fn batch_set_state_tx(
        &mut self,
        asset_ids: &[AssetId],
        state: Option<&str>,
    ) -> Result<(), BridgeError> {
        self.with_transactional_write_through(asset_ids, |db| {
            for &aid in asset_ids {
                db.set_asset_state(aid, state)?;
            }
            Ok(())
        })
    }

    pub fn batch_add_tag_tx(
        &mut self,
        asset_ids: &[AssetId],
        namespace: TagNamespace,
        name: &str,
    ) -> Result<(), BridgeError> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(BridgeError::Validation(
                "tag name cannot be empty".to_owned(),
            ));
        }
        self.with_transactional_write_through(asset_ids, |db| {
            for &aid in asset_ids {
                let detail = db.get_asset_detail(aid, false, false)?;
                if let Some(sid) = detail.stack_id
                    && namespace != TagNamespace::State
                {
                    db.add_stack_tag(sid, namespace, trimmed)?;
                } else {
                    db.add_asset_tag(aid, namespace, trimmed)?;
                }
            }
            Ok(())
        })
    }

    pub fn batch_remove_tag_tx(
        &mut self,
        asset_ids: &[AssetId],
        namespace: TagNamespace,
        name: &str,
    ) -> Result<(), BridgeError> {
        self.with_transactional_write_through(asset_ids, |db| {
            for &aid in asset_ids {
                let detail = db.get_asset_detail(aid, false, false)?;
                let _ = db.remove_asset_tag(aid, namespace, name)?;
                if let Some(sid) = detail.stack_id
                    && namespace != TagNamespace::State
                {
                    let _ = db.remove_stack_tag(sid, namespace, name)?;
                }
            }
            Ok(())
        })
    }

    pub fn update_stack_member_label_tx(
        &mut self,
        asset_id: AssetId,
        label: &str,
    ) -> Result<(), BridgeError> {
        self.with_transactional_write_through(&[asset_id], |db| {
            db.update_stack_member_meta(asset_id, Some(Some(label)), None)?;
            Ok(())
        })
    }

    pub fn reorder_stack_member_tx(
        &mut self,
        asset_id: AssetId,
        delta: isize,
    ) -> Result<(), BridgeError> {
        let detail = self.db.get_asset_detail(asset_id, false, true)?;
        let Some(stack) = detail.stack else {
            return Err(BridgeError::Validation(
                "asset is not a member of a stack".to_owned(),
            ));
        };
        let Some(pos) = stack.members.iter().position(|m| m.asset_id == asset_id) else {
            return Ok(());
        };
        let target_isize = pos as isize + delta;
        if target_isize < 0 || target_isize >= stack.members.len() as isize {
            return Ok(());
        }
        let target = target_isize as usize;
        let mut order_ids: Vec<AssetId> = stack.members.iter().map(|m| m.asset_id).collect();
        order_ids.swap(pos, target);

        self.with_transactional_write_through(&[asset_id], |db| {
            for (idx, &mid) in order_ids.iter().enumerate() {
                db.update_stack_member_meta(mid, None, Some(idx as u32))?;
            }
            Ok(())
        })
    }

    pub fn add_note_tx(
        &mut self,
        asset_id: AssetId,
        author: &str,
        body: &str,
    ) -> Result<(), BridgeError> {
        let body = body.trim();
        if body.is_empty() {
            return Err(BridgeError::Validation(
                "note body cannot be empty".to_owned(),
            ));
        }
        let note = AgentNote::new(author.to_owned(), body.to_owned());
        self.with_transactional_write_through(&[asset_id], |db| {
            db.add_agent_note(EntityKind::Asset, &asset_id.to_string(), &note)?;
            Ok(())
        })
    }

    pub fn edit_note_tx(
        &mut self,
        asset_id: AssetId,
        note_id: NoteId,
        new_body: &str,
    ) -> Result<(), BridgeError> {
        let trimmed = new_body.trim();
        if trimmed.is_empty() {
            return Err(BridgeError::Validation(
                "note body cannot be empty".to_owned(),
            ));
        }
        self.with_transactional_write_through(&[asset_id], |db| {
            let updated = db.update_agent_note(note_id, trimmed)?;
            if !updated {
                return Err(BridgeError::Storage(StorageError::NotFound {
                    entity: "note",
                    id: note_id.to_string(),
                }));
            }
            Ok(())
        })
    }

    pub fn batch_set_custom_field_tx(
        &mut self,
        asset_ids: &[AssetId],
        key: &str,
        raw_value: &str,
    ) -> Result<(), BridgeError> {
        let Some(def) = self.db.get_custom_field_def(key)? else {
            return Err(BridgeError::Validation(format!(
                "unknown custom field {key:?}"
            )));
        };
        let parsed = crate::inspector::parse_and_validate_custom_field_input(&def, raw_value)
            .map_err(BridgeError::Validation)?;
        self.with_transactional_write_through(asset_ids, |db| {
            for &aid in asset_ids {
                db.set_custom_field_value(EntityKind::Asset, &aid.to_string(), key, &parsed)?;
            }
            Ok(())
        })
    }

    pub fn define_custom_field_schema(&mut self, def: &CustomFieldDef) -> Result<(), BridgeError> {
        self.db.define_custom_field(&self.paths, def)?;
        self.config = AppConfig::load_or_create(&self.paths)?;
        self.dirty = true;
        Ok(())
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
