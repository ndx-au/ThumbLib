//! Rolling shadow backups (SQLite Online Backup API + PRAGMA quick_check),
//! database integrity verification, shadow restore, and sidecar rebuild.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use rusqlite::backup::Backup;
use rusqlite::{Connection, OpenFlags, params};
use serde::Serialize;
use ulid::Ulid;

use crate::config::{AppConfig, AppPaths};
use crate::domain::{AssetId, RelFilePath, RelFolderPath};
use crate::sidecar::Sidecar;

use super::repo::{
    rebuild_all_fts_conn, upsert_asset_sidecar_conn, upsert_custom_field_def_conn,
    upsert_stack_sidecar_conn,
};
use super::schema::{ConnectionPragmas, REQUIRED_TABLES, read_pragmas};
use super::{LibraryDb, StorageError};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShadowBackupReport {
    pub backup_path: PathBuf,
    pub kept_slots: Vec<PathBuf>,
    pub quick_check: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VerifyReport {
    pub database: PathBuf,
    pub ok: bool,
    pub quick_check: String,
    pub foreign_key_violations: usize,
    pub fts_integrity_ok: bool,
    pub pragmas: ConnectionPragmas,
    pub table_counts: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RestoreReport {
    pub restored_from: PathBuf,
    pub database: PathBuf,
    pub verify: VerifyReport,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RebuildWarning {
    pub path: PathBuf,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RebuildReport {
    pub database: PathBuf,
    pub roots_scanned: usize,
    pub asset_sidecars: usize,
    pub stack_sidecars: usize,
    pub assets_indexed: usize,
    pub fts_rows: usize,
    pub warnings: Vec<RebuildWarning>,
    pub verify: VerifyReport,
}

/// Canonical path for a 1-based shadow backup slot (`thumblib.shadow.01.sqlite` .. `07`).
pub fn shadow_slot_path(shadow_dir: &Path, slot: u8) -> PathBuf {
    shadow_dir.join(format!("thumblib.shadow.{slot:02}.sqlite"))
}

/// Create a rolling shadow backup via SQLite's Online Backup API, validate it with
/// `PRAGMA quick_check`, and rotate `thumblib.shadow.01.sqlite`..`keep`.
pub fn shadow_backup(paths: &AppPaths, keep: u8) -> Result<ShadowBackupReport, StorageError> {
    if !paths.database.is_file() {
        return Err(StorageError::CorruptDatabase {
            path: paths.database.clone(),
            reason: "primary database file does not exist".to_owned(),
        });
    }
    fs::create_dir_all(&paths.shadow_dir)
        .map_err(|source| StorageError::io(&paths.shadow_dir, source))?;

    let staging_path = paths
        .shadow_dir
        .join(format!(".thumblib.shadow.staging.{}.sqlite", Ulid::new()));

    let backup_result = (|| -> Result<(), StorageError> {
        // Open the live DB read/write: WAL mode needs -shm/-wal updates even for a
        // consistent online backup snapshot. SQLITE_OPEN_READ_ONLY fails on Windows
        // (and can fail on other hosts) when those sidecars must be touched.
        let src = Connection::open_with_flags(
            &paths.database,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        src.busy_timeout(Duration::from_millis(super::schema::BUSY_TIMEOUT_MS))?;
        let mut dst = Connection::open(&staging_path)?;
        {
            let backup = Backup::new(&src, &mut dst)?;
            backup.run_to_completion(128, Duration::from_millis(5), None)?;
        }
        // Collapse any WAL pages into the staging main DB so validation/rename do
        // not depend on -wal/-shm, then force DELETE journal for a single-file artifact.
        dst.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode=DELETE;")?;
        drop(dst);
        drop(src);
        remove_wal_sidecars(&staging_path);
        sync_file(&staging_path)?;
        Ok(())
    })();

    if let Err(error) = backup_result {
        let _ = fs::remove_file(&staging_path);
        return Err(error);
    }

    validate_and_rotate_staged_shadow(&paths.shadow_dir, &staging_path, keep)
}

/// Validate a staged SQLite backup via `PRAGMA quick_check` and rotate it into slot `01`.
/// On failure, removes `staged_path` and leaves all existing shadow slots untouched.
pub fn validate_and_rotate_staged_shadow(
    shadow_dir: &Path,
    staged_path: &Path,
    keep: u8,
) -> Result<ShadowBackupReport, StorageError> {
    let keep = keep.max(1);
    let check_result = quick_check_sqlite_file(staged_path);
    let quick_check = match check_result {
        Ok(ok_str) => ok_str,
        Err(reason) => {
            let _ = fs::remove_file(staged_path);
            let _ = fs::remove_file(wal_path(staged_path));
            let _ = fs::remove_file(shm_path(staged_path));
            return Err(StorageError::ShadowValidationFailed {
                path: staged_path.to_owned(),
                reason,
            });
        }
    };

    // Prune slots >= keep before shifting downwards.
    for slot in keep..=99 {
        let candidate = shadow_slot_path(shadow_dir, slot);
        if candidate.exists() {
            fs::remove_file(&candidate).map_err(|source| StorageError::io(&candidate, source))?;
        }
    }

    // Shift 06 -> 07, ..., 01 -> 02.
    for slot in (1..keep).rev() {
        let from = shadow_slot_path(shadow_dir, slot);
        if from.exists() {
            let to = shadow_slot_path(shadow_dir, slot + 1);
            fs::rename(&from, &to).map_err(|source| StorageError::io(&to, source))?;
        }
    }

    let slot_01 = shadow_slot_path(shadow_dir, 1);
    fs::rename(staged_path, &slot_01).map_err(|source| StorageError::io(&slot_01, source))?;
    let _ = fs::remove_file(wal_path(staged_path));
    let _ = fs::remove_file(shm_path(staged_path));
    sync_dir(shadow_dir);

    let bytes = fs::metadata(&slot_01)
        .map_err(|source| StorageError::io(&slot_01, source))?
        .len();
    let mut kept_slots = Vec::new();
    for slot in 1..=keep {
        let p = shadow_slot_path(shadow_dir, slot);
        if p.is_file() {
            kept_slots.push(p);
        }
    }

    Ok(ShadowBackupReport {
        backup_path: slot_01,
        kept_slots,
        quick_check,
        bytes,
    })
}

/// Verify SQLite file integrity (`PRAGMA quick_check`, `PRAGMA foreign_key_check`,
/// required 11 tables + `search_fts`, FTS5 integrity check, and stack cover consistency).
pub fn verify_database(db_path: &Path) -> Result<VerifyReport, StorageError> {
    let meta = fs::symlink_metadata(db_path).map_err(|source| StorageError::CorruptDatabase {
        path: db_path.to_owned(),
        reason: format!("cannot stat database: {source}"),
    })?;
    if !meta.is_file() {
        return Err(StorageError::CorruptDatabase {
            path: db_path.to_owned(),
            reason: "database path is not a regular file".to_owned(),
        });
    }
    if meta.len() < 100 {
        return Err(StorageError::CorruptDatabase {
            path: db_path.to_owned(),
            reason: format!("database file is truncated ({} bytes)", meta.len()),
        });
    }

    let conn = Connection::open(db_path).map_err(|err| StorageError::CorruptDatabase {
        path: db_path.to_owned(),
        reason: err.to_string(),
    })?;
    super::schema::configure_connection(&conn).map_err(|err| StorageError::CorruptDatabase {
        path: db_path.to_owned(),
        reason: err.to_string(),
    })?;

    let quick_rows = run_quick_check(&conn).map_err(|reason| StorageError::CorruptDatabase {
        path: db_path.to_owned(),
        reason,
    })?;
    if quick_rows.len() != 1 || quick_rows[0] != "ok" {
        return Err(StorageError::CorruptDatabase {
            path: db_path.to_owned(),
            reason: format!("PRAGMA quick_check failed: {}", quick_rows.join("; ")),
        });
    }

    let mut fk_stmt =
        conn.prepare("PRAGMA foreign_key_check")
            .map_err(|err| StorageError::CorruptDatabase {
                path: db_path.to_owned(),
                reason: err.to_string(),
            })?;
    let fk_violations: usize = fk_stmt
        .query_map([], |_row| Ok(()))
        .map_err(|err| StorageError::CorruptDatabase {
            path: db_path.to_owned(),
            reason: err.to_string(),
        })?
        .count();
    if fk_violations > 0 {
        return Err(StorageError::CorruptDatabase {
            path: db_path.to_owned(),
            reason: format!("PRAGMA foreign_key_check reported {fk_violations} violation(s)"),
        });
    }

    let mut present_tables = BTreeSet::new();
    {
        let mut stmt = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
            .map_err(|err| StorageError::CorruptDatabase {
                path: db_path.to_owned(),
                reason: err.to_string(),
            })?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|err| StorageError::CorruptDatabase {
                path: db_path.to_owned(),
                reason: err.to_string(),
            })?;
        for row in rows {
            present_tables.insert(row.map_err(|err| StorageError::CorruptDatabase {
                path: db_path.to_owned(),
                reason: err.to_string(),
            })?);
        }
    }
    let missing: Vec<&str> = REQUIRED_TABLES
        .iter()
        .copied()
        .filter(|table| !present_tables.contains(*table))
        .collect();
    if !missing.is_empty() {
        return Err(StorageError::CorruptDatabase {
            path: db_path.to_owned(),
            reason: format!("missing required tables: {}", missing.join(", ")),
        });
    }

    conn.execute(
        "INSERT INTO search_fts(search_fts) VALUES('integrity-check')",
        [],
    )
    .map_err(|err| StorageError::CorruptDatabase {
        path: db_path.to_owned(),
        reason: format!("search_fts integrity-check failed: {err}"),
    })?;

    let bad_covers: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM stacks s
             WHERE s.cover_asset_id IS NOT NULL
               AND NOT EXISTS (
                   SELECT 1 FROM assets a
                   WHERE a.id = s.cover_asset_id AND a.stack_id = s.id
               )",
            [],
            |row| row.get(0),
        )
        .map_err(|err| StorageError::CorruptDatabase {
            path: db_path.to_owned(),
            reason: err.to_string(),
        })?;
    if bad_covers > 0 {
        return Err(StorageError::CorruptDatabase {
            path: db_path.to_owned(),
            reason: format!("{bad_covers} stack(s) reference a non-member cover_asset_id"),
        });
    }

    let mut table_counts = BTreeMap::new();
    for table in REQUIRED_TABLES {
        let count: i64 = conn
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .map_err(|err| StorageError::CorruptDatabase {
                path: db_path.to_owned(),
                reason: err.to_string(),
            })?;
        table_counts.insert((*table).to_owned(), u64::try_from(count).unwrap_or(0));
    }

    let pragmas = read_pragmas(&conn)?;

    Ok(VerifyReport {
        database: db_path.to_owned(),
        ok: true,
        quick_check: "ok".to_owned(),
        foreign_key_violations: fk_violations,
        fts_integrity_ok: true,
        pragmas,
        table_counts,
    })
}

/// Restore `paths.database` from a validated rolling shadow backup slot (1-based).
pub fn restore_from_shadow(paths: &AppPaths, slot: u8) -> Result<RestoreReport, StorageError> {
    let shadow_path = shadow_slot_path(&paths.shadow_dir, slot);
    if !shadow_path.is_file() {
        return Err(StorageError::ShadowNotFound {
            slot,
            path: shadow_path,
        });
    }
    // Validate the shadow before touching the live database.
    verify_database(&shadow_path)?;

    fs::create_dir_all(&paths.config_dir)
        .map_err(|source| StorageError::io(&paths.config_dir, source))?;
    let staging_path = paths
        .config_dir
        .join(format!(".thumblib.sqlite.restore.{}", Ulid::new()));

    let copy_res = (|| -> Result<(), StorageError> {
        fs::copy(&shadow_path, &staging_path)
            .map_err(|source| StorageError::io(&staging_path, source))?;
        sync_file(&staging_path)?;
        Ok(())
    })();
    if let Err(err) = copy_res {
        let _ = fs::remove_file(&staging_path);
        return Err(err);
    }

    remove_wal_sidecars(&paths.database);
    fs::rename(&staging_path, &paths.database)
        .map_err(|source| StorageError::io(&paths.database, source))?;
    sync_dir(&paths.config_dir);

    let verify = verify_database(&paths.database)?;
    Ok(RestoreReport {
        restored_from: shadow_path,
        database: paths.database.clone(),
        verify,
    })
}

/// Reconstruct `paths.database` cleanly from `config.json` and all on-disk
/// `*.tl.json` and `*.tlstack.json` sidecars across registered Library Roots.
pub fn rebuild_from_sidecars(paths: &AppPaths) -> Result<RebuildReport, StorageError> {
    let config = AppConfig::load_or_create(paths)?;
    fs::create_dir_all(&paths.config_dir)
        .map_err(|source| StorageError::io(&paths.config_dir, source))?;

    let staging_path = paths
        .config_dir
        .join(format!(".thumblib.sqlite.rebuild.{}", Ulid::new()));

    let build_res =
        (|| -> Result<(usize, usize, usize, usize, Vec<RebuildWarning>), StorageError> {
            let mut db = LibraryDb::open_path(&staging_path)?;
            for def in config.parsed_custom_field_defs() {
                upsert_custom_field_def_conn(db.connection(), &def)?;
            }

            let mut roots_scanned = 0_usize;
            let mut asset_sidecars = 0_usize;
            let mut stack_sidecars = 0_usize;
            let mut warnings = Vec::new();
            let mut pending_parents: Vec<(AssetId, AssetId)> = Vec::new();

            for root_path in &config.watch_roots {
                let root = db.add_root(None, root_path, None)?;
                roots_scanned += 1;
                if !root_path.is_dir() {
                    warnings.push(RebuildWarning {
                        path: root_path.clone(),
                        reason: "registered root directory does not exist on disk".to_owned(),
                    });
                    continue;
                }

                let sidecar_files = collect_sidecar_files(root_path, &mut warnings);
                let tx = db.connection_mut().transaction()?;
                for (folder_rel, sidecar_rel, full_path) in sidecar_files {
                    let sidecar = match Sidecar::read(&full_path) {
                        Ok(sidecar) => sidecar,
                        Err(err) => {
                            warnings.push(RebuildWarning {
                                path: full_path,
                                reason: err.to_string(),
                            });
                            continue;
                        }
                    };
                    let folder_dir = folder_rel.under(root_path);
                    match sidecar {
                        Sidecar::Asset(asset) => {
                            let mtimes = collect_rendition_mtimes(&folder_dir, &asset.renditions);
                            if let Some(parent_id) = asset.parent_asset_id {
                                pending_parents.push((asset.asset_id, parent_id));
                            }
                            upsert_asset_sidecar_conn(
                                &tx,
                                root.id,
                                &folder_rel,
                                &sidecar_rel,
                                &asset,
                                &mtimes,
                                false,
                            )?;
                            asset_sidecars += 1;
                        }
                        Sidecar::Stack(stack) => {
                            let mut mtimes = BTreeMap::new();
                            for member in &stack.members {
                                if let Some(parent_id) = member.parent_asset_id {
                                    pending_parents.push((member.asset_id, parent_id));
                                }
                                mtimes.extend(collect_rendition_mtimes(
                                    &folder_dir,
                                    &member.renditions,
                                ));
                            }
                            upsert_stack_sidecar_conn(
                                &tx,
                                root.id,
                                &folder_rel,
                                &sidecar_rel,
                                &stack,
                                &mtimes,
                                false,
                            )?;
                            stack_sidecars += 1;
                        }
                    }
                }
                tx.commit()?;
            }

            // Second pass: wire parent_asset_id links and rebuild FTS5 in one transaction.
            let tx = db.connection_mut().transaction()?;
            for (asset_id, parent_id) in pending_parents {
                let parent_exists: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM assets WHERE id = ?1",
                    params![parent_id.to_string()],
                    |row| row.get(0),
                )?;
                if parent_exists > 0 {
                    tx.execute(
                        "UPDATE assets SET parent_asset_id = ?1 WHERE id = ?2",
                        params![parent_id.to_string(), asset_id.to_string()],
                    )?;
                }
            }
            let fts_rows = rebuild_all_fts_conn(&tx)?;
            let assets_indexed: i64 =
                tx.query_row("SELECT COUNT(*) FROM assets", [], |row| row.get(0))?;
            tx.commit()?;

            // Checkpoint WAL into the staged main DB file before closing and promoting.
            db.connection()
                .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
            drop(db);
            remove_wal_sidecars(&staging_path);
            sync_file(&staging_path)?;

            let _ = fts_rows;
            Ok((
                roots_scanned,
                asset_sidecars,
                stack_sidecars,
                usize::try_from(assets_indexed).unwrap_or(0),
                warnings,
            ))
        })();

    let (roots_scanned, asset_sidecars, stack_sidecars, assets_indexed, warnings) = match build_res
    {
        Ok(val) => val,
        Err(err) => {
            let _ = fs::remove_file(&staging_path);
            remove_wal_sidecars(&staging_path);
            return Err(err);
        }
    };

    if let Err(err) = verify_database(&staging_path) {
        let _ = fs::remove_file(&staging_path);
        remove_wal_sidecars(&staging_path);
        return Err(err);
    }

    remove_wal_sidecars(&paths.database);
    fs::rename(&staging_path, &paths.database)
        .map_err(|source| StorageError::io(&paths.database, source))?;
    remove_wal_sidecars(&staging_path);
    sync_dir(&paths.config_dir);

    let verify = verify_database(&paths.database)?;
    let fts_rows = verify
        .table_counts
        .get("search_fts")
        .copied()
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(0);

    Ok(RebuildReport {
        database: paths.database.clone(),
        roots_scanned,
        asset_sidecars,
        stack_sidecars,
        assets_indexed,
        fts_rows,
        warnings,
        verify,
    })
}

fn collect_sidecar_files(
    root: &Path,
    warnings: &mut Vec<RebuildWarning>,
) -> Vec<(RelFolderPath, RelFilePath, PathBuf)> {
    let mut stack_dirs = vec![(String::new(), root.to_path_buf())];
    let mut found = Vec::new();
    while let Some((rel_dir, abs_dir)) = stack_dirs.pop() {
        let entries = match fs::read_dir(&abs_dir) {
            Ok(entries) => entries,
            Err(err) => {
                warnings.push(RebuildWarning {
                    path: abs_dir,
                    reason: err.to_string(),
                });
                continue;
            }
        };
        let mut child_dirs = Vec::new();
        let mut files = Vec::new();
        for entry_res in entries {
            let entry = match entry_res {
                Ok(entry) => entry,
                Err(err) => {
                    warnings.push(RebuildWarning {
                        path: abs_dir.clone(),
                        reason: err.to_string(),
                    });
                    continue;
                }
            };
            let path = entry.path();
            let meta = match fs::symlink_metadata(&path) {
                Ok(meta) => meta,
                Err(err) => {
                    warnings.push(RebuildWarning {
                        path,
                        reason: err.to_string(),
                    });
                    continue;
                }
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if meta.is_dir() {
                let next_rel = if rel_dir.is_empty() {
                    name.to_owned()
                } else {
                    format!("{rel_dir}/{name}")
                };
                child_dirs.push((next_rel, path));
            } else if meta.is_file()
                && (name.ends_with(".tl.json") || name.ends_with(".tlstack.json"))
            {
                files.push((name.to_owned(), path));
            }
        }
        child_dirs.sort_by(|a, b| b.0.cmp(&a.0));
        stack_dirs.extend(child_dirs);
        files.sort_by(|a, b| a.0.cmp(&b.0));

        let Ok(folder_rel) = rel_dir.parse::<RelFolderPath>() else {
            warnings.push(RebuildWarning {
                path: abs_dir,
                reason: format!("non-portable relative folder path {rel_dir:?}"),
            });
            continue;
        };
        for (name, full_path) in files {
            match name.parse::<RelFilePath>() {
                Ok(sidecar_rel) => found.push((folder_rel.clone(), sidecar_rel, full_path)),
                Err(err) => warnings.push(RebuildWarning {
                    path: full_path,
                    reason: err.to_string(),
                }),
            }
        }
    }
    found
}

fn collect_rendition_mtimes(
    folder_dir: &Path,
    renditions: &[crate::domain::Rendition],
) -> BTreeMap<RelFilePath, i64> {
    let mut map = BTreeMap::new();
    for r in renditions {
        let path = r.filename.under(folder_dir);
        if let Ok(meta) = fs::metadata(&path)
            && let Ok(modified) = meta.modified()
            && let Ok(dur) = modified.duration_since(UNIX_EPOCH)
            && let Ok(secs) = i64::try_from(dur.as_secs())
        {
            map.insert(r.filename.clone(), secs);
        }
    }
    map
}

fn quick_check_sqlite_file(path: &Path) -> Result<String, String> {
    let meta =
        fs::symlink_metadata(path).map_err(|err| format!("cannot stat staged file: {err}"))?;
    if !meta.is_file() {
        return Err("staged shadow is not a regular file".to_owned());
    }
    if meta.len() < 100 {
        return Err(format!("staged shadow is truncated ({} bytes)", meta.len()));
    }
    // Prefer a normal open over READ_ONLY: a WAL leftover (or Windows file locking)
    // can make SQLITE_OPEN_READ_ONLY fail even when the staged file is healthy.
    let conn = Connection::open(path).map_err(|err| err.to_string())?;
    let rows = run_quick_check(&conn)?;
    if rows.len() == 1 && rows[0] == "ok" {
        Ok("ok".to_owned())
    } else {
        Err(format!("PRAGMA quick_check failed: {}", rows.join("; ")))
    }
}

fn run_quick_check(conn: &Connection) -> Result<Vec<String>, String> {
    let mut stmt = conn
        .prepare("PRAGMA quick_check")
        .map_err(|err| err.to_string())?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|err| err.to_string())?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| err.to_string())?);
    }
    Ok(out)
}

fn wal_path(db_path: &Path) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push("-wal");
    PathBuf::from(os)
}

fn shm_path(db_path: &Path) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push("-shm");
    PathBuf::from(os)
}

fn remove_wal_sidecars(db_path: &Path) {
    let _ = fs::remove_file(wal_path(db_path));
    let _ = fs::remove_file(shm_path(db_path));
}

fn sync_file(path: &Path) -> Result<(), StorageError> {
    // Windows FlushFileBuffers requires GENERIC_WRITE; a read-only open makes
    // File::sync_all fail with access denied even when the path is otherwise fine.
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|source| StorageError::io(path, source))?;
    file.sync_all()
        .map_err(|source| StorageError::io(path, source))
}

#[cfg(unix)]
fn sync_dir(dir: &Path) {
    if let Ok(file) = File::open(dir) {
        let _ = file.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) {}
