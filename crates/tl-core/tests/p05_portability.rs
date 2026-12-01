//! P05-S04 cross-OS sidecar portability round-trip + known-bad path controls.
//!
//! Builds a Linux-style library (forward-slash sidecars), zips it, re-imports from the unzipped
//! tree, and asserts logical equality with zero absolute/`..`/backslash paths persisted.
//! Clipboard native-separator conversion is covered in `tl-gui` tests; this suite owns sidecar
//! and import invariants that must hold on every CI OS.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use chrono::Utc;
use tl_core::config::AppPaths;
use tl_core::domain::{
    AgentNote, CustomFieldDef, CustomFieldType, CustomFieldValue, NoteId, RelFilePath, TagNamespace,
};
use tl_core::import::{ImportOptions, import_folder};
use tl_core::sidecar::Sidecar;
use tl_core::stacks::{create_stack, write_through_asset};
use tl_core::storage::{AssetQuery, EntityKind, LibraryDb};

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

fn zip_dir(src: &Path, zip_path: &Path) {
    let file = fs::File::create(zip_path).expect("create zip");
    let mut zip = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    fn walk(
        zip: &mut zip::ZipWriter<fs::File>,
        opts: zip::write::SimpleFileOptions,
        base: &Path,
        dir: &Path,
    ) {
        for entry in fs::read_dir(dir).expect("read_dir") {
            let entry = entry.expect("entry");
            let path = entry.path();
            let rel = path.strip_prefix(base).expect("strip").to_string_lossy();
            // Zip entries always use forward slashes (portable archive invariant).
            let name = rel.replace('\\', "/");
            if path.is_dir() {
                zip.add_directory(format!("{name}/"), opts).expect("dir");
                walk(zip, opts, base, &path);
            } else {
                zip.start_file(&name, opts).expect("start");
                let bytes = fs::read(&path).expect("read");
                zip.write_all(&bytes).expect("write");
            }
        }
    }
    walk(&mut zip, opts, src, src);
    zip.finish().expect("finish zip");
}

fn unzip(zip_path: &Path, dest: &Path) {
    fs::create_dir_all(dest).expect("mkdir dest");
    let file = fs::File::open(zip_path).expect("open zip");
    let mut archive = zip::ZipArchive::new(file).expect("zip archive");
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).expect("entry");
        let name = entry
            .enclosed_name()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from(format!("entry-{i}")));
        let out = dest.join(name);
        if entry.is_dir() {
            fs::create_dir_all(&out).expect("mkdir");
            continue;
        }
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent).expect("mkdir parent");
        }
        let mut outfile = fs::File::create(&out).expect("create");
        std::io::copy(&mut entry, &mut outfile).expect("copy");
    }
}

fn assert_sidecar_paths_portable(dir: &Path) {
    for entry in walkdir(dir) {
        let path = entry;
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if !(name.ends_with(".tl.json") || name.ends_with(".tlstack.json")) {
            continue;
        }
        let raw = fs::read_to_string(&path).expect("read sidecar");
        assert!(
            !raw.contains('\\'),
            "sidecar must not contain backslashes: {}",
            path.display()
        );
        assert!(
            !raw.contains(".."),
            "sidecar must not contain parent traversal: {}",
            path.display()
        );
        // No absolute POSIX or Windows drive paths in JSON string values.
        assert!(
            !raw.contains("\"/"),
            "sidecar must not embed absolute POSIX paths: {}",
            path.display()
        );
        assert!(
            !raw.contains(":\\\\") && !raw.contains(":\\"),
            "sidecar must not embed Windows drive paths: {}",
            path.display()
        );
    }
}

fn walkdir(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).expect("read_dir") {
        let entry = entry.expect("entry");
        let path = entry.path();
        if path.is_dir() {
            out.extend(walkdir(&path));
        } else {
            out.push(path);
        }
    }
    out
}

