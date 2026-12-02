use std::fs;
use std::io::{Cursor, Write};
use std::path::Path;

use flate2::Compression;
use flate2::write::GzEncoder;
use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use tempfile::TempDir;
use tl_core::preview::{
    DiskPreviewCache, GRID_PREVIEW_MAX_EDGE, MAX_PREVIEW_SOURCE_BYTES, MEDIUM_PREVIEW_MAX_EDGE,
    PreviewError, PreviewTier, decode_bounded_rgba, hash_preview_source,
};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

fn make_gradient_rgba(width: u32, height: u32, seed: u8) -> RgbaImage {
    let mut img = RgbaImage::new(width, height);
    for (x, y, px) in img.enumerate_pixels_mut() {
        let r = ((x.wrapping_mul(3) + u32::from(seed) * 17) % 256) as u8;
        let g = ((y.wrapping_mul(5) + u32::from(seed) * 29) % 256) as u8;
        let b = ((x.wrapping_add(y) + u32::from(seed) * 43) % 256) as u8;
        *px = Rgba([r, g, b, 255]);
    }
    img
}

fn encode_png_bytes(img: &RgbaImage) -> Vec<u8> {
    let mut out = Vec::new();
    DynamicImage::ImageRgba8(img.clone())
        .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .expect("encode png");
    out
}

fn write_raster_fixture(
    dir: &Path,
    name: &str,
    format: ImageFormat,
    w: u32,
    h: u32,
) -> std::path::PathBuf {
    let path = dir.join(name);
    let img = make_gradient_rgba(w, h, name.len() as u8);
    let dyn_img = match format {
        ImageFormat::Jpeg => DynamicImage::ImageRgb8(DynamicImage::ImageRgba8(img).to_rgb8()),
        _ => DynamicImage::ImageRgba8(img),
    };
    let mut out = Vec::new();
    dyn_img
        .write_to(&mut Cursor::new(&mut out), format)
        .expect("encode raster fixture");
    fs::write(&path, out).expect("write raster fixture");
    path
}

fn build_pcraft_fixture(preview_png: &[u8]) -> Vec<u8> {
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut cursor);
        let opts =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        let manifest = r#"{"format_version":1,"generator":"ThumbLibTest 0.1","document":{},"thumbnail":"thumb.png","composite":"composite/preview.png"}"#;
        zip.start_file("manifest.json", opts)
            .expect("start manifest");
        zip.write_all(manifest.as_bytes()).expect("write manifest");
        zip.start_file("thumb.png", opts).expect("start thumb");
        zip.write_all(preview_png).expect("write thumb");
        zip.start_file("composite/preview.png", opts)
            .expect("start composite");
        zip.write_all(preview_png).expect("write composite");
        zip.finish().expect("finish pcraft zip");
    }
    cursor.into_inner()
}

fn build_kra_fixture(preview_png: &[u8]) -> Vec<u8> {
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut cursor);
        let stored =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file("mimetype", stored).expect("start mimetype");
        zip.write_all(b"application/x-krita")
            .expect("write mimetype");
        let opts =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        let maindoc = r#"<?xml version="1.0" encoding="UTF-8"?>
<DOC xmlns="http://www.calligra.org/DTD/krita" syntaxVersion="2">
  <IMAGE width="640" height="360" name="test" colorspacename="RGBA">
    <layers/>
  </IMAGE>
</DOC>"#;
        zip.start_file("maindoc.xml", opts).expect("start maindoc");
        zip.write_all(maindoc.as_bytes()).expect("write maindoc");
        zip.start_file("mergedimage.png", opts)
            .expect("start merged");
        zip.write_all(preview_png).expect("write merged");
        zip.finish().expect("finish kra zip");
    }
    cursor.into_inner()
}

fn build_psd_fixture(w: u32, h: u32) -> Vec<u8> {
    let img = make_gradient_rgba(w, h, 7);
    let mut builder = craft_psd::PsdBuilder::new(w, h);
    builder.composite(craft_psd::PixelData::Rgba8(img.into_raw()));
    builder.to_bytes().expect("build psd fixture")
}

