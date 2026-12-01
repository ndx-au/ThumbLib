use std::collections::BTreeMap;
use std::fs;
use std::time::{Duration, Instant};

use image::{Rgb, RgbImage};
use serde_json::json;
use tl_core::config::{AppConfig, AppPaths};
use tl_core::domain::{CustomFieldDef, CustomFieldType, TagNamespace};
use tl_core::storage::LibraryDb;
use tl_core::test_support::disk_tempdir;
use tl_daemon::{
    AssetMutationRequest, BatchAssetMutationRequest, CreateStackRequest, DaemonClient,
    DaemonEventKind, ImportRequest, NoteAddition, OpsRequest, PatchStackRequest, SseNotification,
    SseSubscriber, TagPatch, start_daemon,
};

fn write_png(path: &std::path::Path, w: u32, h: u32, color: [u8; 3]) {
    let img = RgbImage::from_pixel(w, h, Rgb(color));
    img.save(path).expect("save png");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn all_12_rest_and_sse_endpoints_over_http_and_unix_socket() {
    let tmp = disk_tempdir().expect("disk tempdir");
    let cfg = tmp.path().join("cfg");
    let root = tmp.path().join("lib");
    fs::create_dir_all(&root).expect("create root");
    write_png(&root.join("alpha.png"), 640, 360, [20, 140, 240]);
    write_png(&root.join("beta.png"), 640, 360, [240, 100, 30]);

    let paths = AppPaths::resolve(Some(cfg)).expect("resolve paths");
    let mut config = AppConfig::load_or_create(&paths).expect("config");
    config.daemon.watcher_debounce_ms = 50;
    config.save(&paths).expect("save config");

    // Define a custom field schema in SQLite before daemon start.
    {
        let db = LibraryDb::open(&paths).expect("open db");
        db.define_custom_field(
            &paths,
            &CustomFieldDef {
                key: "episode".to_owned(),
                label: "Episode".to_owned(),
                field_type: CustomFieldType::Text,
                options: Vec::new(),
                sort_order: 1,
            },
        )
        .expect("define field");
    }

    let handle = start_daemon(paths.clone(), config, Some("127.0.0.1:0"))
        .await
        .expect("start daemon");
    let http_client = DaemonClient::new_http(handle.bind_addr().to_string(), handle.token());

    #[cfg(unix)]
    let unix_client = DaemonClient::new_unix(
        handle.ipc_socket().expect("unix socket").clone(),
        handle.token(),
    );

    // Subscribe to /v1/events SSE before mutating.
    let sse = SseSubscriber::start(paths.clone());
    let mut connected = false;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if let Some(SseNotification::Connected { .. }) =
            sse.recv_timeout(Duration::from_millis(100))
        {
            connected = true;
            break;
        }
    }
    assert!(connected, "SSE subscriber must connect cleanly");

    // 1. GET /v1/health (HTTP + Unix socket)
    let hc = http_client.clone();
    let health_http = tokio::task::spawn_blocking(move || hc.health())
        .await
        .expect("join")
        .expect("health http");
    assert_eq!(health_http.status, "ok");
    assert!(health_http.db_ok);

    #[cfg(unix)]
    {
        let uc = unix_client.clone();
        let health_unix = tokio::task::spawn_blocking(move || uc.health())
            .await
            .expect("join")
            .expect("health unix");
        assert_eq!(health_unix.pid, health_http.pid);
    }

    // 10. POST /v1/import (register_root + scan)
    let hc = http_client.clone();
    let root_for_import = root.clone();
    let imp = tokio::task::spawn_blocking(move || {
        hc.import_folder(&ImportRequest {
            folder: root_for_import,
            parse_xmp: false,
            dry_run: false,
            register_root: true,
            root_label: Some("Main".to_owned()),
        })
    })
    .await
    .expect("join")
    .expect("POST /v1/import");
    assert_eq!(imp.assets_created, 2);

    // 3. GET /v1/folders
    let hc = http_client.clone();
    let folders = tokio::task::spawn_blocking(move || hc.folders())
        .await
        .expect("join")
        .expect("GET /v1/folders");
    assert_eq!(folders.roots.len(), 1);
    assert!(!folders.folders.is_empty());

    // 4. GET /v1/assets (with fields projection)
    let hc = http_client.clone();
    let list_val = tokio::task::spawn_blocking(move || {
        hc.list_assets("fields=asset_id,stem,primary_path&limit=10")
    })
    .await
    .expect("join")
    .expect("GET /v1/assets");
    let assets_arr = list_val["assets"].as_array().expect("assets array");
    assert_eq!(assets_arr.len(), 2);
    assert_eq!(assets_arr[0].as_object().expect("obj").len(), 3);
    let id_a = assets_arr[0]["asset_id"].as_str().expect("id_a").to_owned();
    let id_b = assets_arr[1]["asset_id"].as_str().expect("id_b").to_owned();

    // 5. GET /v1/assets/{id}
    let hc = http_client.clone();
    let id_a_clone = id_a.clone();
    let detail_a = tokio::task::spawn_blocking(move || hc.get_asset(&id_a_clone, true, true))
        .await
        .expect("join")
        .expect("GET /v1/assets/{id}");
    assert_eq!(detail_a.asset_id.to_string(), id_a);

    // 6. PATCH /v1/assets/{id} (over Unix socket on Unix, HTTP otherwise)
    let patch_t0 = Instant::now();
    #[cfg(unix)]
    let patch_client = unix_client.clone();
    #[cfg(not(unix))]
    let patch_client = http_client.clone();
    let id_a_clone = id_a.clone();
    let patched = tokio::task::spawn_blocking(move || {
        let mut cf = BTreeMap::new();
        cf.insert("episode".to_owned(), json!("EP42"));
        patch_client.patch_asset(
            &id_a_clone,
            &AssetMutationRequest {
                state: Some("candidate".to_owned()),
                add_tags: vec![
                    TagPatch {
                        namespace: TagNamespace::User,
                        value: "neon".to_owned(),
                    },
                    TagPatch {
                        namespace: TagNamespace::Collection,
                        value: "YouTube".to_owned(),
                    },
                ],
                custom_fields: cf,
                add_notes: vec![NoteAddition {
                    author: "agent:test".to_owned(),
                    body: "strong contrast".to_owned(),
                }],
                ..Default::default()
            },
        )
    })
    .await
    .expect("join")
    .expect("PATCH /v1/assets/{id}");
    assert_eq!(patched.state.as_deref(), Some("candidate"));
    assert!(patched.tags.user.contains(&"neon".to_owned()));

    // 12. Verify SSE delivered events within 500 ms.
    let mut saw_added = false;
    let mut saw_updated = false;
    let mut updated_latency = None;
    let sse_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < sse_deadline && !(saw_added && saw_updated) {
        if let Some(SseNotification::Event(ev)) = sse.recv_timeout(Duration::from_millis(50)) {
            match ev.kind {
                DaemonEventKind::AssetAdded => saw_added = true,
                DaemonEventKind::MetadataUpdated => {
                    if ev.asset_id.as_deref() == Some(id_a.as_str()) {
                        saw_updated = true;
                        updated_latency = Some(patch_t0.elapsed());
                    }
                }
                DaemonEventKind::ConflictDetected => {}
            }
        }
    }
    assert!(saw_added, "SSE must deliver asset_added");
    assert!(saw_updated, "SSE must deliver metadata_updated");
    assert!(
        updated_latency.expect("latency") < Duration::from_millis(500),
        "SSE delivery exceeded 500 ms: {:?}",
        updated_latency
    );

    // 7. POST /v1/assets/batch
    let hc = http_client.clone();
    let batch_ids = vec![id_a.clone(), id_b.clone()];
    let batch_res = tokio::task::spawn_blocking(move || {
        hc.batch_assets(&BatchAssetMutationRequest {
            asset_ids: batch_ids,
            mutation: AssetMutationRequest {
                add_tags: vec![TagPatch {
                    namespace: TagNamespace::User,
                    value: "batch-ok".to_owned(),
                }],
                ..Default::default()
            },
        })
    })
    .await
    .expect("join")
    .expect("POST /v1/assets/batch");
    assert_eq!(batch_res["updated_count"], 2);

    // 2. GET /v1/taxonomy
    let hc = http_client.clone();
    let taxonomy = tokio::task::spawn_blocking(move || hc.taxonomy())
        .await
        .expect("join")
        .expect("GET /v1/taxonomy");
    assert!(taxonomy.states.iter().any(|t| t.name == "candidate"));
    assert!(taxonomy.collections.iter().any(|t| t.name == "YouTube"));
    assert!(taxonomy.user_tags.iter().any(|t| t.name == "batch-ok"));
    assert!(taxonomy.custom_fields.iter().any(|f| f.key == "episode"));

    // 8. GET /v1/assets/{id}/preview?tier=grid & medium (valid WebP bytes)
    let hc = http_client.clone();
    let id_a_clone = id_a.clone();
    let (grid_bytes, med_bytes) = tokio::task::spawn_blocking(move || {
        let g = hc.get_preview_bytes(&id_a_clone, "grid")?;
        let m = hc.get_preview_bytes(&id_a_clone, "medium")?;
        Ok::<_, tl_daemon::DaemonError>((g, m))
    })
    .await
    .expect("join")
    .expect("GET /v1/assets/{id}/preview");
    assert!(grid_bytes.starts_with(b"RIFF") && &grid_bytes[8..12] == b"WEBP");
    assert!(med_bytes.starts_with(b"RIFF") && &med_bytes[8..12] == b"WEBP");

    // 9. POST /v1/stacks & PATCH /v1/stacks/{id}
    let hc = http_client.clone();
    let id_a_clone = id_a.clone();
    let id_b_clone = id_b.clone();
    let stack = tokio::task::spawn_blocking(move || {
        let mut labels = BTreeMap::new();
        labels.insert(id_a_clone.clone(), "Concept A".to_owned());
        labels.insert(id_b_clone.clone(), "Concept B".to_owned());
        let mut parents = BTreeMap::new();
        parents.insert(id_b_clone.clone(), id_a_clone.clone());
        hc.create_stack(&CreateStackRequest {
            asset_ids: vec![id_a_clone.clone(), id_b_clone.clone()],
            title: Some("AB Test".to_owned()),
            slug: Some("ab_test".to_owned()),
            cover_asset_id: Some(id_a_clone),
            variant_labels: labels,
            parent_links: parents,
        })
    })
    .await
    .expect("join")
    .expect("POST /v1/stacks");
    assert_eq!(stack.members.len(), 2);

    let hc = http_client.clone();
    let stack_id_str = stack.stack_id.to_string();
    let id_b_clone = id_b.clone();
    let patched_stack = tokio::task::spawn_blocking(move || {
        hc.patch_stack(
            &stack_id_str,
            &PatchStackRequest {
                cover_asset_id: Some(id_b_clone),
                ..Default::default()
            },
        )
    })
    .await
    .expect("join")
    .expect("PATCH /v1/stacks/{id}");
    assert_eq!(
        patched_stack["cover_asset_id"].as_str(),
        Some(id_b.as_str())
    );

    // 11. POST /v1/ops (convert to WebP sibling rendition)
    let hc = http_client.clone();
    let id_a_clone = id_a.clone();
    let op_res = tokio::task::spawn_blocking(move || {
        hc.run_op(&OpsRequest::Convert {
            target: id_a_clone,
            format: "webp".to_owned(),
            quality: 80,
            strip_metadata: true,
            max_kb: Some(2000),
            output_mode: Some("sibling".to_owned()),
            no_trash: false,
        })
    })
    .await
    .expect("join")
    .expect("POST /v1/ops");
    assert_eq!(op_res["format"].as_str(), Some("webp"));
    assert!(op_res["output_bytes"].as_u64().expect("bytes") <= 2_000_000);

    // Concurrent stress test: 16 parallel HTTP PATCHes + live file creation -> zero SQLITE_BUSY.
    let mut joins = Vec::new();
    for i in 0..16u32 {
        let hc = http_client.clone();
        let target = id_a.clone();
        joins.push(tokio::task::spawn_blocking(move || {
            hc.patch_asset(
                &target,
                &AssetMutationRequest {
                    add_tags: vec![TagPatch {
                        namespace: TagNamespace::User,
                        value: format!("stress-{i:02}"),
                    }],
                    ..Default::default()
                },
            )
        }));
    }
    write_png(&root.join("gamma_live.png"), 128, 128, [30, 220, 90]);
    for j in joins {
        j.await.expect("join").expect("zero SQLITE_BUSY HTTP write");
    }

    drop(sse);
    handle.shutdown().await.expect("shutdown");
}