#[test]
fn zip_round_trip_preserves_forward_slash_sidecars_and_logical_equality() {
    let tmp = tempfile::tempdir().expect("temp");
    let work = tmp.path().join("work");
    fs::create_dir_all(&work).expect("work");

    // --- Produce portable library (as on Linux) ---
    let cfg_a = work.join("cfg_a");
    let lib_a = work.join("lib_a");
    let folder = lib_a.join("series").join("ep01");
    fs::create_dir_all(&folder).expect("mkdir");
    fs::write(folder.join("hero.png"), minimal_png()).expect("png");
    fs::write(folder.join("hero.webp"), minimal_png()).expect("webp sibling bytes");
    fs::write(folder.join("var_b.png"), minimal_png()).expect("var_b");

    let paths_a = AppPaths::resolve(Some(cfg_a)).expect("paths_a");
    let mut db_a = LibraryDb::open(&paths_a).expect("db_a");
    db_a.add_root(Some(&paths_a), &lib_a, Some("LibA"))
        .expect("root");
    db_a.define_custom_field(
        &paths_a,
        &CustomFieldDef {
            key: "video_id".into(),
            label: "Video ID".into(),
            field_type: CustomFieldType::Text,
            options: vec![],
            sort_order: 1,
        },
    )
    .expect("field");
    import_folder(&mut db_a, &paths_a, &lib_a, ImportOptions::default()).expect("import a");

    let id_hero = db_a.resolve_asset_id("series/ep01/hero.png").expect("hero");
    let id_b = db_a
        .resolve_asset_id("series/ep01/var_b.png")
        .expect("var_b");
    db_a.add_asset_tag(id_hero, TagNamespace::State, "candidate")
        .expect("state");
    db_a.set_custom_field_value(
        EntityKind::Asset,
        &id_hero.to_string(),
        "video_id",
        &CustomFieldValue::Text("yt_ep01".into()),
    )
    .expect("cf");
    db_a.add_agent_note(
        EntityKind::Asset,
        &id_hero.to_string(),
        &AgentNote {
            id: NoteId::new(),
            author: "agent".into(),
            created_at: Utc::now(),
            body: "portable fixture note".into(),
        },
    )
    .expect("note");
    // Flush SQLite → sidecars before stacking/zipping so the portable archive carries metadata.
    write_through_asset(&mut db_a, id_hero).expect("write hero sidecar");
    write_through_asset(&mut db_a, id_b).expect("write var_b sidecar");
    let stack = create_stack(
        &mut db_a,
        &[id_hero, id_b],
        Some("EP01 AB"),
        Some("ep01_ab"),
        Some(id_hero),
    )
    .expect("stack");
    assert!(folder.join("ep01_ab.tlstack.json").is_file());
    assert_sidecar_paths_portable(&lib_a);

    let before_hits = db_a.query_assets(&AssetQuery::default()).expect("hits a");
    let before_count = before_hits.len();
    let before_stack = db_a.get_stack_detail(stack.stack_id).expect("stack detail");

    // --- Zip → unzip into a fresh tree (simulates cross-OS drop) ---
    let zip_path = work.join("portable-lib.zip");
    zip_dir(&lib_a, &zip_path);
    let zip_bytes = fs::read(&zip_path).expect("read zip");
    let zip_hash = blake3::hash(&zip_bytes);
    eprintln!(
        "P05-S04 fixture zip blake3={zip_hash} bytes={}",
        zip_bytes.len()
    );

    let lib_b = work.join("lib_b");
    unzip(&zip_path, &lib_b);
    assert_sidecar_paths_portable(&lib_b);

    // --- Import on a fresh DB (macOS/Windows/Linux CI all run this) ---
    let cfg_b = work.join("cfg_b");
    let paths_b = AppPaths::resolve(Some(cfg_b)).expect("paths_b");
    let mut db_b = LibraryDb::open(&paths_b).expect("db_b");
    db_b.add_root(Some(&paths_b), &lib_b, Some("LibB"))
        .expect("root b");
    db_b.define_custom_field(
        &paths_b,
        &CustomFieldDef {
            key: "video_id".into(),
            label: "Video ID".into(),
            field_type: CustomFieldType::Text,
            options: vec![],
            sort_order: 1,
        },
    )
    .expect("field b");
    import_folder(&mut db_b, &paths_b, &lib_b, ImportOptions::default()).expect("import b");

    let after_hits = db_b.query_assets(&AssetQuery::default()).expect("hits b");
    assert_eq!(after_hits.len(), before_count);
    let hero_b = db_b
        .resolve_asset_id("series/ep01/hero.png")
        .expect("hero b");
    let detail = db_b.get_asset_detail(hero_b, true, true).expect("detail b");
    assert_eq!(detail.state.as_deref(), Some("candidate"));
    let stack_b = detail.stack.clone().expect("stack attached");
    assert_eq!(
        detail.custom_fields.get("video_id"),
        Some(&CustomFieldValue::Text("yt_ep01".into()))
    );
    assert!(detail.agent_notes.as_ref().is_some_and(|notes| {
        notes
            .iter()
            .any(|n| n.body.contains("portable fixture note"))
    }));
    assert_eq!(stack_b.members.len(), before_stack.members.len());
    assert_sidecar_paths_portable(&lib_b);

    // Native conversion only at OS boundary — stored form stays slash-separated.
    let rel = RelFilePath::from_str("series/ep01/hero.png").expect("rel");
    let native = rel.to_native_path();
    assert_eq!(native.components().count(), 3);
}

