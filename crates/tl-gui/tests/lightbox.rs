use std::fs;
use std::path::Path;

use craft_keymap::Platform;
use egui::{Context, Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, vec2};
use tempfile::TempDir;
use tl_core::config::SortOrder;
use tl_core::stacks::create_stack;
use tl_gui::{
    EngineBridge, LightboxCamera, MAX_LIGHTBOX_ZOOM, MIN_LIGHTBOX_ZOOM, PIXEL_GRID_ZOOM_THRESHOLD,
    StudioAction, StudioCommand, StudioKeymap, StudioShell, StudioState, YT_TIMESTAMP_HEIGHT_FRAC,
    YT_TIMESTAMP_WIDTH_FRAC, YoutubeOverlayLayout,
};

const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00,
    0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E,
    0x44, 0xAE, 0x42, 0x60, 0x82,
];

fn write_png(path: &Path) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create dirs");
    }
    fs::write(path, TINY_PNG).expect("write png");
}

#[test]
fn lightbox_camera_cursor_anchor_zoom_clamping_pixel_grid_and_known_bad_controls() {
    let viewport = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
    let img_size = vec2(1280.0, 720.0);
    let mut cam = LightboxCamera::default();

    // Fit to screen (`0` / `F`) and 100% actual pixels (`1`).
    cam.fit_to_screen(viewport, img_size);
    assert!(cam.fit_mode);
    assert!(
        (cam.zoom - 0.94).abs() < 0.01,
        "expected ~0.94 fit zoom, got {}",
        cam.zoom
    );
    assert_eq!(cam.pan, egui::Vec2::ZERO);

    cam.set_actual_pixels();
    assert_eq!(cam.zoom, 1.0);
    assert_eq!(cam.pan, egui::Vec2::ZERO);
    assert!(!cam.fit_mode);

    // Cursor-anchored zoom invariance: texel under cursor stays stationary within epsilon.
    let cursor = Pos2::new(820.0, 290.0);
    let before = cam.screen_to_image(cursor, viewport, img_size);
    cam.zoom_around_cursor(240.0, cursor, viewport, img_size);
    let after = cam.screen_to_image(cursor, viewport, img_size);
    assert!(
        (before.x - after.x).abs() < 0.05 && (before.y - after.y).abs() < 0.05,
        "cursor-anchored zoom drifted: before={before:?} after={after:?}"
    );

    // Pixel grid threshold (> 400%).
    cam.zoom = PIXEL_GRID_ZOOM_THRESHOLD;
    assert!(!cam.shows_pixel_grid());
    cam.zoom = PIXEL_GRID_ZOOM_THRESHOLD + 0.01;
    assert!(cam.shows_pixel_grid());

    // KNOWN-BAD CONTROL (Exit Gate 2): extreme wheel deltas, NaN, inf, and 0x0 image/viewport.
    cam.zoom_around_cursor(1e9, cursor, viewport, img_size);
    assert!((cam.zoom - MAX_LIGHTBOX_ZOOM).abs() < 1e-4);
    assert!(cam.pan.x.is_finite() && cam.pan.y.is_finite());

    for _ in 0..10 {
        cam.zoom_around_cursor(-1e9, cursor, viewport, img_size);
    }
    assert!((cam.zoom - MIN_LIGHTBOX_ZOOM).abs() < 1e-4);
    assert!(cam.pan.x.is_finite() && cam.pan.y.is_finite());

    cam.zoom_around_cursor(
        f32::NAN,
        Pos2::new(f32::NAN, f32::INFINITY),
        viewport,
        img_size,
    );
    assert!(cam.zoom.is_finite() && (MIN_LIGHTBOX_ZOOM..=MAX_LIGHTBOX_ZOOM).contains(&cam.zoom));
    assert!(cam.pan.x.is_finite() && cam.pan.y.is_finite());

    cam.pan_by(vec2(f32::INFINITY, f32::NAN), viewport, img_size);
    assert!(cam.pan.x.is_finite() && cam.pan.y.is_finite());

    let mut degenerate = LightboxCamera::default();
    degenerate.fit_to_screen(
        Rect::from_min_size(Pos2::ZERO, vec2(0.0, 0.0)),
        vec2(0.0, 0.0),
    );
    assert!(degenerate.zoom.is_finite());
    assert_eq!(degenerate.zoom, 1.0);
}

