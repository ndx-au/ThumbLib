//! Pure-data studio state, command dispatch, toast queue, and `craft-quit` shutdown guard.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use craft_keymap::Platform;
use craft_quit::{CloseAnswer, CloseGuard, CloseScope, GuardStep};
use tl_core::config::{
    CopyPathModifier, EditorSettings, MAX_GALLERY_TILE_SIZE, MIN_GALLERY_TILE_SIZE, SortOrder,
    SyncConflictPolicy, ThemePreference, UiPreferences,
};
use tl_core::domain::{AssetId, CustomFieldDef, NoteId, RootId, TagNamespace};
use tl_core::editor::{
    PHOTOCRAFT_LATEST_RELEASE_API, ReleaseDownloadOutcome, detect_editor, launch_editor,
};
use tl_core::import::{ImportOptions, ImportReport, import_folder};
use tl_core::ops::{ConvertRequest, CropRequest, ResizeRequest};
use tl_core::storage::{
    AssetQuery, AssetQueryHit, LibraryDb, RootRecord, TagMatchMode, TaxonomyCount,
};
use tl_core::watcher::{
    DEFAULT_DEBOUNCE, DirtyShadowScheduler, LibraryWatcher, PendingSidecarConflict,
    WriteSuppressor, reject_sidecar_conflict,
};

use crate::bridge::{EngineBridge, ShadowFlushOutcome, StudioSnapshot, SyncStatus};
use crate::clipboard::{ClipboardPort, SystemClipboard, format_copied_paths};
use crate::gallery::resolve_selected_primary_paths;
use crate::inspector::{InspectorDrafts, InspectorSnapshot, build_inspector_snapshot};
use crate::keymap::{KeybindConflict, StudioAction, StudioKeymap};
use crate::lightbox::LightboxState;
use crate::platform::{FolderPicker, reveal_in_file_manager};
use crate::preview::PreviewCache;
use crate::sidebar::{FolderTreeNode, build_folder_tree};

/// Default lifetime for transient toast notifications.
pub const DEFAULT_TOAST_TTL: Duration = Duration::from_secs(4);
/// Maximum number of visible toast notifications kept in the queue.
pub const MAX_VISIBLE_TOASTS: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastLevel {
    Info,
    Success,
    Warning,
}

#[derive(Debug, Clone)]
pub struct ToastItem {
    pub id: u64,
    pub message: String,
    pub level: ToastLevel,
    pub created_at: Instant,
    pub ttl: Duration,
}

/// Target managed by `craft_quit::CloseGuard` during clean shutdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseTarget {
    DirtyShadowBackup,
}

/// Pure-data commands emitted by UI widgets or keyboard shortcuts and applied to [`StudioState`].
#[derive(Debug, Clone, PartialEq)]
pub enum StudioCommand {
    ReloadLibrary,
    SetSearchQuery(String),
    SubmitSearch,
    SetSortOrder(SortOrder),
    SetTileSize(u16),
    ToggleSidebar,
    SetSidebarWidth(u16),
    ToggleInspector,
    SetInspectorWidth(u16),
    TogglePreferences,
    SetTheme(ThemePreference),
    SetCopyPathModifier(CopyPathModifier),
    SetShellQuoteCopiedPaths(bool),
    SetCardOverlays {
        stack_badge: bool,
        state_pill: bool,
        rendition_pill: bool,
        size_warning: bool,
    },
    SetYoutubeMaxBytes(u64),
    // Sidebar folder tree & taxonomy filters (P02-S02)
    SetFolderFilterText(String),
    SetIncludeSubfolders(bool),
    SelectFolderScope {
        root_id: Option<RootId>,
        folder_rel: Option<String>,
    },
    RequestAddLibraryRoot,
    AddLibraryRoot(PathBuf),
    ImportFolder(PathBuf),
    RemoveLibraryRoot(PathBuf),
    RevealPath(PathBuf),
    CopyFolderPath(PathBuf),
    SetTagMatchMode(TagMatchMode),
    ToggleIncludeTag {
        namespace: TagNamespace,
        name: String,
    },
    ToggleExcludeTag {
        namespace: TagNamespace,
        name: String,
    },
    SetQuickStacksOnly(bool),
    SetQuickHasAgentNotes(bool),
    SetQuickUnassignedOrInbox(bool),
    SetQuickOverMaxBytes(bool),
    ClearAllFilters,
    // Selection, clipboard, stacks & gallery actions (P02-S03)
    SelectSingleAsset(AssetId),
    ToggleSelectAsset(AssetId),
    SelectRangeTo(usize),
    MoveSelectionBy {
        delta: isize,
        extend: bool,
    },
    SelectAllVisible,
    ClearSelection,
    CopyAssetPathsFromClick(AssetId),
    CopySelectedPaths,
    CopySpecificPath(PathBuf),
    GroupSelectedIntoStack,
    SetStackCover(AssetId),
    RemoveAssetFromStack(AssetId),
    TrashAssets(Vec<AssetId>),
    OpenLightbox(AssetId),
    CloseLightbox,
    LightboxStepGallery(isize),
    LightboxStepStack(isize),
    ToggleYoutubeOverlay,
    /// Begin capturing the next key chord for Preferences → Keybindings.
    StartKeybindCapture(StudioAction),
    CancelKeybindCapture,
    /// Apply a captured/canonical chord text to an action (`Policy::Refuse` conflict detection).
    AssignKeybinding {
        action: StudioAction,
        chord: String,
    },
    ResetKeybindings,
    // RHS Inspector commands (P02-S05)
    InspectorSetPrimaryRendition {
        asset_id: AssetId,
        filename: String,
    },
    InspectorBatchSetState(Option<String>),
    InspectorBatchAddTag {
        namespace: TagNamespace,
        name: String,
    },
    InspectorBatchRemoveTag {
        namespace: TagNamespace,
        name: String,
    },
    InspectorSetVariantLabel {
        asset_id: AssetId,
        label: String,
    },
    InspectorReorderStackMember {
        asset_id: AssetId,
        delta: isize,
    },
    InspectorAddNote {
        asset_id: AssetId,
        author: String,
        body: String,
    },
    InspectorEditNote {
        asset_id: AssetId,
        note_id: NoteId,
        new_body: String,
    },
    InspectorBatchSetCustomField {
        key: String,
        raw_value: String,
    },
    InspectorDefineCustomField(CustomFieldDef),
    // Quick Ops (Resize, Crop, Convert)
    OpenQuickOp {
        asset_id: AssetId,
        kind: crate::ops_ui::QuickOpKind,
    },
    CloseQuickOp,
    ExecuteResizeOp {
        asset_id: AssetId,
        request: ResizeRequest,
    },
    ExecuteCropOp {
        asset_id: AssetId,
        request: CropRequest,
    },
    ExecuteConvertOp {
        asset_id: AssetId,
        request: ConvertRequest,
    },
    // Live watcher, conflicts, DB rebuild, drag-drop/dialog import
    SetConflictPolicy(SyncConflictPolicy),
    OpenConflictModal,
    CloseConflictModal,
    ApplySidecarConflict(usize),
    RejectSidecarConflict(usize),
    RebuildDatabaseFromSidecars,
    StartBackgroundImport(PathBuf),
    // External editor & PhotoCraft integration
    EditExternally(AssetId),
    CloseMissingEditorDialog,
    DownloadPhotoCraft,
    SaveEditorSettings(EditorSettings),
    // Notifications & shutdown
    PushToast {
        message: String,
        level: ToastLevel,
    },
    SetErrorBanner(String),
    DismissErrorBanner,
    RequestCleanQuit,
}

/// Non-blocking background folder import state driving the GUI progress bar.
pub struct ImportJobState {
    pub folder: PathBuf,
    pub fraction: f32,
    pub status_text: String,
    pub rx: Receiver<ImportJobMessage>,
}

pub enum ImportJobMessage {
    Progress { fraction: f32, text: String },
    Finished(Result<ImportReport, String>),
}

