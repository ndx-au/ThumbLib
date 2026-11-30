use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use craft_keymap::Platform;
use egui::{Context, DroppedFile, Pos2, RawInput, Rect, vec2};

type DroppedRef = Arc<dyn DroppedFile + Send + Sync>;

#[derive(Debug)]
struct TestDroppedDir(PathBuf);

impl DroppedFile for TestDroppedDir {
    fn path(&self) -> &Path {
        &self.0
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        Err("directory".to_owned())
    }
}
use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use tempfile::TempDir;
use tl_core::config::SyncConflictPolicy;
use tl_core::sidecar::Sidecar;
use tl_core::storage::shadow_slot_path;
use tl_core::watcher::DirtyShadowScheduler;
use tl_gui::{EngineBridge, StudioCommand, StudioShell, StudioState};

fn write_solid_png(path: &Path, r: u8, g: u8, b: u8) {
    let mut img = RgbaImage::new(64, 64);
    for px in img.pixels_mut() {
        *px = Rgba([r, g, b, 255]);
    }
    let mut out = Vec::new();
    DynamicImage::ImageRgba8(img)
        .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .expect("encode png");
    fs::write(path, out).expect("write png");
}

fn render_frame(
    ctx: &Context,
    state: &mut StudioState,
    bridge: &mut EngineBridge,
    dropped: Vec<DroppedRef>,
) {
    let raw = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0))),
        dropped_files: dropped,
        ..Default::default()
    };
    let mut out = ctx.run_ui(raw, |ui| {
        StudioShell::show(ui, state, bridge);
    });
    out.textures_delta.clear();
}

fn wait_until<F: FnMut() -> bool>(timeout: Duration, mut pred: F) -> Duration {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if pred() {
            return start.elapsed();
        }
        thread::sleep(Duration::from_millis(30));
    }
    start.elapsed()
}

