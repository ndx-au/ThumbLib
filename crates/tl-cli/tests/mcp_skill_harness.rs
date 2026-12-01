//! P04-S04: external MCP client harness smoke test for `skills/thumblib/SKILL.md`
//! over stdio (WAL + daemon proxy) and Streamable HTTP (authenticated daemon `/mcp`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use image::{Rgb, RgbImage};
use rmcp::model::{CallToolRequestParams, ClientConfig};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::TokioChildProcess;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::{ClientHandler, ServiceExt};
use serde_json::{Value, json};
use tl_core::config::{AppConfig, AppPaths};
use tl_core::domain::{CustomFieldDef, CustomFieldType, TagNamespace};
use tl_core::storage::LibraryDb;
use tl_core::test_support::disk_tempdir;
use tokio::process::Command;

fn write_png(path: &Path, w: u32, h: u32, color: [u8; 3]) {
    RgbImage::from_pixel(w, h, Rgb(color))
        .save(path)
        .expect("png");
}

fn write_large_png(path: &Path) {
    write_png(path, 2400, 1350, [40, 120, 200]);
}

#[derive(Clone, Default)]
struct HarnessClient;

impl ClientHandler for HarnessClient {
    fn get_info(&self) -> ClientConfig {
        ClientConfig::default()
    }
}

