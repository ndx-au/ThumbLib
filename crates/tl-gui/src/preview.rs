//! Bounded Common Raster preview decoder (`image` crate with explicit byte/dimension limits),
//! bounded background worker pool (`max(1, num_cpus - 1)`), and LRU `egui::TextureHandle` cache.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use egui::{ColorImage, Context, TextureHandle, TextureOptions};
use image::imageops::FilterType;
use image::{ImageReader, Limits};
use thiserror::Error;

/// Maximum raw file size allowed for preview decoding (64 MiB).
pub const MAX_PREVIEW_SOURCE_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum pixel width or height allowed before rejecting a header bomb.
pub const MAX_PREVIEW_DIMENSION: u32 = 16_384;
/// Maximum decoded pixel allocation budget enforced via `image::Limits` (128 MiB).
pub const MAX_PREVIEW_ALLOC_BYTES: u64 = 128 * 1024 * 1024;
/// Default grid thumbnail long-edge limit (PRD §5.2).
pub const GRID_PREVIEW_MAX_EDGE: u32 = 512;
/// Default in-memory LRU texture capacity.
pub const DEFAULT_TEXTURE_LRU_CAPACITY: usize = 256;

#[derive(Debug, Error, Clone)]
pub enum PreviewError {
    #[error("file not found or unreadable ({path}): {message}")]
    Io { path: PathBuf, message: String },
    #[error("file exceeds {MAX_PREVIEW_SOURCE_BYTES} byte decode budget ({bytes} bytes)")]
    FileTooLarge { bytes: u64 },
    #[error("image dimensions {width}x{height} exceed {MAX_PREVIEW_DIMENSION}px safety limit")]
    DimensionsTooLarge { width: u32, height: u32 },
    #[error("image decode failed: {0}")]
    Decode(String),
}

#[derive(Debug, Clone)]
pub struct DecodedRgba {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Decode a Common Raster image (PNG, JPEG, GIF, BMP, TIFF, TGA, ICO, WebP) with strict
/// file-size, pixel-dimension, and memory-allocation budgets. Never panics on corrupt or
/// hostile inputs.
pub fn decode_bounded_rgba(
    path: &Path,
    max_edge: Option<u32>,
) -> Result<DecodedRgba, PreviewError> {
    let meta = fs::metadata(path).map_err(|e| PreviewError::Io {
        path: path.to_owned(),
        message: e.to_string(),
    })?;
    if meta.len() == 0 {
        return Err(PreviewError::Decode("empty (0-byte) image file".to_owned()));
    }
    if meta.len() > MAX_PREVIEW_SOURCE_BYTES {
        return Err(PreviewError::FileTooLarge { bytes: meta.len() });
    }

    let mut reader = ImageReader::open(path)
        .map_err(|e| PreviewError::Io {
            path: path.to_owned(),
            message: e.to_string(),
        })?
        .with_guessed_format()
        .map_err(|e| PreviewError::Decode(e.to_string()))?;

    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_PREVIEW_DIMENSION);
    limits.max_image_height = Some(MAX_PREVIEW_DIMENSION);
    limits.max_alloc = Some(MAX_PREVIEW_ALLOC_BYTES);
    reader.limits(limits);

    let (w, h) = reader
        .into_dimensions()
        .map_err(|e| PreviewError::Decode(e.to_string()))?;
    if w == 0 || h == 0 {
        return Err(PreviewError::Decode("zero-sized image".to_owned()));
    }
    if w > MAX_PREVIEW_DIMENSION || h > MAX_PREVIEW_DIMENSION {
        return Err(PreviewError::DimensionsTooLarge {
            width: w,
            height: h,
        });
    }

