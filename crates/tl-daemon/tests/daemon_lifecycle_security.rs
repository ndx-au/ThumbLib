use std::fs;
use std::time::Duration;

use image::{Rgb, RgbImage};
use tl_core::config::{AppConfig, AppPaths, SyncConflictPolicy};
use tl_core::domain::TagNamespace;
use tl_core::import::{ImportOptions, import_folder};
use tl_core::stacks::write_through_asset;
use tl_core::storage::LibraryDb;
use tl_daemon::lifecycle::{DaemonPidInfo, write_pid_info};
use tl_daemon::{DaemonError, DaemonEventKind, start_daemon};

fn write_test_png(path: &std::path::Path, w: u32, h: u32, color: [u8; 3]) {
    let img = RgbImage::from_pixel(w, h, Rgb(color));
    img.save(path).expect("save png");
}

#[tokio::test]
async fn daemon_lifecycle_auth_and_non_loopback_controls() {
    let tmp = tempfile::tempdir_in("/var/tmp").expect("tempdir in /var/tmp");
    let config_dir = tmp.path().join("cfg");
    let paths = AppPaths::resolve(Some(config_dir.clone())).expect("resolve paths");
    let config = AppConfig::load_or_create(&paths).expect("load config");

    // Known-bad control 2: non-loopback bind addresses must be rejected before opening any socket.
    for bad_addr in [
        "0.0.0.0:47821",
        "[::]:47821",
        "192.168.1.99:47821",
        "localhost:47821",
    ] {
        let err = match start_daemon(paths.clone(), config.clone(), Some(bad_addr)).await {
            Ok(_) => panic!("non-loopback bind {bad_addr} must fail"),
            Err(e) => e,
        };
        assert!(
            matches!(err, DaemonError::InvalidBindAddress(_)),
            "expected InvalidBindAddress for {bad_addr}, got {err:?}"
        );
        assert!(
            !paths.daemon_pid.exists(),
            "failed startup must not write daemon.pid"
        );
    }

    // Stale PID crash recovery: simulate a crashed process PID + orphaned socket.
    write_pid_info(
        &paths,
        &DaemonPidInfo {
            pid: 999_999,
            bind_addr: "127.0.0.1:47821".to_owned(),
            ipc_socket: Some(paths.daemon_socket.display().to_string()),
            started_at: "2026-01-01T00:00:00Z".to_owned(),
            version: "0.1.0".to_owned(),
        },
    )
    .expect("write stale pid");
    fs::write(&paths.daemon_socket, b"stale").expect("write stale sock");

    // Start daemon on ephemeral loopback port.
    let handle = start_daemon(paths.clone(), config, Some("127.0.0.1:0"))
        .await
        .expect("start daemon after stale PID cleanup");
    assert!(handle.bind_addr().ip().is_loopback());
    assert!(paths.daemon_pid.exists());
    assert!(paths.daemon_token.exists());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(&paths.daemon_token)
            .expect("token metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "daemon.token must have 0600 permissions");
        assert!(handle.ipc_socket().is_some());
    }

    let url = format!("http://{}/v1/health", handle.bind_addr());

    // Known-bad control 1a: missing Authorization header -> 401 Unauthorized.
    let url_no_auth = url.clone();
    let status_no_auth =
        tokio::task::spawn_blocking(move || match ureq::get(&url_no_auth).call() {
            Ok(resp) => resp.status().as_u16(),
            Err(ureq::Error::StatusCode(code)) => code,
            Err(err) => panic!("unexpected transport error: {err}"),
        })
        .await
        .expect("join");
    assert_eq!(status_no_auth, 401);

    // Known-bad control 1b: wrong bearer token -> 401 Unauthorized.
    let url_bad_auth = url.clone();
    let status_bad_auth = tokio::task::spawn_blocking(move || {
        match ureq::get(&url_bad_auth)
            .header("Authorization", "Bearer definitely-wrong-token")
            .call()
        {
            Ok(resp) => resp.status().as_u16(),
            Err(ureq::Error::StatusCode(code)) => code,
            Err(err) => panic!("unexpected transport error: {err}"),
        }
    })
    .await
    .expect("join");
    assert_eq!(status_bad_auth, 401);

    // Passing case: valid token from daemon.token -> 200 OK.
    let bind_str = handle.bind_addr().to_string();
    let token = handle.token().to_owned();
    let health =
        tokio::task::spawn_blocking(move || tl_daemon::fetch_health_http(&bind_str, &token))
            .await
            .expect("join")
            .expect("valid health response");
    assert_eq!(health.status, "ok");
    assert!(health.db_ok);

    // Mark coordinator dirty so shutdown flushes a rolling shadow backup.
    handle
        .coordinator()
        .run(|ctx| {
            ctx.mark_dirty();
            Ok(())
        })
        .await
        .expect("mark dirty");

    let shadow_report = handle.shutdown().await.expect("clean shutdown");
    assert!(
        shadow_report.is_some(),
        "dirty daemon shutdown should flush rolling shadow backup"
    );
    assert!(!paths.daemon_pid.exists(), "daemon.pid must be removed");
    assert!(!paths.daemon_socket.exists(), "daemon.sock must be removed");
}

