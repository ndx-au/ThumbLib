use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use tempfile::TempDir;
use tl_core::config::AppPaths;
use tl_core::import::{ImportOptions, import_folder};
use tl_core::ops::{
    ConvertFormat, ConvertRequest, CropRequest, OpsError, OutputMode, ResampleFilter, ResizePreset,
    ResizeRequest, TrashPort, op_convert, op_crop, op_resize,
};
use tl_core::preview::decode_bounded_rgba;
use tl_core::storage::{AssetQuery, LibraryDb};

#[derive(Default)]
struct RecordingTrash {
    trashed: Mutex<Vec<PathBuf>>,
}

impl TrashPort for RecordingTrash {
    fn trash_file(&self, path: &Path) -> Result<(), String> {
        let mut guard = self.trashed.lock().map_err(|e| e.to_string())?;
        guard.push(path.to_path_buf());
        fs::remove_file(path).map_err(|e| e.to_string())
    }
}

fn make_high_entropy_4k_png(path: &Path) -> u64 {
    let mut img = RgbaImage::new(3840, 2160);
    // Low-frequency blocks + subtle grain so raw PNG is > 5 MB while JPEG/WebP compresses cleanly <= 2 MB.
    let mut state: u32 = 0xCAFE_BABE;
    for (x, y, px) in img.enumerate_pixels_mut() {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let noise = ((state >> 26) as i16) - 32;
        let base_r = ((x * 255) / 3840) as i16;
        let base_g = ((y * 255) / 2160) as i16;
        let base_b = (((x ^ y) % 256) / 2) as i16;
        let r = (base_r + noise / 2).clamp(0, 255) as u8;
        let g = (base_g + noise / 2).clamp(0, 255) as u8;
        let b = (base_b + noise / 2).clamp(0, 255) as u8;
        *px = Rgba([r, g, b, 255]);
    }
    let mut out = Vec::new();
    DynamicImage::ImageRgba8(img)
        .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .expect("encode 4k png");
    fs::write(path, &out).expect("write 4k png");
    out.len() as u64
}

fn make_small_png(path: &Path, w: u32, h: u32) {
    let mut img = RgbaImage::new(w, h);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = Rgba([(x % 256) as u8, (y % 256) as u8, 120, 255]);
    }
    let mut out = Vec::new();
    DynamicImage::ImageRgba8(img)
        .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .expect("encode png");
    fs::write(path, &out).expect("write png");
}

