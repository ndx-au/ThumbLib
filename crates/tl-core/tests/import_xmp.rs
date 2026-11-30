use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use tl_core::config::{AppConfig, AppPaths};
use tl_core::domain::{CustomFieldValue, RenditionFormat, RenditionRole};
use tl_core::import::metadata::{MAX_XMP_BYTES, MetadataError, parse_xmp_bytes};
use tl_core::import::{ImportOptions, import_folder};
use tl_core::sidecar::Sidecar;
use tl_core::storage::{AssetQuery, LibraryDb};

fn fixture_path(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(rel)
}

fn hash_file(path: &Path) -> blake3::Hash {
    blake3::hash(&fs::read(path).expect("read file"))
}

/// Build a minimal valid PNG header with optional embedded `iTXt` XMP chunk.
fn make_png(width: u32, height: u32, embedded_xmp: Option<&[u8]>) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    push_png_chunk(&mut out, b"IHDR", &ihdr);
    if let Some(xmp) = embedded_xmp {
        let mut itxt = Vec::new();
        itxt.extend_from_slice(b"XML:com.adobe.xmp\0");
        itxt.extend_from_slice(&[0, 0]); // uncompressed
        itxt.push(0); // lang\0
        itxt.push(0); // translated\0
        itxt.extend_from_slice(xmp);
        push_png_chunk(&mut out, b"iTXt", &itxt);
    }
    push_png_chunk(&mut out, b"IEND", &[]);
    out
}

fn push_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    out.extend_from_slice(&0_u32.to_be_bytes()); // CRC placeholder
}

/// Build a minimal JPEG with SOF0 dimensions, APP1 Exif (ImageDescription + Rating), and APP13 IPTC.
fn make_jpeg_with_exif_iptc(width: u16, height: u16) -> Vec<u8> {
    let mut out = vec![0xFF, 0xD8]; // SOI

    // APP1 Exif (little-endian TIFF with 2 entries: 0x010E ImageDescription, 0x4746 Rating=4)
    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"II");
    tiff.extend_from_slice(&42_u16.to_le_bytes());
    tiff.extend_from_slice(&8_u32.to_le_bytes()); // IFD0 at offset 8
    tiff.extend_from_slice(&2_u16.to_le_bytes()); // 2 entries
    let desc = b"Embedded EXIF caption\0";
    let desc_offset: u32 = 8 + 2 + 2 * 12 + 4;
    // Entry 1: ImageDescription (0x010E, ASCII=2)
    tiff.extend_from_slice(&0x010E_u16.to_le_bytes());
    tiff.extend_from_slice(&2_u16.to_le_bytes());
    tiff.extend_from_slice(&(desc.len() as u32).to_le_bytes());
    tiff.extend_from_slice(&desc_offset.to_le_bytes());
    // Entry 2: Rating (0x4746, SHORT=3, count=1, value=4 inline)
    tiff.extend_from_slice(&0x4746_u16.to_le_bytes());
    tiff.extend_from_slice(&3_u16.to_le_bytes());
    tiff.extend_from_slice(&1_u32.to_le_bytes());
    tiff.extend_from_slice(&4_u16.to_le_bytes());
    tiff.extend_from_slice(&0_u16.to_le_bytes());
    // Next IFD = 0
    tiff.extend_from_slice(&0_u32.to_le_bytes());
    tiff.extend_from_slice(desc);

    let mut app1 = Vec::from(&b"Exif\0\0"[..]);
    app1.extend_from_slice(&tiff);
    push_jpeg_segment(&mut out, 0xE1, &app1);

    // APP13 Photoshop 3.0 + 8BIM 0x0404 IPTC (2:05 Title, 2:25 Keyword)
    let mut iptc = Vec::new();
    push_iptc_dataset(&mut iptc, 2, 5, b"IPTC Hero Title");
    push_iptc_dataset(&mut iptc, 2, 25, b"iptc-keyword");
    let mut app13 = Vec::from(&b"Photoshop 3.0\0"[..]);
    app13.extend_from_slice(b"8BIM");
    app13.extend_from_slice(&0x0404_u16.to_be_bytes());
    app13.extend_from_slice(&[0, 0]); // empty pascal name + pad
    app13.extend_from_slice(&(iptc.len() as u32).to_be_bytes());
    app13.extend_from_slice(&iptc);
    if iptc.len() % 2 == 1 {
        app13.push(0);
    }
    push_jpeg_segment(&mut out, 0xED, &app13);

    // SOF0 with height/width
    let mut sof0 = vec![8_u8];
    sof0.extend_from_slice(&height.to_be_bytes());
    sof0.extend_from_slice(&width.to_be_bytes());
    sof0.push(3);
    push_jpeg_segment(&mut out, 0xC0, &sof0);

    out.extend_from_slice(&[0xFF, 0xD9]); // EOI
    out
}

