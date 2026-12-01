//! Typed repository CRUD operations and FTS5 synchronization for all 11 tables.

use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::config::{AppConfig, AppPaths};
use crate::domain::{
    AgentNote, AssetId, ContentHash, CustomFieldDef, CustomFieldType, CustomFieldValue,
    CustomFields, FolderId, InvalidRootPath, LogicalAsset, NoteId, RelFilePath, RelFolderPath,
    Rendition, RenditionFormat, RenditionId, RenditionRole, RootId, Stack, StackId, TagId,
    TagNamespace, Tags, primary_rendition,
};

use super::{EntityKind, LibraryDb, StorageError};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootRecord {
    pub id: RootId,
    pub label: String,
    pub abs_path: PathBuf,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderRecord {
    pub id: FolderId,
    pub root_id: RootId,
    pub rel_path: RelFolderPath,
    pub parent_folder_id: Option<FolderId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackRecord {
    pub id: StackId,
    pub folder_id: Option<FolderId>,
    pub sidecar_rel_path: Option<RelFilePath>,
    pub title: String,
    pub cover_asset_id: Option<AssetId>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenditionRecord {
    pub id: RenditionId,
    pub asset_id: AssetId,
    pub filename: RelFilePath,
    pub format: RenditionFormat,
    pub role: RenditionRole,
    pub is_primary: bool,
    pub width: Option<NonZeroU32>,
    pub height: Option<NonZeroU32>,
    pub bytes: u64,
    pub blake3: ContentHash,
    pub mtime: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagRecord {
    pub id: TagId,
    pub kind: TagNamespace,
    pub name: String,
    pub color: Option<String>,
    pub sort_order: i32,
}

impl LibraryDb {
    /// Register a library root in SQLite and optionally persist it to `config.json`.
    pub fn add_root(
        &self,
        paths: Option<&AppPaths>,
        abs_path: &Path,
        label: Option<&str>,
    ) -> Result<RootRecord, StorageError> {
        if !abs_path.is_absolute() {
            return Err(InvalidRootPath(abs_path.to_owned()).into());
        }
        // Prefer the OS-canonical absolute path so later lookups that canonicalize
        // (e.g. macOS `/var` → `/private/var`) strip cleanly against the root.
        let canon_root = std::fs::canonicalize(abs_path).unwrap_or_else(|_| abs_path.to_owned());
        let abs_str = path_to_string(&canon_root)?;
        if let Some(existing) = self.get_root_by_path(&canon_root)? {
            if let Some(paths) = paths {
                let mut config = AppConfig::load_or_create(paths)?;
                config.add_watch_root(&canon_root);
                config.save(paths)?;
            }
            return Ok(existing);
        }
        let derived_label = label
            .map(ToOwned::to_owned)
            .or_else(|| {
                canon_root
                    .file_name()
                    .and_then(|name| name.to_str())
                    .map(ToOwned::to_owned)
            })
            .unwrap_or_else(|| abs_str.clone());
        let record = RootRecord {
            id: RootId::new(),
            label: derived_label,
            abs_path: canon_root.clone(),
            created_at: Utc::now(),
        };
        self.conn.execute(
            "INSERT INTO roots (id, label, abs_path, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![
                record.id.to_string(),
                record.label,
                abs_str,
                record.created_at.to_rfc3339(),
            ],
        )?;
        if let Some(paths) = paths {
            let mut config = AppConfig::load_or_create(paths)?;
            config.add_watch_root(&canon_root);
            config.save(paths)?;
        }
        Ok(record)
    }

    /// Remove a library root from SQLite and `config.json`. Never touches the OS directory.
    pub fn remove_root(
        &self,
        paths: Option<&AppPaths>,
        abs_path: &Path,
    ) -> Result<bool, StorageError> {
        let abs_str = path_to_string(abs_path)?;
        let affected = self
            .conn
            .execute("DELETE FROM roots WHERE abs_path = ?1", params![abs_str])?;
        if let Some(paths) = paths {
            let mut config = AppConfig::load_or_create(paths)?;
            config.remove_watch_root(abs_path);
            config.save(paths)?;
        }
        if affected > 0 {
            self.prune_orphan_fts()?;
        }
        Ok(affected > 0)
    }

    pub fn get_root_by_path(&self, abs_path: &Path) -> Result<Option<RootRecord>, StorageError> {
        let abs_str = path_to_string(abs_path)?;
        self.conn
            .query_row(
                "SELECT id, label, abs_path, created_at FROM roots WHERE abs_path = ?1",
                params![abs_str],
                row_to_root,
            )
            .optional()?
            .transpose()
    }

    pub fn get_root_by_id(&self, id: RootId) -> Result<Option<RootRecord>, StorageError> {
        self.conn
            .query_row(
                "SELECT id, label, abs_path, created_at FROM roots WHERE id = ?1",
                params![id.to_string()],
                row_to_root,
            )
            .optional()?
            .transpose()
    }

    pub fn list_roots(&self) -> Result<Vec<RootRecord>, StorageError> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, label, abs_path, created_at FROM roots ORDER BY abs_path ASC")?;
        let rows = stmt.query_map([], row_to_root)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// Ensure `rel_path` and every ancestor folder exist under `root_id`.
    pub fn ensure_folder(
        &self,
        root_id: RootId,
        rel_path: &RelFolderPath,
    ) -> Result<FolderRecord, StorageError> {
        ensure_folder_conn(&self.conn, root_id, rel_path)
    }

    pub fn list_folders(&self, root_id: Option<RootId>) -> Result<Vec<FolderRecord>, StorageError> {
        let mut out = Vec::new();
        if let Some(root_id) = root_id {
            let mut stmt = self.conn.prepare(
                "SELECT id, root_id, rel_path, parent_folder_id
                 FROM folders WHERE root_id = ?1 ORDER BY rel_path ASC",
            )?;
            let rows = stmt.query_map(params![root_id.to_string()], row_to_folder)?;
            for row in rows {
                out.push(row??);
            }
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT id, root_id, rel_path, parent_folder_id
                 FROM folders ORDER BY root_id ASC, rel_path ASC",
            )?;
            let rows = stmt.query_map([], row_to_folder)?;
            for row in rows {
                out.push(row??);
            }
        }
        Ok(out)
    }

    pub fn upsert_custom_field_def(&self, def: &CustomFieldDef) -> Result<(), StorageError> {
        upsert_custom_field_def_conn(&self.conn, def)
    }

    pub fn define_custom_field(
        &self,
        paths: &AppPaths,
        def: &CustomFieldDef,
    ) -> Result<(), StorageError> {
        if def.key.trim().is_empty() {
            return Err(StorageError::InvalidArgument(
                "custom field key cannot be empty".to_owned(),
            ));
        }
        self.upsert_custom_field_def(def)?;
        let mut config = AppConfig::load_or_create(paths)?;
        config.upsert_custom_field_def(def);
        config.save(paths)?;
        Ok(())
    }

    pub fn get_custom_field_def(&self, key: &str) -> Result<Option<CustomFieldDef>, StorageError> {
        get_custom_field_def_conn(&self.conn, key)
    }

    pub fn list_custom_field_defs(&self) -> Result<Vec<CustomFieldDef>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT key, label, field_type, options_json, sort_order
             FROM custom_field_defs ORDER BY sort_order ASC, key ASC",
        )?;
        let rows = stmt.query_map([], row_to_custom_field_def)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    pub fn ensure_tag(
        &self,
        kind: TagNamespace,
        name: &str,
        color: Option<&str>,
        sort_order: i32,
    ) -> Result<TagRecord, StorageError> {
        ensure_tag_conn(&self.conn, kind, name, color, sort_order)
    }

    pub fn add_asset_tag(
        &self,
        asset_id: AssetId,
        kind: TagNamespace,
        name: &str,
    ) -> Result<TagRecord, StorageError> {
        if !self.asset_exists(asset_id)? {
            return Err(StorageError::NotFound {
                entity: "asset",
                id: asset_id.to_string(),
            });
        }
        let tag = ensure_tag_conn(&self.conn, kind, name, None, 0)?;
        self.conn.execute(
            "INSERT OR IGNORE INTO asset_tags (asset_id, tag_id) VALUES (?1, ?2)",
            params![asset_id.to_string(), tag.id.to_string()],
        )?;
        self.sync_fts_for_asset(asset_id)?;
        Ok(tag)
    }

    pub fn remove_asset_tag(
        &self,
        asset_id: AssetId,
        kind: TagNamespace,
        name: &str,
    ) -> Result<bool, StorageError> {
        let affected = self.conn.execute(
            "DELETE FROM asset_tags
             WHERE asset_id = ?1 AND tag_id IN (
                 SELECT id FROM tags WHERE kind = ?2 AND name = ?3
             )",
            params![asset_id.to_string(), kind.as_str(), name],
        )?;
        if affected > 0 {
            self.sync_fts_for_asset(asset_id)?;
        }
        Ok(affected > 0)
    }

    pub fn get_asset_tags(&self, asset_id: AssetId) -> Result<Tags, StorageError> {
        get_asset_tags_conn(&self.conn, asset_id)
    }

    pub fn add_stack_tag(
        &self,
        stack_id: StackId,
        kind: TagNamespace,
        name: &str,
    ) -> Result<TagRecord, StorageError> {
        if !self.stack_exists(stack_id)? {
            return Err(StorageError::NotFound {
                entity: "stack",
                id: stack_id.to_string(),
            });
        }
        let tag = ensure_tag_conn(&self.conn, kind, name, None, 0)?;
        self.conn.execute(
            "INSERT OR IGNORE INTO stack_tags (stack_id, tag_id) VALUES (?1, ?2)",
            params![stack_id.to_string(), tag.id.to_string()],
        )?;
        self.sync_fts_for_stack(stack_id)?;
        Ok(tag)
    }

    pub fn remove_stack_tag(
        &self,
        stack_id: StackId,
        kind: TagNamespace,
        name: &str,
    ) -> Result<bool, StorageError> {
        let affected = self.conn.execute(
            "DELETE FROM stack_tags
             WHERE stack_id = ?1 AND tag_id IN (
                 SELECT id FROM tags WHERE kind = ?2 AND name = ?3
             )",
            params![stack_id.to_string(), kind.as_str(), name],
        )?;
        if affected > 0 {
            self.sync_fts_for_stack(stack_id)?;
        }
        Ok(affected > 0)
    }

    pub fn get_stack_tags(&self, stack_id: StackId) -> Result<Tags, StorageError> {
        get_stack_tags_conn(&self.conn, stack_id)
    }

    pub fn set_custom_field_value(
        &self,
        entity_kind: EntityKind,
        entity_id: &str,
        key: &str,
        value: &CustomFieldValue,
    ) -> Result<(), StorageError> {
        let def = self
            .get_custom_field_def(key)?
            .ok_or_else(|| StorageError::NotFound {
                entity: "custom_field_def",
                id: key.to_owned(),
            })?;
        def.validate_value(value)?;
        upsert_custom_field_value_conn(&self.conn, entity_kind, entity_id, key, value)?;
        self.sync_fts_for_entity(entity_kind, entity_id)?;
        Ok(())
    }

    pub fn remove_custom_field_value(
        &self,
        entity_kind: EntityKind,
        entity_id: &str,
        key: &str,
    ) -> Result<bool, StorageError> {
        let affected = self.conn.execute(
            "DELETE FROM custom_field_values
             WHERE entity_kind = ?1 AND entity_id = ?2 AND field_key = ?3",
            params![entity_kind.as_str(), entity_id, key],
        )?;
        if affected > 0 {
            self.sync_fts_for_entity(entity_kind, entity_id)?;
        }
        Ok(affected > 0)
    }

    pub fn get_custom_field_values(
        &self,
        entity_kind: EntityKind,
        entity_id: &str,
    ) -> Result<CustomFields, StorageError> {
        get_custom_field_values_conn(&self.conn, entity_kind, entity_id)
    }

    pub fn add_agent_note(
        &self,
        entity_kind: EntityKind,
        entity_id: &str,
        note: &AgentNote,
    ) -> Result<(), StorageError> {
        self.conn.execute(
            "INSERT OR REPLACE INTO agent_notes (id, entity_kind, entity_id, author, body, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                note.id.to_string(),
                entity_kind.as_str(),
                entity_id,
                note.author,
                note.body,
                note.created_at.to_rfc3339(),
            ],
        )?;
        self.sync_fts_for_entity(entity_kind, entity_id)?;
        Ok(())
    }

    pub fn list_agent_notes(
        &self,
        entity_kind: EntityKind,
        entity_id: &str,
    ) -> Result<Vec<AgentNote>, StorageError> {
        list_agent_notes_conn(&self.conn, entity_kind, entity_id)
    }

    /// Update an existing agent or creator note body and refresh FTS5.
    pub fn update_agent_note(&self, note_id: NoteId, new_body: &str) -> Result<bool, StorageError> {
        let row: Option<(String, String)> = self
            .conn
            .query_row(
                "SELECT entity_kind, entity_id FROM agent_notes WHERE id = ?1",
                params![note_id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((kind_str, entity_id)) = row else {
            return Ok(false);
        };
        let affected = self.conn.execute(
            "UPDATE agent_notes SET body = ?1 WHERE id = ?2",
            params![new_body, note_id.to_string()],
        )?;
        let kind = if kind_str == "stack" {
            EntityKind::Stack
        } else {
            EntityKind::Asset
        };
        self.sync_fts_for_entity(kind, &entity_id)?;
        Ok(affected > 0)
    }

    /// Replace an asset's `state` tag (clearing prior state tags on the asset and inserting `state`
    /// if `Some`).
    pub fn set_asset_state(
        &self,
        asset_id: AssetId,
        state: Option<&str>,
    ) -> Result<(), StorageError> {
        let aid = asset_id.to_string();
        self.conn.execute(
            "DELETE FROM asset_tags
             WHERE asset_id = ?1
               AND tag_id IN (SELECT id FROM tags WHERE kind = 'state')",
            params![aid],
        )?;
        if let Some(name) = state.map(str::trim).filter(|s| !s.is_empty()) {
            self.add_asset_tag(asset_id, TagNamespace::State, name)?;
        } else {
            self.sync_fts_for_asset(asset_id)?;
        }
        Ok(())
    }

    /// Set which sibling rendition of `asset_id` is marked `is_primary = 1`.
    pub fn set_primary_rendition(
        &self,
        asset_id: AssetId,
        filename: &str,
    ) -> Result<(), StorageError> {
        let aid = asset_id.to_string();
        let exists: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM renditions WHERE asset_id = ?1 AND filename = ?2",
            params![aid, filename],
            |row| row.get(0),
        )?;
        if exists == 0 {
            return Err(StorageError::NotFound {
                entity: "rendition",
                id: format!("{asset_id}/{filename}"),
            });
        }
        self.conn.execute(
            "UPDATE renditions SET is_primary = CASE WHEN filename = ?2 THEN 1 ELSE 0 END WHERE asset_id = ?1",
            params![aid, filename],
        )?;
        Ok(())
    }

    /// Update a stack member's `variant_label` and/or `stack_order`.
    pub fn update_stack_member_meta(
        &self,
        asset_id: AssetId,
        variant_label: Option<Option<&str>>,
        stack_order: Option<u32>,
    ) -> Result<(), StorageError> {
        let aid = asset_id.to_string();
        if let Some(label_opt) = variant_label {
            let cleaned = label_opt.map(str::trim).filter(|s| !s.is_empty());
            self.conn.execute(
                "UPDATE assets SET variant_label = ?1 WHERE id = ?2",
                params![cleaned, aid],
            )?;
        }
        if let Some(order) = stack_order {
            self.conn.execute(
                "UPDATE assets SET stack_order = ?1 WHERE id = ?2",
                params![i64::from(order), aid],
            )?;
        }
        Ok(())
    }

    /// Update an asset's human-readable title and refresh FTS5.
    pub fn set_asset_title(
        &self,
        asset_id: AssetId,
        title: Option<&str>,
    ) -> Result<(), StorageError> {
        let cleaned = title.map(str::trim).filter(|s| !s.is_empty());
        self.conn.execute(
            "UPDATE assets SET title = ?1 WHERE id = ?2",
            params![cleaned, asset_id.to_string()],
        )?;
        self.sync_fts_for_asset(asset_id)?;
        Ok(())
    }

    /// Set or clear an asset's remix lineage (`parent_asset_id`).
    pub fn set_asset_parent(
        &self,
        asset_id: AssetId,
        parent_id: Option<AssetId>,
    ) -> Result<(), StorageError> {
        let parent_str = parent_id.map(|id| id.to_string());
        self.conn.execute(
            "UPDATE assets SET parent_asset_id = ?1 WHERE id = ?2",
            params![parent_str, asset_id.to_string()],
        )?;
        Ok(())
    }

    /// List direct remix descendants (`assets.parent_asset_id == parent_id`).
    pub fn list_derived_assets(
        &self,
        parent_id: AssetId,
    ) -> Result<Vec<(AssetId, String)>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, stem FROM assets WHERE parent_asset_id = ?1 ORDER BY stem ASC, id ASC",
        )?;
        let rows = stmt.query_map(params![parent_id.to_string()], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id_str, stem) = row?;
            let id: AssetId = id_str.parse().map_err(|_| {
                StorageError::InvalidRowData(format!("invalid derived asset_id {id_str:?}"))
            })?;
            out.push((id, stem));
        }
        Ok(out)
    }

    /// Upsert a standalone `<stem>.tl.json` logical asset into SQLite + `search_fts`.
    /// If `asset.stack_id` is set (cross-folder stack), ensures the `stacks` header exists.
    pub fn upsert_asset_sidecar(
        &mut self,
        root_id: RootId,
        folder_rel_path: &RelFolderPath,
        sidecar_rel_path: &RelFilePath,
        asset: &LogicalAsset,
        rendition_mtimes: &BTreeMap<RelFilePath, i64>,
    ) -> Result<(), StorageError> {
        let tx = self.conn.transaction()?;
        upsert_asset_sidecar_conn(
            &tx,
            root_id,
            folder_rel_path,
            sidecar_rel_path,
            asset,
            rendition_mtimes,
            true,
        )?;
        sync_fts_for_asset_conn(&tx, asset.asset_id)?;
        tx.commit()?;
        Ok(())
    }

    /// Upsert a same-folder `<stack_slug>.tlstack.json` stack and all of its member assets into SQLite + `search_fts`.
    pub fn upsert_stack_sidecar(
        &mut self,
        root_id: RootId,
        folder_rel_path: &RelFolderPath,
        sidecar_rel_path: &RelFilePath,
        stack: &Stack,
        rendition_mtimes: &BTreeMap<RelFilePath, i64>,
    ) -> Result<(), StorageError> {
        let tx = self.conn.transaction()?;
        upsert_stack_sidecar_conn(
            &tx,
            root_id,
            folder_rel_path,
            sidecar_rel_path,
            stack,
            rendition_mtimes,
            true,
        )?;
        for member in &stack.members {
            sync_fts_for_asset_conn(&tx, member.asset_id)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn delete_asset(&mut self, asset_id: AssetId) -> Result<bool, StorageError> {
        let tx = self.conn.transaction()?;
        let rowid: Option<i64> = tx
            .query_row(
                "SELECT rowid FROM assets WHERE id = ?1",
                params![asset_id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(rowid) = rowid {
            tx.execute("DELETE FROM search_fts WHERE rowid = ?1", params![rowid])?;
        }
        tx.execute(
            "DELETE FROM custom_field_values WHERE entity_kind = 'asset' AND entity_id = ?1",
            params![asset_id.to_string()],
        )?;
        tx.execute(
            "DELETE FROM agent_notes WHERE entity_kind = 'asset' AND entity_id = ?1",
            params![asset_id.to_string()],
        )?;
        let affected = tx.execute(
            "DELETE FROM assets WHERE id = ?1",
            params![asset_id.to_string()],
        )?;
        tx.commit()?;
        Ok(affected > 0)
    }

    pub fn sync_fts_for_asset(&self, asset_id: AssetId) -> Result<(), StorageError> {
        sync_fts_for_asset_conn(&self.conn, asset_id)
    }

    pub fn sync_fts_for_stack(&self, stack_id: StackId) -> Result<(), StorageError> {
        let mut stmt = self
            .conn
            .prepare("SELECT id FROM assets WHERE stack_id = ?1")?;
        let ids: Vec<String> = stmt
            .query_map(params![stack_id.to_string()], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        for id in ids {
            let asset_id: AssetId = id
                .parse()
                .map_err(|_| StorageError::InvalidRowData(format!("invalid asset_id {id:?}")))?;
            sync_fts_for_asset_conn(&self.conn, asset_id)?;
        }
        Ok(())
    }

    pub fn rebuild_all_fts(&mut self) -> Result<usize, StorageError> {
        let tx = self.conn.transaction()?;
        let count = rebuild_all_fts_conn(&tx)?;
        tx.commit()?;
        Ok(count)
    }

    fn sync_fts_for_entity(
        &self,
        entity_kind: EntityKind,
        entity_id: &str,
    ) -> Result<(), StorageError> {
        match entity_kind {
            EntityKind::Asset => {
                let asset_id: AssetId = entity_id.parse().map_err(|_| {
                    StorageError::InvalidArgument(format!("invalid asset_id {entity_id:?}"))
                })?;
                self.sync_fts_for_asset(asset_id)
            }
            EntityKind::Stack => {
                let stack_id: StackId = entity_id.parse().map_err(|_| {
                    StorageError::InvalidArgument(format!("invalid stack_id {entity_id:?}"))
                })?;
                self.sync_fts_for_stack(stack_id)
            }
        }
    }

    fn prune_orphan_fts(&self) -> Result<(), StorageError> {
        self.conn.execute(
            "DELETE FROM search_fts WHERE rowid NOT IN (SELECT rowid FROM assets)",
            [],
        )?;
        Ok(())
    }
}

pub(crate) fn ensure_folder_conn(
    conn: &Connection,
    root_id: RootId,
    rel_path: &RelFolderPath,
) -> Result<FolderRecord, StorageError> {
    if let Some(existing) = conn
        .query_row(
            "SELECT id, root_id, rel_path, parent_folder_id
             FROM folders WHERE root_id = ?1 AND rel_path = ?2",
            params![root_id.to_string(), rel_path.as_str()],
            row_to_folder,
        )
        .optional()?
        .transpose()?
    {
        return Ok(existing);
    }

    let parent_folder_id = if rel_path.as_str().is_empty() {
        None
    } else {
        let parent_str = match rel_path.as_str().rsplit_once('/') {
            Some((prefix, _)) => prefix,
            None => "",
        };
        let parent_rel: RelFolderPath = parent_str.parse()?;
        Some(ensure_folder_conn(conn, root_id, &parent_rel)?.id)
    };

    let record = FolderRecord {
        id: FolderId::new(),
        root_id,
        rel_path: rel_path.clone(),
        parent_folder_id,
    };
    conn.execute(
        "INSERT INTO folders (id, root_id, rel_path, parent_folder_id)
         VALUES (?1, ?2, ?3, ?4)",
        params![
            record.id.to_string(),
            record.root_id.to_string(),
            record.rel_path.as_str(),
            record.parent_folder_id.map(|id| id.to_string()),
        ],
    )?;
    Ok(record)
}

pub(crate) fn upsert_custom_field_def_conn(
    conn: &Connection,
    def: &CustomFieldDef,
) -> Result<(), StorageError> {
    let options_json = serde_json::to_string(&def.options)
        .map_err(|err| StorageError::InvalidArgument(err.to_string()))?;
    conn.execute(
        "INSERT INTO custom_field_defs (key, label, field_type, options_json, sort_order)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(key) DO UPDATE SET
             label = excluded.label,
             field_type = excluded.field_type,
             options_json = excluded.options_json,
             sort_order = excluded.sort_order",
        params![
            def.key,
            def.label,
            def.field_type.as_str(),
            options_json,
            def.sort_order,
        ],
    )?;
    Ok(())
}

pub(crate) fn get_custom_field_def_conn(
    conn: &Connection,
    key: &str,
) -> Result<Option<CustomFieldDef>, StorageError> {
    conn.query_row(
        "SELECT key, label, field_type, options_json, sort_order
         FROM custom_field_defs WHERE key = ?1",
        params![key],
        row_to_custom_field_def,
    )
    .optional()?
    .transpose()
}

pub(crate) fn ensure_custom_field_def_inferred(
    conn: &Connection,
    key: &str,
    value: &CustomFieldValue,
) -> Result<(), StorageError> {
    if get_custom_field_def_conn(conn, key)?.is_some() {
        return Ok(());
    }
    let field_type = match value {
        CustomFieldValue::Text(_) => CustomFieldType::Text,
        CustomFieldValue::Number(_) => CustomFieldType::Number,
        CustomFieldValue::Boolean(_) => CustomFieldType::Boolean,
    };
    let def = CustomFieldDef {
        key: key.to_owned(),
        label: key.to_owned(),
        field_type,
        options: Vec::new(),
        sort_order: 0,
    };
    upsert_custom_field_def_conn(conn, &def)
}

pub(crate) fn upsert_custom_field_value_conn(
    conn: &Connection,
    entity_kind: EntityKind,
    entity_id: &str,
    key: &str,
    value: &CustomFieldValue,
) -> Result<(), StorageError> {
    let (value_text, value_num, value_bool): (Option<String>, Option<f64>, Option<i64>) =
        match value {
            CustomFieldValue::Text(s) => (Some(s.clone()), None, None),
            CustomFieldValue::Number(n) => (None, n.as_f64(), None),
            CustomFieldValue::Boolean(b) => (None, None, Some(i64::from(*b))),
        };
    conn.execute(
        "INSERT INTO custom_field_values
            (entity_kind, entity_id, field_key, value_text, value_num, value_bool)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(entity_kind, entity_id, field_key) DO UPDATE SET
            value_text = excluded.value_text,
            value_num = excluded.value_num,
            value_bool = excluded.value_bool",
        params![
            entity_kind.as_str(),
            entity_id,
            key,
            value_text,
            value_num,
            value_bool,
        ],
    )?;
    Ok(())
}

pub(crate) fn ensure_tag_conn(
    conn: &Connection,
    kind: TagNamespace,
    name: &str,
    color: Option<&str>,
    sort_order: i32,
) -> Result<TagRecord, StorageError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(StorageError::InvalidArgument(
            "tag name cannot be empty".to_owned(),
        ));
    }
    if let Some(existing) = conn
        .query_row(
            "SELECT id, kind, name, color, sort_order FROM tags WHERE kind = ?1 AND name = ?2",
            params![kind.as_str(), trimmed],
            row_to_tag,
        )
        .optional()?
        .transpose()?
    {
        return Ok(existing);
    }
    let record = TagRecord {
        id: TagId::new(),
        kind,
        name: trimmed.to_owned(),
        color: color.map(ToOwned::to_owned),
        sort_order,
    };
    conn.execute(
        "INSERT INTO tags (id, kind, name, color, sort_order) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            record.id.to_string(),
            record.kind.as_str(),
            record.name,
            record.color,
            record.sort_order,
        ],
    )?;
    Ok(record)
}

pub(crate) fn upsert_asset_sidecar_conn(
    conn: &Connection,
    root_id: RootId,
    folder_rel_path: &RelFolderPath,
    sidecar_rel_path: &RelFilePath,
    asset: &LogicalAsset,
    rendition_mtimes: &BTreeMap<RelFilePath, i64>,
    link_parent: bool,
) -> Result<(), StorageError> {
    let folder = ensure_folder_conn(conn, root_id, folder_rel_path)?;
    if let Some(stack_id) = asset.stack_id {
        let exists: i64 = conn.query_row(
            "SELECT COUNT(*) FROM stacks WHERE id = ?1",
            params![stack_id.to_string()],
            |row| row.get(0),
        )?;
        if exists == 0 {
            let stack_title = asset.title.as_deref().unwrap_or(&asset.stem);
            conn.execute(
                "INSERT INTO stacks (id, folder_id, sidecar_rel_path, title, cover_asset_id, updated_at)
                 VALUES (?1, NULL, NULL, ?2, ?3, ?4)",
                params![
                    stack_id.to_string(),
                    stack_title,
                    asset.asset_id.to_string(),
                    asset.updated_at.to_rfc3339(),
                ],
            )?;
        }
    }

    let parent_id_str = if link_parent {
        match asset.parent_asset_id {
            Some(pid) => {
                let exists: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM assets WHERE id = ?1",
                    params![pid.to_string()],
                    |row| row.get(0),
                )?;
                if exists > 0 {
                    Some(pid.to_string())
                } else {
                    None
                }
            }
            None => None,
        }
    } else {
        None
    };

    conn.execute(
        "INSERT INTO assets
            (id, folder_id, stack_id, stem, title, variant_label, stack_order, parent_asset_id, sidecar_rel_path, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(id) DO UPDATE SET
            folder_id = excluded.folder_id,
            stack_id = excluded.stack_id,
            stem = excluded.stem,
            title = excluded.title,
            variant_label = excluded.variant_label,
            stack_order = excluded.stack_order,
            parent_asset_id = excluded.parent_asset_id,
            sidecar_rel_path = excluded.sidecar_rel_path,
            updated_at = excluded.updated_at",
        params![
            asset.asset_id.to_string(),
            folder.id.to_string(),
            asset.stack_id.map(|id| id.to_string()),
            asset.stem,
            asset.title,
            asset.variant_label,
            asset.order.map(i64::from),
            parent_id_str,
            sidecar_rel_path.as_str(),
            asset.updated_at.to_rfc3339(),
        ],
    )?;

    replace_renditions_conn(conn, asset.asset_id, &asset.renditions, rendition_mtimes)?;
    replace_asset_tags_conn(conn, asset.asset_id, &asset.tags)?;
    replace_custom_fields_conn(
        conn,
        EntityKind::Asset,
        &asset.asset_id.to_string(),
        &asset.custom_fields,
    )?;
    replace_agent_notes_conn(
        conn,
        EntityKind::Asset,
        &asset.asset_id.to_string(),
        &asset.agent_notes,
    )?;
    Ok(())
}

pub(crate) fn upsert_stack_sidecar_conn(
    conn: &Connection,
    root_id: RootId,
    folder_rel_path: &RelFolderPath,
    sidecar_rel_path: &RelFilePath,
    stack: &Stack,
    rendition_mtimes: &BTreeMap<RelFilePath, i64>,
    link_parents: bool,
) -> Result<(), StorageError> {
    let folder = ensure_folder_conn(conn, root_id, folder_rel_path)?;
    conn.execute(
        "INSERT INTO stacks (id, folder_id, sidecar_rel_path, title, cover_asset_id, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(id) DO UPDATE SET
            folder_id = excluded.folder_id,
            sidecar_rel_path = excluded.sidecar_rel_path,
            title = excluded.title,
            cover_asset_id = excluded.cover_asset_id,
            updated_at = excluded.updated_at",
        params![
            stack.stack_id.to_string(),
            folder.id.to_string(),
            sidecar_rel_path.as_str(),
            stack.title,
            stack.cover_asset_id.to_string(),
            stack.updated_at.to_rfc3339(),
        ],
    )?;

    replace_stack_tags_conn(conn, stack.stack_id, &stack.tags)?;
    replace_custom_fields_conn(
        conn,
        EntityKind::Stack,
        &stack.stack_id.to_string(),
        &stack.custom_fields,
    )?;
    replace_agent_notes_conn(
        conn,
        EntityKind::Stack,
        &stack.stack_id.to_string(),
        &stack.agent_notes,
    )?;

    // First pass: upsert all member assets with parent_asset_id = NULL so sibling references work.
    for member in &stack.members {
        let stem = derive_member_stem(&member.renditions, member.asset_id);
        conn.execute(
            "INSERT INTO assets
                (id, folder_id, stack_id, stem, title, variant_label, stack_order, parent_asset_id, sidecar_rel_path, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, ?9)
             ON CONFLICT(id) DO UPDATE SET
                folder_id = excluded.folder_id,
                stack_id = excluded.stack_id,
                stem = excluded.stem,
                title = excluded.title,
                variant_label = excluded.variant_label,
                stack_order = excluded.stack_order,
                parent_asset_id = NULL,
                sidecar_rel_path = excluded.sidecar_rel_path,
                updated_at = excluded.updated_at",
            params![
                member.asset_id.to_string(),
                folder.id.to_string(),
                stack.stack_id.to_string(),
                stem,
                Some(stack.title.as_str()),
                member.variant_label,
                i64::from(member.order),
                sidecar_rel_path.as_str(),
                stack.updated_at.to_rfc3339(),
            ],
        )?;

        replace_renditions_conn(conn, member.asset_id, &member.renditions, rendition_mtimes)?;

        let mut member_tags = Tags::default();
        if let Some(state_override) = &member.state_override {
            member_tags.state.push(state_override.clone());
        }
        replace_asset_tags_conn(conn, member.asset_id, &member_tags)?;
        replace_custom_fields_conn(
            conn,
            EntityKind::Asset,
            &member.asset_id.to_string(),
            &member.custom_fields_override,
        )?;
        replace_agent_notes_conn(
            conn,
            EntityKind::Asset,
            &member.asset_id.to_string(),
            &member.agent_notes,
        )?;
    }

    if link_parents {
        for member in &stack.members {
            if let Some(parent_id) = member.parent_asset_id {
                conn.execute(
                    "UPDATE assets SET parent_asset_id = ?1 WHERE id = ?2",
                    params![parent_id.to_string(), member.asset_id.to_string()],
                )?;
            }
        }
    }

    Ok(())
}

pub(crate) fn derive_member_stem(renditions: &[Rendition], asset_id: AssetId) -> String {
    primary_rendition(renditions)
        .or_else(|| renditions.first())
        .and_then(|r| {
            let file_name = r.filename.as_str().rsplit('/').next()?;
            Some(
                file_name
                    .rsplit_once('.')
                    .map_or(file_name, |(stem, _)| stem)
                    .to_owned(),
            )
        })
        .unwrap_or_else(|| asset_id.to_string())
}

fn replace_renditions_conn(
    conn: &Connection,
    asset_id: AssetId,
    renditions: &[Rendition],
    mtimes: &BTreeMap<RelFilePath, i64>,
) -> Result<(), StorageError> {
    conn.execute(
        "DELETE FROM renditions WHERE asset_id = ?1",
        params![asset_id.to_string()],
    )?;
    let chosen_primary = primary_rendition(renditions).map(|r| r.filename.as_str());
    for rendition in renditions {
        let is_primary = rendition.is_primary
            || chosen_primary.is_some_and(|p| p == rendition.filename.as_str());
        let mtime = mtimes.get(&rendition.filename).copied();
        conn.execute(
            "INSERT INTO renditions
                (id, asset_id, filename, format, role, is_primary, width, height, bytes, blake3, mtime)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                RenditionId::new().to_string(),
                asset_id.to_string(),
                rendition.filename.as_str(),
                rendition.format.as_str(),
                rendition.role.as_str(),
                i64::from(is_primary),
                rendition.width.map(|v| i64::from(v.get())),
                rendition.height.map(|v| i64::from(v.get())),
                i64::try_from(rendition.bytes).unwrap_or(i64::MAX),
                rendition.blake3.as_hex(),
                mtime,
            ],
        )?;
    }
    Ok(())
}

