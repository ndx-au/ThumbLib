//! Built-in non-destructive image operations (`resize`, `crop`, `convert`, YouTube `<= 2 MB`
//! quality auto-solver) with Sibling Rendition, New Stack Variant (`parent_asset_id` lineage),
//! and Overwrite-with-Trash output modes (PRD §5.3, §6.2, §9).

use std::collections::BTreeMap;
use std::fs;
use std::io::Cursor;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::UNIX_EPOCH;

use chrono::Utc;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, RgbaImage};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::domain::{
    AssetId, ContentHash, CustomFields, LogicalAsset, RelFilePath, Rendition, RenditionFormat,
    StackId, Tags,
};
use crate::preview::{
    DecodedRgba, MAX_PREVIEW_DIMENSION, PreviewError, decode_bounded_rgba, validate_dimensions,
};
use crate::sidecar::{Sidecar, SidecarError};
use crate::stacks::{add_to_stack, create_stack, write_through_asset};
use crate::storage::{AssetDetail, AssetQuery, LibraryDb, StorageError};
use crate::sync::SyncError;

/// Default YouTube thumbnail file-size ceiling in kilobytes (`--max-kb 2000` -> `2,000,000` bytes).
pub const YOUTUBE_MAX_KB: u32 = 2000;

#[derive(Debug, Error)]
pub enum OpsError {
    #[error("invalid operation parameters: {0}")]
    InvalidArguments(String),
    #[error("crop bounds ({x},{y} {width}x{height}) exceed image canvas {canvas_w}x{canvas_h}")]
    CropOutOfBounds {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        canvas_w: u32,
        canvas_h: u32,
    },
    #[error(
        "cannot satisfy max size target of {target_bytes} bytes (smallest encoded output was {smallest_bytes} bytes)"
    )]
    ImpossibleSizeTarget {
        target_bytes: u64,
        smallest_bytes: u64,
    },
    #[error("unsupported output format '{format}': {hint}")]
    UnsupportedFormat {
        format: &'static str,
        hint: &'static str,
    },
    #[error("asset not found for target '{0}'")]
    AssetNotFound(String),
    #[error("target file already exists at {0}; pass --as-variant or --overwrite")]
    WouldOverwriteOriginal(PathBuf),
    #[error("trash safeguard failed for {path}: {message}")]
    TrashFailed { path: PathBuf, message: String },
    #[error("preview decode error: {0}")]
    Preview(#[from] PreviewError),
    #[error("encode failed: {0}")]
    Encode(String),
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),
    #[error("sync/stack error: {0}")]
    Sync(#[from] SyncError),
    #[error("sidecar error: {0}")]
    Sidecar(#[from] SidecarError),
    #[error("I/O error at {path}: {message}")]
    Io { path: PathBuf, message: String },
}

impl OpsError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidArguments(_) => "invalid_op_arguments",
            Self::CropOutOfBounds { .. } => "crop_out_of_bounds",
            Self::ImpossibleSizeTarget { .. } => "impossible_size_target",
            Self::UnsupportedFormat { .. } => "unsupported_op_format",
            Self::AssetNotFound(_) => "asset_not_found",
            Self::WouldOverwriteOriginal(_) => "would_overwrite_original",
            Self::TrashFailed { .. } => "trash_failed",
            Self::Preview(e) => e.code(),
            Self::Encode(_) => "op_encode_failed",
            Self::Storage(e) => e.code(),
            Self::Sync(_) => "op_sync_failed",
            Self::Sidecar(_) => "op_sidecar_failed",
            Self::Io { .. } => "op_io_failed",
        }
    }
}

/// Injectable OS Trash port so headless tests can verify the overwrite trash safeguard
/// deterministically without mutating desktop trash directories.
pub trait TrashPort {
    fn trash_file(&self, path: &Path) -> Result<(), String>;
}

/// Default OS Trash implementation backed by the `trash` crate.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemTrash;

