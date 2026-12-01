//! PhotoCraft detection / download / save-back tests.
//! Mock editor launch uses a POSIX shell script, so the executable end-to-end path is Unix-only.

#![cfg(unix)]

use std::fs;
use std::io::{Cursor, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use craft_keymap::Platform;
use egui::{Context, Pos2, RawInput, Rect, vec2};
use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tl_core::config::{AppConfig, EditorSettings};
use tl_core::editor::{
    EditorSource, PHOTOCRAFT_LATEST_RELEASE_API, ReleaseFetchOutcome, detect_editor_with,
    expand_args_template, fetch_latest_photocraft_release,
};
use tl_core::preview::PreviewTier;
use tl_core::sidecar::Sidecar;
use tl_gui::{EngineBridge, StudioCommand, StudioShell, StudioState};

fn write_png(path: &Path, r: u8, g: u8, b: u8) {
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

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut s = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    s
}

struct MockReleaseServer {
    base_url: String,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockReleaseServer {
    fn start(routes: Vec<(String, String, Vec<u8>)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local_addr");
        listener.set_nonblocking(true).expect("set_nonblocking");
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            while !stop_flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let mut buf = [0_u8; 4096];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let req_path = req
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .unwrap_or("/");
                        if let Some((_, content_type, body)) =
                            routes.iter().find(|(p, _, _)| p == req_path)
                        {
                            let header = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(header.as_bytes());
                            let _ = stream.write_all(body);
                        } else {
                            let body = b"Not Found";
                            let header = format!(
                                "HTTP/1.1 404 Not Found\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(header.as_bytes());
                            let _ = stream.write_all(body);
                        }
                        let _ = stream.flush();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            base_url: format!("http://127.0.0.1:{}", addr.port()),
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for MockReleaseServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn render_frame(ctx: &Context, state: &mut StudioState, bridge: &mut EngineBridge) {
    let raw = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0))),
        ..Default::default()
    };
    let mut out = ctx.run_ui(raw, |ui| {
        StudioShell::show(ui, state, bridge);
    });
    out.textures_delta.clear();
}

#[test]
fn photocraft_detection_priority_custom_args_sha256_download_tampered_control_and_save_back() {
    let tmp = if Path::new("/var/tmp").is_dir() {
        tempfile::Builder::new()
            .prefix("tl-editor-")
            .tempdir_in("/var/tmp")
            .expect("tempdir")
    } else {
        TempDir::new().expect("tempdir")
    };

    // 1. Auto-detection strict priority: custom -> configured photocraft -> PATH -> OS install -> None
    let bin_custom = tmp.path().join("custom_ed");
    let bin_pc_cfg = tmp.path().join("pc_cfg");
    let path_dir = tmp.path().join("path_bin");
    fs::create_dir_all(&path_dir).expect("mkdir path_bin");
    let bin_pc_path = path_dir.join("photocraft");
    let bin_pc_os = tmp.path().join("os_photocraft");
    for p in [&bin_custom, &bin_pc_cfg, &bin_pc_path, &bin_pc_os] {
        fs::write(p, b"#!/bin/sh\n").expect("write stub bin");
    }

    let s_all = EditorSettings {
        photocraft_path: Some(bin_pc_cfg.clone()),
        custom_editor_path: Some(bin_custom.clone()),
        custom_editor_args: vec!["--flag".to_owned(), "{file}".to_owned()],
    };
    let d1 = detect_editor_with(
        &s_all,
        Some(path_dir.as_os_str()),
        std::slice::from_ref(&bin_pc_os),
    )
    .expect("custom");
    assert_eq!(d1.source, EditorSource::CustomConfigured);
    assert_eq!(d1.executable, bin_custom);

    let s_pc_cfg = EditorSettings {
        photocraft_path: Some(bin_pc_cfg.clone()),
        custom_editor_path: None,
        custom_editor_args: vec!["{file}".to_owned()],
    };
    let d2 = detect_editor_with(
        &s_pc_cfg,
        Some(path_dir.as_os_str()),
        std::slice::from_ref(&bin_pc_os),
    )
    .expect("pc cfg");
    assert_eq!(d2.source, EditorSource::PhotoCraftConfigured);
    assert_eq!(d2.executable, bin_pc_cfg);

    let s_none = EditorSettings::default();
    let d3 = detect_editor_with(
        &s_none,
        Some(path_dir.as_os_str()),
        std::slice::from_ref(&bin_pc_os),
    )
    .expect("pc path");
    assert_eq!(d3.source, EditorSource::PhotoCraftPath);
    assert_eq!(d3.executable, bin_pc_path);

    let d4 = detect_editor_with(&s_none, None, std::slice::from_ref(&bin_pc_os)).expect("pc os");
    assert_eq!(d4.source, EditorSource::PhotoCraftOsInstall);
    assert_eq!(d4.executable, bin_pc_os);

    assert!(detect_editor_with(&s_none, None, &[]).is_none());

    // Shell-free CLI template expansion
    let expanded = expand_args_template(
        &[
            "--open".to_owned(),
            "{file}".to_owned(),
            "--mode=edit".to_owned(),
        ],
        Path::new("/tmp/my;file$(id).png"),
    );
    assert_eq!(
        expanded,
        vec!["--open", "/tmp/my;file$(id).png", "--mode=edit"]
    );

    // 2. Tampered SHA-256 Known-Bad Control (Gate 4) via local loopback mock HTTP server
    let payload = b"#!/bin/sh\necho photocraft-stub\n".to_vec();
    let valid_sha = sha256_hex(&payload);
    let tampered_sha = "0000000000000000000000000000000000000000000000000000000000000000";

    let asset_name = format!(
        "photocraft-{}-{}.bin",
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    let server = MockReleaseServer::start(vec![
        (
            "/releases/tampered".to_owned(),
            "application/json".to_owned(),
            serde_json::json!({
                "tag_name": "v0.9.9-test",
                "html_url": "https://github.com/storytold/photocraft/releases",
                "assets": [{
                    "name": asset_name,
                    "browser_download_url": "PLACEHOLDER",
                    "digest": format!("sha256:{tampered_sha}")
                }]
            })
            .to_string()
            .into_bytes(),
        ),
        (
            "/releases/valid".to_owned(),
            "application/json".to_owned(),
            serde_json::json!({
                "tag_name": "v1.0.0-test",
                "html_url": "https://github.com/storytold/photocraft/releases",
                "assets": [{
                    "name": asset_name,
                    "browser_download_url": "PLACEHOLDER",
                    "digest": format!("sha256:{valid_sha}")
                }]
            })
            .to_string()
            .into_bytes(),
        ),
        (
            "/download/photocraft".to_owned(),
            "application/octet-stream".to_owned(),
            payload.clone(),
        ),
    ]);
    // Restart server with exact download URL pointing to its own loopback port.
    let port_base = server.base_url.clone();
    drop(server);

    // Bind fresh server knowing its port via a tiny closure? Use /releases/tampered with relative?
    // Even simpler: serve SHA256SUMS + payload from a dedicated server that knows its port!
    let _ = port_base;
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback 2");
    let port = listener.local_addr().expect("addr").port();
    let base = format!("http://127.0.0.1:{port}");
    let dl_url = format!("{base}/download/photocraft");
    let tampered_json = serde_json::json!({
        "tag_name": "v0.9.9-test",
        "html_url": "https://github.com/storytold/photocraft/releases",
        "assets": [{
            "name": asset_name,
            "browser_download_url": dl_url,
            "digest": format!("sha256:{tampered_sha}")
        }]
    })
    .to_string()
    .into_bytes();
    let valid_json = serde_json::json!({
        "tag_name": "v1.0.0-test",
        "html_url": "https://github.com/storytold/photocraft/releases",
        "assets": [{
            "name": asset_name,
            "browser_download_url": dl_url,
            "digest": format!("sha256:{valid_sha}")
        }]
    })
    .to_string()
    .into_bytes();

    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    listener.set_nonblocking(true).expect("nonblocking");
    let srv_handle = thread::spawn(move || {
        while !stop_flag.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let mut buf = [0_u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let req_path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let (ct, body): (&str, &[u8]) = match req_path {
                        "/releases/tampered" => ("application/json", &tampered_json),
                        "/releases/valid" => ("application/json", &valid_json),
                        "/download/photocraft" => ("application/octet-stream", &payload),
                        _ => ("text/plain", b"not found"),
                    };
                    let status = if matches!(
                        req_path,
                        "/releases/tampered" | "/releases/valid" | "/download/photocraft"
                    ) {
                        "200 OK"
                    } else {
                        "404 Not Found"
                    };
                    let hdr = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(hdr.as_bytes());
                    let _ = stream.write_all(body);
                    let _ = stream.flush();
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    let cfg = tmp.path().join("cfg");
    let lib = tmp.path().join("lib");
    fs::create_dir_all(&lib).expect("mkdir lib");
    let hero = lib.join("hero.png");
    write_png(&hero, 180, 50, 50);

    let mut bridge = EngineBridge::open(Some(cfg)).expect("open bridge");
    bridge.add_and_import_root(&lib).expect("import root");
    let mut state = StudioState::from_bridge(&bridge, Platform::Linux, None);
    let ctx = Context::default();
    let hero_id = state.assets[0].asset_id;

    // Tampered SHA-256 download must abort, delete all temp files, and leave config.json unchanged!
    state.photocraft_release_endpoint = format!("{base}/releases/tampered");
    state.apply_command(StudioCommand::DownloadPhotoCraft, &mut bridge);
    assert!(
        state
            .error_banner
            .as_deref()
            .is_some_and(|e| e.contains("SHA-256 checksum mismatch")),
        "tampered checksum must surface SHA-256 mismatch error: {:?}",
        state.error_banner
    );
    let left_over_files: Vec<PathBuf> = fs::read_dir(&state.photocraft_install_dir)
        .ok()
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    assert!(
        left_over_files.is_empty(),
        "tampered download must delete all temp bytes: {left_over_files:?}"
    );
    let cfg_after_tampered = AppConfig::load_or_create(bridge.paths()).expect("load config");
    assert!(
        cfg_after_tampered.editor.photocraft_path.is_none(),
        "tampered download must not register photocraft_path in config.json"
    );

    // Valid SHA-256 download must install executable and register config.json
    state.apply_command(StudioCommand::DismissErrorBanner, &mut bridge);
    state.photocraft_release_endpoint = format!("{base}/releases/valid");
    state.apply_command(StudioCommand::DownloadPhotoCraft, &mut bridge);
    assert!(state.error_banner.is_none(), "valid download must succeed");
    let cfg_after_valid = AppConfig::load_or_create(bridge.paths()).expect("load config");
    let installed_path = cfg_after_valid
        .editor
        .photocraft_path
        .expect("photocraft_path registered");
    assert!(installed_path.is_file());

    stop.store(true, Ordering::Relaxed);
    let _ = srv_handle.join();

    // 3. Custom Editor Preferences + Live Save-Back Loop (BLAKE3 + preview cache refresh)
    // Pre-populate disk preview cache for old hero hash
    let old_detail = bridge
        .db()
        .get_asset_detail(hero_id, false, false)
        .expect("detail");
    let old_hash = old_detail.renditions[0].blake3;
    let disk_cache = state.previews.disk_cache().cloned().expect("disk cache");
    let old_cached = disk_cache
        .get_or_generate(&hero, &old_hash.as_hex(), PreviewTier::Grid)
        .expect("seed old preview");
    assert!(old_cached.path.is_file());

    // Create mock external editor script that overwrites {file} with a new valid PNG
    let replacement_png = tmp.path().join("replacement.png");
    write_png(&replacement_png, 40, 210, 180);
    let mock_editor = tmp.path().join("mock_editor.sh");
    fs::write(
        &mock_editor,
        format!(
            "#!/bin/sh\ncp {:?} \"$2\"\n",
            replacement_png.to_string_lossy()
        ),
    )
    .expect("write mock editor");
    fs::set_permissions(&mock_editor, fs::Permissions::from_mode(0o755)).expect("chmod");

    state.apply_command(
        StudioCommand::SaveEditorSettings(EditorSettings {
            photocraft_path: Some(installed_path),
            custom_editor_path: Some(mock_editor.clone()),
            custom_editor_args: vec!["--edit".to_owned(), "{file}".to_owned()],
        }),
        &mut bridge,
    );
    // Render preferences & missing dialog path cleanly
    state.preferences_open = true;
    render_frame(&ctx, &mut state, &mut bridge);
    state.preferences_open = false;

    // Launch external editor -> script overwrites hero.png -> live watcher refreshes BLAKE3 & invalidates preview
    state.apply_command(StudioCommand::EditExternally(hero_id), &mut bridge);
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(3) {
        state.poll_background_events(&mut bridge);
        let cur = bridge
            .db()
            .get_asset_detail(hero_id, false, false)
            .expect("detail");
        if cur.renditions[0].blake3 != old_hash {
            break;
        }
        thread::sleep(Duration::from_millis(40));
    }

    let new_detail = bridge
        .db()
        .get_asset_detail(hero_id, false, false)
        .expect("detail");
    let new_hash = new_detail.renditions[0].blake3;
    assert_ne!(
        new_hash, old_hash,
        "external editor save-back must update BLAKE3 in SQLite"
    );
    // Verify sidecar was also updated with the new BLAKE3
    let sidecar = Sidecar::read(&lib.join("hero.tl.json")).expect("read sidecar");
    if let Sidecar::Asset(asset) = sidecar {
        assert_eq!(asset.renditions[0].blake3, new_hash);
    } else {
        panic!("expected asset sidecar");
    }
    // Old preview file must have been invalidated; generating fresh preview produces new hash path
    assert!(
        !old_cached.path.exists(),
        "stale cached preview must be invalidated on save-back"
    );
    let new_cached = disk_cache
        .get_or_generate(&hero, &new_hash.as_hex(), PreviewTier::Grid)
        .expect("regen preview");
    assert!(new_cached.path.is_file());
    assert_ne!(new_cached.path, old_cached.path);
}

#[test]
#[ignore = "M1 external qualification: live network check against storytold/photocraft/releases"]
fn live_photocraft_release_qualification() {
    let outcome = fetch_latest_photocraft_release(PHOTOCRAFT_LATEST_RELEASE_API)
        .expect("live GitHub Releases API check must succeed or return graceful 404 outcome");
    println!("LIVE_PHOTOCRAFT_QUALIFICATION={outcome:?}");
    match outcome {
        ReleaseFetchOutcome::ReleaseFound {
            tag_name,
            html_url,
            asset_count,
            matched_asset,
        } => {
            assert!(!tag_name.is_empty());
            assert!(html_url.starts_with("https://"));
            println!(
                "tag={tag_name} html_url={html_url} assets={asset_count} matched={matched_asset:?}"
            );
        }
        ReleaseFetchOutcome::NoReleasesPublished {
            http_status,
            releases_url,
        } => {
            assert_eq!(http_status, 404);
            assert!(releases_url.contains("storytold/photocraft/releases"));
            println!("graceful_no_releases status={http_status} url={releases_url}");
        }
    }
}
