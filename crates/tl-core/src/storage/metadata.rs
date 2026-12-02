//! Recoverable publication of portable metadata from committed SQLite mutations.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};

use crate::domain::{AssetId, RelFilePath, RootId};
use crate::sidecar::{MAX_SIDECAR_BYTES, Sidecar};
use crate::sync::{SyncError, load_asset_snapshot_from_db, load_stack_snapshot_from_db};

use super::{LibraryDb, StorageError};

/// Apply one SQLite mutation, then publish the affected sidecar revisions. Once SQLite commits,
/// publication failure leaves the exact bytes queued. Recover that operation before retrying it.
pub fn commit_metadata<T, E>(
    db: &mut LibraryDb,
    asset_ids: &[AssetId],
    mutate: impl FnOnce(&mut LibraryDb) -> Result<T, E>,
) -> Result<(T, DateTime<Utc>), E>
where
    E: From<SyncError>,
{
    let batch = ulid::Ulid::new().to_string();
    let (value, stamp) = in_write_transaction(db, |db| {
        ensure_no_pending(db.connection()).map_err(SyncError::from)?;
        let value = mutate(db)?;
        let stamp = Utc::now();
        let mut staged = BTreeSet::new();
        for &id in asset_ids {
            let detail = db.get_asset_detail(id, false, false).map_err(SyncError::from)?;
            if staged.insert(detail.sidecar_path.clone()) {
                stage_revision(db, detail, stamp, &batch)?;
            }
        }
        Ok((value, stamp))
    })?;
    recover_metadata_batch(db, Some(&batch)).map_err(SyncError::from)?;
    Ok((value, stamp))
}

fn in_write_transaction<T, E>(
    db: &mut LibraryDb,
    run: impl FnOnce(&mut LibraryDb) -> Result<T, E>,
) -> Result<T, E>
where
    E: From<SyncError>,
{
    let sql_error = |error| E::from(SyncError::from(StorageError::from(error)));
    db.connection()
        .execute_batch("BEGIN IMMEDIATE")
        .map_err(sql_error)?;
    let result = run(db).and_then(|value| {
        db.connection()
            .execute_batch("COMMIT")
            .map_err(sql_error)?;
        Ok(value)
    });
    if result.is_err() && !db.connection().is_autocommit() {
        db.connection()
            .execute_batch("ROLLBACK")
            .map_err(sql_error)?;
    }
    result
}

fn stage_revision(
    db: &LibraryDb,
    detail: super::AssetDetail,
    stamp: DateTime<Utc>,
    batch: &str,
) -> Result<(), SyncError> {
    let relative = detail.sidecar_path.strip_prefix(&detail.root_path).map_err(|error| {
        StorageError::InvalidArgument(format!("sidecar path leaves its library root: {error}"))
    })?;
    let relative = relative
        .to_str()
        .ok_or_else(|| StorageError::InvalidArgument("sidecar path is not UTF-8".to_owned()))?
        .replace(std::path::MAIN_SEPARATOR, "/");
    let relative: RelFilePath = relative.parse().map_err(StorageError::from)?;
    let path = contained_path(&detail.root_path, &relative)?;
    let previous = read_bytes(&path)?;
    let mut sidecar = match detail.stack_id {
        Some(stack_id) if relative.as_str().ends_with(".tlstack.json") =>
        {
            let stack = load_stack_snapshot_from_db(db, stack_id)?.ok_or_else(|| {
                StorageError::NotFound { entity: "stack", id: stack_id.to_string() }
            })?;
            let ts = stamp.to_rfc3339();
            db.connection().execute(
                "UPDATE stacks SET updated_at = ?1 WHERE id = ?2",
                params![ts, stack_id.to_string()],
            ).map_err(StorageError::from)?;
            db.connection().execute(
                "UPDATE assets SET updated_at = ?1 WHERE stack_id = ?2",
                params![ts, stack_id.to_string()],
            ).map_err(StorageError::from)?;
            Sidecar::Stack(stack)
        }
        _ => {
            let asset = load_asset_snapshot_from_db(db, detail.asset_id)?.ok_or_else(|| {
                StorageError::NotFound { entity: "asset", id: detail.asset_id.to_string() }
            })?;
            db.connection().execute(
                "UPDATE assets SET updated_at = ?1 WHERE id = ?2",
                params![stamp.to_rfc3339(), detail.asset_id.to_string()],
            ).map_err(StorageError::from)?;
            Sidecar::Asset(asset)
        }
    };
    *sidecar.updated_at_mut() = stamp;
    let bytes = sidecar.encode()?;
    db.connection().execute(
        "INSERT INTO metadata_publications (batch_id, root_id, relative_path, previous_hash, payload)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            batch,
            detail.root_id.to_string(),
            relative.as_str(),
            previous.map(|bytes| blake3::hash(&bytes).to_hex().to_string()),
            bytes,
        ],
    ).map_err(StorageError::from)?;
    Ok(())
}

