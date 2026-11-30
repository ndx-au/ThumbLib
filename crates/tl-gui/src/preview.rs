//! Multi-format preview worker pool (`max(1, num_cpus - 1)`), content-addressed two-tier
//! WebP disk cache integration (`tl-core::preview::DiskPreviewCache`), and in-memory LRU
//! `egui::TextureHandle` cache.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use egui::{ColorImage, Context, TextureHandle, TextureOptions};

pub use tl_core::preview::{
    DecodedRgba, DiskPreviewCache, GRID_PREVIEW_MAX_EDGE, MAX_PREVIEW_ALLOC_BYTES,
    MAX_PREVIEW_DIMENSION, MAX_PREVIEW_SOURCE_BYTES, MEDIUM_PREVIEW_MAX_EDGE, PreviewError,
    PreviewTier, decode_bounded_rgba,
};

/// Default in-memory LRU texture capacity.
pub const DEFAULT_TEXTURE_LRU_CAPACITY: usize = 256;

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

/// Bounded worker pool (`max(1, num_cpus - 1)`) + two-tier WebP disk cache +
/// in-memory LRU `egui::TextureHandle` cache.
pub struct PreviewCache {
    worker_count: usize,
    disk_cache: Option<Arc<DiskPreviewCache>>,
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
    /// Create a preview cache with `max(1, num_cpus - 1)` background worker threads
    /// and no persistent disk cache.
    pub fn new(capacity: usize) -> Self {
        let worker_count = default_worker_count();
        Self::with_workers_and_disk_cache(capacity.max(8), worker_count, None)
    }

    /// Create a preview cache backed by `<cache_dir>/previews/` two-tier WebP disk cache
    /// with `max(1, num_cpus - 1)` background worker threads.
    pub fn with_disk_cache(capacity: usize, disk_cache: Arc<DiskPreviewCache>) -> Self {
        let worker_count = default_worker_count();
        Self::with_workers_and_disk_cache(capacity.max(8), worker_count, Some(disk_cache))
    }

    pub fn with_workers(capacity: usize, worker_count: usize) -> Self {
        Self::with_workers_and_disk_cache(capacity, worker_count, None)
    }

    pub fn with_workers_and_disk_cache(
        capacity: usize,
        worker_count: usize,
        disk_cache: Option<Arc<DiskPreviewCache>>,
    ) -> Self {
        let worker_count = worker_count.max(1);
        let (job_tx, job_rx) = mpsc::channel::<DecodeJob>();
        let (result_tx, result_rx) = mpsc::channel::<DecodeResult>();
        let shared_rx = Arc::new(Mutex::new(job_rx));

        let mut workers = Vec::with_capacity(worker_count);
        for idx in 0..worker_count {
            let rx = Arc::clone(&shared_rx);
            let tx = result_tx.clone();
            let disk = disk_cache.clone();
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
                        let outcome =
                            decode_via_cache(disk.as_deref(), &job.key.path, job.key.max_edge);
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
            disk_cache,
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

    pub fn disk_cache(&self) -> Option<&Arc<DiskPreviewCache>> {
        self.disk_cache.as_ref()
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

    /// Evict any in-memory GPU textures for `path` so the next render re-decodes fresh pixels
    /// (used after image ops or live watcher save-back).
    pub fn invalidate_path(&mut self, path: &Path) {
        self.entries.retain(|k, _| k.path != path);
        self.lru_order.retain(|k| k.path != path);
        self.in_flight.retain(|k| k.path != path);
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
            let outcome = decode_via_cache(self.disk_cache.as_deref(), path, max_edge);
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

fn default_worker_count() -> usize {
    thread::available_parallelism()
        .map(|n| n.get().saturating_sub(1).max(1))
        .unwrap_or(1)
}

fn decode_via_cache(
    disk_cache: Option<&DiskPreviewCache>,
    path: &Path,
    max_edge: Option<u32>,
) -> Result<DecodedRgba, PreviewError> {
    if let (Some(cache), Some(tier)) = (disk_cache, PreviewTier::from_max_edge(max_edge)) {
        return cache
            .get_or_generate_for_path(path, tier)
            .map(|entry| entry.decoded);
    }
    decode_bounded_rgba(path, max_edge)
}