fn replace_asset_tags_conn(
    conn: &Connection,
    asset_id: AssetId,
    tags: &Tags,
) -> Result<(), StorageError> {
    conn.execute(
        "DELETE FROM asset_tags WHERE asset_id = ?1",
        params![asset_id.to_string()],
    )?;
    for (ns, names) in [
        (TagNamespace::User, &tags.user),
        (TagNamespace::Collection, &tags.collection),
        (TagNamespace::State, &tags.state),
    ] {
        for name in names {
            let tag = ensure_tag_conn(conn, ns, name, None, 0)?;
            conn.execute(
                "INSERT OR IGNORE INTO asset_tags (asset_id, tag_id) VALUES (?1, ?2)",
                params![asset_id.to_string(), tag.id.to_string()],
            )?;
        }
    }
    Ok(())
}

fn replace_stack_tags_conn(
    conn: &Connection,
    stack_id: StackId,
    tags: &Tags,
) -> Result<(), StorageError> {
    conn.execute(
        "DELETE FROM stack_tags WHERE stack_id = ?1",
        params![stack_id.to_string()],
    )?;
    for (ns, names) in [
        (TagNamespace::User, &tags.user),
        (TagNamespace::Collection, &tags.collection),
        (TagNamespace::State, &tags.state),
    ] {
        for name in names {
            let tag = ensure_tag_conn(conn, ns, name, None, 0)?;
            conn.execute(
                "INSERT OR IGNORE INTO stack_tags (stack_id, tag_id) VALUES (?1, ?2)",
                params![stack_id.to_string(), tag.id.to_string()],
            )?;
        }
    }
    Ok(())
}

