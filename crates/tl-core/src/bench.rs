//! Deterministic synthetic corpus generator for 10,000-asset query & startup benchmarks.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Instant;

use chrono::{Duration, TimeZone, Utc};
use rusqlite::params;
use serde::Serialize;

use crate::config::AppPaths;
use crate::domain::{
    AssetId, ContentHash, CustomFieldDef, CustomFieldType, FolderId, NoteId, RenditionId, RootId,
    StackId, TagId,
};
use crate::storage::{LibraryDb, StorageError, VerifyReport, verify_database};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CorpusSpec {
    pub asset_count: usize,
    pub seed: u64,
}

impl Default for CorpusSpec {
    fn default() -> Self {
        Self {
            asset_count: 10_000,
            seed: 42,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CorpusReport {
    pub database: PathBuf,
    pub seed: u64,
    pub asset_count: usize,
    pub elapsed_ms: u128,
    pub verify: VerifyReport,
}

struct XorShift64 {
    state: u64,
}

impl XorShift64 {
    fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 {
                0x9E37_79B9_7F4A_7C15
            } else {
                seed
            },
        }
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        x
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        let idx = (self.next_u64() as usize) % items.len();
        &items[idx]
    }
}

const STATES: &[&str] = &[
    "inbox",
    "wip",
    "candidate",
    "testing",
    "published",
    "archived",
];

const COLLECTIONS: &[&str] = &[
    "rust-deep-dives",
    "ai-workflows",
    "studio-templates",
    "q4-launches",
    "shorts-hooks",
];

const USER_TAGS: &[&str] = &[
    "high-contrast",
    "face-closeup",
    "red-arrow",
    "minimal-text",
    "code-snippet",
    "before-after",
    "dark-theme",
    "neon-glow",
    "split-screen",
    "benchmark-chart",
    "whiteboard",
    "terminal-ui",
    "product-shot",
    "reaction",
    "comparison",
    "clean-type",
    "bold-outline",
    "gradient-bg",
    "studio-light",
    "mobile-ready",
];

const PLATFORMS: &[&str] = &["youtube", "shorts", "podcast"];

const NOTE_PHRASES: &[&str] = &[
    "borrow checker visual diagram on dark background",
    "zero-copy parser benchmark chart for thumbnail legibility",
    "split test variant shifting subject left for title legibility",
    "high CTR face closeup with crisp studio lighting",
    "short-form vertical crop with mobile safe zone margin",
    "minimalist typography comparison against legacy thumbnail",
    "agent generated concept refined in PhotoCraft",
    "color graded hero export verified under 2 MB YouTube budget",
];

/// Generate a deterministic, verified synthetic SQLite + FTS5 library corpus in `paths`.
pub fn generate_synthetic_corpus(
    paths: &AppPaths,
    spec: CorpusSpec,
) -> Result<CorpusReport, StorageError> {
    let start = Instant::now();
    let mut rng = XorShift64::new(spec.seed);

    let mut db = LibraryDb::open(paths)?;

    let custom_defs = vec![
        CustomFieldDef {
            key: "ctr_percent".into(),
            label: "CTR %".into(),
            field_type: CustomFieldType::Number,
            options: vec![],
            sort_order: 1,
        },
        CustomFieldDef {
            key: "platform".into(),
            label: "Platform".into(),
            field_type: CustomFieldType::SingleSelect,
            options: PLATFORMS.iter().map(|s| (*s).to_owned()).collect(),
            sort_order: 2,
        },
        CustomFieldDef {
            key: "hook_text".into(),
            label: "Hook Text".into(),
            field_type: CustomFieldType::Text,
            options: vec![],
            sort_order: 3,
        },
        CustomFieldDef {
            key: "approved".into(),
            label: "Approved".into(),
            field_type: CustomFieldType::Boolean,
            options: vec![],
            sort_order: 4,
        },
        CustomFieldDef {
            key: "publish_date".into(),
            label: "Publish Date".into(),
            field_type: CustomFieldType::Date,
            options: vec![],
            sort_order: 5,
        },
    ];
    for def in &custom_defs {
        db.define_custom_field(paths, def)?;
    }

    let base_time = Utc
        .with_ymd_and_hms(2026, 1, 1, 0, 0, 0)
        .single()
        .ok_or_else(|| StorageError::InvalidArgument("invalid base timestamp".to_owned()))?;

    let root1_path = paths.config_dir.join("synthetic_roots/studio");
    let root2_path = paths.config_dir.join("synthetic_roots/archive");
    let root1 = db.add_root(Some(paths), &root1_path, Some("Studio"))?;
    let root2 = db.add_root(Some(paths), &root2_path, Some("Archive"))?;
    let root_ids = [root1.id, root2.id];

    let tx = db.connection_mut().transaction()?;

    // 1. Insert 60 nested folders across the 2 roots (30 per root).
    let mut folder_ids: Vec<(RootId, FolderId, String)> = Vec::with_capacity(60);
    for (r_idx, root_id) in root_ids.iter().enumerate() {
        let root_folder_id = FolderId::new();
        tx.execute(
            "INSERT INTO folders (id, root_id, rel_path, parent_folder_id) VALUES (?1, ?2, '', NULL)",
            params![root_folder_id.to_string(), root_id.to_string()],
        )?;
        let top_name = if r_idx == 0 { "studio" } else { "archive" };
        let top_id = FolderId::new();
        tx.execute(
            "INSERT INTO folders (id, root_id, rel_path, parent_folder_id) VALUES (?1, ?2, ?3, ?4)",
            params![
                top_id.to_string(),
                root_id.to_string(),
                top_name,
                root_folder_id.to_string(),
            ],
        )?;
        for year in ["2025", "2026"] {
            let year_rel = format!("{top_name}/{year}");
            let year_id = FolderId::new();
            tx.execute(
                "INSERT INTO folders (id, root_id, rel_path, parent_folder_id) VALUES (?1, ?2, ?3, ?4)",
                params![
                    year_id.to_string(),
                    root_id.to_string(),
                    year_rel,
                    top_id.to_string(),
                ],
            )?;
            for ep in 1..=15 {
                let ep_rel = format!("{year_rel}/ep{ep:02}");
                let ep_id = FolderId::new();
                tx.execute(
                    "INSERT INTO folders (id, root_id, rel_path, parent_folder_id) VALUES (?1, ?2, ?3, ?4)",
                    params![
                        ep_id.to_string(),
                        root_id.to_string(),
                        ep_rel,
                        year_id.to_string(),
                    ],
                )?;
                folder_ids.push((*root_id, ep_id, ep_rel));
            }
        }
    }

    // 2. Insert all tags across the 3 namespaces.
    let mut state_tag_ids: BTreeMap<&str, String> = BTreeMap::new();
    let mut col_tag_ids: BTreeMap<&str, String> = BTreeMap::new();
    let mut user_tag_ids: BTreeMap<&str, String> = BTreeMap::new();
    for (idx, name) in STATES.iter().enumerate() {
        let id = TagId::new().to_string();
        tx.execute(
            "INSERT INTO tags (id, kind, name, sort_order) VALUES (?1, 'state', ?2, ?3)",
            params![id, name, i32::try_from(idx).unwrap_or(0)],
        )?;
        state_tag_ids.insert(name, id);
    }
    for (idx, name) in COLLECTIONS.iter().enumerate() {
        let id = TagId::new().to_string();
        tx.execute(
            "INSERT INTO tags (id, kind, name, sort_order) VALUES (?1, 'collection', ?2, ?3)",
            params![id, name, i32::try_from(idx).unwrap_or(0)],
        )?;
        col_tag_ids.insert(name, id);
    }
    for (idx, name) in USER_TAGS.iter().enumerate() {
        let id = TagId::new().to_string();
        tx.execute(
            "INSERT INTO tags (id, kind, name, sort_order) VALUES (?1, 'user', ?2, ?3)",
            params![id, name, i32::try_from(idx).unwrap_or(0)],
        )?;
        user_tag_ids.insert(name, id);
    }

    // 3. Insert assets, stacks, renditions, tags, custom_field_values, agent_notes, and search_fts.
    {
        let mut stmt_stack = tx.prepare_cached(
            "INSERT INTO stacks (id, folder_id, sidecar_rel_path, title, cover_asset_id, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?;
        let mut stmt_asset = tx.prepare_cached(
            "INSERT INTO assets
                (id, folder_id, stack_id, stem, title, variant_label, stack_order, parent_asset_id, sidecar_rel_path, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )?;
        let mut stmt_rend = tx.prepare_cached(
            "INSERT INTO renditions
                (id, asset_id, filename, format, role, is_primary, width, height, bytes, blake3, mtime)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        )?;
        let mut stmt_atag = tx.prepare_cached(
            "INSERT OR IGNORE INTO asset_tags (asset_id, tag_id) VALUES (?1, ?2)",
        )?;
        let mut stmt_stag = tx.prepare_cached(
            "INSERT OR IGNORE INTO stack_tags (stack_id, tag_id) VALUES (?1, ?2)",
        )?;
        let mut stmt_cfv = tx.prepare_cached(
            "INSERT OR REPLACE INTO custom_field_values
                (entity_kind, entity_id, field_key, value_text, value_num, value_bool)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?;
        let mut stmt_note = tx.prepare_cached(
            "INSERT INTO agent_notes (id, entity_kind, entity_id, author, body, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?;
        let mut stmt_fts = tx.prepare_cached(
            "INSERT INTO search_fts (rowid, asset_id, title, stem, tags, custom_text, notes)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?;

        let mut current_stack: Option<(String, String, Option<String>)> = None; // (stack_id, cover_id, first_member_id)
        let mut stack_remaining = 0_usize;
        let mut stack_order = 0_i64;

        for i in 0..spec.asset_count {
            let asset_id = AssetId::new().to_string();
            let (_, folder_id, _) = &folder_ids[i % folder_ids.len()];
            let ts = base_time + Duration::seconds((i as i64) * 30);
            let ts_str = ts.to_rfc3339();
            let stem = format!("thumb_{i:05}");
            let title = format!("Episode {} Thumbnail Variant {}", (i % 200) + 1, i);

            let state = *rng.pick(STATES);
            let collection = *rng.pick(COLLECTIONS);
            let tag1 = *rng.pick(USER_TAGS);
            let tag2 = *rng.pick(USER_TAGS);
            let platform = *rng.pick(PLATFORMS);
            let ctr = 3.0 + ((rng.next_u64() % 90) as f64) / 10.0;
            let approved = i % 3 == 0;
            let note_body = *rng.pick(NOTE_PHRASES);
            let hook = format!("Hook #{i} {platform}");
            let pub_date = format!("2026-{:02}-{:02}", (i % 12) + 1, (i % 28) + 1);

            // Group ~30% of assets into 3-member stacks (mix of same-folder and cross-folder).
            let (stack_id_opt, variant_label_opt, order_opt, parent_id_opt, sidecar_rel) =
                if stack_remaining > 0
                    && let Some((ref sid, _, ref first_id)) = current_stack
                {
                    stack_remaining -= 1;
                    let ord = stack_order;
                    stack_order += 1;
                    let vlabel = match ord {
                        1 => "B - Alt Copy",
                        _ => "C - Bold Crop",
                    };
                    (
                        Some(sid.clone()),
                        Some(vlabel.to_owned()),
                        Some(ord),
                        first_id.clone(),
                        format!("{stem}.tl.json"),
                    )
                } else if i % 10 == 0 && i + 2 < spec.asset_count {
                    let sid = StackId::new().to_string();
                    let is_same_folder = i % 20 == 0;
                    let stack_folder_id = if is_same_folder {
                        Some(folder_id.to_string())
                    } else {
                        None
                    };
                    let stack_sidecar = if is_same_folder {
                        Some(format!("stack_{i:05}.tlstack.json"))
                    } else {
                        None
                    };
                    stmt_stack.execute(params![
                        sid,
                        stack_folder_id,
                        stack_sidecar,
                        format!("Split Test Stack {i:05}"),
                        asset_id,
                        ts_str,
                    ])?;
                    if let Some(cid) = col_tag_ids.get(collection) {
                        stmt_stag.execute(params![sid, cid])?;
                    }
                    current_stack = Some((sid.clone(), asset_id.clone(), Some(asset_id.clone())));
                    stack_remaining = 2;
                    stack_order = 1;
                    (
                        Some(sid),
                        Some("A - Primary".to_owned()),
                        Some(0_i64),
                        None,
                        stack_sidecar.unwrap_or_else(|| format!("{stem}.tl.json")),
                    )
                } else {
                    current_stack = None;
                    (None, None, None, None, format!("{stem}.tl.json"))
                };

            stmt_asset.execute(params![
                asset_id,
                folder_id.to_string(),
                stack_id_opt,
                stem,
                title,
                variant_label_opt,
                order_opt,
                parent_id_opt,
                sidecar_rel,
                ts_str,
            ])?;
            let asset_rowid = tx.last_insert_rowid();

            // 2 renditions per asset (PNG primary + WebP export), plus .pcraft source on every 3rd asset.
            let png_hash =
                ContentHash::from(blake3::hash(format!("{stem}.png").as_bytes())).as_hex();
            let webp_hash =
                ContentHash::from(blake3::hash(format!("{stem}.webp").as_bytes())).as_hex();
            stmt_rend.execute(params![
                RenditionId::new().to_string(),
                asset_id,
                format!("{stem}.png"),
                "png",
                "master",
                1_i64,
                1280_i64,
                720_i64,
                180_000_i64,
                png_hash,
                ts.timestamp(),
            ])?;
            stmt_rend.execute(params![
                RenditionId::new().to_string(),
                asset_id,
                format!("{stem}.webp"),
                "webp",
                "export",
                0_i64,
                1280_i64,
                720_i64,
                42_000_i64,
                webp_hash,
                ts.timestamp(),
            ])?;
            if i % 3 == 0 {
                let pc_hash =
                    ContentHash::from(blake3::hash(format!("{stem}.pcraft").as_bytes())).as_hex();
                stmt_rend.execute(params![
                    RenditionId::new().to_string(),
                    asset_id,
                    format!("{stem}.pcraft"),
                    "pcraft",
                    "source",
                    0_i64,
                    Option::<i64>::None,
                    Option::<i64>::None,
                    950_000_i64,
                    pc_hash,
                    ts.timestamp(),
                ])?;
            }

            if let Some(tid) = state_tag_ids.get(state) {
                stmt_atag.execute(params![asset_id, tid])?;
            }
            if let Some(tid) = col_tag_ids.get(collection) {
                stmt_atag.execute(params![asset_id, tid])?;
            }
            if let Some(tid) = user_tag_ids.get(tag1) {
                stmt_atag.execute(params![asset_id, tid])?;
            }
            if let Some(tid) = user_tag_ids.get(tag2) {
                stmt_atag.execute(params![asset_id, tid])?;
            }

            stmt_cfv.execute(params![
                "asset",
                asset_id,
                "ctr_percent",
                Option::<String>::None,
                Some(ctr),
                Option::<i64>::None,
            ])?;
            stmt_cfv.execute(params![
                "asset",
                asset_id,
                "platform",
                Some(platform),
                Option::<f64>::None,
                Option::<i64>::None,
            ])?;
            stmt_cfv.execute(params![
                "asset",
                asset_id,
                "hook_text",
                Some(&hook),
                Option::<f64>::None,
                Option::<i64>::None,
            ])?;
            stmt_cfv.execute(params![
                "asset",
                asset_id,
                "approved",
                Option::<String>::None,
                Option::<f64>::None,
                Some(i64::from(approved)),
            ])?;
            stmt_cfv.execute(params![
                "asset",
                asset_id,
                "publish_date",
                Some(&pub_date),
                Option::<f64>::None,
                Option::<i64>::None,
            ])?;

            stmt_note.execute(params![
                NoteId::new().to_string(),
                "asset",
                asset_id,
                "claude-code",
                note_body,
                ts_str,
            ])?;

            let tags_fts = format!("{state} {collection} {tag1} {tag2}");
            let custom_fts =
                format!("platform {platform} hook_text {hook} publish_date {pub_date}");
            let notes_fts = format!("claude-code {note_body}");
            stmt_fts.execute(params![
                asset_rowid,
                asset_id,
                title,
                stem,
                tags_fts,
                custom_fts,
                notes_fts,
            ])?;
        }
    }

    tx.commit()?;
    db.connection()
        .execute_batch("ANALYZE; PRAGMA wal_checkpoint(TRUNCATE);")?;
    drop(db);

    let verify = verify_database(&paths.database)?;
    Ok(CorpusReport {
        database: paths.database.clone(),
        seed: spec.seed,
        asset_count: spec.asset_count,
        elapsed_ms: start.elapsed().as_millis(),
        verify,
    })
}
