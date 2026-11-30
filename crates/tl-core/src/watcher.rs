//! Live `notify` filesystem watcher (~250 ms debounce), write-suppression echo guard,
//! incremental SQLite/sidecar reconciliation, and 30-minute dirty rolling shadow backup scheduler
//! (PRD §3.3–§3.5, §9).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, UNIX_EPOCH};

use chrono::Utc;
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use thiserror::Error;

use crate::config::{AppConfig, AppPaths};
use crate::domain::{ContentHash, LogicalAsset, RelFilePath, Rendition, RenditionFormat};
use crate::import::{ImportError, ImportOptions, import_folder};
use crate::preview::{DiskPreviewCache, decode_bounded_rgba, hash_file_blake3};
use crate::sidecar::Sidecar;
use crate::stacks::write_through_asset;
use crate::storage::{AssetQuery, LibraryDb, ShadowBackupReport, StorageError, shadow_backup};
use crate::sync::{SyncConflict, SyncError, SyncMode, sync_library};

/// Default event coalescing / debounce window (PRD §3.3: ~250 ms).
pub const DEFAULT_DEBOUNCE: Duration = Duration::from_millis(250);
/// Default TTL for suppressing watcher echoes caused by ThumbLib's own atomic writes.
pub const DEFAULT_SUPPRESS_TTL: Duration = Duration::from_millis(2_500);

#[derive(Debug, Error)]
pub enum WatcherError {
    #[error("filesystem watcher error: {0}")]
    Notify(#[from] notify::Error),
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),
    #[error("import error: {0}")]
    Import(#[from] ImportError),
    #[error("sync error: {0}")]
    Sync(#[from] SyncError),
    #[error("I/O error at {path}: {message}")]
    Io { path: PathBuf, message: String },
}

/// A debounced batch of filesystem paths changed inside watched Library Roots.
#[derive(Debug, Clone)]
pub struct WatchBatch {
    pub changed_paths: Vec<PathBuf>,
    pub observed_at: Instant,
}

#[derive(Debug, Clone)]
struct SuppressedWrite {
    expires_at: Instant,
    blake3_hex: Option<String>,
}

/// Echo guard that suppresses watcher events caused by ThumbLib's own atomic writes
/// and prevents rejected sidecar conflicts from re-triggering infinite conflict/rewrite loops.
#[derive(Debug)]
pub struct WriteSuppressor {
    ttl: Duration,
    internal_writes: HashMap<PathBuf, SuppressedWrite>,
    rejected_sidecars: HashMap<PathBuf, String>,
}

impl Default for WriteSuppressor {
    fn default() -> Self {
        Self::new(DEFAULT_SUPPRESS_TTL)
    }
}

impl WriteSuppressor {
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            internal_writes: HashMap::new(),
            rejected_sidecars: HashMap::new(),
        }
    }

    pub fn record_internal_write(&mut self, path: &Path, blake3_hex: Option<String>) {
        let key = normalize_watch_key(path);
        self.internal_writes.insert(
            key,
            SuppressedWrite {
                expires_at: Instant::now() + self.ttl,
                blake3_hex,
            },
        );
    }

    /// Record a user-rejected sidecar conflict by content hash so subsequent watcher ticks
    /// ignore this exact file revision without rewriting disk or re-opening the conflict modal.
    pub fn record_rejected_sidecar(&mut self, path: &Path, blake3_hex: String) {
        let key = normalize_watch_key(path);
        self.rejected_sidecars.insert(key, blake3_hex);
    }

    pub fn clear_rejection(&mut self, path: &Path) {
        let key = normalize_watch_key(path);
        self.rejected_sidecars.remove(&key);
    }

    pub fn is_rejected_hash(&self, path: &Path, blake3_hex: &str) -> bool {
        let key = normalize_watch_key(path);
        self.rejected_sidecars
            .get(&key)
            .is_some_and(|h| h == blake3_hex)
    }

    pub fn is_suppressed(&mut self, path: &Path, now: Instant) -> bool {
        self.internal_writes.retain(|_, v| v.expires_at > now);
        let key = normalize_watch_key(path);

        if let Some(entry) = self.internal_writes.get(&key) {
            if let Some(expected_hash) = &entry.blake3_hex {
                if let Ok(actual_hash) = hash_file_blake3(path)
                    && &actual_hash == expected_hash
                {
                    return true;
                }
            } else {
                return true;
            }
        }

        if let Some(rejected_hash) = self.rejected_sidecars.get(&key)
            && let Ok(actual_hash) = hash_file_blake3(path)
            && &actual_hash == rejected_hash
        {
            return true;
        }

        false
    }
}

