//! Bounded multi-format preview decoding pipeline (Common Raster, Modern Web/HDR,
//! Vector SVG/SVGZ, and Layered `.pcraft`/`.psd`/`.kra`/`.af`) and content-addressed
//! two-tier WebP disk cache (`<blake3>_grid.webp` 512 px, `<blake3>_medium.webp` 1280 px)
//! with deterministic LRU eviction.

use std::collections::HashMap;
use std::fs;
use std::io::{self, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, ImageReader, Limits, RgbaImage};
use thiserror::Error;

use crate::domain::RenditionFormat;

/// Maximum raw file size allowed for preview decoding (64 MiB).
pub const MAX_PREVIEW_SOURCE_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum pixel width or height allowed before rejecting a header bomb.
pub const MAX_PREVIEW_DIMENSION: u32 = 16_384;
/// Maximum total pixels allowed for preview decoding (32 megapixels = 128 MiB RGBA8).
pub const MAX_PREVIEW_PIXELS: u64 = 32 * 1024 * 1024;
/// Maximum decoded pixel allocation budget enforced across decoders (128 MiB).
pub const MAX_PREVIEW_ALLOC_BYTES: u64 = 128 * 1024 * 1024;
/// Maximum uncompressed SVG/SVGZ XML byte budget (8 MiB).
pub const MAX_SVG_UNCOMPRESSED_BYTES: usize = 8 * 1024 * 1024;
/// Maximum SVG XML/reference nesting depth (safe on standard 2–8 MiB Rust worker stacks).
pub const MAX_SVG_TREE_DEPTH: usize = 64;
/// Maximum embedded preview image bytes extracted from layered archives (16 MiB).
pub const MAX_EMBEDDED_PREVIEW_BYTES: usize = 16 * 1024 * 1024;

/// Grid thumbnail long-edge limit (PRD §5.2).
pub const GRID_PREVIEW_MAX_EDGE: u32 = 512;
/// Medium / quick-view / agent vision preview long-edge limit (PRD §5.2).
pub const MEDIUM_PREVIEW_MAX_EDGE: u32 = 1280;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PreviewTier {
    /// Gallery grid tile preview (max 512 px long edge).
    Grid,
    /// Quick-view / agent vision preview (max 1280 px long edge).
    Medium,
}

impl PreviewTier {
    pub const fn max_edge(self) -> u32 {
        match self {
            Self::Grid => GRID_PREVIEW_MAX_EDGE,
            Self::Medium => MEDIUM_PREVIEW_MAX_EDGE,
        }
    }

    /// Encoded WebP limit for this tier, including headroom over raw RGBA8 and framing.
    pub const fn max_encoded_bytes(self) -> u64 {
        let edge = self.max_edge() as u64;
        edge * edge * 8 + 64 * 1024
    }

    pub const fn suffix(self) -> &'static str {
        match self {
            Self::Grid => "grid",
            Self::Medium => "medium",
        }
    }

    pub fn from_max_edge(max_edge: Option<u32>) -> Option<Self> {
        match max_edge {
            Some(edge) if edge <= GRID_PREVIEW_MAX_EDGE => Some(Self::Grid),
            Some(edge) if edge <= MEDIUM_PREVIEW_MAX_EDGE => Some(Self::Medium),
            _ => None,
        }
    }
}

#[derive(Debug, Error, Clone)]
pub enum PreviewError {
    #[error("file not found or unreadable ({path}): {message}")]
    Io { path: PathBuf, message: String },
    #[error("file exceeds {MAX_PREVIEW_SOURCE_BYTES} byte decode budget ({bytes} bytes)")]
    FileTooLarge { bytes: u64 },
    #[error("image dimensions {width}x{height} exceed {MAX_PREVIEW_DIMENSION}px safety limit")]
    DimensionsTooLarge { width: u32, height: u32 },
    #[error("decoded pixel count exceeds safety budget: {0}")]
    BudgetExceeded(String),
    #[error("unsupported format '{format}': {hint}")]
    UnsupportedFormat {
        format: &'static str,
        hint: &'static str,
    },
    #[error("image decode failed: {0}")]
    Decode(String),
    #[error("preview encode failed: {0}")]
    Encode(String),
}