async fn call_tool(
    client: &rmcp::service::RunningService<rmcp::RoleClient, HarnessClient>,
    name: &str,
    arguments: Value,
) -> Value {
    let args = arguments.as_object().cloned().unwrap_or_default();
    let result = client
        .call_tool(CallToolRequestParams::new(name.to_owned()).with_arguments(args))
        .await
        .unwrap_or_else(|err| panic!("{name}: {err}"));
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

fn estimate_tokens(v: &Value) -> usize {
    serde_json::to_vec(v)
        .map(|b| b.len().div_ceil(4))
        .unwrap_or(0)
}

fn seed_library(cfg: &Path, root: &Path) -> AppPaths {
    fs::create_dir_all(root).unwrap();
    write_png(&root.join("hero.png"), 1600, 900, [20, 140, 220]);
    write_png(&root.join("alt.png"), 1280, 720, [200, 80, 40]);
    let paths = AppPaths::resolve(Some(cfg.to_path_buf())).unwrap();
    let mut config = AppConfig::load_or_create(&paths).unwrap();
    config.daemon.watcher_debounce_ms = 40;
    config.save(&paths).unwrap();
    {
        let mut db = LibraryDb::open(&paths).unwrap();
        db.define_custom_field(
            &paths,
            &CustomFieldDef {
                key: "episode".into(),
                label: "Episode".into(),
                field_type: CustomFieldType::Text,
                options: vec![],
                sort_order: 1,
            },
        )
        .unwrap();
        db.add_root(Some(&paths), root, Some("Main")).unwrap();
        tl_core::import::import_folder(
            &mut db,
            &paths,
            root,
            tl_core::import::ImportOptions::default(),
        )
        .unwrap();
        let hero = db
            .resolve_asset_id(&root.join("hero.png").to_string_lossy())
            .unwrap();
        db.add_asset_tag(hero, TagNamespace::State, "wip").unwrap();
        db.add_asset_tag(hero, TagNamespace::Collection, "youtube")
            .unwrap();
        db.add_asset_tag(hero, TagNamespace::User, "agent").unwrap();
    }
    paths
}

fn assert_portable_sidecar(path: &Path) {
    let raw = fs::read_to_string(path).unwrap_or_default();
    assert!(
        !raw.contains(".."),
        "sidecar must not contain .. : {}",
        path.display()
    );
    // Absolute Unix paths like "/home/..." should not appear as stored relative paths.
    // Allow schema-only strings; reject path-looking absolute segments in common keys by heuristic.
    if let Ok(v) = serde_json::from_str::<Value>(&raw) {
        let encoded = v.to_string();
        assert!(
            !encoded.contains("\"/home/") && !encoded.contains("\"/var/"),
            "sidecar should not embed absolute home/var paths: {}",
            path.display()
        );
    }
}

async fn run_skill_workflow(
    client: &rmcp::service::RunningService<rmcp::RoleClient, HarnessClient>,
    root: &Path,
    generated_name: &str,
) -> PathBuf {
    let overview = call_tool(client, "library_overview", json!({})).await;
    let tokens = overview["_meta"]["token_estimate"]
        .as_u64()
        .unwrap_or_else(|| estimate_tokens(&overview) as u64);
    assert!(tokens < 500, "overview tokens={tokens} payload={overview}");

    let search = call_tool(
        client,
        "search_assets",
        json!({ "text": "hero", "limit": 10 }),
    )
    .await;
    let assets = search["assets"]
        .as_array()
        .unwrap_or_else(|| panic!("search missing assets array: {search}"));
    assert!(
        !assets.is_empty(),
        "search_assets returned no hits: {search}; overview={overview}"
    );
    let hero_id = assets[0]["asset_id"]
        .as_str()
        .unwrap_or_else(|| panic!("missing asset_id: {search}"))
        .to_owned();

    let preview = call_tool(
        client,
        "get_visual_preview",
        json!({ "asset_id": hero_id, "tier": "grid", "include_bytes": false }),
    )
    .await;
    assert_eq!(preview["format"], "webp");
    assert!(preview["bytes"].as_u64().unwrap() > 0);

    let generated = root.join(generated_name);
    write_large_png(&generated);
    let reg = call_tool(
        client,
        "register_generated_asset",
        json!({
            "path": generated.display().to_string(),
            "prompt": "skill harness",
            "model": "test"
        }),
    )
    .await;
    let gen_id = reg["asset_id"].as_str().unwrap().to_owned();
    let sidecar = PathBuf::from(reg["sidecar_path"].as_str().unwrap());
    assert!(sidecar.exists());
    assert_portable_sidecar(&sidecar);

    // Prefer creating a fresh stack from the newly registered asset + an unstacked sibling.
    // If hero is already stacked from a prior pass, stack the new asset with `alt` instead.
    let alt_search = call_tool(
        client,
        "search_assets",
        json!({ "text": "alt", "limit": 5 }),
    )
    .await;
    let alt_id = alt_search["assets"][0]["asset_id"]
        .as_str()
        .unwrap_or(&hero_id)
        .to_owned();
    let hero_bundle = call_tool(
        client,
        "get_asset_bundle",
        json!({ "asset_ids": [hero_id.clone(), alt_id.clone(), gen_id.clone()] }),
    )
    .await;
    let pick_unstacked = |id: &str| -> bool {
        hero_bundle["assets"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|a| a["asset_id"] == id)
            .and_then(|a| a.get("stack_id"))
            .map(|s| s.is_null())
            .unwrap_or(true)
    };
    let partner = if pick_unstacked(&hero_id) {
        hero_id.clone()
    } else if pick_unstacked(&alt_id) {
        alt_id
    } else {
        // Last resort: still attempt with hero (test will surface a clear MCP error).
        hero_id.clone()
    };

    let stack = call_tool(
        client,
        "manage_stack",
        json!({
            "create": {
                "asset_ids": [partner.clone(), gen_id.clone()],
                "title": format!("SkillStack-{generated_name}"),
                "cover_asset_id": partner.clone(),
                "variant_labels": { gen_id.clone(): "gen" },
                "parent_links": { gen_id.clone(): partner.clone() }
            }
        }),
    )
    .await;
    assert!(
        stack.get("stack_id").is_some()
            || stack.get("id").is_some()
            || stack.get("members").is_some(),
        "manage_stack create failed: {stack}"
    );
    if let Some(stack_sidecar) = stack.get("sidecar_path").and_then(|v| v.as_str()) {
        assert_portable_sidecar(Path::new(stack_sidecar));
    }

    let _ = call_tool(
        client,
        "mutate_metadata",
        json!({
            "asset_ids": [gen_id.clone()],
            "state": "candidate",
            "add_tags": [
                {"namespace": "collection", "value": "youtube"},
                {"namespace": "user", "value": "skill"}
            ],
            "custom_fields": {"episode": "7"},
            "add_notes": [{"author": "harness", "body": "tagged"}]
        }),
    )
    .await;

    let converted = call_tool(
        client,
        "transform_image",
        json!({
            "operation": "convert",
            "target": gen_id,
            "format": "webp",
            "max_kb": 2000,
            "quality": 80,
            "output_mode": "sibling"
        }),
    )
    .await;
    let out = PathBuf::from(
        converted["output_path"]
            .as_str()
            .expect("output_path from transform_image"),
    );
    assert!(out.exists(), "missing export {}", out.display());
    let meta = fs::metadata(&out).unwrap();
    assert!(
        meta.len() <= 2_048_000,
        "YouTube WebP must be <= 2MB, got {} bytes",
        meta.len()
    );
    let bytes = fs::read(&out).unwrap();
    assert!(bytes.starts_with(b"RIFF") && bytes[8..12] == *b"WEBP");
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn skill_workflow_over_stdio_wal_and_daemon_http() {
    assert!(
        Path::new("skills/thumblib/SKILL.md").exists()
            || Path::new("../../skills/thumblib/SKILL.md").exists()
            || Path::new("../../../skills/thumblib/SKILL.md").exists(),
        "companion SKILL.md must be present in repo"
    );

    let tmp = disk_tempdir().expect("disk tempdir");
    let cfg = tmp.path().join("cfg");
    let root = tmp.path().join("lib");
    let paths = seed_library(&cfg, &root);
    let tl_bin = env!("CARGO_BIN_EXE_tl");

    // --- stdio / WAL fallback (daemon stopped) ---
    let mut cmd = Command::new(tl_bin);
    cmd.arg("--config-dir")
        .arg(&cfg)
        .arg("mcp")
        .arg("--transport")
        .arg("stdio")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let transport = TokioChildProcess::new(cmd).expect("spawn tl mcp stdio");
    let client = HarnessClient.serve(transport).await.expect("stdio client");
    let tools = client.list_all_tools().await.expect("tools");
    assert_eq!(tools.len(), 8);
    let _ = run_skill_workflow(&client, &root, "skill_generated_stdio.png").await;

    // Known-bad out-of-root via external client
    let outside = tmp.path().join("escape.png");
    write_png(&outside, 32, 32, [9, 9, 9]);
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
    assert!(bad.is_err() || bad.ok().and_then(|r| r.is_error).unwrap_or(false));
    client.cancel().await.ok();

    // --- daemon + Streamable HTTP auth known-bad + proxy stdio ---
    let config = AppConfig::load_or_create(&paths).unwrap();
    let handle = tl_daemon::start_daemon(paths.clone(), config, Some("127.0.0.1:0"))
        .await
        .expect("start daemon");

    let mcp_url = format!("http://{}/mcp", handle.bind_addr());
    let unauth = ureq::post(&mcp_url).send_empty();
    assert!(
        matches!(unauth, Err(ureq::Error::StatusCode(401))),
        "missing token => 401, got {unauth:?}"
    );
    let wrong = ureq::post(&mcp_url)
        .header("Authorization", "Bearer not-the-token")
        .send_empty();
    assert!(
        matches!(wrong, Err(ureq::Error::StatusCode(401))),
        "wrong token => 401, got {wrong:?}"
    );

    // stdio client while daemon running (proxy mode) — smoke overview only.
    let mut cmd2 = Command::new(tl_bin);
    cmd2.arg("--config-dir")
        .arg(&cfg)
        .arg("mcp")
        .arg("--transport")
        .arg("stdio");
    let transport2 = TokioChildProcess::new(cmd2).expect("spawn proxy mcp");
    let client2 = HarnessClient
        .serve(transport2)
        .await
        .expect("proxy stdio client");
    let overview = call_tool(&client2, "library_overview", json!({})).await;
    assert!(estimate_tokens(&overview) < 500);
    client2.cancel().await.ok();

    // SSE live events while mutating through authenticated Streamable HTTP MCP.
    let sse = tl_daemon::SseSubscriber::start(paths.clone());
    let mut connected = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        if let Some(tl_daemon::SseNotification::Connected { .. }) =
            sse.recv_timeout(Duration::from_millis(100))
        {
            connected = true;
            break;
        }
    }
    assert!(connected, "SSE must connect to daemon");

    // Full 7-step companion skill workflow over Streamable HTTP (daemon `/mcp`).
    let mut http_cfg = StreamableHttpClientTransportConfig::with_uri(mcp_url);
    http_cfg.auth_header = Some(handle.token().to_owned());
    let http_transport = StreamableHttpClientTransport::from_config(http_cfg);
    let http_client = HarnessClient
        .serve(http_transport)
        .await
        .expect("streamable http mcp client");
    let tools_http = http_client.list_all_tools().await.expect("http tools");
    assert_eq!(tools_http.len(), 8);
    let export = run_skill_workflow(&http_client, &root, "skill_generated_http.png").await;
    assert!(export.exists());

    // Observe at least one SSE notification after workflow mutations
    let mut saw_event = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        if let Some(tl_daemon::SseNotification::Event(_)) =
            sse.recv_timeout(Duration::from_millis(100))
        {
            saw_event = true;
            break;
        }
    }
    assert!(
        saw_event,
        "expected SSE event from Streamable HTTP MCP mutations"
    );

    http_client.cancel().await.ok();
    handle.shutdown().await.expect("shutdown");
}
