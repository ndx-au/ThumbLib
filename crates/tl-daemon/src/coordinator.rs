//! Single-writer SQLite coordinator + daemon-owned background services:
//! - dedicated OS thread owning `LibraryDb` (WAL), `WriteSuppressor`, `DirtyShadowScheduler`, and `DiskPreviewCache`
//! - live `notify` watcher forwarding debounced batches into the coordinator and `EventBus`
//! - bounded preview worker pool (`max(1, num_cpus - 1)`) for on-demand WebP preview generation
//! - periodic 30-minute dirty rolling shadow backup tick

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tl_core::config::{AppConfig, AppPaths};
use tl_core::preview::{DiskPreviewCache, PreviewTier, hash_file_blake3};
use tl_core::storage::{LibraryDb, ShadowBackupReport, shadow_backup, verify_database};
use tl_core::watcher::{
    DirtyShadowScheduler, LibraryWatcher, PendingSidecarConflict, WatchBatch, WriteSuppressor,
    reconcile_watch_batch,
};
use tokio::sync::oneshot;

use crate::error::DaemonError;
use crate::events::{DaemonEventKind, EventBus};

/// Context passed into closures executed on the single-writer SQLite coordinator thread.
pub struct CoordinatorContext<'a> {
    pub db: &'a mut LibraryDb,
    pub paths: &'a AppPaths,
    pub config: &'a mut AppConfig,
    pub suppressor: &'a mut WriteSuppressor,
    pub preview_cache: &'a DiskPreviewCache,
    pub events: &'a EventBus,
    pub dirty: &'a mut bool,
    pub pending_conflicts: &'a mut Vec<PendingSidecarConflict>,
}

impl CoordinatorContext<'_> {
    pub fn mark_dirty(&mut self) {
        *self.dirty = true;
    }

    pub fn record_internal_write(&mut self, path: &Path) {
        let hash = hash_file_blake3(path).ok();
        self.suppressor.record_internal_write(path, hash);
    }
}

/// Snapshot returned by `GET /v1/health` and `tl daemon status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthSnapshot {
    pub status: String,
    pub pid: u32,
    pub bind_addr: String,
    pub ipc_socket: Option<String>,
    pub version: String,
    pub db_ok: bool,
    pub active_roots: usize,
    pub sync_queue_depth: usize,
    pub dirty: bool,
    pub pending_conflicts: usize,
    pub preview_workers: usize,
}