#[test]
fn resize_crop_convert_and_all_three_output_modes_work_end_to_end() {
    let tmp = TempDir::new().expect("tempdir");
    let cfg_dir = tmp.path().join("cfg");
    let root_dir = tmp.path().join("library");
    fs::create_dir_all(&root_dir).expect("mkdir root");

    let hero_path = root_dir.join("hero.png");
    make_small_png(&hero_path, 800, 600);

    let paths = AppPaths::resolve(Some(cfg_dir)).expect("paths");
    let mut db = LibraryDb::open(&paths).expect("open db");
    db.add_root(Some(&paths), &root_dir, Some("Main"))
        .expect("add root");
    import_folder(&mut db, &paths, &root_dir, ImportOptions::default()).expect("import");

    let rows = db.query_assets(&AssetQuery::default()).expect("query");
    assert_eq!(rows.len(), 1);
    let hero_id = rows[0].asset_id;
    let trash = RecordingTrash::default();

    // 1. Resize with preset (YouTube 1280x720) -> New Stack Variant with parent_asset_id lineage
    let res_preset = op_resize(
        &mut db,
        hero_id,
        &ResizeRequest {
            width: None,
            height: None,
            scale_percent: None,
            preset: Some(ResizePreset::Youtube720p),
            keep_aspect: true,
            filter: ResampleFilter::Lanczos3,
            output_mode: OutputMode::NewStackVariant,
        },
        &trash,
    )
    .expect("resize preset");
    assert_eq!((res_preset.width, res_preset.height), (1280, 720));
    assert_eq!(res_preset.parent_asset_id, Some(hero_id));
    assert!(res_preset.stack_id.is_some());
    assert!(res_preset.output_path.ends_with("hero_v2.png"));

    let variant_detail = db
        .get_asset_detail(res_preset.result_asset_id, false, true)
        .expect("variant detail");
    assert_eq!(variant_detail.parent_asset_id, Some(hero_id));
    assert!(variant_detail.stack_id.is_some());

    // 2. Resize with percentage scale (50%) & CatmullRom
    let res_scale = op_resize(
        &mut db,
        hero_id,
        &ResizeRequest {
            width: None,
            height: None,
            scale_percent: Some(50.0),
            preset: None,
            keep_aspect: true,
            filter: ResampleFilter::CatmullRom,
            output_mode: OutputMode::NewStackVariant,
        },
        &trash,
    )
    .expect("resize scale");
    assert_eq!((res_scale.width, res_scale.height), (400, 300));
    assert_eq!(res_scale.stack_id, res_preset.stack_id);

    // 3. Crop valid region (100, 50, 320, 180)
    let res_crop = op_crop(
        &mut db,
        hero_id,
        &CropRequest {
            x: 100,
            y: 50,
            width: 320,
            height: 180,
            output_mode: OutputMode::NewStackVariant,
        },
        &trash,
    )
    .expect("crop");
    assert_eq!((res_crop.width, res_crop.height), (320, 180));
    let decoded_crop = decode_bounded_rgba(&res_crop.output_path, None).expect("decode crop");
    assert_eq!((decoded_crop.width, decoded_crop.height), (320, 180));

    // 4. Convert to WebP & JXL as Sibling Rendition (attaches to existing hero asset)
    let res_webp = op_convert(
        &mut db,
        hero_id,
        &ConvertRequest {
            format: ConvertFormat::Webp,
            quality: 82,
            strip_metadata: true,
            max_kb: None,
            output_mode: OutputMode::SiblingRendition,
        },
        &trash,
    )
    .expect("convert webp sibling");
    assert_eq!(res_webp.result_asset_id, hero_id);
    assert!(res_webp.output_path.ends_with("hero.webp"));

    let res_jxl = op_convert(
        &mut db,
        hero_id,
        &ConvertRequest {
            format: ConvertFormat::Jxl,
            quality: 90,
            strip_metadata: true,
            max_kb: None,
            output_mode: OutputMode::SiblingRendition,
        },
        &trash,
    )
    .expect("convert jxl sibling");
    assert!(res_jxl.output_path.ends_with("hero.jxl"));

    let hero_after_siblings = db.get_asset_detail(hero_id, false, false).expect("hero");
    assert!(
        hero_after_siblings
            .renditions
            .iter()
            .any(|r| r.filename.as_str() == "hero.webp")
    );
    assert!(
        hero_after_siblings
            .renditions
            .iter()
            .any(|r| r.filename.as_str() == "hero.jxl")
    );

    // 5. Overwrite mode with OS Trash safeguard updates BLAKE3/dimensions/bytes atomically
    let old_hash = hero_after_siblings
        .renditions
        .iter()
        .find(|r| r.filename.as_str() == "hero.png")
        .expect("png rendition")
        .blake3;
    let res_overwrite = op_resize(
        &mut db,
        hero_id,
        &ResizeRequest {
            width: Some(640),
            height: None,
            scale_percent: None,
            preset: None,
            keep_aspect: true,
            filter: ResampleFilter::Lanczos3,
            output_mode: OutputMode::Overwrite { use_trash: true },
        },
        &trash,
    )
    .expect("overwrite resize");
    assert!(res_overwrite.trashed_original);
    assert_eq!((res_overwrite.width, res_overwrite.height), (640, 480));
    assert_ne!(res_overwrite.blake3, old_hash.as_hex());
    assert_eq!(trash.trashed.lock().expect("lock").len(), 1);
}

fn disk_tempdir() -> TempDir {
    if Path::new("/var/tmp").is_dir() {
        tempfile::Builder::new()
            .prefix("tl-image-ops-")
            .tempdir_in("/var/tmp")
            .expect("disk tempdir in /var/tmp")
    } else {
        TempDir::new().expect("tempdir")
    }
}