impl PreviewError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Io { .. } => "preview_io",
            Self::FileTooLarge { .. } => "preview_file_too_large",
            Self::DimensionsTooLarge { .. } => "preview_dimensions_too_large",
            Self::BudgetExceeded(_) => "preview_budget_exceeded",
            Self::UnsupportedFormat { .. } => "preview_unsupported_format",
            Self::Decode(_) => "preview_decode_failed",
            Self::Encode(_) => "preview_encode_failed",
        }
    }
}

/// Straight-alpha 8-bit RGBA image buffer produced by the bounded preview pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedRgba {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Result returned from `DiskPreviewCache::get_or_generate`.
#[derive(Debug, Clone)]
pub struct CachedDiskPreview {
    pub path: PathBuf,
    pub decoded: DecodedRgba,
    /// WebP bytes used for this result, from the bounded read or fresh encode.
    pub encoded_webp: Vec<u8>,
    pub cache_hit: bool,
    pub bytes_on_disk: u64,
}

/// Validate dimensions against `MAX_PREVIEW_DIMENSION` and `MAX_PREVIEW_PIXELS`.
pub fn validate_dimensions(width: u32, height: u32) -> Result<(), PreviewError> {
    if width == 0 || height == 0 {
        return Err(PreviewError::Decode("zero-sized image".to_owned()));
    }
    if width > MAX_PREVIEW_DIMENSION || height > MAX_PREVIEW_DIMENSION {
        return Err(PreviewError::DimensionsTooLarge { width, height });
    }
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    if pixels > MAX_PREVIEW_PIXELS {
        return Err(PreviewError::BudgetExceeded(format!(
            "{width}x{height} ({pixels} px) exceeds {MAX_PREVIEW_PIXELS} px limit"
        )));
    }
    Ok(())
}

/// Compute BLAKE3 content hash of a file in streaming chunks.
pub fn hash_file_blake3(path: &Path) -> Result<String, PreviewError> {
    let mut file = fs::File::open(path).map_err(|e| PreviewError::Io {
        path: path.to_owned(),
        message: e.to_string(),
    })?;
    let mut hasher = blake3::Hasher::new();
    std::io::copy(&mut file, &mut hasher).map_err(|e| PreviewError::Io {
        path: path.to_owned(),
        message: e.to_string(),
    })?;
    Ok(hasher.finalize().to_hex().to_string())
}

/// Hash a preview source without reading through an oversized file.
pub fn hash_preview_source(path: &Path) -> Result<String, PreviewError> {
    let mut hasher = blake3::Hasher::new();
    copy_preview_file(path, MAX_PREVIEW_SOURCE_BYTES, &mut hasher)?;
    Ok(hasher.finalize().to_hex().to_string())
}

fn copy_preview_file(path: &Path, max_bytes: u64, output: impl Write) -> Result<(), PreviewError> {
    let io_error = |error: io::Error| PreviewError::Io {
        path: path.to_owned(),
        message: error.to_string(),
    };
    let file = fs::File::open(path).map_err(io_error)?;
    check_preview_file_size(file.metadata().map_err(io_error)?.len(), max_bytes)?;
    let bytes = copy_with_size_probe(file, output, max_bytes).map_err(io_error)?;
    check_preview_file_size(bytes, max_bytes)
}

fn check_preview_file_size(bytes: u64, max_bytes: u64) -> Result<(), PreviewError> {
    if bytes <= max_bytes {
        return Ok(());
    }
    if max_bytes == MAX_PREVIEW_SOURCE_BYTES {
        return Err(PreviewError::FileTooLarge { bytes });
    }
    Err(PreviewError::BudgetExceeded(format!(
        "cached preview exceeds {max_bytes} byte budget ({bytes} bytes)"
    )))
}

/// Copy at most the budget and read one extra byte to detect growth without storing it.
fn copy_with_size_probe(
    mut input: impl Read,
    mut output: impl Write,
    max_bytes: u64,
) -> io::Result<u64> {
    let copied = io::copy(&mut input.by_ref().take(max_bytes), &mut output)?;
    if copied < max_bytes {
        return Ok(copied);
    }
    let extra = io::copy(&mut input.take(1), &mut io::sink())?;
    Ok(copied + extra)
}

