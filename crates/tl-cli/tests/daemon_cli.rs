use std::process::Command;

use serde_json::Value;
use tl_core::test_support::disk_tempdir;

fn tl_bin() -> &'static str {
    env!("CARGO_BIN_EXE_tl")
}

#[test]
fn cli_daemon_start_status_stop_and_non_loopback_rejection() {
    let tmp = disk_tempdir().expect("disk tempdir");
    let cfg = tmp.path().join("cfg");

    // Known-bad control: non-loopback bind address fails fast with structured error.
    let bad = Command::new(tl_bin())
        .args([
            "--config-dir",
            cfg.to_str().expect("utf8"),
            "--json",
            "daemon",
            "start",
            "--bind",
            "0.0.0.0:47821",
        ])
        .output()
        .expect("run bad daemon start");
    assert!(!bad.status.success(), "0.0.0.0 bind must fail");
    let err_json: Value =
        serde_json::from_slice(&bad.stderr).expect("structured JSON error on stderr");
    assert_eq!(err_json["error"], "invalid_bind_address");

    // Status before start -> running: false.
    let stopped = Command::new(tl_bin())
        .args([
            "--config-dir",
            cfg.to_str().expect("utf8"),
            "--json",
            "daemon",
            "status",
        ])
        .output()
        .expect("run status");
    assert!(stopped.status.success());
    let stopped_json: Value = serde_json::from_slice(&stopped.stdout).expect("status json");
    assert_eq!(stopped_json["running"], false);

    // Start daemon on ephemeral loopback port.
    let start = Command::new(tl_bin())
        .args([
            "--config-dir",
            cfg.to_str().expect("utf8"),
            "--json",
            "daemon",
            "start",
            "--bind",
            "127.0.0.1:0",
        ])
        .output()
        .expect("run start");
    assert!(
        start.status.success(),
        "daemon start failed: {}",
        String::from_utf8_lossy(&start.stderr)
    );
    let start_json: Value = serde_json::from_slice(&start.stdout).expect("start json");
    assert_eq!(start_json["running"], true);
    assert_eq!(start_json["db_ok"], true);
    assert!(start_json["pid"].as_u64().is_some());

    // Status with --fields projection.
    let status = Command::new(tl_bin())
        .args([
            "--config-dir",
            cfg.to_str().expect("utf8"),
            "--json",
            "--fields",
            "running,pid,bind_addr,db_ok",
            "daemon",
            "status",
        ])
        .output()
        .expect("run status");
    assert!(status.status.success());
    let status_json: Value = serde_json::from_slice(&status.stdout).expect("status json");
    let obj = status_json.as_object().expect("json object");
    assert_eq!(obj.len(), 4);
    assert_eq!(obj["running"], true);
    assert_eq!(obj["db_ok"], true);

    // Stop daemon cleanly.
    let stop = Command::new(tl_bin())
        .args([
            "--config-dir",
            cfg.to_str().expect("utf8"),
            "--json",
            "daemon",
            "stop",
        ])
        .output()
        .expect("run stop");
    assert!(
        stop.status.success(),
        "daemon stop failed: {}",
        String::from_utf8_lossy(&stop.stderr)
    );
    let stop_json: Value = serde_json::from_slice(&stop.stdout).expect("stop json");
    assert_eq!(stop_json["stopped"], true);
    assert!(!cfg.join("daemon.pid").exists());
    assert!(!cfg.join("daemon.sock").exists());
}
