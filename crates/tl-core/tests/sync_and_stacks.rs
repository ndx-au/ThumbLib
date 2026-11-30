use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use chrono::{Duration, Utc};
use tl_core::config::{AppConfig, AppPaths, SyncConflictPolicy};
use tl_core::domain::{
    AgentNote, AssetId, CustomFieldDef, CustomFieldType, CustomFieldValue, NoteId, TagNamespace,
};
use tl_core::import::{ImportOptions, import_folder};
use tl_core::sidecar::Sidecar;
use tl_core::stacks::{
    add_to_stack, create_stack, remove_from_stack, set_stack_cover, write_through_asset,
};
use tl_core::storage::{AssetQuery, EntityKind, LibraryDb, rebuild_from_sidecars};
use tl_core::sync::{SyncError, SyncMode, SyncWinner, sync_library};

fn minimal_png() -> Vec<u8> {
    let mut out = Vec::from(&b"\x89PNG\r\n\x1a\n"[..]);
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&1280_u32.to_be_bytes());
    ihdr.extend_from_slice(&720_u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    out.extend_from_slice(&(ihdr.len() as u32).to_be_bytes());
    out.extend_from_slice(b"IHDR");
    out.extend_from_slice(&ihdr);
    out.extend_from_slice(&0_u32.to_be_bytes());
    out.extend_from_slice(&0_u32.to_be_bytes());
    out.extend_from_slice(b"IEND");
    out.extend_from_slice(&0_u32.to_be_bytes());
    out
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("create dst");
    for entry in fs::read_dir(src).expect("read src") {
        let entry = entry.expect("entry");
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if path.is_dir() {
            copy_dir_recursive(&path, &target);
        } else {
            fs::copy(&path, &target).expect("copy file");
        }
    }
}

