#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::todo)
)]

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use clap::Parser;
use craft_keymap::Platform;
use egui::{Context, Pos2, RawInput, Rect, vec2};
use image::{ImageBuffer, ImageFormat, Rgb};
use serde::Serialize;
use tl_core::bench::{CorpusSpec, generate_synthetic_corpus};
use tl_core::config::AppPaths;
use tl_core::storage::{AssetQuery, LibraryDb};
use tl_gui::{EngineBridge, GridLayout, StudioShell, StudioState};

const STARTUP_BUDGET_MS: f64 = 400.0;
const MIN_SCROLL_FPS: f64 = 60.0;
const MAX_FRAME_BUDGET_MS: f64 = 1000.0 / MIN_SCROLL_FPS;

#[derive(Debug, Parser)]
#[command(
    name = "tl-gui-bench",
    about = "ThumbLib 10,000-asset GUI cold startup & virtualized scroll benchmark"
)]
struct Args {
    /// Disk-backed working directory for the isolated benchmark corpus (never use /tmp tmpfs).
    #[arg(long)]
    work_dir: PathBuf,
    /// Number of synthetic assets to generate (default: 10,000).
    #[arg(long, default_value_t = 10_000)]
    assets: usize,
    /// Number of scroll frames to measure across >= 300 rows (default: 180).
    #[arg(long, default_value_t = 180)]
    frames: usize,
    /// Known-bad control: disable viewport virtualization and force synchronous full-corpus decode.
    #[arg(long)]
    disable_virtualization: bool,
    /// Reuse existing corpus under --work-dir if already generated.
    #[arg(long)]
    reuse_corpus: bool,
}

#[derive(Debug, Serialize)]
struct BenchReport {
    assets: usize,
    virtualization_enabled: bool,
    worker_count: usize,
    viewport: [u32; 2],
    corpus_setup_ms: f64,
    cold_startup_ms: f64,
    startup_budget_ms: f64,
    startup_pass: bool,
    scroll_frames: usize,
    rows_scrolled: usize,
    median_frame_ms: f64,
    p95_frame_ms: f64,
    mean_frame_ms: f64,
    effective_fps: f64,
    min_fps_budget: f64,
    scroll_pass: bool,
    total_enqueued: usize,
    total_decoded: usize,
    gate_passed: bool,
}

