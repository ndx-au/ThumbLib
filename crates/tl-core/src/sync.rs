//! Bidirectional sidecar <-> SQLite synchronization and field-level conflict reporting.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use thiserror::Error;

use crate::config::{AppConfig, AppPaths, ConfigError, SyncConflictPolicy};
use crate::domain::{
    AssetId, LogicalAsset, RelFilePath, RelFolderPath, Rendition, RootId, Stack, StackId,
    StackMember, Tags,
};
use crate::sidecar::{Sidecar, SidecarError};
use crate::storage::{EntityKind, LibraryDb, StorageError};

#[derive(Debug, Error)]
pub enum SyncError {
    #[error("configuration error: {0}")]
    Config(#[from] ConfigError),
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),
    #[error("sidecar error: {0}")]
    Sidecar(#[from] SidecarError),
    #[error("asset {asset_id} is not a member of stack {stack_id}")]
    NonMemberCover {
        stack_id: StackId,
        asset_id: AssetId,
    },
    #[error("invalid stack operation: {0}")]
    InvalidStackOperation(String),
    #[error("stack sidecar destination is already occupied: {0}")]
    StackDestinationExists(PathBuf),
    #[error("I/O error at {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
}

impl SyncError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Config(e) => e.code(),
            Self::Storage(e) => e.code(),
            Self::Sidecar(_) => "sidecar_error",
            Self::NonMemberCover { .. } => "non_member_cover",
            Self::InvalidStackOperation(_) => "invalid_stack_operation",
            Self::StackDestinationExists(_) => "stack_destination_exists",
            Self::Io { .. } => "sync_io",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncMode {
    #[default]
    Auto,
    PreferDisk,
    PreferDb,
    Report,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncWinner {
    Disk,
    Db,
    Tie,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FieldDiff {
    pub field: String,
    pub db_value: serde_json::Value,
    pub sidecar_value: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyncConflict {
    pub entity_kind: EntityKind,
    pub entity_id: String,
    pub sidecar_rel_path: RelFilePath,
    pub sidecar_abs_path: PathBuf,
    pub diffs: Vec<FieldDiff>,
    pub db_updated_at: Option<DateTime<Utc>>,
    pub sidecar_updated_at: DateTime<Utc>,
    pub sidecar_mtime: Option<DateTime<Utc>>,
    pub recommended_winner: SyncWinner,
    pub resolution: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyncWarning {
    pub path: PathBuf,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyncReport {
    pub mode: SyncMode,
    pub roots_scanned: usize,
    pub sidecars_checked: usize,
    pub applied_from_disk: usize,
    pub applied_from_db: usize,
    pub pending_confirmation: usize,
    pub conflicts: Vec<SyncConflict>,
    pub warnings: Vec<SyncWarning>,
}

/// Run bidirectional synchronization between SQLite and on-disk `*.tl.json` / `*.tlstack.json`
/// sidecars across all registered Library Roots.
pub fn sync_library(
    db: &mut LibraryDb,
    paths: &AppPaths,
    mode: SyncMode,
) -> Result<SyncReport, SyncError> {
    let config = AppConfig::load_or_create(paths)?;
    let roots = db.list_roots()?;

    let mut report = SyncReport {
        mode,
        roots_scanned: 0,
        sidecars_checked: 0,
        applied_from_disk: 0,
        applied_from_db: 0,
        pending_confirmation: 0,
        conflicts: Vec::new(),
        warnings: Vec::new(),
    };

    for root in &roots {
        report.roots_scanned += 1;
        if !root.abs_path.is_dir() {
            report.warnings.push(SyncWarning {
                path: root.abs_path.clone(),
                reason: "registered root directory does not exist on disk".to_owned(),
            });
            continue;
        }
        let sidecars = scan_sidecars(&root.abs_path, &mut report.warnings);
        for (folder_rel, sidecar_rel, full_path) in sidecars {
            report.sidecars_checked += 1;
            let sidecar_mtime = file_mtime_utc(&full_path);
            let disk_sidecar = match Sidecar::read(&full_path) {
                Ok(s) => s,
                Err(err) => {
                    report.warnings.push(SyncWarning {
                        path: full_path,
                        reason: err.to_string(),
                    });
                    continue;
                }
            };
            let folder_dir = folder_rel.under(&root.abs_path);

            match disk_sidecar {
                Sidecar::Asset(disk_asset) => {
                    reconcile_asset(
                        db,
                        root.id,
                        &folder_rel,
                        &folder_dir,
                        &sidecar_rel,
                        &full_path,
                        &disk_asset,
                        sidecar_mtime,
                        mode,
                        config.conflict_policy,
                        &mut report,
                    )?;
                }
                Sidecar::Stack(disk_stack) => {
                    reconcile_stack(
                        db,
                        root.id,
                        &folder_rel,
                        &folder_dir,
                        &sidecar_rel,
                        &full_path,
                        &disk_stack,
                        sidecar_mtime,
                        mode,
                        config.conflict_policy,
                        &mut report,
                    )?;
                }
            }
        }
    }

    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn reconcile_asset(
    db: &mut LibraryDb,
    root_id: RootId,
    folder_rel: &RelFolderPath,
    folder_dir: &Path,
    sidecar_rel: &RelFilePath,
    full_path: &Path,
    disk_asset: &LogicalAsset,
    sidecar_mtime: Option<DateTime<Utc>>,
    mode: SyncMode,
    policy: SyncConflictPolicy,
    report: &mut SyncReport,
) -> Result<(), SyncError> {
    let db_snapshot = load_asset_snapshot_from_db(db, disk_asset.asset_id)?;
    let Some(db_asset) = db_snapshot else {
        // Sidecar exists on disk but is not yet in SQLite.
        let resolution = match mode {
            SyncMode::Report => "reported_only",
            SyncMode::PreferDb => "skipped_prefer_db",
            SyncMode::PreferDisk | SyncMode::Auto => {
                let mtimes = collect_mtimes(folder_dir, &disk_asset.renditions);
                db.upsert_asset_sidecar(root_id, folder_rel, sidecar_rel, disk_asset, &mtimes)?;
                report.applied_from_disk += 1;
                "applied_disk"
            }
        };
        report.conflicts.push(SyncConflict {
            entity_kind: EntityKind::Asset,
            entity_id: disk_asset.asset_id.to_string(),
            sidecar_rel_path: sidecar_rel.clone(),
            sidecar_abs_path: full_path.to_owned(),
            diffs: vec![FieldDiff {
                field: "existence".to_owned(),
                db_value: serde_json::Value::Null,
                sidecar_value: serde_json::Value::String("present_on_disk".to_owned()),
            }],
            db_updated_at: None,
            sidecar_updated_at: disk_asset.updated_at,
            sidecar_mtime,
            recommended_winner: SyncWinner::Disk,
            resolution: resolution.to_owned(),
        });
        return Ok(());
    };

    let diffs = diff_assets(&db_asset, disk_asset);
    if diffs.is_empty() {
        return Ok(());
    }

    let winner = decide_winner(db_asset.updated_at, disk_asset.updated_at, sidecar_mtime);
    let resolution = match mode {
        SyncMode::Report => "reported_only",
        SyncMode::PreferDisk => {
            let mtimes = collect_mtimes(folder_dir, &disk_asset.renditions);
            db.upsert_asset_sidecar(root_id, folder_rel, sidecar_rel, disk_asset, &mtimes)?;
            report.applied_from_disk += 1;
            "applied_disk"
        }
        SyncMode::PreferDb => {
            write_asset_to_disk_and_stamp_db(db, db_asset, full_path)?;
            report.applied_from_db += 1;
            "applied_db"
        }
        SyncMode::Auto => match winner {
            SyncWinner::Disk | SyncWinner::Tie => {
                if policy == SyncConflictPolicy::ConfirmBeforeOverwritingSqlite {
                    report.pending_confirmation += 1;
                    "pending_confirmation"
                } else {
                    let mtimes = collect_mtimes(folder_dir, &disk_asset.renditions);
                    db.upsert_asset_sidecar(root_id, folder_rel, sidecar_rel, disk_asset, &mtimes)?;
                    report.applied_from_disk += 1;
                    "applied_disk"
                }
            }
            SyncWinner::Db => {
                write_asset_to_disk_and_stamp_db(db, db_asset, full_path)?;
                report.applied_from_db += 1;
                "applied_db"
            }
        },
    };

    report.conflicts.push(SyncConflict {
        entity_kind: EntityKind::Asset,
        entity_id: disk_asset.asset_id.to_string(),
        sidecar_rel_path: sidecar_rel.clone(),
        sidecar_abs_path: full_path.to_owned(),
        diffs,
        db_updated_at: Some(db_asset_updated_at(db, disk_asset.asset_id)?),
        sidecar_updated_at: disk_asset.updated_at,
        sidecar_mtime,
        recommended_winner: winner,
        resolution: resolution.to_owned(),
    });
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn reconcile_stack(
    db: &mut LibraryDb,
    root_id: RootId,
    folder_rel: &RelFolderPath,
    folder_dir: &Path,
    sidecar_rel: &RelFilePath,
    full_path: &Path,
    disk_stack: &Stack,
    sidecar_mtime: Option<DateTime<Utc>>,
    mode: SyncMode,
    policy: SyncConflictPolicy,
    report: &mut SyncReport,
) -> Result<(), SyncError> {
    let db_snapshot = load_stack_snapshot_from_db(db, disk_stack.stack_id)?;
    let Some(db_stack) = db_snapshot else {
        let resolution = match mode {
            SyncMode::Report => "reported_only",
            SyncMode::PreferDb => "skipped_prefer_db",
            SyncMode::PreferDisk | SyncMode::Auto => {
                let mut mtimes = BTreeMap::new();
                for m in &disk_stack.members {
                    mtimes.extend(collect_mtimes(folder_dir, &m.renditions));
                }
                db.upsert_stack_sidecar(root_id, folder_rel, sidecar_rel, disk_stack, &mtimes)?;
                report.applied_from_disk += 1;
                "applied_disk"
            }
        };
        report.conflicts.push(SyncConflict {
            entity_kind: EntityKind::Stack,
            entity_id: disk_stack.stack_id.to_string(),
            sidecar_rel_path: sidecar_rel.clone(),
            sidecar_abs_path: full_path.to_owned(),
            diffs: vec![FieldDiff {
                field: "existence".to_owned(),
                db_value: serde_json::Value::Null,
                sidecar_value: serde_json::Value::String("present_on_disk".to_owned()),
            }],
            db_updated_at: None,
            sidecar_updated_at: disk_stack.updated_at,
            sidecar_mtime,
            recommended_winner: SyncWinner::Disk,
            resolution: resolution.to_owned(),
        });
        return Ok(());
    };

    let diffs = diff_stacks(&db_stack, disk_stack);
    if diffs.is_empty() {
        return Ok(());
    }

    let winner = decide_winner(db_stack.updated_at, disk_stack.updated_at, sidecar_mtime);
    let db_ts = db_stack.updated_at;
    let resolution = match mode {
        SyncMode::Report => "reported_only",
        SyncMode::PreferDisk => {
            let mut mtimes = BTreeMap::new();
            for m in &disk_stack.members {
                mtimes.extend(collect_mtimes(folder_dir, &m.renditions));
            }
            db.upsert_stack_sidecar(root_id, folder_rel, sidecar_rel, disk_stack, &mtimes)?;
            report.applied_from_disk += 1;
            "applied_disk"
        }
        SyncMode::PreferDb => {
            write_stack_to_disk_and_stamp_db(db, db_stack, full_path)?;
            report.applied_from_db += 1;
            "applied_db"
        }
        SyncMode::Auto => match winner {
            SyncWinner::Disk | SyncWinner::Tie => {
                if policy == SyncConflictPolicy::ConfirmBeforeOverwritingSqlite {
                    report.pending_confirmation += 1;
                    "pending_confirmation"
                } else {
                    let mut mtimes = BTreeMap::new();
                    for m in &disk_stack.members {
                        mtimes.extend(collect_mtimes(folder_dir, &m.renditions));
                    }
                    db.upsert_stack_sidecar(root_id, folder_rel, sidecar_rel, disk_stack, &mtimes)?;
                    report.applied_from_disk += 1;
                    "applied_disk"
                }
            }
            SyncWinner::Db => {
                write_stack_to_disk_and_stamp_db(db, db_stack, full_path)?;
                report.applied_from_db += 1;
                "applied_db"
            }
        },
    };

    report.conflicts.push(SyncConflict {
        entity_kind: EntityKind::Stack,
        entity_id: disk_stack.stack_id.to_string(),
        sidecar_rel_path: sidecar_rel.clone(),
        sidecar_abs_path: full_path.to_owned(),
        diffs,
        db_updated_at: Some(db_ts),
        sidecar_updated_at: disk_stack.updated_at,
        sidecar_mtime,
        recommended_winner: winner,
        resolution: resolution.to_owned(),
    });
    Ok(())
}

/// Determine winner using Most-Recent-Wins `updated_at` with filesystem `mtime` fallback
/// when an external editor modified sidecar JSON without bumping `updated_at`.
///
/// Public for P05 property/fuzz known-bad controls that seed deliberate tie-breaker violations.
pub fn decide_winner(
    db_updated_at: DateTime<Utc>,
    sidecar_updated_at: DateTime<Utc>,
    sidecar_mtime: Option<DateTime<Utc>>,
) -> SyncWinner {
    if sidecar_updated_at > db_updated_at {
        return SyncWinner::Disk;
    }
    if db_updated_at > sidecar_updated_at {
        // Even if sidecar_updated_at < db_updated_at, DB is newer.
        return SyncWinner::Db;
    }
    // Equal updated_at despite diverged content -> fallback to filesystem mtime.
    if let Some(mtime) = sidecar_mtime
        && mtime > db_updated_at
    {
        return SyncWinner::Disk;
    }
    SyncWinner::Tie
}

pub(crate) fn load_asset_snapshot_from_db(
    db: &LibraryDb,
    asset_id: AssetId,
) -> Result<Option<LogicalAsset>, SyncError> {
    if !db.asset_exists(asset_id)? {
        return Ok(None);
    }
    let detail = db.get_asset_detail(asset_id, false, false)?;
    // Load asset's own tags, custom fields, and notes (not merged stack ones).
    let own_tags = db.get_asset_tags(asset_id)?;
    let own_fields = db.get_custom_field_values(EntityKind::Asset, &asset_id.to_string())?;
    let own_notes = db.list_agent_notes(EntityKind::Asset, &asset_id.to_string())?;
    let renditions = detail
        .renditions
        .into_iter()
        .map(|r| Rendition {
            filename: r.filename,
            format: r.format,
            role: r.role,
            is_primary: r.is_primary,
            width: r.width,
            height: r.height,
            bytes: r.bytes,
            blake3: r.blake3,
        })
        .collect();

    Ok(Some(LogicalAsset {
        asset_id: detail.asset_id,
        stem: detail.stem,
        title: detail.title,
        stack_id: detail.stack_id,
        variant_label: detail.variant_label,
        order: detail.stack_order,
        parent_asset_id: detail.parent_asset_id,
        updated_at: detail.updated_at,
        tags: own_tags,
        custom_fields: own_fields,
        agent_notes: own_notes,
        renditions,
    }))
}

pub(crate) fn load_stack_snapshot_from_db(
    db: &LibraryDb,
    stack_id: StackId,
) -> Result<Option<Stack>, SyncError> {
    if !db.stack_exists(stack_id)? {
        return Ok(None);
    }
    let detail = db.get_stack_detail(stack_id)?;
    let cover_asset_id = detail
        .cover_asset_id
        .or_else(|| detail.members.first().map(|m| m.asset_id))
        .ok_or_else(|| {
            SyncError::InvalidStackOperation(format!("stack {stack_id} has no members"))
        })?;

    let mut members = Vec::with_capacity(detail.members.len());
    for (idx, m) in detail.members.iter().enumerate() {
        let asset_detail = db.get_asset_detail(m.asset_id, false, false)?;
        let own_tags = db.get_asset_tags(m.asset_id)?;
        let own_fields = db.get_custom_field_values(EntityKind::Asset, &m.asset_id.to_string())?;
        let own_notes = db.list_agent_notes(EntityKind::Asset, &m.asset_id.to_string())?;
        let renditions = asset_detail
            .renditions
            .into_iter()
            .map(|r| Rendition {
                filename: r.filename,
                format: r.format,
                role: r.role,
                is_primary: r.is_primary,
                width: r.width,
                height: r.height,
                bytes: r.bytes,
                blake3: r.blake3,
            })
            .collect();
        members.push(StackMember {
            asset_id: m.asset_id,
            variant_label: m.variant_label.clone(),
            order: m
                .stack_order
                .unwrap_or_else(|| u32::try_from(idx).unwrap_or(0)),
            parent_asset_id: m.parent_asset_id,
            state_override: own_tags.state.first().cloned(),
            custom_fields_override: own_fields,
            agent_notes: own_notes,
            renditions,
        });
    }

    Ok(Some(Stack {
        stack_id: detail.stack_id,
        title: detail.title,
        cover_asset_id,
        updated_at: detail.updated_at,
        tags: detail.tags,
        custom_fields: detail.custom_fields,
        agent_notes: detail.agent_notes,
        members,
    }))
}

pub(crate) fn write_asset_to_disk_and_stamp_db(
    db: &mut LibraryDb,
    asset: LogicalAsset,
    path: &Path,
) -> Result<DateTime<Utc>, SyncError> {
    let asset_id = asset.asset_id;
    let mut sidecar = Sidecar::Asset(asset);
    let stamped = sidecar.write(path)?;
    db.connection()
        .execute(
            "UPDATE assets SET updated_at = ?1 WHERE id = ?2",
            params![stamped.to_rfc3339(), asset_id.to_string()],
        )
        .map_err(StorageError::from)?;
    Ok(stamped)
}

pub(crate) fn write_stack_to_disk_and_stamp_db(
    db: &mut LibraryDb,
    stack: Stack,
    path: &Path,
) -> Result<DateTime<Utc>, SyncError> {
    let stack_id = stack.stack_id;
    let mut sidecar = Sidecar::Stack(stack);
    let stamped = sidecar.write(path)?;
    let ts = stamped.to_rfc3339();
    db.connection()
        .execute(
            "UPDATE stacks SET updated_at = ?1 WHERE id = ?2",
            params![ts, stack_id.to_string()],
        )
        .map_err(StorageError::from)?;
    db.connection()
        .execute(
            "UPDATE assets SET updated_at = ?1 WHERE stack_id = ?2",
            params![ts, stack_id.to_string()],
        )
        .map_err(StorageError::from)?;
    Ok(stamped)
}

fn db_asset_updated_at(db: &LibraryDb, asset_id: AssetId) -> Result<DateTime<Utc>, SyncError> {
    let ts: Option<String> = db
        .connection()
        .query_row(
            "SELECT updated_at FROM assets WHERE id = ?1",
            params![asset_id.to_string()],
            |row| row.get(0),
        )
        .optional()
        .map_err(StorageError::from)?;
    let Some(ts) = ts else {
        return Ok(Utc::now());
    };
    DateTime::parse_from_rfc3339(&ts)
        .map(|dt| dt.to_utc())
        .map_err(|err| SyncError::Storage(StorageError::InvalidRowData(err.to_string())))
}

fn normalize_tags(tags: &Tags) -> Tags {
    let mut out = tags.clone();
    out.user.sort();
    out.user.dedup();
    out.collection.sort();
    out.collection.dedup();
    out.state.sort();
    out.state.dedup();
    out
}

fn diff_assets(db: &LogicalAsset, disk: &LogicalAsset) -> Vec<FieldDiff> {
    let mut diffs = Vec::new();
    if db.title != disk.title {
        diffs.push(FieldDiff {
            field: "title".to_owned(),
            db_value: serde_json::json!(db.title),
            sidecar_value: serde_json::json!(disk.title),
        });
    }
    let db_tags = normalize_tags(&db.tags);
    let disk_tags = normalize_tags(&disk.tags);
    if db_tags.state != disk_tags.state {
        diffs.push(FieldDiff {
            field: "state".to_owned(),
            db_value: serde_json::json!(db_tags.state),
            sidecar_value: serde_json::json!(disk_tags.state),
        });
    }
    if db_tags.collection != disk_tags.collection {
        diffs.push(FieldDiff {
            field: "tags.collection".to_owned(),
            db_value: serde_json::json!(db_tags.collection),
            sidecar_value: serde_json::json!(disk_tags.collection),
        });
    }
    if db_tags.user != disk_tags.user {
        diffs.push(FieldDiff {
            field: "tags.user".to_owned(),
            db_value: serde_json::json!(db_tags.user),
            sidecar_value: serde_json::json!(disk_tags.user),
        });
    }
    let all_keys: BTreeSet<&String> = db
        .custom_fields
        .keys()
        .chain(disk.custom_fields.keys())
        .collect();
    for key in all_keys {
        let dv = db.custom_fields.get(key);
        let sv = disk.custom_fields.get(key);
        if dv != sv {
            diffs.push(FieldDiff {
                field: format!("custom_fields.{key}"),
                db_value: serde_json::json!(dv),
                sidecar_value: serde_json::json!(sv),
            });
        }
    }
    if db.agent_notes != disk.agent_notes {
        diffs.push(FieldDiff {
            field: "agent_notes".to_owned(),
            db_value: serde_json::json!(db.agent_notes),
            sidecar_value: serde_json::json!(disk.agent_notes),
        });
    }
    if db.stack_id != disk.stack_id {
        diffs.push(FieldDiff {
            field: "stack_id".to_owned(),
            db_value: serde_json::json!(db.stack_id),
            sidecar_value: serde_json::json!(disk.stack_id),
        });
    }
    diffs
}

fn diff_stacks(db: &Stack, disk: &Stack) -> Vec<FieldDiff> {
    let mut diffs = Vec::new();
    if db.title != disk.title {
        diffs.push(FieldDiff {
            field: "title".to_owned(),
            db_value: serde_json::json!(db.title),
            sidecar_value: serde_json::json!(disk.title),
        });
    }
    if db.cover_asset_id != disk.cover_asset_id {
        diffs.push(FieldDiff {
            field: "cover_asset_id".to_owned(),
            db_value: serde_json::json!(db.cover_asset_id),
            sidecar_value: serde_json::json!(disk.cover_asset_id),
        });
    }
    let db_tags = normalize_tags(&db.tags);
    let disk_tags = normalize_tags(&disk.tags);
    if db_tags.state != disk_tags.state {
        diffs.push(FieldDiff {
            field: "state".to_owned(),
            db_value: serde_json::json!(db_tags.state),
            sidecar_value: serde_json::json!(disk_tags.state),
        });
    }
    if db_tags.collection != disk_tags.collection {
        diffs.push(FieldDiff {
            field: "tags.collection".to_owned(),
            db_value: serde_json::json!(db_tags.collection),
            sidecar_value: serde_json::json!(disk_tags.collection),
        });
    }
    if db_tags.user != disk_tags.user {
        diffs.push(FieldDiff {
            field: "tags.user".to_owned(),
            db_value: serde_json::json!(db_tags.user),
            sidecar_value: serde_json::json!(disk_tags.user),
        });
    }
    let all_keys: BTreeSet<&String> = db
        .custom_fields
        .keys()
        .chain(disk.custom_fields.keys())
        .collect();
    for key in all_keys {
        let dv = db.custom_fields.get(key);
        let sv = disk.custom_fields.get(key);
        if dv != sv {
            diffs.push(FieldDiff {
                field: format!("custom_fields.{key}"),
                db_value: serde_json::json!(dv),
                sidecar_value: serde_json::json!(sv),
            });
        }
    }
    if db.agent_notes != disk.agent_notes {
        diffs.push(FieldDiff {
            field: "agent_notes".to_owned(),
            db_value: serde_json::json!(db.agent_notes),
            sidecar_value: serde_json::json!(disk.agent_notes),
        });
    }
    if db.members != disk.members {
        diffs.push(FieldDiff {
            field: "members".to_owned(),
            db_value: serde_json::json!(db.members),
            sidecar_value: serde_json::json!(disk.members),
        });
    }
    diffs
}

fn scan_sidecars(
    root: &Path,
    warnings: &mut Vec<SyncWarning>,
) -> Vec<(RelFolderPath, RelFilePath, PathBuf)> {
    let mut stack_dirs = vec![(String::new(), root.to_path_buf())];
    let mut found = Vec::new();
    while let Some((rel_dir, abs_dir)) = stack_dirs.pop() {
        let entries = match fs::read_dir(&abs_dir) {
            Ok(e) => e,
            Err(err) => {
                warnings.push(SyncWarning {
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
                Ok(e) => e,
                Err(err) => {
                    warnings.push(SyncWarning {
                        path: abs_dir.clone(),
                        reason: err.to_string(),
                    });
                    continue;
                }
            };
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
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
            continue;
        };
        for (name, full_path) in files {
            if let Ok(sidecar_rel) = name.parse::<RelFilePath>() {
                found.push((folder_rel.clone(), sidecar_rel, full_path));
            }
        }
    }
    found
}

fn collect_mtimes(folder_dir: &Path, renditions: &[Rendition]) -> BTreeMap<RelFilePath, i64> {
    let mut map = BTreeMap::new();
    for r in renditions {
        if let Ok(meta) = fs::metadata(r.filename.under(folder_dir))
            && let Ok(modified) = meta.modified()
            && let Ok(dur) = modified.duration_since(UNIX_EPOCH)
            && let Ok(secs) = i64::try_from(dur.as_secs())
        {
            map.insert(r.filename.clone(), secs);
        }
    }
    map
}

fn file_mtime_utc(path: &Path) -> Option<DateTime<Utc>> {
    let modified = fs::metadata(path).ok()?.modified().ok()?;
    Some(DateTime::<Utc>::from(modified))
}
