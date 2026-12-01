use std::fs;

use craft_keymap::Platform;
use egui::{Context, Event, Key, Modifiers, Pos2, RawInput, Rect, vec2};
use tempfile::TempDir;
use tl_gui::{EngineBridge, KeybindConflict};
use tl_gui::{StudioAction, StudioCommand, StudioKeymap, StudioShell, StudioState};

#[test]
fn keybinding_rows_persist_conflict_refuse_reset_and_platform_defaults() {
    // Platform defaults: Cmd chord texts resolve to Ctrl on Linux.
    let linux = StudioKeymap::new(Platform::Linux);
    let rows = linux.editable_rows();
    assert_eq!(rows.len(), StudioAction::ALL.len());
    let copy = rows
        .iter()
        .find(|r| r.action == StudioAction::CopySelectedPaths)
        .expect("copy row");
    assert!(
        copy.chords.iter().any(|c| c.contains("Ctrl")),
        "Linux must display Ctrl for Cmd+Shift+C defaults, got {:?}",
        copy.chords
    );
    let youtube = rows
        .iter()
        .find(|r| r.action == StudioAction::ToggleYoutubeOverlay)
        .expect("youtube row");
    assert_eq!(youtube.chords, vec!["Y".to_owned()]);

    let mac = StudioKeymap::new(Platform::Mac);
    let mac_copy = mac
        .editable_rows()
        .into_iter()
        .find(|r| r.action == StudioAction::CopySelectedPaths)
        .expect("mac copy");
    assert!(
        mac_copy
            .chords
            .iter()
            .any(|c| c.contains('⌘') || c.contains("Cmd")),
        "macOS must display Cmd glyph/text for defaults, got {:?}",
        mac_copy.chords
    );

    let tmp = TempDir::new().expect("temp");
    let cfg = tmp.path().join("cfg");
    let mut bridge = EngineBridge::open(Some(cfg.clone())).expect("bridge");
    let mut state = StudioState::from_bridge(&bridge, Platform::Linux, None);

    // Assign a free chord and persist via atomic config.json.
    state.apply_command(
        StudioCommand::AssignKeybinding {
            action: StudioAction::ToggleInspector,
            chord: "F2".to_owned(),
        },
        &mut bridge,
    );
    assert!(state.keybind_conflict.is_none());
    assert_eq!(
        state
            .keymap
            .lookup_egui_key(Key::F2, &Modifiers::NONE, false),
        Some(StudioAction::ToggleInspector)
    );
    // Original I binding is replaced (set_bindings replaces the full list).
    assert_eq!(
        state
            .keymap
            .lookup_egui_key(Key::I, &Modifiers::NONE, false),
        None
    );

    let config_path = bridge.paths().config_dir.join("config.json");
    let raw = fs::read_to_string(&config_path).expect("read config");
    assert!(
        raw.contains("studio.toggle_inspector"),
        "overrides must land in config.json: {raw}"
    );
    assert!(
        !raw.contains("/home/"),
        "config must not embed absolute home paths"
    );

    // Relaunch with same config-dir → override reloads.
    let reopened = EngineBridge::open(Some(cfg.clone())).expect("reopen");
    let reloaded = StudioState::from_bridge(&reopened, Platform::Linux, None);
    assert_eq!(
        reloaded
            .keymap
            .lookup_egui_key(Key::F2, &Modifiers::NONE, false),
        Some(StudioAction::ToggleInspector)
    );

    // KNOWN-BAD CONTROL (Exit Gate 1): assign already-bound Y to a second action → refuse.
    state.apply_command(
        StudioCommand::AssignKeybinding {
            action: StudioAction::FitToScreen,
            chord: "Y".to_owned(),
        },
        &mut bridge,
    );
    let conflict = state
        .keybind_conflict
        .clone()
        .expect("conflict must surface");
    assert!(
        conflict.holders.iter().any(|h| h.contains("YouTube")),
        "conflict holders should name the YouTube overlay action: {conflict:?}"
    );
    // Original Y binding remains active; Fit is unchanged.
    assert_eq!(
        state
            .keymap
            .lookup_egui_key(Key::Y, &Modifiers::NONE, false),
        Some(StudioAction::ToggleYoutubeOverlay)
    );
    assert_eq!(
        state
            .keymap
            .lookup_egui_key(Key::F, &Modifiers::NONE, false),
        Some(StudioAction::FitToScreen)
    );

    // Reset restores shipped chords including Y, without wiping unrelated UI prefs.
    state.apply_command(StudioCommand::SetTileSize(256), &mut bridge);
    state.apply_command(StudioCommand::ResetKeybindings, &mut bridge);
    assert!(state.keybind_conflict.is_none());
    assert_eq!(
        state
            .keymap
            .lookup_egui_key(Key::I, &Modifiers::NONE, false),
        Some(StudioAction::ToggleInspector)
    );
    assert_eq!(
        state
            .keymap
            .lookup_egui_key(Key::Y, &Modifiers::NONE, false),
        Some(StudioAction::ToggleYoutubeOverlay)
    );
    assert_eq!(state.preferences.gallery_tile_size, Some(256));

    // Capture UI path: Start capture → key event assigns without restart.
    let ctx = Context::default();
    state.apply_command(StudioCommand::TogglePreferences, &mut bridge);
    state.apply_command(
        StudioCommand::StartKeybindCapture(StudioAction::ActualPixels),
        &mut bridge,
    );
    let mut out = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0))),
            events: vec![Event::Key {
                key: Key::F9,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
            ..Default::default()
        },
        |ui| {
            StudioShell::show(ui, &mut state, &mut bridge);
        },
    );
    out.textures_delta.clear();
    assert!(state.keybind_capture.is_none());
    assert_eq!(
        state
            .keymap
            .lookup_egui_key(Key::F9, &Modifiers::NONE, false),
        Some(StudioAction::ActualPixels)
    );

    // Type smoke for KeybindConflict Display used in the Preferences banner.
    let rendered = format!(
        "{}",
        KeybindConflict {
            chord: "Y".into(),
            holders: vec!["YouTube Preview Overlay".into()],
        }
    );
    assert!(rendered.contains('Y') && rendered.contains("YouTube"));
}