/// Live recursive `notify` watcher with a ~250 ms event coalescing thread.
pub struct LibraryWatcher {
    watcher: RecommendedWatcher,
    watched_roots: BTreeSet<PathBuf>,
    batch_rx: Receiver<WatchBatch>,
    _raw_tx_shutdown: Option<mpsc::Sender<notify::Result<Event>>>,
    _debouncer: Option<JoinHandle<()>>,
}

impl LibraryWatcher {
    pub fn start(roots: &[PathBuf], debounce: Duration) -> Result<Self, WatcherError> {
        let (raw_tx, raw_rx) = mpsc::channel::<notify::Result<Event>>();
        let (batch_tx, batch_rx) = mpsc::channel::<WatchBatch>();
        let notify_tx = raw_tx.clone();

        let watcher = notify::recommended_watcher(move |res| {
            let _ = notify_tx.send(res);
        })?;

        let debouncer = thread::Builder::new()
            .name("tl-watcher-debounce".to_owned())
            .spawn(move || {
                let mut pending: BTreeSet<PathBuf> = BTreeSet::new();
                let mut deadline: Option<Instant> = None;

                loop {
                    let wait = match deadline {
                        Some(dl) => dl.saturating_duration_since(Instant::now()),
                        None => Duration::from_secs(60),
                    };
                    match raw_rx.recv_timeout(wait) {
                        Ok(Ok(event)) => {
                            // Ignore read-only Access events (open/close-nowrite) so hashing or
                            // decoding a file never feeds back into the watcher loop.
                            if matches!(event.kind, notify::EventKind::Access(_)) {
                                continue;
                            }
                            if !event.paths.is_empty() {
                                for p in event.paths {
                                    // Ignore atomic staging temp files produced by craft-atomic.
                                    if is_temp_artifact(&p) {
                                        continue;
                                    }
                                    pending.insert(p);
                                }
                                if !pending.is_empty() && deadline.is_none() {
                                    deadline = Some(Instant::now() + debounce);
                                }
                            }
                        }
                        Ok(Err(_)) => {}
                        Err(RecvTimeoutError::Timeout) => {
                            if !pending.is_empty() {
                                let changed_paths: Vec<PathBuf> =
                                    std::mem::take(&mut pending).into_iter().collect();
                                deadline = None;
                                if batch_tx
                                    .send(WatchBatch {
                                        changed_paths,
                                        observed_at: Instant::now(),
                                    })
                                    .is_err()
                                {
                                    break;
                                }
                            }
                        }
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
            })
            .ok();

        let mut instance = Self {
            watcher,
            watched_roots: BTreeSet::new(),
            batch_rx,
            _raw_tx_shutdown: Some(raw_tx),
            _debouncer: debouncer,
        };
        for root in roots {
            if root.is_dir() {
                let _ = instance.watch_root(root);
            }
        }
        Ok(instance)
    }

    pub fn watch_root(&mut self, root: &Path) -> Result<(), WatcherError> {
        let canon = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        if self.watched_roots.contains(&canon) {
            return Ok(());
        }
        self.watcher.watch(&canon, RecursiveMode::Recursive)?;
        self.watched_roots.insert(canon);
        Ok(())
    }

    pub fn unwatch_root(&mut self, root: &Path) {
        let canon = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        if self.watched_roots.remove(&canon) {
            let _ = self.watcher.unwatch(&canon);
        }
    }

    pub fn watched_roots(&self) -> &BTreeSet<PathBuf> {
        &self.watched_roots
    }

    pub fn try_recv(&self) -> Option<WatchBatch> {
        self.batch_rx.try_recv().ok()
    }

    pub fn recv_timeout(&self, timeout: Duration) -> Option<WatchBatch> {
        self.batch_rx.recv_timeout(timeout).ok()
    }
}

impl Drop for LibraryWatcher {
    fn drop(&mut self) {
        self._raw_tx_shutdown.take();
    }
}

/// Pending external sidecar conflict surfaced when `ConfirmBeforeOverwritingSqlite` is active.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingSidecarConflict {
    pub conflict: SyncConflict,
    pub sidecar_blake3: String,
}

#[derive(Debug, Clone, Default)]
pub struct WatchReconcileReport {
    pub processed_paths: usize,
    pub suppressed_paths: usize,
    pub assets_updated: usize,
    pub assets_imported: usize,
    pub renditions_removed: usize,
    pub invalidated_paths: Vec<PathBuf>,
    pub pending_conflicts: Vec<PendingSidecarConflict>,
}

/// Reconcile a debounced [`WatchBatch`] against SQLite, sidecars, and the optional disk preview
/// cache while honoring `WriteSuppressor` and `config.conflict_policy`.
pub fn reconcile_watch_batch(
    db: &mut LibraryDb,
    paths: &AppPaths,
    batch: &WatchBatch,
    suppressor: &mut WriteSuppressor,
    disk_cache: Option<&DiskPreviewCache>,
) -> Result<WatchReconcileReport, WatcherError> {
    let now = Instant::now();
    let mut report = WatchReconcileReport::default();
    let mut saw_sidecar_change = false;
    let mut dirs_to_import: BTreeSet<PathBuf> = BTreeSet::new();

    for path in &batch.changed_paths {
        if is_temp_artifact(path) {
            continue;
        }
        if suppressor.is_suppressed(path, now) {
            report.suppressed_paths += 1;
            continue;
        }
        report.processed_paths += 1;

        if is_sidecar_path(path) {
            saw_sidecar_change = true;
            continue;
        }

        if path.is_dir() {
            dirs_to_import.insert(path.clone());
            continue;
        }

        let is_media = path
            .extension()
            .and_then(|e| e.to_str())
            .and_then(RenditionFormat::from_extension)
            .is_some();
        if !is_media {
            continue;
        }

        if path.is_file() {
            match refresh_existing_rendition(db, path, suppressor, disk_cache)? {
                RefreshOutcome::Updated => {
                    report.assets_updated += 1;
                    report.invalidated_paths.push(path.clone());
                }
                RefreshOutcome::Unchanged => {}
                RefreshOutcome::NotIndexed => {
                    if let Some(parent) = path.parent() {
                        dirs_to_import.insert(parent.to_path_buf());
                    }
                }
            }
        } else {
            // File disappeared (deleted or renamed away): remove stale rendition non-destructively.
            if remove_missing_rendition(db, path, suppressor)? {
                report.renditions_removed += 1;
                report.invalidated_paths.push(path.clone());
            }
        }
    }

    // Incrementally import newly created files/subdirectories under registered roots.
    for dir in dirs_to_import {
        if !dir.is_dir() {
            continue;
        }
        match import_folder(db, paths, &dir, ImportOptions::default()) {
            Ok(imp) => {
                report.assets_imported += imp.assets_created;
                for planned in &imp.planned {
                    let sc = if planned.folder.as_str().is_empty() {
                        imp.root_path.join(planned.sidecar_rel_path.as_str())
                    } else {
                        imp.root_path
                            .join(planned.folder.as_str())
                            .join(planned.sidecar_rel_path.as_str())
                    };
                    let hash = hash_file_blake3(&sc).ok();
                    suppressor.record_internal_write(&sc, hash);
                }
            }
            Err(ImportError::OutsideRegisteredRoots(_) | ImportError::InvalidDirectory(_)) => {}
            Err(err) => return Err(WatcherError::Import(err)),
        }
    }

    if saw_sidecar_change {
        let sync = sync_library(db, paths, SyncMode::Auto)?;
        report.assets_updated += sync.applied_from_disk;
        for conflict in sync.conflicts {
            if conflict.resolution == "pending_confirmation" {
                let hash = hash_file_blake3(&conflict.sidecar_abs_path).unwrap_or_default();
                if !suppressor.is_rejected_hash(&conflict.sidecar_abs_path, &hash) {
                    report.pending_conflicts.push(PendingSidecarConflict {
                        conflict,
                        sidecar_blake3: hash,
                    });
                }
            }
        }
    }

    Ok(report)
}

/// Apply a user-approved external sidecar conflict to SQLite.
pub fn apply_sidecar_conflict(
    db: &mut LibraryDb,
    paths: &AppPaths,
    pending: &PendingSidecarConflict,
    suppressor: &mut WriteSuppressor,
) -> Result<(), WatcherError> {
    suppressor.clear_rejection(&pending.conflict.sidecar_abs_path);
    let sidecar = Sidecar::read(&pending.conflict.sidecar_abs_path)
        .map_err(|e| WatcherError::Sync(SyncError::Sidecar(e)))?;
    match sidecar {
        Sidecar::Asset(asset) => {
            let detail = db.get_asset_detail(asset.asset_id, false, false)?;
            let folder_abs = if detail.folder.as_str().is_empty() {
                detail.root_path.clone()
            } else {
                detail.root_path.join(detail.folder.as_str())
            };
            let mtimes = collect_mtimes(&folder_abs, &asset.renditions);
            db.upsert_asset_sidecar(
                detail.root_id,
                &detail.folder,
                &detail.sidecar_rel_path,
                &asset,
                &mtimes,
            )?;
        }
        Sidecar::Stack(_) => {
            let _ = sync_library(db, paths, SyncMode::PreferDisk)?;
        }
    }
    let hash = hash_file_blake3(&pending.conflict.sidecar_abs_path).ok();
    suppressor.record_internal_write(&pending.conflict.sidecar_abs_path, hash);
    Ok(())
}

/// Reject an external sidecar conflict: keep SQLite unchanged and suppress this exact
/// sidecar content hash in `WriteSuppressor` so zero rewrite/echo loops occur.
pub fn reject_sidecar_conflict(pending: &PendingSidecarConflict, suppressor: &mut WriteSuppressor) {
    suppressor.record_rejected_sidecar(
        &pending.conflict.sidecar_abs_path,
        pending.sidecar_blake3.clone(),
    );
}

/// Periodic dirty rolling shadow backup scheduler (default 30 minutes per PRD §3.3).
#[derive(Debug)]
pub struct DirtyShadowScheduler {
    interval: Duration,
    last_flush: Instant,
}

impl DirtyShadowScheduler {
    pub fn new(interval: Duration) -> Self {
        Self {
            interval,
            last_flush: Instant::now(),
        }
    }