/// Pure-data state for the ThumbLib desktop studio shell.
pub struct StudioState {
    pub preferences: UiPreferences,
    pub conflict_policy: SyncConflictPolicy,
    pub editor_settings: EditorSettings,
    pub editor_path_draft: String,
    pub editor_args_draft: String,
    pub missing_editor_dialog_for: Option<PathBuf>,
    pub photocraft_release_endpoint: String,
    pub photocraft_install_dir: PathBuf,
    pub search_query: String,
    pub folder_filter_text: String,
    pub active_root_filter: Option<RootId>,
    pub active_folder_filter: Option<String>,
    pub tag_match_mode: TagMatchMode,
    pub included_states: BTreeSet<String>,
    pub included_collections: BTreeSet<String>,
    pub included_tags: BTreeSet<String>,
    pub excluded_states: BTreeSet<String>,
    pub excluded_collections: BTreeSet<String>,
    pub excluded_tags: BTreeSet<String>,
    pub quick_stacks_only: bool,
    pub quick_has_agent_notes: bool,
    pub quick_unassigned_or_inbox: bool,
    pub quick_over_max_bytes: bool,
    pub total_assets: usize,
    pub roots: Vec<RootRecord>,
    pub folder_tree: Vec<FolderTreeNode>,
    pub taxonomy_counts: Vec<TaxonomyCount>,
    pub assets: Vec<AssetQueryHit>,
    pub selected_ids: BTreeSet<AssetId>,
    pub selection_anchor: Option<AssetId>,
    pub selection_focus: Option<AssetId>,
    pub last_grid_columns: usize,
    pub virtualization_enabled: bool,
    pub programmatic_scroll_y: Option<f32>,
    pub lightbox: Option<LightboxState>,
    pub quick_op_modal: Option<crate::ops_ui::QuickOpModal>,
    pub watcher: Option<LibraryWatcher>,
    pub write_suppressor: WriteSuppressor,
    pub shadow_scheduler: DirtyShadowScheduler,
    pub pending_conflicts: Vec<PendingSidecarConflict>,
    pub conflict_modal_open: bool,
    pub import_job: Option<ImportJobState>,
    pub watcher_events_processed: usize,
    pub daemon_events_received: usize,
    pub daemon_status_banner: Option<String>,
    pub daemon_conflicts_notified: usize,
    pub inspector_snapshot: InspectorSnapshot,
    pub inspector_drafts: InspectorDrafts,
    pub preferences_open: bool,
    /// Action currently awaiting a chord capture in Preferences → Keybindings.
    pub keybind_capture: Option<StudioAction>,
    /// Last conflict message from a refused keybinding assignment (Gate 1 known-bad control).
    pub keybind_conflict: Option<KeybindConflict>,
    pub sync_status: SyncStatus,
    pub error_banner: Option<String>,
    pub toasts: Vec<ToastItem>,
    next_toast_id: u64,
    pub keymap: StudioKeymap,
    pub folder_picker: FolderPicker,
    pub clipboard: Box<dyn ClipboardPort>,
    pub previews: PreviewCache,
    pub last_copied_text: Option<String>,
    pub close_guard: Option<CloseGuard<CloseTarget>>,
    pub quit_completed: bool,
    pub should_close_viewport: bool,
}

impl StudioState {
    /// Construct initial studio state from an opened [`EngineBridge`].
    pub fn from_bridge(
        bridge: &EngineBridge,
        platform: Platform,
        initial_folder: Option<String>,
    ) -> Self {
        let preferences = bridge.config().ui.clone();
        let conflict_policy = bridge.config().conflict_policy;
        let editor_settings = bridge.config().editor.clone();
        let editor_path_draft = editor_settings
            .custom_editor_path
            .as_ref()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        let editor_args_draft = editor_settings.custom_editor_args.join(" ");
        let photocraft_install_dir = bridge.paths().config_dir.join("bin");
        let root_paths: Vec<PathBuf> = bridge
            .db()
            .list_roots()
            .unwrap_or_default()
            .into_iter()
            .map(|r| r.abs_path)
            .collect();
        let watcher = if bridge.mode() == crate::bridge::EngineMode::Standalone {
            LibraryWatcher::start(&root_paths, DEFAULT_DEBOUNCE).ok()
        } else {
            None
        };
        let shadow_scheduler = DirtyShadowScheduler::from_config(bridge.config());
        let mut state = Self {
            preferences,
            conflict_policy,
            editor_settings,
            editor_path_draft,
            editor_args_draft,
            missing_editor_dialog_for: None,
            photocraft_release_endpoint: PHOTOCRAFT_LATEST_RELEASE_API.to_owned(),
            photocraft_install_dir,
            search_query: String::new(),
            folder_filter_text: String::new(),
            active_root_filter: None,
            active_folder_filter: initial_folder,
            tag_match_mode: TagMatchMode::All,
            included_states: BTreeSet::new(),
            included_collections: BTreeSet::new(),
            included_tags: BTreeSet::new(),
            excluded_states: BTreeSet::new(),
            excluded_collections: BTreeSet::new(),
            excluded_tags: BTreeSet::new(),
            quick_stacks_only: false,
            quick_has_agent_notes: false,
            quick_unassigned_or_inbox: false,
            quick_over_max_bytes: false,
            total_assets: 0,
            roots: Vec::new(),
            folder_tree: Vec::new(),
            taxonomy_counts: Vec::new(),
            assets: Vec::new(),
            selected_ids: BTreeSet::new(),
            selection_anchor: None,
            selection_focus: None,
            last_grid_columns: 1,
            virtualization_enabled: true,
            programmatic_scroll_y: None,
            lightbox: None,
            quick_op_modal: None,
            watcher,
            write_suppressor: WriteSuppressor::default(),
            shadow_scheduler,
            pending_conflicts: Vec::new(),
            conflict_modal_open: false,
            import_job: None,
            watcher_events_processed: 0,
            daemon_events_received: 0,
            daemon_status_banner: None,
            daemon_conflicts_notified: 0,
            inspector_snapshot: InspectorSnapshot::default(),
            inspector_drafts: InspectorDrafts::default(),
            preferences_open: false,
            keybind_capture: None,
            keybind_conflict: None,
            sync_status: if bridge.is_dirty() {
                SyncStatus::Dirty
            } else {
                SyncStatus::Synced
            },
            error_banner: None,
            toasts: Vec::new(),
            next_toast_id: 1,
            keymap: StudioKeymap::with_overrides(platform, &bridge.config().keybindings),
            folder_picker: FolderPicker::new(),
            clipboard: Box::new(SystemClipboard::new()),
            previews: PreviewCache::with_disk_cache(
                crate::preview::DEFAULT_TEXTURE_LRU_CAPACITY,
                std::sync::Arc::new(tl_core::preview::DiskPreviewCache::new(
                    bridge.paths().preview_cache.clone(),
                    bridge.config().cache.quota_bytes,
                )),
            ),
            last_copied_text: None,
            close_guard: None,
            quit_completed: false,
            should_close_viewport: false,
        };
        if let Err(err) = state.reload_from_bridge(bridge) {
            state.set_error(format!("Failed to load library snapshot: {err}"));
        }
        state
    }

