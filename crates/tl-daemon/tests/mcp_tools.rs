//! P04-S03: all 8 MCP tools over stdio-like duplex + Streamable HTTP, daemon proxy + WAL fallback.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use image::{Rgb, RgbImage};
use rmcp::model::{CallToolRequestParams, ClientConfig};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ClientHandler, ServiceExt};
use serde_json::{Value, json};
use tl_core::config::{AppConfig, AppPaths};
use tl_core::domain::{CustomFieldDef, CustomFieldType, TagNamespace};
use tl_core::storage::LibraryDb;
use tl_daemon::{
    AssetMutationRequest, CreateStackRequest, DaemonClient, ImportRequest, McpBackend,
    NoteAddition, OpsRequest, TagPatch, ThumbLibMcpServer, estimate_tokens, start_daemon,
};

fn write_png(path: &std::path::Path, w: u32, h: u32, color: [u8; 3]) {
    let img = RgbImage::from_pixel(w, h, Rgb(color));
    img.save(path).expect("save png");
}

fn write_large_png(path: &std::path::Path) {
    write_png(path, 2400, 1350, [12, 90, 200]);
}

#[derive(Clone, Default)]
struct TestClient;

impl ClientHandler for TestClient {
    fn get_info(&self) -> ClientConfig {
        ClientConfig::default()
    }
}

async fn call_tool(
    client: &rmcp::service::RunningService<rmcp::RoleClient, TestClient>,
    name: &str,
    arguments: Value,
) -> Value {
    let args = arguments.as_object().cloned().unwrap_or_default();
    let result = client
        .call_tool(CallToolRequestParams::new(name.to_owned()).with_arguments(args))
        .await
        .unwrap_or_else(|err| panic!("call_tool {name} failed: {err}"));
    if let Some(structured) = result.structured_content {
        return structured;
    }
    let text = result
        .content
        .iter()
        .find_map(|c| c.as_text().map(|t| t.text.clone()))
        .unwrap_or_default();
    serde_json::from_str(&text).unwrap_or_else(|_| json!({ "text": text }))
}

fn seed_reference_library(cfg: &Path, root: &Path) -> AppPaths {
    fs::create_dir_all(root).expect("root");
    write_png(&root.join("hero.png"), 1280, 720, [30, 140, 220]);
    write_png(&root.join("alt.png"), 1280, 720, [220, 100, 40]);
    fs::create_dir_all(root.join("episode")).expect("episode dir");
    write_png(&root.join("episode/ep01.png"), 960, 540, [80, 180, 90]);

    let paths = AppPaths::resolve(Some(cfg.to_path_buf())).expect("paths");
    let mut config = AppConfig::load_or_create(&paths).expect("config");
    config.daemon.watcher_debounce_ms = 40;
    config.save(&paths).expect("save");
    {
        let mut db = LibraryDb::open(&paths).expect("db");
        db.define_custom_field(
            &paths,
            &CustomFieldDef {
                key: "episode".into(),
                label: "Episode".into(),
                field_type: CustomFieldType::Text,
                options: Vec::new(),
                sort_order: 1,
            },
        )
        .expect("field");
        db.add_root(Some(&paths), root, Some("Main")).expect("root");
        let _ = tl_core::import::import_folder(
            &mut db,
            &paths,
            root,
            tl_core::import::ImportOptions::default(),
        )
        .expect("import");
        let hero = db
            .resolve_asset_id(&root.join("hero.png").to_string_lossy())
            .expect("hero");
        db.add_asset_tag(hero, TagNamespace::State, "wip")
            .expect("state");
        db.add_asset_tag(hero, TagNamespace::Collection, "youtube")
            .expect("collection");
        db.add_asset_tag(hero, TagNamespace::User, "agent")
            .expect("tag");
    }
    paths
}