    // Re-open with the same strict limits to decode pixels cleanly.
    let mut reader = ImageReader::open(path)
        .map_err(|e| PreviewError::Io {
            path: path.to_owned(),
            message: e.to_string(),
        })?
        .with_guessed_format()
        .map_err(|e| PreviewError::Decode(e.to_string()))?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_PREVIEW_DIMENSION);
    limits.max_image_height = Some(MAX_PREVIEW_DIMENSION);
    limits.max_alloc = Some(MAX_PREVIEW_ALLOC_BYTES);
    reader.limits(limits);

    let img = reader
        .decode()
        .map_err(|e| PreviewError::Decode(e.to_string()))?;
    let resized = match max_edge {
        Some(edge) if img.width() > edge || img.height() > edge => {
            img.resize(edge, edge, FilterType::Triangle)
        }
        _ => img,
    };
    let rgba = resized.to_rgba8();
    Ok(DecodedRgba {
        width: rgba.width(),
        height: rgba.height(),
        rgba: rgba.into_raw(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PreviewKey {
    pub path: PathBuf,
    pub max_edge: Option<u32>,
}

struct DecodeJob {
    key: PreviewKey,
}

struct DecodeResult {
    key: PreviewKey,
    outcome: Result<DecodedRgba, PreviewError>,
}

/// Cached GPU texture state for a `(path, max_edge)` preview entry.
pub enum CachedPreview {
    Loading,
    Ready {
        texture: TextureHandle,
        width: u32,
        height: u32,
    },
    Failed(String),
}

/// Bounded worker pool (`max(1, num_cpus - 1)`) + in-memory LRU texture cache.
pub struct PreviewCache {
    worker_count: usize,
    job_tx: Option<Sender<DecodeJob>>,
    result_rx: Receiver<DecodeResult>,
    _workers: Vec<JoinHandle<()>>,
    entries: HashMap<PreviewKey, CachedPreview>,
    lru_order: VecDeque<PreviewKey>,
    in_flight: HashSet<PreviewKey>,
    capacity: usize,
    total_enqueued: usize,
    total_decoded: usize,
}

impl Default for PreviewCache {
    fn default() -> Self {
        Self::new(DEFAULT_TEXTURE_LRU_CAPACITY)
    }
}

impl PreviewCache {
    /// Create a preview cache with `max(1, num_cpus - 1)` background worker threads.
    pub fn new(capacity: usize) -> Self {
        let worker_count = thread::available_parallelism()
            .map(|n| n.get().saturating_sub(1).max(1))
            .unwrap_or(1);
        Self::with_workers(capacity.max(8), worker_count)
    }

    pub fn with_workers(capacity: usize, worker_count: usize) -> Self {
        let worker_count = worker_count.max(1);
        let (job_tx, job_rx) = mpsc::channel::<DecodeJob>();
        let (result_tx, result_rx) = mpsc::channel::<DecodeResult>();
        let shared_rx = Arc::new(Mutex::new(job_rx));

        let mut workers = Vec::with_capacity(worker_count);
        for idx in 0..worker_count {
            let rx = Arc::clone(&shared_rx);
            let tx = result_tx.clone();
            if let Ok(handle) = thread::Builder::new()
                .name(format!("tl-preview-{idx}"))
                .spawn(move || {
                    loop {
                        let job = {
                            let Ok(guard) = rx.lock() else {
                                break;
                            };
                            guard.recv()
                        };
                        let Ok(job) = job else {
                            break;
                        };
                        let outcome = decode_bounded_rgba(&job.key.path, job.key.max_edge);
                        if tx
                            .send(DecodeResult {
                                key: job.key,
                                outcome,
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
            {
                workers.push(handle);
            }
        }

        Self {
            worker_count,
            job_tx: Some(job_tx),
            result_rx,
            _workers: workers,
            entries: HashMap::new(),
            lru_order: VecDeque::new(),
            in_flight: HashSet::new(),
            capacity,
            total_enqueued: 0,
            total_decoded: 0,
        }
    }

    pub fn worker_count(&self) -> usize {
        self.worker_count
    }

    pub fn total_enqueued(&self) -> usize {
        self.total_enqueued
    }

    pub fn total_decoded(&self) -> usize {
        self.total_decoded
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Look up or enqueue a preview decode for `(path, max_edge)`.
    pub fn get_or_request(&mut self, path: &Path, max_edge: Option<u32>) -> &CachedPreview {
        let key = PreviewKey {
            path: path.to_owned(),
            max_edge,
        };
        if self.entries.contains_key(&key) {
            self.touch_lru(&key);
        } else {
            self.entries.insert(key.clone(), CachedPreview::Loading);
            self.lru_order.push_back(key.clone());
            self.evict_if_needed();
            if self.in_flight.insert(key.clone())
                && let Some(tx) = &self.job_tx
                && tx.send(DecodeJob { key: key.clone() }).is_ok()
            {
                self.total_enqueued = self.total_enqueued.saturating_add(1);
            }
        }
        self.entries.get(&key).unwrap_or(&CachedPreview::Loading)
    }

    /// Synchronous decode helper used only by the `P02-S06` known-bad control
    /// (`virtualization_enabled = false`).
    pub fn decode_sync_now(
        &mut self,
        ctx: &Context,
        path: &Path,
        max_edge: Option<u32>,
    ) -> &CachedPreview {
        let key = PreviewKey {
            path: path.to_owned(),
            max_edge,
        };
        if !matches!(self.entries.get(&key), Some(CachedPreview::Ready { .. })) {
            let outcome = decode_bounded_rgba(path, max_edge);
            self.apply_decode_result(ctx, key.clone(), outcome, TextureOptions::LINEAR);
        }
        self.entries.get(&key).unwrap_or(&CachedPreview::Loading)
    }

    /// Drain completed background decode results and upload up to `max_uploads` textures per frame
    /// so texture uploads never stall 60+ FPS scrolling.
    pub fn poll_uploads(&mut self, ctx: &Context, max_uploads: usize) -> usize {
        let mut uploaded = 0;
        while uploaded < max_uploads {
            let Ok(result) = self.result_rx.try_recv() else {
                break;
            };
            self.in_flight.remove(&result.key);
            self.apply_decode_result(ctx, result.key, result.outcome, TextureOptions::LINEAR);
            uploaded += 1;
        }
        if uploaded > 0 {
            ctx.request_repaint();
        }
        uploaded
    }

    fn apply_decode_result(
        &mut self,
        ctx: &Context,
        key: PreviewKey,
        outcome: Result<DecodedRgba, PreviewError>,
        options: TextureOptions,
    ) {
        self.total_decoded = self.total_decoded.saturating_add(1);
        match outcome {
            Ok(decoded) => {
                let image = ColorImage::from_rgba_unmultiplied(
                    [decoded.width as usize, decoded.height as usize],
                    &decoded.rgba,
                );
                let name = format!(
                    "tl_preview:{}:{:?}",
                    key.path.to_string_lossy(),
                    key.max_edge
                );
                let texture = ctx.load_texture(name, image, options);
                self.entries.insert(
                    key.clone(),
                    CachedPreview::Ready {
                        texture,
                        width: decoded.width,
                        height: decoded.height,
                    },
                );
                self.touch_lru(&key);
                self.evict_if_needed();
            }
            Err(err) => {
                self.entries
                    .insert(key.clone(), CachedPreview::Failed(err.to_string()));
                self.touch_lru(&key);
                self.evict_if_needed();
            }
        }
    }

    fn touch_lru(&mut self, key: &PreviewKey) {
        if let Some(pos) = self.lru_order.iter().position(|k| k == key) {
            self.lru_order.remove(pos);
        }
        self.lru_order.push_back(key.clone());
    }

    fn evict_if_needed(&mut self) {
        while self.entries.len() > self.capacity {
            let Some(oldest) = self.lru_order.pop_front() else {
                break;
            };
            self.entries.remove(&oldest);
        }
    }
}

impl Drop for PreviewCache {
    fn drop(&mut self) {
        // Close channel so worker threads exit cleanly.
        self.job_tx.take();
    }
}
