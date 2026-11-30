use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use craft_keymap::Platform;
use egui::{Context, Pos2, RawInput, Rect, vec2};
use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use tempfile::TempDir;
use tl_core::ops::{ConvertFormat, OutputMode, ResizePreset, TrashPort};
use tl_core::preview::decode_bounded_rgba;
use tl_gui::{
    CropAspectPreset, EngineBridge, QuickOpKind, StudioCommand, StudioShell, StudioState,
};

#[derive(Clone, Default)]
struct RecordingTrash {
    trashed: Arc<Mutex<Vec<PathBuf>>>,
}

impl TrashPort for RecordingTrash {
    fn trash_file(&self, path: &Path) -> Result<(), String> {
        let mut guard = self.trashed.lock().map_err(|e| e.to_string())?;
        guard.push(path.to_path_buf());
        fs::remove_file(path).map_err(|e| e.to_string())
    }
}

fn disk_tempdir() -> TempDir {
    if Path::new("/var/tmp").is_dir() {
        tempfile::Builder::new()
            .prefix("tl-gui-ops-")
            .tempdir_in("/var/tmp")
            .expect("disk tempdir in /var/tmp")
    } else {
        TempDir::new().expect("tempdir")
    }
}

fn write_png(path: &Path, w: u32, h: u32) -> u64 {
    let mut img = RgbaImage::new(w, h);
    let mut state: u32 = 0xDEAD_BEEF;
    for (x, y, px) in img.enumerate_pixels_mut() {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let noise = ((state >> 26) as i16) - 32;
        let r = (((x * 255) / w.max(1)) as i16 + noise / 2).clamp(0, 255) as u8;
        let g = (((y * 255) / h.max(1)) as i16 + noise / 2).clamp(0, 255) as u8;
        let b = (((x ^ y) % 256) / 2) as u8;
        *px = Rgba([r, g, b, 255]);
    }
    let mut out = Vec::new();
    DynamicImage::ImageRgba8(img)
        .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .expect("encode png");
    fs::write(path, &out).expect("write png");
    out.len() as u64
}

fn render_frame(ctx: &Context, state: &mut StudioState, bridge: &mut EngineBridge) {
    let raw = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0))),
        ..Default::default()
    };
    let mut out = ctx.run_ui(raw, |ui| {
        StudioShell::show(ui, state, bridge);
    });
    out.textures_delta.clear();
}