#[test]
fn bidirectional_sync_conflict_controls_and_mtime_fallback() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::resolve(Some(tmp.path().join("cfg"))).expect("paths");
    let root_dir = tmp.path().join("lib");
    fs::create_dir_all(&root_dir).expect("mkdir");
    fs::write(root_dir.join("hero.png"), minimal_png()).expect("write png");

    let mut db = LibraryDb::open(&paths).expect("open db");
    db.add_root(Some(&paths), &root_dir, Some("Lib"))
        .expect("add root");
    db.define_custom_field(
        &paths,
        &CustomFieldDef {
            key: "hook".into(),
            label: "Hook".into(),
            field_type: CustomFieldType::Text,
            options: vec![],
            sort_order: 1,
        },
    )
    .expect("define hook");

    import_folder(&mut db, &paths, &root_dir, ImportOptions::default()).expect("import");
    let hits = db.query_assets(&AssetQuery::default()).expect("query");
    let asset_id = hits[0].asset_id;
    let sidecar_path = root_dir.join("hero.tl.json");

    // Mutate DB and write through cleanly
    db.add_asset_tag(asset_id, TagNamespace::State, "wip")
        .expect("set wip");
    db.add_asset_tag(asset_id, TagNamespace::User, "db-tag")
        .expect("add db tag");
    db.set_custom_field_value(
        EntityKind::Asset,
        &asset_id.to_string(),
        "hook",
        &CustomFieldValue::Text("db-hook".into()),
    )
    .expect("set hook");
    let synced_ts = write_through_asset(&mut db, asset_id).expect("write through");

    // KNOWN-BAD CONTROL 1: Diverging DB vs sidecar conflict
    // 1a. Mutate DB to "candidate" (older than disk edit we are about to make)
    db.remove_asset_tag(asset_id, TagNamespace::State, "wip")
        .expect("rm wip");
    db.add_asset_tag(asset_id, TagNamespace::State, "candidate")
        .expect("set candidate");
    db.set_custom_field_value(
        EntityKind::Asset,
        &asset_id.to_string(),
        "hook",
        &CustomFieldValue::Text("db-diverged-hook".into()),
    )
    .expect("set db hook");

    // 1b. Mutate on-disk sidecar with newer updated_at and diverging state, tag, and custom field
    let Sidecar::Asset(mut disk_asset) = Sidecar::read(&sidecar_path).expect("read sidecar") else {
        panic!("expected asset");
    };
    disk_asset.tags.state = vec!["published".into()];
    disk_asset.tags.user = vec!["disk-tag".into()];
    disk_asset.custom_fields.insert(
        "hook".into(),
        CustomFieldValue::Text("disk-newer-hook".into()),
    );
    disk_asset.updated_at = synced_ts + Duration::seconds(60);
    let encoded = Sidecar::Asset(disk_asset).encode().expect("encode");
    fs::write(&sidecar_path, &encoded).expect("write diverged sidecar");
    let sidecar_before = fs::read(&sidecar_path).expect("read bytes");

    // Report mode: reports exact field-level diffs and mutates neither DB nor disk
    let report = sync_library(&mut db, &paths, SyncMode::Report).expect("sync report");
    assert_eq!(report.conflicts.len(), 1);
    assert_eq!(report.applied_from_disk, 0);
    assert_eq!(report.applied_from_db, 0);
    let conflict = &report.conflicts[0];
    assert_eq!(conflict.recommended_winner, SyncWinner::Disk);
    assert_eq!(conflict.resolution, "reported_only");
    let diff_fields: Vec<&str> = conflict.diffs.iter().map(|d| d.field.as_str()).collect();
    assert!(diff_fields.contains(&"state"));
    assert!(diff_fields.contains(&"tags.user"));
    assert!(diff_fields.contains(&"custom_fields.hook"));
    assert_eq!(
        fs::read(&sidecar_path).expect("read after report"),
        sidecar_before
    );
    assert_eq!(
        db.get_asset_tags(asset_id).expect("tags").state,
        vec!["candidate"]
    );

    // ConfirmBeforeOverwritingSqlite policy: flags pending confirmation without overwriting SQLite
    let mut cfg = AppConfig::load_or_create(&paths).expect("load cfg");
    cfg.conflict_policy = SyncConflictPolicy::ConfirmBeforeOverwritingSqlite;
    cfg.save(&paths).expect("save cfg");
    let confirm_rep = sync_library(&mut db, &paths, SyncMode::Auto).expect("sync confirm");
    assert_eq!(confirm_rep.pending_confirmation, 1);
    assert_eq!(confirm_rep.applied_from_disk, 0);
    assert_eq!(
        db.get_asset_tags(asset_id).expect("tags").state,
        vec!["candidate"]
    );

    // PreferDisk applies disk values to SQLite + FTS5
    let disk_rep = sync_library(&mut db, &paths, SyncMode::PreferDisk).expect("prefer disk");
    assert_eq!(disk_rep.applied_from_disk, 1);
    assert_eq!(
        db.get_asset_tags(asset_id).expect("tags").state,
        vec!["published"]
    );
    let fts_hits = db
        .query_assets(&AssetQuery {
            text: Some("disk-newer-hook".into()),
            ..AssetQuery::default()
        })
        .expect("fts");
    assert_eq!(fts_hits.len(), 1);

    // KNOWN-BAD CONTROL 2: External sidecar edit with UNBUMPED updated_at (caught by mtime fallback!)
    // Backdate DB + sidecar updated_at by 10 minutes so current filesystem mtime is strictly newer.
    let older_ts = Utc::now() - Duration::minutes(10);
    db.connection()
        .execute(
            "UPDATE assets SET updated_at = ?1 WHERE id = ?2",
            rusqlite::params![older_ts.to_rfc3339(), asset_id.to_string()],
        )
        .expect("backdate db");
    let Sidecar::Asset(mut unbumped) = Sidecar::read(&sidecar_path).expect("read sidecar") else {
        panic!("expected asset");
    };
    unbumped.updated_at = older_ts; // identical to DB updated_at!
    unbumped.title = Some("External Unbumped Edit".into());
    let encoded_unbumped = Sidecar::Asset(unbumped).encode().expect("encode unbumped");
    fs::write(&sidecar_path, &encoded_unbumped).expect("write unbumped");

    cfg.conflict_policy = SyncConflictPolicy::AutoApplyNewest;
    cfg.save(&paths).expect("save auto policy");
    let mtime_rep = sync_library(&mut db, &paths, SyncMode::Auto).expect("sync mtime fallback");
    assert_eq!(mtime_rep.applied_from_disk, 1);
    assert_eq!(mtime_rep.conflicts[0].recommended_winner, SyncWinner::Disk);
    let detail = db.get_asset_detail(asset_id, false, false).expect("detail");
    assert_eq!(detail.title.as_deref(), Some("External Unbumped Edit"));

    // PreferDb overwrites disk sidecar atomically from SQLite
    db.add_asset_tag(asset_id, TagNamespace::User, "prefer-db-tag")
        .expect("add prefer-db-tag");
    let db_rep = sync_library(&mut db, &paths, SyncMode::PreferDb).expect("prefer db");
    assert_eq!(db_rep.applied_from_db, 1);
    let Sidecar::Asset(after_db) = Sidecar::read(&sidecar_path).expect("read after prefer-db")
    else {
        panic!("expected asset");
    };
    assert!(after_db.tags.user.contains(&"prefer-db-tag".to_owned()));
}