#[tokio::test]
async fn single_writer_coordinator_serializes_concurrent_writes_and_watcher_events() {
    let tmp = tempfile::tempdir_in("/var/tmp").expect("tempdir in /var/tmp");
    let config_dir = tmp.path().join("cfg");
    let root_dir = tmp.path().join("root");
    fs::create_dir_all(&root_dir).expect("create root");
    write_test_png(&root_dir.join("seed.png"), 64, 64, [20, 120, 220]);

    let paths = AppPaths::resolve(Some(config_dir)).expect("resolve paths");
    let mut config = AppConfig::load_or_create(&paths).expect("load config");
    config.conflict_policy = SyncConflictPolicy::ConfirmBeforeOverwritingSqlite;
    config.daemon.watcher_debounce_ms = 50;
    config.save(&paths).expect("save config");

    // Seed one root and asset before starting the daemon.
    let asset_id = {
        let mut db = LibraryDb::open(&paths).expect("open db");
        db.add_root(Some(&paths), &root_dir, Some("Main"))
            .expect("add root");
        let imp =
            import_folder(&mut db, &paths, &root_dir, ImportOptions::default()).expect("import");
        assert_eq!(imp.assets_created, 1);
        db.query_assets(&Default::default())
            .expect("query")
            .first()
            .expect("seed asset")
            .asset_id
    };

    let handle = start_daemon(paths.clone(), config, Some("127.0.0.1:0"))
        .await
        .expect("start daemon");
    let mut rx = handle.events().subscribe();

    // Fan out 24 concurrent metadata writes through the single-writer coordinator.
    let mut joins = Vec::new();
    for i in 0..24u32 {
        let coord = handle.coordinator().clone();
        joins.push(tokio::spawn(async move {
            coord
                .run(move |ctx| {
                    ctx.db
                        .add_asset_tag(asset_id, TagNamespace::User, &format!("tag-{i:02}"))?;
                    let _updated_at = write_through_asset(ctx.db, asset_id)?;
                    let detail = ctx.db.get_asset_detail(asset_id, false, false)?;
                    ctx.record_internal_write(&detail.sidecar_path);
                    ctx.mark_dirty();
                    ctx.events.publish(
                        DaemonEventKind::MetadataUpdated,
                        Some(asset_id.to_string()),
                        None,
                        Some(detail.sidecar_path.display().to_string()),
                        Some(format!("added tag-{i:02}")),
                    );
                    Ok(())
                })
                .await
        }));
    }
    for j in joins {
        j.await.expect("join").expect("zero SQLITE_BUSY write");
    }

    // Trigger live watcher by dropping a new PNG into the watched root.
    write_test_png(&root_dir.join("live_added.png"), 48, 48, [220, 40, 40]);

    let mut saw_metadata_updated = false;
    let mut saw_asset_added = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline && !(saw_metadata_updated && saw_asset_added) {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
            match ev.kind {
                DaemonEventKind::MetadataUpdated => saw_metadata_updated = true,
                DaemonEventKind::AssetAdded => saw_asset_added = true,
                DaemonEventKind::ConflictDetected => {}
            }
        }
    }
    assert!(saw_metadata_updated, "must receive metadata_updated event");
    assert!(
        saw_asset_added,
        "must receive live watcher asset_added event"
    );

    // Verify all 24 tags + newly watched asset are persisted cleanly.
    let (tag_count, total_assets) = handle
        .coordinator()
        .run(move |ctx| {
            let detail = ctx.db.get_asset_detail(asset_id, false, false)?;
            let total = ctx.db.query_assets(&Default::default())?.len();
            Ok((detail.tags.user.len(), total))
        })
        .await
        .expect("read final state");
    assert_eq!(tag_count, 24);
    assert_eq!(total_assets, 2);

    handle.shutdown().await.expect("shutdown");
}