/// Decode any supported ThumbLib format (Common Raster, Modern Web/HDR, Vector SVG/SVGZ,
/// or Layered `.pcraft`/`.psd`/`.kra`/`.af`) into straight RGBA8 with strict file-size,
/// pixel-dimension, decompression, and memory budgets. Never panics on corrupt or hostile inputs.
pub fn decode_bounded_rgba(
    path: &Path,
    max_edge: Option<u32>,
) -> Result<DecodedRgba, PreviewError> {
    let mut bytes = Vec::new();
    copy_preview_file(path, MAX_PREVIEW_SOURCE_BYTES, &mut bytes)?;
    if bytes.is_empty() {
        return Err(PreviewError::Decode("empty (0-byte) image file".to_owned()));
    }

    let format = path
        .extension()
        .and_then(|ext| ext.to_str())
        .and_then(RenditionFormat::from_extension);

    decode_bounded_rgba_bytes(&bytes, format, max_edge)
}

/// Decode in-memory image bytes with strict budgets.
pub fn decode_bounded_rgba_bytes(
    bytes: &[u8],
    format_hint: Option<RenditionFormat>,
    max_edge: Option<u32>,
) -> Result<DecodedRgba, PreviewError> {
    if bytes.is_empty() {
        return Err(PreviewError::Decode(
            "empty (0-byte) image input".to_owned(),
        ));
    }
    if bytes.len() as u64 > MAX_PREVIEW_SOURCE_BYTES {
        return Err(PreviewError::FileTooLarge {
            bytes: bytes.len() as u64,
        });
    }

    let decoded = match format_hint {
        Some(RenditionFormat::Svg | RenditionFormat::Svgz) => decode_svg_bounded(bytes, max_edge)?,
        Some(RenditionFormat::Jxl) => decode_jxl_bounded(bytes)?,
        Some(RenditionFormat::Heif) => decode_heif_bounded(bytes)?,
        Some(RenditionFormat::Avif) => decode_avif_bounded(bytes)?,
        Some(RenditionFormat::Pcraft) => decode_pcraft_bounded(bytes)?,
        Some(RenditionFormat::Psd) => decode_psd_bounded(bytes)?,
        Some(RenditionFormat::Kra) => decode_kra_bounded(bytes)?,
        Some(RenditionFormat::Af) => decode_affinity_bounded(bytes)?,
        Some(
            RenditionFormat::Png
            | RenditionFormat::Jpg
            | RenditionFormat::Gif
            | RenditionFormat::Bmp
            | RenditionFormat::Tiff
            | RenditionFormat::Tga
            | RenditionFormat::Ico
            | RenditionFormat::Webp,
        ) => decode_raster_bytes(bytes, format_hint, MAX_PREVIEW_DIMENSION)?,
        None => decode_sniffed_bytes(bytes, max_edge)?,
    };

    Ok(resize_if_needed(decoded, max_edge))
}

fn decode_sniffed_bytes(bytes: &[u8], max_edge: Option<u32>) -> Result<DecodedRgba, PreviewError> {
    if craft_doc::sniff(bytes) == Some(craft_doc::Kind::PhotoCraft) {
        return decode_pcraft_bounded(bytes);
    }
    if craft_kra::is_kra(bytes) {
        return decode_kra_bounded(bytes);
    }
    if bytes.starts_with(b"8BPS") {
        return decode_psd_bounded(bytes);
    }
    if bytes.starts_with(b"\x00\xFFKA") {
        return decode_affinity_bounded(bytes);
    }
    if bytes.starts_with(&[0xFF, 0x0A])
        || bytes.starts_with(&[
            0x00, 0x00, 0x00, 0x0C, b'J', b'X', b'L', b' ', 0x0D, 0x0A, 0x87, 0x0A,
        ])
    {
        return decode_jxl_bounded(bytes);
    }
    if bytes.starts_with(&[0x1F, 0x8B]) || bytes.trim_ascii_start().starts_with(b"<svg") {
        return decode_svg_bounded(bytes, max_edge);
    }
    decode_raster_bytes(bytes, None, MAX_PREVIEW_DIMENSION)
}