#[test]
fn stack_lifecycle_member_promotion_cross_folder_and_portability_round_trip() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::resolve(Some(tmp.path().join("cfg"))).expect("paths");
    let root_a = tmp.path().join("root_a");
    let ep42 = root_a.join("ep42");
    let ep43 = root_a.join("ep43");
    fs::create_dir_all(&ep42).expect("mkdir ep42");
    fs::create_dir_all(&ep43).expect("mkdir ep43");

    fs::write(ep42.join("var_a.png"), minimal_png()).expect("write var_a");
    fs::write(ep42.join("var_b.png"), minimal_png()).expect("write var_b");
    fs::write(ep42.join("var_c.png"), minimal_png()).expect("write var_c");
    fs::write(ep43.join("cross_y.png"), minimal_png()).expect("write cross_y");

    let mut db = LibraryDb::open(&paths).expect("open db");
    db.add_root(Some(&paths), &root_a, Some("RootA"))
        .expect("add root_a");
    db.define_custom_field(
        &paths,
        &CustomFieldDef {
            key: "video_id".into(),
            label: "Video ID".into(),
            field_type: CustomFieldType::Text,
            options: vec![],
            sort_order: 1,
        },
    )
    .expect("define video_id");

    import_folder(&mut db, &paths, &root_a, ImportOptions::default()).expect("import root_a");

    let id_a = db.resolve_asset_id("ep42/var_a.png").expect("id_a");
    let id_b = db.resolve_asset_id("ep42/var_b.png").expect("id_b");
    let id_c = db.resolve_asset_id("ep42/var_c.png").expect("id_c");
    let id_y = db.resolve_asset_id("ep43/cross_y.png").expect("id_y");

    // 1. Create same-folder stack from var_a + var_b
    let stack = create_stack(
        &mut db,
        &[id_a, id_b],
        Some("EP42 AB Test"),
        Some("ep42_ab"),
        Some(id_a),
    )
    .expect("create same-folder stack");
    assert_eq!(stack.members.len(), 2);
    assert!(ep42.join("ep42_ab.tlstack.json").is_file());
    assert!(!ep42.join("var_a.tl.json").exists());
    assert!(!ep42.join("var_b.tl.json").exists());
    // Original image files untouched
    assert!(ep42.join("var_a.png").is_file());
    assert!(ep42.join("var_b.png").is_file());

    // Add stack-level tags, custom field, and note, then add var_c
    db.add_stack_tag(stack.stack_id, TagNamespace::Collection, "rust-series")
        .expect("stack col");
    db.add_stack_tag(stack.stack_id, TagNamespace::User, "split-test")
        .expect("stack user");
    db.set_custom_field_value(
        EntityKind::Stack,
        &stack.stack_id.to_string(),
        "video_id",
        &CustomFieldValue::Text("vid_42".into()),
    )
    .expect("stack video_id");
    db.add_agent_note(
        EntityKind::Stack,
        &stack.stack_id.to_string(),
        &AgentNote {
            id: NoteId::new(),
            author: "agent".into(),
            created_at: Utc::now(),
            body: "Shared stack brief".into(),
        },
    )
    .expect("stack note");

    let stack = add_to_stack(&mut db, stack.stack_id, &[id_c]).expect("add var_c");
    assert_eq!(stack.members.len(), 3);
    assert!(!ep42.join("var_c.tl.json").exists());

    // KNOWN-BAD CONTROL 3a: set_stack_cover with non-member asset ID must fail with zero writes
    let cover_err = set_stack_cover(&mut db, stack.stack_id, id_y)
        .expect_err("non-member cover must be rejected");
    assert!(matches!(cover_err, SyncError::NonMemberCover { .. }));
    assert_eq!(
        db.get_stack_detail(stack.stack_id)
            .expect("detail")
            .cover_asset_id,
        Some(id_a)
    );

    // Valid set_stack_cover
    let stack = set_stack_cover(&mut db, stack.stack_id, id_b).expect("set cover to B");
    assert_eq!(stack.cover_asset_id, Some(id_b));

    // Remove var_c -> promotes merged stack metadata into var_c.tl.json!
    let after_rm = remove_from_stack(&mut db, stack.stack_id, id_c)
        .expect("remove var_c")
        .expect("stack still has 2 members");
    assert_eq!(after_rm.members.len(), 2);
    assert!(ep42.join("var_c.tl.json").is_file());
    let Sidecar::Asset(promoted_c) =
        Sidecar::read(&ep42.join("var_c.tl.json")).expect("read promoted var_c")
    else {
        panic!("expected asset sidecar");
    };
    assert!(promoted_c.stack_id.is_none());
    assert!(
        promoted_c
            .tags
            .collection
            .contains(&"rust-series".to_owned())
    );
    assert!(promoted_c.tags.user.contains(&"split-test".to_owned()));
    assert_eq!(
        promoted_c.custom_fields.get("video_id"),
        Some(&CustomFieldValue::Text("vid_42".into()))
    );
    assert!(
        promoted_c
            .agent_notes
            .iter()
            .any(|n| n.body == "Shared stack brief")
    );

    // 2. Folder portability round-trip: copy ep42 folder into a completely different root & DB!
    let paths_b = AppPaths::resolve(Some(tmp.path().join("cfg_b"))).expect("paths_b");
    let root_b = tmp
        .path()
        .join("completely_different_machine/portable_root");
    copy_dir_recursive(&ep42, &root_b.join("imported_ep42"));

    // Confirm zero absolute paths exist inside any copied sidecar JSON
    for entry in fs::read_dir(root_b.join("imported_ep42")).expect("read copied dir") {
        let p = entry.expect("entry").path();
        if p.to_string_lossy().ends_with(".json") {
            let text = fs::read_to_string(&p).expect("read sidecar text");
            assert!(
                !text.contains(root_a.to_string_lossy().as_ref()),
                "absolute path leaked into sidecar {}",
                p.display()
            );
        }
    }

    let mut db_b = LibraryDb::open(&paths_b).expect("open db_b");
    db_b.add_root(Some(&paths_b), &root_b, Some("Portable"))
        .expect("add root_b");
    let port_report =
        import_folder(&mut db_b, &paths_b, &root_b, ImportOptions::default()).expect("import b");
    assert_eq!(port_report.existing_sidecars_ingested, 2); // ep42_ab.tlstack.json + var_c.tl.json
    let port_stack = db_b
        .get_stack_detail(stack.stack_id)
        .expect("portable stack");
    assert_eq!(port_stack.members.len(), 2);
    assert_eq!(port_stack.cover_asset_id, Some(id_b));
    assert_eq!(
        port_stack.custom_fields.get("video_id"),
        Some(&CustomFieldValue::Text("vid_42".into()))
    );

    // 3. Cross-folder stack: stack promoted var_c (in ep42) with cross_y (in ep43)
    let cross = create_stack(
        &mut db,
        &[id_c, id_y],
        Some("Cross Folder Pair"),
        None,
        Some(id_c),
    )
    .expect("create cross-folder stack");
    assert_eq!(cross.members.len(), 2);
    assert!(cross.sidecar_rel_path.is_none());
    assert!(ep42.join("var_c.tl.json").is_file());
    assert!(ep43.join("cross_y.tl.json").is_file());

    // Cross-folder stack survives rebuild_from_sidecars with 100% fidelity
    drop(db);
    let rebuilt = rebuild_from_sidecars(&paths).expect("rebuild cross-folder");
    assert_eq!(rebuilt.assets_indexed, 4);
    let mut db = LibraryDb::open(&paths).expect("reopen");
    let rebuilt_cross = db
        .get_stack_detail(cross.stack_id)
        .expect("rebuilt cross stack");
    assert_eq!(rebuilt_cross.members.len(), 2);

    // Dissolve same-folder stack by removing var_b -> leaves 1 member (var_a), dissolves cleanly!
    let dissolved = remove_from_stack(&mut db, stack.stack_id, id_b).expect("dissolve stack");
    assert!(dissolved.is_none());
    assert!(!ep42.join("ep42_ab.tlstack.json").exists());
    assert!(ep42.join("var_a.tl.json").is_file());
    assert!(ep42.join("var_b.tl.json").is_file());

    // KNOWN-BAD CONTROL 3b: Corrupt/traversal-bearing sidecar on disk emits warning without corrupting DB
    let bad_sidecar = ep42.join("evil.tl.json");
    fs::write(
        &bad_sidecar,
        r#"{"schema_version":1,"kind":"asset","asset_id":"01K9X2B1000000000000000000","stem":"evil","updated_at":"2026-11-30T01:00:00Z","renditions":[{"filename":"../escape.png","format":"png","role":"master","is_primary":true,"bytes":1,"blake3":"6666666666666666666666666666666666666666666666666666666666666666"}]}"#,
    )
    .expect("write evil sidecar");
    let bad_sync = sync_library(&mut db, &paths, SyncMode::Auto).expect("sync handles corrupt");
    assert!(
        bad_sync
            .warnings
            .iter()
            .any(|w| w.path == bad_sidecar && w.reason.contains("invalid rendition path")),
        "expected traversal warning, got {:?}",
        bad_sync.warnings
    );
    let _ = BTreeMap::<AssetId, ()>::new();
}
