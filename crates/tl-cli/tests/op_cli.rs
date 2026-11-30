use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;
use tempfile::TempDir;

fn tl_bin() -> &'static str {
    env!("CARGO_BIN_EXE_tl")
}

fn run_tl(config_dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new(tl_bin())
        .arg("--config-dir")
        .arg(config_dir)
        .args(args)
        .output()
        .expect("spawn tl binary")
}

fn write_test_png(path: &Path, w: u32, h: u32) {
    // Build a valid RGBA PNG using minimal uncompressed PNG helper or via tl-core test fixture.
    // Use a simple valid 24-bit RGB PNG via flate2? Even simpler: use a pre-encoded valid 16x16 or
    // generate via image? tl-cli dev-deps doesn't include image, so let's add a tiny valid PNG or
    // use tl-core::preview::encode_webp_bytes? Wait: let's write a valid uncompressed zlib PNG!
    use std::io::Write;
    let mut raw_scanlines = Vec::with_capacity((h as usize) * (1 + (w as usize) * 3));
    for y in 0..h {
        raw_scanlines.push(0); // filter type 0
        for x in 0..w {
            raw_scanlines.push(((x * 7 + y * 3) % 256) as u8);
            raw_scanlines.push(((x * 5 + y * 11) % 256) as u8);
            raw_scanlines.push(((x ^ y) % 256) as u8);
        }
    }
    let zlib_data = zlib_stored(&raw_scanlines);
    let mut png = Vec::new();
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    write_png_chunk(&mut png, b"IHDR", &ihdr);
    write_png_chunk(&mut png, b"IDAT", &zlib_data);
    write_png_chunk(&mut png, b"IEND", &[]);
    let mut file = fs::File::create(path).expect("create png");
    file.write_all(&png).expect("write png");
}

fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01]; // CMF/FLG (no compression)
    let mut offset = 0;
    while offset < data.len() {
        let chunk_len = (data.len() - offset).min(65535);
        let is_final = u8::from(offset + chunk_len >= data.len());
        out.push(is_final);
        let len = chunk_len as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(&data[offset..offset + chunk_len]);
        offset += chunk_len;
    }
    // Adler-32 checksum
    let mut s1: u32 = 1;
    let mut s2: u32 = 0;
    for &b in data {
        s1 = (s1 + u32::from(b)) % 65521;
        s2 = (s2 + s1) % 65521;
    }
    out.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());
    out
}

fn write_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

#[test]
fn tl_op_cli_resize_crop_convert_projection_and_known_bad_controls() {
    let tmp = TempDir::new().expect("tempdir");
    let cfg = tmp.path().join("cfg");
    let root = tmp.path().join("lib");
    fs::create_dir_all(&root).expect("mkdir lib");

    let img_path = root.join("banner.png");
    write_test_png(&img_path, 640, 360);

    let add = run_tl(
        &cfg,
        &["roots", "add", root.to_str().expect("utf8"), "--json"],
    );
    assert!(
        add.status.success(),
        "roots add failed: {:?}",
        String::from_utf8_lossy(&add.stderr)
    );

    let imp = run_tl(&cfg, &["import", root.to_str().expect("utf8"), "--json"]);
    assert!(
        imp.status.success(),
        "import failed: {:?}",
        String::from_utf8_lossy(&imp.stderr)
    );

    // Resize via preset with strict --fields projection
    let resize = run_tl(
        &cfg,
        &[
            "op",
            "resize",
            img_path.to_str().expect("utf8"),
            "--preset",
            "youtube-720p",
            "--as-variant",
            "--json",
            "--fields",
            "operation,width,height,parent_asset_id,stack_id",
        ],
    );
    assert!(
        resize.status.success(),
        "op resize failed: {}",
        String::from_utf8_lossy(&resize.stderr)
    );
    let resize_json: Value = serde_json::from_slice(&resize.stdout).expect("resize json");
    let obj = resize_json.as_object().expect("json object");
    assert_eq!(obj.len(), 5, "strict --fields must project exactly 5 keys");
    assert_eq!(obj["operation"], "resize");
    assert_eq!(obj["width"], 1280);
    assert_eq!(obj["height"], 720);
    assert!(obj["parent_asset_id"].is_string());
    assert!(obj["stack_id"].is_string());

    // Crop valid rectangle
    let crop = run_tl(
        &cfg,
        &[
            "op",
            "crop",
            img_path.to_str().expect("utf8"),
            "--x",
            "40",
            "--y",
            "20",
            "--width",
            "200",
            "--height",
            "100",
            "--json",
        ],
    );
    assert!(
        crop.status.success(),
        "op crop failed: {}",
        String::from_utf8_lossy(&crop.stderr)
    );
    let crop_json: Value = serde_json::from_slice(&crop.stdout).expect("crop json");
    assert_eq!(crop_json["width"], 200);
    assert_eq!(crop_json["height"], 100);

    // Convert to WebP with --max-kb 2000 as Sibling Rendition
    let convert = run_tl(
        &cfg,
        &[
            "op",
            "convert",
            img_path.to_str().expect("utf8"),
            "--format",
            "webp",
            "--strip-metadata",
            "--max-kb",
            "2000",
            "--json",
        ],
    );
    assert!(
        convert.status.success(),
        "op convert failed: {}",
        String::from_utf8_lossy(&convert.stderr)
    );
    let conv_json: Value = serde_json::from_slice(&convert.stdout).expect("convert json");
    assert_eq!(conv_json["format"], "webp");
    assert!(conv_json["output_bytes"].as_u64().expect("bytes") <= 2_000_000);

    // Known-bad control: out-of-bounds crop returns non-zero exit + structured JSON error
    let bad_crop = run_tl(
        &cfg,
        &[
            "op",
            "crop",
            img_path.to_str().expect("utf8"),
            "--x",
            "99999",
            "--y",
            "0",
            "--width",
            "100",
            "--height",
            "100",
            "--json",
        ],
    );
    assert!(!bad_crop.status.success());
    let err_json: Value = serde_json::from_slice(&bad_crop.stderr).expect("error json");
    assert_eq!(err_json["error"], "crop_out_of_bounds");

    // Known-bad control: impossible --max-kb 1 on PNG returns non-zero exit + structured error
    let bad_size = run_tl(
        &cfg,
        &[
            "op",
            "convert",
            img_path.to_str().expect("utf8"),
            "--format",
            "png",
            "--max-kb",
            "1",
            "--json",
        ],
    );
    assert!(!bad_size.status.success());
    let err_size: Value = serde_json::from_slice(&bad_size.stderr).expect("error size json");
    assert_eq!(err_size["error"], "impossible_size_target");
}
