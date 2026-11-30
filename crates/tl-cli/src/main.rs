#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::todo)
)]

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
        Err(error) => {
            if json {
                eprintln!(
                    "{}",
                    serde_json::json!({"error": error.code(), "message": error.to_string()})
                );
            } else {
                eprintln!("tl: {error}");
            }
            return ExitCode::FAILURE;
        }
    };
    if json {
        match serde_json::to_string(&paths) {
            Ok(paths) => println!("{paths}"),
            Err(error) => {
                eprintln!(
                    "{}",
                    serde_json::json!({"error": "path_encoding", "message": error.to_string()})
                );
                return ExitCode::FAILURE;
            }
        }
    } else {
        println!("Config directory {}", paths.config_dir.display());
        println!("Config file {}", paths.config_file.display());
        println!("Database {}", paths.database.display());
        println!("Shadow backups {}", paths.shadow_dir.display());
        println!("Daemon token {}", paths.daemon_token.display());
        println!("Cache directory {}", paths.cache_dir.display());
        println!("Preview cache {}", paths.preview_cache.display());
    }
    ExitCode::SUCCESS
}

fn config_paths(config_dir: Option<PathBuf>) -> Result<AppPaths, ConfigError> {
    let mut paths = AppPaths::resolve(config_dir)?;
    let config = AppConfig::load_or_create(&paths)?;
    paths.apply_cache_settings(&config);
    Ok(paths)
}