fn push_jpeg_segment(out: &mut Vec<u8>, marker: u8, payload: &[u8]) {
    out.push(0xFF);
    out.push(marker);
    out.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(payload);
}

fn push_iptc_dataset(out: &mut Vec<u8>, record: u8, dataset: u8, value: &[u8]) {
    out.push(0x1C);
    out.push(record);
    out.push(dataset);
    out.extend_from_slice(&(value.len() as u16).to_be_bytes());
    out.extend_from_slice(value);
}

#[test]
fn multi_format_stem_grouping_xmp_exif_iptc_and_blake3_invariance() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::resolve(Some(tmp.path().join("cfg"))).expect("paths");
    let root_dir = tmp.path().join("thumbs");
    let ep42 = root_dir.join("2026/ep42");
    fs::create_dir_all(&ep42).expect("mkdir ep42");

    // Configure a custom xmp_label_map override + custom collection prefix
    let mut cfg = AppConfig::load_or_create(&paths).expect("create config");
    cfg.import
        .xmp_label_map
        .insert("CustomGold".into(), "featured".into());
    cfg.import.xmp_collection_prefixes.push("Series|".into());
    cfg.save(&paths).expect("save config");

    // 1. Multi-format stem: ep42_hero.{pcraft, png, webp, avif, jxl} + Adobe Bridge .xmp
    fs::write(ep42.join("ep42_hero.pcraft"), b"PCRAFT-SOURCE-BYTES").expect("write pcraft");
    fs::write(ep42.join("ep42_hero.png"), make_png(1280, 720, None)).expect("write png");
    fs::write(ep42.join("ep42_hero.webp"), b"RIFF\x10\0\0\0WEBPdummy").expect("write webp");
    fs::write(ep42.join("ep42_hero.avif"), b"AVIF-EXPORT-BYTES").expect("write avif");
    fs::write(ep42.join("ep42_hero.jxl"), b"JXL-EXPORT-BYTES").expect("write jxl");
    fs::copy(
        fixture_path("xmp/adobe_bridge.xmp"),
        ep42.join("ep42_hero.xmp"),
    )
    .expect("copy adobe xmp");

    // 2. Darktable .xmp companion (<filename>.xmp)
    fs::write(ep42.join("dark_shot.png"), make_png(1920, 1080, None)).expect("write dark png");
    fs::copy(
        fixture_path("xmp/darktable.xmp"),
        ep42.join("dark_shot.png.xmp"),
    )
    .expect("copy darktable xmp");

    // 3. DigiKam .xmp companion
    fs::write(ep42.join("digi_shot.png"), make_png(1280, 720, None)).expect("write digi png");
    fs::copy(fixture_path("xmp/digikam.xmp"), ep42.join("digi_shot.xmp"))
        .expect("copy digikam xmp");

    // 4. Embedded EXIF + IPTC JPEG (no companion .xmp)
    fs::write(
        ep42.join("exif_photo.jpg"),
        make_jpeg_with_exif_iptc(1280, 720),
    )
    .expect("write exif jpg");

    // 5. Existing .tl.json sidecar with a companion .xmp -> must NOT clobber existing .tl.json
    fs::write(ep42.join("preexisting.png"), make_png(800, 600, None)).expect("write pre png");
    let pre_json = fs::read_to_string(fixture_path("ep42_hero.tl.json"))
        .expect("read fixture")
        .replace("ep42_hero", "preexisting");
    fs::write(ep42.join("preexisting.tl.json"), pre_json).expect("write preexisting sidecar");
    fs::copy(
        fixture_path("xmp/darktable.xmp"),
        ep42.join("preexisting.xmp"),
    )
    .expect("copy preexisting xmp");
    let pre_sidecar_hash = hash_file(&ep42.join("preexisting.tl.json"));

    // Snapshot BLAKE3 hashes of every original image and .xmp file before import
    let mut before_hashes = BTreeMap::new();
    for entry in fs::read_dir(&ep42).expect("read ep42") {
        let p = entry.expect("entry").path();
        before_hashes.insert(p.clone(), hash_file(&p));
    }

    let mut db = LibraryDb::open(&paths).expect("open db");
    db.add_root(Some(&paths), &root_dir, Some("Thumbs"))
        .expect("add root");

    // KNOWN-BAD CONTROL 3: dry_run immutability check
    let dir_count_before = fs::read_dir(&ep42).expect("read dir").count();
    let dry_report = import_folder(
        &mut db,
        &paths,
        &root_dir,
        ImportOptions {
            parse_xmp: true,
            dry_run: true,
        },
    )
    .expect("dry run import");
    assert!(dry_report.dry_run);
    assert_eq!(dry_report.assets_created, 4);
    assert_eq!(dry_report.existing_sidecars_ingested, 1);
    assert_eq!(
        fs::read_dir(&ep42).expect("read dir").count(),
        dir_count_before
    );
    assert_eq!(
        db.query_assets(&AssetQuery::default())
            .expect("query")
            .len(),
        0
    );

    // Real import with --parse-xmp
    let report = import_folder(
        &mut db,
        &paths,
        &root_dir,
        ImportOptions {
            parse_xmp: true,
            dry_run: false,
        },
    )
    .expect("real import");
    assert!(!report.dry_run);
    assert_eq!(report.assets_created, 4);
    assert_eq!(report.existing_sidecars_ingested, 1);
    assert!(
        report.warnings.is_empty(),
        "unexpected warnings: {:?}",
        report.warnings
    );

    // Verify every original image and .xmp file is 100% byte-identical (BLAKE3)
    for (path, expected_hash) in &before_hashes {
        assert_eq!(
            hash_file(path),
            *expected_hash,
            "original file was modified: {}",
            path.display()
        );
    }
    assert_eq!(
        hash_file(&ep42.join("preexisting.tl.json")),
        pre_sidecar_hash
    );

    // Inspect multi-format stem sidecar `ep42_hero.tl.json`
    let Sidecar::Asset(hero) =
        Sidecar::read(&ep42.join("ep42_hero.tl.json")).expect("read hero sidecar")
    else {
        panic!("expected asset sidecar");
    };
    assert_eq!(hero.renditions.len(), 5);
    let primary = hero
        .renditions
        .iter()
        .find(|r| r.is_primary)
        .expect("primary rendition");
    assert_eq!(primary.format, RenditionFormat::Png);
    assert_eq!(primary.width.map(|v| v.get()), Some(1280));
    assert_eq!(primary.height.map(|v| v.get()), Some(720));
    let pcraft = hero
        .renditions
        .iter()
        .find(|r| r.format == RenditionFormat::Pcraft)
        .expect("pcraft");
    assert_eq!(pcraft.role, RenditionRole::Source);
    assert_eq!(hero.title.as_deref(), Some("Rust Async Hero"));
    assert_eq!(hero.tags.state, vec!["candidate"]);
    assert_eq!(hero.tags.collection, vec!["rust-deep-dives"]);
    assert!(hero.tags.user.contains(&"rust".to_owned()));
    assert_eq!(
        hero.custom_fields.get("rating"),
        Some(&CustomFieldValue::Number(serde_json::Number::from(5)))
    );
    assert_eq!(hero.agent_notes.len(), 1);
    assert!(hero.agent_notes[0].body.contains("Adobe Bridge"));

    // Inspect Darktable mapping (Red -> wip, collection:studio-raw -> collection)
    let Sidecar::Asset(dark) =
        Sidecar::read(&ep42.join("dark_shot.tl.json")).expect("read dark sidecar")
    else {
        panic!("expected asset sidecar");
    };
    assert_eq!(dark.tags.state, vec!["wip"]);
    assert_eq!(dark.tags.collection, vec!["studio-raw"]);
    assert!(dark.tags.user.contains(&"portrait".to_owned()));

    // Inspect DigiKam mapping (Purple -> published, collection/youtube-2026 -> collection)
    let Sidecar::Asset(digi) =
        Sidecar::read(&ep42.join("digi_shot.tl.json")).expect("read digi sidecar")
    else {
        panic!("expected asset sidecar");
    };
    assert_eq!(digi.tags.state, vec!["published"]);
    assert_eq!(digi.tags.collection, vec!["youtube-2026"]);
    assert!(digi.tags.user.contains(&"face-closeup".to_owned()));

    // Inspect embedded EXIF + IPTC JPEG
    let Sidecar::Asset(exif_asset) =
        Sidecar::read(&ep42.join("exif_photo.tl.json")).expect("read exif sidecar")
    else {
        panic!("expected asset sidecar");
    };
    assert_eq!(exif_asset.title.as_deref(), Some("IPTC Hero Title"));
    assert!(exif_asset.tags.user.contains(&"iptc-keyword".to_owned()));
    assert_eq!(
        exif_asset.custom_fields.get("rating"),
        Some(&CustomFieldValue::Number(serde_json::Number::from(4)))
    );
    assert_eq!(exif_asset.agent_notes.len(), 1);
    assert_eq!(exif_asset.agent_notes[0].body, "Embedded EXIF caption");

    // Verify FTS5 indexed imported notes/titles
    let hits = db
        .query_assets(&AssetQuery {
            text: Some("Darktable".into()),
            ..AssetQuery::default()
        })
        .expect("fts query");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].stem, "dark_shot");
}

