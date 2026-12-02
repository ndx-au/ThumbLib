//! Stack lifecycle (same-folder `.tlstack.json` & cross-folder `stack_id`),
//! member promotion/dissolution, and dual-redundant write-through helpers.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, params};

use crate::domain::{
    AgentNote, AssetId, CustomFields, LogicalAsset, RelFilePath, Rendition, Stack, StackId,
    StackMember, Tags,
};
use crate::sidecar::{Sidecar, SidecarError};
use crate::storage::{EntityKind, LibraryDb, StackDetail, StorageError};

use crate::sync::{
    SyncError, load_asset_snapshot_from_db, load_stack_snapshot_from_db,
    write_asset_to_disk_and_stamp_db, write_stack_to_disk_and_stamp_db,
};

/// Atomically persist an asset's governing sidecar (`<stem>.tl.json` or its same-folder
/// `<stack_slug>.tlstack.json`) from SQLite via `craft-atomic`, stamping matching `updated_at`.
pub fn write_through_asset(
    db: &mut LibraryDb,
    asset_id: AssetId,
) -> Result<DateTime<Utc>, SyncError> {
    let detail = db.get_asset_detail(asset_id, false, false)?;
    if let Some(stack_id) = detail.stack_id
        && let Some(stack_path) = stack_sidecar_abs_path(db, stack_id)?
    {
        let stack = load_stack_snapshot_from_db(db, stack_id)?.ok_or_else(|| {
            SyncError::Storage(StorageError::NotFound {
                entity: "stack",
                id: stack_id.to_string(),
            })
        })?;
        return write_stack_to_disk_and_stamp_db(db, stack, &stack_path);
    }

    let asset = load_asset_snapshot_from_db(db, asset_id)?.ok_or_else(|| {
        SyncError::Storage(StorageError::NotFound {
            entity: "asset",
            id: asset_id.to_string(),
        })
    })?;
    write_asset_to_disk_and_stamp_db(db, asset, &detail.sidecar_path)
}