    /// Poll the live `notify` watcher, non-blocking background import worker, and
    /// 30-minute dirty shadow backup scheduler. Returns the number of watcher batches applied.
    pub fn poll_background_events(&mut self, bridge: &mut EngineBridge) -> usize {
        let mut batches_applied = 0_usize;

        // 1. Drain debounced live filesystem watcher batches.
        let mut pending_batches = Vec::new();
        if let Some(watcher) = &self.watcher {
            while let Some(batch) = watcher.try_recv() {
                pending_batches.push(batch);
            }
        }
        let disk_cache = self.previews.disk_cache().cloned();
        let mut needs_reload = false;
        for batch in pending_batches {
            match bridge.reconcile_watch_batch(
                &batch,
                &mut self.write_suppressor,
                disk_cache.as_deref(),
            ) {
                Ok(report) => {
                    self.watcher_events_processed = self
                        .watcher_events_processed
                        .saturating_add(report.processed_paths);
                    for path in &report.invalidated_paths {
                        self.previews.invalidate_path(path);
                    }
                    if report.assets_updated > 0
                        || report.assets_imported > 0
                        || report.renditions_removed > 0
                    {
                        needs_reload = true;
                        batches_applied += 1;
                    }
                    for conflict in report.pending_conflicts {
                        let duplicate = self.pending_conflicts.iter().any(|existing| {
                            existing.conflict.sidecar_abs_path == conflict.conflict.sidecar_abs_path
                                && existing.sidecar_blake3 == conflict.sidecar_blake3
                        });
                        if !duplicate {
                            self.pending_conflicts.push(conflict);
                        }
                    }
                }
                Err(err) => {
                    self.set_error(format!("Live watcher reconciliation error: {err}"));
                }
            }
        }
        if needs_reload {
            self.sync_status = SyncStatus::Dirty;
            let _ = self.reload_from_bridge(bridge);
        }

        // 1b. Drain live daemon `/v1/events` SSE notifications when attached to `tl-daemon`.
        let sse_notes = bridge.poll_daemon_sse();
        let mut sse_needs_reload = false;
        for note in sse_notes {
            match note {
                tl_daemon::SseNotification::Connected { .. } => {
                    let was_disconnected = self.daemon_status_banner.take().is_some();
                    sse_needs_reload = true;
                    if was_disconnected {
                        self.push_toast("Reconnected to ThumbLib daemon", ToastLevel::Info);
                    }
                }
                tl_daemon::SseNotification::Disconnected { reason } => {
                    self.daemon_status_banner = Some(format!(
                        "Daemon disconnected ({reason}) — waiting to reconnect…"
                    ));
                }
                tl_daemon::SseNotification::Event(ev) => {
                    self.daemon_events_received = self.daemon_events_received.saturating_add(1);
                    if let Some(p) = &ev.path {
                        self.previews.invalidate_path(std::path::Path::new(p));
                    }
                    if ev.kind == tl_daemon::DaemonEventKind::ConflictDetected {
                        self.daemon_conflicts_notified =
                            self.daemon_conflicts_notified.saturating_add(1);
                        self.push_toast(
                            "External sidecar conflict detected via daemon",
                            ToastLevel::Info,
                        );
                    }
                    sse_needs_reload = true;
                    batches_applied += 1;
                }
            }
        }
        if sse_needs_reload {
            let _ = self.reload_from_bridge(bridge);
        }

        // 2. Drain non-blocking background folder import progress.
        let mut finished_result: Option<Result<ImportReport, String>> = None;
        if let Some(job) = self.import_job.as_mut() {
            while let Ok(msg) = job.rx.try_recv() {
                match msg {
                    ImportJobMessage::Progress { fraction, text } => {
                        job.fraction = fraction.clamp(0.0, 1.0);
                        job.status_text = text;
                    }
                    ImportJobMessage::Finished(res) => {
                        finished_result = Some(res);
                        break;
                    }
                }
            }
        }
        if let Some(res) = finished_result {
            let imported_folder = self.import_job.take().map(|j| j.folder);
            match res {
                Ok(report) => {
                    if let (Some(folder), Some(watcher)) = (imported_folder, self.watcher.as_mut())
                    {
                        let _ = watcher.watch_root(&folder);
                    }
                    bridge.mark_dirty();
                    self.sync_status = SyncStatus::Dirty;
                    let _ = self.reload_from_bridge(bridge);
                    self.push_toast(
                        format!(
                            "Imported {} asset(s) ({} rendition(s))",
                            report.assets_created, report.renditions_indexed
                        ),
                        ToastLevel::Success,
                    );
                }
                Err(err) => {
                    self.set_error(format!("Background import failed: {err}"));
                }
            }
        }

        // 3. Tick the periodic dirty rolling shadow backup scheduler.
        match bridge.tick_shadow_scheduler(&mut self.shadow_scheduler, Instant::now()) {
            Ok(Some(_report)) => {
                self.sync_status = SyncStatus::Synced;
            }
            Ok(None) => {}
            Err(err) => {
                self.set_error(format!("Scheduled shadow backup failed: {err}"));
            }
        }

        batches_applied
    }

    /// Replace the clipboard backend (e.g. inject `MemoryClipboard` in headless tests).
    pub fn with_clipboard(mut self, clipboard: Box<dyn ClipboardPort>) -> Self {
        self.clipboard = clipboard;
        self
    }

    pub fn has_active_filters(&self) -> bool {
        !self.search_query.trim().is_empty()
            || !self.folder_filter_text.trim().is_empty()
            || self.active_root_filter.is_some()
            || self.active_folder_filter.is_some()
            || !self.included_states.is_empty()
            || !self.included_collections.is_empty()
            || !self.included_tags.is_empty()
            || !self.excluded_states.is_empty()
            || !self.excluded_collections.is_empty()
            || !self.excluded_tags.is_empty()
            || self.quick_stacks_only
            || self.quick_has_agent_notes
            || self.quick_unassigned_or_inbox
            || self.quick_over_max_bytes
    }

    pub fn is_tag_included(&self, namespace: TagNamespace, name: &str) -> bool {
        match namespace {
            TagNamespace::State => self.included_states.contains(name),
            TagNamespace::Collection => self.included_collections.contains(name),
            TagNamespace::User => self.included_tags.contains(name),
        }
    }

    pub fn is_tag_excluded(&self, namespace: TagNamespace, name: &str) -> bool {
        match namespace {
            TagNamespace::State => self.excluded_states.contains(name),
            TagNamespace::Collection => self.excluded_collections.contains(name),
            TagNamespace::User => self.excluded_tags.contains(name),
        }
    }

    /// Build the active [`AssetQuery`] from current shell, folder, taxonomy, and quick filter state.
    pub fn current_query(&self) -> AssetQuery {
        let text = self.search_query.trim();
        AssetQuery {
            root_id: self.active_root_filter,
            folder: self.active_folder_filter.clone(),
            include_subfolders: self.preferences.include_subfolders,
            tag_match_mode: self.tag_match_mode,
            collections: self.included_collections.iter().cloned().collect(),
            states: self.included_states.iter().cloned().collect(),
            tags: self.included_tags.iter().cloned().collect(),
            excluded_collections: self.excluded_collections.iter().cloned().collect(),
            excluded_states: self.excluded_states.iter().cloned().collect(),
            excluded_tags: self.excluded_tags.iter().cloned().collect(),
            fields: Vec::new(),
            text: (!text.is_empty()).then(|| text.to_owned()),
            stacks_only: self.quick_stacks_only,
            has_agent_notes: self.quick_has_agent_notes,
            unassigned_or_inbox: self.quick_unassigned_or_inbox,
            over_max_bytes: self
                .quick_over_max_bytes
                .then_some(self.preferences.youtube_max_bytes),
            limit: 10_000,
            offset: 0,
        }
    }

    /// Refresh snapshot data from [`EngineBridge`].
    pub fn reload_from_bridge(&mut self, bridge: &EngineBridge) -> Result<(), String> {
        let query = self.current_query();
        let snapshot: StudioSnapshot = bridge
            .load_snapshot(&query, self.preferences.sort_order)
            .map_err(|e| e.to_string())?;
        self.total_assets = snapshot.total_assets;
        self.folder_tree = build_folder_tree(&snapshot.roots, &snapshot.folder_counts);
        self.roots = snapshot.roots;
        self.taxonomy_counts = snapshot.taxonomy_counts;
        self.assets = snapshot.assets;
        // Retain only selections still present in the visible result set.
        let visible: BTreeSet<AssetId> = self.assets.iter().map(|a| a.asset_id).collect();
        self.selected_ids.retain(|id| visible.contains(id));
        self.sync_status = if bridge.is_dirty() {
            SyncStatus::Dirty
        } else {
            SyncStatus::Synced
        };
        self.refresh_inspector(bridge);
        Ok(())
    }

    /// Recompute [`InspectorSnapshot`] for the current selection and sync draft inputs.
    pub fn refresh_inspector(&mut self, bridge: &EngineBridge) {
        let ordered_ids: Vec<AssetId> = self
            .assets
            .iter()
            .filter(|a| self.selected_ids.contains(&a.asset_id))
            .map(|a| a.asset_id)
            .collect();
        match build_inspector_snapshot(bridge, &ordered_ids) {
            Ok(snap) => {
                self.inspector_drafts.sync_from_snapshot(&snap);
                self.inspector_snapshot = snap;
            }
            Err(err) => {
                self.set_error(format!("Failed to load inspector metadata: {err}"));
            }
        }
    }

