use std::fs;
use std::path::Path;

use craft_keymap::Platform;
use egui::{Context, Pos2, RawInput, Rect, Shape, vec2};
use tempfile::TempDir;
use tl_core::config::SortOrder;
use tl_core::domain::{CustomFieldDef, CustomFieldType, CustomFieldValue, TagNamespace};
use tl_core::sidecar::Sidecar;
use tl_core::stacks::{add_to_stack, create_stack};
use tl_core::storage::verify_database;
use tl_gui::{EngineBridge, InspectorFieldState, StudioCommand, StudioShell, StudioState};

const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00,
    0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E,
    0x44, 0xAE, 0x42, 0x60, 0x82,
];

fn write_bytes(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create dirs");
    }
    fs::write(path, bytes).expect("write file");
}

fn push_shape_text(shape: &Shape, out: &mut Vec<String>) {
    match shape {
        Shape::Text(text) => out.push(text.galley.job.text.clone()),
        Shape::Vec(children) => {
            for child in children {
                push_shape_text(child, out);
            }
        }
        _ => {}
    }
}

#[test]
fn inspector_single_and_batch_mixed_edits_renditions_stack_lineage_notes_and_all_7_custom_fields() {
    let tmp = TempDir::new().expect("temp dir");
    let cfg_dir = tmp.path().join("cfg");
    let root_dir = tmp.path().join("Studio");

    // Multi-rendition stem (`hero.png` + `hero.webp`), plus stack variants (`var_a`, `var_b`).
    write_bytes(&root_dir.join("hero.png"), TINY_PNG);
    write_bytes(&root_dir.join("hero.webp"), b"RIFF\x00\x00\x00\x00WEBP");
    write_bytes(&root_dir.join("var_a.png"), TINY_PNG);
    write_bytes(&root_dir.join("var_b.png"), TINY_PNG);

    let mut bridge = EngineBridge::open(Some(cfg_dir)).expect("open bridge");
    bridge.add_and_import_root(&root_dir).expect("import root");

    let id_hero = bridge.db().resolve_asset_id("hero").expect("hero");
    let id_a = bridge.db().resolve_asset_id("var_a").expect("var_a");
    let id_b = bridge.db().resolve_asset_id("var_b").expect("var_b");

    // Create stack with var_a and add var_b derived from var_a (parent_asset_id lineage).
    let stack = create_stack(bridge.db_mut(), &[id_a], Some("AB Test"), None, None).expect("stack");
    add_to_stack(bridge.db_mut(), stack.stack_id, &[id_b]).expect("add derived member");
    bridge
        .db()
        .connection()
        .execute(
            "UPDATE assets SET parent_asset_id = ?1 WHERE id = ?2",
            [id_a.to_string(), id_b.to_string()],
        )
        .expect("set parent_asset_id");

    let mut state = StudioState::from_bridge(&bridge, Platform::Linux, None);
    state.apply_command(StudioCommand::SetSortOrder(SortOrder::NameAsc), &mut bridge);

    // 1. Define all 7 canonical custom field types -> persisted to config.json & SQLite.
    let field_defs = vec![
        CustomFieldDef {
            key: "hook_text".into(),
            label: "Hook Text".into(),
            field_type: CustomFieldType::Text,
            options: Vec::new(),
            sort_order: 0,
        },
        CustomFieldDef {
            key: "brief".into(),
            label: "Brief".into(),
            field_type: CustomFieldType::MultilineText,
            options: Vec::new(),
            sort_order: 1,
        },
        CustomFieldDef {
            key: "ctr_percent".into(),
            label: "CTR %".into(),
            field_type: CustomFieldType::Number,
            options: Vec::new(),
            sort_order: 2,
        },
        CustomFieldDef {
            key: "approved".into(),
            label: "Approved".into(),
            field_type: CustomFieldType::Boolean,
            options: Vec::new(),
            sort_order: 3,
        },
        CustomFieldDef {
            key: "platform".into(),
            label: "Platform".into(),
            field_type: CustomFieldType::SingleSelect,
            options: vec!["youtube".into(), "shorts".into()],
            sort_order: 4,
        },
        CustomFieldDef {
            key: "publish_date".into(),
            label: "Publish Date".into(),
            field_type: CustomFieldType::Date,
            options: Vec::new(),
            sort_order: 5,
        },
        CustomFieldDef {
            key: "video_url".into(),
            label: "Video URL".into(),
            field_type: CustomFieldType::Url,
            options: Vec::new(),
            sort_order: 6,
        },
    ];
    for def in field_defs {
        state.apply_command(StudioCommand::InspectorDefineCustomField(def), &mut bridge);
    }
    assert_eq!(bridge.db().list_custom_field_defs().expect("defs").len(), 7);
    assert_eq!(bridge.config().custom_field_defs.len(), 7);

    // 2. Single-asset edit: toggle primary rendition star on `hero` (png -> webp),
    //    set state, add collection & user tag, add & edit note, set custom field values.
    state.apply_command(StudioCommand::SelectSingleAsset(id_hero), &mut bridge);
    state.apply_command(
        StudioCommand::InspectorSetPrimaryRendition {
            asset_id: id_hero,
            filename: "hero.webp".into(),
        },
        &mut bridge,
    );
    let hero_detail = bridge
        .db()
        .get_asset_detail(id_hero, true, false)
        .expect("hero detail");
    assert!(
        hero_detail
            .renditions
            .iter()
            .any(|r| r.filename.as_str() == "hero.webp" && r.is_primary)
    );
    let sidecar_on_disk = Sidecar::read(&hero_detail.sidecar_path).expect("read hero.tl.json");
    match sidecar_on_disk {
        Sidecar::Asset(asset) => {
            assert!(
                asset
                    .renditions
                    .iter()
                    .any(|r| r.filename.as_str() == "hero.webp" && r.is_primary)
            );
        }
        _ => panic!("expected Asset sidecar"),
    }

    // Set state, tags, notes (add + edit), and all 7 typed custom field values on hero.
    state.apply_command(
        StudioCommand::InspectorBatchSetState(Some("testing".into())),
        &mut bridge,
    );
    state.apply_command(
        StudioCommand::InspectorBatchAddTag {
            namespace: TagNamespace::Collection,
            name: "q4-rust".into(),
        },
        &mut bridge,
    );
    state.apply_command(
        StudioCommand::InspectorBatchAddTag {
            namespace: TagNamespace::User,
            name: "closeup".into(),
        },
        &mut bridge,
    );
    state.apply_command(
        StudioCommand::InspectorAddNote {
            asset_id: id_hero,
            author: "user".into(),
            body: "Initial creator note".into(),
        },
        &mut bridge,
    );
    let note_id = bridge
        .db()
        .get_asset_detail(id_hero, true, false)
        .expect("detail")
        .agent_notes
        .expect("notes")[0]
        .id;
    state.apply_command(
        StudioCommand::InspectorEditNote {
            asset_id: id_hero,
            note_id,
            new_body: "Updated creator note".into(),
        },
        &mut bridge,
    );
    let notes_after = bridge
        .db()
        .get_asset_detail(id_hero, true, false)
        .expect("detail")
        .agent_notes
        .expect("notes");
    assert_eq!(notes_after[0].body, "Updated creator note");

    for (key, val) in [
        ("hook_text", "Why Rust Wins"),
        ("brief", "Line 1\nLine 2"),
        ("ctr_percent", "7.5"),
        ("approved", "true"),
        ("platform", "youtube"),
        ("publish_date", "2026-11-30"),
        ("video_url", "https://youtube.com/watch?v=test"),
    ] {
        state.apply_command(
            StudioCommand::InspectorBatchSetCustomField {
                key: key.into(),
                raw_value: val.into(),
            },
            &mut bridge,
        );
    }
    let hero_after = bridge
        .db()
        .get_asset_detail(id_hero, true, false)
        .expect("hero after");
    assert_eq!(hero_after.state.as_deref(), Some("testing"));
    assert_eq!(
        hero_after.custom_fields.get("ctr_percent"),
        Some(&CustomFieldValue::Number(
            serde_json::Number::from_f64(7.5).expect("7.5")
        ))
    );
    assert_eq!(
        hero_after.custom_fields.get("approved"),
        Some(&CustomFieldValue::Boolean(true))
    );

    // 3. Stack reorder, variant label edit, and clickable remix lineage.
    state.apply_command(StudioCommand::SelectSingleAsset(id_b), &mut bridge);
    assert_eq!(
        state.inspector_snapshot.parent_lineage,
        Some((id_a, "var_a".to_owned())),
        "var_b must show Derived from var_a"
    );
    state.apply_command(
        StudioCommand::InspectorSetVariantLabel {
            asset_id: id_b,
            label: "B - Bold Title".into(),
        },
        &mut bridge,
    );
    state.apply_command(
        StudioCommand::InspectorReorderStackMember {
            asset_id: id_b,
            delta: -1,
        },
        &mut bridge,
    );
    let stack_after = bridge
        .db()
        .get_asset_detail(id_b, false, true)
        .expect("detail")
        .stack
        .expect("stack");
    assert_eq!(stack_after.members[0].asset_id, id_b);
    assert_eq!(
        stack_after.members[0].variant_label.as_deref(),
        Some("B - Bold Title")
    );

    // Jump to parent lineage (var_a) -> must list var_b in derived_lineage.
    state.apply_command(StudioCommand::SelectSingleAsset(id_a), &mut bridge);
    assert_eq!(
        state.inspector_snapshot.derived_lineage,
        vec![(id_b, "var_b".to_owned())]
    );

    // 4. Multi-select Mixed detection + atomic batch apply.
    state.apply_command(
        StudioCommand::InspectorBatchSetState(Some("wip".into())),
        &mut bridge,
    );
    // Select both hero (state=testing) and var_a (state=wip) -> Inspector must show Mixed!
    state.apply_command(StudioCommand::SelectSingleAsset(id_hero), &mut bridge);
    state.apply_command(StudioCommand::ToggleSelectAsset(id_a), &mut bridge);
    assert_eq!(state.inspector_snapshot.state, InspectorFieldState::Mixed);
    assert_eq!(
        state
            .inspector_snapshot
            .custom_field_values
            .get("ctr_percent"),
        Some(&InspectorFieldState::Mixed)
    );

    // Render headless frame to verify Mixed UI paints cleanly with zero panics.
    let ctx = Context::default();
    let mut output = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0))),
            ..Default::default()
        },
        |ui| {
            StudioShell::show(ui, &mut state, &mut bridge);
        },
    );
    output.textures_delta.clear();
    let mut texts = Vec::new();
    for s in &output.shapes {
        push_shape_text(&s.shape, &mut texts);
    }
    assert!(
        texts
            .iter()
            .any(|t| t.contains("Batch editing 2 selected assets"))
    );
    assert!(texts.iter().any(|t| t.contains("Mixed")));

    // Batch-apply state = published across both selected assets.
    state.apply_command(
        StudioCommand::InspectorBatchSetState(Some("published".into())),
        &mut bridge,
    );
    assert_eq!(
        state.inspector_snapshot.state,
        InspectorFieldState::Uniform("published".to_owned())
    );
    assert_eq!(
        bridge
            .db()
            .get_asset_detail(id_hero, false, false)
            .expect("hero")
            .state
            .as_deref(),
        Some("published")
    );
    assert_eq!(
        bridge
            .db()
            .get_asset_detail(id_a, false, false)
            .expect("var_a")
            .state
            .as_deref(),
        Some("published")
    );

    // 5. KNOWN-BAD CONTROL 1 (Exit Gate 1 — invalid custom-field input):
    //    Enter "not-a-number" into `ctr_percent` (Number) -> non-blocking error banner,
    //    SQLite & sidecar unchanged, zero panics.
    state.apply_command(StudioCommand::SelectSingleAsset(id_hero), &mut bridge);
    state.apply_command(
        StudioCommand::InspectorBatchSetCustomField {
            key: "ctr_percent".into(),
            raw_value: "not-a-number".into(),
        },
        &mut bridge,
    );
    assert!(
        state
            .error_banner
            .as_deref()
            .is_some_and(|m| m.contains("valid number")),
        "invalid number must surface non-blocking error banner"
    );
    assert_eq!(
        bridge
            .db()
            .get_asset_detail(id_hero, false, false)
            .expect("hero")
            .custom_fields
            .get("ctr_percent"),
        Some(&CustomFieldValue::Number(
            serde_json::Number::from_f64(7.5).expect("7.5")
        )),
        "SQLite must remain unchanged after invalid input"
    );
    state.apply_command(StudioCommand::DismissErrorBanner, &mut bridge);

    // 6. KNOWN-BAD CONTROL 2 (Exit Gate 1 — read-only sidecar parent directory write failure):
    //    Make `root_dir` read-only (`0555`), attempt a state edit, confirm non-blocking error
    //    banner, SQLite SAVEPOINT rollback (stays "published"), and uncorrupted DB.
    //    (Unix-only: Windows ACL read-only semantics differ and are covered by packaging smoke.)
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mut perms = fs::metadata(&root_dir).expect("meta").permissions();
        perms.set_mode(0o555);
        fs::set_permissions(&root_dir, perms).expect("chmod 0555");

        state.apply_command(
            StudioCommand::InspectorBatchSetState(Some("archived".into())),
            &mut bridge,
        );

        // Restore permissions immediately before assertions so TempDir cleans up.
        let mut restore = fs::metadata(&root_dir).expect("meta").permissions();
        restore.set_mode(0o755);
        fs::set_permissions(&root_dir, restore).expect("chmod 0755");

        assert!(
            state.error_banner.is_some(),
            "read-only sidecar directory must surface non-blocking error banner"
        );
        assert_eq!(
            bridge
                .db()
                .get_asset_detail(id_hero, false, false)
                .expect("hero")
                .state
                .as_deref(),
            Some("published"),
            "SQLite SAVEPOINT must roll back so DB stays consistent with disk"
        );
    }
    assert!(
        verify_database(&bridge.paths().database)
            .expect("verify DB")
            .ok
    );
}
