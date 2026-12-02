//! Model Context Protocol (`rmcp`) server for ThumbLib (`tl mcp` + daemon `/mcp`).

mod backend;
mod server;

pub use backend::{McpBackend, estimate_tokens, reject_path_traversal};
pub use server::ThumbLibMcpServer;

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::middleware;
use rmcp::ServiceExt;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use tl_core::config::{AppPaths, parse_loopback_bind_addr};
use tokio::net::TcpListener;

use crate::auth::{AuthState, ensure_daemon_token, require_bearer_auth};
use crate::coordinator::DbCoordinator;
use crate::error::DaemonError;

/// Build an authenticated Streamable HTTP MCP axum service for nesting under `/mcp`.
pub fn streamable_http_router(backend: McpBackend, token: String) -> Router {
    let service: StreamableHttpService<ThumbLibMcpServer, LocalSessionManager> =
        StreamableHttpService::new(
            {
                let backend = backend.clone();
                move || Ok(ThumbLibMcpServer::new(backend.clone()))
            },
            Default::default(),
            StreamableHttpServerConfig::default(),
        );
    Router::new()
        .fallback_service(service)
        .layer(middleware::from_fn_with_state(
            AuthState::new(token),
            require_bearer_auth,
        ))
}

/// Nest MCP Streamable HTTP onto an existing daemon router using the live coordinator.
pub fn nest_daemon_mcp(router: Router, coordinator: DbCoordinator, token: String) -> Router {
    let mcp = streamable_http_router(McpBackend::Coordinator(coordinator), token);
    router.nest("/mcp", mcp)
}

async fn discover_backend(paths: AppPaths) -> Result<McpBackend, DaemonError> {
    tokio::task::spawn_blocking(move || McpBackend::discover_or_local(paths))
        .await
        .map_err(|err| DaemonError::Transport(format!("MCP backend discovery failed: {err}")))?
}

/// Run `tl mcp --transport stdio` (daemon proxy or SQLite WAL fallback).
pub async fn run_stdio(paths: AppPaths) -> Result<(), DaemonError> {
    let backend = discover_backend(paths).await?;
    let server = ThumbLibMcpServer::new(backend);
    let transport = rmcp::transport::io::stdio();
    let running = server
        .serve(transport)
        .await
        .map_err(|err| DaemonError::Transport(format!("MCP stdio serve failed: {err}")))?;
    running
        .waiting()
        .await
        .map_err(|err| DaemonError::Transport(format!("MCP stdio wait failed: {err}")))?;
    Ok(())
}

/// Run `tl mcp --transport http` on a loopback bind address with `daemon.token` auth.
pub async fn run_http(paths: AppPaths, bind: Option<&str>) -> Result<(), DaemonError> {
    let token = ensure_daemon_token(&paths.daemon_token)?;
    let backend = discover_backend(paths).await?;
    let raw_bind = bind.unwrap_or("127.0.0.1:0");
    let addr = parse_loopback_bind_addr(raw_bind).map_err(DaemonError::InvalidBindAddress)?;
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|err| DaemonError::Transport(format!("MCP HTTP bind failed: {err}")))?;
    let actual: SocketAddr = listener
        .local_addr()
        .map_err(|err| DaemonError::Transport(format!("MCP HTTP local_addr failed: {err}")))?;
    let app = Router::new().nest("/mcp", streamable_http_router(backend, token.clone()));
    eprintln!(
        "ThumbLib MCP Streamable HTTP listening on http://{actual}/mcp (bearer token from daemon.token)"
    );
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .map_err(|err| DaemonError::Transport(format!("MCP HTTP serve failed: {err}")))?;
    Ok(())
}

/// Convenience constructor for tests: in-process server around a backend.
pub fn test_server(backend: McpBackend) -> Arc<ThumbLibMcpServer> {
    Arc::new(ThumbLibMcpServer::new(backend))
}