fn decode_raster_bytes(
    bytes: &[u8],
    format_hint: Option<RenditionFormat>,
    max_edge: u32,
) -> Result<DecodedRgba, PreviewError> {
    let reader = if let Some(fmt) = format_hint.and_then(to_image_format) {
        // Verify guessed format agrees with magic bytes when possible to reject polyglots.
        let guessed = ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| PreviewError::Decode(e.to_string()))?;
        if let Some(detected) = guessed.format()
            && detected != fmt
        {
            return Err(PreviewError::Decode(format!(
                "polyglot/format mismatch: expected {fmt:?} but header matched {detected:?}"
            )));
        }
        ImageReader::with_format(Cursor::new(bytes), fmt)
    } else {
        ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| PreviewError::Decode(e.to_string()))?
    };

    let mut dim_reader = reader;
    dim_reader.limits(strict_image_limits(max_edge));
    let (w, h) = dim_reader
        .into_dimensions()
        .map_err(|e| PreviewError::Decode(e.to_string()))?;
    validate_dimensions(w, h)?;

    let mut decode_reader = if let Some(fmt) = format_hint.and_then(to_image_format) {
        ImageReader::with_format(Cursor::new(bytes), fmt)
    } else {
        ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| PreviewError::Decode(e.to_string()))?
    };
    decode_reader.limits(strict_image_limits(max_edge));

    let img = decode_reader
        .decode()
        .map_err(|e| PreviewError::Decode(e.to_string()))?;
    let rgba = img.to_rgba8();
    Ok(DecodedRgba {
        width: rgba.width(),
        height: rgba.height(),
        rgba: rgba.into_raw(),
    })
}

fn strict_image_limits(max_edge: u32) -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(max_edge);
    limits.max_image_height = Some(max_edge);
    limits.max_alloc = Some(MAX_PREVIEW_ALLOC_BYTES);
    limits
}

fn to_image_format(format: RenditionFormat) -> Option<ImageFormat> {
    match format {
        RenditionFormat::Png => Some(ImageFormat::Png),
        RenditionFormat::Jpg => Some(ImageFormat::Jpeg),
        RenditionFormat::Gif => Some(ImageFormat::Gif),
        RenditionFormat::Bmp => Some(ImageFormat::Bmp),
        RenditionFormat::Tiff => Some(ImageFormat::Tiff),
        RenditionFormat::Tga => Some(ImageFormat::Tga),
        RenditionFormat::Ico => Some(ImageFormat::Ico),
        RenditionFormat::Webp => Some(ImageFormat::WebP),
        _ => None,
    }
}

fn decode_jxl_bounded(bytes: &[u8]) -> Result<DecodedRgba, PreviewError> {
    let limits = craft_jxl::DecodeLimits {
        max_pixels: MAX_PREVIEW_PIXELS,
        max_tracked_bytes: Some(MAX_PREVIEW_ALLOC_BYTES),
        max_input_bytes: MAX_PREVIEW_SOURCE_BYTES as usize,
    };
    let decoded =
        craft_jxl::decode(bytes, limits).map_err(|e| PreviewError::Decode(format!("JXL: {e}")))?;
    validate_dimensions(decoded.width, decoded.height)?;

    let pixel_count = (decoded.width as usize).saturating_mul(decoded.height as usize);
    let mut rgba = Vec::with_capacity(pixel_count.saturating_mul(4));
    let channels = decoded.layout.channels();
    if decoded.pixels.len() < pixel_count.saturating_mul(channels) {
        return Err(PreviewError::Decode(
            "JXL decoded pixel buffer shorter than dimensions".to_owned(),
        ));
    }

    for px in decoded.pixels.chunks_exact(channels).take(pixel_count) {
        match decoded.layout {
            craft_jxl::Layout::Gray => {
                let g = f32_to_u8(px[0]);
                rgba.extend_from_slice(&[g, g, g, 255]);
            }
            craft_jxl::Layout::GrayAlpha => {
                let g = f32_to_u8(px[0]);
                let a = f32_to_u8(px[1]);
                rgba.extend_from_slice(&[g, g, g, a]);
            }
            craft_jxl::Layout::Rgb => {
                rgba.extend_from_slice(&[
                    f32_to_u8(px[0]),
                    f32_to_u8(px[1]),
                    f32_to_u8(px[2]),
                    255,
                ]);
            }
            craft_jxl::Layout::Rgba => {
                rgba.extend_from_slice(&[
                    f32_to_u8(px[0]),
                    f32_to_u8(px[1]),
                    f32_to_u8(px[2]),
                    f32_to_u8(px[3]),
                ]);
            }
        }
    }

    Ok(DecodedRgba {
        width: decoded.width,
        height: decoded.height,
        rgba,
    })
}