/// Create a new stack from 1+ existing assets.
/// - Same-folder assets -> writes `<stack_slug>.tlstack.json` atomically, updates SQLite,
///   and retires superseded `<stem>.tl.json` files only after durable stack persistence.
/// - Cross-folder assets -> keeps each asset's `<stem>.tl.json` carrying the shared `stack_id`,
///   and stitches them in SQLite.
pub fn create_stack(
    db: &mut LibraryDb,
    asset_ids: &[AssetId],
    title: Option<&str>,
    slug: Option<&str>,
    cover_asset_id: Option<AssetId>,
) -> Result<StackDetail, SyncError> {
    if asset_ids.is_empty() {
        return Err(SyncError::InvalidStackOperation(
            "cannot create a stack with zero assets".to_owned(),
        ));
    }
    let mut unique = BTreeSet::new();
    for id in asset_ids {
        if !unique.insert(*id) {
            return Err(SyncError::InvalidStackOperation(format!(
                "duplicate asset_id {id} in stack"
            )));
        }
    }

    let mut details = Vec::with_capacity(asset_ids.len());
    for id in asset_ids {
        let d = db.get_asset_detail(*id, false, false)?;
        if d.stack_id.is_some() {
            return Err(SyncError::InvalidStackOperation(format!(
                "asset {id} already belongs to a stack"
            )));
        }
        details.push(d);
    }

    let cover = cover_asset_id.unwrap_or(asset_ids[0]);
    if !unique.contains(&cover) {
        return Err(SyncError::NonMemberCover {
            stack_id: StackId::new(),
            asset_id: cover,
        });
    }

    let stack_id = StackId::new();
    let stack_title = title
        .map(ToOwned::to_owned)
        .or_else(|| details[0].title.clone())
        .unwrap_or_else(|| details[0].stem.clone());

    let first_folder_id = details[0].folder_id;
    let same_folder = details.iter().all(|d| d.folder_id == first_folder_id);

    if same_folder {
        let stack_slug = slug
            .map(sanitize_slug)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("{}_stack", sanitize_slug(&details[0].stem)));
        let sidecar_rel: RelFilePath = format!("{stack_slug}.tlstack.json")
            .parse()
            .map_err(StorageError::from)?;
        let folder_dir = details[0].folder.under(&details[0].root_path);
        let sidecar_abs = sidecar_rel.under(&folder_dir);
        ensure_stack_destination_available(&folder_dir, sidecar_rel.as_str())?;

        let mut members = Vec::with_capacity(details.len());
        let mut old_sidecars = Vec::new();
        for (idx, d) in details.iter().enumerate() {
            let own_tags = db.get_asset_tags(d.asset_id)?;
            let own_fields =
                db.get_custom_field_values(EntityKind::Asset, &d.asset_id.to_string())?;
            let own_notes = db.list_agent_notes(EntityKind::Asset, &d.asset_id.to_string())?;
            let renditions = d
                .renditions
                .iter()
                .map(|r| Rendition {
                    filename: r.filename.clone(),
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
                asset_id: d.asset_id,
                variant_label: d.variant_label.clone(),
                order: u32::try_from(idx).unwrap_or(0),
                parent_asset_id: d.parent_asset_id,
                state_override: own_tags.state.first().cloned(),
                custom_fields_override: own_fields,
                agent_notes: own_notes,
                renditions,
            });
            if d.sidecar_path.is_file() && d.sidecar_path != sidecar_abs {
                old_sidecars.push(d.sidecar_path.clone());
            }
        }

        let stack = Stack {
            stack_id,
            title: stack_title,
            cover_asset_id: cover,
            updated_at: Utc::now(),
            tags: Tags::default(),
            custom_fields: CustomFields::new(),
            agent_notes: Vec::new(),
            members,
        };

        let mut sidecar = Sidecar::Stack(stack);
        sidecar
            .write_new(&sidecar_abs)
            .map_err(|error| match error {
                SidecarError::Io { source, .. }
                    if source.kind() == io::ErrorKind::AlreadyExists =>
                {
                    SyncError::StackDestinationExists(sidecar_abs.clone())
                }
                error => error.into(),
            })?;
        if let Sidecar::Stack(saved_stack) = sidecar {
            let mut mtimes = std::collections::BTreeMap::new();
            for d in &details {
                for r in &d.renditions {
                    if let Some(m) = r.mtime {
                        mtimes.insert(r.filename.clone(), m);
                    }
                }
            }
            db.upsert_stack_sidecar(
                details[0].root_id,
                &details[0].folder,
                &sidecar_rel,
                &saved_stack,
                &mtimes,
            )?;
        }

        // Only retire superseded `<stem>.tl.json` sidecars AFTER durable stack persistence.
        for old in old_sidecars {
            let _ = fs::remove_file(old);
        }
    } else {
        // Cross-folder stack: keep each member's `<stem>.tl.json` carrying shared `stack_id`.
        let now = Utc::now();
        db.connection().execute(
            "INSERT INTO stacks (id, folder_id, sidecar_rel_path, title, cover_asset_id, updated_at)
             VALUES (?1, NULL, NULL, ?2, ?3, ?4)",
            params![
                stack_id.to_string(),
                stack_title,
                cover.to_string(),
                now.to_rfc3339(),
            ],
        ).map_err(StorageError::from)?;

        for (idx, d) in details.iter().enumerate() {
            let mut asset = load_asset_snapshot_from_db(db, d.asset_id)?.ok_or_else(|| {
                SyncError::Storage(StorageError::NotFound {
                    entity: "asset",
                    id: d.asset_id.to_string(),
                })
            })?;
            asset.stack_id = Some(stack_id);
            asset.order = Some(u32::try_from(idx).unwrap_or(0));
            let stamped = write_asset_to_disk_and_stamp_db(db, asset, &d.sidecar_path)?;
            db.connection()
                .execute(
                    "UPDATE assets SET stack_id = ?1, stack_order = ?2, updated_at = ?3 WHERE id = ?4",
                    params![
                        stack_id.to_string(),
                        i64::try_from(idx).unwrap_or(0),
                        stamped.to_rfc3339(),
                        d.asset_id.to_string(),
                    ],
                )
                .map_err(StorageError::from)?;
            db.sync_fts_for_asset(d.asset_id)?;
        }
    }

    Ok(db.get_stack_detail(stack_id)?)
}