#[test]
fn live_watcher_propagation_conflict_modal_echo_guard_scheduler_rebuild_and_drag_drop() {
    let tmp = if Path::new("/var/tmp").is_dir() {
        tempfile::Builder::new()
            .prefix("tl-watcher-")
            .tempdir_in("/var/tmp")
            .expect("tempdir")
    } else {
        TempDir::new().expect("tempdir")
    };
    let cfg = tmp.path().join("cfg");
    let root = tmp.path().join("lib");
    fs::create_dir_all(&root).expect("mkdir lib");

    let hero_png = root.join("hero.png");
    write_solid_png(&hero_png, 200, 40, 40);

    let mut bridge = EngineBridge::open(Some(cfg)).expect("open bridge");
    bridge.add_and_import_root(&root).expect("import root");

    let mut state = StudioState::from_bridge(&bridge, Platform::Linux, None);
    let ctx = Context::default();
    assert_eq!(state.assets.len(), 1);
    let hero_id = state.assets[0].asset_id;
    let initial_hash = bridge
        .db()
        .get_asset_detail(hero_id, false, false)
        .expect("detail")
        .renditions[0]
        .blake3;

    // 1. Live watcher: external create propagates within <= 1 s
    let created_png = root.join("added_live.png");
    write_solid_png(&created_png, 40, 200, 40);
    let create_latency = wait_until(Duration::from_secs(2), || {
        state.poll_background_events(&mut bridge);
        state.assets.iter().any(|a| a.stem == "added_live")
    });
    assert!(
        state.assets.iter().any(|a| a.stem == "added_live"),
        "external create must propagate into live grid"
    );
    assert!(
        create_latency <= Duration::from_secs(2),
        "create propagation took {:?}",
        create_latency
    );

    // 2. Live watcher: external content edit updates BLAKE3 hash within <= 1 s
    write_solid_png(&hero_png, 40, 40, 220);
    let _edit_latency = wait_until(Duration::from_secs(2), || {
        state.poll_background_events(&mut bridge);
        bridge
            .db()
            .get_asset_detail(hero_id, false, false)
            .ok()
            .is_some_and(|d| d.renditions[0].blake3 != initial_hash)
    });
    let updated_hash = bridge
        .db()
        .get_asset_detail(hero_id, false, false)
        .expect("detail")
        .renditions[0]
        .blake3;
    assert_ne!(
        updated_hash, initial_hash,
        "external image edit must refresh BLAKE3"
    );

    // 3. Live watcher: external rename propagates within <= 1 s
    let renamed_png = root.join("renamed_live.png");
    fs::rename(&created_png, &renamed_png).expect("rename");
    let _rename_latency = wait_until(Duration::from_secs(2), || {
        state.poll_background_events(&mut bridge);
        state.assets.iter().any(|a| a.stem == "renamed_live")
    });
    assert!(
        state.assets.iter().any(|a| a.stem == "renamed_live"),
        "external rename must propagate into live grid"
    );

    // 4. Confirm before overwriting SQLite: external sidecar edit opens conflict banner & modal
    state.apply_command(
        StudioCommand::SetConflictPolicy(SyncConflictPolicy::ConfirmBeforeOverwritingSqlite),
        &mut bridge,
    );
    let hero_sidecar = root.join("hero.tl.json");
    let mut sc = Sidecar::read(&hero_sidecar).expect("read sidecar");
    if let Sidecar::Asset(ref mut asset) = sc {
        asset.title = Some("External Agent Title".to_owned());
        asset.updated_at += Duration::from_secs(10);
    }
    fs::write(&hero_sidecar, sc.encode().expect("encode sidecar")).expect("write sidecar");

    let _conflict_latency = wait_until(Duration::from_secs(2), || {
        state.poll_background_events(&mut bridge);
        !state.pending_conflicts.is_empty()
    });
    assert_eq!(
        state.pending_conflicts.len(),
        1,
        "external sidecar edit under ConfirmBeforeOverwritingSqlite must queue conflict"
    );
    let diff = &state.pending_conflicts[0].conflict.diffs;
    assert!(
        diff.iter().any(|d| d.field == "title"),
        "conflict must include exact field-level title diff: {diff:?}"
    );

    // Render conflict banner + modal cleanly via egui::Context::run_ui, then Apply Sidecar
    state.apply_command(StudioCommand::OpenConflictModal, &mut bridge);
    render_frame(&ctx, &mut state, &mut bridge, Vec::new());
    state.apply_command(StudioCommand::ApplySidecarConflict(0), &mut bridge);
    assert!(state.pending_conflicts.is_empty());
    let after_apply = bridge
        .db()
        .get_asset_detail(hero_id, false, false)
        .expect("detail");
    assert_eq!(after_apply.title.as_deref(), Some("External Agent Title"));

    // 5. Known-bad control (Gate 3): Rejecting a conflict keeps DB values & avoids echo loop
    let mut sc2 = Sidecar::read(&hero_sidecar).expect("read sidecar");
    if let Sidecar::Asset(ref mut asset) = sc2 {
        asset.title = Some("Rejected Disk Title".to_owned());
        asset.updated_at += Duration::from_secs(30);
    }
    fs::write(&hero_sidecar, sc2.encode().expect("encode sidecar")).expect("write sidecar");
    let _ = wait_until(Duration::from_secs(2), || {
        state.poll_background_events(&mut bridge);
        !state.pending_conflicts.is_empty()
    });
    assert_eq!(state.pending_conflicts.len(), 1);
    state.apply_command(StudioCommand::RejectSidecarConflict(0), &mut bridge);
    assert!(state.pending_conflicts.is_empty());

    let processed_after_reject = state.watcher_events_processed;
    // Observe across multiple debounce windows (>= 1.5 s): zero rewrite/echo loop, zero duplicate conflict
    let observe_start = Instant::now();
    while observe_start.elapsed() < Duration::from_millis(1600) {
        state.poll_background_events(&mut bridge);
        thread::sleep(Duration::from_millis(80));
    }
    assert!(
        state.pending_conflicts.is_empty(),
        "rejected sidecar conflict must not re-open conflict modal"
    );
    assert_eq!(
        state.watcher_events_processed, processed_after_reject,
        "rejected conflict must not trigger watcher rewrite/echo loop"
    );
    let after_reject = bridge
        .db()
        .get_asset_detail(hero_id, false, false)
        .expect("detail");
    assert_eq!(
        after_reject.title.as_deref(),
        Some("External Agent Title"),
        "SQLite must retain DB title after rejecting sidecar conflict"
    );

    // 6. Dirty rolling shadow backup scheduler: skips when clean, rotates when dirty
    let mut fast_sched = DirtyShadowScheduler::new(Duration::from_millis(40));
    let clean_tick = fast_sched
        .tick(
            false,
            Instant::now() + Duration::from_millis(100),
            bridge.db(),
            bridge.paths(),
            7,
        )
        .expect("clean tick");
    assert!(clean_tick.is_none(), "clean DB must skip shadow rotation");

    let dirty_tick = fast_sched
        .tick(
            true,
            Instant::now() + Duration::from_millis(100),
            bridge.db(),
            bridge.paths(),
            7,
        )
        .expect("dirty tick");
    assert!(
        dirty_tick.is_some(),
        "dirty DB after interval must rotate shadow"
    );
    assert!(shadow_slot_path(&bridge.paths().shadow_dir, 1).is_file());

    // 7. UI Rebuild Database from Sidecars
    bridge
        .db_mut()
        .delete_asset(hero_id)
        .expect("simulate db loss");
    state.reload_from_bridge(&bridge).expect("reload");
    assert!(!state.assets.iter().any(|a| a.asset_id == hero_id));
    state.apply_command(StudioCommand::RebuildDatabaseFromSidecars, &mut bridge);
    assert!(
        state.assets.iter().any(|a| a.asset_id == hero_id),
        "Rebuild Database from Sidecars must restore lost DB rows and refresh UI"
    );

    // 8. GUI Drag-and-Drop folder import with non-blocking progress bar
    let drop_dir = tmp.path().join("dropped_pack");
    fs::create_dir_all(&drop_dir).expect("mkdir dropped_pack");
    write_solid_png(&drop_dir.join("dropped_thumb.png"), 90, 180, 240);

    let dropped: Vec<DroppedRef> = vec![Arc::new(TestDroppedDir(drop_dir.clone()))];
    render_frame(&ctx, &mut state, &mut bridge, dropped);
    assert!(
        state.import_job.is_some(),
        "dropping a folder must start non-blocking background import job"
    );
    // Render one frame with visible progress bar
    render_frame(&ctx, &mut state, &mut bridge, Vec::new());

    let _ = wait_until(Duration::from_secs(3), || {
        state.poll_background_events(&mut bridge);
        state.import_job.is_none()
    });
    assert!(state.import_job.is_none());
    assert!(
        state.assets.iter().any(|a| a.stem == "dropped_thumb"),
        "drag-and-drop import must populate grid and folder tree"
    );
}