fn build_jxl_fixture(w: u32, h: u32) -> Vec<u8> {
    let img = make_gradient_rgba(w, h, 11);
    let raw = img.into_raw();
    let image_ref = craft_jxl::ImageRef {
        width: w,
        height: h,
        layout: craft_jxl::Layout::Rgba,
        samples: craft_jxl::Samples::U8(&raw),
    };
    craft_jxl::encode(
        &image_ref,
        craft_jxl::EncodeOptions::default(),
        &craft_jxl::Metadata::default(),
    )
    .expect("encode jxl fixture")
}

fn build_svg_fixture() -> String {
    r##"<svg xmlns="http://www.w3.org/2000/svg" width="1600" height="900" viewBox="0 0 1600 900">
  <rect width="1600" height="900" fill="#1e293b"/>
  <circle cx="800" cy="450" r="300" fill="#38bdf8"/>
</svg>"##
        .to_owned()
}

#[test]
fn all_four_format_tiers_decode_into_two_tier_webp_cache() {
    let tmp = TempDir::new().expect("tempdir");
    let media_dir = tmp.path().join("media");
    fs::create_dir_all(&media_dir).expect("mkdir media");
    let cache = DiskPreviewCache::new(tmp.path().join("previews"), 64 * 1024 * 1024);

    // Tier 1: Common Raster (PNG, JPEG, GIF, BMP, TIFF, TGA, ICO)
    let mut fixtures = vec![
        (
            "png",
            write_raster_fixture(&media_dir, "sample.png", ImageFormat::Png, 1600, 900),
        ),
        (
            "jpg",
            write_raster_fixture(&media_dir, "sample.jpg", ImageFormat::Jpeg, 1600, 900),
        ),
        (
            "gif",
            write_raster_fixture(&media_dir, "sample.gif", ImageFormat::Gif, 640, 360),
        ),
        (
            "bmp",
            write_raster_fixture(&media_dir, "sample.bmp", ImageFormat::Bmp, 640, 360),
        ),
        (
            "tiff",
            write_raster_fixture(&media_dir, "sample.tiff", ImageFormat::Tiff, 640, 360),
        ),
        (
            "tga",
            write_raster_fixture(&media_dir, "sample.tga", ImageFormat::Tga, 640, 360),
        ),
        (
            "ico",
            write_raster_fixture(&media_dir, "sample.ico", ImageFormat::Ico, 128, 128),
        ),
    ];

    // Tier 2: Modern Web / HDR (WebP, JXL, HEIF)
    fixtures.push((
        "webp",
        write_raster_fixture(&media_dir, "sample.webp", ImageFormat::WebP, 1600, 900),
    ));

    let jxl_path = media_dir.join("sample.jxl");
    fs::write(&jxl_path, build_jxl_fixture(640, 360)).expect("write jxl");
    fixtures.push(("jxl", jxl_path));

    let heif_bytes =
        craft_heif::testdata::build(&craft_heif::testdata::Spec::new(64, 64, &|x, y| {
            [(x * 4) as u16, (y * 4) as u16, 128_u16]
        }));
    let heif_path = media_dir.join("sample.heic");
    fs::write(&heif_path, heif_bytes).expect("write heic");
    fixtures.push(("heic", heif_path));

    // Tier 3: Vector (SVG, SVGZ)
    let svg_text = build_svg_fixture();
    let svg_path = media_dir.join("sample.svg");
    fs::write(&svg_path, svg_text.as_bytes()).expect("write svg");
    fixtures.push(("svg", svg_path));

    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    gz.write_all(svg_text.as_bytes()).expect("gzip svg");
    let svgz_path = media_dir.join("sample.svgz");
    fs::write(&svgz_path, gz.finish().expect("finish gz")).expect("write svgz");
    fixtures.push(("svgz", svgz_path));

    // Tier 4: Layered Source (.pcraft, .psd, .kra, .af)
    let embedded_png = encode_png_bytes(&make_gradient_rgba(640, 360, 19));

    let pcraft_path = media_dir.join("sample.pcraft");
    fs::write(&pcraft_path, build_pcraft_fixture(&embedded_png)).expect("write pcraft");
    fixtures.push(("pcraft", pcraft_path));

    let psd_path = media_dir.join("sample.psd");
    fs::write(&psd_path, build_psd_fixture(640, 360)).expect("write psd");
    fixtures.push(("psd", psd_path));

    let kra_path = media_dir.join("sample.kra");
    fs::write(&kra_path, build_kra_fixture(&embedded_png)).expect("write kra");
    fixtures.push(("kra", kra_path));

    let af_bytes = craft_affinity::synth::container(&[], Some(&embedded_png));
    let af_path = media_dir.join("sample.af");
    fs::write(&af_path, af_bytes).expect("write af");
    fixtures.push(("af", af_path));

    for (label, path) in &fixtures {
        let grid = cache
            .get_or_generate_for_path(path, PreviewTier::Grid)
            .unwrap_or_else(|e| panic!("grid decode failed for {label}: {e}"));
        assert!(
            !grid.cache_hit,
            "{label} first grid call should populate cache"
        );
        assert!(grid.decoded.width <= GRID_PREVIEW_MAX_EDGE);
        assert!(grid.decoded.height <= GRID_PREVIEW_MAX_EDGE);
        assert!(grid.path.to_string_lossy().ends_with("_grid.webp"));
        assert!(grid.path.is_file());

        let grid_hit = cache
            .get_or_generate_for_path(path, PreviewTier::Grid)
            .unwrap_or_else(|e| panic!("grid cache hit failed for {label}: {e}"));
        assert!(
            grid_hit.cache_hit,
            "{label} second grid call should hit disk cache"
        );

        let medium = cache
            .get_or_generate_for_path(path, PreviewTier::Medium)
            .unwrap_or_else(|e| panic!("medium decode failed for {label}: {e}"));
        assert!(medium.decoded.width <= MEDIUM_PREVIEW_MAX_EDGE);
        assert!(medium.decoded.height <= MEDIUM_PREVIEW_MAX_EDGE);
        assert!(medium.path.to_string_lossy().ends_with("_medium.webp"));
        assert!(medium.path.is_file());
    }

    // Verify feature-gated AVIF behavior when `modern-avif` is disabled by default.
    #[cfg(not(feature = "modern-avif"))]
    {
        let avif_path = media_dir.join("sample.avif");
        fs::write(&avif_path, b"\x00\x00\x00\x1cftypavif").expect("write dummy avif");
        let err = decode_bounded_rgba(&avif_path, Some(512)).expect_err("avif disabled");
        assert!(
            matches!(err, PreviewError::UnsupportedFormat { format: "avif", .. }),
            "expected UnsupportedFormat for disabled AVIF, got {err:?}"
        );
    }

    // Confirm zero leftover temporary files in previews directory.
    for entry in fs::read_dir(cache.dir())
        .expect("read previews dir")
        .flatten()
    {
        assert_eq!(
            entry.path().extension().and_then(|e| e.to_str()),
            Some("webp"),
            "unexpected non-webp temp file in cache dir: {:?}",
            entry.path()
        );
    }
}