/// Finish any committed metadata mutation. Already published revisions are recognized by their
/// exact bytes, so retrying this command cannot append an additional note or create a second stack.
pub fn recover_metadata(db: &mut LibraryDb) -> Result<usize, StorageError> {
    recover_metadata_batch(db, None)
}

fn recover_metadata_batch(db: &LibraryDb, batch: Option<&str>) -> Result<usize, StorageError> {
    let pending_error = |error: StorageError| match error {
        StorageError::PendingMetadata { .. } => error,
        error => StorageError::PendingMetadata { reason: error.to_string() },
    };
    db.connection().execute_batch("BEGIN IMMEDIATE")
        .map_err(StorageError::from).map_err(pending_error)?;
    let result = publish_pending(db, batch).and_then(|count| {
        db.connection().execute_batch("COMMIT")?;
        Ok(count)
    });
    if result.is_err() && !db.connection().is_autocommit() {
        db.connection().execute_batch("ROLLBACK")?;
    }
    result.map_err(pending_error)
}

fn publish_pending(db: &LibraryDb, batch: Option<&str>) -> Result<usize, StorageError> {
    // Read one bounded payload at a time. The transaction retains the entire queue on failure.
    let mut count = 0;
    let mut cursor = 0;
    while let Some((sequence, root_id, relative, before, bytes)) = db.connection().query_row(
        "SELECT sequence, root_id, relative_path, previous_hash,
                CASE WHEN length(payload) <= ?2 THEN payload ELSE X'' END
         FROM metadata_publications WHERE sequence > ?1 AND (?3 IS NULL OR batch_id = ?3)
         ORDER BY sequence LIMIT 1",
        params![cursor, MAX_SIDECAR_BYTES, batch],
        |row| Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Option<String>>(3)?,
            row.get::<_, Vec<u8>>(4)?,
        )),
    ).optional()? {
        let root_id: RootId = root_id.parse().map_err(|error| {
            StorageError::InvalidRowData(format!("invalid publication root: {error}"))
        })?;
        let root = db.get_root_by_id(root_id)?.ok_or_else(|| {
            StorageError::NotFound { entity: "publication root", id: root_id.to_string() }
        })?;
        let relative: RelFilePath = relative.parse()?;
        let path = contained_path(&root.abs_path, &relative)?;
        let sidecar = Sidecar::decode(&bytes)?;
        let current = read_bytes(&path)?;
        if current.as_deref() != Some(bytes.as_slice()) {
            let current_hash = current.as_ref().map(|bytes| blake3::hash(bytes).to_hex().to_string());
            if current_hash != before {
                return Err(StorageError::PendingMetadata {
                    reason: format!("{} changed externally. Reconcile the file before recovering", path.display()),
                });
            }
            sidecar.publish_encoded(&path, &bytes, current.is_none())?;
        }
        count += 1;
        cursor = sequence;
    }
    db.connection().execute("DELETE FROM metadata_publications WHERE ?1 IS NULL OR batch_id = ?1", [batch])?;
    Ok(count)
}

fn contained_path(root: &Path, relative: &RelFilePath) -> Result<PathBuf, StorageError> {
    let path = relative.under(root);
    let parent = path.parent().ok_or_else(|| {
        StorageError::InvalidArgument("publication path has no parent".to_owned())
    })?;
    let canonical_root = fs::canonicalize(root).map_err(|error| StorageError::io(root, error))?;
    let canonical_parent = fs::canonicalize(parent).map_err(|error| StorageError::io(parent, error))?;
    if !canonical_parent.starts_with(canonical_root) {
        return Err(StorageError::InvalidArgument(format!("publication escapes library root: {}", path.display())));
    }
    Ok(path)
}

fn read_bytes(path: &Path) -> Result<Option<Vec<u8>>, StorageError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if !meta.is_file() => return Err(StorageError::InvalidArgument(format!(
            "metadata publication requires a regular sidecar: {}", path.display()
        ))),
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(StorageError::io(path, error)),
    }
    let mut bytes = Vec::new();
    File::open(path).and_then(|file| file.take(MAX_SIDECAR_BYTES as u64 + 1).read_to_end(&mut bytes))
        .map_err(|error| StorageError::io(path, error))?;
    if bytes.len() > MAX_SIDECAR_BYTES {
        return Err(StorageError::InvalidArgument(format!("sidecar exceeds its size budget: {}", path.display())));
    }
    Ok(Some(bytes))
}

/// Protect index replacement and external disk ingestion while indexed metadata is being published.
pub(crate) fn ensure_no_pending(conn: &Connection) -> Result<(), StorageError> {
    let table_exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = 'metadata_publications')",
        [],
        |row| row.get(0),
    )?;
    if table_exists && conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM metadata_publications)",
        [],
        |row| row.get::<_, bool>(0),
    )? {
        return Err(StorageError::PendingMetadata { reason: "one committed mutation is awaiting publication".to_owned() });
    }
    Ok(())
}