    pub fn from_config(config: &AppConfig) -> Self {
        let mins = u64::from(config.shadow_backups.interval_minutes.max(1));
        Self::new(Duration::from_secs(mins * 60))
    }

    pub fn interval(&self) -> Duration {
        self.interval
    }

    /// Trigger a `PRAGMA quick_check`-validated shadow rotation when `dirty == true` and
    /// `interval` has elapsed since `last_flush`. Skips rotation when clean.
    pub fn tick(
        &mut self,
        dirty: bool,
        now: Instant,
        db: &LibraryDb,
        paths: &AppPaths,
        keep: u8,
    ) -> Result<Option<ShadowBackupReport>, StorageError> {
        if !dirty {
            return Ok(None);
        }
        if now.saturating_duration_since(self.last_flush) < self.interval {
            return Ok(None);
        }
        let _ = db;
        let report = shadow_backup(paths, keep)?;
        self.last_flush = now;
        Ok(Some(report))
    }
}

enum RefreshOutcome {
    Updated,
    Unchanged,
    NotIndexed,
}

fn refresh_existing_rendition(
    db: &mut LibraryDb,
    abs_path: &Path,
    suppressor: &mut WriteSuppressor,
    disk_cache: Option<&DiskPreviewCache>,
) -> Result<RefreshOutcome, WatcherError> {
    let target_canon = fs::canonicalize(abs_path).unwrap_or_else(|_| abs_path.to_path_buf());
    let hits = db.query_assets(&AssetQuery {
        limit: 100_000,
        ..Default::default()
    })?;

    for hit in hits {
        let detail = db.get_asset_detail(hit.asset_id, true, false)?;
        let folder_abs = if detail.folder.as_str().is_empty() {
            detail.root_path.clone()
        } else {
            detail.root_path.join(detail.folder.as_str())
        };
        let mut matched_idx = None;
        for (idx, r) in detail.renditions.iter().enumerate() {
            let r_abs = folder_abs.join(r.filename.as_str());
            let r_canon = fs::canonicalize(&r_abs).unwrap_or(r_abs);
            if r_canon == target_canon {
                matched_idx = Some(idx);
                break;
            }
        }
        let Some(idx) = matched_idx else {
            continue;
        };

        let new_bytes = fs::read(abs_path).map_err(|e| WatcherError::Io {
            path: abs_path.to_owned(),
            message: e.to_string(),
        })?;
        let new_hash = ContentHash::from(blake3::hash(&new_bytes));
        let old_hash = detail.renditions[idx].blake3;
        if new_hash == old_hash && detail.renditions[idx].bytes == new_bytes.len() as u64 {
            return Ok(RefreshOutcome::Unchanged);
        }

        if let Some(cache) = disk_cache {
            cache.invalidate_hash(&old_hash.as_hex());
        }

        let dims = decode_bounded_rgba(abs_path, None).ok().and_then(|d| {
            Some((
                std::num::NonZeroU32::new(d.width)?,
                std::num::NonZeroU32::new(d.height)?,
            ))
        });

        let renditions: Vec<Rendition> = detail
            .renditions
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let mut dom = Rendition {
                    filename: r.filename.clone(),
                    format: r.format,
                    role: r.role,
                    is_primary: r.is_primary,
                    width: r.width,
                    height: r.height,
                    bytes: r.bytes,
                    blake3: r.blake3,
                };
                if i == idx {
                    dom.blake3 = new_hash;
                    dom.bytes = new_bytes.len() as u64;
                    if let Some((w, h)) = dims {
                        dom.width = Some(w);
                        dom.height = Some(h);
                    }
                }
                dom
            })
            .collect();

