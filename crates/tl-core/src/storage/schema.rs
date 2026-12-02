//! SQLite schema definition, pragmas, and integrity checks for ThumbLib.

use rusqlite::Connection;
use serde::Serialize;

use super::StorageError;

pub const DB_SCHEMA_VERSION: i32 = 2;
pub const BUSY_TIMEOUT_MS: u64 = 5_000;

/// All 11 normalized tables from PRD §7 plus `search_fts`.
pub const REQUIRED_TABLES: &[&str] = &[
    "roots",
    "folders",
    "stacks",
    "assets",
    "renditions",
    "tags",
    "asset_tags",
    "stack_tags",
    "custom_field_defs",
    "custom_field_values",
    "agent_notes",
    "search_fts",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConnectionPragmas {
    pub journal_mode: String,
    pub synchronous: i64,
    pub foreign_keys: i64,
    pub busy_timeout: i64,
}

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS roots (
    id TEXT PRIMARY KEY,
    label TEXT NOT NULL,
    abs_path TEXT NOT NULL UNIQUE,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS folders (
    id TEXT PRIMARY KEY,
    root_id TEXT NOT NULL REFERENCES roots(id) ON DELETE CASCADE,
    rel_path TEXT NOT NULL,
    parent_folder_id TEXT REFERENCES folders(id) ON DELETE CASCADE,
    UNIQUE(root_id, rel_path)
);

CREATE TABLE IF NOT EXISTS stacks (
    id TEXT PRIMARY KEY,
    folder_id TEXT REFERENCES folders(id) ON DELETE CASCADE,
    sidecar_rel_path TEXT,
    title TEXT NOT NULL,
    cover_asset_id TEXT,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS assets (
    id TEXT PRIMARY KEY,
    folder_id TEXT NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
    stack_id TEXT REFERENCES stacks(id) ON DELETE SET NULL,
    stem TEXT NOT NULL,
    title TEXT,
    variant_label TEXT,
    stack_order INTEGER,
    parent_asset_id TEXT REFERENCES assets(id) ON DELETE SET NULL,
    sidecar_rel_path TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(folder_id, stem)
);

CREATE TABLE IF NOT EXISTS renditions (
    id TEXT PRIMARY KEY,
    asset_id TEXT NOT NULL REFERENCES assets(id) ON DELETE CASCADE,
    filename TEXT NOT NULL,
    format TEXT NOT NULL,
    role TEXT NOT NULL CHECK(role IN ('source', 'master', 'export')),
    is_primary INTEGER NOT NULL DEFAULT 0 CHECK(is_primary IN (0, 1)),
    width INTEGER,
    height INTEGER,
    bytes INTEGER NOT NULL,
    blake3 TEXT NOT NULL,
    mtime INTEGER,
    UNIQUE(asset_id, filename)
);

CREATE TABLE IF NOT EXISTS tags (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL CHECK(kind IN ('user', 'collection', 'state')),
    name TEXT NOT NULL,
    color TEXT,
    sort_order INTEGER NOT NULL DEFAULT 0,
    UNIQUE(kind, name)
);

CREATE TABLE IF NOT EXISTS asset_tags (
    asset_id TEXT NOT NULL REFERENCES assets(id) ON DELETE CASCADE,
    tag_id TEXT NOT NULL REFERENCES tags(id) ON DELETE CASCADE,
    PRIMARY KEY (asset_id, tag_id)
);

CREATE TABLE IF NOT EXISTS stack_tags (
    stack_id TEXT NOT NULL REFERENCES stacks(id) ON DELETE CASCADE,
    tag_id TEXT NOT NULL REFERENCES tags(id) ON DELETE CASCADE,
    PRIMARY KEY (stack_id, tag_id)
);

CREATE TABLE IF NOT EXISTS custom_field_defs (
    key TEXT PRIMARY KEY,
    label TEXT NOT NULL,
    field_type TEXT NOT NULL CHECK(field_type IN (
        'text', 'multiline_text', 'number', 'boolean', 'single_select', 'date', 'url'
    )),
    options_json TEXT NOT NULL DEFAULT '[]',
    sort_order INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS custom_field_values (
    entity_kind TEXT NOT NULL CHECK(entity_kind IN ('asset', 'stack')),
    entity_id TEXT NOT NULL,
    field_key TEXT NOT NULL REFERENCES custom_field_defs(key) ON DELETE CASCADE,
    value_text TEXT,
    value_num REAL,
    value_bool INTEGER CHECK(value_bool IS NULL OR value_bool IN (0, 1)),
    PRIMARY KEY (entity_kind, entity_id, field_key)
);

CREATE TABLE IF NOT EXISTS agent_notes (
    id TEXT PRIMARY KEY,
    entity_kind TEXT NOT NULL CHECK(entity_kind IN ('asset', 'stack')),
    entity_id TEXT NOT NULL,
    author TEXT NOT NULL,
    body TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS metadata_publications (
    sequence INTEGER PRIMARY KEY,
    batch_id TEXT NOT NULL,
    root_id TEXT NOT NULL,
    relative_path TEXT NOT NULL,
    previous_hash TEXT,
    payload BLOB NOT NULL
);

CREATE VIRTUAL TABLE IF NOT EXISTS search_fts USING fts5(
    asset_id UNINDEXED,
    title,
    stem,
    tags,
    custom_text,
    notes,
    tokenize = 'unicode61'
);

CREATE INDEX IF NOT EXISTS idx_folders_root_rel ON folders(root_id, rel_path);
CREATE INDEX IF NOT EXISTS idx_folders_rel ON folders(rel_path);
CREATE INDEX IF NOT EXISTS idx_folders_parent ON folders(parent_folder_id);
CREATE INDEX IF NOT EXISTS idx_stacks_folder ON stacks(folder_id);
CREATE INDEX IF NOT EXISTS idx_assets_folder_updated ON assets(folder_id, updated_at DESC, id);
CREATE INDEX IF NOT EXISTS idx_assets_stack ON assets(stack_id, stack_order);
CREATE INDEX IF NOT EXISTS idx_assets_updated ON assets(updated_at DESC, id);
CREATE INDEX IF NOT EXISTS idx_assets_parent ON assets(parent_asset_id);
CREATE INDEX IF NOT EXISTS idx_renditions_asset_primary ON renditions(asset_id, is_primary DESC, filename);
CREATE INDEX IF NOT EXISTS idx_renditions_blake3 ON renditions(blake3);
CREATE INDEX IF NOT EXISTS idx_tags_kind_name ON tags(kind, name);
CREATE INDEX IF NOT EXISTS idx_asset_tags_tag_asset ON asset_tags(tag_id, asset_id);
CREATE INDEX IF NOT EXISTS idx_stack_tags_tag_stack ON stack_tags(tag_id, stack_id);
CREATE INDEX IF NOT EXISTS idx_cfv_key_text_entity ON custom_field_values(field_key, value_text, entity_kind, entity_id);
CREATE INDEX IF NOT EXISTS idx_cfv_key_num_entity ON custom_field_values(field_key, value_num, entity_kind, entity_id);
CREATE INDEX IF NOT EXISTS idx_cfv_key_bool_entity ON custom_field_values(field_key, value_bool, entity_kind, entity_id);
CREATE INDEX IF NOT EXISTS idx_cfv_entity ON custom_field_values(entity_kind, entity_id);
CREATE INDEX IF NOT EXISTS idx_agent_notes_entity ON agent_notes(entity_kind, entity_id, created_at);
"#;

pub fn configure_connection(conn: &Connection) -> Result<(), StorageError> {
    conn.busy_timeout(std::time::Duration::from_millis(BUSY_TIMEOUT_MS))?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA temp_store = MEMORY;",
    )?;
    Ok(())
}

pub fn initialize_schema(conn: &Connection) -> Result<(), StorageError> {
    let version: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version > DB_SCHEMA_VERSION {
        return Err(StorageError::UnsupportedSchemaVersion(version));
    }
    conn.execute_batch(SCHEMA_SQL)?;
    if version < DB_SCHEMA_VERSION {
        conn.execute_batch(&format!("PRAGMA user_version = {DB_SCHEMA_VERSION};"))?;
    }
    Ok(())
}

pub fn read_pragmas(conn: &Connection) -> Result<ConnectionPragmas, StorageError> {
    let journal_mode: String = conn.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
    let synchronous: i64 = conn.query_row("PRAGMA synchronous", [], |row| row.get(0))?;
    let foreign_keys: i64 = conn.query_row("PRAGMA foreign_keys", [], |row| row.get(0))?;
    let busy_timeout: i64 = conn.query_row("PRAGMA busy_timeout", [], |row| row.get(0))?;
    Ok(ConnectionPragmas {
        journal_mode: journal_mode.to_ascii_lowercase(),
        synchronous,
        foreign_keys,
        busy_timeout,
    })
}