#[test]
fn gui_quick_ops_resize_crop_convert_youtube_2mb_and_known_bad_controls() {
    let tmp = disk_tempdir();
    let cfg = tmp.path().join("cfg");
    let lib = tmp.path().join("lib");
    fs::create_dir_all(&lib).expect("mkdir lib");

    let sample = lib.join("hero.png");
    write_png(&sample, 800, 600);

    let trash = RecordingTrash::default();
    let mut bridge = EngineBridge::open(Some(cfg))
        .expect("open bridge")
        .with_trash_port(Box::new(trash.clone()));
    bridge.add_and_import_root(&lib).expect("import root");

    let mut state = StudioState::from_bridge(&bridge, Platform::Linux, None);
    assert_eq!(state.assets.len(), 1);
    let hero_id = state.assets[0].asset_id;
    let ctx = Context::default();

    // 1. Open Resize modal, render UI, apply YouTube preset -> New Stack Variant
    state.apply_command(
        StudioCommand::OpenQuickOp {
            asset_id: hero_id,
            kind: QuickOpKind::Resize,
        },
        &mut bridge,
    );
    assert!(state.quick_op_modal.is_some());
    render_frame(&ctx, &mut state, &mut bridge);

    let resize_req = {
        let modal = state.quick_op_modal.as_mut().expect("resize modal");
        modal.resize.apply_preset(ResizePreset::Youtube720p);
        assert_eq!((modal.resize.width, modal.resize.height), (1280, 720));
        modal.resize.output_mode = OutputMode::NewStackVariant;
        modal.resize.to_request()
    };
    state.apply_command(
        StudioCommand::ExecuteResizeOp {
            asset_id: hero_id,
            request: resize_req,
        },
        &mut bridge,
    );
    assert!(state.quick_op_modal.is_none());
    assert!(state.error_banner.is_none());
    assert_eq!(
        state.assets.len(),
        2,
        "new stack variant should refresh grid"
    );

    // 2. Open Crop modal, test all aspect presets (16:9, 9:16, 4:3, 1:1, Free) & rule-of-thirds render
    state.apply_command(
        StudioCommand::OpenQuickOp {
            asset_id: hero_id,
            kind: QuickOpKind::Crop,
        },
        &mut bridge,
    );
    let crop_req = {
        let modal = state.quick_op_modal.as_mut().expect("crop modal");
        assert!(modal.crop.show_rule_of_thirds);
        for preset in CropAspectPreset::ALL {
            modal.crop.apply_aspect(preset);
            assert!(modal.crop.x + modal.crop.width <= modal.crop.canvas_w);
            assert!(modal.crop.y + modal.crop.height <= modal.crop.canvas_h);
        }
        modal.crop.apply_aspect(CropAspectPreset::Ratio16x9);
        assert_eq!((modal.crop.width, modal.crop.height), (800, 450));
        modal.crop.to_request()
    };
    render_frame(&ctx, &mut state, &mut bridge);
    state.apply_command(
        StudioCommand::ExecuteCropOp {
            asset_id: hero_id,
            request: crop_req,
        },
        &mut bridge,
    );
    assert!(state.error_banner.is_none());
    let cropped_path = lib.join("hero_v3.png");
    let cropped_dec = decode_bounded_rgba(&cropped_path, None).expect("decode cropped");
    assert_eq!((cropped_dec.width, cropped_dec.height), (800, 450));

    // 3. Overwrite mode via Resize triggers trash safeguard
    state.apply_command(
        StudioCommand::OpenQuickOp {
            asset_id: hero_id,
            kind: QuickOpKind::Resize,
        },
        &mut bridge,
    );
    let overwrite_req = {
        let modal = state.quick_op_modal.as_mut().expect("resize modal");
        modal.resize.use_scale = true;
        modal.resize.scale_percent = 50.0;
        modal.resize.output_mode = OutputMode::Overwrite { use_trash: true };
        modal.resize.to_request()
    };
    state.apply_command(
        StudioCommand::ExecuteResizeOp {
            asset_id: hero_id,
            request: overwrite_req,
        },
        &mut bridge,
    );
    assert!(state.error_banner.is_none());
    assert_eq!(trash.trashed.lock().expect("lock").len(), 1);

    // 4. Convert modal with "Fit under 2 MB" on a > 5 MB 4K PNG
    let big_4k = lib.join("yt_4k.png");
    let raw_bytes = write_png(&big_4k, 3840, 2160);
    assert!(raw_bytes > 5_000_000, "4K PNG must exceed 5 MB");
    bridge.import_folder(&lib).expect("reimport 4k");
    state.reload_from_bridge(&bridge).expect("reload");
    let big_id = state
        .assets
        .iter()
        .find(|a| a.stem == "yt_4k")
        .expect("4k asset")
        .asset_id;

    state.apply_command(
        StudioCommand::OpenQuickOp {
            asset_id: big_id,
            kind: QuickOpKind::Convert,
        },
        &mut bridge,
    );
    render_frame(&ctx, &mut state, &mut bridge);
    let convert_req = {
        let modal = state.quick_op_modal.as_mut().expect("convert modal");
        modal.convert.format = ConvertFormat::Webp;
        modal.convert.fit_under_2mb = true;
        modal.convert.strip_metadata = true;
        modal.convert.output_mode = OutputMode::SiblingRendition;
        modal.convert.to_request()
    };
    state.apply_command(
        StudioCommand::ExecuteConvertOp {
            asset_id: big_id,
            request: convert_req,
        },
        &mut bridge,
    );
    assert!(state.error_banner.is_none());
    let webp_path = lib.join("yt_4k.webp");
    assert!(webp_path.is_file());
    assert!(fs::metadata(&webp_path).expect("meta").len() <= 2_000_000);

    // 5. Known-bad controls (GUI path): impossible max_kb=1 and out-of-bounds crop
    let before_files: Vec<PathBuf> = fs::read_dir(&lib)
        .expect("readdir")
        .flatten()
        .map(|e| e.path())
        .collect();
    state.apply_command(
        StudioCommand::ExecuteConvertOp {
            asset_id: big_id,
            request: tl_core::ops::ConvertRequest {
                format: ConvertFormat::Jpg,
                quality: 85,
                strip_metadata: true,
                max_kb: Some(1),
                output_mode: OutputMode::NewStackVariant,
            },
        },
        &mut bridge,
    );
    assert!(
        state.error_banner.is_some(),
        "impossible target must surface non-blocking error banner"
    );
    state.apply_command(StudioCommand::DismissErrorBanner, &mut bridge);

    state.apply_command(
        StudioCommand::ExecuteCropOp {
            asset_id: hero_id,
            request: tl_core::ops::CropRequest {
                x: 99_999,
                y: 0,
                width: 100,
                height: 100,
                output_mode: OutputMode::NewStackVariant,
            },
        },
        &mut bridge,
    );
    assert!(
        state.error_banner.is_some(),
        "out-of-bounds crop must surface non-blocking error banner"
    );
    render_frame(&ctx, &mut state, &mut bridge);

    let after_files: Vec<PathBuf> = fs::read_dir(&lib)
        .expect("readdir")
        .flatten()
        .map(|e| e.path())
        .collect();
    assert_eq!(
        before_files, after_files,
        "GUI error controls must leave zero partial files on disk"
    );
}