/// Add one or more assets to an existing stack.
pub fn add_to_stack(
    db: &mut LibraryDb,
    stack_id: StackId,
    asset_ids: &[AssetId],
) -> Result<StackDetail, SyncError> {
    if asset_ids.is_empty() {
        return Err(SyncError::InvalidStackOperation(
            "no assets provided to add to stack".to_owned(),
        ));
    }
    let existing = db.get_stack_detail(stack_id)?;
    let existing_stack_sidecar = stack_sidecar_abs_path(db, stack_id)?;
    let stack_folder_id: Option<String> = db
        .connection()
        .query_row(
            "SELECT folder_id FROM stacks WHERE id = ?1",
            params![stack_id.to_string()],
            |row| row.get(0),
        )
        .optional()
        .map_err(StorageError::from)?
        .flatten();

    let mut new_details = Vec::new();
    for id in asset_ids {
        let d = db.get_asset_detail(*id, false, false)?;
        if d.stack_id.is_some() {
            return Err(SyncError::InvalidStackOperation(format!(
                "asset {id} already belongs to a stack"
            )));
        }
        new_details.push(d);
    }

    let stays_same_folder = stack_folder_id.as_ref().is_some_and(|sfid| {
        existing_stack_sidecar.is_some()
            && new_details.iter().all(|d| d.folder_id.to_string() == *sfid)
    });

    let next_order_base = existing
        .members
        .iter()
        .filter_map(|m| m.stack_order)
        .max()
        .map_or(0, |v| v + 1);

    if stays_same_folder && let Some(stack_path) = existing_stack_sidecar {
        let mut stack = load_stack_snapshot_from_db(db, stack_id)?.ok_or_else(|| {
            SyncError::Storage(StorageError::NotFound {
                entity: "stack",
                id: stack_id.to_string(),
            })
        })?;
        let mut old_sidecars = Vec::new();
        for (i, d) in new_details.iter().enumerate() {
            let own_tags = db.get_asset_tags(d.asset_id)?;
            let own_fields =
                db.get_custom_field_values(EntityKind::Asset, &d.asset_id.to_string())?;
            let own_notes = db.list_agent_notes(EntityKind::Asset, &d.asset_id.to_string())?;
            let renditions = d
                .renditions
                .iter()
                .map(|r| Rendition {
                    filename: r.filename.clone(),
                    format: r.format,
                    role: r.role,
                    is_primary: r.is_primary,
                    width: r.width,
                    height: r.height,
                    bytes: r.bytes,
                    blake3: r.blake3,
                })
                .collect();
            stack.members.push(StackMember {
                asset_id: d.asset_id,
                variant_label: d.variant_label.clone(),
                order: next_order_base + u32::try_from(i).unwrap_or(0),
                parent_asset_id: d.parent_asset_id,
                state_override: own_tags.state.first().cloned(),
                custom_fields_override: own_fields,
                agent_notes: own_notes,
                renditions,
            });
            if d.sidecar_path.is_file() && d.sidecar_path != stack_path {
                old_sidecars.push(d.sidecar_path.clone());
            }
        }
        let mut sidecar = Sidecar::Stack(stack);
        sidecar.write(&stack_path)?;
        if let Sidecar::Stack(saved_stack) = sidecar {
            let sidecar_rel = existing.sidecar_rel_path.ok_or_else(|| {
                SyncError::InvalidStackOperation("missing stack sidecar_rel_path".to_owned())
            })?;
            db.upsert_stack_sidecar(
                new_details[0].root_id,
                &new_details[0].folder,
                &sidecar_rel,
                &saved_stack,
                &std::collections::BTreeMap::new(),
            )?;
        }
        for old in old_sidecars {
            let _ = fs::remove_file(old);
        }
    } else {
        // Convert to (or continue as) cross-folder stack: promote existing same-folder members to
        // individual `<stem>.tl.json` files carrying `stack_id` before removing `.tlstack.json`.
        if let Some(old_stack_path) = existing_stack_sidecar {
            for m in &existing.members {
                let promoted = build_promoted_asset(db, m.asset_id, Some(stack_id), m.stack_order)?;
                let d = db.get_asset_detail(m.asset_id, false, false)?;
                let folder_dir = d.folder.under(&d.root_path);
                let new_rel: RelFilePath = format!("{}.tl.json", d.stem)
                    .parse()
                    .map_err(StorageError::from)?;
                let new_abs = new_rel.under(&folder_dir);
                let stamped = write_asset_to_disk_and_stamp_db(db, promoted, &new_abs)?;
                db.connection()
                    .execute(
                        "UPDATE assets SET sidecar_rel_path = ?1, updated_at = ?2 WHERE id = ?3",
                        params![
                            new_rel.as_str(),
                            stamped.to_rfc3339(),
                            m.asset_id.to_string()
                        ],
                    )
                    .map_err(StorageError::from)?;
            }
            db.connection()
                .execute(
                    "UPDATE stacks SET folder_id = NULL, sidecar_rel_path = NULL WHERE id = ?1",
                    params![stack_id.to_string()],
                )
                .map_err(StorageError::from)?;
            let _ = fs::remove_file(old_stack_path);
        }

        for (i, d) in new_details.iter().enumerate() {
            let order = next_order_base + u32::try_from(i).unwrap_or(0);
            let mut asset = load_asset_snapshot_from_db(db, d.asset_id)?.ok_or_else(|| {
                SyncError::Storage(StorageError::NotFound {
                    entity: "asset",
                    id: d.asset_id.to_string(),
                })
            })?;
            asset.stack_id = Some(stack_id);
            asset.order = Some(order);
            let stamped = write_asset_to_disk_and_stamp_db(db, asset, &d.sidecar_path)?;
            db.connection()
                .execute(
                    "UPDATE assets SET stack_id = ?1, stack_order = ?2, updated_at = ?3 WHERE id = ?4",
                    params![
                        stack_id.to_string(),
                        i64::from(order),
                        stamped.to_rfc3339(),
                        d.asset_id.to_string(),
                    ],
                )
                .map_err(StorageError::from)?;
            db.sync_fts_for_asset(d.asset_id)?;
        }
    }

    Ok(db.get_stack_detail(stack_id)?)
}

