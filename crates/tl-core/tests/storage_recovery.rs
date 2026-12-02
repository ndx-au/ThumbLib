use std::collections::BTreeMap;
use std::fs;
use std::num::NonZeroU32;
use std::path::Path;

use chrono::{TimeZone, Utc};
use tl_core::config::{AppConfig, AppPaths};
use tl_core::domain::{
    AgentNote, AssetId, ContentHash, CustomFieldDef, CustomFieldType, CustomFieldValue,
    LogicalAsset, NoteId, RelFilePath, RelFolderPath, Rendition, RenditionFormat, RenditionRole,
    Stack, StackId, StackMember, TagNamespace, Tags,
};
use tl_core::sidecar::Sidecar;
use tl_core::storage::{
    AssetQuery, EntityKind, FieldPredicate, LibraryDb, REQUIRED_TABLES, StorageError,
    rebuild_from_sidecars, restore_from_shadow, shadow_backup, shadow_slot_path,
    validate_and_rotate_staged_shadow, verify_database,
};

fn hash_file(path: &Path) -> blake3::Hash {
    let bytes = fs::read(path).expect("read file for blake3");
    blake3::hash(&bytes)
}

fn sample_rendition(
    filename: &str,
    format: RenditionFormat,
    role: RenditionRole,
    primary: bool,
) -> Rendition {
    Rendition {
        filename: filename.parse().expect("valid rel file"),
        format,
        role,
        is_primary: primary,
        width: NonZeroU32::new(1280),
        height: NonZeroU32::new(720),
        bytes: 42_000,
        blake3: ContentHash::from(blake3::hash(filename.as_bytes())),
    }
}

#[test]
fn schema_pragmas_and_crud_round_trip_with_fts5() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::resolve(Some(tmp.path().join("cfg"))).expect("paths");
    let root_dir = tmp.path().join("library");
    fs::create_dir_all(root_dir.join("youtube/ep42")).expect("create root");

    let mut db = LibraryDb::open(&paths).expect("open db");
    let sqlite_version: String = db
        .connection()
        .query_row("SELECT sqlite_version()", [], |row| row.get(0))
        .expect("read bundled SQLite runtime version");
    eprintln!("Bundled SQLite runtime version: {sqlite_version}");
    assert!(
        rusqlite::version_number() >= 3_054_000,
        "bundled SQLite {sqlite_version} precedes the RUSTSEC-2026-0459 fix"
    );
    let pragmas = db.pragmas().expect("read pragmas");
    assert_eq!(pragmas.journal_mode, "wal");
    assert_eq!(pragmas.synchronous, 1);
    assert_eq!(pragmas.foreign_keys, 1);
    assert!(pragmas.busy_timeout >= 5000);

    let report = verify_database(&paths.database).expect("verify empty initialized db");
    assert!(report.ok);
    for table in REQUIRED_TABLES {
        assert!(report.table_counts.contains_key(*table), "missing {table}");
    }

    let root = db
        .add_root(Some(&paths), &root_dir, Some("Main"))
        .expect("add root");
    assert_eq!(db.list_roots().expect("list roots").len(), 1);

    let ctr_def = CustomFieldDef {
        key: "ctr_percent".into(),
        label: "CTR %".into(),
        field_type: CustomFieldType::Number,
        options: vec![],
        sort_order: 1,
    };
    let platform_def = CustomFieldDef {
        key: "platform".into(),
        label: "Platform".into(),
        field_type: CustomFieldType::SingleSelect,
        options: vec!["youtube".into(), "shorts".into()],
        sort_order: 2,
    };
    db.define_custom_field(&paths, &ctr_def)
        .expect("define ctr_percent");
    db.define_custom_field(&paths, &platform_def)
        .expect("define platform");

    let asset_id = AssetId::new();
    let mut custom_fields = BTreeMap::new();
    custom_fields.insert(
        "ctr_percent".into(),
        CustomFieldValue::Number(serde_json::Number::from_f64(7.2).expect("num")),
    );
    custom_fields.insert("platform".into(), CustomFieldValue::Text("youtube".into()));
    let asset = LogicalAsset {
        asset_id,
        stem: "ep42_hero".into(),
        title: Some("Rust Memory Safety Explained".into()),
        stack_id: None,
        variant_label: None,
        order: None,
        parent_asset_id: None,
        updated_at: Utc.with_ymd_and_hms(2026, 11, 30, 1, 0, 0).unwrap(),
        tags: Tags {
            user: vec!["rust".into(), "high-contrast".into()],
            collection: vec!["q4-series".into()],
            state: vec!["candidate".into()],
        },
        custom_fields,
        agent_notes: vec![AgentNote {
            id: NoteId::new(),
            author: "claude-code".into(),
            created_at: Utc.with_ymd_and_hms(2026, 11, 30, 1, 0, 0).unwrap(),
            body: "Bold borrow-checker diagram on dark background".into(),
        }],
        renditions: vec![
            sample_rendition(
                "ep42_hero.pcraft",
                RenditionFormat::Pcraft,
                RenditionRole::Source,
                false,
            ),
            sample_rendition(
                "ep42_hero.png",
                RenditionFormat::Png,
                RenditionRole::Master,
                true,
            ),
        ],
    };

    let folder: RelFolderPath = "youtube/ep42".parse().expect("folder");
    let sidecar_rel: RelFilePath = "ep42_hero.tl.json".parse().expect("sidecar rel");
    db.upsert_asset_sidecar(root.id, &folder, &sidecar_rel, &asset, &BTreeMap::new())
        .expect("upsert asset");

    // Verify nested folder parent chain was created
    let folders = db.list_folders(Some(root.id)).expect("list folders");
    assert_eq!(folders.len(), 3); // "", "youtube", "youtube/ep42"

    // Verify FTS5 + tag + custom field query immediately finds the asset
    let hits = db
        .query_assets(&AssetQuery {
            folder: Some("youtube".into()),
            collections: vec!["q4-series".into()],
            states: vec!["candidate".into()],
            tags: vec!["rust".into()],
            fields: vec![FieldPredicate {
                key: "platform".into(),
                value: "youtube".into(),
            }],
            text: Some("borrow".into()),
            ..AssetQuery::default()
        })
        .expect("query assets");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].asset_id, asset_id);
    assert_eq!(hits[0].state.as_deref(), Some("candidate"));
    assert!(hits[0].snippet.is_some());

    // Mutate note & tag and verify FTS5 updates immediately
    db.add_asset_tag(asset_id, TagNamespace::User, "ferris")
        .expect("add tag");
    db.add_agent_note(
        EntityKind::Asset,
        &asset_id.to_string(),
        &AgentNote {
            id: NoteId::new(),
            author: "studio".into(),
            created_at: Utc.with_ymd_and_hms(2026, 11, 30, 2, 0, 0).unwrap(),
            body: "Approved for split test".into(),
        },
    )
    .expect("add note");

    let hits = db
        .query_assets(&AssetQuery {
            text: Some("ferris split".into()),
            ..AssetQuery::default()
        })
        .expect("query updated fts");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].asset_id, asset_id);

    let detail = db
        .get_asset_detail(asset_id, true, true)
        .expect("asset detail");
    assert_eq!(detail.agent_notes.as_ref().expect("notes").len(), 2);
}

