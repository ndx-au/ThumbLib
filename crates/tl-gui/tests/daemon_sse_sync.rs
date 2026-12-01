use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use craft_keymap::Platform;
use image::{Rgb, RgbImage};
use serde_json::Value;
use tl_core::config::{AppConfig, AppPaths};
use tl_core::domain::TagNamespace;
use tl_core::import::{ImportOptions, import_folder};
use tl_core::storage::LibraryDb;
use tl_core::test_support::disk_tempdir;
use tl_daemon::{AssetMutationRequest, DaemonClient, TagPatch, is_process_alive, start_daemon};
use tl_gui::{EngineBridge, EngineMode, StudioState};

fn write_png(path: &std::path::Path, color: [u8; 3]) {
    let img = RgbImage::from_pixel(64, 64, Rgb(color));
    img.save(path).expect("save png");
}

/// Locate the workspace `tl` binary so this GUI test can spawn a real OS daemon process
/// (required for a true SIGKILL known-bad control; in-process `start_daemon` shares the
/// test PID and cannot be hard-killed independently).
fn tl_bin() -> PathBuf {
    let target_root = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"));
    #[cfg(windows)]
    const BIN_NAME: &str = "tl.exe";
    #[cfg(not(windows))]
    const BIN_NAME: &str = "tl";
    for profile in ["debug", "release"] {
        let candidate = target_root.join(profile).join(BIN_NAME);
        if candidate.exists() {
            return candidate;
        }
    }
    panic!(
        "tl binary not found under {}; build with `cargo build -p tl-cli --bin tl` first",
        target_root.display()
    );
}

