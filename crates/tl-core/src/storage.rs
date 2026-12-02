//! SQLite WAL persistence, FTS5 search, rolling shadow backups, and sidecar rebuild.

pub mod backup;
pub mod metadata;
pub mod query;
pub mod repo;
pub mod schema;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::config::{AppConfig, AppPaths, ConfigError};
use crate::domain::{
    AssetId, InvalidCustomFieldValue, InvalidRelativePath, InvalidRootPath, StackId,
};
use crate::sidecar::SidecarError;

pub use backup::{
    RebuildReport, RestoreReport, ShadowBackupReport, VerifyReport, rebuild_from_sidecars,
    restore_from_shadow, shadow_backup, shadow_slot_path, validate_and_rotate_staged_shadow,
    verify_database,
};
pub use query::{
    AssetDetail, AssetQuery, AssetQueryHit, FieldPredicate, FolderCountSummary, QueryPlanRow,
    StackDetail, StackMemberSummary, TagMatchMode, TaxonomyCount,
};
pub use repo::{FolderRecord, RenditionRecord, RootRecord, StackRecord, TagRecord};
pub use schema::{ConnectionPragmas, DB_SCHEMA_VERSION, REQUIRED_TABLES};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntityKind {
    Asset,
    Stack,
}

impl EntityKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Asset => "asset",
            Self::Stack => "stack",
        }
    }
}

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("configuration error: {0}")]
    Config(#[from] ConfigError),
    #[error("sidecar error: {0}")]
    Sidecar(#[from] SidecarError),
    #[error("{0}")]
    InvalidRootPath(#[from] InvalidRootPath),
    #[error("{0}")]
    InvalidRelativePath(#[from] InvalidRelativePath),
    #[error("{0}")]
    InvalidCustomFieldValue(#[from] InvalidCustomFieldValue),
    #[error("unsupported database schema version {0}")]
    UnsupportedSchemaVersion(i32),
    #[error("database verification failed at {path}: {reason}")]
    CorruptDatabase { path: PathBuf, reason: String },
    #[error("shadow backup validation failed at {path}: {reason}")]
    ShadowValidationFailed { path: PathBuf, reason: String },
    #[error("shadow backup slot {slot:02} not found at {path}")]
    ShadowNotFound { slot: u8, path: PathBuf },
    #[error("not found: {entity} {id}")]
    NotFound { entity: &'static str, id: String },
    #[error("metadata publication pending: {reason}. Run `tl db recover-metadata` after fixing the cause")]
    PendingMetadata { reason: String },
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    #[error("invalid database row data: {0}")]
    InvalidRowData(String),
    #[error("filesystem error at {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
}

impl StorageError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Sqlite(_) => "sqlite_error",
            Self::Config(e) => e.code(),
            Self::Sidecar(_) => "sidecar_error",
            Self::InvalidRootPath(_) => "invalid_root_path",
            Self::InvalidRelativePath(_) => "invalid_relative_path",
            Self::InvalidCustomFieldValue(_) => "invalid_custom_field_value",
            Self::UnsupportedSchemaVersion(_) => "unsupported_db_schema",
            Self::CorruptDatabase { .. } => "corrupt_database",
            Self::ShadowValidationFailed { .. } => "shadow_validation_failed",
            Self::ShadowNotFound { .. } => "shadow_not_found",
            Self::NotFound { .. } => "not_found",
            Self::PendingMetadata { .. } => "metadata_recovery_pending",
            Self::InvalidArgument(_) => "invalid_argument",
            Self::InvalidRowData(_) => "invalid_row_data",
            Self::Io { .. } => "storage_io",
        }
    }

    pub(crate) fn io(path: &Path, source: io::Error) -> Self {
        Self::Io {
            path: path.to_owned(),
            source,
        }
    }
}

/// Handle to the ThumbLib SQLite index database.
pub struct LibraryDb {
    conn: Connection,
    path: PathBuf,
}

impl LibraryDb {
    /// Open (or create) the SQLite database at `paths.database`, configure WAL/pragmas,
    /// initialize the 11-table schema + `search_fts`, and synchronize configured custom field defs.
    pub fn open(paths: &AppPaths) -> Result<Self, StorageError> {
        fs::create_dir_all(&paths.config_dir)
            .map_err(|source| StorageError::io(&paths.config_dir, source))?;
        let db = Self::open_path(&paths.database)?;
        let config = AppConfig::load_or_create(paths)?;
        for def in config.parsed_custom_field_defs() {
            db.upsert_custom_field_def(&def)?;
        }
        Ok(db)
    }

    /// Open (or create) a SQLite database directly at `path` with full pragmas and schema.
    pub fn open_path(path: &Path) -> Result<Self, StorageError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|source| StorageError::io(parent, source))?;
        }
        let conn = Connection::open(path)?;
        schema::configure_connection(&conn)?;
        schema::initialize_schema(&conn)?;
        Ok(Self {
            conn,
            path: path.to_owned(),
        })
    }

    /// Open an existing SQLite database in read-only mode (fast path for queries/lookups).
    pub fn open_read_only(path: &Path) -> Result<Self, StorageError> {
        let conn = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(std::time::Duration::from_millis(schema::BUSY_TIMEOUT_MS))?;
        Ok(Self {
            conn,
            path: path.to_owned(),
        })
    }

    /// Open an existing SQLite database without modifying schema (for read-only checks or queries).
    pub fn open_existing(path: &Path) -> Result<Self, StorageError> {
        let conn = Connection::open(path)?;
        schema::configure_connection(&conn)?;
        Ok(Self {
            conn,
            path: path.to_owned(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    pub fn connection_mut(&mut self) -> &mut Connection {
        &mut self.conn
    }

    pub fn pragmas(&self) -> Result<ConnectionPragmas, StorageError> {
        schema::read_pragmas(&self.conn)
    }

    pub fn asset_exists(&self, asset_id: AssetId) -> Result<bool, StorageError> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM assets WHERE id = ?1",
            [asset_id.to_string()],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    pub fn stack_exists(&self, stack_id: StackId) -> Result<bool, StorageError> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM stacks WHERE id = ?1",
            [stack_id.to_string()],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }
}