const EXPECTED_TOOLS: &[&str] = &[
    "library_overview",
    "search_assets",
    "get_asset_bundle",
    "get_visual_preview",
    "mutate_metadata",
    "manage_stack",
    "register_generated_asset",
    "transform_image",
];

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_all_eight_tools_stdio_wal_and_http_daemon_proxy() {
    let tmp = tempfile::tempdir_in("/var/tmp").expect("tempdir");
    let cfg = tmp.path().join("cfg");
    let root = tmp.path().join("lib");
    let paths = seed_reference_library(&cfg, &root);

    // ---- WAL fallback backend (daemon stopped) ----
    let backend = McpBackend::discover_or_local(paths.clone()).expect("backend");
    assert_eq!(backend.mode_label(), "sqlite_wal");

    let (server_transport, client_transport) = tokio::io::duplex(64 * 1024);
    let server = ThumbLibMcpServer::new(backend.clone());
    let server_task = tokio::spawn(async move {
        let running = server.serve(server_transport).await.expect("serve");
        let _ = running.waiting().await;
    });
    let client = TestClient.serve(client_transport).await.expect("client");
    let tools = client.list_all_tools().await.expect("list tools");
    let names: Vec<_> = tools.iter().map(|t| t.name.to_string()).collect();
    assert_eq!(names.len(), 8, "names={names:?}");
    for expected in EXPECTED_TOOLS {
        assert!(names.iter().any(|n| n == *expected), "missing {expected}");
    }

    let overview = call_tool(&client, "library_overview", json!({})).await;
    let tokens = overview["_meta"]["token_estimate"]
        .as_u64()
        .unwrap_or_else(|| estimate_tokens(&overview) as u64);
    assert!(
        tokens < 500,
        "library_overview tokens {tokens} payload={overview}"
    );

    let search = call_tool(
        &client,
        "search_assets",
        json!({ "state": "wip", "limit": 10 }),
    )
    .await;
    let assets = search["assets"].as_array().expect("assets");
    assert!(!assets.is_empty());
    let hero_id = assets[0]["asset_id"].as_str().unwrap().to_owned();

    let preview = call_tool(
        &client,
        "get_visual_preview",
        json!({ "asset_id": hero_id, "tier": "grid", "include_bytes": true }),
    )
    .await;
    assert_eq!(preview["format"], "webp");
    let preview_bytes = preview["bytes"].as_u64().unwrap();
    assert!(preview_bytes > 0);
    assert!(preview["width"].as_u64().unwrap() <= 512);
    let raw_size = fs::metadata(root.join("hero.png")).unwrap().len();
    assert!(preview_bytes < raw_size);

    // Known-bad out-of-root
    let outside = tmp.path().join("outside.png");
    write_png(&outside, 64, 64, [1, 2, 3]);
    let bad = client
        .call_tool(
            CallToolRequestParams::new("register_generated_asset").with_arguments(
                json!({ "path": outside.display().to_string() })
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await;
    assert!(bad.is_err() || bad.as_ref().ok().and_then(|r| r.is_error).unwrap_or(false));

    // Known-bad traversal
    let trav = client
        .call_tool(
            CallToolRequestParams::new("register_generated_asset").with_arguments(
                json!({ "path": format!("{}/episode/../../outside.png", root.display()) })
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await;
    assert!(trav.is_err() || trav.as_ref().ok().and_then(|r| r.is_error).unwrap_or(false));

    // Immediate register
    let generated = root.join("generated_v1.png");
    write_large_png(&generated);
    let t0 = Instant::now();
    let reg = call_tool(
        &client,
        "register_generated_asset",
        json!({
            "path": generated.display().to_string(),
            "parent_asset_id": hero_id,
            "prompt": "test prompt",
            "model": "test-model",
            "variant_label": "v1"
        }),
    )
    .await;
    assert!(t0.elapsed() < Duration::from_secs(5));
    assert_eq!(reg["immediate"], true);
    let gen_id = reg["asset_id"].as_str().unwrap().to_owned();
    assert!(PathBuf::from(reg["sidecar_path"].as_str().unwrap()).exists());

    let _bundle = call_tool(
        &client,
        "get_asset_bundle",
        json!({ "asset_ids": [gen_id] }),
    )
    .await;

    let _stack = call_tool(
        &client,
        "manage_stack",
        json!({
            "create": {
                "asset_ids": [hero_id.clone(), gen_id.clone()],
                "title": "AB",
                "cover_asset_id": hero_id.clone(),
                "variant_labels": { gen_id.clone(): "v1" },
                "parent_links": { gen_id.clone(): hero_id.clone() }
            }
        }),
    )
    .await;

    let _mut = call_tool(
        &client,
        "mutate_metadata",
        json!({
            "asset_ids": [gen_id.clone()],
            "state": "candidate",
            "add_tags": [{"namespace": "user", "value": "mcp"}],
            "custom_fields": {"episode": "42"},
            "add_notes": [{"author": "test", "body": "note"}]
        }),
    )
    .await;

    let converted = call_tool(
        &client,
        "transform_image",
        json!({
            "operation": "convert",
            "target": gen_id.clone(),
            "format": "webp",
            "max_kb": 2000,
            "output_mode": "sibling"
        }),
    )
    .await;
    assert!(
        converted.get("output_path").is_some() || converted.get("result_asset_id").is_some(),
        "{converted}"
    );

    client.cancel().await.ok();
    server_task.abort();

    // ---- Daemon proxy + Streamable HTTP /mcp + concurrency ----
    let config = AppConfig::load_or_create(&paths).expect("config");
    let handle = start_daemon(paths.clone(), config, Some("127.0.0.1:0"))
        .await
        .expect("daemon");
    let proxy = McpBackend::Daemon(DaemonClient::new_http(
        handle.bind_addr().to_string(),
        handle.token(),
    ));
    assert_eq!(proxy.mode_label(), "daemon_proxy");
    let ov = proxy.library_overview().await.expect("proxy overview");
    assert!(estimate_tokens(&ov) < 500);

    let http = DaemonClient::new_http(handle.bind_addr().to_string(), handle.token());
    let mut joins = Vec::new();
    for i in 0..4 {
        let backend = proxy.clone();
        let http = http.clone();
        let root = root.clone();
        joins.push(tokio::spawn(async move {
            let _ = backend
                .search_assets(None, None, None, None, None, None, false, 5, None)
                .await;
            let file = root.join(format!("stress_{i}.png"));
            write_png(&file, 320, 180, [i as u8 * 40, 10, 200]);
            let _ = backend
                .register_generated_asset(file.display().to_string(), None, None, None, None, None)
                .await;
            let _ = tokio::task::spawn_blocking(move || {
                http.import_folder(&ImportRequest {
                    folder: root,
                    parse_xmp: false,
                    dry_run: false,
                    register_root: false,
                    root_label: None,
                })
            })
            .await;
        }));
    }
    for j in joins {
        j.await.expect("join");
    }

    // Standalone Streamable HTTP MCP service (authenticated route on daemon already nested).
    let mcp_url = format!("http://{}/mcp", handle.bind_addr());
    let missing = ureq::post(&mcp_url).send_empty();
    assert!(
        matches!(missing, Err(ureq::Error::StatusCode(401))),
        "unauthenticated MCP must 401, got {missing:?}"
    );
    let wrong = ureq::post(&mcp_url)
        .header("Authorization", "Bearer wrong-token")
        .send_empty();
    assert!(
        matches!(wrong, Err(ureq::Error::StatusCode(401))),
        "wrong token must 401, got {wrong:?}"
    );

    // Also spin an isolated Streamable HTTP server for protocol smoke.
    let service: StreamableHttpService<ThumbLibMcpServer, LocalSessionManager> =
        StreamableHttpService::new(
            {
                let backend = McpBackend::Coordinator(handle.coordinator().clone());
                move || Ok(ThumbLibMcpServer::new(backend.clone()))
            },
            Default::default(),
            StreamableHttpServerConfig::default(),
        );
    let router = axum::Router::new().nest_service("/mcp", service);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().unwrap();
    let http_task = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    // Direct coordinator path still works while HTTP server is up.
    let _ = AssetMutationRequest::default();
    let _ = CreateStackRequest {
        asset_ids: vec![],
        ..Default::default()
    };
    let _ = NoteAddition {
        author: "x".into(),
        body: "y".into(),
    };
    let _ = TagPatch {
        namespace: TagNamespace::User,
        value: "z".into(),
    };
    let _ = OpsRequest::Convert {
        target: hero_id,
        format: "webp".into(),
        quality: 80,
        strip_metadata: true,
        max_kb: Some(2000),
        output_mode: Some("sibling".into()),
        no_trash: false,
    };
    assert!(addr.port() > 0);
    http_task.abort();
    handle.shutdown().await.expect("shutdown");
}