fn replace_custom_fields_conn(
    conn: &Connection,
    entity_kind: EntityKind,
    entity_id: &str,
    fields: &CustomFields,
) -> Result<(), StorageError> {
    conn.execute(
        "DELETE FROM custom_field_values WHERE entity_kind = ?1 AND entity_id = ?2",
        params![entity_kind.as_str(), entity_id],
    )?;
    for (key, value) in fields {
        ensure_custom_field_def_inferred(conn, key, value)?;
        upsert_custom_field_value_conn(conn, entity_kind, entity_id, key, value)?;
    }
    Ok(())
}

fn replace_agent_notes_conn(
    conn: &Connection,
    entity_kind: EntityKind,
    entity_id: &str,
    notes: &[AgentNote],
) -> Result<(), StorageError> {
    conn.execute(
        "DELETE FROM agent_notes WHERE entity_kind = ?1 AND entity_id = ?2",
        params![entity_kind.as_str(), entity_id],
    )?;
    for note in notes {
        conn.execute(
            "INSERT OR REPLACE INTO agent_notes (id, entity_kind, entity_id, author, body, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                note.id.to_string(),
                entity_kind.as_str(),
                entity_id,
                note.author,
                note.body,
                note.created_at.to_rfc3339(),
            ],
        )?;
    }
    Ok(())
}

