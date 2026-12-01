#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::todo)
)]

//! ThumbLib desktop studio GUI (`eframe`/`egui` 0.37 `wgpu`) built over an engine-first
//! pure-data command layer (`tl-core`).

pub mod app;
pub mod bridge;
pub mod clipboard;
pub mod gallery;
pub mod inspector;
pub mod keymap;
pub mod lightbox;
pub mod ops_ui;
pub mod platform;
pub mod preview;
pub mod shell;
pub mod sidebar;
pub mod state;

pub use app::{LaunchArgs, ThumbLibApp, run_app, run_cli};
pub use bridge::{EngineBridge, EngineMode, ShadowFlushOutcome, StudioSnapshot, SyncStatus};
pub use clipboard::{
    ClipboardPort, MemoryClipboard, SystemClipboard, format_copied_paths, matches_copy_modifier,
};
pub use gallery::{DEFAULT_LOOKAHEAD_ROWS, GridLayout, resolve_selected_primary_paths};
pub use inspector::{
    InspectorDrafts, InspectorFieldState, InspectorSnapshot, build_inspector_snapshot,
    parse_and_validate_custom_field_input,
};
pub use keymap::{KeybindConflict, KeybindingRow, StudioAction, StudioKeymap};
pub use lightbox::{
    LightboxCamera, LightboxState, MAX_LIGHTBOX_ZOOM, MIN_LIGHTBOX_ZOOM, PIXEL_GRID_ZOOM_THRESHOLD,
    YT_CANVAS_HEIGHT, YT_CANVAS_WIDTH, YT_MOBILE_VIEW_H, YT_MOBILE_VIEW_W, YT_SIDEBAR_VIEW_H,
    YT_SIDEBAR_VIEW_W, YT_TIMESTAMP_HEIGHT_FRAC, YT_TIMESTAMP_INSET_BOTTOM_FRAC,
    YT_TIMESTAMP_INSET_RIGHT_FRAC, YT_TIMESTAMP_WIDTH_FRAC, YoutubeOverlayLayout,
};
pub use ops_ui::{
    ConvertDraft, CropAspectPreset, CropDraft, QuickOpKind, QuickOpModal, ResizeDraft,
};
pub use platform::{DialogContinuation, FolderPicker, resolve_visuals, reveal_in_file_manager};
pub use preview::{
    CachedPreview, DecodedRgba, GRID_PREVIEW_MAX_EDGE, MAX_PREVIEW_DIMENSION, PreviewCache,
    PreviewError, decode_bounded_rgba,
};
pub use shell::StudioShell;
pub use sidebar::{FolderTreeNode, build_folder_tree, filter_folder_tree};
pub use state::{StudioCommand, StudioState, ToastItem, ToastLevel};

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use craft_dialogs::{Answer, Request};
    use craft_keymap::Platform;
    use egui::{Context, Event, Id, Key, Modifiers, Pos2, RawInput, Rect, Shape, vec2};
    use egui_ltreeview::TreeView;
    use tempfile::TempDir;
    use tl_core::config::{CopyPathModifier, SortOrder, ThemePreference};
    use tl_core::storage::{shadow_slot_path, verify_database};

    use crate::{
        DialogContinuation, EngineBridge, FolderPicker, ShadowFlushOutcome, StudioCommand,
        StudioShell, StudioState, ToastLevel,
    };

    fn push_shape_text(shape: &Shape, out: &mut Vec<String>) {
        match shape {
            Shape::Text(text) => out.push(text.galley.job.text.clone()),
            Shape::Vec(children) => {
                for child in children {
                    push_shape_text(child, out);
                }
            }
            _ => {}
        }
    }

    fn collect_painted_text(shapes: &[egui::epaint::ClippedShape]) -> Vec<String> {
        let mut out = Vec::new();
        for shape in shapes {
            push_shape_text(&shape.shape, &mut out);
        }
        out
    }

    fn run_shell_frame(
        ctx: &Context,
        state: &mut StudioState,
        bridge: &mut EngineBridge,
        events: Vec<Event>,
    ) -> Vec<String> {
        let mut output = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0))),
                events,
                ..Default::default()
            },
            |ui| {
                StudioShell::show(ui, state, bridge);
            },
        );
        output.textures_delta.clear();
        collect_painted_text(&output.shapes)
    }

    #[test]
    fn lays_out_two_folder_levels_on_patched_egui() {
        assert!(matches!(
            eframe::NativeOptions::default().renderer,
            eframe::Renderer::Wgpu
        ));

        let mut output = Context::default().run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(320.0, 240.0))),
                ..Default::default()
            },
            |ui| {
                TreeView::new(Id::unique("folders")).show(ui, |tree| {
                    tree.dir(0, "Library");
                    tree.dir(1, "Thumbnails");
                    tree.close_dir();
                    tree.close_dir();
                });
            },
        );

        output.textures_delta.clear();

        let label_position = |label| {
            output.shapes.iter().find_map(|shape| match &shape.shape {
                Shape::Text(text) if text.galley.job.text == label => Some(text.pos),
                _ => None,
            })
        };
        let root = label_position("Library").expect("the root folder should be painted");
        let child = label_position("Thumbnails").expect("the child folder should be painted");
        assert!(child.x > root.x && child.y > root.y);
    }

    #[test]
    fn shell_renders_workspace_toggles_inspector_with_i_and_persists_preferences() {
        let tmp = TempDir::new().expect("temp dir");
        let config_dir = tmp.path().join("cfg");
        let mut bridge = EngineBridge::open(Some(config_dir.clone())).expect("open bridge");
        let mut state = StudioState::from_bridge(&bridge, Platform::Linux, None);
        let ctx = Context::default();

        // Initial render includes Top Bar, Sidebar, Gallery, Inspector, and Status Bar.
        let texts = run_shell_frame(&ctx, &mut state, &mut bridge, Vec::new());
        assert!(texts.iter().any(|t| t.contains("Folders")));
        assert!(texts.iter().any(|t| t.contains("No matching thumbnails.")));
        assert!(texts.iter().any(|t| t.contains("Inspector")));
        assert!(texts.iter().any(|t| t.contains("Engine: Standalone")));
        assert!(texts.iter().any(|t| t.contains("Alt+Click: Copy Path")));
        assert!(state.preferences.inspector_open);

        // Press `I` via craft-keymap to collapse the RHS Inspector and persist to config.json.
        let _ = run_shell_frame(
            &ctx,
            &mut state,
            &mut bridge,
            vec![Event::Key {
                key: Key::I,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
        );
        assert!(!state.preferences.inspector_open);

        // Apply preference mutations (sort, tile size, copy modifier, shell quoting, theme).
        state.apply_command(StudioCommand::SetSortOrder(SortOrder::NameAsc), &mut bridge);
        state.apply_command(StudioCommand::SetTileSize(300), &mut bridge);
        state.apply_command(
            StudioCommand::SetCopyPathModifier(CopyPathModifier::CtrlShiftClick),
            &mut bridge,
        );
        state.apply_command(StudioCommand::SetShellQuoteCopiedPaths(true), &mut bridge);
        state.apply_command(StudioCommand::SetTheme(ThemePreference::Light), &mut bridge);

        // Reload in a fresh EngineBridge to confirm atomic persistence via craft-settings/craft-atomic.
        let reopened = EngineBridge::open(Some(config_dir)).expect("reopen bridge");
        let ui = &reopened.config().ui;
        assert!(!ui.inspector_open);
        assert_eq!(ui.sort_order, SortOrder::NameAsc);
        assert_eq!(ui.gallery_tile_size, Some(300));
        assert_eq!(ui.copy_path_modifier, CopyPathModifier::CtrlShiftClick);
        assert!(ui.shell_quote_copied_paths);
        assert_eq!(ui.theme, ThemePreference::Light);
    }

    #[test]
    fn error_banner_and_toast_lifecycle_render_and_expire_cleanly() {
        let tmp = TempDir::new().expect("temp dir");
        let mut bridge = EngineBridge::open(Some(tmp.path().join("cfg"))).expect("open bridge");
        let mut state = StudioState::from_bridge(&bridge, Platform::Linux, None);
        let ctx = Context::default();

        let now = Instant::now();
        state.set_error("Read-only sidecar directory");
        state.push_toast_at(
            "Copied: /thumbs/ep42.png",
            ToastLevel::Success,
            now,
            Duration::from_secs(2),
        );

        // Run two frames so egui::Area sizes and paints the toast overlay.
        let _ = run_shell_frame(&ctx, &mut state, &mut bridge, Vec::new());
        let texts = run_shell_frame(&ctx, &mut state, &mut bridge, Vec::new());
        assert!(
            texts
                .iter()
                .any(|t| t.contains("Error: Read-only sidecar directory"))
        );
        assert!(texts.iter().any(|t| t.contains("Copied: /thumbs/ep42.png")));

        state.apply_command(StudioCommand::DismissErrorBanner, &mut bridge);
        assert!(state.error_banner.is_none());

        state.prune_expired_toasts(now + Duration::from_secs(3));
        assert!(state.toasts.is_empty());
    }

    #[test]
    fn craft_quit_flushes_shadow_backup_when_dirty_and_skips_when_clean() {
        let tmp = TempDir::new().expect("temp dir");
        let mut bridge = EngineBridge::open(Some(tmp.path().join("cfg"))).expect("open bridge");
        let mut state = StudioState::from_bridge(&bridge, Platform::Linux, None);

        // Clean shutdown skips redundant shadow rotation.
        let clean_outcome = state
            .execute_clean_shutdown(&mut bridge)
            .expect("clean shutdown");
        assert_eq!(clean_outcome, ShadowFlushOutcome::SkippedClean);
        assert!(!shadow_slot_path(&bridge.paths().shadow_dir, 1).exists());

        // Dirty mutation followed by craft-quit clean shutdown creates validated shadow.01.
        state.quit_completed = false;
        bridge.mark_dirty();
        let dirty_outcome = state
            .execute_clean_shutdown(&mut bridge)
            .expect("dirty shutdown flush");
        assert!(matches!(dirty_outcome, ShadowFlushOutcome::Flushed(_)));
        assert!(!bridge.is_dirty());
        let slot1 = shadow_slot_path(&bridge.paths().shadow_dir, 1);
        assert!(slot1.exists(), "shadow.01 must exist after dirty shutdown");
        let report = verify_database(&slot1).expect("verify shadow.01");
        assert!(report.ok, "shadow.01 must pass PRAGMA quick_check");
    }

    #[cfg(unix)]
    #[test]
    fn known_bad_control_unwritable_shadow_dir_surfaces_error_without_panic_or_corruption() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;

        let tmp = TempDir::new().expect("temp dir");
        let cfg_dir = tmp.path().join("cfg");
        let mut bridge = EngineBridge::open(Some(cfg_dir)).expect("open bridge");
        let mut state = StudioState::from_bridge(&bridge, Platform::Linux, None);

        let shadow_dir = bridge.paths().shadow_dir.clone();
        fs::create_dir_all(&shadow_dir).expect("create shadows dir");
        let mut perms = fs::metadata(&shadow_dir).expect("metadata").permissions();
        perms.set_mode(0o555);
        fs::set_permissions(&shadow_dir, perms).expect("chmod 0555");

        bridge.mark_dirty();
        let result = state.execute_clean_shutdown(&mut bridge);

        // Restore write permissions before assertions so TempDir cleanup succeeds.
        let mut restore = fs::metadata(&shadow_dir).expect("metadata").permissions();
        restore.set_mode(0o755);
        fs::set_permissions(&shadow_dir, restore).expect("chmod 0755");

        assert!(
            result.is_err(),
            "known-bad control: unwritable shadows/ must return structured error"
        );
        assert!(
            state.error_banner.is_some(),
            "shutdown failure must surface non-blocking error banner"
        );
        assert!(!state.quit_completed);
        let db_verify = verify_database(&bridge.paths().database).expect("verify main DB");
        assert!(
            db_verify.ok,
            "main SQLite database must remain uncorrupted after shadow failure"
        );
    }

    #[test]
    fn folder_picker_override_returns_selected_root_deterministically() {
        let expected = PathBuf::from("/var/tmp/sample-library");
        let ret = expected.clone();
        let mut picker = FolderPicker::new()
            .with_override(move |_req: &Request| Answer::Paths(vec![ret.clone()]));
        picker.request_library_root(None);
        picker.pump_headless();
        let answers = picker.take_answers();
        assert_eq!(
            answers,
            vec![(DialogContinuation::AddLibraryRoot, Some(expected))]
        );
    }
}