    pub fn push_toast(&mut self, message: impl Into<String>, level: ToastLevel) {
        self.push_toast_at(message, level, Instant::now(), DEFAULT_TOAST_TTL);
    }

    pub fn push_toast_at(
        &mut self,
        message: impl Into<String>,
        level: ToastLevel,
        now: Instant,
        ttl: Duration,
    ) {
        let id = self.next_toast_id;
        self.next_toast_id = self.next_toast_id.saturating_add(1);
        self.toasts.push(ToastItem {
            id,
            message: message.into(),
            level,
            created_at: now,
            ttl,
        });
        while self.toasts.len() > MAX_VISIBLE_TOASTS {
            self.toasts.remove(0);
        }
    }

    pub fn prune_expired_toasts(&mut self, now: Instant) {
        self.toasts
            .retain(|toast| now.saturating_duration_since(toast.created_at) < toast.ttl);
    }

    pub fn set_error(&mut self, message: impl Into<String>) {
        let msg = message.into();
        self.sync_status = SyncStatus::Error(msg.clone());
        self.error_banner = Some(msg);
    }

    pub fn dismiss_error(&mut self) {
        self.error_banner = None;
        if matches!(self.sync_status, SyncStatus::Error(_)) {
            self.sync_status = SyncStatus::Synced;
        }
    }

    /// Map a [`StudioAction`] from `craft-keymap` into a [`StudioCommand`].
    pub fn command_for_action(&self, action: StudioAction) -> Option<StudioCommand> {
        match action {
            StudioAction::ToggleInspector => Some(StudioCommand::ToggleInspector),
            StudioAction::SelectAll => Some(StudioCommand::SelectAllVisible),
            StudioAction::Escape => {
                if self.lightbox.is_some() {
                    Some(StudioCommand::CloseLightbox)
                } else if self.preferences_open {
                    Some(StudioCommand::TogglePreferences)
                } else if !self.selected_ids.is_empty() {
                    Some(StudioCommand::ClearSelection)
                } else {
                    None
                }
            }
            StudioAction::OpenLightbox => {
                if self.lightbox.is_some() {
                    None
                } else {
                    self.selection_focus
                        .or_else(|| self.selected_ids.iter().next().copied())
                        .map(StudioCommand::OpenLightbox)
                }
            }
            StudioAction::CopySelectedPaths => Some(StudioCommand::CopySelectedPaths),
            StudioAction::ToggleYoutubeOverlay => {
                if self.lightbox.is_some() {
                    Some(StudioCommand::ToggleYoutubeOverlay)
                } else {
                    None
                }
            }
            StudioAction::FitToScreen
            | StudioAction::ActualPixels
            | StudioAction::NextStackVariant
            | StudioAction::PrevStackVariant => None,
        }
    }

