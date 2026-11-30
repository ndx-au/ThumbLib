#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::todo)
)]

//! Deterministic 10,000-asset synthetic corpus generator and `< 15 ms` p95 `tl query` benchmark
//! harness (including the unindexed / no-FTS5 known-bad regression control).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Instant;

use clap::Parser;
use serde::Serialize;
use tl_core::bench::{CorpusSpec, generate_synthetic_corpus};
use tl_core::config::AppPaths;
use tl_core::storage::{AssetQuery, FieldPredicate, LibraryDb};

#[derive(Parser)]
#[command(
    name = "tl-bench",
    about = "ThumbLib 10,000-asset synthetic corpus generator & < 15 ms p95 tl query benchmark"
)]
struct Args {
    /// Disk-backed working directory for generated corpus (must NOT be under /tmp tmpfs).
    #[arg(long)]
    work_dir: PathBuf,
    /// Number of logical assets to generate.
    #[arg(long, default_value_t = 10_000)]
    assets: usize,
    /// Deterministic PRNG seed.
    #[arg(long, default_value_t = 42)]
    seed: u64,
    /// Measured iterations per query class.
    #[arg(long, default_value_t = 100)]
    iterations: usize,
    /// Latency threshold in milliseconds for p95.
    #[arg(long, default_value_t = 15.0)]
    threshold_ms: f64,
    /// Reuse existing corpus DB in work_dir if already generated.
    #[arg(long)]
    reuse: bool,
    /// Path to the compiled `tl` binary (defaults to sibling of `tl-bench`).
    #[arg(long)]
    tl_bin: Option<PathBuf>,
    /// Run the unindexed / no-FTS5 known-bad regression control against the same threshold.
    #[arg(long)]
    known_bad_unindexed: bool,
}

struct QueryCase {
    name: &'static str,
    cli_args: Vec<&'static str>,
    query: AssetQuery,
}

#[derive(Serialize)]
struct LatencyStats {
    cold_ms: f64,
    p50_ms: f64,
    p95_ms: f64,
    p99_ms: f64,
    max_ms: f64,
    mean_ms: f64,
}

#[derive(Serialize)]
struct StageBreakdown {
    db_open_p50_ms: f64,
    query_exec_p50_ms: f64,
    query_exec_p95_ms: f64,
    json_encode_p50_ms: f64,
}

#[derive(Serialize)]
struct CaseResult {
    name: &'static str,
    hits: usize,
    threshold_ms: f64,
    passed: bool,
    end_to_end_cli: LatencyStats,
    in_process_stages: StageBreakdown,
    explain_query_plan: Vec<String>,
}

