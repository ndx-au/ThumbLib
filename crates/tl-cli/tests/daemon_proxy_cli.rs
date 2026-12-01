use std::fs;
use std::process::Command;

use serde_json::Value;
use tl_core::test_support::disk_tempdir;

fn tl_bin() -> &'static str {
    env!("CARGO_BIN_EXE_tl")
}

fn write_tiny_png(path: &std::path::Path) {
    // 1x1 valid PNG
    const PNG_1X1: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00,
        0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    fs::write(path, PNG_1X1).expect("write png");
}

#[test]
fn cli_proxies_through_running_daemon_and_matches_standalone_fallback() {
    let tmp = disk_tempdir().expect("disk tempdir");
    let cfg = tmp.path().join("cfg");
    let root = tmp.path().join("root");
    fs::create_dir_all(&root).expect("mkdir");
    write_tiny_png(&root.join("hero.png"));

    let cfg_s = cfg.to_str().expect("utf8");
    let root_s = root.to_str().expect("utf8");

    // Seed root & import in standalone mode (daemon stopped).
    assert!(
        Command::new(tl_bin())
            .args(["--config-dir", cfg_s, "roots", "add", root_s])
            .status()
            .expect("roots add")
            .success()
    );
    assert!(
        Command::new(tl_bin())
            .args(["--config-dir", cfg_s, "import", root_s])
            .status()
            .expect("import")
            .success()
    );

    let standalone_query = Command::new(tl_bin())
        .args([
            "--config-dir",
            cfg_s,
            "--json",
            "--fields",
            "asset_id,stem,primary_path",
            "query",
        ])
        .output()
        .expect("standalone query");
    assert!(standalone_query.status.success());
    let standalone_json: Value =
        serde_json::from_slice(&standalone_query.stdout).expect("standalone json");
    let asset_id = standalone_json[0]["asset_id"]
        .as_str()
        .expect("asset_id")
        .to_owned();

    // Start daemon on ephemeral loopback port.
    let start = Command::new(tl_bin())
        .args([
            "--config-dir",
            cfg_s,
            "--json",
            "daemon",
            "start",
            "--bind",
            "127.0.0.1:0",
        ])
        .output()
        .expect("daemon start");
    assert!(start.status.success());

    // Query through running daemon (proxied) -> identical projected JSON!
    let proxied_query = Command::new(tl_bin())
        .args([
            "--config-dir",
            cfg_s,
            "--json",
            "--fields",
            "asset_id,stem,primary_path",
            "query",
        ])
        .output()
        .expect("proxied query");
    assert!(proxied_query.status.success());
    let proxied_json: Value = serde_json::from_slice(&proxied_query.stdout).expect("proxied json");
    assert_eq!(standalone_json, proxied_json);

    // Concurrent CLI tag mutations through running daemon -> zero SQLITE_BUSY!
    let handles: Vec<_> = (0..8)
        .map(|i| {
            let cfg_owned = cfg_s.to_owned();
            let id_owned = asset_id.clone();
            std::thread::spawn(move || {
                let out = Command::new(tl_bin())
                    .args([
                        "--config-dir",
                        &cfg_owned,
                        "--json",
                        "tag",
                        "add",
                        &id_owned,
                        "--type",
                        "user",
                        &format!("cli-tag-{i:02}"),
                    ])
                    .output()
                    .expect("cli tag add");
                assert!(
                    out.status.success(),
                    "concurrent CLI tag add failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
            })
        })
        .collect();
    for h in handles {
        h.join().expect("join");
    }

    // Verify all 8 tags persisted via proxied `tl info`.
    let info_out = Command::new(tl_bin())
        .args(["--config-dir", cfg_s, "--json", "info", &asset_id])
        .output()
        .expect("proxied info");
    assert!(info_out.status.success());
    let info_json: Value = serde_json::from_slice(&info_out.stdout).expect("info json");
    assert_eq!(info_json["tags"]["user"].as_array().expect("tags").len(), 8);

    // Stop daemon and verify standalone fallback still returns the exact same tags.
    assert!(
        Command::new(tl_bin())
            .args(["--config-dir", cfg_s, "daemon", "stop"])
            .status()
            .expect("daemon stop")
            .success()
    );
    let after_stop = Command::new(tl_bin())
        .args(["--config-dir", cfg_s, "--json", "info", &asset_id])
        .output()
        .expect("standalone info");
    assert!(after_stop.status.success());
    let after_json: Value = serde_json::from_slice(&after_stop.stdout).expect("after json");
    assert_eq!(
        after_json["tags"]["user"].as_array().expect("tags").len(),
        8
    );
}