pub(crate) fn sync_fts_for_asset_conn(
    conn: &Connection,
    asset_id: AssetId,
) -> Result<(), StorageError> {
    let asset_id_str = asset_id.to_string();
    struct AssetFtsRow {
        rowid: i64,
        stem: String,
        title: Option<String>,
        variant_label: Option<String>,
        stack_id: Option<String>,
    }

    let row: Option<AssetFtsRow> = conn
        .query_row(
            "SELECT a.rowid, a.stem, a.title, a.variant_label, a.stack_id
             FROM assets a WHERE a.id = ?1",
            params![asset_id_str],
            |row| {
                Ok(AssetFtsRow {
                    rowid: row.get(0)?,
                    stem: row.get(1)?,
                    title: row.get(2)?,
                    variant_label: row.get(3)?,
                    stack_id: row.get(4)?,
                })
            },
        )
        .optional()?;
    let Some(AssetFtsRow {
        rowid,
        stem,
        title,
        variant_label,
        stack_id,
    }) = row
    else {
        return Ok(());
    };

    let mut title_parts = Vec::new();
    if let Some(t) = title {
        title_parts.push(t);
    }
    if let Some(ref sid) = stack_id
        && let Some(stitle) = conn
            .query_row(
                "SELECT title FROM stacks WHERE id = ?1",
                params![sid],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        && !title_parts.contains(&stitle)
    {
        title_parts.push(stitle);
    }

    let mut stem_parts = vec![stem];
    if let Some(vl) = variant_label {
        stem_parts.push(vl);
    }

    let mut tag_parts: Vec<String> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT t.name FROM tags t
             JOIN asset_tags at ON at.tag_id = t.id
             WHERE at.asset_id = ?1",
        )?;
        for name in stmt.query_map(params![asset_id_str], |r| r.get::<_, String>(0))? {
            tag_parts.push(name?);
        }
    }
    if let Some(ref sid) = stack_id {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT t.name FROM tags t
             JOIN stack_tags st ON st.tag_id = t.id
             WHERE st.stack_id = ?1",
        )?;
        for name in stmt.query_map(params![sid], |r| r.get::<_, String>(0))? {
            let n = name?;
            if !tag_parts.contains(&n) {
                tag_parts.push(n);
            }
        }
    }

    let mut custom_parts: Vec<String> = Vec::new();
    collect_custom_text(conn, EntityKind::Asset, &asset_id_str, &mut custom_parts)?;
    if let Some(ref sid) = stack_id {
        collect_custom_text(conn, EntityKind::Stack, sid, &mut custom_parts)?;
    }

    let mut note_parts: Vec<String> = Vec::new();
    collect_note_text(conn, EntityKind::Asset, &asset_id_str, &mut note_parts)?;
    if let Some(ref sid) = stack_id {
        collect_note_text(conn, EntityKind::Stack, sid, &mut note_parts)?;
    }

    conn.execute("DELETE FROM search_fts WHERE rowid = ?1", params![rowid])?;
    conn.execute(
        "INSERT INTO search_fts (rowid, asset_id, title, stem, tags, custom_text, notes)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            rowid,
            asset_id_str,
            title_parts.join(" "),
            stem_parts.join(" "),
            tag_parts.join(" "),
            custom_parts.join(" "),
            note_parts.join(" "),
        ],
    )?;
    Ok(())
}

