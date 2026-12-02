use std::fs;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;
use tl_core::test_support::disk_tempdir;

const HARNESS_TIMEOUT: Duration = Duration::from_secs(15);

fn run_daemon(config: &Path, arguments: &[&str]) -> (ExitStatus, Value, Duration) {
    // File-backed logs cannot hold the harness open if a detached child
    // inherits a handle. Reap a timed-out command before returning.
    let stdout_path = config.join("test-stdout");
    let stderr_path = config.join("test-stderr");
    let out = fs::File::create(&stdout_path).expect("create stdout");
    let err = fs::File::create(&stderr_path).expect("create stderr");
    let start = Instant::now();
    let mut child = Command::new(env!("CARGO_BIN_EXE_tl"))
        .arg("--config-dir")
        .arg(config)
        .args(["--json", "daemon"])
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .spawn()
        .expect("start CLI command");
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll CLI process") {
            break status;
        }
        if start.elapsed() >= HARNESS_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            panic!("tl daemon {arguments:?} exceeded {HARNESS_TIMEOUT:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let path = if status.success() {
        stdout_path
    } else {
        stderr_path
    };
    let bytes = fs::read(path).expect("read command output");
    let value = serde_json::from_slice(&bytes).unwrap_or_else(|err| {
        panic!(
            "tl daemon {arguments:?}: {err}\n{}",
            String::from_utf8_lossy(&bytes)
        )
    });
    (status, value, start.elapsed())
}

#[test]
fn cli_daemon_start_status_stop_and_non_loopback_rejection() {
    let tmp = disk_tempdir().expect("disk tempdir");
    let cfg = tmp.path();
    let (status, value, _) = run_daemon(cfg, &["start", "--bind", "0.0.0.0:47821"]);
    assert!(!status.success());
    assert_eq!(value["error"], "invalid_bind_address");

    let (status, value, _) = run_daemon(cfg, &["status"]);
    assert!(status.success(), "{value}");
    assert_eq!(value["running"], false);

    let (status, started, elapsed) = run_daemon(cfg, &["start", "--bind", "127.0.0.1:0"]);
    assert!(status.success(), "{started}");
    assert_eq!(started["running"], true);
    assert_eq!(started["db_ok"], true);
    assert!(started["pid"].as_u64().is_some());
    assert!(elapsed < Duration::from_secs(12));

    let (status, value, elapsed) =
        run_daemon(cfg, &["status", "--fields", "running,pid,bind_addr,db_ok"]);
    assert!(status.success(), "{value}");
    assert_eq!(value.as_object().expect("JSON object").len(), 4);
    assert_eq!(value["running"], true);
    assert_eq!(value["db_ok"], true);
    assert_eq!(value["pid"], started["pid"]);
    assert!(elapsed < Duration::from_secs(5));

    let (status, value, elapsed) = run_daemon(cfg, &["stop"]);
    assert!(status.success(), "{value}");
    assert_eq!(value["stopped"], true);
    assert!(elapsed < Duration::from_secs(12));
    assert!(!cfg.join("daemon.pid").exists());
    assert!(!cfg.join("daemon.sock").exists());
}

#[test]
fn cli_daemon_start_failure_preserves_unrelated_listener_and_files() {
    let tmp = disk_tempdir().expect("disk tempdir");
    let cfg = tmp.path();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("fixture listener");
    let bind = listener.local_addr().expect("address").to_string();
    let note_path = cfg.join("unrelated.txt");
    fs::write(&note_path, b"keep this file").expect("write sentinel");

    let (status, failure, elapsed) = run_daemon(cfg, &["start", "--bind", &bind]);
    assert!(!status.success(), "{failure}");
    assert_eq!(failure["error"], "daemon_start_failed");
    assert!(elapsed < Duration::from_secs(12));
    assert!(!cfg.join("daemon.pid").exists());
    assert!(!cfg.join("daemon.sock").exists());
    assert_eq!(
        fs::read(note_path).expect("read sentinel"),
        b"keep this file"
    );
    let _independent_connection =
        std::net::TcpStream::connect(bind).expect("listener remains open");
    listener.accept().expect("unrelated listener still accepts");
}

#[cfg(target_os = "linux")]
#[test]
fn cli_daemon_unresponsive_peer_returns_bounded_error_without_cleanup_of_foreign_pid() {
    let tmp = disk_tempdir().expect("disk tempdir");
    let config = tl_core::config::AppPaths::resolve(Some(tmp.path().to_owned())).expect("paths");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("fixture listener");
    let pid = std::process::id();
    let info = tl_daemon::DaemonPidInfo {
        pid,
        bind_addr: listener.local_addr().expect("address").to_string(),
        ipc_socket: None,
        started_at: "test fixture".to_owned(),
        version: "test fixture".to_owned(),
    };
    tl_daemon::write_pid_info(&config, &info).expect("fixture daemon.pid");
    tl_daemon::auth::ensure_daemon_token(&config.daemon_token).expect("fixture token");
    let original_pid_file = fs::read(&config.daemon_pid).expect("fixture PID data");

    listener
        .set_nonblocking(true)
        .expect("nonblocking listener");
    let stop = std::sync::atomic::AtomicBool::new(false);
    let accepted = std::thread::scope(|scope| {
        let peer = scope.spawn(|| {
            let mut sockets = Vec::new();
            let deadline = Instant::now() + HARNESS_TIMEOUT + HARNESS_TIMEOUT;
            while Instant::now() < deadline && !stop.load(std::sync::atomic::Ordering::Acquire) {
                match listener.accept() {
                    Ok((socket, _)) => sockets.push(socket),
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(err) => panic!("fixture accept: {err}"),
                }
            }
            sockets.len()
        });

        let outcomes = [
            run_daemon(tmp.path(), &["status"]),
            run_daemon(tmp.path(), &["stop"]),
        ];
        stop.store(true, std::sync::atomic::Ordering::Release);
        (peer.join().expect("join fixture"), outcomes)
    });
    let (accepted, [status, shutdown]) = accepted;
    assert_eq!(accepted, 2);
    for (result, budget) in [
        (status, Duration::from_secs(5)),
        (shutdown, Duration::from_secs(12)),
    ] {
        let (exit, value, elapsed) = result;
        assert!(!exit.success(), "{value}");
        assert_eq!(value["error"], "transport_error");
        let reason = value["message"].as_str().expect("error message");
        assert!(reason.to_ascii_lowercase().contains("timeout"), "{reason}");
        assert!(elapsed < budget, "{elapsed:?} exceeded {budget:?}");
        eprintln!("withheld response returned {reason} after {elapsed:?}");
    }
    assert!(tl_daemon::is_process_alive(pid));
    assert_eq!(
        fs::read(config.daemon_pid).expect("unchanged PID file"),
        original_pid_file
    );
}