#[test]
fn lru_eviction_enforces_low_quota_and_preserves_mru_entries() {
    let tmp = TempDir::new().expect("tempdir");
    let media_dir = tmp.path().join("media");
    fs::create_dir_all(&media_dir).expect("mkdir media");

    // Generate 5 distinct noisy images so each cached WebP is ~25-60 KB.
    let mut paths = Vec::new();
    for i in 0..5_u8 {
        let mut img = RgbaImage::new(256, 256);
        let mut state: u32 = 0x1234_5678 ^ u32::from(i).wrapping_mul(0x9E37_79B9);
        for px in img.pixels_mut() {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let r = (state >> 24) as u8;
            let g = (state >> 16) as u8;
            let b = (state >> 8) as u8;
            *px = Rgba([r, g, b, 255]);
        }
        let p = media_dir.join(format!("noise_{i}.png"));
        fs::write(&p, encode_png_bytes(&img)).expect("write noise png");
        paths.push(p);
    }

    // Probe one entry's cached size to pick a tight quota that fits ~2 entries.
    let probe_cache = DiskPreviewCache::new(tmp.path().join("probe"), 10 * 1024 * 1024);
    let sample = probe_cache
        .get_or_generate_for_path(&paths[0], PreviewTier::Grid)
        .expect("probe");
    let quota = sample.bytes_on_disk * 2 + 2048;

    let cache = DiskPreviewCache::new(tmp.path().join("previews"), quota);
    let e0 = cache
        .get_or_generate_for_path(&paths[0], PreviewTier::Grid)
        .expect("e0");
    let e1 = cache
        .get_or_generate_for_path(&paths[1], PreviewTier::Grid)
        .expect("e1");
    assert_eq!(cache.entry_count(), 2);

    // Touch e0 so e0 becomes MRU and e1 becomes LRU.
    let e0_hit = cache
        .get_or_generate_for_path(&paths[0], PreviewTier::Grid)
        .expect("e0 hit");
    assert!(e0_hit.cache_hit);

    // Inserting e2 must evict e1 (LRU) while preserving e0 (MRU) and e2.
    let e2 = cache
        .get_or_generate_for_path(&paths[2], PreviewTier::Grid)
        .expect("e2");
    assert!(
        cache.total_bytes() <= quota,
        "cache total_bytes {} exceeded quota {}",
        cache.total_bytes(),
        quota
    );
    assert!(e0.path.is_file(), "MRU entry e0 should be preserved");
    assert!(!e1.path.is_file(), "LRU entry e1 should have been evicted");
    assert!(e2.path.is_file(), "newly inserted entry e2 should exist");

    // Insert e3 and e4; quota must remain strictly enforced.
    let _ = cache
        .get_or_generate_for_path(&paths[3], PreviewTier::Grid)
        .expect("e3");
    let _ = cache
        .get_or_generate_for_path(&paths[4], PreviewTier::Grid)
        .expect("e4");
    assert!(cache.total_bytes() <= quota);
    assert!(cache.entry_count() <= 2);
}