#[test]
fn known_bad_controls_hostile_xmp_and_corrupt_exif_never_panic_or_abort_siblings() {
    // Direct unit checks on hostile XML budgets
    let deep_xml = format!("{}{}{}", "<a>".repeat(512), "payload", "</a>".repeat(512));
    assert!(matches!(
        parse_xmp_bytes(deep_xml.as_bytes()),
        Err(MetadataError::XmlTooDeep)
    ));
    let oversized = vec![b' '; MAX_XMP_BYTES + 16];
    assert!(matches!(
        parse_xmp_bytes(&oversized),
        Err(MetadataError::XmpTooLarge)
    ));

    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::resolve(Some(tmp.path().join("cfg"))).expect("paths");
    let root_dir = tmp.path().join("hostile_lib");
    fs::create_dir_all(&root_dir).expect("mkdir");

    // 1. Billion-laughs DTD bomb alongside asset
    fs::write(root_dir.join("bomb.png"), make_png(640, 360, None)).expect("write bomb png");
    fs::copy(
        fixture_path("xmp/hostile_billion_laughs.xmp"),
        root_dir.join("bomb.xmp"),
    )
    .expect("copy bomb xmp");

    // 2. Deeply nested XML (512 levels)
    fs::write(root_dir.join("deep.png"), make_png(640, 360, None)).expect("write deep png");
    fs::write(root_dir.join("deep.xmp"), &deep_xml).expect("write deep xmp");

    // 3. Truncated XML
    fs::write(root_dir.join("trunc.png"), make_png(640, 360, None)).expect("write trunc png");
    fs::copy(
        fixture_path("xmp/hostile_truncated.xmp"),
        root_dir.join("trunc.xmp"),
    )
    .expect("copy trunc xmp");

    // 4. Corrupt EXIF JPEG (cyclic IFD offset pointing back to offset 8!)
    let mut cyclic_tiff = Vec::new();
    cyclic_tiff.extend_from_slice(b"II");
    cyclic_tiff.extend_from_slice(&42_u16.to_le_bytes());
    cyclic_tiff.extend_from_slice(&8_u32.to_le_bytes()); // IFD0 at 8
    cyclic_tiff.extend_from_slice(&0_u16.to_le_bytes()); // 0 entries
    cyclic_tiff.extend_from_slice(&8_u32.to_le_bytes()); // Next IFD = 8 (CYCLE!)
    let mut bad_jpg = vec![0xFF, 0xD8];
    let mut app1 = Vec::from(&b"Exif\0\0"[..]);
    app1.extend_from_slice(&cyclic_tiff);
    push_jpeg_segment(&mut bad_jpg, 0xE1, &app1);
    bad_jpg.extend_from_slice(&[0xFF, 0xD9]);
    fs::write(root_dir.join("cyclic_exif.jpg"), &bad_jpg).expect("write cyclic jpg");

    // 5. Corrupt TIFF with out-of-bounds tag length
    let mut oob_tiff = Vec::new();
    oob_tiff.extend_from_slice(b"II");
    oob_tiff.extend_from_slice(&42_u16.to_le_bytes());
    oob_tiff.extend_from_slice(&8_u32.to_le_bytes());
    oob_tiff.extend_from_slice(&1_u16.to_le_bytes());
    oob_tiff.extend_from_slice(&0x010E_u16.to_le_bytes());
    oob_tiff.extend_from_slice(&2_u16.to_le_bytes());
    oob_tiff.extend_from_slice(&999_999_u32.to_le_bytes()); // OOB length
    oob_tiff.extend_from_slice(&64_u32.to_le_bytes());
    oob_tiff.extend_from_slice(&0_u32.to_le_bytes());
    fs::write(root_dir.join("oob_exif.tif"), &oob_tiff).expect("write oob tif");

    // 6. Valid sibling that must still import cleanly
    fs::write(
        root_dir.join("valid_sibling.png"),
        make_png(1280, 720, None),
    )
    .expect("write valid");
    fs::copy(
        fixture_path("xmp/adobe_bridge.xmp"),
        root_dir.join("valid_sibling.xmp"),
    )
    .expect("copy valid xmp");

    let mut before_hashes = BTreeMap::new();
    for entry in fs::read_dir(&root_dir).expect("read dir") {
        let p = entry.expect("entry").path();
        before_hashes.insert(p.clone(), hash_file(&p));
    }

    let mut db = LibraryDb::open(&paths).expect("open db");
    db.add_root(Some(&paths), &root_dir, Some("Hostile"))
        .expect("add root");

    let report = import_folder(
        &mut db,
        &paths,
        &root_dir,
        ImportOptions {
            parse_xmp: true,
            dry_run: false,
        },
    )
    .expect("import must not fail on hostile files");

    // All 6 stems created sidecars, and all 5 hostile inputs emitted structured warnings
    assert_eq!(report.assets_created, 6);
    assert!(
        report.warnings.len() >= 5,
        "expected >= 5 hostile warnings, got {:?}",
        report.warnings
    );

    // Valid sibling imported cleanly with full metadata
    let Sidecar::Asset(valid) =
        Sidecar::read(&root_dir.join("valid_sibling.tl.json")).expect("read valid sibling")
    else {
        panic!("expected asset sidecar");
    };
    assert_eq!(valid.title.as_deref(), Some("Rust Async Hero"));
    assert_eq!(valid.tags.state, vec!["candidate"]);

    // Every original hostile & valid file remained 100% byte-identical
    for (path, expected_hash) in &before_hashes {
        assert_eq!(hash_file(path), *expected_hash);
    }
}
