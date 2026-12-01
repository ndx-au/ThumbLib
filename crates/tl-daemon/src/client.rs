//! Reusable authenticated `tl-daemon` client supporting loopback HTTP, Unix domain sockets,
//! and real-time `/v1/events` SSE streaming with automatic reconnect.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
#[cfg(unix)]
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tl_core::config::AppPaths;
use tl_core::import::ImportReport;
use tl_core::storage::{AssetDetail, StackDetail};

use crate::api::{
    AssetMutationRequest, BatchAssetMutationRequest, CreateStackRequest, FoldersResponse,
    ImportRequest, OpsRequest, PatchStackRequest, TaxonomyResponse,
};
use crate::auth::read_daemon_token;
use crate::coordinator::HealthSnapshot;
use crate::error::DaemonError;
use crate::events::DaemonEvent;
use crate::lifecycle::{is_process_alive, read_pid_info};

/// Transport endpoint used by [`DaemonClient`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonTransport {
    Http(String),
    #[cfg(unix)]
    UnixSocket(PathBuf),
}

/// Authenticated client for a local `tl-daemon` instance.
#[derive(Debug, Clone)]
pub struct DaemonClient {
    transport: DaemonTransport,
    token: String,
}

impl DaemonClient {
    pub fn new_http(bind_addr: impl Into<String>, token: impl Into<String>) -> Self {
        Self {
            transport: DaemonTransport::Http(bind_addr.into()),
            token: token.into(),
        }
    }

    #[cfg(unix)]
    pub fn new_unix(socket_path: impl Into<PathBuf>, token: impl Into<String>) -> Self {
        Self {
            transport: DaemonTransport::UnixSocket(socket_path.into()),
            token: token.into(),
        }
    }

    /// Discover a live running daemon for `paths` (prefers HTTP loopback; falls back to Unix socket).
    pub fn discover(paths: &AppPaths) -> Option<Self> {
        let info = read_pid_info(paths).ok()??;
        if !is_process_alive(info.pid) {
            return None;
        }
        let token = read_daemon_token(&paths.daemon_token).ok()?;
        let client = Self::new_http(info.bind_addr, token);
        if client.health().is_ok() {
            return Some(client);
        }
        #[cfg(unix)]
        if let Some(sock) = info.ipc_socket {
            let sock_path = PathBuf::from(sock);
            if sock_path.exists()
                && let Ok(token) = read_daemon_token(&paths.daemon_token)
            {
                let unix_client = Self::new_unix(sock_path, token);
                if unix_client.health().is_ok() {
                    return Some(unix_client);
                }
            }
        }
        None
    }

