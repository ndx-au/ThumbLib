#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::todo)
)]

//! Local loopback daemon, single-writer SQLite coordinator, REST/SSE API, and MCP server
//! for the ThumbLib engine (`ADR-0006`).

use std::time::Duration;

pub mod api;
pub mod auth;
pub mod client;
pub mod coordinator;
pub mod error;
pub mod events;
pub mod lifecycle;
pub mod mcp;
pub mod server;

pub use api::{
    AssetMutationRequest, BatchAssetMutationRequest, CreateStackRequest, FoldersResponse,
    ImportRequest, NoteAddition, OpsRequest, PatchStackRequest, TagPatch, TaxonomyResponse,
};
pub use client::{DaemonClient, DaemonTransport, SseNotification, SseSubscriber};
pub use coordinator::{CoordinatorContext, DbCoordinator, HealthSnapshot};
pub use error::DaemonError;
pub use events::{DaemonEvent, DaemonEventKind, EventBus};
pub use lifecycle::{
    DaemonPidInfo, cleanup_pid_and_socket, inspect_or_clean_stale_pid, is_process_alive,
    read_pid_info, write_pid_info,
};
pub use mcp::{McpBackend, ThumbLibMcpServer, estimate_tokens, run_http, run_stdio};
pub use server::{DaemonHandle, start_daemon};

/// Default end-to-end budget for querying daemon health.
pub const DAEMON_STATUS_TIMEOUT: Duration = Duration::from_secs(3);

/// Default shutdown budget for clients without an outer lifecycle deadline.
pub const DAEMON_STOP_TIMEOUT: Duration = Duration::from_secs(10);

fn loopback_agent(
    bind_addr: &str,
    timeout: Duration,
) -> Result<(ureq::Agent, String), DaemonError> {
    let addr = tl_core::config::parse_loopback_bind_addr(bind_addr)
        .map_err(DaemonError::InvalidBindAddress)?;
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .proxy(None)
        .max_redirects(0)
        .build()
        .into();
    Ok((agent, format!("http://{addr}")))
}

/// Query `GET /v1/health` over loopback HTTP using the bearer token from `daemon.token`.
pub fn fetch_health_http(bind_addr: &str, token: &str) -> Result<HealthSnapshot, DaemonError> {
    fetch_health_http_with_timeout(bind_addr, token, DAEMON_STATUS_TIMEOUT)
}

pub fn fetch_health_http_with_timeout(
    bind_addr: &str,
    token: &str,
    timeout: Duration,
) -> Result<HealthSnapshot, DaemonError> {
    let (agent, base) = loopback_agent(bind_addr, timeout)?;
    let url = format!("{base}/v1/health");
    let resp = agent
        .get(&url)
        .header("Authorization", &format!("Bearer {token}"))
        .call()
        .map_err(|err| DaemonError::Transport(format!("GET {url} failed: {err}")))?;
    let body = resp
        .into_body()
        .read_to_string()
        .map_err(|err| DaemonError::Transport(format!("failed reading health body: {err}")))?;
    serde_json::from_str::<HealthSnapshot>(&body)
        .map_err(|err| DaemonError::Transport(format!("invalid health JSON: {err}")))
}

/// Request graceful shutdown via authenticated `POST /v1/shutdown`.
pub fn request_shutdown_http(bind_addr: &str, token: &str) -> Result<(), DaemonError> {
    request_shutdown_http_with_timeout(bind_addr, token, DAEMON_STOP_TIMEOUT)
}

pub fn request_shutdown_http_with_timeout(
    bind_addr: &str,
    token: &str,
    timeout: Duration,
) -> Result<(), DaemonError> {
    let (agent, base) = loopback_agent(bind_addr, timeout)?;
    let url = format!("{base}/v1/shutdown");
    agent
        .post(&url)
        .header("Authorization", &format!("Bearer {token}"))
        .send_empty()
        .map_err(|err| DaemonError::Transport(format!("POST {url} failed: {err}")))?;
    Ok(())
}