    /// Apply a single [`StudioCommand`] against [`EngineBridge`], persisting preferences or
    /// running shutdown flush as required.
    pub fn apply_command(&mut self, cmd: StudioCommand, bridge: &mut EngineBridge) {
        match cmd {
            StudioCommand::ReloadLibrary => {
                if let Err(err) = self.reload_from_bridge(bridge) {
                    self.set_error(format!("Reload failed: {err}"));
                }
            }
            StudioCommand::SetSearchQuery(query) => {
                self.search_query = query;
                if let Err(err) = self.reload_from_bridge(bridge) {
                    self.set_error(format!("Search query failed: {err}"));
                }
            }
            StudioCommand::SubmitSearch => {
                if let Err(err) = self.reload_from_bridge(bridge) {
                    self.set_error(format!("Search query failed: {err}"));
                }
            }
            StudioCommand::SetSortOrder(order) => {
                if self.preferences.sort_order != order {
                    self.preferences.sort_order = order;
                    self.persist_preferences(bridge);
                    if let Err(err) = self.reload_from_bridge(bridge) {
                        self.set_error(format!("Sort reload failed: {err}"));
                    }
                }
            }
            StudioCommand::SetTileSize(size) => {
                let clamped = size.clamp(MIN_GALLERY_TILE_SIZE, MAX_GALLERY_TILE_SIZE);
                if self.preferences.gallery_tile_size != Some(clamped) {
                    self.preferences.gallery_tile_size = Some(clamped);
                    self.persist_preferences(bridge);
                }
            }
            StudioCommand::ToggleSidebar => {
                self.preferences.sidebar_open = !self.preferences.sidebar_open;
                self.persist_preferences(bridge);
            }
            StudioCommand::SetSidebarWidth(width) => {
                let clamped = width.clamp(180, 520);
                if self.preferences.sidebar_width != clamped {
                    self.preferences.sidebar_width = clamped;
                    self.persist_preferences(bridge);
                }
            }
            StudioCommand::ToggleInspector => {
                self.preferences.inspector_open = !self.preferences.inspector_open;
                self.persist_preferences(bridge);
            }
            StudioCommand::SetInspectorWidth(width) => {
                let clamped = width.clamp(220, 560);
                if self.preferences.inspector_width != clamped {
                    self.preferences.inspector_width = clamped;
                    self.persist_preferences(bridge);
                }
            }
            StudioCommand::TogglePreferences => {
                self.preferences_open = !self.preferences_open;
            }
            StudioCommand::SetTheme(theme) => {
                if self.preferences.theme != theme {
                    self.preferences.theme = theme;
                    self.persist_preferences(bridge);
                }
            }
            StudioCommand::SetCopyPathModifier(modifier) => {
                if self.preferences.copy_path_modifier != modifier {
                    self.preferences.copy_path_modifier = modifier;
                    self.persist_preferences(bridge);
                }
            }
            StudioCommand::SetShellQuoteCopiedPaths(quote) => {
                if self.preferences.shell_quote_copied_paths != quote {
                    self.preferences.shell_quote_copied_paths = quote;
                    self.persist_preferences(bridge);
                }
            }
            StudioCommand::SetCardOverlays {
                stack_badge,
                state_pill,
                rendition_pill,
                size_warning,
            } => {
                self.preferences.show_stack_badge = stack_badge;
                self.preferences.show_state_pill = state_pill;
                self.preferences.show_rendition_pill = rendition_pill;
                self.preferences.show_size_warning = size_warning;
                self.persist_preferences(bridge);
            }
            StudioCommand::SetYoutubeMaxBytes(bytes) => {
                let clamped = bytes.clamp(100_000, 100_000_000);
                if self.preferences.youtube_max_bytes != clamped {
                    self.preferences.youtube_max_bytes = clamped;
                    self.persist_preferences(bridge);
                    if self.quick_over_max_bytes
                        && let Err(err) = self.reload_from_bridge(bridge)
                    {
                        self.set_error(format!("Filter reload failed: {err}"));
                    }
                }
            }
            StudioCommand::SetFolderFilterText(text) => {
                self.folder_filter_text = text;
            }
            StudioCommand::SetIncludeSubfolders(include) => {
                if self.preferences.include_subfolders != include {
                    self.preferences.include_subfolders = include;
                    self.persist_preferences(bridge);
                    if let Err(err) = self.reload_from_bridge(bridge) {
                        self.set_error(format!("Folder scope reload failed: {err}"));
                    }
                }
            }
            StudioCommand::SelectFolderScope {
                root_id,
                folder_rel,
            } => {
                self.active_root_filter = root_id;
                self.active_folder_filter = folder_rel;
                if let Err(err) = self.reload_from_bridge(bridge) {
                    self.set_error(format!("Folder filter failed: {err}"));
                }
            }
            StudioCommand::RequestAddLibraryRoot => {
                self.folder_picker.request_library_root(None);
            }
            StudioCommand::AddLibraryRoot(path) => match bridge.add_and_import_root(&path) {
                Ok(report) => {
                    if let Some(watcher) = self.watcher.as_mut() {
                        let _ = watcher.watch_root(&path);
                    }
                    self.push_toast(
                        format!(
                            "Added root {} ({} assets indexed)",
                            path.display(),
                            report.assets_created + report.existing_sidecars_ingested
                        ),
                        ToastLevel::Success,
                    );
                    if let Err(err) = self.reload_from_bridge(bridge) {
                        self.set_error(format!("Reload after root add failed: {err}"));
                    }
                }
                Err(err) => self.set_error(format!("Failed to add library root: {err}")),
            },
            StudioCommand::ImportFolder(path) => match bridge.import_folder(&path) {
                Ok(report) => {
                    self.push_toast(
                        format!(
                            "Rescanned {} ({} new, {} sidecars)",
                            path.display(),
                            report.assets_created,
                            report.existing_sidecars_ingested
                        ),
                        ToastLevel::Success,
                    );
                    if let Err(err) = self.reload_from_bridge(bridge) {
                        self.set_error(format!("Reload after import failed: {err}"));
                    }
                }
                Err(err) => self.set_error(format!("Folder import failed: {err}")),
            },
            StudioCommand::RemoveLibraryRoot(abs_path) => match bridge.remove_root(&abs_path) {
                Ok(true) => {
                    // Clear active folder filter if it belonged to the removed root.
                    self.active_root_filter = None;
                    self.active_folder_filter = None;
                    self.push_toast(
                        format!("Removed root {} (files untouched)", abs_path.display()),
                        ToastLevel::Info,
                    );
                    if let Err(err) = self.reload_from_bridge(bridge) {
                        self.set_error(format!("Reload after root removal failed: {err}"));
                    }
                }
                Ok(false) => {
                    self.push_toast("Root was already removed.", ToastLevel::Warning);
                }
                Err(err) => self.set_error(format!("Failed to remove root: {err}")),
            },
            StudioCommand::RevealPath(path) => {
                if let Err(err) = reveal_in_file_manager(&path) {
                    self.set_error(format!("Could not reveal {}: {err}", path.display()));
                }
            }
            StudioCommand::CopyFolderPath(path) => {
                self.copy_paths_to_clipboard(&[path]);
            }
            StudioCommand::SetTagMatchMode(mode) => {
                if self.tag_match_mode != mode {
                    self.tag_match_mode = mode;
                    if let Err(err) = self.reload_from_bridge(bridge) {
                        self.set_error(format!("Taxonomy filter failed: {err}"));
                    }
                }
            }
            StudioCommand::ToggleIncludeTag { namespace, name } => {
                let (inc, exc) = self.tag_sets_mut(namespace);
                if !inc.remove(&name) {
                    exc.remove(&name);
                    inc.insert(name);
                }
                if let Err(err) = self.reload_from_bridge(bridge) {
                    self.set_error(format!("Taxonomy filter failed: {err}"));
                }
            }
            StudioCommand::ToggleExcludeTag { namespace, name } => {
                let (inc, exc) = self.tag_sets_mut(namespace);
                if !exc.remove(&name) {
                    inc.remove(&name);
                    exc.insert(name);
                }
                if let Err(err) = self.reload_from_bridge(bridge) {
                    self.set_error(format!("Taxonomy filter failed: {err}"));
                }
            }
            StudioCommand::SetQuickStacksOnly(enabled) => {
                self.quick_stacks_only = enabled;
                if let Err(err) = self.reload_from_bridge(bridge) {
                    self.set_error(format!("Quick filter failed: {err}"));
                }
            }
            StudioCommand::SetQuickHasAgentNotes(enabled) => {
                self.quick_has_agent_notes = enabled;
                if let Err(err) = self.reload_from_bridge(bridge) {
                    self.set_error(format!("Quick filter failed: {err}"));
                }
            }
            StudioCommand::SetQuickUnassignedOrInbox(enabled) => {
                self.quick_unassigned_or_inbox = enabled;
                if let Err(err) = self.reload_from_bridge(bridge) {
                    self.set_error(format!("Quick filter failed: {err}"));
                }
            }
            StudioCommand::SetQuickOverMaxBytes(enabled) => {
                self.quick_over_max_bytes = enabled;
                if let Err(err) = self.reload_from_bridge(bridge) {
                    self.set_error(format!("Quick filter failed: {err}"));
                }
            }
            StudioCommand::ClearAllFilters => {
                self.search_query.clear();
                self.folder_filter_text.clear();
                self.active_root_filter = None;
                self.active_folder_filter = None;
                self.included_states.clear();
                self.included_collections.clear();
                self.included_tags.clear();
                self.excluded_states.clear();
                self.excluded_collections.clear();
                self.excluded_tags.clear();
                self.quick_stacks_only = false;
                self.quick_has_agent_notes = false;
                self.quick_unassigned_or_inbox = false;
                self.quick_over_max_bytes = false;
                if let Err(err) = self.reload_from_bridge(bridge) {
                    self.set_error(format!("Clear filters failed: {err}"));
                }
            }
            StudioCommand::SelectSingleAsset(asset_id) => {
                self.selected_ids.clear();
                self.selected_ids.insert(asset_id);
                self.selection_anchor = Some(asset_id);
                self.selection_focus = Some(asset_id);
                self.refresh_inspector(bridge);
            }
            StudioCommand::ToggleSelectAsset(asset_id) => {
                if !self.selected_ids.remove(&asset_id) {
                    self.selected_ids.insert(asset_id);
                }
                self.selection_anchor = Some(asset_id);
                self.selection_focus = Some(asset_id);
                self.refresh_inspector(bridge);
            }
            StudioCommand::SelectRangeTo(target_idx) => {
                if let Some(target_hit) = self.assets.get(target_idx) {
                    let anchor_idx = self
                        .selection_anchor
                        .and_then(|aid| self.assets.iter().position(|a| a.asset_id == aid))
                        .unwrap_or(target_idx);
                    let (lo, hi) = if anchor_idx <= target_idx {
                        (anchor_idx, target_idx)
                    } else {
                        (target_idx, anchor_idx)
                    };
                    self.selected_ids.clear();
                    for hit in &self.assets[lo..=hi] {
                        self.selected_ids.insert(hit.asset_id);
                    }
                    self.selection_focus = Some(target_hit.asset_id);
                    if self.selection_anchor.is_none() {
                        self.selection_anchor = Some(target_hit.asset_id);
                    }
                    self.refresh_inspector(bridge);
                }
            }
            StudioCommand::MoveSelectionBy { delta, extend } => {
                if self.assets.is_empty() {
                    return;
                }
                let current_idx = self
                    .selection_focus
                    .and_then(|fid| self.assets.iter().position(|a| a.asset_id == fid))
                    .unwrap_or(0);
                let next_idx = (current_idx as isize + delta)
                    .clamp(0, (self.assets.len() - 1) as isize)
                    as usize;
                if extend {
                    if self.selection_anchor.is_none() {
                        self.selection_anchor = Some(self.assets[current_idx].asset_id);
                    }
                    let anchor_idx = self
                        .selection_anchor
                        .and_then(|aid| self.assets.iter().position(|a| a.asset_id == aid))
                        .unwrap_or(current_idx);
                    let (lo, hi) = if anchor_idx <= next_idx {
                        (anchor_idx, next_idx)
                    } else {
                        (next_idx, anchor_idx)
                    };
                    self.selected_ids.clear();
                    for hit in &self.assets[lo..=hi] {
                        self.selected_ids.insert(hit.asset_id);
                    }
                    self.selection_focus = Some(self.assets[next_idx].asset_id);
                } else {
                    let next_id = self.assets[next_idx].asset_id;
                    self.selected_ids.clear();
                    self.selected_ids.insert(next_id);
                    self.selection_anchor = Some(next_id);
                    self.selection_focus = Some(next_id);
                }
                self.refresh_inspector(bridge);
            }
            StudioCommand::SelectAllVisible => {
                self.selected_ids = self.assets.iter().map(|a| a.asset_id).collect();
                if self.selection_anchor.is_none() {
                    self.selection_anchor = self.assets.first().map(|a| a.asset_id);
                }
                self.selection_focus = self.assets.last().map(|a| a.asset_id);
                self.refresh_inspector(bridge);
            }
            StudioCommand::ClearSelection => {
                self.selected_ids.clear();
                self.selection_anchor = None;
                self.selection_focus = None;
                self.refresh_inspector(bridge);
            }
            StudioCommand::CopyAssetPathsFromClick(clicked_id) => {
                let paths: Vec<PathBuf> = if self.selected_ids.len() > 1
                    && self.selected_ids.contains(&clicked_id)
                {
                    resolve_selected_primary_paths(self)
                } else if let Some(hit) = self.assets.iter().find(|a| a.asset_id == clicked_id) {
                    vec![hit.primary_path.clone()]
                } else {
                    Vec::new()
                };
                if !paths.is_empty() {
                    self.copy_paths_to_clipboard(&paths);
                }
            }
            StudioCommand::CopySelectedPaths => {
                let paths = resolve_selected_primary_paths(self);
                if !paths.is_empty() {
                    self.copy_paths_to_clipboard(&paths);
                }
            }
            StudioCommand::CopySpecificPath(path) => {
                self.copy_paths_to_clipboard(&[path]);
            }
            StudioCommand::GroupSelectedIntoStack => {
                let ids: Vec<AssetId> = self
                    .assets
                    .iter()
                    .filter(|a| self.selected_ids.contains(&a.asset_id))
                    .map(|a| a.asset_id)
                    .collect();
                if ids.len() < 2 {
                    self.set_error("Select at least 2 assets to group into a stack.");
                } else {
                    match bridge.group_into_stack(&ids) {
                        Ok(stack) => {
                            self.push_toast(
                                format!(
                                    "Created stack \"{}\" ({} variants)",
                                    stack.title,
                                    stack.members.len()
                                ),
                                ToastLevel::Success,
                            );
                            if let Err(err) = self.reload_from_bridge(bridge) {
                                self.set_error(format!("Reload after stack create failed: {err}"));
                            }
                        }
                        Err(err) => self.set_error(format!("Failed to create stack: {err}")),
                    }
                }
            }
            StudioCommand::SetStackCover(asset_id) => {
                match bridge.set_asset_as_stack_cover(asset_id) {
                    Ok(stack) => {
                        self.push_toast(
                            format!("Updated stack cover for \"{}\"", stack.title),
                            ToastLevel::Success,
                        );
                        if let Err(err) = self.reload_from_bridge(bridge) {
                            self.set_error(format!("Reload after set-cover failed: {err}"));
                        }
                    }
                    Err(err) => self.set_error(format!("Failed to set stack cover: {err}")),
                }
            }
            StudioCommand::RemoveAssetFromStack(asset_id) => {
                match bridge.remove_asset_from_stack(asset_id) {
                    Ok(remaining) => {
                        let msg = if remaining.is_none() {
                            "Removed variant and dissolved single-member stack.".to_owned()
                        } else {
                            "Removed variant from stack and promoted sidecar.".to_owned()
                        };
                        self.push_toast(msg, ToastLevel::Success);
                        if let Err(err) = self.reload_from_bridge(bridge) {
                            self.set_error(format!("Reload after stack remove failed: {err}"));
                        }
                    }
                    Err(err) => self.set_error(format!("Failed to remove from stack: {err}")),
                }
            }
            StudioCommand::TrashAssets(asset_ids) => {
                if asset_ids.is_empty() {
                    return;
                }
                match bridge.trash_assets(&asset_ids) {
                    Ok(count) => {
                        self.selected_ids.clear();
                        self.push_toast(
                            format!("Moved {count} asset(s) to Trash"),
                            ToastLevel::Info,
                        );
                        if let Err(err) = self.reload_from_bridge(bridge) {
                            self.set_error(format!("Reload after trash failed: {err}"));
                        }
                    }
                    Err(err) => self.set_error(format!("Move to Trash failed: {err}")),
                }
            }
            StudioCommand::OpenLightbox(asset_id) => {
                self.lightbox = Some(LightboxState::open_for(asset_id, bridge));
            }
            StudioCommand::CloseLightbox => {
                self.lightbox = None;
            }
            StudioCommand::ToggleYoutubeOverlay => {
                if let Some(lb) = self.lightbox.as_mut() {
                    lb.toggle_youtube_overlay();
                }
            }
            StudioCommand::StartKeybindCapture(action) => {
                self.keybind_capture = Some(action);
                self.keybind_conflict = None;
            }
            StudioCommand::CancelKeybindCapture => {
                self.keybind_capture = None;
            }
            StudioCommand::AssignKeybinding { action, chord } => {
                match self.keymap.try_assign_chord(action, &chord) {
                    Ok(()) => {
                        self.keybind_conflict = None;
                        self.keybind_capture = None;
                        self.persist_keybindings(bridge);
                    }
                    Err(conflict) => {
                        self.keybind_conflict = Some(conflict);
                        // Keep capture armed so the user can try another chord.
                    }
                }
            }
            StudioCommand::ResetKeybindings => {
                self.keymap.reset_to_defaults();
                self.keybind_capture = None;
                self.keybind_conflict = None;
                self.persist_keybindings(bridge);
            }
            StudioCommand::LightboxStepGallery(delta) => {
                let Some(current_id) = self.lightbox.as_ref().map(|lb| lb.asset_id) else {
                    return;
                };
                if self.assets.is_empty() {
                    return;
                }
                let cur_idx = self
                    .assets
                    .iter()
                    .position(|a| a.asset_id == current_id)
                    .unwrap_or(0);
                let next_idx =
                    (cur_idx as isize + delta).rem_euclid(self.assets.len() as isize) as usize;
                let next_id = self.assets[next_idx].asset_id;
                if let Some(lb) = self.lightbox.as_mut() {
                    lb.switch_gallery_asset(next_id, bridge);
                }
                self.selected_ids.clear();
                self.selected_ids.insert(next_id);
                self.selection_anchor = Some(next_id);
                self.selection_focus = Some(next_id);
            }
            StudioCommand::LightboxStepStack(delta) => {
                if let Some(lb) = self.lightbox.as_mut()
                    && let Some(next_id) = lb.step_stack(delta)
                {
                    self.selected_ids.clear();
                    self.selected_ids.insert(next_id);
                    self.selection_focus = Some(next_id);
                    self.refresh_inspector(bridge);
                }
            }
            StudioCommand::InspectorSetPrimaryRendition { asset_id, filename } => {
                match bridge.set_primary_rendition_tx(asset_id, &filename) {
                    Ok(()) => {
                        self.push_toast(
                            format!("Set primary rendition: {filename}"),
                            ToastLevel::Success,
                        );
                        if let Err(err) = self.reload_from_bridge(bridge) {
                            self.set_error(format!("Reload failed: {err}"));
                        }
                    }
                    Err(err) => self.set_error(format!("Set primary rendition failed: {err}")),
                }
            }
            StudioCommand::InspectorBatchSetState(new_state) => {
                let ids: Vec<AssetId> = self.selected_ids.iter().copied().collect();
                if ids.is_empty() {
                    return;
                }
                match bridge.batch_set_state_tx(&ids, new_state.as_deref()) {
                    Ok(()) => {
                        if let Err(err) = self.reload_from_bridge(bridge) {
                            self.set_error(format!("Reload failed: {err}"));
                        }
                    }
                    Err(err) => self.set_error(format!("State update failed: {err}")),
                }
            }
            StudioCommand::InspectorBatchAddTag { namespace, name } => {
                let ids: Vec<AssetId> = self.selected_ids.iter().copied().collect();
                if ids.is_empty() {
                    return;
                }
                match bridge.batch_add_tag_tx(&ids, namespace, &name) {
                    Ok(()) => {
                        if let Err(err) = self.reload_from_bridge(bridge) {
                            self.set_error(format!("Reload failed: {err}"));
                        }
                    }
                    Err(err) => self.set_error(format!("Tag add failed: {err}")),
                }
            }
            StudioCommand::InspectorBatchRemoveTag { namespace, name } => {
                let ids: Vec<AssetId> = self.selected_ids.iter().copied().collect();
                if ids.is_empty() {
                    return;
                }
                match bridge.batch_remove_tag_tx(&ids, namespace, &name) {
                    Ok(()) => {
                        if let Err(err) = self.reload_from_bridge(bridge) {
                            self.set_error(format!("Reload failed: {err}"));
                        }
                    }
                    Err(err) => self.set_error(format!("Tag remove failed: {err}")),
                }
            }
            StudioCommand::InspectorSetVariantLabel { asset_id, label } => {
                match bridge.update_stack_member_label_tx(asset_id, &label) {
                    Ok(()) => {
                        if let Err(err) = self.reload_from_bridge(bridge) {
                            self.set_error(format!("Reload failed: {err}"));
                        }
                    }
                    Err(err) => self.set_error(format!("Variant label update failed: {err}")),
                }
            }
            StudioCommand::InspectorReorderStackMember { asset_id, delta } => {
                match bridge.reorder_stack_member_tx(asset_id, delta) {
                    Ok(()) => {
                        if let Err(err) = self.reload_from_bridge(bridge) {
                            self.set_error(format!("Reload failed: {err}"));
                        }
                    }
                    Err(err) => self.set_error(format!("Stack reorder failed: {err}")),
                }
            }
            StudioCommand::InspectorAddNote {
                asset_id,
                author,
                body,
            } => match bridge.add_note_tx(asset_id, &author, &body) {
                Ok(()) => {
                    self.push_toast("Added note", ToastLevel::Success);
                    if let Err(err) = self.reload_from_bridge(bridge) {
                        self.set_error(format!("Reload failed: {err}"));
                    }
                }
                Err(err) => self.set_error(format!("Add note failed: {err}")),
            },
            StudioCommand::InspectorEditNote {
                asset_id,
                note_id,
                new_body,
            } => match bridge.edit_note_tx(asset_id, note_id, &new_body) {
                Ok(()) => {
                    self.push_toast("Updated note", ToastLevel::Success);
                    if let Err(err) = self.reload_from_bridge(bridge) {
                        self.set_error(format!("Reload failed: {err}"));
                    }
                }
                Err(err) => self.set_error(format!("Edit note failed: {err}")),
            },
            StudioCommand::InspectorBatchSetCustomField { key, raw_value } => {
                let ids: Vec<AssetId> = self.selected_ids.iter().copied().collect();
                if ids.is_empty() {
                    return;
                }
                match bridge.batch_set_custom_field_tx(&ids, &key, &raw_value) {
                    Ok(()) => {
                        if let Err(err) = self.reload_from_bridge(bridge) {
                            self.set_error(format!("Reload failed: {err}"));
                        }
                    }
                    Err(err) => {
                        self.set_error(format!("Custom field update failed: {err}"));
                    }
                }
            }
            StudioCommand::InspectorDefineCustomField(def) => {
                match bridge.define_custom_field_schema(&def) {
                    Ok(()) => {
                        self.push_toast(
                            format!("Defined custom field \"{}\"", def.label),
                            ToastLevel::Success,
                        );
                        if let Err(err) = self.reload_from_bridge(bridge) {
                            self.set_error(format!("Reload failed: {err}"));
                        }
                    }
                    Err(err) => self.set_error(format!("Define custom field failed: {err}")),
                }
            }
            StudioCommand::OpenQuickOp { asset_id, kind } => {
                match bridge.db().get_asset_detail(asset_id, false, false) {
                    Ok(detail) => {
                        let primary = detail
                            .renditions
                            .iter()
                            .find(|r| r.is_primary)
                            .or_else(|| detail.renditions.first());
                        let (w, h) = primary
                            .and_then(|r| Some((r.width?.get(), r.height?.get())))
                            .or_else(|| {
                                tl_core::preview::decode_bounded_rgba(&detail.primary_path, None)
                                    .ok()
                                    .map(|d| (d.width, d.height))
                            })
                            .unwrap_or((1280, 720));
                        let label = detail.title.unwrap_or(detail.stem);
                        self.quick_op_modal = Some(crate::ops_ui::QuickOpModal::new(
                            asset_id, label, kind, w, h,
                        ));
                    }
                    Err(err) => {
                        self.set_error(format!("Failed to open Quick Ops: {err}"));
                    }
                }
            }
            StudioCommand::CloseQuickOp => {
                self.quick_op_modal = None;
            }
            StudioCommand::ExecuteResizeOp { asset_id, request } => {
                match bridge.run_resize_op(asset_id, &request) {
                    Ok(res) => {
                        self.previews.invalidate_path(&res.output_path);
                        self.quick_op_modal = None;
                        self.sync_status = SyncStatus::Dirty;
                        let _ = self.reload_from_bridge(bridge);
                        self.push_toast(
                            format!(
                                "Resized to {}×{} ({} bytes)",
                                res.width, res.height, res.output_bytes
                            ),
                            ToastLevel::Success,
                        );
                    }
                    Err(err) => {
                        self.set_error(format!("Resize failed: {err}"));
                    }
                }
            }
            StudioCommand::ExecuteCropOp { asset_id, request } => {
                match bridge.run_crop_op(asset_id, &request) {
                    Ok(res) => {
                        self.previews.invalidate_path(&res.output_path);
                        self.quick_op_modal = None;
                        self.sync_status = SyncStatus::Dirty;
                        let _ = self.reload_from_bridge(bridge);
                        self.push_toast(
                            format!(
                                "Cropped to {}×{} ({} bytes)",
                                res.width, res.height, res.output_bytes
                            ),
                            ToastLevel::Success,
                        );
                    }
                    Err(err) => {
                        self.set_error(format!("Crop failed: {err}"));
                    }
                }
            }
            StudioCommand::ExecuteConvertOp { asset_id, request } => {
                match bridge.run_convert_op(asset_id, &request) {
                    Ok(res) => {
                        self.previews.invalidate_path(&res.output_path);
                        self.quick_op_modal = None;
                        self.sync_status = SyncStatus::Dirty;
                        let _ = self.reload_from_bridge(bridge);
                        self.push_toast(
                            format!(
                                "Converted to {} ({} bytes)",
                                res.format.extension().to_ascii_uppercase(),
                                res.output_bytes
                            ),
                            ToastLevel::Success,
                        );
                    }
                    Err(err) => {
                        self.set_error(format!("Convert failed: {err}"));
                    }
                }
            }
            StudioCommand::SetConflictPolicy(policy) => {
                self.conflict_policy = policy;
                if let Err(err) = bridge.set_conflict_policy(policy) {
                    self.set_error(format!("Failed to save conflict policy: {err}"));
                } else {
                    self.push_toast("Saved sync conflict policy", ToastLevel::Info);
                }
            }
            StudioCommand::OpenConflictModal => {
                self.conflict_modal_open = true;
            }
            StudioCommand::CloseConflictModal => {
                self.conflict_modal_open = false;
            }
            StudioCommand::ApplySidecarConflict(idx) => {
                if idx < self.pending_conflicts.len() {
                    let pending = self.pending_conflicts.remove(idx);
                    match bridge.apply_sidecar_conflict(&pending, &mut self.write_suppressor) {
                        Ok(()) => {
                            self.sync_status = SyncStatus::Dirty;
                            let _ = self.reload_from_bridge(bridge);
                            self.push_toast(
                                "Applied sidecar changes to SQLite",
                                ToastLevel::Success,
                            );
                            if self.pending_conflicts.is_empty() {
                                self.conflict_modal_open = false;
                            }
                        }
                        Err(err) => {
                            self.pending_conflicts.insert(idx, pending);
                            self.set_error(format!("Failed to apply sidecar conflict: {err}"));
                        }
                    }
                }
            }
            StudioCommand::RejectSidecarConflict(idx) => {
                if idx < self.pending_conflicts.len() {
                    let pending = self.pending_conflicts.remove(idx);
                    reject_sidecar_conflict(&pending, &mut self.write_suppressor);
                    self.push_toast(
                        "Kept SQLite values (external sidecar revision suppressed)",
                        ToastLevel::Info,
                    );
                    if self.pending_conflicts.is_empty() {
                        self.conflict_modal_open = false;
                    }
                }
            }
            StudioCommand::RebuildDatabaseFromSidecars => {
                match bridge.rebuild_database_from_sidecars() {
                    Ok(report) => {
                        self.pending_conflicts.clear();
                        self.conflict_modal_open = false;
                        self.sync_status = SyncStatus::Dirty;
                        let _ = self.reload_from_bridge(bridge);
                        self.push_toast(
                            format!(
                                "Rebuilt database: {} asset(s), {} stack(s)",
                                report.assets_indexed, report.stack_sidecars
                            ),
                            ToastLevel::Success,
                        );
                    }
                    Err(err) => {
                        self.set_error(format!("Rebuild from sidecars failed: {err}"));
                    }
                }
            }
            StudioCommand::StartBackgroundImport(folder) => {
                let paths = bridge.paths().clone();
                let folder_clone = folder.clone();
                let (tx, rx) = mpsc::channel::<ImportJobMessage>();
                let _ = tx.send(ImportJobMessage::Progress {
                    fraction: 0.15,
                    text: format!("Importing {}...", folder.display()),
                });
                let spawn_res = std::thread::Builder::new()
                    .name("tl-gui-import".to_owned())
                    .spawn(move || {
                        let res = (|| -> Result<ImportReport, String> {
                            let mut bg_db = LibraryDb::open(&paths).map_err(|e| e.to_string())?;
                            let canon = std::fs::canonicalize(&folder_clone)
                                .unwrap_or_else(|_| folder_clone.clone());
                            let roots = bg_db.list_roots().map_err(|e| e.to_string())?;
                            let inside_root = roots.iter().any(|r| {
                                let rc = std::fs::canonicalize(&r.abs_path)
                                    .unwrap_or_else(|_| r.abs_path.clone());
                                canon.starts_with(&rc)
                            });
                            if !inside_root {
                                bg_db
                                    .add_root(Some(&paths), &canon, None)
                                    .map_err(|e| e.to_string())?;
                            }
                            let _ = tx.send(ImportJobMessage::Progress {
                                fraction: 0.5,
                                text: format!("Scanning & indexing {}...", canon.display()),
                            });
                            let report = import_folder(
                                &mut bg_db,
                                &paths,
                                &canon,
                                ImportOptions {
                                    parse_xmp: true,
                                    dry_run: false,
                                },
                            )
                            .map_err(|e| e.to_string())?;
                            let _ = tx.send(ImportJobMessage::Progress {
                                fraction: 0.95,
                                text: "Finalizing library snapshot...".to_owned(),
                            });
                            Ok(report)
                        })();
                        let _ = tx.send(ImportJobMessage::Finished(res));
                    });
                match spawn_res {
                    Ok(_) => {
                        self.import_job = Some(ImportJobState {
                            folder,
                            fraction: 0.15,
                            status_text: "Starting folder import...".to_owned(),
                            rx,
                        });
                    }
                    Err(err) => {
                        self.set_error(format!("Failed to start background import: {err}"));
                    }
                }
            }
            StudioCommand::EditExternally(asset_id) => {
                match bridge.db().get_asset_detail(asset_id, false, false) {
                    Ok(detail) => {
                        let target_path = detail.primary_path.clone();
                        match detect_editor(&self.editor_settings) {
                            Some(editor) => match launch_editor(&editor, &target_path) {
                                Ok(_child) => {
                                    self.push_toast(
                                        format!("Opened in {}", editor.executable.display()),
                                        ToastLevel::Info,
                                    );
                                }
                                Err(err) => {
                                    self.set_error(format!("Failed to launch editor: {err}"));
                                }
                            },
                            None => {
                                self.missing_editor_dialog_for = Some(target_path);
                            }
                        }
                    }
                    Err(err) => {
                        self.set_error(format!("Failed to resolve asset for external edit: {err}"));
                    }
                }
            }
            StudioCommand::CloseMissingEditorDialog => {
                self.missing_editor_dialog_for = None;
            }
            StudioCommand::DownloadPhotoCraft => {
                let endpoint = self.photocraft_release_endpoint.clone();
                let install_dir = self.photocraft_install_dir.clone();
                match bridge.download_photocraft(&endpoint, &install_dir) {
                    Ok(ReleaseDownloadOutcome::Installed {
                        path,
                        tag_name,
                        sha256,
                    }) => {
                        self.editor_settings = bridge.config().editor.clone();
                        self.missing_editor_dialog_for = None;
                        self.push_toast(
                            format!(
                                "Installed PhotoCraft {tag_name} at {} (SHA-256 {}…)",
                                path.display(),
                                &sha256[..12.min(sha256.len())]
                            ),
                            ToastLevel::Success,
                        );
                    }
                    Ok(ReleaseDownloadOutcome::NoMatchingPlatformAsset {
                        releases_url,
                        reason,
                        ..
                    }) => {
                        self.set_error(format!(
                            "{reason}. Visit {releases_url} or choose a custom editor."
                        ));
                    }
                    Err(err) => {
                        self.set_error(format!("PhotoCraft download failed: {err}"));
                    }
                }
            }
            StudioCommand::SaveEditorSettings(settings) => {
                self.editor_settings = settings.clone();
                self.editor_path_draft = settings
                    .custom_editor_path
                    .as_ref()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_default();
                self.editor_args_draft = settings.custom_editor_args.join(" ");
                if let Err(err) = bridge.save_editor_settings(settings) {
                    self.set_error(format!("Failed to save external editor settings: {err}"));
                } else {
                    self.push_toast("Saved external editor settings", ToastLevel::Success);
                }
            }
            StudioCommand::PushToast { message, level } => {
                self.push_toast(message, level);
            }
            StudioCommand::SetErrorBanner(msg) => {
                self.set_error(msg);
            }
            StudioCommand::DismissErrorBanner => {
                self.dismiss_error();
            }
            StudioCommand::RequestCleanQuit => {
                let _ = self.execute_clean_shutdown(bridge);
            }
        }
    }

