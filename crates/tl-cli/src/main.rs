#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::todo)
)]

use std::fmt::Display;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use tl_core::config::{AppConfig, AppPaths, ConfigError};
use tl_core::storage::{
    rebuild_from_sidecars, restore_from_shadow, shadow_backup, verify_database,
};

#[derive(Parser)]
#[command(name = "tl", version, about = "ThumbLib visual asset manager")]
struct Args {
    /// Override the ThumbLib configuration directory.
    #[arg(long, global = true)]
    config_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Inspect ThumbLib configuration.
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Database maintenance, verification, shadow backups, and disaster recovery.
    Db {
        #[command(subcommand)]
        command: DbCommand,
    },
}

#[derive(Subcommand)]
enum ConfigCommand {
    /// Initialize or read settings and report the effective application paths.
    Paths {
        /// Write a JSON object to standard output.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum DbCommand {
    /// Create a validated rolling shadow backup via SQLite's Online Backup API.
    ShadowBackup {
        /// Write compact single-line JSON to standard output.
        #[arg(long)]
        json: bool,
    },
    /// Verify SQLite integrity, foreign keys, schema tables, and FTS5 index.
    Verify {
        /// Write compact single-line JSON to standard output.
        #[arg(long)]
        json: bool,
    },
    /// Reconstruct thumblib.sqlite from config.json and on-disk *.tl.json / *.tlstack.json sidecars.
    RebuildFromSidecars {
        /// Write compact single-line JSON to standard output.
        #[arg(long)]
        json: bool,
    },
    /// Restore thumblib.sqlite from a validated rolling shadow slot (default: 1).
    Restore {
        /// Shadow slot number (1..=keep).
        #[arg(long, default_value_t = 1)]
        slot: u8,
        /// Write compact single-line JSON to standard output.
        #[arg(long)]
        json: bool,
    },
}

fn main() -> ExitCode {
    let args = Args::parse();
    match args.command {
        None
        | Some(Command::Config {
            command: ConfigCommand::Paths { .. },
        }) => {
            let json = matches!(
                args.command,
                Some(Command::Config {
                    command: ConfigCommand::Paths { json: true }
                })
            );
            run_config_paths(args.config_dir, json)
        }
        Some(Command::Db { command }) => run_db(args.config_dir, command),
    }
}

fn run_config_paths(config_dir: Option<PathBuf>, json: bool) -> ExitCode {
    let paths = match config_paths(config_dir) {
        Ok((paths, _)) => paths,
        Err(error) => return report_error(json, error.code(), &error),
    };
    let mut stdout = io::stdout().lock();
    let written = if json {
        match serde_json::to_string(&paths) {
            Ok(paths) => writeln!(stdout, "{paths}"),
            Err(error) => return report_error(json, "path_encoding", &error),
        }
    } else {
        writeln!(
            stdout,
            concat!(
                "Config directory {}\n",
                "Config file {}\n",
                "Database {}\n",
                "Shadow backups {}\n",
                "Daemon token {}\n",
                "Cache directory {}\n",
                "Preview cache {}"
            ),
            paths.config_dir.display(),
            paths.config_file.display(),
            paths.database.display(),
            paths.shadow_dir.display(),
            paths.daemon_token.display(),
            paths.cache_dir.display(),
            paths.preview_cache.display(),
        )
    };
    match written.and_then(|()| stdout.flush()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => report_error(json, "output_io", &error),
    }
}

fn run_db(config_dir: Option<PathBuf>, command: DbCommand) -> ExitCode {
    match command {
        DbCommand::ShadowBackup { json } => {
            let (paths, config) = match config_paths(config_dir) {
                Ok(pair) => pair,
                Err(error) => return report_error(json, error.code(), &error),
            };
            let report = match shadow_backup(&paths, config.shadow_backups.keep) {
                Ok(report) => report,
                Err(error) => return report_error(json, error.code(), &error),
            };
            emit_output(json, &report, || {
                format!(
                    "Shadow backup created at {} ({} bytes, quick_check={}, kept={})",
                    report.backup_path.display(),
                    report.bytes,
                    report.quick_check,
                    report.kept_slots.len()
                )
            })
        }
        DbCommand::Verify { json } => {
            let (paths, _) = match config_paths(config_dir) {
                Ok(pair) => pair,
                Err(error) => return report_error(json, error.code(), &error),
            };
            let report = match verify_database(&paths.database) {
                Ok(report) => report,
                Err(error) => return report_error(json, error.code(), &error),
            };
            emit_output(json, &report, || {
                format!(
                    "Database verified: {} (quick_check={}, fk_violations={}, journal_mode={})",
                    report.database.display(),
                    report.quick_check,
                    report.foreign_key_violations,
                    report.pragmas.journal_mode
                )
            })
        }
        DbCommand::RebuildFromSidecars { json } => {
            let (paths, _) = match config_paths(config_dir) {
                Ok(pair) => pair,
                Err(error) => return report_error(json, error.code(), &error),
            };
            let report = match rebuild_from_sidecars(&paths) {
                Ok(report) => report,
                Err(error) => return report_error(json, error.code(), &error),
            };
            emit_output(json, &report, || {
                format!(
                    "Rebuilt {} from {} roots ({} asset sidecars, {} stack sidecars, {} assets, {} warnings)",
                    report.database.display(),
                    report.roots_scanned,
                    report.asset_sidecars,
                    report.stack_sidecars,
                    report.assets_indexed,
                    report.warnings.len()
                )
            })
        }
        DbCommand::Restore { slot, json } => {
            let (paths, _) = match config_paths(config_dir) {
                Ok(pair) => pair,
                Err(error) => return report_error(json, error.code(), &error),
            };
            let report = match restore_from_shadow(&paths, slot) {
                Ok(report) => report,
                Err(error) => return report_error(json, error.code(), &error),
            };
            emit_output(json, &report, || {
                format!(
                    "Restored {} from {}",
                    report.database.display(),
                    report.restored_from.display()
                )
            })
        }
    }
}

fn emit_output<T: serde::Serialize>(
    json: bool,
    value: &T,
    human: impl FnOnce() -> String,
) -> ExitCode {
    let mut stdout = io::stdout().lock();
    let written = if json {
        match serde_json::to_string(value) {
            Ok(encoded) => writeln!(stdout, "{encoded}"),
            Err(error) => return report_error(json, "json_encoding", &error),
        }
    } else {
        writeln!(stdout, "{}", human())
    };
    match written.and_then(|()| stdout.flush()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => report_error(json, "output_io", &error),
    }
}

fn report_error(json: bool, code: &str, error: &dyn Display) -> ExitCode {
    let mut stderr = io::stderr().lock();
    let _ = if json {
        writeln!(
            stderr,
            "{}",
            serde_json::json!({"error": code, "message": error.to_string()})
        )
    } else {
        writeln!(stderr, "tl: {error}")
    };
    ExitCode::FAILURE
}

fn config_paths(config_dir: Option<PathBuf>) -> Result<(AppPaths, AppConfig), ConfigError> {
    let mut paths = AppPaths::resolve(config_dir)?;
    let config = AppConfig::load_or_create(&paths)?;
    paths.apply_cache_settings(&config);
    Ok((paths, config))
}