#[test]
fn rolling_shadow_backup_caps_at_keep_and_recovers_from_corruption() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::resolve(Some(tmp.path().join("cfg"))).expect("paths");
    let root_dir = tmp.path().join("root_a");
    let folder_a = root_dir.join("ep42");
    let folder_b = root_dir.join("ep43");
    fs::create_dir_all(&folder_a).expect("mkdir ep42");
    fs::create_dir_all(&folder_b).expect("mkdir ep43");

    // Write a same-folder stack sidecar + cross-folder stack asset sidecars on disk.
    let db = LibraryDb::open(&paths).expect("open db");
    let root = db
        .add_root(Some(&paths), &root_dir, Some("RootA"))
        .expect("add root");

    let member_a = AssetId::new();
    let member_b = AssetId::new();
    let stack_id = StackId::new();
    let mut stack_sidecar = Sidecar::Stack(Stack {
        stack_id,
        title: "EP42 Split Test".into(),
        cover_asset_id: member_a,
        updated_at: Utc.with_ymd_and_hms(2026, 11, 30, 1, 15, 0).unwrap(),
        tags: Tags {
            user: vec!["face-closeup".into()],
            collection: vec!["rust-deep-dives".into()],
            state: vec!["testing".into()],
        },
        custom_fields: BTreeMap::from([(
            "video_id".into(),
            CustomFieldValue::Text("ep42_vid".into()),
        )]),
        agent_notes: vec![AgentNote {
            id: NoteId::new(),
            author: "agent".into(),
            created_at: Utc.with_ymd_and_hms(2026, 11, 30, 1, 0, 0).unwrap(),
            body: "Stack shared brief".into(),
        }],
        members: vec![
            StackMember {
                asset_id: member_a,
                variant_label: Some("A".into()),
                order: 0,
                parent_asset_id: None,
                state_override: Some("testing".into()),
                custom_fields_override: BTreeMap::from([(
                    "ctr_percent".into(),
                    CustomFieldValue::Number(serde_json::Number::from_f64(6.4).unwrap()),
                )]),
                agent_notes: vec![],
                renditions: vec![sample_rendition(
                    "varA.png",
                    RenditionFormat::Png,
                    RenditionRole::Master,
                    true,
                )],
            },
            StackMember {
                asset_id: member_b,
                variant_label: Some("B".into()),
                order: 1,
                parent_asset_id: Some(member_a),
                state_override: None,
                custom_fields_override: BTreeMap::new(),
                agent_notes: vec![AgentNote {
                    id: NoteId::new(),
                    author: "studio".into(),
                    created_at: Utc.with_ymd_and_hms(2026, 11, 30, 1, 5, 0).unwrap(),
                    body: "Variant B note".into(),
                }],
                renditions: vec![sample_rendition(
                    "varB.png",
                    RenditionFormat::Png,
                    RenditionRole::Master,
                    true,
                )],
            },
        ],
    });
    stack_sidecar
        .write(&folder_a.join("ep42_ab.tlstack.json"))
        .expect("write stack sidecar");

    // Cross-folder stack referenced by two standalone .tl.json sidecars in different folders
    let cross_stack_id = StackId::new();
    let cross_1 = AssetId::new();
    let cross_2 = AssetId::new();
    let mut cross_sidecar_1 = Sidecar::Asset(LogicalAsset {
        asset_id: cross_1,
        stem: "cross_a".into(),
        title: Some("Cross A".into()),
        stack_id: Some(cross_stack_id),
        variant_label: Some("X1".into()),
        order: Some(0),
        parent_asset_id: None,
        updated_at: Utc::now(),
        tags: Tags {
            user: vec!["cross-tag".into()],
            collection: vec!["cross-col".into()],
            state: vec!["wip".into()],
        },
        custom_fields: BTreeMap::new(),
        agent_notes: vec![],
        renditions: vec![sample_rendition(
            "cross_a.png",
            RenditionFormat::Png,
            RenditionRole::Master,
            true,
        )],
    });
    cross_sidecar_1
        .write(&folder_a.join("cross_a.tl.json"))
        .expect("write cross_a");
    let mut cross_sidecar_2 = Sidecar::Asset(LogicalAsset {
        asset_id: cross_2,
        stem: "cross_b".into(),
        title: Some("Cross B".into()),
        stack_id: Some(cross_stack_id),
        variant_label: Some("X2".into()),
        order: Some(1),
        parent_asset_id: Some(cross_1),
        updated_at: Utc::now(),
        tags: Tags {
            user: vec!["cross-tag".into()],
            collection: vec![],
            state: vec!["candidate".into()],
        },
        custom_fields: BTreeMap::new(),
        agent_notes: vec![],
        renditions: vec![sample_rendition(
            "cross_b.webp",
            RenditionFormat::Webp,
            RenditionRole::Export,
            true,
        )],
    });
    cross_sidecar_2
        .write(&folder_b.join("cross_b.tl.json"))
        .expect("write cross_b");

    // Populate initial DB via rebuild so we have full indexed state
    let _ = root;
    drop(db);
    let initial_rebuild = rebuild_from_sidecars(&paths).expect("initial rebuild");
    assert_eq!(initial_rebuild.assets_indexed, 4);
    assert_eq!(initial_rebuild.stack_sidecars, 1);
    assert_eq!(initial_rebuild.asset_sidecars, 2);
    assert!(initial_rebuild.warnings.is_empty());

    // Run 9 rolling shadow backup cycles with keep=7 -> must cap at 01..07 with zero stray temp files
    let config = AppConfig::load_or_create(&paths).expect("load config");
    assert_eq!(config.shadow_backups.keep, 7);
    for _ in 0..9 {
        let rep = shadow_backup(&paths, config.shadow_backups.keep).expect("shadow backup");
        assert_eq!(rep.quick_check, "ok");
    }
    let shadow_entries: Vec<_> = fs::read_dir(&paths.shadow_dir)
        .expect("read shadow dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(shadow_entries.len(), 7);
    for slot in 1..=7 {
        assert!(shadow_slot_path(&paths.shadow_dir, slot).is_file());
    }
    assert!(!shadow_slot_path(&paths.shadow_dir, 8).exists());

    // KNOWN-BAD CONTROL 1: Corrupt primary DB (truncate/zero header)
    fs::write(&paths.database, [0_u8; 64]).expect("corrupt primary db");
    let err = verify_database(&paths.database).expect_err("corrupt db must fail verify");
    assert!(matches!(err, StorageError::CorruptDatabase { .. }));

    // Skipping recovery keeps verification failing
    assert!(verify_database(&paths.database).is_err());

    // Restore from shadow slot 01 -> 100% parity
    let restored = restore_from_shadow(&paths, 1).expect("restore from shadow");
    assert!(restored.verify.ok);
    assert_eq!(restored.verify.table_counts["assets"], 4);
    assert_eq!(restored.verify.table_counts["stacks"], 2);
    assert_eq!(restored.verify.table_counts["search_fts"], 4);

    // Delete primary DB completely and rebuild from sidecars -> 100% parity
    fs::remove_file(&paths.database).expect("delete primary db");
    assert!(verify_database(&paths.database).is_err());
    let rebuilt = rebuild_from_sidecars(&paths).expect("rebuild from sidecars");
    assert!(rebuilt.verify.ok);
    assert_eq!(rebuilt.assets_indexed, 4);
    assert_eq!(rebuilt.fts_rows, 4);
    assert_eq!(rebuilt.verify.table_counts["stacks"], 2);

    let db = LibraryDb::open(&paths).expect("reopen rebuilt db");
    let cross_stack = db
        .get_stack_detail(cross_stack_id)
        .expect("cross-folder stack stitched");
    assert_eq!(cross_stack.members.len(), 2);
    assert_eq!(cross_stack.members[1].parent_asset_id, Some(cross_1));
    let same_stack = db.get_stack_detail(stack_id).expect("same-folder stack");
    assert_eq!(same_stack.cover_asset_id, Some(member_a));
    assert_eq!(same_stack.members.len(), 2);
}