    fn copy_paths_to_clipboard(&mut self, paths: &[PathBuf]) {
        if paths.is_empty() {
            return;
        }
        let text = format_copied_paths(paths, self.preferences.shell_quote_copied_paths);
        match self.clipboard.set_text(&text) {
            Ok(()) => {
                self.last_copied_text = Some(text.clone());
                let toast = if paths.len() == 1 {
                    format!("Copied: {text}")
                } else {
                    format!("Copied {} paths", paths.len())
                };
                self.push_toast(toast, ToastLevel::Success);
            }
            Err(err) => {
                self.set_error(format!("Clipboard copy failed: {err}"));
            }
        }
    }

    fn tag_sets_mut(
        &mut self,
        namespace: TagNamespace,
    ) -> (&mut BTreeSet<String>, &mut BTreeSet<String>) {
        match namespace {
            TagNamespace::State => (&mut self.included_states, &mut self.excluded_states),
            TagNamespace::Collection => (
                &mut self.included_collections,
                &mut self.excluded_collections,
            ),
            TagNamespace::User => (&mut self.included_tags, &mut self.excluded_tags),
        }
    }

    fn persist_preferences(&mut self, bridge: &mut EngineBridge) {
        if let Err(err) = bridge.save_ui_preferences(self.preferences.clone()) {
            self.set_error(format!("Failed to save preferences: {err}"));
        }
    }

