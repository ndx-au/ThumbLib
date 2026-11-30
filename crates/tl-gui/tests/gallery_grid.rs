use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use craft_keymap::Platform;
use egui::{Context, Modifiers, Pos2, RawInput, Rect, vec2};
use tempfile::TempDir;
use tl_core::config::CopyPathModifier;
use tl_gui::{
    ClipboardPort, DEFAULT_LOOKAHEAD_ROWS, EngineBridge, GRID_PREVIEW_MAX_EDGE, GridLayout,
    StudioCommand, StudioShell, StudioState, decode_bounded_rgba, format_copied_paths,
    matches_copy_modifier,
};

/// Minimal valid 1x1 PNG bytes.
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00,
    0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E,
    0x44, 0xAE, 0x42, 0x60, 0x82,
];

/// PNG header claiming 40000x40000 pixels (exceeds 16384px safety cap).
const HEADER_BOMB_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x9C, 0x40, 0x00, 0x00, 0x9C, 0x40, 0x08, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00,
];

#[derive(Clone, Default)]
struct SharedClipboard {
    state: Arc<Mutex<(Option<String>, usize)>>,
}

impl SharedClipboard {
    fn with_initial(text: &str) -> Self {
        Self {
            state: Arc::new(Mutex::new((Some(text.to_owned()), 0))),
        }
    }

    fn content(&self) -> Option<String> {
        self.state.lock().expect("lock").0.clone()
    }

    fn write_count(&self) -> usize {
        self.state.lock().expect("lock").1
    }
}

impl ClipboardPort for SharedClipboard {
    fn set_text(&mut self, text: &str) -> Result<(), String> {
        let mut g = self.state.lock().map_err(|e| e.to_string())?;
        g.0 = Some(text.to_owned());
        g.1 += 1;
        Ok(())
    }

    fn get_text(&mut self) -> Result<String, String> {
        let g = self.state.lock().map_err(|e| e.to_string())?;
        Ok(g.0.clone().unwrap_or_default())
    }
}

fn write_png(path: &Path) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create dirs");
    }
    fs::write(path, TINY_PNG).expect("write png");
}

#[test]
fn bounded_raster_decoder_handles_valid_missing_truncated_and_header_bomb() {
    let tmp = TempDir::new().expect("temp dir");
    let valid_path = tmp.path().join("valid.png");
    let missing_path = tmp.path().join("missing.png");
    let truncated_path = tmp.path().join("truncated.png");
    let bomb_path = tmp.path().join("bomb.png");

    write_png(&valid_path);
    fs::write(&truncated_path, &TINY_PNG[..16]).expect("write truncated");
    fs::write(&bomb_path, HEADER_BOMB_PNG).expect("write bomb");

    let decoded = decode_bounded_rgba(&valid_path, Some(GRID_PREVIEW_MAX_EDGE))
        .expect("valid PNG must decode");
    assert_eq!(decoded.width, 1);
    assert_eq!(decoded.height, 1);
    assert_eq!(decoded.rgba.len(), 4);

    assert!(
        decode_bounded_rgba(&missing_path, Some(GRID_PREVIEW_MAX_EDGE)).is_err(),
        "missing file must return structured error"
    );
    assert!(
        decode_bounded_rgba(&truncated_path, Some(GRID_PREVIEW_MAX_EDGE)).is_err(),
        "truncated PNG must return structured error without panic"
    );
    assert!(
        decode_bounded_rgba(&bomb_path, Some(GRID_PREVIEW_MAX_EDGE)).is_err(),
        "40000x40000 header bomb must be rejected by dimension budget"
    );
}