#[test]
fn known_bad_controls_reject_hostile_corrupt_polyglot_and_bomb_inputs_without_panic() {
    let tmp = TempDir::new().expect("tempdir");

    // 1. Truncated files across raster, modern, vector, and layered formats
    for (name, bytes) in [
        (
            "trunc.png",
            b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".as_slice(),
        ),
        ("trunc.jpg", b"\xFF\xD8\xFF\xE0\x00\x10JFIF".as_slice()),
        ("trunc.jxl", b"\xFF\x0A\x01\x02".as_slice()),
        ("trunc.svgz", b"\x1F\x8B\x08\x00\x00\x00".as_slice()),
        ("trunc.psd", b"8BPS\x00\x01\x00\x00".as_slice()),
        ("trunc.kra", b"PK\x03\x04\x14\x00".as_slice()),
        ("trunc.af", b"\x00\xFFKA\x0c\x00\x00\x00".as_slice()),
        ("trunc.pcraft", b"PK\x03\x04\x00\x00".as_slice()),
    ] {
        let p = tmp.path().join(name);
        fs::write(&p, bytes).expect("write truncated");
        let res = decode_bounded_rgba(&p, Some(512));
        assert!(res.is_err(), "truncated fixture {name} must fail cleanly");
    }

    // 2. Polyglot: valid JPEG bytes masquerading as .png
    let jpg_path = write_raster_fixture(tmp.path(), "real.jpg", ImageFormat::Jpeg, 64, 64);
    let polyglot_path = tmp.path().join("polyglot.png");
    fs::copy(&jpg_path, &polyglot_path).expect("copy polyglot");
    let err = decode_bounded_rgba(&polyglot_path, Some(512)).expect_err("polyglot must fail");
    assert!(
        err.to_string().contains("polyglot") || matches!(err, PreviewError::Decode(_)),
        "expected polyglot rejection, got {err:?}"
    );

    // 3. SVGZ decompression bomb (> 8 MiB uncompressed payload in tiny gzip)
    let mut gz = GzEncoder::new(Vec::new(), Compression::best());
    gz.write_all(b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10\" height=\"10\">")
        .expect("write svg head");
    let pad = vec![b' '; 1024 * 1024];
    for _ in 0..10 {
        gz.write_all(&pad).expect("write pad");
    }
    gz.write_all(b"</svg>").expect("write svg tail");
    let bomb_path = tmp.path().join("bomb.svgz");
    fs::write(&bomb_path, gz.finish().expect("finish bomb")).expect("write bomb");
    assert!(
        decode_bounded_rgba(&bomb_path, Some(512)).is_err(),
        "10 MiB SVGZ decompression bomb must be rejected"
    );

    // 4. SVG DTD entity bomb (Billion Laughs)
    let dtd_svg = tmp.path().join("dtd_bomb.svg");
    fs::write(
        &dtd_svg,
        br#"<?xml version="1.0"?>
<!DOCTYPE svg [ <!ENTITY lol "lol"> ]>
<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><text>&lol;</text></svg>"#,
    )
    .expect("write dtd svg");
    assert!(
        decode_bounded_rgba(&dtd_svg, Some(512)).is_err(),
        "SVG with DOCTYPE/ENTITY must be rejected"
    );

    // 5. Oversized PNG header bomb (> MAX_PREVIEW_DIMENSION = 16,384)
    let mut huge_png = Vec::new();
    huge_png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    huge_png.extend_from_slice(&13_u32.to_be_bytes());
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(b"IHDR");
    ihdr.extend_from_slice(&30_000_u32.to_be_bytes());
    ihdr.extend_from_slice(&30_000_u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    huge_png.extend_from_slice(&ihdr);
    huge_png.extend_from_slice(&0_u32.to_be_bytes());
    let huge_path = tmp.path().join("huge_header.png");
    fs::write(&huge_path, huge_png).expect("write huge header png");
    assert!(
        decode_bounded_rgba(&huge_path, Some(512)).is_err(),
        "30000x30000 PNG header bomb must be rejected"
    );
}

#[test]
fn oversized_preview_inputs_are_rejected_and_cache_artifacts_regenerated() {
    let tmp = tl_core::test_support::disk_tempdir().expect("disk tempdir");
    let source = write_raster_fixture(tmp.path(), "valid.png", ImageFormat::Png, 64, 32);
    let oversized = tmp.path().join("oversized.png");
    fs::File::create(&oversized)
        .expect("create source fixture")
        .set_len(MAX_PREVIEW_SOURCE_BYTES + 1)
        .expect("extend source fixture");
    let expected_size = MAX_PREVIEW_SOURCE_BYTES + 1;
    assert!(matches!(
        decode_bounded_rgba(&oversized, None),
        Err(PreviewError::FileTooLarge { bytes }) if bytes == expected_size
    ));
    assert!(matches!(
        hash_preview_source(&oversized),
        Err(PreviewError::FileTooLarge { bytes }) if bytes == expected_size
    ));

    let tier = PreviewTier::Grid;
    let cache = DiskPreviewCache::new(tmp.path().join("previews"), 16 * 1024 * 1024);
    let initial = cache
        .get_or_generate_for_path(&source, tier)
        .expect("generate");
    assert!(!initial.cache_hit);
    assert_eq!(
        initial.encoded_webp,
        fs::read(&initial.path).expect("stored preview")
    );
    let hit = cache.get_or_generate_for_path(&source, tier).expect("hit");
    assert!(hit.cache_hit);
    assert_eq!(hit.encoded_webp, initial.encoded_webp);

    // Keep a valid WebP prefix to expose the old whole-file read on an otherwise readable artifact.
    fs::OpenOptions::new()
        .write(true)
        .open(&initial.path)
        .expect("open cache fixture")
        .set_len(tier.max_encoded_bytes() + 1)
        .expect("extend cache fixture");

    let regenerated = cache
        .get_or_generate_for_path(&source, tier)
        .expect("regenerate");
    assert!(
        !regenerated.cache_hit,
        "oversized WebP must be a cache miss"
    );
    assert_eq!(regenerated.decoded, initial.decoded);
    assert_eq!(regenerated.encoded_webp, initial.encoded_webp);
    assert_eq!(
        fs::metadata(&regenerated.path)
            .expect("regenerated preview")
            .len(),
        initial.bytes_on_disk
    );
    assert!(
        cache
            .get_or_generate_for_path(&source, tier)
            .expect("hit after regeneration")
            .cache_hit
    );

    // A valid, byte-small WebP is still a miss when its dimensions exceed the tier.
    let beyond_tier = write_raster_fixture(
        tmp.path(),
        "wide.webp",
        ImageFormat::WebP,
        tier.max_edge() + 1,
        1,
    );
    fs::copy(&beyond_tier, &initial.path).expect("replace cache with wide preview fixture");
    let resized_cache = cache
        .get_or_generate_for_path(&source, tier)
        .expect("replace wide entry");
    assert!(!resized_cache.cache_hit);
    assert_eq!(resized_cache.decoded, initial.decoded);
}