    fn persist_keybindings(&mut self, bridge: &mut EngineBridge) {
        if let Err(err) = bridge.save_keybindings(self.keymap.overrides_for_config()) {
            self.set_error(format!("Failed to save keybindings: {err}"));
        }
    }

    /// Run `craft-quit` [`CloseGuard`] flow: if the database is dirty, flush a validated
    /// rolling shadow backup (`shadows/thumblib.shadow.01.sqlite`) before permitting exit.
    pub fn execute_clean_shutdown(
        &mut self,
        bridge: &mut EngineBridge,
    ) -> Result<ShadowFlushOutcome, String> {
        let targets = if bridge.is_dirty() {
            vec![CloseTarget::DirtyShadowBackup]
        } else {
            Vec::new()
        };
        let mut guard = CloseGuard::new(CloseScope::Quit, targets);
        let outcome = if guard.current().is_some() {
            let step = guard.answer(CloseAnswer::Save);
            match step {
                GuardStep::Save(CloseTarget::DirtyShadowBackup) => {
                    match bridge.flush_shadow_if_dirty() {
                        Ok(flushed) => {
                            let _ = guard.saved();
                            flushed
                        }
                        Err(err) => {
                            let _ = guard.retry_after_failure();
                            let msg = format!("Clean shutdown shadow backup failed: {err}");
                            self.set_error(msg.clone());
                            self.close_guard = Some(guard);
                            self.quit_completed = false;
                            self.should_close_viewport = false;
                            return Err(msg);
                        }
                    }
                }
                _ => ShadowFlushOutcome::SkippedClean,
            }
        } else {
            ShadowFlushOutcome::SkippedClean
        };

        self.close_guard = None;
        self.quit_completed = true;
        self.should_close_viewport = true;
        self.sync_status = SyncStatus::Synced;
        Ok(outcome)
    }
}