pub(crate) fn rebuild_all_fts_conn(conn: &Connection) -> Result<usize, StorageError> {
    conn.execute("DELETE FROM search_fts", [])?;
    let mut stmt = conn.prepare("SELECT id FROM assets")?;
    let ids: Vec<String> = stmt
        .query_map([], |row| row.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let mut count = 0;
    for id in ids {
        let asset_id: AssetId = id
            .parse()
            .map_err(|_| StorageError::InvalidRowData(format!("invalid asset_id {id:?}")))?;
        sync_fts_for_asset_conn(conn, asset_id)?;
        count += 1;
    }
    Ok(count)
}

fn collect_custom_text(
    conn: &Connection,
    entity_kind: EntityKind,
    entity_id: &str,
    out: &mut Vec<String>,
) -> Result<(), StorageError> {
    let mut stmt = conn.prepare(
        "SELECT field_key, value_text, value_num, value_bool
         FROM custom_field_values WHERE entity_kind = ?1 AND entity_id = ?2",
    )?;
    let rows = stmt.query_map(params![entity_kind.as_str(), entity_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, Option<f64>>(2)?,
            r.get::<_, Option<i64>>(3)?,
        ))
    })?;
    for row in rows {
        let (key, text, num, boolean) = row?;
        if let Some(t) = text {
            out.push(format!("{key} {t}"));
        } else if let Some(n) = num {
            out.push(format!("{key} {n}"));
        } else if let Some(b) = boolean {
            out.push(format!("{key} {}", if b != 0 { "true" } else { "false" }));
        }
    }
    Ok(())
}