#[test]
fn lightbox_locked_zoom_stack_stepping_pan_modes_and_missing_media_control() {
    let tmp = TempDir::new().expect("temp dir");
    let cfg_dir = tmp.path().join("cfg");
    let root_dir = tmp.path().join("Thumbs");
    write_png(&root_dir.join("var_a.png"));
    write_png(&root_dir.join("var_b.png"));
    write_png(&root_dir.join("standalone.png"));

    let mut bridge = EngineBridge::open(Some(cfg_dir)).expect("open bridge");
    bridge.add_and_import_root(&root_dir).expect("import");

    let id_a = bridge.db().resolve_asset_id("var_a").expect("var_a");
    let id_b = bridge.db().resolve_asset_id("var_b").expect("var_b");
    let id_standalone = bridge
        .db()
        .resolve_asset_id("standalone")
        .expect("standalone");
    create_stack(bridge.db_mut(), &[id_a, id_b], Some("AB Test"), None, None).expect("stack");

    let mut state = StudioState::from_bridge(&bridge, Platform::Linux, None);
    state.apply_command(StudioCommand::SetSortOrder(SortOrder::NameAsc), &mut bridge);

    // Open lightbox on stack variant A via Space/Enter or OpenLightbox.
    state.apply_command(StudioCommand::SelectSingleAsset(id_a), &mut bridge);
    state.apply_command(StudioCommand::OpenLightbox(id_a), &mut bridge);
    assert!(state.lightbox.is_some());

    // Set custom zoom (600%, pixel grid active) and pan offset.
    if let Some(lb) = state.lightbox.as_mut() {
        lb.needs_initial_fit = false;
        lb.camera.zoom = 6.0;
        lb.camera.pan = vec2(45.0, -30.0);
    }

    // Step across stack variants via Tab / `]` / `[` in headless egui input:
    // zoom and pan MUST stay identically locked!
    let ctx = Context::default();
    let run_events = |state: &mut StudioState, bridge: &mut EngineBridge, events: Vec<Event>| {
        let mut out = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0))),
                events,
                ..Default::default()
            },
            |ui| {
                StudioShell::show(ui, state, bridge);
            },
        );
        out.textures_delta.clear();
    };

    run_events(
        &mut state,
        &mut bridge,
        vec![Event::Key {
            key: Key::Tab,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }],
    );
    {
        let lb = state.lightbox.as_ref().expect("lightbox open");
        assert_eq!(lb.asset_id, id_b, "Tab must step to variant B");
        assert_eq!(
            lb.camera.zoom, 6.0,
            "zoom must stay locked across stack step"
        );
        assert_eq!(
            lb.camera.pan,
            vec2(45.0, -30.0),
            "pan must stay locked across stack step"
        );
    }

    // Step backward with `[` -> back to variant A, still locked zoom & pan.
    run_events(
        &mut state,
        &mut bridge,
        vec![Event::Key {
            key: Key::OpenBracket,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }],
    );
    {
        let lb = state.lightbox.as_ref().expect("lightbox open");
        assert_eq!(lb.asset_id, id_a);
        assert_eq!(lb.camera.zoom, 6.0);
        assert_eq!(lb.camera.pan, vec2(45.0, -30.0));
    }

    // Simulate MMB pan drag in headless egui input.
    run_events(
        &mut state,
        &mut bridge,
        vec![
            Event::PointerMoved(Pos2::new(400.0, 400.0)),
            Event::PointerButton {
                pos: Pos2::new(400.0, 400.0),
                button: PointerButton::Middle,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        ],
    );
    run_events(
        &mut state,
        &mut bridge,
        vec![Event::PointerMoved(Pos2::new(425.0, 415.0))],
    );
    {
        let lb = state.lightbox.as_ref().expect("lightbox open");
        assert_eq!(lb.camera.pan, vec2(70.0, -15.0), "MMB drag must pan camera");
    }

    // Release MMB, then test simultaneous LMB+RMB pan drag.
    run_events(
        &mut state,
        &mut bridge,
        vec![
            Event::PointerButton {
                pos: Pos2::new(425.0, 415.0),
                button: PointerButton::Middle,
                pressed: false,
                modifiers: Modifiers::NONE,
            },
            Event::PointerButton {
                pos: Pos2::new(425.0, 415.0),
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
            Event::PointerButton {
                pos: Pos2::new(425.0, 415.0),
                button: PointerButton::Secondary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        ],
    );
    run_events(
        &mut state,
        &mut bridge,
        vec![Event::PointerMoved(Pos2::new(435.0, 425.0))],
    );
    {
        let lb = state.lightbox.as_ref().expect("lightbox open");
        assert_eq!(
            lb.camera.pan,
            vec2(80.0, -5.0),
            "LMB+RMB simultaneous drag must pan camera"
        );
    }

    // Delete standalone image on disk and open lightbox on it (known-bad missing-media control):
    // must render cleanly with zero panics!
    fs::remove_file(root_dir.join("standalone.png")).expect("delete standalone");
    state.apply_command(StudioCommand::OpenLightbox(id_standalone), &mut bridge);
    run_events(&mut state, &mut bridge, Vec::new());
    assert!(state.lightbox.is_some());

    // Esc closes lightbox cleanly.
    run_events(
        &mut state,
        &mut bridge,
        vec![Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }],
    );
    assert!(state.lightbox.is_none());
}

#[test]
fn youtube_overlay_geometry_toggle_preserves_zoom_pan_and_clears_on_escape() {
    let viewport = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
    let img_size = vec2(1280.0, 720.0);

    // Fit mode: timestamp mask sits in the image bottom-right with expected fractions.
    let mut cam = LightboxCamera::default();
    cam.fit_to_screen(viewport, img_size);
    let fit_rect = cam.image_rect(viewport, img_size);
    let fit_layout = YoutubeOverlayLayout::compute(viewport, fit_rect);
    let ts = fit_layout.timestamp_safe_zone;
    assert!(
        (ts.width() - fit_rect.width() * YT_TIMESTAMP_WIDTH_FRAC).abs() < 0.5,
        "timestamp width must track image bounds"
    );
    assert!(
        (ts.height() - fit_rect.height() * YT_TIMESTAMP_HEIGHT_FRAC).abs() < 0.5,
        "timestamp height must track image bounds"
    );
    assert!(
        ts.max.x <= fit_rect.max.x + 0.5 && ts.max.y <= fit_rect.max.y + 0.5,
        "timestamp must stay inside image rect"
    );
    assert!(fit_layout.sidebar_pane.is_positive());
    assert!(fit_layout.mobile_pane.is_positive());
    assert!(fit_layout.sidebar_uv.width() > 0.0 && fit_layout.sidebar_uv.height() > 0.0);

    // 100% and zoomed states still keep the mask relative to the displayed image.
    cam.set_actual_pixels();
    let actual_layout = YoutubeOverlayLayout::compute(viewport, cam.image_rect(viewport, img_size));
    assert!(actual_layout.timestamp_safe_zone.is_positive());
    cam.zoom = 2.5;
    cam.pan = vec2(40.0, -20.0);
    let zoomed_layout = YoutubeOverlayLayout::compute(viewport, cam.image_rect(viewport, img_size));
    assert!(zoomed_layout.timestamp_safe_zone.is_positive());

    // Default keymap binds `Y` to the YouTube overlay action.
    let keymap = StudioKeymap::new(Platform::Linux);
    assert_eq!(
        keymap.lookup_egui_key(Key::Y, &Modifiers::NONE, false),
        Some(StudioAction::ToggleYoutubeOverlay)
    );

    let tmp = TempDir::new().expect("temp dir");
    let cfg_dir = tmp.path().join("cfg");
    let root_dir = tmp.path().join("Thumbs");
    write_png(&root_dir.join("hero.png"));
    write_png(&root_dir.join("alt.png"));

    let mut bridge = EngineBridge::open(Some(cfg_dir)).expect("open bridge");
    bridge.add_and_import_root(&root_dir).expect("import");
    let id_a = bridge.db().resolve_asset_id("hero").expect("hero");
    let id_b = bridge.db().resolve_asset_id("alt").expect("alt");
    create_stack(bridge.db_mut(), &[id_a, id_b], Some("YT"), None, None).expect("stack");

    let mut state = StudioState::from_bridge(&bridge, Platform::Linux, None);
    state.apply_command(StudioCommand::OpenLightbox(id_a), &mut bridge);
    assert!(!state.lightbox.as_ref().expect("open").youtube_overlay);

    if let Some(lb) = state.lightbox.as_mut() {
        lb.needs_initial_fit = false;
        lb.camera.zoom = 3.0;
        lb.camera.pan = vec2(12.0, -8.0);
    }

    let ctx = Context::default();
    let run_events = |state: &mut StudioState, bridge: &mut EngineBridge, events: Vec<Event>| {
        let mut out = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0))),
                events,
                ..Default::default()
            },
            |ui| {
                StudioShell::show(ui, state, bridge);
            },
        );
        out.textures_delta.clear();
    };

    // Toggle on via `Y` without leaving lightbox or resetting zoom/pan/stack.
    run_events(
        &mut state,
        &mut bridge,
        vec![Event::Key {
            key: Key::Y,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }],
    );
    {
        let lb = state.lightbox.as_ref().expect("lightbox open");
        assert!(lb.youtube_overlay);
        assert_eq!(lb.camera.zoom, 3.0);
        assert_eq!(lb.camera.pan, vec2(12.0, -8.0));
        assert_eq!(lb.asset_id, id_a);
    }

    // Stack step must keep overlay + locked zoom/pan.
    run_events(
        &mut state,
        &mut bridge,
        vec![Event::Key {
            key: Key::Tab,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }],
    );
    {
        let lb = state.lightbox.as_ref().expect("lightbox open");
        assert_eq!(lb.asset_id, id_b);
        assert!(lb.youtube_overlay);
        assert_eq!(lb.camera.zoom, 3.0);
        assert_eq!(lb.camera.pan, vec2(12.0, -8.0));
    }

    // Toggle off via `Y`.
    run_events(
        &mut state,
        &mut bridge,
        vec![Event::Key {
            key: Key::Y,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }],
    );
    assert!(!state.lightbox.as_ref().expect("open").youtube_overlay);

    // Re-enable then Escape closes lightbox and clears overlay session state.
    state.apply_command(StudioCommand::ToggleYoutubeOverlay, &mut bridge);
    assert!(state.lightbox.as_ref().expect("open").youtube_overlay);
    run_events(
        &mut state,
        &mut bridge,
        vec![Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }],
    );
    assert!(state.lightbox.is_none());
}