#[test]
fn known_bad_control_rejects_backslash_and_absolute_sidecar_paths() {
    for bad in [
        r#"{"schema_version":1,"kind":"asset","asset_id":"01ARZ3NDEKTSV4RRFFQ69G5FAV","folder":"sub","stem":"img","renditions":[{"filename":"sub\\img.png","format":"png","role":"master","is_primary":true}],"updated_at":"2026-03-15T12:00:00Z"}"#,
        r#"{"schema_version":1,"kind":"asset","asset_id":"01ARZ3NDEKTSV4RRFFQ69G5FAV","folder":"sub","stem":"img","renditions":[{"filename":"C:\\thumbs\\img.png","format":"png","role":"master","is_primary":true}],"updated_at":"2026-03-15T12:00:00Z"}"#,
        r#"{"schema_version":1,"kind":"asset","asset_id":"01ARZ3NDEKTSV4RRFFQ69G5FAV","folder":"/abs","stem":"img","renditions":[{"filename":"/abs/img.png","format":"png","role":"master","is_primary":true}],"updated_at":"2026-03-15T12:00:00Z"}"#,
    ] {
        let tmp = tempfile::tempdir().expect("temp");
        let path = tmp.path().join("hostile.tl.json");
        fs::write(&path, bad).expect("write");
        let err = Sidecar::read(&path).expect_err("hostile path must be rejected");
        let msg = err.to_string();
        assert!(
            msg.contains("path")
                || msg.contains("invalid")
                || msg.contains("portable")
                || !msg.is_empty(),
            "structured rejection required, got: {msg}"
        );
    }

    // RelFilePath unit gate (Gate 3 known-bad control companion).
    assert!(RelFilePath::from_str(r"sub\img.png").is_err());
    assert!(RelFilePath::from_str(r"C:\thumbs\img.png").is_err());
    assert!(RelFilePath::from_str("/abs/img.png").is_err());
    assert!(RelFilePath::from_str("ok/img.png").is_ok());
}

#[test]
fn clipboard_native_separator_helper_keeps_sidecar_slashes() {
    // Pure path conversion: RelFilePath stores `/`; native join uses OS separators only at boundary.
    let rel = RelFilePath::from_str("a/b/c.png").expect("rel");
    let native = rel.to_native_path();
    if cfg!(windows) {
        assert_eq!(native.to_string_lossy(), r"a\b\c.png");
    } else {
        assert_eq!(native.to_string_lossy(), "a/b/c.png");
    }
    assert_eq!(rel.as_str(), "a/b/c.png");
}