    pub fn transport(&self) -> &DaemonTransport {
        &self.transport
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn health(&self) -> Result<HealthSnapshot, DaemonError> {
        self.get_json("/v1/health")
    }

    pub fn taxonomy(&self) -> Result<TaxonomyResponse, DaemonError> {
        self.get_json("/v1/taxonomy")
    }

    pub fn folders(&self) -> Result<FoldersResponse, DaemonError> {
        self.get_json("/v1/folders")
    }

    pub fn list_assets(&self, query_string: &str) -> Result<Value, DaemonError> {
        let path = if query_string.is_empty() {
            "/v1/assets".to_owned()
        } else {
            format!("/v1/assets?{query_string}")
        };
        self.get_json(&path)
    }

    pub fn get_asset(
        &self,
        id: &str,
        include_notes: bool,
        include_stack: bool,
    ) -> Result<AssetDetail, DaemonError> {
        let path = format!(
            "/v1/assets/{}?include_notes={include_notes}&include_stack={include_stack}",
            url_encode(id)
        );
        self.get_json(&path)
    }

    pub fn patch_asset(
        &self,
        id: &str,
        req: &AssetMutationRequest,
    ) -> Result<AssetDetail, DaemonError> {
        let path = format!("/v1/assets/{}", url_encode(id));
        self.send_json("PATCH", &path, req)
    }

    pub fn batch_assets(&self, req: &BatchAssetMutationRequest) -> Result<Value, DaemonError> {
        self.send_json("POST", "/v1/assets/batch", req)
    }

    pub fn get_preview_bytes(&self, id: &str, tier: &str) -> Result<Vec<u8>, DaemonError> {
        let path = format!(
            "/v1/assets/{}/preview?tier={}",
            url_encode(id),
            url_encode(tier)
        );
        let (status, bytes) = self.request_raw("GET", &path, None)?;
        if !(200..300).contains(&status) {
            return Err(parse_http_error(status, &bytes));
        }
        Ok(bytes)
    }

    pub fn create_stack(&self, req: &CreateStackRequest) -> Result<StackDetail, DaemonError> {
        self.send_json("POST", "/v1/stacks", req)
    }

    pub fn patch_stack(&self, id: &str, req: &PatchStackRequest) -> Result<Value, DaemonError> {
        let path = format!("/v1/stacks/{}", url_encode(id));
        self.send_json("PATCH", &path, req)
    }

    pub fn import_folder(&self, req: &ImportRequest) -> Result<ImportReport, DaemonError> {
        self.send_json("POST", "/v1/import", req)
    }

    pub fn run_op(&self, req: &OpsRequest) -> Result<Value, DaemonError> {
        self.send_json("POST", "/v1/ops", req)
    }

    pub fn get_json<T: DeserializeOwned>(&self, path_and_query: &str) -> Result<T, DaemonError> {
        let (status, bytes) = self.request_raw("GET", path_and_query, None)?;
        if !(200..300).contains(&status) {
            return Err(parse_http_error(status, &bytes));
        }
        serde_json::from_slice(&bytes).map_err(|err| {
            DaemonError::Transport(format!("invalid JSON from {path_and_query}: {err}"))
        })
    }

    pub fn send_json<B: Serialize, T: DeserializeOwned>(
        &self,
        method: &str,
        path_and_query: &str,
        body: &B,
    ) -> Result<T, DaemonError> {
        let payload = serde_json::to_vec(body)
            .map_err(|err| DaemonError::BadRequest(format!("JSON encode failed: {err}")))?;
        let (status, bytes) = self.request_raw(method, path_and_query, Some(&payload))?;
        if !(200..300).contains(&status) {
            return Err(parse_http_error(status, &bytes));
        }
        serde_json::from_slice(&bytes).map_err(|err| {
            DaemonError::Transport(format!(
                "invalid JSON from {method} {path_and_query}: {err}"
            ))
        })
    }

    /// Perform a raw HTTP/1.1 request over either loopback TCP or Unix domain socket.
    pub fn request_raw(
        &self,
        method: &str,
        path_and_query: &str,
        json_body: Option<&[u8]>,
    ) -> Result<(u16, Vec<u8>), DaemonError> {
        match &self.transport {
            DaemonTransport::Http(addr) => {
                let stream = TcpStream::connect(addr).map_err(|err| {
                    DaemonError::Transport(format!("connect http://{addr} failed: {err}"))
                })?;
                let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
                http1_roundtrip(stream, addr, method, path_and_query, &self.token, json_body)
            }
            #[cfg(unix)]
            DaemonTransport::UnixSocket(sock) => {
                let stream = std::os::unix::net::UnixStream::connect(sock).map_err(|err| {
                    DaemonError::Transport(format!(
                        "connect unix://{} failed: {err}",
                        sock.display()
                    ))
                })?;
                let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
                http1_roundtrip(
                    stream,
                    "localhost",
                    method,
                    path_and_query,
                    &self.token,
                    json_body,
                )
            }
        }
    }
}

/// Notifications pushed by [`SseSubscriber`] to `thumblib` GUI or external subscribers.
#[derive(Debug, Clone)]
pub enum SseNotification {
    Connected { bind_addr: String },
    Disconnected { reason: String },
    Event(DaemonEvent),
}

/// Background `/v1/events` SSE consumer with automatic daemon rediscovery & reconnect.
pub struct SseSubscriber {
    rx: mpsc::Receiver<SseNotification>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl SseSubscriber {
    pub fn start(paths: AppPaths) -> Self {
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);

        let thread = thread::Builder::new()
            .name("tl-daemon-sse-client".to_owned())
            .spawn(move || {
                let mut was_connected = false;
                while !stop_bg.load(Ordering::SeqCst) {
                    let Some(info) = read_pid_info(&paths).ok().flatten() else {
                        if was_connected {
                            was_connected = false;
                            let _ = tx.send(SseNotification::Disconnected {
                                reason: "daemon not running".to_owned(),
                            });
                        }
                        thread::sleep(Duration::from_millis(100));
                        continue;
                    };
                    if !is_process_alive(info.pid) {
                        if was_connected {
                            was_connected = false;
                            let _ = tx.send(SseNotification::Disconnected {
                                reason: "daemon process exited".to_owned(),
                            });
                        }
                        thread::sleep(Duration::from_millis(100));
                        continue;
                    }
                    let Ok(token) = read_daemon_token(&paths.daemon_token) else {
                        thread::sleep(Duration::from_millis(100));
                        continue;
                    };
                    match stream_sse_over_tcp(
                        &info.bind_addr,
                        &token,
                        &stop_bg,
                        &tx,
                        &mut was_connected,
                    ) {
                        Ok(()) => {}
                        Err(reason) => {
                            if was_connected {
                                was_connected = false;
                                let _ = tx.send(SseNotification::Disconnected { reason });
                            }
                            thread::sleep(Duration::from_millis(150));
                        }
                    }
                }
            })
            .ok();

        Self { rx, stop, thread }
    }

