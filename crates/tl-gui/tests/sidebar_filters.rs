use std::fs;
use std::path::PathBuf;

use craft_keymap::Platform;
use egui::{Context, Pos2, RawInput, Rect, Shape, vec2};
use tempfile::TempDir;
use tl_core::domain::{AgentNote, TagNamespace};
use tl_core::import::{ImportOptions, import_folder};
use tl_core::stacks::{create_stack, write_through_asset};
use tl_core::storage::{EntityKind, TagMatchMode};
use tl_gui::{EngineBridge, StudioCommand, StudioShell, StudioState, filter_folder_tree};

/// Minimal valid 1x1 PNG bytes for fast deterministic fixture generation.
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00,
    0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E,
    0x44, 0xAE, 0x42, 0x60, 0x82,
];

fn write_png(path: &std::path::Path, pad_bytes: usize) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    let mut bytes = TINY_PNG.to_vec();
    if pad_bytes > 0 {
        bytes.resize(bytes.len() + pad_bytes, 0);
    }
    fs::write(path, bytes).expect("write fixture image");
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
fn folder_tree_live_filter_taxonomy_and_quick_filters_work_end_to_end() {
    let tmp = TempDir::new().expect("temp dir");
    let cfg_dir = tmp.path().join("cfg");
    let root_yt = tmp.path().join("YouTube");
    let root_archive = tmp.path().join("Archive");

    // Root 1: YouTube/ (direct: root_hero.png) -> 2026-Q4/Ep42/ (ep42_a.png, ep42_b.png >2MB)
    //         -> Shorts/ (short_1.png)
    write_png(&root_yt.join("root_hero.png"), 0);
    write_png(&root_yt.join("2026-Q4/Ep42/ep42_a.png"), 0);
    write_png(&root_yt.join("2026-Q4/Ep42/ep42_b.png"), 2_200_000);
    write_png(&root_yt.join("Shorts/short_1.png"), 0);

    // Root 2: Archive/old_thumb.png
    write_png(&root_archive.join("old_thumb.png"), 0);

    let mut bridge = EngineBridge::open(Some(cfg_dir)).expect("open bridge");
    let yt_root = bridge
        .db()
        .add_root(Some(bridge.paths()), &root_yt, Some("YouTube"))
        .expect("add YouTube root");
    let _arch_root = bridge
        .db()
        .add_root(Some(bridge.paths()), &root_archive, Some("Archive"))
        .expect("add Archive root");

    let paths = bridge.paths().clone();
    for dir in [&root_yt, &root_archive] {
        import_folder(
            bridge.db_mut(),
            &paths,
            dir,
            ImportOptions {
                parse_xmp: false,
                dry_run: false,
            },
        )
        .expect("import root");
    }

    let id_root_hero = bridge
        .db()
        .resolve_asset_id("root_hero")
        .expect("root_hero");
    let id_ep42_a = bridge.db().resolve_asset_id("ep42_a").expect("ep42_a");
    let id_ep42_b = bridge.db().resolve_asset_id("ep42_b").expect("ep42_b");
    let id_short = bridge.db().resolve_asset_id("short_1").expect("short_1");
    let id_old = bridge
        .db()
        .resolve_asset_id("old_thumb")
        .expect("old_thumb");

    // Stack ep42_a + ep42_b first, then assign states, collections, user tags, and agent note.
    create_stack(
        bridge.db_mut(),
        &[id_ep42_a, id_ep42_b],
        Some("EP42 Split Test"),
        None,
        None,
    )
    .expect("create stack");

    bridge
        .db()
        .add_asset_tag(id_root_hero, TagNamespace::State, "inbox")
        .expect("tag");
    bridge
        .db()
        .add_asset_tag(id_ep42_a, TagNamespace::State, "testing")
        .expect("tag");
    bridge
        .db()
        .add_asset_tag(id_ep42_a, TagNamespace::Collection, "rust-series")
        .expect("tag");
    bridge
        .db()
        .add_asset_tag(id_ep42_a, TagNamespace::User, "face")
        .expect("tag");
    bridge
        .db()
        .add_asset_tag(id_ep42_a, TagNamespace::User, "high-contrast")
        .expect("tag");
    bridge
        .db()
        .add_asset_tag(id_ep42_b, TagNamespace::State, "wip")
        .expect("tag");
    bridge
        .db()
        .add_asset_tag(id_ep42_b, TagNamespace::User, "face")
        .expect("tag");
    bridge
        .db()
        .add_asset_tag(id_short, TagNamespace::State, "published")
        .expect("tag");
    bridge
        .db()
        .add_asset_tag(id_short, TagNamespace::User, "vertical")
        .expect("tag");
    // id_old intentionally has NO state tag (unassigned).

    // Add agent note to ep42_a.
    bridge
        .db()
        .add_agent_note(
            EntityKind::Asset,
            &id_ep42_a.to_string(),
            &AgentNote::new("codex".into(), "Variant A contrast looks crisp.".into()),
        )
        .expect("add note");
    write_through_asset(bridge.db_mut(), id_ep42_a).expect("write through");

    let mut state = StudioState::from_bridge(&bridge, Platform::Linux, None);
    assert_eq!(state.total_assets, 5);
    assert_eq!(state.assets.len(), 5);
    assert_eq!(state.folder_tree.len(), 2);

    // 1. Live ancestor-preserving folder tree filter ("ep42" keeps YouTube -> 2026-Q4 -> Ep42).
    let filtered_tree = filter_folder_tree(&state.folder_tree, "ep42");
    assert_eq!(filtered_tree.len(), 1);
    assert_eq!(filtered_tree[0].name, "YouTube");
    assert_eq!(filtered_tree[0].children.len(), 1);
    assert_eq!(filtered_tree[0].children[0].name, "2026-Q4");
    assert_eq!(filtered_tree[0].children[0].children.len(), 1);
    assert_eq!(filtered_tree[0].children[0].children[0].name, "Ep42");

    // 2. Folder scoping + Include Subfolders toggle.
    state.apply_command(
        StudioCommand::SelectFolderScope {
            root_id: Some(yt_root.id),
            folder_rel: Some(String::new()),
        },
        &mut bridge,
    );
    assert_eq!(state.assets.len(), 4, "YouTube with subfolders = 4 assets");

    state.apply_command(StudioCommand::SetIncludeSubfolders(false), &mut bridge);
    assert_eq!(
        state.assets.len(),
        1,
        "YouTube root direct children only = 1 asset (root_hero)"
    );
    assert_eq!(state.assets[0].asset_id, id_root_hero);

    state.apply_command(StudioCommand::SetIncludeSubfolders(true), &mut bridge);
    state.apply_command(StudioCommand::ClearAllFilters, &mut bridge);
    assert_eq!(state.assets.len(), 5);

    // 3. Taxonomy AND / OR / Negation.
    state.apply_command(
        StudioCommand::ToggleIncludeTag {
            namespace: TagNamespace::User,
            name: "face".into(),
        },
        &mut bridge,
    );
    state.apply_command(
        StudioCommand::ToggleIncludeTag {
            namespace: TagNamespace::User,
            name: "high-contrast".into(),
        },
        &mut bridge,
    );
    assert_eq!(state.assets.len(), 1, "AND(face, high-contrast) = ep42_a");
    assert_eq!(state.assets[0].asset_id, id_ep42_a);

    state.apply_command(
        StudioCommand::SetTagMatchMode(TagMatchMode::Any),
        &mut bridge,
    );
    assert_eq!(
        state.assets.len(),
        2,
        "OR(face, high-contrast) = ep42_a + ep42_b"
    );

    // Exclude state:wip -> drops ep42_b, leaving only ep42_a.
    state.apply_command(
        StudioCommand::ToggleExcludeTag {
            namespace: TagNamespace::State,
            name: "wip".into(),
        },
        &mut bridge,
    );
    assert_eq!(state.assets.len(), 1);
    assert_eq!(state.assets[0].asset_id, id_ep42_a);
    state.apply_command(StudioCommand::ClearAllFilters, &mut bridge);

    // 4. All 4 quick filters.
    state.apply_command(StudioCommand::SetQuickStacksOnly(true), &mut bridge);
    assert_eq!(state.assets.len(), 2, "Stacks Only = ep42_a + ep42_b");
    state.apply_command(StudioCommand::SetQuickStacksOnly(false), &mut bridge);

    state.apply_command(StudioCommand::SetQuickHasAgentNotes(true), &mut bridge);
    assert_eq!(state.assets.len(), 1, "Has Agent Notes = ep42_a");
    assert_eq!(state.assets[0].asset_id, id_ep42_a);
    state.apply_command(StudioCommand::SetQuickHasAgentNotes(false), &mut bridge);

    state.apply_command(StudioCommand::SetQuickUnassignedOrInbox(true), &mut bridge);
    let unassigned_ids: Vec<_> = state.assets.iter().map(|a| a.asset_id).collect();
    assert_eq!(
        unassigned_ids.len(),
        2,
        "Unassigned / Inbox = root_hero (inbox) + old_thumb (unassigned)"
    );
    assert!(unassigned_ids.contains(&id_root_hero));
    assert!(unassigned_ids.contains(&id_old));
    state.apply_command(StudioCommand::SetQuickUnassignedOrInbox(false), &mut bridge);

    state.apply_command(StudioCommand::SetQuickOverMaxBytes(true), &mut bridge);
    assert_eq!(state.assets.len(), 1, "Over 2 MB = ep42_b");
    assert_eq!(state.assets[0].asset_id, id_ep42_b);
    state.apply_command(StudioCommand::ClearAllFilters, &mut bridge);

    // 5. Known-bad control: nonexistent folder filter renders clean empty state without panic,
    //    and clearing restores full library.
    state.apply_command(
        StudioCommand::SetFolderFilterText("does-not-exist-anywhere".into()),
        &mut bridge,
    );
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
    assert!(texts.iter().any(|t| t.contains("No matching folders.")));
    assert!(texts.iter().any(|t| t.contains("States")));
    assert!(texts.iter().any(|t| t.contains("Collections")));
    assert!(texts.iter().any(|t| t.contains("User Tags")));

    state.apply_command(StudioCommand::ClearAllFilters, &mut bridge);
    assert_eq!(state.assets.len(), 5);

    // 6. Non-destructive RemoveLibraryRoot: removes Archive from DB & config.json, keeps disk file.
    let old_file: PathBuf = root_archive.join("old_thumb.png");
    assert!(old_file.exists());
    state.apply_command(StudioCommand::RemoveLibraryRoot(root_archive), &mut bridge);
    assert!(
        old_file.exists(),
        "RemoveLibraryRoot must NEVER delete files on disk"
    );
    assert_eq!(state.roots.len(), 1);
    assert_eq!(state.total_assets, 4);
    assert_eq!(bridge.config().watch_roots.len(), 1);
}