fn f32_to_u8(sample: f32) -> u8 {
    if !sample.is_finite() {
        return 0;
    }
    (sample.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[cfg(feature = "modern-heif")]
fn decode_heif_bounded(bytes: &[u8]) -> Result<DecodedRgba, PreviewError> {
    let info =
        craft_heif::probe(bytes).map_err(|e| PreviewError::Decode(format!("HEIF probe: {e}")))?;
    validate_dimensions(info.width, info.height)?;

    let options = craft_heif::Options {
        max_pixels: MAX_PREVIEW_PIXELS,
        ..Default::default()
    };
    let decoded = craft_heif::decode(bytes, &options)
        .map_err(|e| PreviewError::Decode(format!("HEIF decode: {e}")))?;
    validate_dimensions(decoded.width, decoded.height)?;

    let max_val = ((1_u32 << u32::from(decoded.bit_depth.clamp(8, 16))) - 1) as f32;
    let channels = if decoded.has_alpha { 4 } else { 3 };
    let pixel_count = (decoded.width as usize).saturating_mul(decoded.height as usize);
    let mut rgba = Vec::with_capacity(pixel_count.saturating_mul(4));
    for px in decoded.data.chunks_exact(channels).take(pixel_count) {
        let r = ((f32::from(px[0]) / max_val) * 255.0)
            .round()
            .clamp(0.0, 255.0) as u8;
        let g = ((f32::from(px[1]) / max_val) * 255.0)
            .round()
            .clamp(0.0, 255.0) as u8;
        let b = ((f32::from(px[2]) / max_val) * 255.0)
            .round()
            .clamp(0.0, 255.0) as u8;
        let a = if channels == 4 {
            ((f32::from(px[3]) / max_val) * 255.0)
                .round()
                .clamp(0.0, 255.0) as u8
        } else {
            255
        };
        rgba.extend_from_slice(&[r, g, b, a]);
    }
    Ok(DecodedRgba {
        width: decoded.width,
        height: decoded.height,
        rgba,
    })
}

#[cfg(not(feature = "modern-heif"))]
fn decode_heif_bounded(_bytes: &[u8]) -> Result<DecodedRgba, PreviewError> {
    Err(PreviewError::UnsupportedFormat {
        format: "heif",
        hint: "enable tl-core feature `modern-heif`",
    })
}

#[cfg(feature = "modern-avif")]
fn decode_avif_bounded(bytes: &[u8]) -> Result<DecodedRgba, PreviewError> {
    let mut limits = craft_image_codecs::Limits::default();
    limits.max_width = MAX_PREVIEW_DIMENSION;
    limits.max_height = MAX_PREVIEW_DIMENSION;
    limits.max_pixels = MAX_PREVIEW_PIXELS;
    limits.max_bytes = MAX_PREVIEW_ALLOC_BYTES as usize;
    let img = craft_image_codecs::decode_with_limits(bytes, &limits)
        .map_err(|e| PreviewError::Decode(format!("AVIF: {e}")))?;
    validate_dimensions(img.width, img.height)?;
    let rgba = img.to_rgba8();
    Ok(DecodedRgba {
        width: img.width,
        height: img.height,
        rgba,
    })
}

#[cfg(not(feature = "modern-avif"))]
fn decode_avif_bounded(_bytes: &[u8]) -> Result<DecodedRgba, PreviewError> {
    Err(PreviewError::UnsupportedFormat {
        format: "avif",
        hint: "enable tl-core feature `modern-avif`",
    })
}

fn decode_svg_bounded(bytes: &[u8], max_edge: Option<u32>) -> Result<DecodedRgba, PreviewError> {
    let limits = craft_svg::tree::Limits {
        bytes: MAX_SVG_UNCOMPRESSED_BYTES,
        depth: MAX_SVG_TREE_DEPTH,
        tree_depth: MAX_SVG_TREE_DEPTH,
        allow_dtd: false,
        refuse_entity_markup: true,
        ..Default::default()
    };

    let options = craft_svg::tree::usvg::Options::default();
    let tree = craft_svg::tree::parse(bytes, &limits, &options)
        .map_err(|e| PreviewError::Decode(format!("SVG: {e}")))?;

    let size = tree.size();
    let src_w = size.width();
    let src_h = size.height();
    if !src_w.is_finite() || !src_h.is_finite() || src_w <= 0.0 || src_h <= 0.0 {
        return Err(PreviewError::Decode(
            "SVG has non-positive canvas size".to_owned(),
        ));
    }

    let target_edge = max_edge
        .unwrap_or(MEDIUM_PREVIEW_MAX_EDGE)
        .min(MAX_PREVIEW_DIMENSION);
    let long_edge = src_w.max(src_h);
    let scale = if long_edge > target_edge as f32 {
        target_edge as f32 / long_edge
    } else {
        1.0
    };
    let out_w = (src_w * scale)
        .round()
        .clamp(1.0, MAX_PREVIEW_DIMENSION as f32) as u32;
    let out_h = (src_h * scale)
        .round()
        .clamp(1.0, MAX_PREVIEW_DIMENSION as f32) as u32;
    validate_dimensions(out_w, out_h)?;

    let transform =
        craft_svg::tree::usvg::Transform::from_scale(out_w as f32 / src_w, out_h as f32 / src_h);
    let pixmap =
        craft_svg::tree::draw::render(&tree, transform, out_w, out_h, 0, MAX_PREVIEW_ALLOC_BYTES)
            .map_err(|e| PreviewError::BudgetExceeded(format!("SVG render refused: {e:?}")))?;

    // tiny_skia stores premultiplied RGBA; convert to straight RGBA8.
    let mut rgba = Vec::with_capacity(
        (out_w as usize)
            .saturating_mul(out_h as usize)
            .saturating_mul(4),
    );
    for px in pixmap.data().chunks_exact(4) {
        let a = px[3];
        if a == 0 {
            rgba.extend_from_slice(&[0, 0, 0, 0]);
        } else if a == 255 {
            rgba.extend_from_slice(px);
        } else {
            let af = f32::from(a) / 255.0;
            let r = (f32::from(px[0]) / af).round().clamp(0.0, 255.0) as u8;
            let g = (f32::from(px[1]) / af).round().clamp(0.0, 255.0) as u8;
            let b = (f32::from(px[2]) / af).round().clamp(0.0, 255.0) as u8;
            rgba.extend_from_slice(&[r, g, b, a]);
        }
    }

    Ok(DecodedRgba {
        width: out_w,
        height: out_h,
        rgba,
    })
}

fn decode_pcraft_bounded(bytes: &[u8]) -> Result<DecodedRgba, PreviewError> {
    let mut limits = craft_doc::Limits::default();
    limits.max_entry = MAX_EMBEDDED_PREVIEW_BYTES as u64;
    let rendition = craft_doc::rendition(bytes, craft_doc::RenditionKind::Composite, &limits)
        .map_err(|e| PreviewError::Decode(format!("PhotoCraft (.pcraft): {e}")))?
        .or(
            craft_doc::rendition(bytes, craft_doc::RenditionKind::Thumbnail, &limits).map_err(
                |e| PreviewError::Decode(format!("PhotoCraft (.pcraft) thumbnail: {e}")),
            )?,
        )
        .ok_or_else(|| {
            PreviewError::Decode(
                "PhotoCraft (.pcraft) document contains no embedded preview".to_owned(),
            )
        })?;
    decode_raster_bytes(&rendition.bytes, None, MAX_PREVIEW_DIMENSION)
}

fn decode_psd_bounded(bytes: &[u8]) -> Result<DecodedRgba, PreviewError> {
    let psd = craft_psd::PsdFile::from_bytes(bytes)
        .map_err(|e| PreviewError::Decode(format!("PSD: {e}")))?;
    validate_dimensions(psd.header.width, psd.header.height)?;
    let composite = psd
        .composite_rgba8()
        .map_err(|e| PreviewError::Decode(format!("PSD composite: {e}")))?;
    validate_dimensions(composite.width, composite.height)?;
    Ok(DecodedRgba {
        width: composite.width,
        height: composite.height,
        rgba: composite.data,
    })
}

fn decode_kra_bounded(bytes: &[u8]) -> Result<DecodedRgba, PreviewError> {
    let mut archive = craft_kra::Archive::open(bytes)
        .map_err(|e| PreviewError::Decode(format!("Krita (.kra): {e}")))?;
    let merged = archive
        .merged_image()
        .map_err(|e| PreviewError::Decode(format!("Krita (.kra) mergedimage: {e}")))?;
    let png_bytes = match merged {
        Some(data) => data,
        None => archive
            .entry("preview.png", MAX_EMBEDDED_PREVIEW_BYTES)
            .map_err(|e| PreviewError::Decode(format!("Krita (.kra) preview.png: {e}")))?
            .ok_or_else(|| {
                PreviewError::Decode(
                    "Krita (.kra) archive contains neither mergedimage.png nor preview.png"
                        .to_owned(),
                )
            })?,
    };
    decode_raster_bytes(
        &png_bytes,
        Some(RenditionFormat::Png),
        MAX_PREVIEW_DIMENSION,
    )
}

fn decode_affinity_bounded(bytes: &[u8]) -> Result<DecodedRgba, PreviewError> {
    let preview = craft_affinity::preview(bytes)
        .map_err(|e| PreviewError::Decode(format!("Affinity (.af): {e}")))?;
    validate_dimensions(preview.width, preview.height)?;
    decode_raster_bytes(
        preview.png,
        Some(RenditionFormat::Png),
        MAX_PREVIEW_DIMENSION,
    )
}

fn resize_if_needed(decoded: DecodedRgba, max_edge: Option<u32>) -> DecodedRgba {
    let Some(edge) = max_edge else {
        return decoded;
    };
    if edge == 0 || (decoded.width <= edge && decoded.height <= edge) {
        return decoded;
    }
    let Some(img) = RgbaImage::from_raw(decoded.width, decoded.height, decoded.rgba.clone()) else {
        return decoded;
    };
    let resized = DynamicImage::ImageRgba8(img)
        .resize(edge, edge, FilterType::Triangle)
        .to_rgba8();
    DecodedRgba {
        width: resized.width(),
        height: resized.height(),
        rgba: resized.into_raw(),
    }
}

/// Encode straight RGBA8 pixels to WebP bytes (pure-Rust lossless WebP).
pub fn encode_webp_bytes(decoded: &DecodedRgba) -> Result<Vec<u8>, PreviewError> {
    let img = RgbaImage::from_raw(decoded.width, decoded.height, decoded.rgba.clone())
        .ok_or_else(|| PreviewError::Encode("invalid RGBA buffer length".to_owned()))?;
    let mut out = Vec::new();
    DynamicImage::ImageRgba8(img)
        .write_to(&mut Cursor::new(&mut out), ImageFormat::WebP)
        .map_err(|e| PreviewError::Encode(e.to_string()))?;
    Ok(out)
}

#[derive(Debug, Default)]
struct LruIndex {
    entries: HashMap<PathBuf, LruMeta>,
    total_bytes: u64,
    next_seq: u64,
}

#[derive(Debug, Clone, Copy)]
struct LruMeta {
    bytes: u64,
    access_seq: u64,
}

impl LruIndex {
    fn seed_from_dir(dir: &Path) -> Self {
        let mut items: Vec<(u128, PathBuf, u64)> = Vec::new();
        if let Ok(read_dir) = fs::read_dir(dir) {
            for entry in read_dir.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("webp") {
                    continue;
                }
                if let Ok(meta) = entry.metadata()
                    && meta.is_file()
                {
                    let mtime_ns = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_nanos())
                        .unwrap_or(0);
                    items.push((mtime_ns, path, meta.len()));
                }
            }
        }
        items.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let mut index = Self::default();
        for (_mtime, path, bytes) in items {
            index.record_access(path, bytes);
        }
        index
    }

    fn record_access(&mut self, path: PathBuf, bytes: u64) {
        self.next_seq = self.next_seq.saturating_add(1);
        let seq = self.next_seq;
        if let Some(prev) = self.entries.insert(
            path,
            LruMeta {
                bytes,
                access_seq: seq,
            },
        ) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.bytes);
        }
        self.total_bytes = self.total_bytes.saturating_add(bytes);
    }

    fn remove(&mut self, path: &Path) {
        if let Some(prev) = self.entries.remove(path) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.bytes);
        }
    }

    fn evict_over_quota(&mut self, quota_bytes: u64, protected: Option<&Path>) -> Vec<PathBuf> {
        let mut evicted = Vec::new();
        while self.total_bytes > quota_bytes {
            let candidate = self
                .entries
                .iter()
                .filter(|(p, _)| protected.is_none_or(|prot| p.as_path() != prot))
                .min_by_key(|(_, meta)| meta.access_seq)
                .map(|(p, _)| p.clone());
            let Some(victim) = candidate else {
                break;
            };
            if let Some(meta) = self.entries.remove(&victim) {
                self.total_bytes = self.total_bytes.saturating_sub(meta.bytes);
                let _ = fs::remove_file(&victim);
                evicted.push(victim);
            }
        }
        evicted
    }
}