fn main() -> ExitCode {
    let args = Args::parse();

    if args.work_dir.starts_with("/tmp") {
        eprintln!(
            "tl-bench: refusing /tmp (RAM-backed tmpfs); supply a disk-backed --work-dir such as /var/tmp/thumblib-bench"
        );
        return ExitCode::FAILURE;
    }

    let cfg_dir = args.work_dir.join("cfg");
    let home_dir = args.work_dir.join("home_sentinel");
    if let Err(err) = fs::create_dir_all(&home_dir) {
        eprintln!("tl-bench: cannot create {}: {err}", home_dir.display());
        return ExitCode::FAILURE;
    }

    let paths = match AppPaths::resolve(Some(cfg_dir.clone())) {
        Ok(p) => p,
        Err(err) => {
            eprintln!("tl-bench: path resolution failed: {err}");
            return ExitCode::FAILURE;
        }
    };

    let tl_bin = match args.tl_bin {
        Some(p) => p,
        None => match std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|dir| dir.join("tl")))
        {
            Some(p) if p.is_file() => p,
            _ => {
                eprintln!("tl-bench: could not locate sibling `tl` binary; pass --tl-bin");
                return ExitCode::FAILURE;
            }
        },
    };

    // 1. Generate (or reuse) the deterministic 10,000-asset corpus.
    if !args.reuse || !paths.database.is_file() {
        let _ = fs::remove_file(&paths.database);
        let _ = fs::remove_file(cfg_dir.join("thumblib.sqlite-wal"));
        let _ = fs::remove_file(cfg_dir.join("thumblib.sqlite-shm"));
        match generate_synthetic_corpus(
            &paths,
            CorpusSpec {
                asset_count: args.assets,
                seed: args.seed,
            },
        ) {
            Ok(rep) => {
                println!(
                    "CORPUS_GENERATED assets={} seed={} elapsed_ms={} table_counts={}",
                    rep.asset_count,
                    rep.seed,
                    rep.elapsed_ms,
                    serde_json::to_string(&rep.verify.table_counts).unwrap_or_default()
                );
            }
            Err(err) => {
                eprintln!("tl-bench: corpus generation failed: {err}");
                return ExitCode::FAILURE;
            }
        }
    }

    // 2. Verify corpus via compiled `tl db verify --json`.
    let verify_out = match Command::new(&tl_bin)
        .env("HOME", &home_dir)
        .arg("--config-dir")
        .arg(&cfg_dir)
        .args(["db", "verify", "--json"])
        .output()
    {
        Ok(o) => o,
        Err(err) => {
            eprintln!("tl-bench: failed to run tl db verify: {err}");
            return ExitCode::FAILURE;
        }
    };
    if !verify_out.status.success() {
        eprintln!(
            "tl-bench: tl db verify failed: {}",
            String::from_utf8_lossy(&verify_out.stderr)
        );
        return ExitCode::FAILURE;
    }

    print_environment(&args.work_dir, &paths.database);

    let cases = build_query_cases();
    let mut all_passed = true;

    if args.known_bad_unindexed {
        println!(
            "MODE=known_bad_unindexed_no_fts5 threshold_ms={:.2} iterations={}",
            args.threshold_ms, args.iterations
        );
        let control_db = args.work_dir.join("control_unindexed.sqlite");
        if let Err(err) = fs::copy(&paths.database, &control_db) {
            eprintln!("tl-bench: failed to copy control db: {err}");
            return ExitCode::FAILURE;
        }
        let db = match LibraryDb::open_existing(&control_db) {
            Ok(db) => db,
            Err(err) => {
                eprintln!("tl-bench: failed to open control db: {err}");
                return ExitCode::FAILURE;
            }
        };
        // Drop all secondary indexes to force full table scans alongside no-FTS5 LIKE queries.
        let drop_sql = "
            DROP INDEX IF EXISTS idx_folders_root_rel;
            DROP INDEX IF EXISTS idx_folders_rel;
            DROP INDEX IF EXISTS idx_folders_parent;
            DROP INDEX IF EXISTS idx_stacks_folder;
            DROP INDEX IF EXISTS idx_assets_folder_updated;
            DROP INDEX IF EXISTS idx_assets_stack;
            DROP INDEX IF EXISTS idx_assets_updated;
            DROP INDEX IF EXISTS idx_assets_parent;
            DROP INDEX IF EXISTS idx_renditions_asset_primary;
            DROP INDEX IF EXISTS idx_renditions_blake3;
            DROP INDEX IF EXISTS idx_tags_kind_name;
            DROP INDEX IF EXISTS idx_asset_tags_tag_asset;
            DROP INDEX IF EXISTS idx_stack_tags_tag_stack;
            DROP INDEX IF EXISTS idx_cfv_key_text_entity;
            DROP INDEX IF EXISTS idx_cfv_key_num_entity;
            DROP INDEX IF EXISTS idx_cfv_key_bool_entity;
            DROP INDEX IF EXISTS idx_cfv_entity;
            DROP INDEX IF EXISTS idx_agent_notes_entity;
        ";
        if let Err(err) = db.connection().execute_batch(drop_sql) {
            eprintln!("tl-bench: failed to drop indexes in control db: {err}");
            return ExitCode::FAILURE;
        }
        drop(db);

        for case in &cases {
            let mut samples = Vec::with_capacity(args.iterations);
            let cold_t0 = Instant::now();
            let db_cold = match LibraryDb::open_read_only(&control_db) {
                Ok(d) => d,
                Err(err) => {
                    eprintln!("tl-bench: open control db failed: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let hits_count = match db_cold.query_assets_unindexed_control(&case.query) {
                Ok(h) => h.len(),
                Err(err) => {
                    eprintln!("tl-bench: control query failed: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let cold_ms = cold_t0.elapsed().as_secs_f64() * 1000.0;
            drop(db_cold);

            for _ in 0..args.iterations {
                let t0 = Instant::now();
                let db_iter = match LibraryDb::open_read_only(&control_db) {
                    Ok(d) => d,
                    Err(err) => {
                        eprintln!("tl-bench: open control db failed: {err}");
                        return ExitCode::FAILURE;
                    }
                };
                if let Err(err) = db_iter.query_assets_unindexed_control(&case.query) {
                    eprintln!("tl-bench: control query failed: {err}");
                    return ExitCode::FAILURE;
                }
                samples.push(t0.elapsed().as_secs_f64() * 1000.0);
            }
            let stats = compute_stats(cold_ms, &mut samples);
            let passed = stats.p95_ms < args.threshold_ms;
            if !passed {
                all_passed = false;
            }
            println!(
                "CONTROL_CASE name={} hits={} cold_ms={:.3} p50_ms={:.3} p95_ms={:.3} p99_ms={:.3} max_ms={:.3} passed={}",
                case.name,
                hits_count,
                stats.cold_ms,
                stats.p50_ms,
                stats.p95_ms,
                stats.p99_ms,
                stats.max_ms,
                passed
            );
        }
        let _ = fs::remove_file(&control_db);
        if all_passed {
            println!("GATE_STATUS=PASS");
            return ExitCode::SUCCESS;
        }
        println!("GATE_STATUS=FAIL_LATENCY_REGRESSION_DETECTED");
        return ExitCode::FAILURE;
    }

    println!(
        "MODE=indexed_fts5_release_cli tl_bin={} threshold_ms={:.2} iterations={}",
        tl_bin.display(),
        args.threshold_ms,
        args.iterations
    );

    let db_plan = match LibraryDb::open_read_only(&paths.database) {
        Ok(d) => d,
        Err(err) => {
            eprintln!("tl-bench: open db failed: {err}");
            return ExitCode::FAILURE;
        }
    };

    let mut results = Vec::new();
    for case in &cases {
        let plan_rows = match db_plan.explain_query_plan(&case.query) {
            Ok(rows) => rows.into_iter().map(|r| r.detail).collect::<Vec<_>>(),
            Err(err) => {
                eprintln!("tl-bench: EXPLAIN QUERY PLAN failed: {err}");
                return ExitCode::FAILURE;
            }
        };

        // Cold subprocess measurement
        let cold_t0 = Instant::now();
        let cold_out = match Command::new(&tl_bin)
            .env("HOME", &home_dir)
            .arg("--config-dir")
            .arg(&cfg_dir)
            .args(&case.cli_args)
            .output()
        {
            Ok(o) => o,
            Err(err) => {
                eprintln!("tl-bench: failed to spawn tl query: {err}");
                return ExitCode::FAILURE;
            }
        };
        let cold_ms = cold_t0.elapsed().as_secs_f64() * 1000.0;
        if !cold_out.status.success() {
            eprintln!(
                "tl-bench: tl query failed for {}: {}",
                case.name,
                String::from_utf8_lossy(&cold_out.stderr)
            );
            return ExitCode::FAILURE;
        }
        let parsed: serde_json::Value = match serde_json::from_slice(&cold_out.stdout) {
            Ok(v) => v,
            Err(err) => {
                eprintln!("tl-bench: invalid JSON from tl query: {err}");
                return ExitCode::FAILURE;
            }
        };
        let hits = parsed.as_array().map_or(0, Vec::len);

        // Warm-cache end-to-end CLI subprocess measurements
        let mut cli_samples = Vec::with_capacity(args.iterations);
        for _ in 0..args.iterations {
            let t0 = Instant::now();
            let out = match Command::new(&tl_bin)
                .env("HOME", &home_dir)
                .arg("--config-dir")
                .arg(&cfg_dir)
                .args(&case.cli_args)
                .output()
            {
                Ok(o) => o,
                Err(err) => {
                    eprintln!("tl-bench: spawn tl query failed: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let elapsed = t0.elapsed().as_secs_f64() * 1000.0;
            if !out.status.success() {
                eprintln!(
                    "tl-bench: tl query failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
                return ExitCode::FAILURE;
            }
            cli_samples.push(elapsed);
        }
        let end_to_end_cli = compute_stats(cold_ms, &mut cli_samples);

        // In-process stage breakdown (open DB, query_assets, JSON serialization)
        let mut open_samples = Vec::with_capacity(args.iterations);
        let mut exec_samples = Vec::with_capacity(args.iterations);
        let mut enc_samples = Vec::with_capacity(args.iterations);
        for _ in 0..args.iterations {
            let t_open = Instant::now();
            let db_stage = match LibraryDb::open_read_only(&paths.database) {
                Ok(d) => d,
                Err(err) => {
                    eprintln!("tl-bench: open stage db failed: {err}");
                    return ExitCode::FAILURE;
                }
            };
            open_samples.push(t_open.elapsed().as_secs_f64() * 1000.0);

            let t_exec = Instant::now();
            let rows = match db_stage.query_assets(&case.query) {
                Ok(r) => r,
                Err(err) => {
                    eprintln!("tl-bench: stage query failed: {err}");
                    return ExitCode::FAILURE;
                }
            };
            exec_samples.push(t_exec.elapsed().as_secs_f64() * 1000.0);

            let t_enc = Instant::now();
            let _ = serde_json::to_string(&rows);
            enc_samples.push(t_enc.elapsed().as_secs_f64() * 1000.0);
        }
        let open_stats = compute_stats(0.0, &mut open_samples);
        let exec_stats = compute_stats(0.0, &mut exec_samples);
        let enc_stats = compute_stats(0.0, &mut enc_samples);

        let passed = end_to_end_cli.p95_ms < args.threshold_ms;
        if !passed {
            all_passed = false;
        }
        let res = CaseResult {
            name: case.name,
            hits,
            threshold_ms: args.threshold_ms,
            passed,
            end_to_end_cli,
            in_process_stages: StageBreakdown {
                db_open_p50_ms: open_stats.p50_ms,
                query_exec_p50_ms: exec_stats.p50_ms,
                query_exec_p95_ms: exec_stats.p95_ms,
                json_encode_p50_ms: enc_stats.p50_ms,
            },
            explain_query_plan: plan_rows,
        };
        if let Ok(line) = serde_json::to_string(&res) {
            println!("BENCH_CASE {line}");
        }
        results.push(res);
    }

    if all_passed {
        println!("GATE_STATUS=PASS");
        ExitCode::SUCCESS
    } else {
        println!("GATE_STATUS=FAIL");
        ExitCode::FAILURE
    }
}

fn build_query_cases() -> Vec<QueryCase> {
    vec![
        QueryCase {
            name: "filtered_tag_field_fts",
            cli_args: vec![
                "query",
                "--collection",
                "rust-deep-dives",
                "--state",
                "candidate",
                "--tag",
                "high-contrast",
                "--field",
                "platform=youtube",
                "--text",
                "borrow",
                "--limit",
                "20",
                "--json",
                "--fields",
                "asset_id,primary_path,stack_id,state,tags",
            ],
            query: AssetQuery {
                collections: vec!["rust-deep-dives".into()],
                states: vec!["candidate".into()],
                tags: vec!["high-contrast".into()],
                fields: vec![FieldPredicate {
                    key: "platform".into(),
                    value: "youtube".into(),
                }],
                text: Some("borrow".into()),
                limit: 20,
                ..AssetQuery::default()
            },
        },
        QueryCase {
            name: "folder_state_fts",
            cli_args: vec![
                "query",
                "--folder",
                "studio/2026",
                "--state",
                "testing",
                "--text",
                "legibility",
                "--limit",
                "20",
                "--json",
                "--fields",
                "asset_id,primary_path,stack_id,state,tags",
            ],
            query: AssetQuery {
                folder: Some("studio/2026".into()),
                states: vec!["testing".into()],
                text: Some("legibility".into()),
                limit: 20,
                ..AssetQuery::default()
            },
        },
        QueryCase {
            name: "stacks_only_field_fts",
            cli_args: vec![
                "query",
                "--stacks-only",
                "--field",
                "approved=true",
                "--text",
                "split",
                "--limit",
                "20",
                "--json",
                "--fields",
                "asset_id,primary_path,stack_id,state,tags",
            ],
            query: AssetQuery {
                stacks_only: true,
                fields: vec![FieldPredicate {
                    key: "approved".into(),
                    value: "true".into(),
                }],
                text: Some("split".into()),
                limit: 20,
                ..AssetQuery::default()
            },
        },
        QueryCase {
            name: "multi_tag_field_only",
            cli_args: vec![
                "query",
                "--collection",
                "ai-workflows",
                "--tag",
                "neon-glow",
                "--field",
                "platform=shorts",
                "--limit",
                "20",
                "--json",
                "--fields",
                "asset_id,primary_path,stack_id,state,tags",
            ],
            query: AssetQuery {
                collections: vec!["ai-workflows".into()],
                tags: vec!["neon-glow".into()],
                fields: vec![FieldPredicate {
                    key: "platform".into(),
                    value: "shorts".into(),
                }],
                limit: 20,
                ..AssetQuery::default()
            },
        },
    ]
}

fn compute_stats(cold_ms: f64, samples: &mut [f64]) -> LatencyStats {
    samples.sort_by(|a, b| a.total_cmp(b));
    let n = samples.len();
    let pct = |p: f64| -> f64 {
        if n == 0 {
            return 0.0;
        }
        let idx = ((p * n as f64).ceil() as usize)
            .saturating_sub(1)
            .min(n - 1);
        samples[idx]
    };
    let mean = if n == 0 {
        0.0
    } else {
        samples.iter().sum::<f64>() / n as f64
    };
    LatencyStats {
        cold_ms,
        p50_ms: pct(0.50),
        p95_ms: pct(0.95),
        p99_ms: pct(0.99),
        max_ms: samples.last().copied().unwrap_or(0.0),
        mean_ms: mean,
    }
}

fn print_environment(work_dir: &Path, db_path: &Path) {
    let cpu = fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("model name"))
                .and_then(|l| l.split_once(':'))
                .map(|(_, v)| v.trim().to_owned())
        })
        .unwrap_or_else(|| "unknown".to_owned());
    let mem = fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("MemTotal"))
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| "unknown".to_owned());
    let kernel = Command::new("uname")
        .args(["-sr"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_else(|| "unknown".to_owned());
    let rustc = Command::new("rustc")
        .arg("--version")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_else(|| "unknown".to_owned());
    let fs_type = Command::new("df")
        .arg("-T")
        .arg(work_dir)
        .output()
        .ok()
        .and_then(|o| {
            let text = String::from_utf8_lossy(&o.stdout).to_string();
            text.lines()
                .nth(1)
                .and_then(|l| l.split_whitespace().nth(1))
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| "unknown".to_owned());
    let sqlite_ver = LibraryDb::open_read_only(db_path)
        .ok()
        .and_then(|db| {
            db.connection()
                .query_row("SELECT sqlite_version()", [], |r| r.get::<_, String>(0))
                .ok()
        })
        .unwrap_or_else(|| "unknown".to_owned());

    println!(
        "ENV cpu={cpu:?} mem={mem:?} kernel={kernel:?} fs={fs_type:?} rustc={rustc:?} sqlite={sqlite_ver:?}"
    );
}