fn collect_note_text(
    conn: &Connection,
    entity_kind: EntityKind,
    entity_id: &str,
    out: &mut Vec<String>,
) -> Result<(), StorageError> {
    let mut stmt = conn.prepare(
        "SELECT author, body FROM agent_notes
         WHERE entity_kind = ?1 AND entity_id = ?2 ORDER BY created_at ASC",
    )?;
    let rows = stmt.query_map(params![entity_kind.as_str(), entity_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (author, body) = row?;
        out.push(author);
        out.push(body);
    }
    Ok(())
}

pub(crate) fn get_asset_tags_conn(
    conn: &Connection,
    asset_id: AssetId,
) -> Result<Tags, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT t.kind, t.name FROM tags t
         JOIN asset_tags at ON at.tag_id = t.id
         WHERE at.asset_id = ?1
         ORDER BY t.kind ASC, t.sort_order ASC, t.name ASC",
    )?;
    collect_tags(stmt.query_map(params![asset_id.to_string()], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?)
}

pub(crate) fn get_stack_tags_conn(
    conn: &Connection,
    stack_id: StackId,
) -> Result<Tags, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT t.kind, t.name FROM tags t
         JOIN stack_tags st ON st.tag_id = t.id
         WHERE st.stack_id = ?1
         ORDER BY t.kind ASC, t.sort_order ASC, t.name ASC",
    )?;
    collect_tags(stmt.query_map(params![stack_id.to_string()], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?)
}

