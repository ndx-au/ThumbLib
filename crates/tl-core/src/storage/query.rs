//! Indexed filter + FTS5 query engine and asset/stack lookup APIs.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use rusqlite::types::Value as SqlValue;
use rusqlite::{OptionalExtension, params, params_from_iter};
use serde::{Deserialize, Serialize};

use crate::domain::{
    AgentNote, AssetId, CustomFieldType, CustomFields, FolderId, RelFilePath, RelFolderPath,
    RootId, StackId, TagNamespace, Tags,
};

use super::repo::{
    RenditionRecord, get_asset_tags_conn, get_custom_field_def_conn, get_custom_field_values_conn,
    get_stack_tags_conn, list_agent_notes_conn, list_renditions_conn, parse_rfc3339_utc,
};
use super::{EntityKind, LibraryDb, StorageError};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TagMatchMode {
    #[default]
    All,
    Any,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderCountSummary {
    pub root_id: RootId,
    pub folder_id: FolderId,
    pub rel_path: RelFolderPath,
    pub direct_count: usize,
    pub recursive_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaxonomyCount {
    pub namespace: TagNamespace,
    pub name: String,
    pub count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldPredicate {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetQuery {
    pub root_id: Option<RootId>,
    pub folder: Option<String>,
    pub include_subfolders: bool,
    pub tag_match_mode: TagMatchMode,
    pub collections: Vec<String>,
    pub states: Vec<String>,
    pub tags: Vec<String>,
    pub excluded_collections: Vec<String>,
    pub excluded_states: Vec<String>,
    pub excluded_tags: Vec<String>,
    pub fields: Vec<FieldPredicate>,
    pub text: Option<String>,
    pub stacks_only: bool,
    pub has_agent_notes: bool,
    pub unassigned_or_inbox: bool,
    pub over_max_bytes: Option<u64>,
    pub limit: usize,
    pub offset: usize,
}

impl Default for AssetQuery {
    fn default() -> Self {
        Self {
            root_id: None,
            folder: None,
            include_subfolders: true,
            tag_match_mode: TagMatchMode::All,
            collections: Vec::new(),
            states: Vec::new(),
            tags: Vec::new(),
            excluded_collections: Vec::new(),
            excluded_states: Vec::new(),
            excluded_tags: Vec::new(),
            fields: Vec::new(),
            text: None,
            stacks_only: false,
            has_agent_notes: false,
            unassigned_or_inbox: false,
            over_max_bytes: None,
            limit: 20,
            offset: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetQueryHit {
    pub asset_id: AssetId,
    pub stem: String,
    pub title: Option<String>,
    pub folder: RelFolderPath,
    pub primary_path: PathBuf,
    pub primary_rel_path: RelFilePath,
    pub sidecar_rel_path: RelFilePath,
    pub stack_id: Option<StackId>,
    pub variant_label: Option<String>,
    pub state: Option<String>,
    pub tags: Tags,
    pub custom_fields: CustomFields,
    pub updated_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
    #[serde(skip)]
    pub primary_bytes: u64,
    #[serde(skip)]
    pub primary_format: Option<String>,
    #[serde(skip)]
    pub rendition_count: usize,
    #[serde(skip)]
    pub stack_member_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackMemberSummary {
    pub asset_id: AssetId,
    pub stem: String,
    pub variant_label: Option<String>,
    pub stack_order: Option<u32>,
    pub parent_asset_id: Option<AssetId>,
    pub primary_path: PathBuf,
    pub state: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackDetail {
    pub stack_id: StackId,
    pub title: String,
    pub cover_asset_id: Option<AssetId>,
    pub sidecar_rel_path: Option<RelFilePath>,
    pub updated_at: DateTime<Utc>,
    pub tags: Tags,
    pub custom_fields: CustomFields,
    pub agent_notes: Vec<AgentNote>,
    pub members: Vec<StackMemberSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetDetail {
    pub asset_id: AssetId,
    pub root_id: RootId,
    pub root_path: PathBuf,
    pub folder_id: FolderId,
    pub folder: RelFolderPath,
    pub stem: String,
    pub title: Option<String>,
    pub primary_path: PathBuf,
    pub sidecar_path: PathBuf,
    pub sidecar_rel_path: RelFilePath,
    pub stack_id: Option<StackId>,
    pub variant_label: Option<String>,
    pub stack_order: Option<u32>,
    pub parent_asset_id: Option<AssetId>,
    pub state: Option<String>,
    pub tags: Tags,
    pub custom_fields: CustomFields,
    pub renditions: Vec<RenditionRecord>,
    pub updated_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_notes: Option<Vec<AgentNote>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stack: Option<StackDetail>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryPlanRow {
    pub id: i64,
    pub parent: i64,
    pub notused: i64,
    pub detail: String,
}

impl LibraryDb {
    /// Run a structured filter + FTS5 query against SQLite.
    pub fn query_assets(&self, query: &AssetQuery) -> Result<Vec<AssetQueryHit>, StorageError> {
        let Some((sql, bound)) = self.build_query_sql(query, false)? else {
            return Ok(Vec::new());
        };
        self.execute_query_rows(&sql, &bound)
    }

    /// Inspect the SQLite `EXPLAIN QUERY PLAN` for a given `AssetQuery`.
    pub fn explain_query_plan(
        &self,
        query: &AssetQuery,
    ) -> Result<Vec<QueryPlanRow>, StorageError> {
        let Some((sql, bound)) = self.build_query_sql(query, false)? else {
            return Ok(Vec::new());
        };
        let explain_sql = format!("EXPLAIN QUERY PLAN {sql}");
        let mut stmt = self.conn.prepare(&explain_sql)?;
        let rows = stmt.query_map(params_from_iter(bound.iter()), |row| {
            Ok(QueryPlanRow {
                id: row.get(0)?,
                parent: row.get(1)?,
                notused: row.get(2)?,
                detail: row.get(3)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    fn execute_query_rows(
        &self,
        sql: &str,
        bound: &[SqlValue],
    ) -> Result<Vec<AssetQueryHit>, StorageError> {
        struct RawHit {
            asset_id: AssetId,
            stem: String,
            title: Option<String>,
            root_abs: String,
            folder_rel_str: String,
            sidecar_rel_str: String,
            stack_id: Option<StackId>,
            variant_label: Option<String>,
            updated_at_str: String,
            primary_filename: Option<String>,
            primary_bytes: u64,
            primary_format: Option<String>,
            rendition_count: usize,
            stack_member_count: usize,
            snippet: Option<String>,
        }

        let mut stmt = self.conn.prepare(sql)?;
        let mut raw_rows = Vec::new();
        let mapped = stmt.query_map(params_from_iter(bound.iter()), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, String>(8)?,
                row.get::<_, Option<String>>(9)?,
                row.get::<_, Option<i64>>(10)?,
                row.get::<_, Option<String>>(11)?,
                row.get::<_, i64>(12)?,
                row.get::<_, i64>(13)?,
                row.get::<_, Option<String>>(14)?,
            ))
        })?;
        for row in mapped {
            let (
                asset_id_str,
                stem,
                title,
                root_abs,
                folder_rel_str,
                sidecar_rel_str,
                stack_id_str,
                variant_label,
                updated_at_str,
                primary_filename,
                primary_bytes_opt,
                primary_format,
                rendition_count_i64,
                stack_member_count_i64,
                snippet,
            ) = row?;
            let asset_id: AssetId = asset_id_str.parse().map_err(|_| {
                StorageError::InvalidRowData(format!("invalid asset_id {asset_id_str:?}"))
            })?;
            let stack_id = match stack_id_str {
                Some(s) => Some(s.parse().map_err(|_| {
                    StorageError::InvalidRowData(format!("invalid stack_id {s:?}"))
                })?),
                None => None,
            };
            raw_rows.push(RawHit {
                asset_id,
                stem,
                title,
                root_abs,
                folder_rel_str,
                sidecar_rel_str,
                stack_id,
                variant_label,
                updated_at_str,
                primary_filename,
                primary_bytes: primary_bytes_opt
                    .and_then(|v| u64::try_from(v).ok())
                    .unwrap_or(0),
                primary_format,
                rendition_count: usize::try_from(rendition_count_i64).unwrap_or(0),
                stack_member_count: usize::try_from(stack_member_count_i64).unwrap_or(0),
                snippet,
            });
        }

        if raw_rows.is_empty() {
            return Ok(Vec::new());
        }

        // Batch-load tags and custom fields for the matched page (avoids N+1 queries).
        let asset_ids: Vec<String> = raw_rows.iter().map(|r| r.asset_id.to_string()).collect();
        let mut stack_ids: Vec<String> = raw_rows
            .iter()
            .filter_map(|r| r.stack_id.map(|s| s.to_string()))
            .collect();
        stack_ids.sort();
        stack_ids.dedup();

        let asset_tags_map = self.batch_load_asset_tags(&asset_ids)?;
        let stack_tags_map = self.batch_load_stack_tags(&stack_ids)?;
        let asset_fields_map = self.batch_load_custom_fields(EntityKind::Asset, &asset_ids)?;
        let stack_fields_map = self.batch_load_custom_fields(EntityKind::Stack, &stack_ids)?;

        let mut hits = Vec::with_capacity(raw_rows.len());
        for row in raw_rows {
            let folder: RelFolderPath = row.folder_rel_str.parse()?;
            let sidecar_rel_path: RelFilePath = row.sidecar_rel_str.parse()?;
            let updated_at = parse_rfc3339_utc(&row.updated_at_str)?;
            let primary_rel_path: RelFilePath = row
                .primary_filename
                .as_deref()
                .unwrap_or(sidecar_rel_path.as_str())
                .parse()?;
            let folder_dir = folder.under(Path::new(&row.root_abs));
            let primary_path = primary_rel_path.under(&folder_dir);

            let aid_key = row.asset_id.to_string();
            let own_tags = asset_tags_map.get(&aid_key).cloned().unwrap_or_default();
            let own_fields = asset_fields_map.get(&aid_key).cloned().unwrap_or_default();
            let (tags, custom_fields) = if let Some(sid) = row.stack_id {
                let sid_key = sid.to_string();
                let mut merged_tags = stack_tags_map.get(&sid_key).cloned().unwrap_or_default();
                for u in own_tags.user {
                    if !merged_tags.user.contains(&u) {
                        merged_tags.user.push(u);
                    }
                }
                for c in own_tags.collection {
                    if !merged_tags.collection.contains(&c) {
                        merged_tags.collection.push(c);
                    }
                }
                if !own_tags.state.is_empty() {
                    merged_tags.state = own_tags.state;
                }
                let mut merged_fields = stack_fields_map.get(&sid_key).cloned().unwrap_or_default();
                for (k, v) in own_fields {
                    merged_fields.insert(k, v);
                }
                (merged_tags, merged_fields)
            } else {
                (own_tags, own_fields)
            };
            let state = tags.state.first().cloned();

            hits.push(AssetQueryHit {
                asset_id: row.asset_id,
                stem: row.stem,
                title: row.title,
                folder,
                primary_path,
                primary_rel_path,
                sidecar_rel_path,
                stack_id: row.stack_id,
                variant_label: row.variant_label,
                state,
                tags,
                custom_fields,
                updated_at,
                snippet: row.snippet,
                primary_bytes: row.primary_bytes,
                primary_format: row.primary_format,
                rendition_count: row.rendition_count,
                stack_member_count: row.stack_member_count,
            });
        }
        Ok(hits)
    }

    fn batch_load_asset_tags(
        &self,
        asset_ids: &[String],
    ) -> Result<BTreeMap<String, Tags>, StorageError> {
        let mut out: BTreeMap<String, Tags> = BTreeMap::new();
        for chunk in asset_ids.chunks(500) {
            if chunk.is_empty() {
                continue;
            }
            let placeholders = (1..=chunk.len())
                .map(|i| format!("?{i}"))
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "SELECT at.asset_id, t.kind, t.name
                 FROM asset_tags at
                 JOIN tags t ON t.id = at.tag_id
                 WHERE at.asset_id IN ({placeholders})
                 ORDER BY t.kind ASC, t.sort_order ASC, t.name ASC"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(params_from_iter(chunk.iter()), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?;
            for row in rows {
                let (aid, kind, name) = row?;
                let entry = out.entry(aid).or_default();
                match kind.as_str() {
                    "user" => entry.user.push(name),
                    "collection" => entry.collection.push(name),
                    "state" => entry.state.push(name),
                    _ => {}
                }
            }
        }
        Ok(out)
    }

    fn batch_load_stack_tags(
        &self,
        stack_ids: &[String],
    ) -> Result<BTreeMap<String, Tags>, StorageError> {
        let mut out: BTreeMap<String, Tags> = BTreeMap::new();
        for chunk in stack_ids.chunks(500) {
            if chunk.is_empty() {
                continue;
            }
            let placeholders = (1..=chunk.len())
                .map(|i| format!("?{i}"))
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "SELECT st.stack_id, t.kind, t.name
                 FROM stack_tags st
                 JOIN tags t ON t.id = st.tag_id
                 WHERE st.stack_id IN ({placeholders})
                 ORDER BY t.kind ASC, t.sort_order ASC, t.name ASC"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(params_from_iter(chunk.iter()), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?;
            for row in rows {
                let (sid, kind, name) = row?;
                let entry = out.entry(sid).or_default();
                match kind.as_str() {
                    "user" => entry.user.push(name),
                    "collection" => entry.collection.push(name),
                    "state" => entry.state.push(name),
                    _ => {}
                }
            }
        }
        Ok(out)
    }

    fn batch_load_custom_fields(
        &self,
        kind: EntityKind,
        ids: &[String],
    ) -> Result<BTreeMap<String, CustomFields>, StorageError> {
        let mut out: BTreeMap<String, CustomFields> = BTreeMap::new();
        for chunk in ids.chunks(500) {
            if chunk.is_empty() {
                continue;
            }
            let placeholders = (2..=chunk.len() + 1)
                .map(|i| format!("?{i}"))
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "SELECT entity_id, field_key, value_text, value_num, value_bool
                 FROM custom_field_values
                 WHERE entity_kind = ?1 AND entity_id IN ({placeholders})
                 ORDER BY field_key ASC"
            );
            let mut bound: Vec<SqlValue> = Vec::with_capacity(chunk.len() + 1);
            bound.push(SqlValue::Text(kind.as_str().to_owned()));
            for id in chunk {
                bound.push(SqlValue::Text(id.clone()));
            }
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(params_from_iter(bound.iter()), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<f64>>(3)?,
                    row.get::<_, Option<i64>>(4)?,
                ))
            })?;
            for row in rows {
                let (eid, key, text, num, boolean) = row?;
                let entry = out.entry(eid).or_default();
                if let Some(t) = text {
                    entry.insert(key, crate::domain::CustomFieldValue::Text(t));
                } else if let Some(n) = num {
                    if let Some(number) =
                        if n.fract() == 0.0 && n >= i64::MIN as f64 && n <= i64::MAX as f64 {
                            Some(serde_json::Number::from(n as i64))
                        } else {
                            serde_json::Number::from_f64(n)
                        }
                    {
                        entry.insert(key, crate::domain::CustomFieldValue::Number(number));
                    }
                } else if let Some(b) = boolean {
                    entry.insert(key, crate::domain::CustomFieldValue::Boolean(b != 0));
                }
            }
        }
        Ok(out)
    }

    /// Resolve an asset by ULID `AssetId`, absolute path (rendition or sidecar), or relative path.
    pub fn resolve_asset_id(&self, identifier: &str) -> Result<AssetId, StorageError> {
        if let Ok(asset_id) = identifier.parse::<AssetId>() {
            if self.asset_exists(asset_id)? {
                return Ok(asset_id);
            }
            return Err(StorageError::NotFound {
                entity: "asset",
                id: identifier.to_owned(),
            });
        }

        let input_path = Path::new(identifier);
        let normalized = identifier.replace('\\', "/");
        let roots = self.list_roots()?;
        // Canonicalize so macOS `/var/tmp` vs `/private/var/tmp` (and similar OS
        // aliases) still strip against the registered Library Root.
        let abs_lookup: Option<PathBuf> = if input_path.is_absolute() {
            Some(fs::canonicalize(input_path).unwrap_or_else(|_| input_path.to_path_buf()))
        } else {
            None
        };

        for root in &roots {
            let rel = if let Some(abs) = abs_lookup.as_ref() {
                let root_canon =
                    fs::canonicalize(&root.abs_path).unwrap_or_else(|_| root.abs_path.clone());
                let stripped = abs
                    .strip_prefix(&root_canon)
                    .or_else(|_| abs.strip_prefix(&root.abs_path))
                    .or_else(|_| input_path.strip_prefix(&root.abs_path));
                let Ok(stripped) = stripped else {
                    continue;
                };
                stripped.to_string_lossy().replace('\\', "/")
            } else {
                normalized.clone()
            };

            let (folder_rel, file_name) = match rel.rsplit_once('/') {
                Some((f, name)) => (f, name),
                None => ("", rel.as_str()),
            };

            let found: Option<String> = self
                .conn
                .query_row(
                    "SELECT a.id FROM assets a
                     JOIN folders f ON f.id = a.folder_id
                     LEFT JOIN renditions ren ON ren.asset_id = a.id
                     WHERE f.root_id = ?1 AND f.rel_path = ?2
                       AND (ren.filename = ?3 OR a.sidecar_rel_path = ?3 OR a.stem = ?3)
                     LIMIT 1",
                    params![root.id.to_string(), folder_rel, file_name],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(id_str) = found {
                return id_str.parse().map_err(|_| {
                    StorageError::InvalidRowData(format!("invalid asset_id {id_str:?}"))
                });
            }
        }

        // Also try matching by stem or filename across all roots for convenience.
        let found: Option<String> = self
            .conn
            .query_row(
                "SELECT a.id FROM assets a
                 LEFT JOIN renditions ren ON ren.asset_id = a.id
                 WHERE ren.filename = ?1 OR a.sidecar_rel_path = ?1 OR a.stem = ?1
                 LIMIT 1",
                params![normalized],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(id_str) = found {
            return id_str
                .parse()
                .map_err(|_| StorageError::InvalidRowData(format!("invalid asset_id {id_str:?}")));
        }

        Err(StorageError::NotFound {
            entity: "asset",
            id: identifier.to_owned(),
        })
    }

    pub fn get_asset_detail(
        &self,
        asset_id: AssetId,
        include_notes: bool,
        include_stack: bool,
    ) -> Result<AssetDetail, StorageError> {
        let row = self
            .conn
            .query_row(
                "SELECT a.id, f.root_id, r.abs_path, a.folder_id, f.rel_path,
                        a.stem, a.title, a.sidecar_rel_path, a.stack_id,
                        a.variant_label, a.stack_order, a.parent_asset_id, a.updated_at
                 FROM assets a
                 JOIN folders f ON f.id = a.folder_id
                 JOIN roots r ON r.id = f.root_id
                 WHERE a.id = ?1",
                params![asset_id.to_string()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, Option<String>>(6)?,
                        row.get::<_, String>(7)?,
                        row.get::<_, Option<String>>(8)?,
                        row.get::<_, Option<String>>(9)?,
                        row.get::<_, Option<i64>>(10)?,
                        row.get::<_, Option<String>>(11)?,
                        row.get::<_, String>(12)?,
                    ))
                },
            )
            .optional()?
            .ok_or_else(|| StorageError::NotFound {
                entity: "asset",
                id: asset_id.to_string(),
            })?;

        let (
            _,
            root_id_str,
            root_abs,
            folder_id_str,
            folder_rel_str,
            stem,
            title,
            sidecar_rel_str,
            stack_id_str,
            variant_label,
            stack_order,
            parent_id_str,
            updated_at_str,
        ) = row;

        let root_id: RootId = root_id_str.parse().map_err(|_| {
            StorageError::InvalidRowData(format!("invalid root_id {root_id_str:?}"))
        })?;
        let folder_id: FolderId = folder_id_str.parse().map_err(|_| {
            StorageError::InvalidRowData(format!("invalid folder_id {folder_id_str:?}"))
        })?;
        let folder: RelFolderPath = folder_rel_str.parse()?;
        let sidecar_rel_path: RelFilePath = sidecar_rel_str.parse()?;
        let stack_id = match stack_id_str {
            Some(s) => Some(
                s.parse()
                    .map_err(|_| StorageError::InvalidRowData(format!("invalid stack_id {s:?}")))?,
            ),
            None => None,
        };
        let parent_asset_id = match parent_id_str {
            Some(s) => Some(s.parse().map_err(|_| {
                StorageError::InvalidRowData(format!("invalid parent_asset_id {s:?}"))
            })?),
            None => None,
        };
        let updated_at = parse_rfc3339_utc(&updated_at_str)?;
        let renditions = list_renditions_conn(&self.conn, asset_id)?;
        let root_path = PathBuf::from(&root_abs);
        let folder_dir = folder.under(&root_path);
        let sidecar_path = sidecar_rel_path.under(&folder_dir);
        let primary_path = renditions
            .iter()
            .find(|r| r.is_primary)
            .or_else(|| renditions.first())
            .map(|r| r.filename.under(&folder_dir))
            .unwrap_or_else(|| sidecar_path.clone());

        let (tags, custom_fields) = self.effective_metadata(asset_id, stack_id)?;
        let state = tags.state.first().cloned();

        let agent_notes = if include_notes {
            let mut notes = Vec::new();
            if let Some(sid) = stack_id {
                notes.extend(list_agent_notes_conn(
                    &self.conn,
                    EntityKind::Stack,
                    &sid.to_string(),
                )?);
            }
            notes.extend(list_agent_notes_conn(
                &self.conn,
                EntityKind::Asset,
                &asset_id.to_string(),
            )?);
            notes.sort_by(|a, b| {
                a.created_at
                    .cmp(&b.created_at)
                    .then_with(|| a.id.cmp(&b.id))
            });
            Some(notes)
        } else {
            None
        };

        let stack = if include_stack {
            match stack_id {
                Some(sid) => Some(self.get_stack_detail(sid)?),
                None => None,
            }
        } else {
            None
        };

        Ok(AssetDetail {
            asset_id,
            root_id,
            root_path,
            folder_id,
            folder,
            stem,
            title,
            primary_path,
            sidecar_path,
            sidecar_rel_path,
            stack_id,
            variant_label,
            stack_order: stack_order.and_then(|v| u32::try_from(v).ok()),
            parent_asset_id,
            state,
            tags,
            custom_fields,
            renditions,
            updated_at,
            agent_notes,
            stack,
        })
    }

    pub fn get_stack_detail(&self, stack_id: StackId) -> Result<StackDetail, StorageError> {
        let row = self
            .conn
            .query_row(
                "SELECT id, sidecar_rel_path, title, cover_asset_id, updated_at
                 FROM stacks WHERE id = ?1",
                params![stack_id.to_string()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()?
            .ok_or_else(|| StorageError::NotFound {
                entity: "stack",
                id: stack_id.to_string(),
            })?;

        let (_, sidecar_rel_str, title, cover_str, updated_at_str) = row;
        let sidecar_rel_path = match sidecar_rel_str {
            Some(s) => Some(s.parse()?),
            None => None,
        };
        let cover_asset_id = match cover_str {
            Some(s) => Some(s.parse().map_err(|_| {
                StorageError::InvalidRowData(format!("invalid cover_asset_id {s:?}"))
            })?),
            None => None,
        };
        let updated_at = parse_rfc3339_utc(&updated_at_str)?;
        let tags = get_stack_tags_conn(&self.conn, stack_id)?;
        let custom_fields =
            get_custom_field_values_conn(&self.conn, EntityKind::Stack, &stack_id.to_string())?;
        let agent_notes =
            list_agent_notes_conn(&self.conn, EntityKind::Stack, &stack_id.to_string())?;

        let mut stmt = self.conn.prepare(
            "SELECT a.id, a.stem, a.variant_label, a.stack_order, a.parent_asset_id,
                    r.abs_path, f.rel_path,
                    (SELECT ren.filename FROM renditions ren
                     WHERE ren.asset_id = a.id
                     ORDER BY ren.is_primary DESC, ren.filename ASC LIMIT 1) AS primary_filename
             FROM assets a
             JOIN folders f ON f.id = a.folder_id
             JOIN roots r ON r.id = f.root_id
             WHERE a.stack_id = ?1
             ORDER BY COALESCE(a.stack_order, 0) ASC, a.id ASC",
        )?;
        let member_rows = stmt.query_map(params![stack_id.to_string()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<i64>>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, Option<String>>(7)?,
            ))
        })?;
        let mut members = Vec::new();
        for mrow in member_rows {
            let (id_str, stem, variant_label, order, parent_str, root_abs, folder_str, prim) =
                mrow?;
            let asset_id: AssetId = id_str.parse().map_err(|_| {
                StorageError::InvalidRowData(format!("invalid member asset_id {id_str:?}"))
            })?;
            let parent_asset_id = match parent_str {
                Some(s) => Some(s.parse().map_err(|_| {
                    StorageError::InvalidRowData(format!("invalid parent_asset_id {s:?}"))
                })?),
                None => None,
            };
            let folder: RelFolderPath = folder_str.parse()?;
            let folder_dir = folder.under(Path::new(&root_abs));
            let primary_path = match prim {
                Some(p) => p.parse::<RelFilePath>()?.under(&folder_dir),
                None => folder_dir,
            };
            let (eff_tags, _) = self.effective_metadata(asset_id, Some(stack_id))?;
            members.push(StackMemberSummary {
                asset_id,
                stem,
                variant_label,
                stack_order: order.and_then(|v| u32::try_from(v).ok()),
                parent_asset_id,
                primary_path,
                state: eff_tags.state.first().cloned(),
            });
        }

        Ok(StackDetail {
            stack_id,
            title,
            cover_asset_id,
            sidecar_rel_path,
            updated_at,
            tags,
            custom_fields,
            agent_notes,
            members,
        })
    }

    fn effective_metadata(
        &self,
        asset_id: AssetId,
        stack_id: Option<StackId>,
    ) -> Result<(Tags, CustomFields), StorageError> {
        let asset_tags = get_asset_tags_conn(&self.conn, asset_id)?;
        let asset_fields =
            get_custom_field_values_conn(&self.conn, EntityKind::Asset, &asset_id.to_string())?;
        let Some(sid) = stack_id else {
            return Ok((asset_tags, asset_fields));
        };
        let stack_tags = get_stack_tags_conn(&self.conn, sid)?;
        let stack_fields =
            get_custom_field_values_conn(&self.conn, EntityKind::Stack, &sid.to_string())?;

        let mut merged_tags = stack_tags;
        for u in asset_tags.user {
            if !merged_tags.user.contains(&u) {
                merged_tags.user.push(u);
            }
        }
        for c in asset_tags.collection {
            if !merged_tags.collection.contains(&c) {
                merged_tags.collection.push(c);
            }
        }
        if !asset_tags.state.is_empty() {
            merged_tags.state = asset_tags.state;
        }

        let mut merged_fields = stack_fields;
        for (k, v) in asset_fields {
            merged_fields.insert(k, v);
        }

        Ok((merged_tags, merged_fields))
    }

    /// Return per-folder direct and recursive asset counts across all registered Library Roots.
    pub fn list_folder_counts(&self) -> Result<Vec<FolderCountSummary>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT f.root_id, f.id, f.rel_path, COUNT(a.id) AS direct_count
             FROM folders f
             LEFT JOIN assets a ON a.folder_id = f.id
             GROUP BY f.id
             ORDER BY f.root_id ASC, f.rel_path ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })?;

        let mut summaries = Vec::new();
        for row in rows {
            let (root_str, folder_str, rel_str, direct_i64) = row?;
            let root_id: RootId = root_str.parse().map_err(|_| {
                StorageError::InvalidRowData(format!("invalid root_id {root_str:?}"))
            })?;
            let folder_id: FolderId = folder_str.parse().map_err(|_| {
                StorageError::InvalidRowData(format!("invalid folder_id {folder_str:?}"))
            })?;
            let rel_path: RelFolderPath = rel_str.parse()?;
            let direct_count = usize::try_from(direct_i64).unwrap_or(0);
            summaries.push(FolderCountSummary {
                root_id,
                folder_id,
                rel_path,
                direct_count,
                recursive_count: direct_count,
            });
        }

        // Compute recursive counts per root by summing descendants sharing the path prefix.
        let snapshot: Vec<(RootId, String, usize)> = summaries
            .iter()
            .map(|s| (s.root_id, s.rel_path.as_str().to_owned(), s.direct_count))
            .collect();
        for summary in &mut summaries {
            let prefix = summary.rel_path.as_str();
            let mut total = 0_usize;
            for (rid, rel, direct) in &snapshot {
                if *rid != summary.root_id {
                    continue;
                }
                let matches = if prefix.is_empty() {
                    true
                } else {
                    rel == prefix
                        || (rel.len() > prefix.len()
                            && rel.starts_with(prefix)
                            && rel.as_bytes().get(prefix.len()) == Some(&b'/'))
                };
                if matches {
                    total = total.saturating_add(*direct);
                }
            }
            summary.recursive_count = total;
        }

        Ok(summaries)
    }

    /// Return live asset counts for all typed taxonomy tags (`state`, `collection`, `user`),
    /// counting both direct `asset_tags` and inherited `stack_tags` without double-counting.
    pub fn list_taxonomy_counts(&self) -> Result<Vec<TaxonomyCount>, StorageError> {
        let mut stmt = self.conn.prepare(
            "WITH tag_assets(tag_id, asset_id) AS (
                 SELECT at.tag_id, at.asset_id FROM asset_tags at
                 UNION
                 SELECT st.tag_id, a.id FROM stack_tags st
                 JOIN assets a ON a.stack_id = st.stack_id
             ),
             counts(tag_id, asset_count) AS (
                 SELECT tag_id, COUNT(*) FROM tag_assets GROUP BY tag_id
             )
             SELECT t.kind, t.name, COALESCE(c.asset_count, 0) AS asset_count
             FROM tags t
             LEFT JOIN counts c ON c.tag_id = t.id
             ORDER BY t.kind ASC, t.sort_order ASC, t.name ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (kind_str, name, count_i64) = row?;
            let namespace: TagNamespace = kind_str.parse().map_err(|_| {
                StorageError::InvalidRowData(format!("invalid tag namespace {kind_str:?}"))
            })?;
            out.push(TaxonomyCount {
                namespace,
                name,
                count: usize::try_from(count_i64).unwrap_or(0),
            });
        }
        Ok(out)
    }

    fn build_query_sql(
        &self,
        query: &AssetQuery,
        disable_fts: bool,
    ) -> Result<Option<(String, Vec<SqlValue>)>, StorageError> {
        let mut bound: Vec<SqlValue> = Vec::new();
        let has_fts = query.text.as_deref().is_some_and(|t| !t.trim().is_empty()) && !disable_fts;

        // Pre-resolve included tag IDs once so SQLite uses direct covering index lookups.
        let mut requested_included_count = 0_usize;
        let mut resolved_included: Vec<String> = Vec::new();
        for (kind, names) in [
            ("collection", &query.collections),
            ("state", &query.states),
            ("user", &query.tags),
        ] {
            for name in names {
                requested_included_count += 1;
                let tag_id: Option<String> = self
                    .conn
                    .query_row(
                        "SELECT id FROM tags WHERE kind = ?1 AND name = ?2",
                        params![kind, name],
                        |row| row.get(0),
                    )
                    .optional()?;
                match (tag_id, query.tag_match_mode) {
                    (Some(tid), _) => resolved_included.push(tid),
                    (None, TagMatchMode::All) => return Ok(None),
                    (None, TagMatchMode::Any) => {}
                }
            }
        }
        if requested_included_count > 0 && resolved_included.is_empty() {
            return Ok(None);
        }

        // Pre-resolve excluded tag IDs (unknown tags simply exclude nothing).
        let mut resolved_excluded: Vec<String> = Vec::new();
        for (kind, names) in [
            ("collection", &query.excluded_collections),
            ("state", &query.excluded_states),
            ("user", &query.excluded_tags),
        ] {
            for name in names {
                if let Some(tid) = self
                    .conn
                    .query_row(
                        "SELECT id FROM tags WHERE kind = ?1 AND name = ?2",
                        params![kind, name],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()?
                {
                    resolved_excluded.push(tid);
                }
            }
        }

        let mut sql = String::from(
            "SELECT a.id, a.stem, a.title, r.abs_path, f.rel_path, a.sidecar_rel_path,
                    a.stack_id, a.variant_label, a.updated_at,
                    (SELECT ren.filename FROM renditions ren
                     WHERE ren.asset_id = a.id
                     ORDER BY ren.is_primary DESC, ren.filename ASC LIMIT 1) AS primary_filename,
                    (SELECT ren.bytes FROM renditions ren
                     WHERE ren.asset_id = a.id
                     ORDER BY ren.is_primary DESC, ren.filename ASC LIMIT 1) AS primary_bytes,
                    (SELECT ren.format FROM renditions ren
                     WHERE ren.asset_id = a.id
                     ORDER BY ren.is_primary DESC, ren.filename ASC LIMIT 1) AS primary_format,
                    (SELECT COUNT(*) FROM renditions ren WHERE ren.asset_id = a.id) AS rendition_count,
                    CASE WHEN a.stack_id IS NULL THEN 0
                         ELSE (SELECT COUNT(*) FROM assets s WHERE s.stack_id = a.stack_id)
                    END AS stack_member_count, ",
        );
        if has_fts {
            sql.push_str("snippet(search_fts, -1, '[', ']', '...', 12) AS snippet ");
        } else {
            sql.push_str("NULL AS snippet ");
        }
        sql.push_str(
            "FROM assets a
             JOIN folders f ON f.id = a.folder_id
             JOIN roots r ON r.id = f.root_id ",
        );
        if has_fts {
            sql.push_str("JOIN search_fts ON search_fts.rowid = a.rowid ");
        }

        let mut clauses: Vec<String> = Vec::new();

        if let Some(root_id) = query.root_id {
            bound.push(SqlValue::Text(root_id.to_string()));
            clauses.push(format!("f.root_id = ?{}", bound.len()));
        }

        if let Some(ref raw_text) = query.text
            && !raw_text.trim().is_empty()
        {
            if !disable_fts {
                let fts_expr = build_fts_query(raw_text);
                bound.push(SqlValue::Text(fts_expr));
                clauses.push(format!("search_fts MATCH ?{}", bound.len()));
            } else {
                let like = format!("%{}%", raw_text.trim());
                bound.push(SqlValue::Text(like));
                let idx = bound.len();
                clauses.push(format!(
                    "(COALESCE(a.title, '') LIKE ?{idx} OR a.stem LIKE ?{idx} \
                      OR EXISTS (SELECT 1 FROM agent_notes n WHERE ((n.entity_kind = 'asset' AND n.entity_id = a.id) OR (n.entity_kind = 'stack' AND n.entity_id = a.stack_id)) AND n.body LIKE ?{idx}))"
                ));
            }
        }

        if let Some(ref folder) = query.folder {
            let trimmed = folder.trim().trim_matches('/');
            if !trimmed.is_empty() {
                if query.include_subfolders {
                    bound.push(SqlValue::Text(trimmed.to_owned()));
                    let eq_idx = bound.len();
                    let lower = format!("{trimmed}/");
                    let upper = format!("{trimmed}0");
                    bound.push(SqlValue::Text(lower));
                    let lo_idx = bound.len();
                    bound.push(SqlValue::Text(upper));
                    let hi_idx = bound.len();
                    clauses.push(format!(
                        "(f.rel_path = ?{eq_idx} OR (f.rel_path >= ?{lo_idx} AND f.rel_path < ?{hi_idx}))"
                    ));
                } else {
                    bound.push(SqlValue::Text(trimmed.to_owned()));
                    clauses.push(format!("f.rel_path = ?{}", bound.len()));
                }
            } else if !query.include_subfolders {
                clauses.push("f.rel_path = ''".to_owned());
            }
        }

        if query.stacks_only {
            clauses.push("a.stack_id IS NOT NULL".to_owned());
        }

        if query.has_agent_notes {
            clauses.push(
                "EXISTS (SELECT 1 FROM agent_notes n \
                         WHERE (n.entity_kind = 'asset' AND n.entity_id = a.id) \
                            OR (a.stack_id IS NOT NULL AND n.entity_kind = 'stack' AND n.entity_id = a.stack_id))"
                    .to_owned(),
            );
        }

        if query.unassigned_or_inbox {
            clauses.push(
                "(NOT EXISTS (SELECT 1 FROM asset_tags at JOIN tags t ON t.id = at.tag_id WHERE at.asset_id = a.id AND t.kind = 'state') \
                  AND (a.stack_id IS NULL OR NOT EXISTS (SELECT 1 FROM stack_tags st JOIN tags t ON t.id = st.tag_id WHERE st.stack_id = a.stack_id AND t.kind = 'state')) \
                  OR EXISTS (SELECT 1 FROM asset_tags at JOIN tags t ON t.id = at.tag_id WHERE at.asset_id = a.id AND t.kind = 'state' AND t.name = 'inbox') \
                  OR (a.stack_id IS NOT NULL AND EXISTS (SELECT 1 FROM stack_tags st JOIN tags t ON t.id = st.tag_id WHERE st.stack_id = a.stack_id AND t.kind = 'state' AND t.name = 'inbox')))"
                    .to_owned(),
            );
        }

        if let Some(max_bytes) = query.over_max_bytes {
            let max_i64 = i64::try_from(max_bytes).unwrap_or(i64::MAX);
            bound.push(SqlValue::Integer(max_i64));
            let idx = bound.len();
            clauses.push(format!(
                "COALESCE((SELECT ren.bytes FROM renditions ren \
                           WHERE ren.asset_id = a.id \
                           ORDER BY ren.is_primary DESC, ren.filename ASC LIMIT 1), 0) > ?{idx}"
            ));
        }

        if !resolved_included.is_empty() {
            let mut tag_preds = Vec::with_capacity(resolved_included.len());
            for tid in resolved_included {
                bound.push(SqlValue::Text(tid));
                let tid_idx = bound.len();
                tag_preds.push(format!(
                    "(EXISTS (SELECT 1 FROM asset_tags at WHERE at.tag_id = ?{tid_idx} AND at.asset_id = a.id) \
                      OR (a.stack_id IS NOT NULL AND EXISTS (SELECT 1 FROM stack_tags st WHERE st.tag_id = ?{tid_idx} AND st.stack_id = a.stack_id)))"
                ));
            }
            match query.tag_match_mode {
                TagMatchMode::All => clauses.extend(tag_preds),
                TagMatchMode::Any => clauses.push(format!("({})", tag_preds.join(" OR "))),
            }
        }

        for tid in resolved_excluded {
            bound.push(SqlValue::Text(tid));
            let tid_idx = bound.len();
            clauses.push(format!(
                "NOT (EXISTS (SELECT 1 FROM asset_tags at WHERE at.tag_id = ?{tid_idx} AND at.asset_id = a.id) \
                      OR (a.stack_id IS NOT NULL AND EXISTS (SELECT 1 FROM stack_tags st WHERE st.tag_id = ?{tid_idx} AND st.stack_id = a.stack_id)))"
            ));
        }

        for pred in &query.fields {
            self.append_field_clause(&mut clauses, &mut bound, pred)?;
        }

        if !clauses.is_empty() {
            sql.push_str("WHERE ");
            sql.push_str(&clauses.join(" AND "));
            sql.push(' ');
        }

        if !has_fts {
            sql.push_str("ORDER BY a.updated_at DESC, a.id ASC ");
        }

        let limit = i64::try_from(query.limit).unwrap_or(20);
        let offset = i64::try_from(query.offset).unwrap_or(0);
        bound.push(SqlValue::Integer(limit));
        let lim_idx = bound.len();
        bound.push(SqlValue::Integer(offset));
        let off_idx = bound.len();
        sql.push_str(&format!("LIMIT ?{lim_idx} OFFSET ?{off_idx}"));

        Ok(Some((sql, bound)))
    }

    fn append_field_clause(
        &self,
        clauses: &mut Vec<String>,
        bound: &mut Vec<SqlValue>,
        pred: &FieldPredicate,
    ) -> Result<(), StorageError> {
        let def = get_custom_field_def_conn(&self.conn, &pred.key)?;
        bound.push(SqlValue::Text(pred.key.clone()));
        let key_idx = bound.len();

        let value_cond = match def.as_ref().map(|d| d.field_type) {
            Some(CustomFieldType::Number) => {
                let num: f64 = pred.value.parse().map_err(|_| {
                    StorageError::InvalidArgument(format!(
                        "custom field {:?} expects a number, got {:?}",
                        pred.key, pred.value
                    ))
                })?;
                bound.push(SqlValue::Real(num));
                format!("cfv.value_num = ?{}", bound.len())
            }
            Some(CustomFieldType::Boolean) => {
                let b = match pred.value.to_ascii_lowercase().as_str() {
                    "true" | "1" | "yes" => 1_i64,
                    "false" | "0" | "no" => 0_i64,
                    _ => {
                        return Err(StorageError::InvalidArgument(format!(
                            "custom field {:?} expects a boolean, got {:?}",
                            pred.key, pred.value
                        )));
                    }
                };
                bound.push(SqlValue::Integer(b));
                format!("cfv.value_bool = ?{}", bound.len())
            }
            _ => {
                bound.push(SqlValue::Text(pred.value.clone()));
                format!("cfv.value_text = ?{}", bound.len())
            }
        };

        clauses.push(format!(
            "(EXISTS (SELECT 1 FROM custom_field_values cfv \
                      WHERE cfv.entity_kind = 'asset' AND cfv.entity_id = a.id \
                        AND cfv.field_key = ?{key_idx} AND {value_cond}) \
              OR (a.stack_id IS NOT NULL AND EXISTS (SELECT 1 FROM custom_field_values cfv \
                      WHERE cfv.entity_kind = 'stack' AND cfv.entity_id = a.stack_id \
                        AND cfv.field_key = ?{key_idx} AND {value_cond})))"
        ));
        Ok(())
    }

    /// Execute the exact same query without FTS5 (unindexed `LIKE` scan), intended for
    /// the P01 Exit Gate 5 known-bad benchmark control.
    pub fn query_assets_unindexed_control(
        &self,
        query: &AssetQuery,
    ) -> Result<Vec<AssetQueryHit>, StorageError> {
        let Some((sql, bound)) = self.build_query_sql(query, true)? else {
            return Ok(Vec::new());
        };
        self.execute_query_rows(&sql, &bound)
    }
}

/// Sanitize arbitrary user text into a safe FTS5 MATCH expression.
fn build_fts_query(raw: &str) -> String {
    let tokens: Vec<String> = raw
        .split_whitespace()
        .filter_map(|word| {
            let cleaned: String = word
                .chars()
                .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
                .collect();
            if cleaned.is_empty() {
                None
            } else {
                Some(format!("\"{cleaned}\"*"))
            }
        })
        .collect();
    if tokens.is_empty() {
        "\"\"".to_owned()
    } else {
        tokens.join(" AND ")
    }
}