/// Content-addressed two-tier WebP preview disk cache (`<cache_dir>/previews/`)
/// with atomic `craft-atomic` writes and deterministic LRU quota eviction.
pub struct DiskPreviewCache {
    dir: PathBuf,
    quota_bytes: u64,
    index: Mutex<LruIndex>,
}

impl DiskPreviewCache {
    pub fn new(previews_dir: PathBuf, quota_bytes: u64) -> Self {
        let index = LruIndex::seed_from_dir(&previews_dir);
        Self {
            dir: previews_dir,
            quota_bytes,
            index: Mutex::new(index),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn quota_bytes(&self) -> u64 {
        self.quota_bytes
    }

    pub fn cache_path(&self, blake3_hex: &str, tier: PreviewTier) -> PathBuf {
        self.dir
            .join(format!("{blake3_hex}_{}.webp", tier.suffix()))
    }

    pub fn total_bytes(&self) -> u64 {
        self.index.lock().map(|g| g.total_bytes).unwrap_or(0)
    }

    pub fn entry_count(&self) -> usize {
        self.index.lock().map(|g| g.entries.len()).unwrap_or(0)
    }

    /// Remove cached previews for a content hash (both `grid` and `medium` tiers).
    pub fn invalidate_hash(&self, blake3_hex: &str) {
        for tier in [PreviewTier::Grid, PreviewTier::Medium] {
            let path = self.cache_path(blake3_hex, tier);
            let _ = fs::remove_file(&path);
            if let Ok(mut guard) = self.index.lock() {
                guard.remove(&path);
            }
        }
    }

    /// Fetch an existing `<blake3>_<tier>.webp` preview from disk or decode, encode,
    /// atomically write via `craft-atomic`, and enforce the LRU byte quota.
    pub fn get_or_generate(
        &self,
        source_path: &Path,
        blake3_hex: &str,
        tier: PreviewTier,
    ) -> Result<CachedDiskPreview, PreviewError> {
        let target = self.cache_path(blake3_hex, tier);
        let max_bytes = tier.max_encoded_bytes();
        let mut cached_bytes = Vec::new();
        if copy_preview_file(&target, max_bytes, &mut cached_bytes).is_ok()
            && let Ok(decoded) =
                decode_raster_bytes(&cached_bytes, Some(RenditionFormat::Webp), tier.max_edge())
        {
            let size = cached_bytes.len() as u64;
            if let Ok(mut guard) = self.index.lock() {
                guard.record_access(target.clone(), size);
            }
            return Ok(CachedDiskPreview {
                path: target,
                decoded,
                encoded_webp: cached_bytes,
                cache_hit: true,
                bytes_on_disk: size,
            });
        }

        drop(cached_bytes);
        let decoded = decode_bounded_rgba(source_path, Some(tier.max_edge()))?;
        let webp_bytes = encode_webp_bytes(&decoded)?;
        let size = webp_bytes.len() as u64;
        check_preview_file_size(size, max_bytes)?;

        fs::create_dir_all(&self.dir).map_err(|e| PreviewError::Io {
            path: self.dir.clone(),
            message: e.to_string(),
        })?;
        craft_atomic::atomic_write(&target, &webp_bytes).map_err(|e| PreviewError::Io {
            path: target.clone(),
            message: e.to_string(),
        })?;

        if let Ok(mut guard) = self.index.lock() {
            guard.record_access(target.clone(), size);
            guard.evict_over_quota(self.quota_bytes, Some(&target));
        }

        Ok(CachedDiskPreview {
            path: target,
            decoded,
            encoded_webp: webp_bytes,
            cache_hit: false,
            bytes_on_disk: size,
        })
    }

    /// Convenience helper that computes the file's BLAKE3 hash before querying/populating the cache.
    pub fn get_or_generate_for_path(
        &self,
        source_path: &Path,
        tier: PreviewTier,
    ) -> Result<CachedDiskPreview, PreviewError> {
        let hash = hash_preview_source(source_path)?;
        self.get_or_generate(source_path, &hash, tier)
    }
}

#[cfg(test)]
mod tests {
    use super::copy_with_size_probe;
    use std::io::Cursor;

    #[test]
    fn preview_copy_stores_only_the_budget_and_probes_one_extra_byte() {
        for (input, expected_count, expected_stored) in [
            (b"ab".as_slice(), 2, b"ab".as_slice()),
            (b"abc".as_slice(), 3, b"abc".as_slice()),
            (b"abcdef".as_slice(), 4, b"abc".as_slice()),
        ] {
            let mut reader = Cursor::new(input);
            let mut output = Vec::new();

            let count = copy_with_size_probe(&mut reader, &mut output, 3).expect("read");
            assert_eq!(count, expected_count);
            assert_eq!(reader.position(), expected_count);
            assert_eq!(output, expected_stored);
        }
    }
}
