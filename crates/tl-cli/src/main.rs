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

fn main() -> ExitCode {
    let args = Args::parse();
    let json = matches!(
        args.command,
        Some(Command::Config {
            command: ConfigCommand::Paths { json: true }
        })
    );
    let paths = match config_paths(args.config_dir) {
        Ok(paths) => paths,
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

fn config_paths(config_dir: Option<PathBuf>) -> Result<AppPaths, ConfigError> {
    let mut paths = AppPaths::resolve(config_dir)?;
    let config = AppConfig::load_or_create(&paths)?;
    paths.apply_cache_settings(&config);
    Ok(paths)
}