fn main() -> ExitCode {
    let args = Args::parse();
    match run_benchmark(&args) {
        Ok(report) => {
            if let Ok(json) = serde_json::to_string_pretty(&report) {
                println!("{json}");
            }
            if report.gate_passed {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(2)
            }
        }
        Err(err) => {
            eprintln!("tl-gui-bench error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run_benchmark(args: &Args) -> Result<BenchReport, String> {
    let config_dir = args.work_dir.join("cfg");
    let setup_start = Instant::now();
    let paths = AppPaths::resolve(Some(config_dir.clone())).map_err(|e| e.to_string())?;

    if !args.reuse_corpus || !paths.database.is_file() {
        if config_dir.exists() {
            fs::remove_dir_all(&config_dir).map_err(|e| e.to_string())?;
        }
        let _corpus = generate_synthetic_corpus(
            &paths,
            CorpusSpec {
                asset_count: args.assets,
                seed: 42,
            },
        )
        .map_err(|e| e.to_string())?;
        materialize_real_pngs(&paths)?;
    }
    let corpus_setup_ms = setup_start.elapsed().as_secs_f64() * 1000.0;

    // 1. Cold startup to first interactive grid frame:
    //    EngineBridge::open -> StudioState::from_bridge -> first completed egui frame (1280x800).
    let startup_t0 = Instant::now();
    let mut bridge = EngineBridge::open(Some(config_dir)).map_err(|e| e.to_string())?;
    let mut state = StudioState::from_bridge(&bridge, Platform::Linux, None);
    state.virtualization_enabled = !args.disable_virtualization;
    let ctx = Context::default();

    let viewport = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
    let mut first_out = ctx.run_ui(
        RawInput {
            screen_rect: Some(viewport),
            ..Default::default()
        },
        |ui| {
            StudioShell::show(ui, &mut state, &mut bridge);
        },
    );
    first_out.textures_delta.clear();
    let cold_startup_ms = startup_t0.elapsed().as_secs_f64() * 1000.0;

    // 2. Sustained scroll across >= 300 rows.
    let layout = GridLayout::compute(
        700.0,
        state.preferences.effective_tile_size(),
        state.assets.len(),
    );
    let scroll_frames = if args.disable_virtualization {
        // Keep known-bad control bounded in wall time while still proving frame-time violation.
        args.frames.min(3)
    } else {
        args.frames.max(1)
    };
    let rows_per_frame = 2_usize;
    let mut frame_times_ms = Vec::with_capacity(scroll_frames);

    for frame_idx in 0..scroll_frames {
        let target_row = (frame_idx * rows_per_frame).min(layout.total_rows.saturating_sub(1));
        state.programmatic_scroll_y = Some(target_row as f32 * layout.row_height);

        let ft0 = Instant::now();
        let mut out = ctx.run_ui(
            RawInput {
                screen_rect: Some(viewport),
                ..Default::default()
            },
            |ui| {
                StudioShell::show(ui, &mut state, &mut bridge);
            },
        );
        out.textures_delta.clear();
        frame_times_ms.push(ft0.elapsed().as_secs_f64() * 1000.0);
    }

    let mut sorted = frame_times_ms.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let median_frame_ms = sorted[sorted.len() / 2];
    let p95_idx = ((sorted.len() as f64 * 0.95).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len() - 1);
    let p95_frame_ms = sorted[p95_idx];
    let mean_frame_ms = frame_times_ms.iter().sum::<f64>() / frame_times_ms.len() as f64;
    let effective_fps = if mean_frame_ms > 0.0 {
        1000.0 / mean_frame_ms
    } else {
        0.0
    };

    let startup_pass = cold_startup_ms < STARTUP_BUDGET_MS;
    let scroll_pass = effective_fps >= MIN_SCROLL_FPS && median_frame_ms <= MAX_FRAME_BUDGET_MS;

    Ok(BenchReport {
        assets: state.assets.len(),
        virtualization_enabled: state.virtualization_enabled,
        worker_count: state.previews.worker_count(),
        viewport: [1280, 800],
        corpus_setup_ms: round2(corpus_setup_ms),
        cold_startup_ms: round2(cold_startup_ms),
        startup_budget_ms: STARTUP_BUDGET_MS,
        startup_pass,
        scroll_frames,
        rows_scrolled: scroll_frames * rows_per_frame,
        median_frame_ms: round2(median_frame_ms),
        p95_frame_ms: round2(p95_frame_ms),
        mean_frame_ms: round2(mean_frame_ms),
        effective_fps: round2(effective_fps),
        min_fps_budget: MIN_SCROLL_FPS,
        scroll_pass,
        total_enqueued: state.previews.total_enqueued(),
        total_decoded: state.previews.total_decoded(),
        gate_passed: startup_pass && scroll_pass,
    })
}

fn materialize_real_pngs(paths: &AppPaths) -> Result<(), String> {
    let sample_png = encode_sample_png(64, 36)?;
    let master_path = paths.config_dir.join("bench_master_64x36.png");
    fs::write(&master_path, &sample_png).map_err(|e| e.to_string())?;

    let db = LibraryDb::open_read_only(&paths.database).map_err(|e| e.to_string())?;
    let hits = db
        .query_assets(&AssetQuery {
            limit: 100_000,
            ..AssetQuery::default()
        })
        .map_err(|e| e.to_string())?;

    let mut created_dirs = std::collections::HashSet::new();
    for hit in hits {
        if let Some(parent) = hit.primary_path.parent()
            && created_dirs.insert(parent.to_owned())
        {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        if !hit.primary_path.exists() {
            // Hard-link to the real encoded PNG on the same filesystem for fast setup while
            // exercising real file open + PNG decode in the preview worker.
            if fs::hard_link(&master_path, &hit.primary_path).is_err() {
                fs::write(&hit.primary_path, &sample_png).map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(())
}

fn encode_sample_png(w: u32, h: u32) -> Result<Vec<u8>, String> {
    let img: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_fn(w, h, |x, y| {
        Rgb([
            ((x * 4) % 255) as u8,
            ((y * 7) % 255) as u8,
            (((x + y) * 3) % 255) as u8,
        ])
    });
    let mut buf = Cursor::new(Vec::new());
    img.write_to(&mut buf, ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    Ok(buf.into_inner())
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

#[allow(dead_code)]
fn _keep_path_import(_: &Path) {}