#[test]
fn known_bad_control_corrupt_staging_shadow_preserves_healthy_slots() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::resolve(Some(tmp.path().join("cfg"))).expect("paths");
    let db = LibraryDb::open(&paths).expect("open db");
    drop(db);

    shadow_backup(&paths, 7).expect("shadow 1");
    shadow_backup(&paths, 7).expect("shadow 2");
    let slot1 = shadow_slot_path(&paths.shadow_dir, 1);
    let slot2 = shadow_slot_path(&paths.shadow_dir, 2);
    let hash1_before = hash_file(&slot1);
    let hash2_before = hash_file(&slot2);

    // Inject a corrupt staging shadow file
    let corrupt_staging = paths.shadow_dir.join(".corrupt.staging.sqlite");
    fs::write(&corrupt_staging, b"not a valid sqlite database file at all").expect("write corrupt");

    let err = validate_and_rotate_staged_shadow(&paths.shadow_dir, &corrupt_staging, 7)
        .expect_err("corrupt staging shadow must fail quick_check");
    assert!(matches!(err, StorageError::ShadowValidationFailed { .. }));
    assert!(!corrupt_staging.exists(), "staging file must be cleaned up");
    assert_eq!(hash_file(&slot1), hash1_before);
    assert_eq!(hash_file(&slot2), hash2_before);
}

#[test]
fn known_bad_control_schema_constraints_reject_invalid_tag_kind_and_orphan_fk() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::resolve(Some(tmp.path().join("cfg"))).expect("paths");
    let db = LibraryDb::open(&paths).expect("open db");

    // Invalid tag kind outside ('user', 'collection', 'state')
    let bad_tag = db.connection().execute(
        "INSERT INTO tags (id, kind, name, sort_order) VALUES ('01K9X2A7Q8M5V3R2T6Y9W1B4C0', 'bogus', 'nope', 0)",
        [],
    );
    assert!(
        bad_tag.is_err(),
        "CHECK constraint must reject bogus tag kind"
    );

    // Orphan foreign key in folders referencing nonexistent root_id
    let orphan_fk = db.connection().execute(
        "INSERT INTO folders (id, root_id, rel_path, parent_folder_id) VALUES ('01K9X2A7Q8M5V3R2T6Y9W1B4C1', '01K9X2A7Q8M5V3R2T6Y9W1B4C9', 'orphan', NULL)",
        [],
    );
    assert!(
        orphan_fk.is_err(),
        "FOREIGN KEY constraint must reject orphan folder"
    );
}