fn collect_tags<I>(rows: I) -> Result<Tags, StorageError>
where
    I: Iterator<Item = rusqlite::Result<(String, String)>>,
{
    let mut tags = Tags::default();
    for row in rows {
        let (kind_str, name) = row?;
        let ns: TagNamespace = kind_str
            .parse()
            .map_err(|_| StorageError::InvalidRowData(format!("invalid tag kind {kind_str:?}")))?;
        match ns {
            TagNamespace::User => tags.user.push(name),
            TagNamespace::Collection => tags.collection.push(name),
            TagNamespace::State => tags.state.push(name),
        }
    }
    Ok(tags)
}

pub(crate) fn get_custom_field_values_conn(
    conn: &Connection,
    entity_kind: EntityKind,
    entity_id: &str,
) -> Result<CustomFields, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT field_key, value_text, value_num, value_bool
         FROM custom_field_values
         WHERE entity_kind = ?1 AND entity_id = ?2
         ORDER BY field_key ASC",
    )?;
    let rows = stmt.query_map(params![entity_kind.as_str(), entity_id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, Option<f64>>(2)?,
            row.get::<_, Option<i64>>(3)?,
        ))
    })?;
    let mut out = CustomFields::new();
    for row in rows {
        let (key, text, num, boolean) = row?;
        if let Some(t) = text {
            out.insert(key, CustomFieldValue::Text(t));
        } else if let Some(n) = num {
            let number = if n.fract() == 0.0 && n >= i64::MIN as f64 && n <= i64::MAX as f64 {
                serde_json::Number::from(n as i64)
            } else {
                serde_json::Number::from_f64(n).ok_or_else(|| {
                    StorageError::InvalidRowData(format!("non-finite custom field number {n}"))
                })?
            };
            out.insert(key, CustomFieldValue::Number(number));
        } else if let Some(b) = boolean {
            out.insert(key, CustomFieldValue::Boolean(b != 0));
        }
    }
    Ok(out)
}