        let updated = LogicalAsset {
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
        let mtimes = collect_mtimes(&folder_abs, &updated.renditions);
        db.upsert_asset_sidecar(
            detail.root_id,
            &detail.folder,
            &detail.sidecar_rel_path,
            &updated,
            &mtimes,
        )?;
        write_through_asset(db, detail.asset_id)?;
        let sc_hash = hash_file_blake3(&detail.sidecar_path).ok();
        suppressor.record_internal_write(&detail.sidecar_path, sc_hash);
        return Ok(RefreshOutcome::Updated);
    }

    Ok(RefreshOutcome::NotIndexed)
}

fn remove_missing_rendition(
    db: &mut LibraryDb,
    missing_path: &Path,
    suppressor: &mut WriteSuppressor,
) -> Result<bool, WatcherError> {
    let hits = db.query_assets(&AssetQuery {
        limit: 100_000,
        ..Default::default()
    })?;
    for hit in hits {
        let detail = db.get_asset_detail(hit.asset_id, true, false)?;
        let folder_abs = if detail.folder.as_str().is_empty() {
            detail.root_path.clone()
        } else {
            detail.root_path.join(detail.folder.as_str())
        };
        let remaining: Vec<Rendition> = detail
            .renditions
            .iter()
            .filter(|r| folder_abs.join(r.filename.as_str()) != missing_path)
            .map(|r| Rendition {
                filename: r.filename.clone(),
                format: r.format,
                role: r.role,
                is_primary: r.is_primary,
                width: r.width,
                height: r.height,
                bytes: r.bytes,
                blake3: r.blake3,
            })
            .collect();
        if remaining.len() == detail.renditions.len() {
            continue;
        }
        if remaining.is_empty() {
            db.delete_asset(detail.asset_id)?;
        } else {
            let updated = LogicalAsset {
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
                renditions: remaining,
            };
            let mtimes = collect_mtimes(&folder_abs, &updated.renditions);
            db.upsert_asset_sidecar(
                detail.root_id,
                &detail.folder,
                &detail.sidecar_rel_path,
                &updated,
                &mtimes,
            )?;
            write_through_asset(db, detail.asset_id)?;
            let sc_hash = hash_file_blake3(&detail.sidecar_path).ok();
            suppressor.record_internal_write(&detail.sidecar_path, sc_hash);
        }
        return Ok(true);
    }
    Ok(false)
}

fn normalize_watch_key(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn is_sidecar_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.ends_with(".tl.json") || n.ends_with(".tlstack.json"))
}

fn is_temp_artifact(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with(".tmp") || n.ends_with(".tmp") || n.contains(".atomic"))
}

fn collect_mtimes(folder_abs: &Path, renditions: &[Rendition]) -> BTreeMap<RelFilePath, i64> {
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