    pub fn try_recv(&self) -> Option<SseNotification> {
        self.rx.try_recv().ok()
    }

    pub fn recv_timeout(&self, timeout: Duration) -> Option<SseNotification> {
        self.rx.recv_timeout(timeout).ok()
    }
}

impl Drop for SseSubscriber {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn stream_sse_over_tcp(
    bind_addr: &str,
    token: &str,
    stop: &Arc<AtomicBool>,
    tx: &mpsc::Sender<SseNotification>,
    was_connected: &mut bool,
) -> Result<(), String> {
    let mut stream = TcpStream::connect(bind_addr)
        .map_err(|err| format!("connect {bind_addr} failed: {err}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let req = format!(
        "GET /v1/events HTTP/1.1\r\nHost: {bind_addr}\r\nAuthorization: Bearer {token}\r\nAccept: text/event-stream\r\nConnection: keep-alive\r\n\r\n"
    );
    stream
        .write_all(req.as_bytes())
        .map_err(|err| format!("write SSE request failed: {err}"))?;
    stream
        .flush()
        .map_err(|err| format!("flush SSE request failed: {err}"))?;

    let mut reader = BufReader::new(stream);
    // Read HTTP status line & headers.
    let mut status_line = String::new();
    let n = reader
        .read_line(&mut status_line)
        .map_err(|err| format!("read SSE status failed: {err}"))?;
    if n == 0 || !status_line.contains(" 200 ") {
        return Err(format!("unexpected SSE status: {}", status_line.trim()));
    }
    let mut is_chunked = false;
    loop {
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .map_err(|err| format!("read SSE header failed: {err}"))?;
        if n == 0 {
            return Err("EOF during SSE headers".to_owned());
        }
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("transfer-encoding:") && lower.contains("chunked") {
            is_chunked = true;
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
    }

    *was_connected = true;
    let _ = tx.send(SseNotification::Connected {
        bind_addr: bind_addr.to_owned(),
    });

    let mut pending_data = String::new();
    while !stop.load(Ordering::SeqCst) {
        let line_res = if is_chunked {
            read_chunked_line(&mut reader)
        } else {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) => Ok(None),
                Ok(_) => Ok(Some(line)),
                Err(err) => Err(err),
            }
        };

        match line_res {
            Ok(Some(line)) => {
                let trimmed = line.trim_end_matches(['\r', '\n']);
                if trimmed.is_empty() {
                    if !pending_data.is_empty() {
                        if let Ok(ev) = serde_json::from_str::<DaemonEvent>(&pending_data)
                            && tx.send(SseNotification::Event(ev)).is_err()
                        {
                            return Ok(());
                        }
                        pending_data.clear();
                    }
                } else if let Some(rest) = trimmed.strip_prefix("data:") {
                    if !pending_data.is_empty() {
                        pending_data.push('\n');
                    }
                    pending_data.push_str(rest.trim_start());
                }
            }
            Ok(None) => return Err("SSE stream closed by daemon".to_owned()),
            Err(err)
                if err.kind() == std::io::ErrorKind::WouldBlock
                    || err.kind() == std::io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(err) => return Err(format!("SSE read error: {err}")),
        }
    }
    Ok(())
}

fn read_chunked_line<R: BufRead>(reader: &mut R) -> std::io::Result<Option<String>> {
    // Axum sends HTTP/1.1 chunked encoding for SSE streams; chunk framing lines are hex sizes
    // followed by CRLF, while SSE lines are text lines (`data:`, `event:`, `id:`, `:keep-alive`, empty).
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = line.trim();
        if trimmed == "0" {
            return Ok(None);
        }
        // Skip pure hex chunk-size delimiter lines (e.g. "9f\r\n").
        if !trimmed.is_empty()
            && trimmed.len() <= 8
            && trimmed.bytes().all(|b| b.is_ascii_hexdigit())
            && !trimmed.starts_with("data:")
            && !trimmed.starts_with("id:")
        {
            continue;
        }
        return Ok(Some(line));
    }
}

fn http1_roundtrip<S: Read + Write>(
    mut stream: S,
    host: &str,
    method: &str,
    path_and_query: &str,
    token: &str,
    json_body: Option<&[u8]>,
) -> Result<(u16, Vec<u8>), DaemonError> {
    let mut head = format!(
        "{method} {path_and_query} HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n"
    );
    if let Some(body) = json_body {
        head.push_str("Content-Type: application/json\r\n");
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");

    stream
        .write_all(head.as_bytes())
        .map_err(|err| DaemonError::Transport(format!("HTTP write header failed: {err}")))?;
    if let Some(body) = json_body {
        stream
            .write_all(body)
            .map_err(|err| DaemonError::Transport(format!("HTTP write body failed: {err}")))?;
    }
    stream
        .flush()
        .map_err(|err| DaemonError::Transport(format!("HTTP flush failed: {err}")))?;

    let mut raw = Vec::new();
    stream
        .read_to_end(&mut raw)
        .map_err(|err| DaemonError::Transport(format!("HTTP read response failed: {err}")))?;

    let Some(header_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err(DaemonError::Transport(
            "malformed HTTP response: missing header terminator".to_owned(),
        ));
    };
    let header_str = String::from_utf8_lossy(&raw[..header_end]);
    let mut lines = header_str.lines();
    let status_line = lines.next().unwrap_or_default();
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| {
            DaemonError::Transport(format!("malformed HTTP status line: `{status_line}`"))
        })?;

    let is_chunked = lines.any(|l| {
        let lower = l.to_ascii_lowercase();
        lower.starts_with("transfer-encoding:") && lower.contains("chunked")
    });
    let body_raw = &raw[header_end + 4..];
    let body = if is_chunked {
        decode_chunked_body(body_raw)?
    } else {
        body_raw.to_vec()
    };
    Ok((status, body))
}

fn decode_chunked_body(mut input: &[u8]) -> Result<Vec<u8>, DaemonError> {
    let mut out = Vec::new();
    while let Some(pos) = input.windows(2).position(|w| w == b"\r\n") {
        let size_str = std::str::from_utf8(&input[..pos])
            .map_err(|err| DaemonError::Transport(format!("invalid chunk size UTF-8: {err}")))?
            .split(';')
            .next()
            .unwrap_or_default()
            .trim();
        let size = usize::from_str_radix(size_str, 16).map_err(|err| {
            DaemonError::Transport(format!("invalid chunk size `{size_str}`: {err}"))
        })?;
        input = &input[pos + 2..];
        if size == 0 {
            break;
        }
        if input.len() < size {
            return Err(DaemonError::Transport(
                "truncated chunked HTTP body".to_owned(),
            ));
        }
        out.extend_from_slice(&input[..size]);
        input = &input[size..];
        if input.starts_with(b"\r\n") {
            input = &input[2..];
        }
    }
    Ok(out)
}

fn parse_http_error(status: u16, body: &[u8]) -> DaemonError {
    let msg = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| v["message"].as_str().map(ToOwned::to_owned))
        .unwrap_or_else(|| format!("HTTP {status}: {}", String::from_utf8_lossy(body)));
    match status {
        401 => DaemonError::Unauthorized(msg),
        404 => DaemonError::NotFound(msg),
        400 => DaemonError::BadRequest(msg),
        _ => DaemonError::Transport(msg),
    }
}

pub fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "%{byte:02X}");
        }
    }
    out
}