#[test]
fn selection_clipboard_known_bad_control_and_stack_actions_work_end_to_end() {
    let tmp = TempDir::new().expect("temp dir");
    let cfg_dir = tmp.path().join("cfg");
    let root_dir = tmp.path().join("My Thumbs");
    write_png(&root_dir.join("a_first.png"));
    write_png(&root_dir.join("b_second.png"));
    write_png(&root_dir.join("c_third.png"));
    write_png(&root_dir.join("d_fourth.png"));

    let mut bridge = EngineBridge::open(Some(cfg_dir)).expect("open bridge");
    bridge.add_and_import_root(&root_dir).expect("import root");

    let shared_cb = SharedClipboard::with_initial("SENTINEL_UNCHANGED");
    let mut state = StudioState::from_bridge(&bridge, Platform::Linux, None)
        .with_clipboard(Box::new(shared_cb.clone()));
    state.apply_command(
        StudioCommand::SetSortOrder(tl_core::config::SortOrder::NameAsc),
        &mut bridge,
    );
    assert_eq!(state.assets.len(), 4);
    let ids: Vec<_> = state.assets.iter().map(|a| a.asset_id).collect();

    // 1. KNOWN-BAD CONTROL (Exit Gate 2): Plain single-click MUST NOT overwrite clipboard.
    state.apply_command(StudioCommand::SelectSingleAsset(ids[0]), &mut bridge);
    assert_eq!(state.selected_ids.len(), 1);
    assert!(state.selected_ids.contains(&ids[0]));
    assert_eq!(
        shared_cb.content().as_deref(),
        Some("SENTINEL_UNCHANGED"),
        "plain single-click must never overwrite clipboard"
    );
    assert_eq!(shared_cb.write_count(), 0);

    // 2. Ctrl+Click toggles membership; Shift+Click selects contiguous range; Arrows & Ctrl+A & Esc.
    state.apply_command(StudioCommand::ToggleSelectAsset(ids[2]), &mut bridge);
    assert_eq!(state.selected_ids.len(), 2);
    assert!(state.selected_ids.contains(&ids[0]));
    assert!(state.selected_ids.contains(&ids[2]));

    state.apply_command(StudioCommand::SelectSingleAsset(ids[0]), &mut bridge);
    state.apply_command(StudioCommand::SelectRangeTo(2), &mut bridge);
    assert_eq!(state.selected_ids.len(), 3);
    assert!(state.selected_ids.contains(&ids[0]));
    assert!(state.selected_ids.contains(&ids[1]));
    assert!(state.selected_ids.contains(&ids[2]));

    state.apply_command(
        StudioCommand::MoveSelectionBy {
            delta: 1,
            extend: false,
        },
        &mut bridge,
    );
    assert_eq!(state.selected_ids.len(), 1);
    assert!(state.selected_ids.contains(&ids[3]));

    state.apply_command(StudioCommand::SelectAllVisible, &mut bridge);
    assert_eq!(state.selected_ids.len(), 4);

    state.apply_command(StudioCommand::ClearSelection, &mut bridge);
    assert!(state.selected_ids.is_empty());

    // 3. Modifier-key chord matching (Alt+Click default & Ctrl+Shift+Click alternate).
    assert!(matches_copy_modifier(
        CopyPathModifier::AltClick,
        Modifiers::ALT
    ));
    assert!(!matches_copy_modifier(
        CopyPathModifier::AltClick,
        Modifiers::NONE
    ));
    assert!(matches_copy_modifier(
        CopyPathModifier::CtrlShiftClick,
        Modifiers::CTRL | Modifiers::SHIFT
    ));

    // 4. Modifier-key path copy + Ctrl+Shift+C multi-select + shell quoting + toast emission.
    state.apply_command(StudioCommand::CopyAssetPathsFromClick(ids[0]), &mut bridge);
    let expected_first = state.assets[0].primary_path.to_string_lossy().into_owned();
    assert_eq!(
        shared_cb.content().as_deref(),
        Some(expected_first.as_str())
    );
    assert!(state.toasts.iter().any(|t| t.message.contains("Copied:")));

    // Multi-select + shell quoting on path with spaces ("My Thumbs").
    state.apply_command(StudioCommand::SetShellQuoteCopiedPaths(true), &mut bridge);
    state.apply_command(StudioCommand::SelectSingleAsset(ids[0]), &mut bridge);
    state.apply_command(StudioCommand::ToggleSelectAsset(ids[1]), &mut bridge);
    state.apply_command(StudioCommand::CopySelectedPaths, &mut bridge);
    let expected_multi = format_copied_paths(
        &[
            state.assets[0].primary_path.clone(),
            state.assets[1].primary_path.clone(),
        ],
        true,
    );
    assert_eq!(
        shared_cb.content().as_deref(),
        Some(expected_multi.as_str())
    );
    assert!(expected_multi.contains('\''));
    assert!(expected_multi.contains('\n'));

    // 5. Context menu Stack actions persist atomically to SQLite + sidecars.
    state.apply_command(StudioCommand::GroupSelectedIntoStack, &mut bridge);
    let detail_a = bridge
        .db()
        .get_asset_detail(ids[0], false, true)
        .expect("asset 0 detail");
    let stack = detail_a.stack.expect("stack must exist");
    assert_eq!(stack.members.len(), 2);
    assert_eq!(stack.cover_asset_id, Some(ids[0]));

    // Set second member as stack cover.
    state.apply_command(StudioCommand::SetStackCover(ids[1]), &mut bridge);
    let detail_b = bridge
        .db()
        .get_asset_detail(ids[1], false, true)
        .expect("asset 1 detail");
    assert_eq!(
        detail_b.stack.expect("stack").cover_asset_id,
        Some(ids[1]),
        "cover must persist"
    );

    // Remove second member -> dissolves 2-member stack and promotes sidecars.
    state.apply_command(StudioCommand::RemoveAssetFromStack(ids[1]), &mut bridge);
    let detail_b_after = bridge
        .db()
        .get_asset_detail(ids[1], false, false)
        .expect("asset 1 after remove");
    assert!(detail_b_after.stack_id.is_none());
    assert!(detail_b_after.sidecar_path.is_file());
}

#[test]
fn virtualized_grid_only_enqueues_visible_plus_lookahead_rows() {
    // Pure layout math check for 1,200 assets (300 rows at 4 columns).
    let layout = GridLayout::compute(960.0, 220, 1200);
    assert!(layout.columns >= 3);
    assert!(layout.total_rows >= 200);
    let prefetch = layout.prefetch_rows(10..15, DEFAULT_LOOKAHEAD_ROWS);
    assert_eq!(prefetch, 8..17);

    // Live headless egui frame check against 120 indexed assets: only visible + lookahead
    // cards are enqueued for decode on frame 1 (far fewer than 120).
    let tmp = TempDir::new().expect("temp dir");
    let cfg_dir = tmp.path().join("cfg");
    let root_dir = tmp.path().join("Corpus");
    for i in 0..120 {
        write_png(&root_dir.join(format!("thumb_{i:04}.png")));
    }
    let mut bridge = EngineBridge::open(Some(cfg_dir)).expect("open bridge");
    bridge.add_and_import_root(&root_dir).expect("import 120");
    let mut state = StudioState::from_bridge(&bridge, Platform::Linux, None);
    assert_eq!(state.assets.len(), 120);

    let ctx = Context::default();
    let mut output = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0))),
            ..Default::default()
        },
        |ui| {
            StudioShell::show(ui, &mut state, &mut bridge);
        },
    );
    output.textures_delta.clear();

    let enqueued = state.previews.total_enqueued();
    assert!(enqueued > 0, "visible cards must enqueue preview decode");
    assert!(
        enqueued < 40,
        "virtualized grid must only enqueue visible + lookahead rows, not all 120 (got {enqueued})"
    );
}