#[test]
fn youtube_2mb_solver_and_known_bad_controls() {
    let tmp = disk_tempdir();
    let cfg_dir = tmp.path().join("cfg");
    let root_dir = tmp.path().join("library");
    fs::create_dir_all(&root_dir).expect("mkdir root");

    let src_4k = root_dir.join("thumb_4k.png");
    let raw_bytes = make_high_entropy_4k_png(&src_4k);
    assert!(
        raw_bytes > 5_000_000,
        "4K fixture must be > 5 MB, got {raw_bytes} bytes"
    );

    let paths = AppPaths::resolve(Some(cfg_dir)).expect("paths");
    let mut db = LibraryDb::open(&paths).expect("open db");
    db.add_root(Some(&paths), &root_dir, Some("YT"))
        .expect("add root");
    import_folder(&mut db, &paths, &root_dir, ImportOptions::default()).expect("import");
    let asset_id = db.query_assets(&AssetQuery::default()).expect("query")[0].asset_id;
    let trash = RecordingTrash::default();

    // Positive Gate 2: > 5 MB 4K PNG -> <= 2,000 KB WebP via YouTube auto-solver
    let yt_webp = op_convert(
        &mut db,
        asset_id,
        &ConvertRequest {
            format: ConvertFormat::Webp,
            quality: 90,
            strip_metadata: true,
            max_kb: Some(2000),
            output_mode: OutputMode::SiblingRendition,
        },
        &trash,
    )
    .expect("youtube 2mb webp solver");
    assert!(
        yt_webp.output_bytes <= 2_000_000,
        "output {} bytes must be <= 2,000,000 bytes",
        yt_webp.output_bytes
    );
    assert!(yt_webp.quality_used.is_some());
    assert!(decode_bounded_rgba(&yt_webp.output_path, None).is_ok());

    // Positive Gate 2: > 5 MB 4K PNG -> <= 2,000 KB JPEG via YouTube auto-solver
    let yt_jpg = op_convert(
        &mut db,
        asset_id,
        &ConvertRequest {
            format: ConvertFormat::Jpg,
            quality: 90,
            strip_metadata: true,
            max_kb: Some(2000),
            output_mode: OutputMode::SiblingRendition,
        },
        &trash,
    )
    .expect("youtube 2mb jpg solver");
    assert!(yt_jpg.output_bytes <= 2_000_000);

    // Known-bad control 1: impossible --max-kb 1 on 4K image leaves ZERO partial files on disk
    let before_entries: Vec<PathBuf> = fs::read_dir(&root_dir)
        .expect("readdir")
        .flatten()
        .map(|e| e.path())
        .collect();
    let impossible = op_convert(
        &mut db,
        asset_id,
        &ConvertRequest {
            format: ConvertFormat::Jpg,
            quality: 85,
            strip_metadata: true,
            max_kb: Some(1),
            output_mode: OutputMode::NewStackVariant,
        },
        &trash,
    )
    .expect_err("impossible 1 KB target must fail");
    assert!(matches!(impossible, OpsError::ImpossibleSizeTarget { .. }));
    let after_entries: Vec<PathBuf> = fs::read_dir(&root_dir)
        .expect("readdir")
        .flatten()
        .map(|e| e.path())
        .collect();
    assert_eq!(
        before_entries, after_entries,
        "impossible size target must leave zero partial or temp files on disk"
    );

    // Known-bad control 2: out-of-bounds crop & zero-area crop leave DB and disk untouched
    let oob = op_crop(
        &mut db,
        asset_id,
        &CropRequest {
            x: 99_999,
            y: 0,
            width: 100,
            height: 100,
            output_mode: OutputMode::NewStackVariant,
        },
        &trash,
    )
    .expect_err("out of bounds crop must fail");
    assert!(matches!(oob, OpsError::CropOutOfBounds { .. }));

    let zero = op_crop(
        &mut db,
        asset_id,
        &CropRequest {
            x: 0,
            y: 0,
            width: 0,
            height: 100,
            output_mode: OutputMode::NewStackVariant,
        },
        &trash,
    )
    .expect_err("zero-area crop must fail");
    assert!(matches!(zero, OpsError::InvalidArguments(_)));

    let after_bad_crops: Vec<PathBuf> = fs::read_dir(&root_dir)
        .expect("readdir")
        .flatten()
        .map(|e| e.path())
        .collect();
    assert_eq!(before_entries, after_bad_crops);
    assert_eq!(
        db.query_assets(&AssetQuery::default())
            .expect("query")
            .len(),
        1
    );
}