impl TrashPort for SystemTrash {
    fn trash_file(&self, path: &Path) -> Result<(), String> {
        trash::delete(path).map_err(|e| e.to_string())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ResampleFilter {
    #[default]
    Lanczos3,
    CatmullRom,
}

impl ResampleFilter {
    pub fn to_image_filter(self) -> FilterType {
        match self {
            Self::Lanczos3 => FilterType::Lanczos3,
            Self::CatmullRom => FilterType::CatmullRom,
        }
    }
}

impl FromStr for ResampleFilter {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "lanczos3" | "lanczos" => Ok(Self::Lanczos3),
            "catmull-rom" | "catmullrom" | "catmull" => Ok(Self::CatmullRom),
            _ => Err(format!(
                "unknown resample filter {s:?}; expected lanczos3 or catmull-rom"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ResizePreset {
    Youtube720p,
    Hd1080p,
    Shorts,
    Square,
}

impl ResizePreset {
    pub const ALL: [Self; 4] = [Self::Youtube720p, Self::Hd1080p, Self::Shorts, Self::Square];

    pub const fn dimensions(self) -> (u32, u32) {
        match self {
            Self::Youtube720p => (1280, 720),
            Self::Hd1080p => (1920, 1080),
            Self::Shorts => (1080, 1920),
            Self::Square => (1080, 1080),
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Youtube720p => "YouTube 1280×720",
            Self::Hd1080p => "HD 1920×1080",
            Self::Shorts => "Shorts 1080×1920",
            Self::Square => "Square 1080×1080",
        }
    }
}

impl FromStr for ResizePreset {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "youtube-720p" | "youtube" | "720p" | "1280x720" => Ok(Self::Youtube720p),
            "hd-1080p" | "4k-1080p" | "1080p" | "1920x1080" => Ok(Self::Hd1080p),
            "shorts" | "9:16" | "1080x1920" => Ok(Self::Shorts),
            "square" | "1:1" | "1080x1080" => Ok(Self::Square),
            _ => Err(format!(
                "unknown resize preset {s:?}; expected youtube-720p, hd-1080p, shorts, or square"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConvertFormat {
    Png,
    Jpg,
    Webp,
    Avif,
    Jxl,
}

impl ConvertFormat {
    pub const ALL: [Self; 5] = [Self::Png, Self::Jpg, Self::Webp, Self::Avif, Self::Jxl];

    pub const fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpg => "jpg",
            Self::Webp => "webp",
            Self::Avif => "avif",
            Self::Jxl => "jxl",
        }
    }

    pub const fn rendition_format(self) -> RenditionFormat {
        match self {
            Self::Png => RenditionFormat::Png,
            Self::Jpg => RenditionFormat::Jpg,
            Self::Webp => RenditionFormat::Webp,
            Self::Avif => RenditionFormat::Avif,
            Self::Jxl => RenditionFormat::Jxl,
        }
    }

    pub fn from_rendition_format(fmt: RenditionFormat) -> Self {
        match fmt {
            RenditionFormat::Jpg => Self::Jpg,
            RenditionFormat::Webp => Self::Webp,
            RenditionFormat::Jxl => Self::Jxl,
            RenditionFormat::Avif => Self::Avif,
            _ => Self::Png,
        }
    }
}

impl FromStr for ConvertFormat {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "png" => Ok(Self::Png),
            "jpg" | "jpeg" => Ok(Self::Jpg),
            "webp" => Ok(Self::Webp),
            "avif" => Ok(Self::Avif),
            "jxl" => Ok(Self::Jxl),
            _ => Err(format!(
                "unknown convert format {s:?}; expected png, jpg, webp, avif, or jxl"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputMode {
    /// Save `<stem>.<ext>` alongside the source rendition and attach to the existing asset.
    SiblingRendition,
    /// Save `<stem>_vN.<ext>` as a new logical asset with `parent_asset_id` lineage in a stack.
    NewStackVariant,
    /// Atomically replace the source rendition, optionally sending the old bytes to OS Trash.
    Overwrite { use_trash: bool },
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResizeRequest {
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub scale_percent: Option<f32>,
    pub preset: Option<ResizePreset>,
    pub keep_aspect: bool,
    pub filter: ResampleFilter,
    pub output_mode: OutputMode,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CropRequest {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub output_mode: OutputMode,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConvertRequest {
    pub format: ConvertFormat,
    pub quality: u8,
    pub strip_metadata: bool,
    pub max_kb: Option<u32>,
    pub output_mode: OutputMode,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpResult {
    pub operation: &'static str,
    pub source_asset_id: AssetId,
    pub result_asset_id: AssetId,
    pub parent_asset_id: Option<AssetId>,
    pub stack_id: Option<StackId>,
    pub output_mode: OutputMode,
    pub output_path: PathBuf,
    pub format: ConvertFormat,
    pub width: u32,
    pub height: u32,
    pub input_bytes: u64,
    pub output_bytes: u64,
    pub quality_used: Option<u8>,
    pub blake3: String,
    pub trashed_original: bool,
}

/// Resolve an `<asset_id|path>` argument to an indexed `AssetDetail`.
pub fn resolve_asset_target(db: &LibraryDb, target: &str) -> Result<AssetDetail, OpsError> {
    if let Ok(id) = AssetId::from_str(target) {
        return db
            .get_asset_detail(id, false, false)
            .map_err(|_| OpsError::AssetNotFound(target.to_owned()));
    }

    let candidate = Path::new(target);
    let canonical = fs::canonicalize(candidate).unwrap_or_else(|_| candidate.to_path_buf());
    let rows = db.query_assets(&AssetQuery {
        limit: 100_000,
        ..Default::default()
    })?;
    for row in rows {
        let primary_canon =
            fs::canonicalize(&row.primary_path).unwrap_or_else(|_| row.primary_path.clone());
        if primary_canon == canonical || row.primary_path == candidate {
            return Ok(db.get_asset_detail(row.asset_id, false, false)?);
        }
    }

    // Fallback: check secondary renditions on assets in the same folder.
    let all_rows = db.query_assets(&AssetQuery {
        limit: 100_000,
        ..Default::default()
    })?;
    for row in all_rows {
        let detail = db.get_asset_detail(row.asset_id, false, false)?;
        let folder_abs = folder_abs_path(&detail);
        for rend in &detail.renditions {
            let rend_abs = folder_abs.join(rend.filename.as_str());
            let rend_canon = fs::canonicalize(&rend_abs).unwrap_or(rend_abs);
            if rend_canon == canonical {
                return Ok(detail);
            }
        }
    }

    Err(OpsError::AssetNotFound(target.to_owned()))
}

/// Compute target `(width, height)` for a `ResizeRequest` given source dimensions.
pub fn compute_resize_dimensions(
    src_w: u32,
    src_h: u32,
    req: &ResizeRequest,
) -> Result<(u32, u32), OpsError> {
    if src_w == 0 || src_h == 0 {
        return Err(OpsError::InvalidArguments(
            "source image has zero dimensions".to_owned(),
        ));
    }

    let (target_w, target_h) = if let Some(preset) = req.preset {
        preset.dimensions()
    } else if let Some(pct) = req.scale_percent {
        if !pct.is_finite() || pct <= 0.0 || pct > 1600.0 {
            return Err(OpsError::InvalidArguments(format!(
                "scale percent {pct} must be in (0, 1600]"
            )));
        }
        let factor = f64::from(pct) / 100.0;
        let w = (f64::from(src_w) * factor).round().max(1.0) as u32;
        let h = (f64::from(src_h) * factor).round().max(1.0) as u32;
        (w, h)
    } else {
        match (req.width, req.height) {
            (Some(w), Some(h)) => {
                if w == 0 || h == 0 {
                    return Err(OpsError::InvalidArguments(
                        "resize width and height must be > 0".to_owned(),
                    ));
                }
                if req.keep_aspect {
                    let scale =
                        (f64::from(w) / f64::from(src_w)).min(f64::from(h) / f64::from(src_h));
                    (
                        (f64::from(src_w) * scale).round().max(1.0) as u32,
                        (f64::from(src_h) * scale).round().max(1.0) as u32,
                    )
                } else {
                    (w, h)
                }
            }
            (Some(w), None) => {
                if w == 0 {
                    return Err(OpsError::InvalidArguments(
                        "resize width must be > 0".to_owned(),
                    ));
                }
                let h = ((f64::from(src_h) * f64::from(w)) / f64::from(src_w))
                    .round()
                    .max(1.0) as u32;
                (w, h)
            }
            (None, Some(h)) => {
                if h == 0 {
                    return Err(OpsError::InvalidArguments(
                        "resize height must be > 0".to_owned(),
                    ));
                }
                let w = ((f64::from(src_w) * f64::from(h)) / f64::from(src_h))
                    .round()
                    .max(1.0) as u32;
                (w, h)
            }
            (None, None) => {
                return Err(OpsError::InvalidArguments(
                    "specify --width, --height, --scale, or --preset".to_owned(),
                ));
            }
        }
    };

    if target_w == 0
        || target_h == 0
        || target_w > MAX_PREVIEW_DIMENSION
        || target_h > MAX_PREVIEW_DIMENSION
    {
        return Err(OpsError::InvalidArguments(format!(
            "target dimensions {target_w}x{target_h} outside valid range 1..={MAX_PREVIEW_DIMENSION}"
        )));
    }
    validate_dimensions(target_w, target_h)?;
    Ok((target_w, target_h))
}

/// Resize an indexed asset and persist according to `req.output_mode`.
pub fn op_resize(
    db: &mut LibraryDb,
    asset_id: AssetId,
    req: &ResizeRequest,
    trash: &dyn TrashPort,
) -> Result<OpResult, OpsError> {
    let detail = db.get_asset_detail(asset_id, true, false)?;
    let source_path = detail.primary_path.clone();
    let input_bytes = file_len(&source_path)?;
    let decoded = decode_bounded_rgba(&source_path, None)?;
    let (target_w, target_h) = compute_resize_dimensions(decoded.width, decoded.height, req)?;

    let src_img = rgba_to_dynamic(decoded)?;
    let resized = src_img
        .resize_exact(target_w, target_h, req.filter.to_image_filter())
        .to_rgba8();
    let out_rgba = DecodedRgba {
        width: resized.width(),
        height: resized.height(),
        rgba: resized.into_raw(),
    };

    let format = source_convert_format(&detail);
    let encoded = encode_rgba(&out_rgba, format, 90, false)?;

    persist_op_output(
        db,
        &detail,
        "resize",
        format,
        out_rgba.width,
        out_rgba.height,
        input_bytes,
        &encoded,
        None,
        req.output_mode,
        trash,
    )
}

/// Crop an indexed asset to `(x, y, width, height)` with strict canvas bounds validation.
pub fn op_crop(
    db: &mut LibraryDb,
    asset_id: AssetId,
    req: &CropRequest,
    trash: &dyn TrashPort,
) -> Result<OpResult, OpsError> {
    if req.width == 0 || req.height == 0 {
        return Err(OpsError::InvalidArguments(
            "crop width and height must be > 0".to_owned(),
        ));
    }

    let detail = db.get_asset_detail(asset_id, true, false)?;
    let source_path = detail.primary_path.clone();
    let input_bytes = file_len(&source_path)?;
    let decoded = decode_bounded_rgba(&source_path, None)?;

    let end_x = req.x.checked_add(req.width);
    let end_y = req.y.checked_add(req.height);
    let in_bounds = matches!((end_x, end_y), (Some(ex), Some(ey)) if ex <= decoded.width && ey <= decoded.height);
    if !in_bounds {
        return Err(OpsError::CropOutOfBounds {
            x: req.x,
            y: req.y,
            width: req.width,
            height: req.height,
            canvas_w: decoded.width,
            canvas_h: decoded.height,
        });
    }

    let src_img = rgba_to_dynamic(decoded)?;
    let cropped = src_img
        .crop_imm(req.x, req.y, req.width, req.height)
        .to_rgba8();
    let out_rgba = DecodedRgba {
        width: cropped.width(),
        height: cropped.height(),
        rgba: cropped.into_raw(),
    };

    let format = source_convert_format(&detail);
    let encoded = encode_rgba(&out_rgba, format, 90, false)?;

    persist_op_output(
        db,
        &detail,
        "crop",
        format,
        out_rgba.width,
        out_rgba.height,
        input_bytes,
        &encoded,
        None,
        req.output_mode,
        trash,
    )
}

/// Convert an indexed asset to `req.format`, honoring `--quality`, `--strip-metadata`,
/// and the deterministic `--max-kb` YouTube `<= 2 MB` quality auto-solver.
pub fn op_convert(
    db: &mut LibraryDb,
    asset_id: AssetId,
    req: &ConvertRequest,
    trash: &dyn TrashPort,
) -> Result<OpResult, OpsError> {
    if req.quality == 0 || req.quality > 100 {
        return Err(OpsError::InvalidArguments(format!(
            "quality {} must be in 1..=100",
            req.quality
        )));
    }
    if req.max_kb == Some(0) {
        return Err(OpsError::InvalidArguments("max_kb must be > 0".to_owned()));
    }

    let detail = db.get_asset_detail(asset_id, true, false)?;
    let source_path = detail.primary_path.clone();
    let input_bytes = file_len(&source_path)?;
    let decoded = decode_bounded_rgba(&source_path, None)?;

    let (encoded, quality_used) = if let Some(max_kb) = req.max_kb {
        let target_bytes = u64::from(max_kb).saturating_mul(1000);
        solve_max_bytes(&decoded, req.format, target_bytes)?
    } else {
        let bytes = encode_rgba(&decoded, req.format, req.quality, false)?;
        let q = matches!(
            req.format,
            ConvertFormat::Jpg | ConvertFormat::Webp | ConvertFormat::Avif
        )
        .then_some(req.quality);
        (bytes, q)
    };

    persist_op_output(
        db,
        &detail,
        "convert",
        req.format,
        decoded.width,
        decoded.height,
        input_bytes,
        &encoded,
        quality_used,
        req.output_mode,
        trash,
    )
}

/// Deterministic binary-search quality solver targeting `encoded.len() <= target_bytes`.
/// Writes nothing to disk; returns `OpsError::ImpossibleSizeTarget` when no quality fits.
pub fn solve_max_bytes(
    decoded: &DecodedRgba,
    format: ConvertFormat,
    target_bytes: u64,
) -> Result<(Vec<u8>, Option<u8>), OpsError> {
    match format {
        ConvertFormat::Jpg | ConvertFormat::Webp | ConvertFormat::Avif => {
            // Probe lowest quality first so impossible targets fail fast with accurate smallest size.
            let q1 = encode_rgba(decoded, format, 1, true)?;
            if q1.len() as u64 > target_bytes {
                return Err(OpsError::ImpossibleSizeTarget {
                    target_bytes,
                    smallest_bytes: q1.len() as u64,
                });
            }

            let mut best_q = 1_u8;
            let mut best_bytes = q1;
            let mut lo = 2_u8;
            let mut hi = 100_u8;

            while lo <= hi {
                let mid = lo + (hi - lo) / 2;
                let candidate = encode_rgba(decoded, format, mid, true)?;
                if candidate.len() as u64 <= target_bytes {
                    best_q = mid;
                    best_bytes = candidate;
                    if mid == 100 {
                        break;
                    }
                    lo = mid + 1;
                } else {
                    if mid <= 1 {
                        break;
                    }
                    hi = mid - 1;
                }
            }

            Ok((best_bytes, Some(best_q)))
        }
        ConvertFormat::Png | ConvertFormat::Jxl => {
            let bytes = encode_rgba(decoded, format, 100, false)?;
            if bytes.len() as u64 <= target_bytes {
                Ok((bytes, None))
            } else {
                Err(OpsError::ImpossibleSizeTarget {
                    target_bytes,
                    smallest_bytes: bytes.len() as u64,
                })
            }
        }
    }
}

fn encode_rgba(
    decoded: &DecodedRgba,
    format: ConvertFormat,
    quality: u8,
    force_lossy_webp: bool,
) -> Result<Vec<u8>, OpsError> {
    let quality = quality.clamp(1, 100);
    match format {
        ConvertFormat::Png => {
            let img = rgba_to_dynamic(decoded.clone())?;
            let mut out = Vec::new();
            img.write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
                .map_err(|e| OpsError::Encode(format!("PNG: {e}")))?;
            Ok(out)
        }
        ConvertFormat::Jpg => {
            let rgb = rgba_to_dynamic(decoded.clone())?.to_rgb8();
            let mut out = Vec::new();
            let mut encoder = JpegEncoder::new_with_quality(&mut out, quality);
            encoder
                .encode_image(&rgb)
                .map_err(|e| OpsError::Encode(format!("JPEG: {e}")))?;
            Ok(out)
        }
        ConvertFormat::Webp => {
            if !force_lossy_webp && quality == 100 {
                let img = rgba_to_dynamic(decoded.clone())?;
                let mut out = Vec::new();
                img.write_to(&mut Cursor::new(&mut out), ImageFormat::WebP)
                    .map_err(|e| OpsError::Encode(format!("WebP lossless: {e}")))?;
                return Ok(out);
            }
            if decoded.width > craft_webp::MAX_VP8_DIMENSION
                || decoded.height > craft_webp::MAX_VP8_DIMENSION
            {
                return Err(OpsError::Encode(format!(
                    "WebP VP8 dimensions {}x{} exceed {}",
                    decoded.width,
                    decoded.height,
                    craft_webp::MAX_VP8_DIMENSION
                )));
            }
            let params = craft_video::vp8::Vp8Params {
                quality,
                loop_filter: None,
            };
            let vp8 = craft_video::vp8::encode_rgba(
                &decoded.rgba,
                decoded.width,
                decoded.height,
                &params,
            )
            .map_err(|e| OpsError::Encode(format!("WebP VP8: {e:?}")))?;
            let alpha: Vec<u8> = decoded.rgba.iter().skip(3).step_by(4).copied().collect();
            let has_alpha = alpha.iter().any(|&a| a != 255);
            let extras = craft_webp::Extras {
                alpha: has_alpha.then_some(alpha.as_slice()),
                ..Default::default()
            };
            craft_webp::still(decoded.width, decoded.height, &vp8.data, &extras)
                .map_err(|e| OpsError::Encode(format!("WebP container: {e}")))
        }
        ConvertFormat::Jxl => {
            let image_ref = craft_jxl::ImageRef {
                width: decoded.width,
                height: decoded.height,
                layout: craft_jxl::Layout::Rgba,
                samples: craft_jxl::Samples::U8(&decoded.rgba),
            };
            craft_jxl::encode(
                &image_ref,
                craft_jxl::EncodeOptions::default(),
                &craft_jxl::Metadata::default(),
            )
            .map_err(|e| OpsError::Encode(format!("JXL: {e}")))
        }
        ConvertFormat::Avif => encode_avif(decoded, quality),
    }
}

#[cfg(feature = "modern-avif")]
fn encode_avif(decoded: &DecodedRgba, quality: u8) -> Result<Vec<u8>, OpsError> {
    let img =
        craft_image_codecs::Image::from_rgba8(decoded.width, decoded.height, decoded.rgba.clone())
            .map_err(|e| OpsError::Encode(format!("AVIF image: {e}")))?;
    let mut opts = craft_image_codecs::EncodeOptions::default();
    opts.quality = quality;
    craft_image_codecs::encode(&img, craft_image_codecs::Format::Avif, &opts)
        .map_err(|e| OpsError::Encode(format!("AVIF: {e}")))
}

#[cfg(not(feature = "modern-avif"))]
fn encode_avif(_decoded: &DecodedRgba, _quality: u8) -> Result<Vec<u8>, OpsError> {
    Err(OpsError::UnsupportedFormat {
        format: "avif",
        hint: "enable tl-core feature `modern-avif`",
    })
}

#[allow(clippy::too_many_arguments)]
fn persist_op_output(
    db: &mut LibraryDb,
    detail: &AssetDetail,
    operation: &'static str,
    format: ConvertFormat,
    width: u32,
    height: u32,
    input_bytes: u64,
    encoded_bytes: &[u8],
    quality_used: Option<u8>,
    output_mode: OutputMode,
    trash: &dyn TrashPort,
) -> Result<OpResult, OpsError> {
    let folder_abs = folder_abs_path(detail);
    let output_bytes = encoded_bytes.len() as u64;
    let hash = ContentHash::from(blake3::hash(encoded_bytes));
    let blake3_hex = hash.as_hex();
    let rendition_fmt = format.rendition_format();

    match output_mode {
        OutputMode::SiblingRendition => {
            let filename_str = format!("{}.{}", detail.stem, format.extension());
            let output_path = folder_abs.join(&filename_str);
            let source_canon = fs::canonicalize(&detail.primary_path)
                .unwrap_or_else(|_| detail.primary_path.clone());
            let out_canon = fs::canonicalize(&output_path).unwrap_or_else(|_| output_path.clone());
            if out_canon == source_canon {
                return Err(OpsError::WouldOverwriteOriginal(output_path));
            }

            craft_atomic::atomic_write(&output_path, encoded_bytes).map_err(|e| OpsError::Io {
                path: output_path.clone(),
                message: e.to_string(),
            })?;

            let rel_filename = RelFilePath::from_str(&filename_str)
                .map_err(|e| OpsError::InvalidArguments(e.to_string()))?;
            let new_rendition = Rendition {
                filename: rel_filename.clone(),
                format: rendition_fmt,
                role: rendition_fmt.default_role(),
                is_primary: false,
                width: NonZeroU32::new(width),
                height: NonZeroU32::new(height),
                bytes: output_bytes,
                blake3: hash,
            };

            let mut renditions: Vec<Rendition> = detail
                .renditions
                .iter()
                .filter(|r| r.filename != rel_filename)
                .map(rendition_record_to_domain)
                .collect();
            renditions.push(new_rendition);

            let updated_asset = LogicalAsset {
                asset_id: detail.asset_id,
                stem: detail.stem.clone(),
                title: detail.title.clone(),
                stack_id: detail.stack_id,
                variant_label: detail.variant_label.clone(),
                order: detail.stack_order,
                parent_asset_id: detail.parent_asset_id,
                updated_at: Utc::now(),
                tags: detail.tags.clone(),
                custom_fields: detail.custom_fields.clone(),
                agent_notes: detail.agent_notes.clone().unwrap_or_default(),
                renditions,
            };

            let mtimes = collect_rendition_mtimes(&folder_abs, &updated_asset.renditions);
            db.upsert_asset_sidecar(
                detail.root_id,
                &detail.folder,
                &detail.sidecar_rel_path,
                &updated_asset,
                &mtimes,
            )?;
            write_through_asset(db, detail.asset_id)?;

            Ok(OpResult {
                operation,
                source_asset_id: detail.asset_id,
                result_asset_id: detail.asset_id,
                parent_asset_id: detail.parent_asset_id,
                stack_id: detail.stack_id,
                output_mode,
                output_path,
                format,
                width,
                height,
                input_bytes,
                output_bytes,
                quality_used,
                blake3: blake3_hex,
                trashed_original: false,
            })
        }
        OutputMode::NewStackVariant => {
            let (new_stem, variant_label, output_path) =
                next_variant_path(&folder_abs, &detail.stem, format.extension());
            craft_atomic::atomic_write(&output_path, encoded_bytes).map_err(|e| OpsError::Io {
                path: output_path.clone(),
                message: e.to_string(),
            })?;

            let filename_str = format!("{new_stem}.{}", format.extension());
            let rel_filename = RelFilePath::from_str(&filename_str)
                .map_err(|e| OpsError::InvalidArguments(e.to_string()))?;
            let sidecar_rel = RelFilePath::from_str(&format!("{new_stem}.tl.json"))
                .map_err(|e| OpsError::InvalidArguments(e.to_string()))?;
            let sidecar_abs = folder_abs.join(sidecar_rel.as_str());

            let new_asset_id = AssetId::new();
            let new_asset = LogicalAsset {
                asset_id: new_asset_id,
                stem: new_stem,
                title: detail.title.clone(),
                stack_id: None,
                variant_label: Some(variant_label),
                order: None,
                parent_asset_id: Some(detail.asset_id),
                updated_at: Utc::now(),
                tags: Tags::default(),
                custom_fields: CustomFields::default(),
                agent_notes: Vec::new(),
                renditions: vec![Rendition {
                    filename: rel_filename,
                    format: rendition_fmt,
                    role: rendition_fmt.default_role(),
                    is_primary: true,
                    width: NonZeroU32::new(width),
                    height: NonZeroU32::new(height),
                    bytes: output_bytes,
                    blake3: hash,
                }],
            };

            let mut sidecar = Sidecar::Asset(new_asset.clone());
            sidecar.write(&sidecar_abs)?;
            let mtimes = collect_rendition_mtimes(&folder_abs, &new_asset.renditions);
            db.upsert_asset_sidecar(
                detail.root_id,
                &detail.folder,
                &sidecar_rel,
                &new_asset,
                &mtimes,
            )?;

            let stack = if let Some(existing_stack_id) = detail.stack_id {
                add_to_stack(db, existing_stack_id, &[new_asset_id])?
            } else {
                create_stack(
                    db,
                    &[detail.asset_id, new_asset_id],
                    Some(&detail.stem),
                    None,
                    Some(detail.asset_id),
                )?
            };

            Ok(OpResult {
                operation,
                source_asset_id: detail.asset_id,
                result_asset_id: new_asset_id,
                parent_asset_id: Some(detail.asset_id),
                stack_id: Some(stack.stack_id),
                output_mode,
                output_path,
                format,
                width,
                height,
                input_bytes,
                output_bytes,
                quality_used,
                blake3: blake3_hex,
                trashed_original: false,
            })
        }
        OutputMode::Overwrite { use_trash } => {
            let output_path = detail.primary_path.clone();
            let mut trashed = false;
            if use_trash && output_path.exists() {
                trash
                    .trash_file(&output_path)
                    .map_err(|message| OpsError::TrashFailed {
                        path: output_path.clone(),
                        message,
                    })?;
                trashed = true;
            }

            craft_atomic::atomic_write(&output_path, encoded_bytes).map_err(|e| OpsError::Io {
                path: output_path.clone(),
                message: e.to_string(),
            })?;

            let primary_name = output_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            let renditions: Vec<Rendition> = detail
                .renditions
                .iter()
                .map(|r| {
                    let mut dom = rendition_record_to_domain(r);
                    if r.filename.as_str() == primary_name || r.is_primary {
                        dom.format = rendition_fmt;
                        dom.width = NonZeroU32::new(width);
                        dom.height = NonZeroU32::new(height);
                        dom.bytes = output_bytes;
                        dom.blake3 = hash;
                    }
                    dom
                })
                .collect();

            let updated_asset = LogicalAsset {
                asset_id: detail.asset_id,
                stem: detail.stem.clone(),
                title: detail.title.clone(),
                stack_id: detail.stack_id,
                variant_label: detail.variant_label.clone(),
                order: detail.stack_order,
                parent_asset_id: detail.parent_asset_id,
                updated_at: Utc::now(),
                tags: detail.tags.clone(),
                custom_fields: detail.custom_fields.clone(),
                agent_notes: detail.agent_notes.clone().unwrap_or_default(),
                renditions,
            };

            let mtimes = collect_rendition_mtimes(&folder_abs, &updated_asset.renditions);
            db.upsert_asset_sidecar(
                detail.root_id,
                &detail.folder,
                &detail.sidecar_rel_path,
                &updated_asset,
                &mtimes,
            )?;
            write_through_asset(db, detail.asset_id)?;

            Ok(OpResult {
                operation,
                source_asset_id: detail.asset_id,
                result_asset_id: detail.asset_id,
                parent_asset_id: detail.parent_asset_id,
                stack_id: detail.stack_id,
                output_mode,
                output_path,
                format,
                width,
                height,
                input_bytes,
                output_bytes,
                quality_used,
                blake3: blake3_hex,
                trashed_original: trashed,
            })
        }
    }
}

fn next_variant_path(folder_abs: &Path, stem: &str, ext: &str) -> (String, String, PathBuf) {
    let mut n = 2_u32;
    loop {
        let candidate_stem = format!("{stem}_v{n}");
        let candidate_path = folder_abs.join(format!("{candidate_stem}.{ext}"));
        let candidate_sidecar = folder_abs.join(format!("{candidate_stem}.tl.json"));
        if !candidate_path.exists() && !candidate_sidecar.exists() {
            return (candidate_stem, format!("v{n}"), candidate_path);
        }
        n = n.saturating_add(1);
    }
}

fn folder_abs_path(detail: &AssetDetail) -> PathBuf {
    if detail.folder.as_str().is_empty() {
        detail.root_path.clone()
    } else {
        detail.root_path.join(detail.folder.as_str())
    }
}

fn source_convert_format(detail: &AssetDetail) -> ConvertFormat {
    detail
        .renditions
        .iter()
        .find(|r| r.is_primary)
        .or_else(|| detail.renditions.first())
        .map(|r| ConvertFormat::from_rendition_format(r.format))
        .unwrap_or(ConvertFormat::Png)
}

fn rgba_to_dynamic(decoded: DecodedRgba) -> Result<DynamicImage, OpsError> {
    RgbaImage::from_raw(decoded.width, decoded.height, decoded.rgba)
        .map(DynamicImage::ImageRgba8)
        .ok_or_else(|| OpsError::Encode("invalid RGBA buffer length".to_owned()))
}

fn file_len(path: &Path) -> Result<u64, OpsError> {
    fs::metadata(path)
        .map(|m| m.len())
        .map_err(|e| OpsError::Io {
            path: path.to_owned(),
            message: e.to_string(),
        })
}

fn rendition_record_to_domain(r: &crate::storage::RenditionRecord) -> Rendition {
    Rendition {
        filename: r.filename.clone(),
        format: r.format,
        role: r.role,
        is_primary: r.is_primary,
        width: r.width,
        height: r.height,
        bytes: r.bytes,
        blake3: r.blake3,
    }
}

fn collect_rendition_mtimes(
    folder_abs: &Path,
    renditions: &[Rendition],
) -> BTreeMap<RelFilePath, i64> {
    let mut mtimes = BTreeMap::new();
    for r in renditions {
        let abs = folder_abs.join(r.filename.as_str());
        if let Ok(meta) = fs::metadata(&abs)
            && let Ok(modified) = meta.modified()
            && let Ok(dur) = modified.duration_since(UNIX_EPOCH)
        {
            mtimes.insert(r.filename.clone(), dur.as_secs() as i64);
        }
    }
    mtimes
}