pub(crate) fn list_agent_notes_conn(
    conn: &Connection,
    entity_kind: EntityKind,
    entity_id: &str,
) -> Result<Vec<AgentNote>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT id, author, body, created_at
         FROM agent_notes
         WHERE entity_kind = ?1 AND entity_id = ?2
         ORDER BY created_at ASC, id ASC",
    )?;
    let rows = stmt.query_map(params![entity_kind.as_str(), entity_id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id_str, author, body, created_str) = row?;
        let id: NoteId = id_str
            .parse()
            .map_err(|_| StorageError::InvalidRowData(format!("invalid note_id {id_str:?}")))?;
        let created_at = parse_rfc3339_utc(&created_str)?;
        out.push(AgentNote {
            id,
            author,
            created_at,
            body,
        });
    }
    Ok(out)
}

pub(crate) fn list_renditions_conn(
    conn: &Connection,
    asset_id: AssetId,
) -> Result<Vec<RenditionRecord>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT id, asset_id, filename, format, role, is_primary, width, height, bytes, blake3, mtime
         FROM renditions
         WHERE asset_id = ?1
         ORDER BY is_primary DESC, filename ASC",
    )?;
    let rows = stmt.query_map(params![asset_id.to_string()], row_to_rendition)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row??);
    }
    Ok(out)
}

pub(crate) fn parse_rfc3339_utc(text: &str) -> Result<DateTime<Utc>, StorageError> {
    DateTime::parse_from_rfc3339(text)
        .map(|dt| dt.to_utc())
        .map_err(|err| StorageError::InvalidRowData(format!("invalid timestamp {text:?}: {err}")))
}

fn path_to_string(path: &Path) -> Result<String, StorageError> {
    path.to_str()
        .map(ToOwned::to_owned)
        .ok_or_else(|| StorageError::InvalidArgument(format!("non-UTF-8 path: {}", path.display())))
}

fn row_to_root(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<RootRecord, StorageError>> {
    let id_str: String = row.get(0)?;
    let label: String = row.get(1)?;
    let abs_path: String = row.get(2)?;
    let created_str: String = row.get(3)?;
    Ok((|| {
        let id: RootId = id_str
            .parse()
            .map_err(|_| StorageError::InvalidRowData(format!("invalid root_id {id_str:?}")))?;
        let created_at = parse_rfc3339_utc(&created_str)?;
        Ok(RootRecord {
            id,
            label,
            abs_path: PathBuf::from(abs_path),
            created_at,
        })
    })())
}

fn row_to_folder(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<FolderRecord, StorageError>> {
    let id_str: String = row.get(0)?;
    let root_str: String = row.get(1)?;
    let rel_str: String = row.get(2)?;
    let parent_str: Option<String> = row.get(3)?;
    Ok((|| {
        let id: FolderId = id_str
            .parse()
            .map_err(|_| StorageError::InvalidRowData(format!("invalid folder_id {id_str:?}")))?;
        let root_id: RootId = root_str
            .parse()
            .map_err(|_| StorageError::InvalidRowData(format!("invalid root_id {root_str:?}")))?;
        let rel_path: RelFolderPath = rel_str.parse()?;
        let parent_folder_id = match parent_str {
            Some(s) => Some(s.parse().map_err(|_| {
                StorageError::InvalidRowData(format!("invalid parent_folder_id {s:?}"))
            })?),
            None => None,
        };
        Ok(FolderRecord {
            id,
            root_id,
            rel_path,
            parent_folder_id,
        })
    })())
}

fn row_to_tag(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<TagRecord, StorageError>> {
    let id_str: String = row.get(0)?;
    let kind_str: String = row.get(1)?;
    let name: String = row.get(2)?;
    let color: Option<String> = row.get(3)?;
    let sort_order: i32 = row.get(4)?;
    Ok((|| {
        let id: TagId = id_str
            .parse()
            .map_err(|_| StorageError::InvalidRowData(format!("invalid tag_id {id_str:?}")))?;
        let kind: TagNamespace = kind_str
            .parse()
            .map_err(|_| StorageError::InvalidRowData(format!("invalid tag kind {kind_str:?}")))?;
        Ok(TagRecord {
            id,
            kind,
            name,
            color,
            sort_order,
        })
    })())
}

fn row_to_custom_field_def(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<CustomFieldDef, StorageError>> {
    let key: String = row.get(0)?;
    let label: String = row.get(1)?;
    let type_str: String = row.get(2)?;
    let options_json: String = row.get(3)?;
    let sort_order: i32 = row.get(4)?;
    Ok((|| {
        let field_type: CustomFieldType = type_str.parse().map_err(|_| {
            StorageError::InvalidRowData(format!("invalid field_type {type_str:?}"))
        })?;
        let options: Vec<String> = serde_json::from_str(&options_json)
            .map_err(|err| StorageError::InvalidRowData(format!("invalid options_json: {err}")))?;
        Ok(CustomFieldDef {
            key,
            label,
            field_type,
            options,
            sort_order,
        })
    })())
}

fn row_to_rendition(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<RenditionRecord, StorageError>> {
    let id_str: String = row.get(0)?;
    let asset_str: String = row.get(1)?;
    let filename_str: String = row.get(2)?;
    let format_str: String = row.get(3)?;
    let role_str: String = row.get(4)?;
    let is_primary: i64 = row.get(5)?;
    let width: Option<i64> = row.get(6)?;
    let height: Option<i64> = row.get(7)?;
    let bytes: i64 = row.get(8)?;
    let blake3_str: String = row.get(9)?;
    let mtime: Option<i64> = row.get(10)?;
    Ok((|| {
        let id: RenditionId = id_str.parse().map_err(|_| {
            StorageError::InvalidRowData(format!("invalid rendition_id {id_str:?}"))
        })?;
        let asset_id: AssetId = asset_str
            .parse()
            .map_err(|_| StorageError::InvalidRowData(format!("invalid asset_id {asset_str:?}")))?;
        let filename: RelFilePath = filename_str.parse()?;
        let format: RenditionFormat = format_str.parse().map_err(StorageError::InvalidRowData)?;
        let role: RenditionRole = role_str.parse().map_err(StorageError::InvalidRowData)?;
        let blake3 = ContentHash::try_from(blake3_str).map_err(|err| {
            StorageError::InvalidRowData(format!("invalid blake3 hex in db: {err}"))
        })?;
        let width = width
            .and_then(|v| u32::try_from(v).ok())
            .and_then(NonZeroU32::new);
        let height = height
            .and_then(|v| u32::try_from(v).ok())
            .and_then(NonZeroU32::new);
        let bytes = u64::try_from(bytes).unwrap_or(0);
        Ok(RenditionRecord {
            id,
            asset_id,
            filename,
            format,
            role,
            is_primary: is_primary != 0,
            width,
            height,
            bytes,
            blake3,
            mtime,
        })
    })())
}
