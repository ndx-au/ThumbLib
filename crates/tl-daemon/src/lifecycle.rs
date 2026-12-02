//! PID/lock metadata, stale-PID crash recovery, and clean socket/PID file lifecycle.

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use tl_core::config::AppPaths;

use crate::error::DaemonError;

/// On-disk metadata written to `<config-dir>/daemon.pid`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonPidInfo {
    pub pid: u32,
    pub bind_addr: String,
    pub ipc_socket: Option<String>,
    pub started_at: String,
    pub version: String,
}

/// Atomically persist `daemon.pid`.
pub fn write_pid_info(paths: &AppPaths, info: &DaemonPidInfo) -> Result<(), DaemonError> {
    if let Some(parent) = paths.daemon_pid.parent() {
        fs::create_dir_all(parent).map_err(|err| DaemonError::io(parent, err))?;
    }
    let mut bytes =
        serde_json::to_vec_pretty(info).map_err(|err| DaemonError::io(&paths.daemon_pid, err))?;
    bytes.push(b'\n');
    craft_atomic::atomic_write(&paths.daemon_pid, &bytes)
        .map_err(|err| DaemonError::io(&paths.daemon_pid, err))?;
    crate::auth::enforce_owner_only_permissions(&paths.daemon_pid)?;
    Ok(())
}

/// Read `daemon.pid` if present and valid JSON.
pub fn read_pid_info(paths: &AppPaths) -> Result<Option<DaemonPidInfo>, DaemonError> {
    if !paths.daemon_pid.exists() {
        return Ok(None);
    }
    let raw = fs::read_to_string(&paths.daemon_pid)
        .map_err(|err| DaemonError::io(&paths.daemon_pid, err))?;
    match serde_json::from_str::<DaemonPidInfo>(&raw) {
        Ok(info) => Ok(Some(info)),
        Err(_) => Ok(None),
    }
}

/// Remove `daemon.pid` and optional IPC socket file if they exist.
pub fn cleanup_pid_and_socket(paths: &AppPaths, ipc_socket: Option<&Path>) {
    let _ = fs::remove_file(&paths.daemon_pid);
    let _ = fs::remove_file(&paths.daemon_socket);
    if let Some(sock) = ipc_socket {
        let _ = fs::remove_file(sock);
    }
}

/// Check whether a process with `pid` is currently alive without using `unsafe` FFI.
pub fn is_process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        let process = std::path::PathBuf::from(format!("/proc/{pid}"));
        match fs::read_to_string(process.join("stat")) {
            Ok(stat) => stat.rsplit_once(')').is_none_or(|(_, fields)| {
                !matches!(fields.split_whitespace().next(), Some("Z" | "X"))
            }),
            Err(_) => process.exists(),
        }
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
    #[cfg(windows)]
    {
        // Avoid FFI: ask tasklist whether the PID is present.
        let output = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .output();
        match output {
            Ok(out) if out.status.success() => {
                let text = String::from_utf8_lossy(&out.stdout);
                // Empty/"INFO: No tasks..." means not alive; a CSV row with the PID means alive.
                text.lines().any(|line| {
                    let trimmed = line.trim();
                    !trimmed.is_empty()
                        && !trimmed.starts_with("INFO:")
                        && trimmed.contains(&format!("\",\"{pid}\""))
                })
            }
            _ => false,
        }
    }
    #[cfg(all(not(unix), not(windows)))]
    {
        let _ = pid;
        false
    }
}

/// Inspect `daemon.pid`; if a stale PID file from a crashed process is found, clean up the stale
/// PID and socket files and return `Ok(None)`. If the process is alive, return `Ok(Some(info))`.
pub fn inspect_or_clean_stale_pid(
    paths: &AppPaths,
    configured_socket: Option<&Path>,
) -> Result<Option<DaemonPidInfo>, DaemonError> {
    if !paths.daemon_pid.exists() {
        // Also clean any orphaned socket file when no PID file exists.
        if let Some(sock) = configured_socket
            && sock.exists()
        {
            let _ = fs::remove_file(sock);
        }
        return Ok(None);
    }
    let Some(info) = read_pid_info(paths)? else {
        cleanup_pid_and_socket(paths, configured_socket);
        return Ok(None);
    };
    if is_process_alive(info.pid) {
        return Ok(Some(info));
    }
    let sock_from_pid = info.ipc_socket.as_deref().map(Path::new);
    cleanup_pid_and_socket(paths, sock_from_pid.or(configured_socket));
    Ok(None)
}
