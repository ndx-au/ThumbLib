//! Pure-data studio state, command dispatch, toast queue, and `craft-quit` shutdown guard.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use craft_keymap::Platform;
use craft_quit::{CloseAnswer, CloseGuard, CloseScope, GuardStep};
use tl_core::config::{
    CopyPathModifier, MAX_GALLERY_TILE_SIZE, MIN_GALLERY_TILE_SIZE, SortOrder, ThemePreference,
    UiPreferences,
};
use tl_core::domain::AssetId;
use tl_core::storage::{AssetQuery, AssetQueryHit, RootRecord};

use crate::bridge::{EngineBridge, ShadowFlushOutcome, StudioSnapshot, SyncStatus};
use crate::keymap::{StudioAction, StudioKeymap};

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
#[derive(Debug, Clone, PartialEq, Eq)]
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
    SelectAllVisible,
    ClearSelection,
    PushToast {
        message: String,
        level: ToastLevel,
    },
    SetErrorBanner(String),
    DismissErrorBanner,
    RequestCleanQuit,
}

/// Pure-data state for the ThumbLib desktop studio shell.
pub struct StudioState {
    pub preferences: UiPreferences,
    pub search_query: String,
    pub active_folder_filter: Option<String>,
    pub total_assets: usize,
    pub roots: Vec<RootRecord>,
    pub assets: Vec<AssetQueryHit>,
    pub selected_ids: BTreeSet<AssetId>,
    pub preferences_open: bool,
    pub sync_status: SyncStatus,
    pub error_banner: Option<String>,
    pub toasts: Vec<ToastItem>,
    next_toast_id: u64,
    pub keymap: StudioKeymap,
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
        let mut state = Self {
            preferences,
            search_query: String::new(),
            active_folder_filter: initial_folder,
            total_assets: 0,
            roots: Vec::new(),
            assets: Vec::new(),
            selected_ids: BTreeSet::new(),
            preferences_open: false,
            sync_status: if bridge.is_dirty() {
                SyncStatus::Dirty
            } else {
                SyncStatus::Synced
            },
            error_banner: None,
            toasts: Vec::new(),
            next_toast_id: 1,
            keymap: StudioKeymap::new(platform),
            close_guard: None,
            quit_completed: false,
            should_close_viewport: false,
        };
        if let Err(err) = state.reload_from_bridge(bridge) {
            state.set_error(format!("Failed to load library snapshot: {err}"));
        }
        state
    }

    /// Build the active [`AssetQuery`] from current shell filter state.
    pub fn current_query(&self) -> AssetQuery {
        let text = self.search_query.trim();
        AssetQuery {
            folder: self.active_folder_filter.clone(),
            include_subfolders: self.preferences.include_subfolders,
            text: (!text.is_empty()).then(|| text.to_owned()),
            limit: 10_000,
            offset: 0,
            ..AssetQuery::default()
        }
    }

    /// Refresh snapshot data from [`EngineBridge`].
    pub fn reload_from_bridge(&mut self, bridge: &EngineBridge) -> Result<(), String> {
        let query = self.current_query();
        let snapshot: StudioSnapshot = bridge
            .load_snapshot(&query, self.preferences.sort_order)
            .map_err(|e| e.to_string())?;
        self.total_assets = snapshot.total_assets;
        self.roots = snapshot.roots;
        self.assets = snapshot.assets;
        // Retain only selections still present in the visible result set.
        let visible: BTreeSet<AssetId> = self.assets.iter().map(|a| a.asset_id).collect();
        self.selected_ids.retain(|id| visible.contains(id));
        self.sync_status = if bridge.is_dirty() {
            SyncStatus::Dirty
        } else {
            SyncStatus::Synced
        };
        Ok(())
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
                if self.preferences_open {
                    Some(StudioCommand::TogglePreferences)
                } else if !self.selected_ids.is_empty() {
                    Some(StudioCommand::ClearSelection)
                } else {
                    None
                }
            }
            StudioAction::OpenLightbox
            | StudioAction::FitToScreen
            | StudioAction::ActualPixels
            | StudioAction::NextStackVariant
            | StudioAction::PrevStackVariant
            | StudioAction::CopySelectedPaths => None,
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
                }
            }
            StudioCommand::SelectAllVisible => {
                self.selected_ids = self.assets.iter().map(|a| a.asset_id).collect();
            }
            StudioCommand::ClearSelection => {
                self.selected_ids.clear();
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

    fn persist_preferences(&mut self, bridge: &mut EngineBridge) {
        if let Err(err) = bridge.save_ui_preferences(self.preferences.clone()) {
            self.set_error(format!("Failed to save preferences: {err}"));
        }
    }

    /// Run `craft-quit` [`CloseGuard`] flow: if the database is dirty, flush a validated
    /// rolling shadow backup (`shadows/thumblib.shadow.01.sqlite`) before permitting exit.
    /// Returns `Ok(ShadowFlushOutcome)` when exit may proceed, or `Err(String)` if shadow
    /// backup failed (surfacing a non-blocking error banner without panicking).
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