fn start_os_daemon(cfg: &Path, tl: &Path) -> (u32, String, String) {
    let output = Command::new(tl)
        .args([
            "--config-dir",
            cfg.to_str().expect("utf8 config dir"),
            "--json",
            "daemon",
            "start",
            "--bind",
            "127.0.0.1:0",
        ])
        .output()
        .expect("spawn tl daemon start");
    assert!(
        output.status.success(),
        "tl daemon start failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: Value = serde_json::from_slice(&output.stdout).expect("daemon start json");
    let pid = json["pid"].as_u64().expect("pid") as u32;
    let bind = json["bind_addr"].as_str().expect("bind_addr").to_owned();
    let token = fs::read_to_string(cfg.join("daemon.token"))
        .expect("read daemon.token")
        .trim()
        .to_owned();
    assert!(
        is_process_alive(pid),
        "daemon pid {pid} must be alive after start"
    );
    (pid, bind, token)
}

fn force_kill_pid(pid: u32) {
    #[cfg(unix)]
    {
        let status = Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status()
            .expect("kill -KILL");
        assert!(status.success(), "kill -KILL {pid} failed");
    }
    #[cfg(windows)]
    {
        let status = Command::new("taskkill")
            .args(["/F", "/PID", &pid.to_string()])
            .status()
            .expect("taskkill /F");
        assert!(status.success(), "taskkill /F /PID {pid} failed");
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if !is_process_alive(pid) {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("daemon pid {pid} still alive after forced kill");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gui_attaches_to_daemon_receives_sse_under_500ms_and_recovers_after_restart() {
    let tmp = disk_tempdir().expect("disk tempdir");
    let cfg = tmp.path().join("cfg");
    let root = tmp.path().join("lib");
    fs::create_dir_all(&root).expect("create root");
    write_png(&root.join("thumb_a.png"), [40, 180, 240]);

    let paths = AppPaths::resolve(Some(cfg.clone())).expect("resolve paths");
    let mut config = AppConfig::load_or_create(&paths).expect("config");
    config.daemon.watcher_debounce_ms = 50;
    config.save(&paths).expect("save config");

    // 1. Standalone fallback when no daemon is running.
    let asset_id = {
        let mut db = LibraryDb::open(&paths).expect("open db");
        db.add_root(Some(&paths), &root, Some("Main"))
            .expect("add root");
        import_folder(&mut db, &paths, &root, ImportOptions::default()).expect("import");
        db.query_assets(&Default::default())
            .expect("query")
            .first()
            .expect("asset")
            .asset_id
    };
    {
        let standalone_bridge = EngineBridge::open(Some(cfg.clone())).expect("open standalone");
        assert_eq!(standalone_bridge.mode(), EngineMode::Standalone);
    }

    // 2. Start daemon #1 as a real OS process and attach GUI bridge + StudioState.
    let tl = tl_bin();
    let (pid1, bind1, token1) = start_os_daemon(&cfg, &tl);
    let mut bridge = EngineBridge::open(Some(cfg.clone())).expect("open attached");
    assert_eq!(bridge.mode(), EngineMode::DaemonConnected);
    let mut state = StudioState::from_bridge(&bridge, Platform::Linux, None);
    assert!(
        state.watcher.is_none(),
        "GUI must delegate watching to daemon when attached"
    );

    // Wait briefly for SSE subscriber to connect.
    let connect_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < connect_deadline {
        state.poll_background_events(&mut bridge);
        if bridge.mode() == EngineMode::DaemonConnected {
            tokio::time::sleep(Duration::from_millis(25)).await;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // 3. Trigger external HTTP mutation -> GUI must update within 500 ms.
    let client1 = DaemonClient::new_http(bind1, token1);
    let t0 = Instant::now();
    let aid_str = asset_id.to_string();
    tokio::task::spawn_blocking(move || {
        client1.patch_asset(
            &aid_str,
            &AssetMutationRequest {
                add_tags: vec![TagPatch {
                    namespace: TagNamespace::User,
                    value: "sse-live".to_owned(),
                }],
                ..Default::default()
            },
        )
    })
    .await
    .expect("join")
    .expect("patch asset");

    let mut saw_live_tag = false;
    let mut observed_latency = Duration::from_secs(99);
    let sync_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < sync_deadline {
        state.poll_background_events(&mut bridge);
        if state.taxonomy_counts.iter().any(|t| t.name == "sse-live") {
            saw_live_tag = true;
            observed_latency = t0.elapsed();
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(
        saw_live_tag,
        "GUI must reflect external HTTP mutation via SSE"
    );
    assert!(
        observed_latency < Duration::from_millis(500),
        "GUI SSE sync latency {observed_latency:?} exceeded 500 ms"
    );

    // Preserve a user selection across daemon disconnect/restart.
    state.selected_ids.insert(asset_id);

    // 4. Known-bad control: SIGKILL daemon #1 abruptly -> GUI transitions cleanly to
    //    DaemonDisconnected without panicking or losing UI selection state.
    //    Leaves a stale daemon.pid / socket for restart recovery to clean up.
    force_kill_pid(pid1);
    assert!(
        paths.daemon_pid.exists(),
        "SIGKILL must leave a stale daemon.pid for recovery to exercise"
    );

    let mut saw_disconnected = false;
    let disc_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < disc_deadline {
        state.poll_background_events(&mut bridge);
        if bridge.mode() == EngineMode::DaemonDisconnected && state.daemon_status_banner.is_some() {
            saw_disconnected = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        saw_disconnected,
        "GUI must transition cleanly to DaemonDisconnected with non-blocking status banner after SIGKILL"
    );
    assert!(
        state.selected_ids.contains(&asset_id),
        "GUI must preserve UI selection state across daemon disconnect"
    );

    // 5. Restart daemon #2 (stale PID/socket cleaned) -> GUI automatically reconnects and resyncs.
    let handle2 = start_daemon(paths.clone(), config, Some("127.0.0.1:0"))
        .await
        .expect("restart daemon 2 after SIGKILL stale cleanup");
    let client2 = DaemonClient::new_http(handle2.bind_addr().to_string(), handle2.token());
    let aid_str = asset_id.to_string();
    tokio::task::spawn_blocking(move || {
        client2.patch_asset(
            &aid_str,
            &AssetMutationRequest {
                add_tags: vec![TagPatch {
                    namespace: TagNamespace::User,
                    value: "post-reconnect".to_owned(),
                }],
                ..Default::default()
            },
        )
    })
    .await
    .expect("join")
    .expect("patch after restart");

    let mut reconnected_and_synced = false;
    let rec_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < rec_deadline {
        state.poll_background_events(&mut bridge);
        if bridge.mode() == EngineMode::DaemonConnected
            && state.daemon_status_banner.is_none()
            && state
                .taxonomy_counts
                .iter()
                .any(|t| t.name == "post-reconnect")
        {
            reconnected_and_synced = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        reconnected_and_synced,
        "GUI must automatically reconnect and resync after daemon SIGKILL + restart"
    );
    assert!(state.selected_ids.contains(&asset_id));

    drop(bridge);
    handle2.shutdown().await.expect("shutdown daemon 2");
}