/// Remove a member from a stack, promoting its effective merged metadata (stack + member overrides)
/// into its own atomic `<stem>.tl.json`. If <= 1 member remains, dissolves the stack cleanly.
pub fn remove_from_stack(
    db: &mut LibraryDb,
    stack_id: StackId,
    asset_id: AssetId,
) -> Result<Option<StackDetail>, SyncError> {
    let stack_detail = db.get_stack_detail(stack_id)?;
    if !stack_detail.members.iter().any(|m| m.asset_id == asset_id) {
        return Err(SyncError::NonMemberCover { stack_id, asset_id });
    }
    let old_stack_path = stack_sidecar_abs_path(db, stack_id)?;

    // 1. Promote removed member into standalone `<stem>.tl.json` with merged metadata.
    promote_asset_standalone(db, asset_id)?;

    // 2. Check remaining members.
    let remaining: Vec<AssetId> = stack_detail
        .members
        .iter()
        .map(|m| m.asset_id)
        .filter(|id| *id != asset_id)
        .collect();

    if remaining.len() <= 1 {
        // Dissolve stack: promote the last remaining member (if any), delete stack row, remove `.tlstack.json`.
        for last_id in remaining {
            promote_asset_standalone(db, last_id)?;
        }
        db.connection()
            .execute(
                "DELETE FROM custom_field_values WHERE entity_kind = 'stack' AND entity_id = ?1",
                params![stack_id.to_string()],
            )
            .map_err(StorageError::from)?;
        db.connection()
            .execute(
                "DELETE FROM agent_notes WHERE entity_kind = 'stack' AND entity_id = ?1",
                params![stack_id.to_string()],
            )
            .map_err(StorageError::from)?;
        db.connection()
            .execute(
                "DELETE FROM stacks WHERE id = ?1",
                params![stack_id.to_string()],
            )
            .map_err(StorageError::from)?;
        if let Some(path) = old_stack_path {
            let _ = fs::remove_file(path);
        }
        return Ok(None);
    }

    // >= 2 members remain: update cover if needed and persist updated stack.
    if stack_detail.cover_asset_id == Some(asset_id) {
        let new_cover = remaining[0];
        db.connection()
            .execute(
                "UPDATE stacks SET cover_asset_id = ?1 WHERE id = ?2",
                params![new_cover.to_string(), stack_id.to_string()],
            )
            .map_err(StorageError::from)?;
    }
    if let Some(stack_path) = old_stack_path {
        let updated = load_stack_snapshot_from_db(db, stack_id)?.ok_or_else(|| {
            SyncError::Storage(StorageError::NotFound {
                entity: "stack",
                id: stack_id.to_string(),
            })
        })?;
        write_stack_to_disk_and_stamp_db(db, updated, &stack_path)?;
    }
    db.sync_fts_for_stack(stack_id)?;

    Ok(Some(db.get_stack_detail(stack_id)?))
}

