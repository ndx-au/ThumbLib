use std::fs;
use std::time::{Duration, Instant};

use craft_keymap::Platform;
use image::{Rgb, RgbImage};
use tl_core::config::{AppConfig, AppPaths};
use tl_core::domain::TagNamespace;
use tl_core::import::{ImportOptions, import_folder};
use tl_core::storage::LibraryDb;
use tl_daemon::{AssetMutationRequest, DaemonClient, TagPatch, start_daemon};
use tl_gui::{EngineBridge, EngineMode, StudioState};

fn write_png(path: &std::path::Path, color: [u8; 3]) {
    let img = RgbImage::from_pixel(64, 64, Rgb(color));
    img.save(path).expect("save png");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gui_attaches_to_daemon_receives_sse_under_500ms_and_recovers_after_restart() {
    let tmp = tempfile::tempdir_in("/var/tmp").expect("tempdir in /var/tmp");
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

    // 2. Start daemon #1 and attach GUI bridge + StudioState.
    let handle1 = start_daemon(paths.clone(), config.clone(), Some("127.0.0.1:0"))
        .await
        .expect("start daemon 1");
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
    let client1 = DaemonClient::new_http(handle1.bind_addr().to_string(), handle1.token());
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

    // 4. Known-bad control: terminate daemon #1 abruptly -> GUI transitions cleanly to
    //    DaemonDisconnected without panicking or losing UI selection state.
    handle1.shutdown().await.expect("stop daemon 1");

    let mut saw_disconnected = false;
    let disc_deadline = Instant::now() + Duration::from_secs(3);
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
        "GUI must transition cleanly to DaemonDisconnected with non-blocking status banner"
    );
    assert!(
        state.selected_ids.contains(&asset_id),
        "GUI must preserve UI selection state across daemon disconnect"
    );

    // 5. Restart daemon #2 -> GUI automatically reconnects and resyncs new edits!
    let handle2 = start_daemon(paths.clone(), config, Some("127.0.0.1:0"))
        .await
        .expect("restart daemon 2");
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
    let rec_deadline = Instant::now() + Duration::from_secs(3);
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
        "GUI must automatically reconnect and resync after daemon restart"
    );
    assert!(state.selected_ids.contains(&asset_id));

    drop(bridge);
    handle2.shutdown().await.expect("shutdown daemon 2");
}