type CoordinatorTask = Box<dyn FnOnce(&mut CoordinatorContext<'_>) + Send + 'static>;

enum CoordinatorMsg {
    Run(CoordinatorTask),
    ReconcileWatch(WatchBatch),
    TickShadow,
    FlushShadow(oneshot::Sender<Result<Option<ShadowBackupReport>, DaemonError>>),
    Shutdown(oneshot::Sender<Result<Option<ShadowBackupReport>, DaemonError>>),
}

/// Thread-safe handle to the single-writer SQLite coordinator and bounded preview worker pool.
#[derive(Clone)]
pub struct DbCoordinator {
    tx: mpsc::Sender<CoordinatorMsg>,
    queue_depth: Arc<AtomicUsize>,
    preview_semaphore: Arc<tokio::sync::Semaphore>,
    preview_workers: usize,
    preview_cache: Arc<DiskPreviewCache>,
    paths: Arc<AppPaths>,
    events: EventBus,
    stop_flag: Arc<AtomicBool>,
    watcher_roots_tx: Arc<std::sync::Mutex<Option<mpsc::Sender<PathBuf>>>>,
}

/// Owned background thread handles kept alive by [`crate::server::DaemonHandle`].
pub struct CoordinatorRuntime {
    db_thread: Option<JoinHandle<()>>,
    watcher_thread: Option<JoinHandle<()>>,
    shadow_timer_thread: Option<JoinHandle<()>>,
    stop_flag: Arc<AtomicBool>,
}

impl CoordinatorRuntime {
    pub fn join(mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(handle) = self.watcher_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.shadow_timer_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.db_thread.take() {
            let _ = handle.join();
        }
    }
}

impl DbCoordinator {
    pub fn start(
        paths: AppPaths,
        config: AppConfig,
        events: EventBus,
    ) -> Result<(Self, CoordinatorRuntime), DaemonError> {
        let mut db = LibraryDb::open(&paths)?;
        let initial_roots: Vec<PathBuf> =
            db.list_roots()?.into_iter().map(|r| r.abs_path).collect();
        let preview_workers = config.daemon.effective_preview_workers();
        let preview_cache = Arc::new(DiskPreviewCache::new(
            paths.preview_cache.clone(),
            config.cache.quota_bytes,
        ));
        let debounce = Duration::from_millis(config.daemon.watcher_debounce_ms.max(25));

        let (tx, rx) = mpsc::channel::<CoordinatorMsg>();
        let queue_depth = Arc::new(AtomicUsize::new(0));
        let stop_flag = Arc::new(AtomicBool::new(false));

        let db_paths = paths.clone();
        let mut db_config = config.clone();
        let db_events = events.clone();
        let db_cache = Arc::clone(&preview_cache);
        let db_queue_depth = Arc::clone(&queue_depth);

        let db_thread = thread::Builder::new()
            .name("tl-daemon-db".to_owned())
            .spawn(move || {
                let mut suppressor = WriteSuppressor::default();
                let mut scheduler = DirtyShadowScheduler::from_config(&db_config);
                let mut dirty = false;
                let mut pending_conflicts: Vec<PendingSidecarConflict> = Vec::new();

                while let Ok(msg) = rx.recv() {
                    match msg {
                        CoordinatorMsg::Run(task) => {
                            let mut ctx = CoordinatorContext {
                                db: &mut db,
                                paths: &db_paths,
                                config: &mut db_config,
                                suppressor: &mut suppressor,
                                preview_cache: &db_cache,
                                events: &db_events,
                                dirty: &mut dirty,
                                pending_conflicts: &mut pending_conflicts,
                            };
                            task(&mut ctx);
                            db_queue_depth.fetch_sub(1, Ordering::SeqCst);
                        }
                        CoordinatorMsg::ReconcileWatch(batch) => {
                            if let Ok(report) = reconcile_watch_batch(
                                &mut db,
                                &db_paths,
                                &batch,
                                &mut suppressor,
                                Some(&db_cache),
                            ) {
                                if report.assets_imported > 0 {
                                    dirty = true;
                                    db_events.publish(
                                        DaemonEventKind::AssetAdded,
                                        None,
                                        None,
                                        batch
                                            .changed_paths
                                            .first()
                                            .map(|p| p.display().to_string()),
                                        Some(format!("imported {}", report.assets_imported)),
                                    );
                                }
                                if report.assets_updated > 0 || report.renditions_removed > 0 {
                                    dirty = true;
                                    db_events.publish(
                                        DaemonEventKind::MetadataUpdated,
                                        None,
                                        None,
                                        report
                                            .invalidated_paths
                                            .first()
                                            .or_else(|| batch.changed_paths.first())
                                            .map(|p| p.display().to_string()),
                                        Some(format!(
                                            "updated {}, removed {}",
                                            report.assets_updated, report.renditions_removed
                                        )),
                                    );
                                }
                                if !report.pending_conflicts.is_empty() {
                                    for conflict in report.pending_conflicts {
                                        let path_str = conflict
                                            .conflict
                                            .sidecar_abs_path
                                            .display()
                                            .to_string();
                                        let entity_id = conflict.conflict.entity_id.clone();
                                        if !pending_conflicts.iter().any(|existing| {
                                            existing.conflict.sidecar_abs_path
                                                == conflict.conflict.sidecar_abs_path
                                                && existing.sidecar_blake3
                                                    == conflict.sidecar_blake3
                                        }) {
                                            pending_conflicts.push(conflict);
                                        }
                                        db_events.publish(
                                            DaemonEventKind::ConflictDetected,
                                            Some(entity_id),
                                            None,
                                            Some(path_str),
                                            Some("external sidecar conflict".to_owned()),
                                        );
                                    }
                                }
                            }
                            db_queue_depth.fetch_sub(1, Ordering::SeqCst);
                        }
                        CoordinatorMsg::TickShadow => {
                            if let Ok(Some(_report)) = scheduler.tick(
                                dirty,
                                Instant::now(),
                                &db,
                                &db_paths,
                                db_config.shadow_backups.keep,
                            ) {
                                dirty = false;
                            }
                            db_queue_depth.fetch_sub(1, Ordering::SeqCst);
                        }
                        CoordinatorMsg::FlushShadow(reply) => {
                            let res = if dirty && db_config.shadow_backups.on_clean_exit {
                                match shadow_backup(&db_paths, db_config.shadow_backups.keep) {
                                    Ok(report) => {
                                        dirty = false;
                                        Ok(Some(report))
                                    }
                                    Err(err) => Err(DaemonError::Storage(err)),
                                }
                            } else {
                                Ok(None)
                            };
                            db_queue_depth.fetch_sub(1, Ordering::SeqCst);
                            let _ = reply.send(res);
                        }
                        CoordinatorMsg::Shutdown(reply) => {
                            let res = if dirty && db_config.shadow_backups.on_clean_exit {
                                match shadow_backup(&db_paths, db_config.shadow_backups.keep) {
                                    Ok(report) => Ok(Some(report)),
                                    Err(err) => Err(DaemonError::Storage(err)),
                                }
                            } else {
                                Ok(None)
                            };
                            db_queue_depth.fetch_sub(1, Ordering::SeqCst);
                            let _ = reply.send(res);
                            break;
                        }
                    }
                }
            })
            .map_err(|err| DaemonError::Coordinator(format!("failed to spawn DB thread: {err}")))?;

        // Live notify watcher bridge thread.
        let (watch_add_tx, watch_add_rx) = mpsc::channel::<PathBuf>();
        let watcher_tx = tx.clone();
        let watcher_q = Arc::clone(&queue_depth);
        let watcher_stop = Arc::clone(&stop_flag);
        let watcher_thread = thread::Builder::new()
            .name("tl-daemon-watcher".to_owned())
            .spawn(move || {
                let Ok(mut watcher) = LibraryWatcher::start(&initial_roots, debounce) else {
                    return;
                };
                while !watcher_stop.load(Ordering::SeqCst) {
                    while let Ok(new_root) = watch_add_rx.try_recv() {
                        if new_root.is_dir() {
                            let _ = watcher.watch_root(&new_root);
                        }
                    }
                    if let Some(batch) = watcher.recv_timeout(Duration::from_millis(100)) {
                        watcher_q.fetch_add(1, Ordering::SeqCst);
                        if watcher_tx
                            .send(CoordinatorMsg::ReconcileWatch(batch))
                            .is_err()
                        {
                            watcher_q.fetch_sub(1, Ordering::SeqCst);
                            break;
                        }
                    }
                }
            })
            .ok();

        // Periodic shadow-backup tick thread (checks every 30s; DirtyShadowScheduler enforces
        // the configured 30-minute interval and skips when clean).
        let shadow_tx = tx.clone();
        let shadow_q = Arc::clone(&queue_depth);
        let shadow_stop = Arc::clone(&stop_flag);
        let shadow_timer_thread = thread::Builder::new()
            .name("tl-daemon-shadow-timer".to_owned())
            .spawn(move || {
                let mut elapsed = Duration::ZERO;
                let step = Duration::from_millis(250);
                while !shadow_stop.load(Ordering::SeqCst) {
                    thread::sleep(step);
                    elapsed += step;
                    if elapsed >= Duration::from_secs(30) {
                        elapsed = Duration::ZERO;
                        shadow_q.fetch_add(1, Ordering::SeqCst);
                        if shadow_tx.send(CoordinatorMsg::TickShadow).is_err() {
                            shadow_q.fetch_sub(1, Ordering::SeqCst);
                            break;
                        }
                    }
                }
            })
            .ok();

        let coordinator = Self {
            tx,
            queue_depth,
            preview_semaphore: Arc::new(tokio::sync::Semaphore::new(preview_workers)),
            preview_workers,
            preview_cache,
            paths: Arc::new(paths),
            events,
            stop_flag: Arc::clone(&stop_flag),
            watcher_roots_tx: Arc::new(std::sync::Mutex::new(Some(watch_add_tx))),
        };
        let runtime = CoordinatorRuntime {
            db_thread: Some(db_thread),
            watcher_thread,
            shadow_timer_thread,
            stop_flag,
        };
        Ok((coordinator, runtime))
    }

    pub fn paths(&self) -> &AppPaths {
        &self.paths
    }

    pub fn events(&self) -> &EventBus {
        &self.events
    }

    pub fn sync_queue_depth(&self) -> usize {
        self.queue_depth.load(Ordering::SeqCst)
    }

    pub fn preview_workers(&self) -> usize {
        self.preview_workers
    }

    pub fn preview_cache(&self) -> &DiskPreviewCache {
        &self.preview_cache
    }

    /// Ask the live `notify` watcher to watch a newly registered root directory.
    pub fn watch_root(&self, root: PathBuf) {
        if let Ok(guard) = self.watcher_roots_tx.lock()
            && let Some(tx) = guard.as_ref()
        {
            let _ = tx.send(root);
        }
    }

    /// Execute a serialized operation on the single-writer SQLite thread.
    pub async fn run<F, T>(&self, f: F) -> Result<T, DaemonError>
    where
        F: FnOnce(&mut CoordinatorContext<'_>) -> Result<T, DaemonError> + Send + 'static,
        T: Send + 'static,
    {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.queue_depth.fetch_add(1, Ordering::SeqCst);
        let task: CoordinatorTask = Box::new(move |ctx| {
            let res = f(ctx);
            let _ = reply_tx.send(res);
        });
        if self.tx.send(CoordinatorMsg::Run(task)).is_err() {
            self.queue_depth.fetch_sub(1, Ordering::SeqCst);
            return Err(DaemonError::Coordinator(
                "SQLite coordinator thread has exited".to_owned(),
            ));
        }
        reply_rx.await.map_err(|_| {
            DaemonError::Coordinator("SQLite coordinator dropped response channel".to_owned())
        })?
    }

    /// Decode or fetch a cached WebP preview on the bounded preview worker pool (`num_cpus - 1`).
    pub async fn ensure_preview_bytes(
        &self,
        source_path: PathBuf,
        blake3_hex: Option<String>,
        tier: PreviewTier,
    ) -> Result<(PathBuf, Vec<u8>, u32, u32, bool), DaemonError> {
        let _permit = self
            .preview_semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| DaemonError::Coordinator("preview worker pool closed".to_owned()))?;
        let cache = Arc::clone(&self.preview_cache);
        tokio::task::spawn_blocking(move || {
            let hash = match blake3_hex {
                Some(h) if !h.is_empty() => h,
                _ => hash_file_blake3(&source_path)?,
            };
            let cached = cache.get_or_generate(&source_path, &hash, tier)?;
            let bytes =
                std::fs::read(&cached.path).map_err(|err| DaemonError::io(&cached.path, err))?;
            Ok((
                cached.path,
                bytes,
                cached.decoded.width,
                cached.decoded.height,
                cached.cache_hit,
            ))
        })
        .await
        .map_err(|err| DaemonError::Coordinator(format!("preview worker panicked: {err}")))?
    }

    /// Collect live daemon + DB health metrics.
    pub async fn health_snapshot(
        &self,
        bind_addr: String,
        ipc_socket: Option<String>,
    ) -> Result<HealthSnapshot, DaemonError> {
        let queue_depth = self.sync_queue_depth();
        let preview_workers = self.preview_workers;
        self.run(move |ctx| {
            let roots = ctx.db.list_roots()?;
            let db_ok = verify_database(&ctx.paths.database)
                .map(|r| r.ok)
                .unwrap_or(false);
            Ok(HealthSnapshot {
                status: if db_ok { "ok" } else { "degraded" }.to_owned(),
                pid: std::process::id(),
                bind_addr,
                ipc_socket,
                version: env!("CARGO_PKG_VERSION").to_owned(),
                db_ok,
                active_roots: roots.len(),
                sync_queue_depth: queue_depth,
                dirty: *ctx.dirty,
                pending_conflicts: ctx.pending_conflicts.len(),
                preview_workers,
            })
        })
        .await
    }

    /// Flush dirty shadow backup immediately without shutting down.
    pub async fn flush_shadow(&self) -> Result<Option<ShadowBackupReport>, DaemonError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.queue_depth.fetch_add(1, Ordering::SeqCst);
        if self.tx.send(CoordinatorMsg::FlushShadow(reply_tx)).is_err() {
            self.queue_depth.fetch_sub(1, Ordering::SeqCst);
            return Err(DaemonError::Coordinator(
                "SQLite coordinator thread has exited".to_owned(),
            ));
        }
        reply_rx.await.map_err(|_| {
            DaemonError::Coordinator("SQLite coordinator dropped flush response".to_owned())
        })?
    }

    /// Gracefully shut down the coordinator and flush any dirty shadow backup.
    pub async fn shutdown(&self) -> Result<Option<ShadowBackupReport>, DaemonError> {
        self.stop_flag.store(true, Ordering::SeqCst);
        let (reply_tx, reply_rx) = oneshot::channel();
        self.queue_depth.fetch_add(1, Ordering::SeqCst);
        if self.tx.send(CoordinatorMsg::Shutdown(reply_tx)).is_err() {
            self.queue_depth.fetch_sub(1, Ordering::SeqCst);
            return Ok(None);
        }
        reply_rx.await.unwrap_or(Ok(None))
    }
}
