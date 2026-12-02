//! Loopback HTTP + local IPC socket `axum` server lifecycle for `tl-daemon`.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::middleware;
use axum::response::IntoResponse;
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use chrono::Utc;
use serde_json::json;
use tl_core::config::{AppConfig, AppPaths, parse_loopback_bind_addr};
use tl_core::storage::ShadowBackupReport;
use tokio::net::TcpListener;
use tokio::sync::watch;

use crate::auth::{AuthState, ensure_daemon_token, require_bearer_auth};
use crate::coordinator::{CoordinatorRuntime, DbCoordinator};
use crate::error::DaemonError;
use crate::events::EventBus;
use crate::lifecycle::{
    DaemonPidInfo, cleanup_pid_and_socket, inspect_or_clean_stale_pid, write_pid_info,
};

#[derive(Clone)]
pub(crate) struct ServerState {
    pub(crate) coordinator: DbCoordinator,
    pub(crate) bind_addr: String,
    pub(crate) ipc_socket: Option<String>,
    pub(crate) shutdown_tx: Arc<watch::Sender<bool>>,
}

/// Running daemon handle returned by [`start_daemon`].
pub struct DaemonHandle {
    bind_addr: SocketAddr,
    ipc_socket: Option<PathBuf>,
    token: String,
    coordinator: DbCoordinator,
    shutdown_tx: Arc<watch::Sender<bool>>,
    server_task: Option<tokio::task::JoinHandle<()>>,
    runtime: Option<CoordinatorRuntime>,
    paths: AppPaths,
}

impl DaemonHandle {
    pub fn bind_addr(&self) -> SocketAddr {
        self.bind_addr
    }

