use std::path::PathBuf;

use thiserror::Error;
use tl_core::config::ConfigError;
use tl_core::import::ImportError;
use tl_core::ops::OpsError;
use tl_core::preview::PreviewError;
use tl_core::storage::StorageError;
use tl_core::sync::SyncError;
use tl_core::watcher::WatcherError;

#[derive(Debug, Error)]
pub enum DaemonError {
    #[error("configuration error: {0}")]
    Config(#[from] ConfigError),
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),
    #[error("import error: {0}")]
    Import(#[from] ImportError),
    #[error("sync error: {0}")]
    Sync(#[from] SyncError),
    #[error("image op error: {0}")]
    Ops(#[from] OpsError),
    #[error("preview error: {0}")]
    Preview(#[from] PreviewError),
    #[error("watcher error: {0}")]
    Watcher(#[from] WatcherError),
    #[error("non-loopback or invalid bind address: {0}")]
    InvalidBindAddress(String),
    #[error("daemon is already running (pid {pid} on {bind_addr})")]
    AlreadyRunning { pid: u32, bind_addr: String },
    #[error("daemon is not running")]
    NotRunning,
    #[error("unauthorized: {0}")]
    Unauthorized(String),
    #[error("random token generation failed: {0}")]
    TokenGeneration(String),
    #[error("I/O error at {path}: {message}")]
    Io { path: PathBuf, message: String },
    #[error("coordinator unavailable: {0}")]
    Coordinator(String),
    #[error("transport error: {0}")]
    Transport(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("invalid request: {0}")]
    BadRequest(String),
}

impl DaemonError {
    pub fn io(path: impl Into<PathBuf>, source: impl std::fmt::Display) -> Self {
        Self::Io {
            path: path.into(),
            message: source.to_string(),
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::Config(_) => "config_error",
            Self::Storage(_) => "storage_error",
            Self::Import(_) => "import_error",
            Self::Sync(_) => "sync_error",
            Self::Ops(_) => "ops_error",
            Self::Preview(_) => "preview_error",
            Self::Watcher(_) => "watcher_error",
            Self::InvalidBindAddress(_) => "invalid_bind_address",
            Self::AlreadyRunning { .. } => "daemon_already_running",
            Self::NotRunning => "daemon_not_running",
            Self::Unauthorized(_) => "unauthorized",
            Self::TokenGeneration(_) => "token_generation_failed",
            Self::Io { .. } => "io_error",
            Self::Coordinator(_) => "coordinator_error",
            Self::Transport(_) => "transport_error",
            Self::NotFound(_) => "not_found",
            Self::BadRequest(_) => "bad_request",
        }
    }
}