/// Set the cover asset of a stack. Rejects non-member assets with zero writes.
pub fn set_stack_cover(
    db: &mut LibraryDb,
    stack_id: StackId,
    cover_asset_id: AssetId,
) -> Result<StackDetail, SyncError> {
    let detail = db.get_stack_detail(stack_id)?;
    if !detail.members.iter().any(|m| m.asset_id == cover_asset_id) {
        return Err(SyncError::NonMemberCover {
            stack_id,
            asset_id: cover_asset_id,
        });
    }
    let now = Utc::now();
    db.connection()
        .execute(
            "UPDATE stacks SET cover_asset_id = ?1, updated_at = ?2 WHERE id = ?3",
            params![
                cover_asset_id.to_string(),
                now.to_rfc3339(),
                stack_id.to_string(),
            ],
        )
        .map_err(StorageError::from)?;

    if let Some(stack_path) = stack_sidecar_abs_path(db, stack_id)? {
        let snapshot = load_stack_snapshot_from_db(db, stack_id)?.ok_or_else(|| {
            SyncError::Storage(StorageError::NotFound {
                entity: "stack",
                id: stack_id.to_string(),
            })
        })?;
        write_stack_to_disk_and_stamp_db(db, snapshot, &stack_path)?;
    }

    Ok(db.get_stack_detail(stack_id)?)
}

fn promote_asset_standalone(db: &mut LibraryDb, asset_id: AssetId) -> Result<(), SyncError> {
    let detail = db.get_asset_detail(asset_id, false, false)?;
    let promoted = build_promoted_asset(db, asset_id, None, None)?;
    let folder_dir = detail.folder.under(&detail.root_path);
    let sidecar_rel: RelFilePath = format!("{}.tl.json", detail.stem)
        .parse()
        .map_err(StorageError::from)?;
    let sidecar_abs = sidecar_rel.under(&folder_dir);

    let mut sidecar = Sidecar::Asset(promoted);
    sidecar.write(&sidecar_abs)?;
    if let Sidecar::Asset(saved) = sidecar {
        let mut mtimes = std::collections::BTreeMap::new();
        for r in &detail.renditions {
            if let Some(m) = r.mtime {
                mtimes.insert(r.filename.clone(), m);
            }
        }
        db.upsert_asset_sidecar(
            detail.root_id,
            &detail.folder,
            &sidecar_rel,
            &saved,
            &mtimes,
        )?;
    }
    Ok(())
}

fn build_promoted_asset(
    db: &LibraryDb,
    asset_id: AssetId,
    new_stack_id: Option<StackId>,
    new_order: Option<u32>,
) -> Result<LogicalAsset, SyncError> {
    let detail = db.get_asset_detail(asset_id, true, false)?;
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
    let notes: Vec<AgentNote> = detail.agent_notes.unwrap_or_default();
    Ok(LogicalAsset {
        asset_id: detail.asset_id,
        stem: detail.stem,
        title: detail.title,
        stack_id: new_stack_id,
        variant_label: if new_stack_id.is_some() {
            detail.variant_label
        } else {
            None
        },
        order: new_order,
        parent_asset_id: detail.parent_asset_id,
        updated_at: Utc::now(),
        tags: detail.tags,
        custom_fields: detail.custom_fields,
        agent_notes: notes,
        renditions,
    })
}

fn stack_sidecar_abs_path(db: &LibraryDb, stack_id: StackId) -> Result<Option<PathBuf>, SyncError> {
    let row: Option<(Option<String>, Option<String>, Option<String>)> = db
        .connection()
        .query_row(
            "SELECT r.abs_path, f.rel_path, s.sidecar_rel_path
             FROM stacks s
             LEFT JOIN folders f ON f.id = s.folder_id
             LEFT JOIN roots r ON r.id = f.root_id
             WHERE s.id = ?1",
            params![stack_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(StorageError::from)?;
    let Some((Some(root_abs), Some(folder_rel), Some(sidecar_rel))) = row else {
        return Ok(None);
    };
    let folder: crate::domain::RelFolderPath = folder_rel.parse().map_err(StorageError::from)?;
    let sidecar: RelFilePath = sidecar_rel.parse().map_err(StorageError::from)?;
    let folder_dir = folder.under(std::path::Path::new(&root_abs));
    Ok(Some(sidecar.under(&folder_dir)))
}

fn ensure_stack_destination_available(folder: &Path, filename: &str) -> Result<(), SyncError> {
    let io_error = |source| SyncError::Io {
        path: folder.to_owned(),
        source,
    };
    for entry in fs::read_dir(folder).map_err(io_error)? {
        let entry = entry.map_err(io_error)?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.eq_ignore_ascii_case(filename))
        {
            return Err(SyncError::StackDestinationExists(entry.path()));
        }
    }
    Ok(())
}

fn sanitize_slug(input: &str) -> String {
    let mut out = String::new();
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch.to_ascii_lowercase());
        } else if ch.is_whitespace() && !out.ends_with('_') {
            out.push('_');
        }
    }
    out.trim_matches('_').to_owned()
}