    pub fn ipc_socket(&self) -> Option<&PathBuf> {
        self.ipc_socket.as_ref()
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn coordinator(&self) -> &DbCoordinator {
        &self.coordinator
    }

    pub fn events(&self) -> &EventBus {
        self.coordinator.events()
    }

    /// Wait until the daemon receives a shutdown request (`POST /v1/shutdown` or Ctrl+C/SIGTERM),
    /// then flush dirty shadow backup and clean up PID/socket files.
    pub async fn wait_for_shutdown(mut self) -> Result<Option<ShadowBackupReport>, DaemonError> {
        let mut rx = self.shutdown_tx.subscribe();
        tokio::select! {
            _ = async {
                while !*rx.borrow() {
                    if rx.changed().await.is_err() {
                        break;
                    }
                }
            } => {}
            _ = wait_for_os_signal() => {
                let _ = self.shutdown_tx.send(true);
            }
        }
        self.finish_shutdown().await
    }

    /// Trigger graceful shutdown programmatically, flushing dirty shadow backup and cleaning up
    /// PID/socket files.
    pub async fn shutdown(mut self) -> Result<Option<ShadowBackupReport>, DaemonError> {
        let _ = self.shutdown_tx.send(true);
        self.finish_shutdown().await
    }

    async fn finish_shutdown(&mut self) -> Result<Option<ShadowBackupReport>, DaemonError> {
        if let Some(task) = self.server_task.take() {
            let abort_handle = task.abort_handle();
            if tokio::time::timeout(std::time::Duration::from_millis(750), task)
                .await
                .is_err()
            {
                abort_handle.abort();
            }
        }
        let shadow_report = self.coordinator.shutdown().await?;
        if let Some(runtime) = self.runtime.take() {
            let _ = tokio::task::spawn_blocking(move || runtime.join()).await;
        }
        cleanup_pid_and_socket(&self.paths, self.ipc_socket.as_deref());
        Ok(shadow_report)
    }
}

/// Start `tl-daemon` against `paths` and `config`, with an optional `bind_override`.
///
/// Strictly validates that the bind address is loopback BEFORE opening any listening socket.
pub async fn start_daemon(
    paths: AppPaths,
    config: AppConfig,
    bind_override: Option<&str>,
) -> Result<DaemonHandle, DaemonError> {
    let raw_bind = bind_override.unwrap_or(&config.daemon.bind_addr);
    let requested_addr =
        parse_loopback_bind_addr(raw_bind).map_err(DaemonError::InvalidBindAddress)?;

    let configured_socket = config.daemon.effective_ipc_socket(&paths);
    if let Some(existing) = inspect_or_clean_stale_pid(&paths, configured_socket.as_deref())? {
        return Err(DaemonError::AlreadyRunning {
            pid: existing.pid,
            bind_addr: existing.bind_addr,
        });
    }

    let token = ensure_daemon_token(&paths.daemon_token)?;
    let tcp_listener = TcpListener::bind(requested_addr)
        .await
        .map_err(|err| DaemonError::Transport(format!("failed to bind {requested_addr}: {err}")))?;
    let actual_addr = tcp_listener.local_addr().map_err(|err| {
        DaemonError::Transport(format!("failed to inspect bound local address: {err}"))
    })?;

    let events = EventBus::default();
    let (coordinator, runtime) = DbCoordinator::start(paths.clone(), config, events)?;

    #[cfg(unix)]
    let (unix_listener, active_ipc_socket) = if let Some(sock_path) = configured_socket {
        if let Some(parent) = sock_path.parent() {
            std::fs::create_dir_all(parent).map_err(|err| DaemonError::io(parent, err))?;
        }
        if sock_path.exists() {
            let _ = std::fs::remove_file(&sock_path);
        }
        let listener = tokio::net::UnixListener::bind(&sock_path).map_err(|err| {
            DaemonError::Transport(format!(
                "failed to bind Unix IPC socket `{}`: {err}",
                sock_path.display()
            ))
        })?;
        if let Err(err) = crate::auth::enforce_owner_only_permissions(&sock_path) {
            let _ = std::fs::remove_file(&sock_path);
            return Err(err);
        }
        (Some(listener), Some(sock_path))
    } else {
        (None, None)
    };

    #[cfg(not(unix))]
    let active_ipc_socket: Option<PathBuf> = None;

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let shutdown_tx = Arc::new(shutdown_tx);

    let ipc_socket_str = active_ipc_socket.as_ref().map(|p| p.display().to_string());

    let pid_info = DaemonPidInfo {
        pid: std::process::id(),
        bind_addr: actual_addr.to_string(),
        ipc_socket: ipc_socket_str.clone(),
        started_at: Utc::now().to_rfc3339(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
    };
    if let Err(err) = write_pid_info(&paths, &pid_info) {
        if let Some(path) = active_ipc_socket.as_deref() {
            let _ = std::fs::remove_file(path);
        }
        return Err(err);
    }

    let state = ServerState {
        coordinator: coordinator.clone(),
        bind_addr: actual_addr.to_string(),
        ipc_socket: ipc_socket_str,
        shutdown_tx: Arc::clone(&shutdown_tx),
    };
    let app = crate::mcp::nest_daemon_mcp(
        build_router(state, AuthState::new(token.clone())),
        coordinator.clone(),
        token.clone(),
    );

    let server_task = tokio::spawn(async move {
        let mut tcp_rx = shutdown_rx.clone();
        let tcp_app = app.clone();
        let tcp_fut = async move {
            let _ = axum::serve(tcp_listener, tcp_app)
                .with_graceful_shutdown(async move {
                    while !*tcp_rx.borrow() {
                        if tcp_rx.changed().await.is_err() {
                            break;
                        }
                    }
                })
                .await;
        };

        #[cfg(unix)]
        if let Some(u_listener) = unix_listener {
            let mut unix_rx = shutdown_rx;
            let unix_fut = async move {
                let _ = axum::serve(u_listener, app)
                    .with_graceful_shutdown(async move {
                        while !*unix_rx.borrow() {
                            if unix_rx.changed().await.is_err() {
                                break;
                            }
                        }
                    })
                    .await;
            };
            tokio::join!(tcp_fut, unix_fut);
            return;
        }

        tcp_fut.await;
    });

    Ok(DaemonHandle {
        bind_addr: actual_addr,
        ipc_socket: active_ipc_socket,
        token,
        coordinator,
        shutdown_tx,
        server_task: Some(server_task),
        runtime: Some(runtime),
        paths,
    })
}

fn build_router(state: ServerState, auth: AuthState) -> Router {
    let v1 = Router::new()
        .route("/health", get(handle_health))
        .route("/shutdown", post(handle_shutdown))
        .route("/taxonomy", get(crate::api::handle_taxonomy))
        .route("/folders", get(crate::api::handle_folders))
        .route("/assets", get(crate::api::handle_list_assets))
        .route("/assets/batch", post(crate::api::handle_batch_assets))
        .route(
            "/assets/{id}",
            get(crate::api::handle_get_asset).patch(crate::api::handle_patch_asset),
        )
        .route(
            "/assets/{id}/preview",
            get(crate::api::handle_asset_preview),
        )
        .route("/stacks", post(crate::api::handle_create_stack))
        .route("/stacks/{id}", patch(crate::api::handle_patch_stack))
        .route("/import", post(crate::api::handle_import))
        .route("/ops", post(crate::api::handle_ops))
        .route("/events", get(crate::api::handle_events_sse))
        .layer(middleware::from_fn_with_state(auth, require_bearer_auth))
        .with_state(state);

    Router::new().nest("/v1", v1)
}

async fn handle_health(State(state): State<ServerState>) -> impl IntoResponse {
    match state
        .coordinator
        .health_snapshot(state.bind_addr.clone(), state.ipc_socket.clone())
        .await
    {
        Ok(snapshot) => (StatusCode::OK, Json(snapshot)).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.code(), "message": err.to_string() })),
        )
            .into_response(),
    }
}

async fn handle_shutdown(State(state): State<ServerState>) -> impl IntoResponse {
    let _ = state.shutdown_tx.send(true);
    (
        StatusCode::OK,
        Json(json!({ "status": "shutting_down", "pid": std::process::id() })),
    )
}

async fn wait_for_os_signal() {
    #[cfg(unix)]
    {
        let ctrl_c = async {
            let _ = tokio::signal::ctrl_c().await;
        };
        let terminate = async {
            if let Ok(mut sigterm) =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            {
                let _ = sigterm.recv().await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            _ = ctrl_c => {}
            _ = terminate => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
