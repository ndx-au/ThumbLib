#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::todo)
)]

mod projection;

use std::fmt::Display;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use serde::Serialize;
use tl_core::config::{AppConfig, AppPaths, ConfigError};
use tl_core::domain::{AgentNote, AssetId, CustomFieldDef, CustomFieldType, StackId, TagNamespace};
use tl_core::import::{ImportOptions, import_folder};
use tl_core::ops::{
    ConvertFormat, ConvertRequest, CropRequest, OutputMode, ResampleFilter, ResizePreset,
    ResizeRequest, SystemTrash, op_convert, op_crop, op_resize, resolve_asset_target,
};
use tl_core::stacks::{
    add_to_stack, create_stack, remove_from_stack, set_stack_cover, write_through_asset,
};
use tl_core::storage::metadata::{commit_metadata, recover_metadata};
use tl_core::storage::{
    AssetQuery, EntityKind, FieldPredicate, LibraryDb, rebuild_from_sidecars, restore_from_shadow,
    shadow_backup, verify_database,
};
use tl_core::sync::{SyncError, SyncMode, sync_library};

use crate::projection::{parse_and_validate_fields, project_value};

const QUERY_ALLOWED_FIELDS: &[&str] = &[
    "asset_id",
    "stem",
    "title",
    "folder",
    "path",
    "primary_path",
    "primary_rel_path",
    "sidecar_rel_path",
    "stack_id",
    "variant_label",
    "state",
    "tags",
    "custom_fields",
    "updated_at",
    "snippet",
];

const INFO_ALLOWED_FIELDS: &[&str] = &[
    "asset_id",
    "root_id",
    "root_path",
    "folder_id",
    "folder",
    "stem",
    "title",
    "path",
    "primary_path",
    "sidecar_path",
    "sidecar_rel_path",
    "stack_id",
    "variant_label",
    "stack_order",
    "parent_asset_id",
    "state",
    "tags",
    "custom_fields",
    "renditions",
    "updated_at",
    "agent_notes",
    "stack",
];

const ROOT_ALLOWED_FIELDS: &[&str] = &["id", "label", "abs_path", "created_at"];
const FIELD_DEF_ALLOWED_FIELDS: &[&str] = &["key", "label", "field_type", "options", "sort_order"];
const STACK_ALLOWED_FIELDS: &[&str] = &[
    "stack_id",
    "title",
    "cover_asset_id",
    "sidecar_rel_path",
    "updated_at",
    "tags",
    "custom_fields",
    "agent_notes",
    "members",
];
const IMPORT_ALLOWED_FIELDS: &[&str] = &[
    "root_path",
    "imported_folder",
    "dry_run",
    "parse_xmp",
    "folders_scanned",
    "assets_created",
    "existing_sidecars_ingested",
    "renditions_indexed",
    "planned",
    "warnings",
];
const SYNC_ALLOWED_FIELDS: &[&str] = &[
    "mode",
    "roots_scanned",
    "sidecars_checked",
    "applied_from_disk",
    "applied_from_db",
    "pending_confirmation",
    "conflicts",
    "warnings",
];
const DB_ALLOWED_FIELDS: &[&str] = &[
    "database",
    "ok",
    "quick_check",
    "foreign_key_violations",
    "fts_integrity_ok",
    "pragmas",
    "table_counts",
    "backup_path",
    "kept_slots",
    "bytes",
    "restored_from",
    "recovered_sidecars",
    "verify",
    "roots_scanned",
    "asset_sidecars",
    "stack_sidecars",
    "assets_indexed",
    "fts_rows",
    "warnings",
];
const MUTATION_ALLOWED_FIELDS: &[&str] = &[
    "asset_id",
    "updated_at",
    "namespace",
    "tags",
    "key",
    "value",
    "note",
    "removed",
    "dissolved",
    "stack",
];
const OP_ALLOWED_FIELDS: &[&str] = &[
    "operation",
    "source_asset_id",
    "result_asset_id",
    "parent_asset_id",
    "stack_id",
    "output_mode",
    "output_path",
    "format",
    "width",
    "height",
    "input_bytes",
    "output_bytes",
    "quality_used",
    "blake3",
    "trashed_original",
];
const DAEMON_ALLOWED_FIELDS: &[&str] = &[
    "running",
    "status",
    "pid",
    "bind_addr",
    "ipc_socket",
    "token_path",
    "pid_path",
    "db_ok",
    "active_roots",
    "sync_queue_depth",
    "dirty",
    "pending_conflicts",
    "preview_workers",
    "version",
    "stopped",
    "cleaned_stale",
    "shadow_backup",
];

#[derive(Parser)]
#[command(name = "tl", version, about = "ThumbLib visual asset manager")]
struct Args {
    /// Override the ThumbLib configuration directory.
    #[arg(long, global = true)]
    config_dir: Option<PathBuf>,
    /// Write compact single-line JSON to standard output.
    #[arg(long, global = true)]
    json: bool,
    /// Restrict JSON output strictly to a comma-separated list of allowed fields.
    #[arg(long, global = true)]
    fields: Option<String>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Launch the ThumbLib desktop studio GUI (`thumblib`).
    Gui {
        /// Optional folder or asset path to focus on startup.
        #[arg(long)]
        open: Option<PathBuf>,
        /// Pass through additional flags directly to `thumblib` (e.g. `-- --print-paths`).
        #[arg(last = true)]
        extra_args: Vec<String>,
    },
    /// Inspect ThumbLib configuration.
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Manage registered Library Roots.
    Roots {
        #[command(subcommand)]
        command: RootsCommand,
    },
    /// Recursively import a folder, grouping stems and optionally ingesting legacy .xmp/EXIF/IPTC.
    Import {
        folder: PathBuf,
        #[arg(long)]
        parse_xmp: bool,
        #[arg(long)]
        dry_run: bool,
    },
    /// Synchronize SQLite and on-disk *.tl.json / *.tlstack.json sidecars.
    Sync {
        #[arg(long, conflicts_with_all = ["prefer_db", "report"])]
        prefer_disk: bool,
        #[arg(long, conflicts_with_all = ["prefer_disk", "report"])]
        prefer_db: bool,
        #[arg(long, conflicts_with_all = ["prefer_disk", "prefer_db"])]
        report: bool,
    },
    /// Query indexed thumbnails via filters and FTS5 full-text search.
    Query {
        #[arg(long)]
        folder: Option<String>,
        #[arg(long = "collection")]
        collections: Vec<String>,
        #[arg(long = "state")]
        states: Vec<String>,
        #[arg(long = "tag")]
        tags: Vec<String>,
        #[arg(long = "field")]
        field_filters: Vec<String>,
        #[arg(long)]
        text: Option<String>,
        #[arg(long)]
        stacks_only: bool,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Inspect a single logical asset by AssetId or path.
    Info {
        target: String,
        #[arg(long)]
        include_notes: bool,
        #[arg(long)]
        include_stack: bool,
    },
    /// Add or remove typed taxonomy tags (user, collection, state) on an asset.
    Tag {
        #[command(subcommand)]
        command: TagCommand,
    },
    /// Manage custom field schemas and typed asset values.
    Field {
        #[command(subcommand)]
        command: FieldCommand,
    },
    /// Manage the local ThumbLib daemon (`start`, `status`, `stop`).
    Daemon {
        #[command(subcommand)]
        command: DaemonCommand,
    },
    /// Run the ThumbLib MCP server (`rmcp`) over stdio or Streamable HTTP.
    Mcp {
        /// Transport: `stdio` (default) or `http` (loopback Streamable HTTP + bearer token).
        #[arg(long, default_value = "stdio")]
        transport: String,
        /// Optional loopback bind override for `--transport http` (default `127.0.0.1:0`).
        #[arg(long)]
        bind: Option<String>,
    },
    /// Author chronological agent or creator notes on an asset.
    Note {
        #[command(subcommand)]
        command: NoteCommand,
    },
    /// Create and manage thumbnail stacks.
    Stack {
        #[command(subcommand)]
        command: StackCommand,
    },
    /// Built-in non-destructive image operations (resize, crop, convert, YouTube <= 2 MB solver).
    Op {
        #[command(subcommand)]
        command: OpCommand,
    },
    /// Database maintenance, verification, shadow backups, and disaster recovery.
    Db {
        #[command(subcommand)]
        command: DbCommand,
    },
}

#[derive(Subcommand)]
enum OpCommand {
    /// Resize an indexed asset using explicit dimensions, percentage scale, or creator presets.
    Resize {
        target: String,
        #[arg(long)]
        width: Option<u32>,
        #[arg(long)]
        height: Option<u32>,
        #[arg(long)]
        scale: Option<f32>,
        #[arg(long)]
        preset: Option<String>,
        #[arg(long, default_value_t = false)]
        no_aspect_lock: bool,
        #[arg(long, default_value = "lanczos3")]
        filter: String,
        #[arg(long, conflicts_with = "overwrite")]
        as_variant: bool,
        #[arg(long, conflicts_with = "as_variant")]
        overwrite: bool,
        #[arg(long)]
        no_trash: bool,
    },
    /// Crop an indexed asset to an exact pixel rectangle (with canvas bounds validation).
    Crop {
        target: String,
        #[arg(long)]
        x: u32,
        #[arg(long)]
        y: u32,
        #[arg(long)]
        width: u32,
        #[arg(long)]
        height: u32,
        #[arg(long, conflicts_with = "overwrite")]
        as_variant: bool,
        #[arg(long, conflicts_with = "as_variant")]
        overwrite: bool,
        #[arg(long)]
        no_trash: bool,
    },
    /// Convert an indexed asset to PNG, JPEG, WebP, AVIF, or JXL (with optional --max-kb solver).
    Convert {
        target: String,
        #[arg(long)]
        format: String,
        #[arg(long, default_value_t = 85)]
        quality: u8,
        #[arg(long)]
        strip_metadata: bool,
        #[arg(long)]
        max_kb: Option<u32>,
        #[arg(long, conflicts_with = "overwrite")]
        as_variant: bool,
        #[arg(long, conflicts_with = "as_variant")]
        overwrite: bool,
        #[arg(long)]
        no_trash: bool,
    },
}

#[derive(Subcommand)]
enum ConfigCommand {
    /// Initialize or read settings and report the effective application paths.
    Paths,
}

#[derive(Subcommand)]
enum DaemonCommand {
    /// Start the local loopback/IPC daemon.
    Start {
        /// Run in the foreground instead of spawning a detached background daemon.
        #[arg(long)]
        foreground: bool,
        /// Optional loopback bind address override (e.g. `127.0.0.1:47821` or `127.0.0.1:0`).
        #[arg(long)]
        bind: Option<String>,
    },
    /// Check daemon running state, PID, endpoints, and SQLite health.
    Status,
    /// Gracefully stop the running daemon, flushing any dirty shadow backup.
    Stop,
}

#[derive(Subcommand)]
enum RootsCommand {
    /// List registered Library Roots.
    List,
    /// Register an OS directory as a Library Root.
    Add {
        path: PathBuf,
        #[arg(long)]
        label: Option<String>,
    },
    /// Unregister a Library Root (never deletes OS files).
    Remove { path: PathBuf },
}

#[derive(Subcommand)]
enum TagCommand {
    /// Attach one or more typed tags to an asset.
    Add {
        target: String,
        #[arg(long = "type")]
        namespace: String,
        #[arg(required = true)]
        values: Vec<String>,
    },
    /// Remove one or more typed tags from an asset.
    Rm {
        target: String,
        #[arg(long = "type")]
        namespace: String,
        #[arg(required = true)]
        values: Vec<String>,
    },
}

#[derive(Subcommand)]
enum FieldCommand {
    /// Define or update a custom field schema in config.json and SQLite.
    Define {
        key: String,
        #[arg(long)]
        label: String,
        #[arg(long = "type")]
        field_type: String,
        #[arg(long = "option")]
        options: Vec<String>,
        #[arg(long, default_value_t = 0)]
        sort_order: i32,
    },
    /// List all defined custom field schemas.
    List,
    /// Set a validated typed custom field value on an asset.
    Set {
        target: String,
        key: String,
        value: String,
    },
    /// Remove a custom field value from an asset.
    Rm { target: String, key: String },
}

#[derive(Subcommand)]
enum NoteCommand {
    /// Append a timestamped note to an asset.
    Add {
        target: String,
        #[arg(long)]
        author: String,
        message: String,
    },
}

#[derive(Subcommand)]
enum StackCommand {
    /// Create a stack from one or more assets.
    Create {
        #[arg(required = true)]
        assets: Vec<String>,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        slug: Option<String>,
        #[arg(long)]
        cover: Option<String>,
    },
    /// Add one or more assets to an existing stack.
    Add {
        stack_id: String,
        #[arg(required = true)]
        assets: Vec<String>,
    },
    /// Remove an asset from a stack (promoting merged metadata into `<stem>.tl.json`).
    Remove { stack_id: String, asset: String },
    /// Designate a stack member as the stack cover.
    SetCover { stack_id: String, asset: String },
}

#[derive(Subcommand)]
enum DbCommand {
    /// Create a validated rolling shadow backup via SQLite's Online Backup API.
    ShadowBackup,
    /// Verify SQLite integrity, foreign keys, schema tables, and FTS5 index.
    Verify,
    /// Reconstruct thumblib.sqlite from config.json and on-disk *.tl.json / *.tlstack.json sidecars.
    RebuildFromSidecars,
    /// Finish publishing committed metadata after resolving a sidecar write error.
    RecoverMetadata,
    /// Restore thumblib.sqlite from a validated rolling shadow slot (default: 1).
    Restore {
        #[arg(long, default_value_t = 1)]
        slot: u8,
    },
}

fn main() -> ExitCode {
    let args = Args::parse();
    let json = args.json;
    let fields = args.fields.as_deref();

    match args.command {
        None
        | Some(Command::Config {
            command: ConfigCommand::Paths,
        }) => run_config_paths(args.config_dir, json),
        Some(Command::Roots { command }) => run_roots(args.config_dir, command, json, fields),
        Some(Command::Import {
            folder,
            parse_xmp,
            dry_run,
        }) => run_import(args.config_dir, folder, parse_xmp, dry_run, json, fields),
        Some(Command::Sync {
            prefer_disk,
            prefer_db,
            report,
        }) => {
            let mode = if prefer_disk {
                SyncMode::PreferDisk
            } else if prefer_db {
                SyncMode::PreferDb
            } else if report {
                SyncMode::Report
            } else {
                SyncMode::Auto
            };
            run_sync(args.config_dir, mode, json, fields)
        }
        Some(Command::Query {
            folder,
            collections,
            states,
            tags,
            field_filters,
            text,
            stacks_only,
            limit,
        }) => run_query(
            args.config_dir,
            folder,
            collections,
            states,
            tags,
            field_filters,
            text,
            stacks_only,
            limit,
            json,
            fields,
        ),
        Some(Command::Info {
            target,
            include_notes,
            include_stack,
        }) => run_info(
            args.config_dir,
            &target,
            include_notes,
            include_stack,
            json,
            fields,
        ),
        Some(Command::Tag { command }) => run_tag(args.config_dir, command, json, fields),
        Some(Command::Field { command }) => run_field(args.config_dir, command, json, fields),
        Some(Command::Note { command }) => run_note(args.config_dir, command, json, fields),
        Some(Command::Stack { command }) => run_stack(args.config_dir, command, json, fields),
        Some(Command::Gui { open, extra_args }) => {
            run_gui(args.config_dir, open, &extra_args, json)
        }
        Some(Command::Op { command }) => run_op(args.config_dir, command, json, fields),
        Some(Command::Db { command }) => run_db(args.config_dir, command, json, fields),
        Some(Command::Daemon { command }) => run_daemon(args.config_dir, command, json, fields),
        Some(Command::Mcp { transport, bind }) => {
            run_mcp(args.config_dir, &transport, bind.as_deref())
        }
    }
}

fn run_mcp(config_dir: Option<PathBuf>, transport: &str, bind: Option<&str>) -> ExitCode {
    let (paths, _config) = match config_paths(config_dir) {
        Ok(pair) => pair,
        Err(error) => return report_error(false, error.code(), &error),
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => return report_error(false, "runtime_error", &err),
    };
    let result = match transport.to_ascii_lowercase().as_str() {
        "stdio" => runtime.block_on(tl_daemon::run_stdio(paths)),
        "http" => runtime.block_on(tl_daemon::run_http(paths, bind)),
        other => {
            return report_error(
                false,
                "invalid_transport",
                &format!("unknown MCP transport `{other}`; expected `stdio` or `http`"),
            );
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => report_error(false, err.code(), &err),
    }
}

const DAEMON_START_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
const DAEMON_CHILD_CLEANUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
const DAEMON_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(50);

fn cleanup_failed_daemon_start(
    child: &mut std::process::Child,
    paths: &tl_core::config::AppPaths,
) -> Result<(), std::io::Error> {
    let pid = child.id();
    if child.try_wait()?.is_none() {
        child.kill()?;
        let deadline = std::time::Instant::now() + DAEMON_CHILD_CLEANUP_TIMEOUT;
        while child.try_wait()?.is_none() {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "failed to reap the daemon child",
                ));
            }
            std::thread::sleep(DAEMON_POLL_INTERVAL.min(remaining));
        }
    }
    if let Ok(Some(info)) = tl_daemon::read_pid_info(paths)
        && info.pid == pid
    {
        tl_daemon::cleanup_pid_and_socket(
            paths,
            info.ipc_socket.as_deref().map(std::path::Path::new),
        );
    }
    Ok(())
}

fn run_daemon(
    config_dir: Option<PathBuf>,
    command: DaemonCommand,
    json: bool,
    fields: Option<&str>,
) -> ExitCode {
    let projected = match parse_and_validate_fields(fields, DAEMON_ALLOWED_FIELDS) {
        Ok(f) => f,
        Err(err) => return report_error(json, err.code, &err.message),
    };
    let (paths, config) = match config_paths(config_dir) {
        Ok(pair) => pair,
        Err(error) => return report_error(json, error.code(), &error),
    };

    match command {
        DaemonCommand::Start { foreground, bind } => {
            let effective_bind = bind.as_deref().unwrap_or(&config.daemon.bind_addr);
            if let Err(msg) = tl_core::config::parse_loopback_bind_addr(effective_bind) {
                return report_error(json, "invalid_bind_address", &msg);
            }
            if foreground {
                let rt = match tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(err) => return report_error(json, "runtime_init", &err),
                };
                return rt.block_on(async move {
                    let handle =
                        match tl_daemon::start_daemon(paths.clone(), config, bind.as_deref()).await
                        {
                            Ok(h) => h,
                            Err(err) => return report_error(json, err.code(), &err),
                        };
                    match handle.wait_for_shutdown().await {
                        Ok(_) => ExitCode::SUCCESS,
                        Err(err) => report_error(json, err.code(), &err),
                    }
                });
            }

            let configured_socket = config.daemon.effective_ipc_socket(&paths);
            match tl_daemon::inspect_or_clean_stale_pid(&paths, configured_socket.as_deref()) {
                Ok(Some(existing)) => {
                    return report_error(
                        json,
                        "daemon_already_running",
                        &format!(
                            "daemon is already running (pid {} on {})",
                            existing.pid, existing.bind_addr
                        ),
                    );
                }
                Ok(None) => {}
                Err(err) => return report_error(json, err.code(), &err),
            }

            let exe = match std::env::current_exe() {
                Ok(exe) => exe,
                Err(err) => return report_error(json, "daemon_spawn", &err),
            };
            let mut child_cmd = std::process::Command::new(exe);
            child_cmd
                .arg("--config-dir")
                .arg(&paths.config_dir)
                .arg("daemon")
                .arg("start")
                .arg("--foreground");
            if let Some(bind_addr) = &bind {
                child_cmd.arg("--bind").arg(bind_addr);
            }
            child_cmd
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());

            let deadline = std::time::Instant::now() + DAEMON_START_TIMEOUT;
            let mut child = match child_cmd.spawn() {
                Ok(c) => c,
                Err(err) => return report_error(json, "daemon_spawn", &err),
            };

            let failure = loop {
                match child.try_wait() {
                    Ok(Some(status)) => {
                        break (
                            "daemon_start_failed",
                            format!("background daemon exited with {status}"),
                        );
                    }
                    Err(err) => {
                        break (
                            "daemon_start_failed",
                            format!("could not inspect background daemon: {err}"),
                        );
                    }
                    Ok(None) => {}
                }
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                if remaining.is_zero() {
                    break (
                        "daemon_start_timeout",
                        "timed out waiting for daemon health endpoint to become ready".to_owned(),
                    );
                }
                if let Ok(Some(pid_info)) = tl_daemon::read_pid_info(&paths)
                    && pid_info.pid == child.id()
                    && let Ok(token) = tl_daemon::auth::read_daemon_token(&paths.daemon_token)
                    && let Ok(health) = tl_daemon::fetch_health_http_with_timeout(
                        &pid_info.bind_addr,
                        &token,
                        remaining.min(tl_daemon::DAEMON_STATUS_TIMEOUT),
                    )
                    && health.pid == pid_info.pid
                {
                    let payload = serde_json::json!({
                        "running": true,
                        "status": health.status,
                        "pid": health.pid,
                        "bind_addr": health.bind_addr,
                        "ipc_socket": health.ipc_socket,
                        "token_path": paths.daemon_token.display().to_string(),
                        "pid_path": paths.daemon_pid.display().to_string(),
                        "db_ok": health.db_ok,
                        "active_roots": health.active_roots,
                        "sync_queue_depth": health.sync_queue_depth,
                        "dirty": health.dirty,
                        "pending_conflicts": health.pending_conflicts,
                        "preview_workers": health.preview_workers,
                        "version": health.version,
                    });
                    return emit_output(json, projected.as_deref(), &payload, || {
                        format!(
                            "ThumbLib daemon started (pid {}, listening on {})",
                            health.pid, health.bind_addr
                        )
                    });
                }
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                std::thread::sleep(DAEMON_POLL_INTERVAL.min(remaining));
            };
            let (code, mut message) = failure;
            if let Err(err) = cleanup_failed_daemon_start(&mut child, &paths) {
                message.push_str(&format!("; cleanup failed: {err}"));
            }
            report_error(json, code, &message)
        }
        DaemonCommand::Status => {
            let configured_socket = config.daemon.effective_ipc_socket(&paths);
            let pid_info =
                match tl_daemon::inspect_or_clean_stale_pid(&paths, configured_socket.as_deref()) {
                    Ok(info) => info,
                    Err(err) => return report_error(json, err.code(), &err),
                };
            let Some(info) = pid_info else {
                let db_ok = verify_database(&paths.database)
                    .map(|r| r.ok)
                    .unwrap_or(false);
                let payload = serde_json::json!({
                    "running": false,
                    "status": "stopped",
                    "pid": serde_json::Value::Null,
                    "bind_addr": config.daemon.bind_addr,
                    "ipc_socket": configured_socket.map(|p| p.display().to_string()),
                    "token_path": paths.daemon_token.display().to_string(),
                    "pid_path": paths.daemon_pid.display().to_string(),
                    "db_ok": db_ok,
                    "active_roots": 0,
                    "sync_queue_depth": 0,
                    "version": env!("CARGO_PKG_VERSION"),
                });
                return emit_output(json, projected.as_deref(), &payload, || {
                    "ThumbLib daemon is stopped".to_owned()
                });
            };

            let token = match tl_daemon::auth::read_daemon_token(&paths.daemon_token) {
                Ok(t) => t,
                Err(err) => return report_error(json, err.code(), &err),
            };
            match tl_daemon::fetch_health_http(&info.bind_addr, &token) {
                Ok(health) => {
                    let payload = serde_json::json!({
                        "running": true,
                        "status": health.status,
                        "pid": health.pid,
                        "bind_addr": health.bind_addr,
                        "ipc_socket": health.ipc_socket,
                        "token_path": paths.daemon_token.display().to_string(),
                        "pid_path": paths.daemon_pid.display().to_string(),
                        "db_ok": health.db_ok,
                        "active_roots": health.active_roots,
                        "sync_queue_depth": health.sync_queue_depth,
                        "dirty": health.dirty,
                        "pending_conflicts": health.pending_conflicts,
                        "preview_workers": health.preview_workers,
                        "version": health.version,
                    });
                    emit_output(json, projected.as_deref(), &payload, || {
                        format!(
                            "ThumbLib daemon running (pid {}, bind {}, db_ok={}, roots={})",
                            health.pid, health.bind_addr, health.db_ok, health.active_roots
                        )
                    })
                }
                Err(err) => report_error(json, err.code(), &err),
            }
        }
        DaemonCommand::Stop => {
            let configured_socket = config.daemon.effective_ipc_socket(&paths);
            let had_pid_file = paths.daemon_pid.exists();
            let pid_info =
                match tl_daemon::inspect_or_clean_stale_pid(&paths, configured_socket.as_deref()) {
                    Ok(info) => info,
                    Err(err) => return report_error(json, err.code(), &err),
                };
            let Some(info) = pid_info else {
                let payload = serde_json::json!({
                    "running": false,
                    "stopped": true,
                    "cleaned_stale": had_pid_file,
                    "pid": serde_json::Value::Null,
                });
                return emit_output(json, projected.as_deref(), &payload, || {
                    if had_pid_file {
                        "Cleaned stale ThumbLib daemon PID/socket files".to_owned()
                    } else {
                        "ThumbLib daemon is not running".to_owned()
                    }
                });
            };

            let token = match tl_daemon::auth::read_daemon_token(&paths.daemon_token) {
                Ok(t) => t,
                Err(err) => return report_error(json, err.code(), &err),
            };
            let deadline = std::time::Instant::now() + tl_daemon::DAEMON_STOP_TIMEOUT;
            if let Err(err) = tl_daemon::request_shutdown_http_with_timeout(
                &info.bind_addr,
                &token,
                deadline.saturating_duration_since(std::time::Instant::now()),
            ) {
                return report_error(json, err.code(), &err);
            }

            while tl_daemon::is_process_alive(info.pid) {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                if remaining.is_zero() {
                    return report_error(
                        json,
                        "daemon_stop_timeout",
                        &format!(
                            "daemon {} did not stop before the shutdown deadline",
                            info.pid
                        ),
                    );
                }
                std::thread::sleep(DAEMON_POLL_INTERVAL.min(remaining));
            }
            if let Ok(Some(current)) = tl_daemon::read_pid_info(&paths)
                && current == info
            {
                tl_daemon::cleanup_pid_and_socket(
                    &paths,
                    info.ipc_socket.as_deref().map(std::path::Path::new),
                );
            }
            let payload = serde_json::json!({
                "running": false,
                "stopped": true,
                "cleaned_stale": false,
                "pid": info.pid,
                "bind_addr": info.bind_addr,
            });
            emit_output(json, projected.as_deref(), &payload, || {
                format!("Stopped ThumbLib daemon (pid {})", info.pid)
            })
        }
    }
}

fn run_op(
    config_dir: Option<PathBuf>,
    command: OpCommand,
    json: bool,
    fields: Option<&str>,
) -> ExitCode {
    let projected = match parse_and_validate_fields(fields, OP_ALLOWED_FIELDS) {
        Ok(f) => f,
        Err(err) => return report_error(json, err.code, &err.message),
    };
    let (paths, _) = match config_paths(config_dir) {
        Ok(pair) => pair,
        Err(error) => return report_error(json, error.code(), &error),
    };
    let mut db = match LibraryDb::open(&paths) {
        Ok(db) => db,
        Err(error) => return report_error(json, error.code(), &error),
    };

    let trash = SystemTrash;
    let outcome = match command {
        OpCommand::Resize {
            target,
            width,
            height,
            scale,
            preset,
            no_aspect_lock,
            filter,
            as_variant,
            overwrite,
            no_trash,
        } => {
            let parsed_preset = match preset {
                Some(raw) => match raw.parse::<ResizePreset>() {
                    Ok(p) => Some(p),
                    Err(msg) => return report_error(json, "invalid_op_arguments", &msg),
                },
                None => None,
            };
            let parsed_filter = match filter.parse::<ResampleFilter>() {
                Ok(f) => f,
                Err(msg) => return report_error(json, "invalid_op_arguments", &msg),
            };
            let _ = as_variant;
            let output_mode = if overwrite {
                OutputMode::Overwrite {
                    use_trash: !no_trash,
                }
            } else {
                OutputMode::NewStackVariant
            };
            let asset = match resolve_asset_target(&db, &target) {
                Ok(a) => a,
                Err(error) => return report_error(json, error.code(), &error),
            };
            let req = ResizeRequest {
                width,
                height,
                scale_percent: scale,
                preset: parsed_preset,
                keep_aspect: !no_aspect_lock,
                filter: parsed_filter,
                output_mode,
            };
            op_resize(&mut db, asset.asset_id, &req, &trash)
        }
        OpCommand::Crop {
            target,
            x,
            y,
            width,
            height,
            as_variant,
            overwrite,
            no_trash,
        } => {
            let _ = as_variant;
            let output_mode = if overwrite {
                OutputMode::Overwrite {
                    use_trash: !no_trash,
                }
            } else {
                OutputMode::NewStackVariant
            };
            let asset = match resolve_asset_target(&db, &target) {
                Ok(a) => a,
                Err(error) => return report_error(json, error.code(), &error),
            };
            let req = CropRequest {
                x,
                y,
                width,
                height,
                output_mode,
            };
            op_crop(&mut db, asset.asset_id, &req, &trash)
        }
        OpCommand::Convert {
            target,
            format,
            quality,
            strip_metadata,
            max_kb,
            as_variant,
            overwrite,
            no_trash,
        } => {
            let parsed_format = match format.parse::<ConvertFormat>() {
                Ok(f) => f,
                Err(msg) => return report_error(json, "invalid_op_arguments", &msg),
            };
            let output_mode = if overwrite {
                OutputMode::Overwrite {
                    use_trash: !no_trash,
                }
            } else if as_variant {
                OutputMode::NewStackVariant
            } else {
                OutputMode::SiblingRendition
            };
            let asset = match resolve_asset_target(&db, &target) {
                Ok(a) => a,
                Err(error) => return report_error(json, error.code(), &error),
            };
            let req = ConvertRequest {
                format: parsed_format,
                quality,
                strip_metadata,
                max_kb,
                output_mode,
            };
            op_convert(&mut db, asset.asset_id, &req, &trash)
        }
    };

    match outcome {
        Ok(res) => emit_output(json, projected.as_deref(), &res, || {
            format!(
                "{} -> {} ({}x{}, {} bytes, blake3 {})",
                res.operation,
                res.output_path.display(),
                res.width,
                res.height,
                res.output_bytes,
                res.blake3
            )
        }),
        Err(error) => report_error(json, error.code(), &error),
    }
}

fn resolve_gui_binary() -> PathBuf {
    if let Ok(explicit) = std::env::var("THUMBLIB_GUI_BIN")
        && !explicit.trim().is_empty()
    {
        return PathBuf::from(explicit);
    }
    let bin_name = if cfg!(windows) {
        "thumblib.exe"
    } else {
        "thumblib"
    };
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join(bin_name);
        if sibling.is_file() {
            return sibling;
        }
    }
    PathBuf::from(bin_name)
}

fn run_gui(
    config_dir: Option<PathBuf>,
    open: Option<PathBuf>,
    extra_args: &[String],
    json: bool,
) -> ExitCode {
    if let Err(error) = config_paths(config_dir.clone()) {
        return report_error(json, error.code(), &error);
    }
    let gui_bin = resolve_gui_binary();
    let mut cmd = std::process::Command::new(&gui_bin);
    if let Some(dir) = config_dir {
        cmd.arg("--config-dir").arg(dir);
    }
    if let Some(path) = open {
        cmd.arg("--open").arg(path);
    }
    cmd.args(extra_args);
    match cmd.status() {
        Ok(status) if status.success() => ExitCode::SUCCESS,
        Ok(status) => {
            let code = status.code().unwrap_or(1);
            let msg = format!("thumblib exited with status {code}");
            report_error(json, "gui_launch_failed", &msg)
        }
        Err(error) => {
            let msg = format!("failed to launch GUI binary {}: {error}", gui_bin.display());
            report_error(json, "gui_launch_failed", &msg)
        }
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

fn run_roots(
    config_dir: Option<PathBuf>,
    command: RootsCommand,
    json: bool,
    fields: Option<&str>,
) -> ExitCode {
    let projected = match parse_and_validate_fields(fields, ROOT_ALLOWED_FIELDS) {
        Ok(f) => f,
        Err(err) => return report_error(json, err.code, &err.message),
    };
    let (paths, _) = match config_paths(config_dir) {
        Ok(pair) => pair,
        Err(error) => return report_error(json, error.code(), &error),
    };
    let db = match LibraryDb::open(&paths) {
        Ok(db) => db,
        Err(error) => return report_error(json, error.code(), &error),
    };
    match command {
        RootsCommand::List => {
            let roots = match db.list_roots() {
                Ok(r) => r,
                Err(error) => return report_error(json, error.code(), &error),
            };
            emit_output(json, projected.as_deref(), &roots, || {
                if roots.is_empty() {
                    "No registered Library Roots.".to_owned()
                } else {
                    roots
                        .iter()
                        .map(|r| format!("{}  {}  {}", r.id, r.label, r.abs_path.display()))
                        .collect::<Vec<_>>()
                        .join("\n")
                }
            })
        }
        RootsCommand::Add { path, label } => {
            let abs = match std::fs::canonicalize(&path) {
                Ok(p) => p,
                Err(_) if path.is_absolute() => path,
                Err(err) => {
                    return report_error(
                        json,
                        "invalid_root_path",
                        &format!("cannot resolve root path {}: {err}", path.display()),
                    );
                }
            };
            let record = match db.add_root(Some(&paths), &abs, label.as_deref()) {
                Ok(r) => r,
                Err(error) => return report_error(json, error.code(), &error),
            };
            emit_output(json, projected.as_deref(), &record, || {
                format!(
                    "Added root {} ({}) at {}",
                    record.id,
                    record.label,
                    record.abs_path.display()
                )
            })
        }
        RootsCommand::Remove { path } => {
            let abs = std::fs::canonicalize(&path).unwrap_or(path);
            let removed = match db.remove_root(Some(&paths), &abs) {
                Ok(r) => r,
                Err(error) => return report_error(json, error.code(), &error),
            };
            let payload = serde_json::json!({
                "abs_path": abs,
                "removed": removed
            });
            emit_output(json, None, &payload, || {
                if removed {
                    format!("Removed root {}", abs.display())
                } else {
                    format!("Root not registered: {}", abs.display())
                }
            })
        }
    }
}

fn run_import(
    config_dir: Option<PathBuf>,
    folder: PathBuf,
    parse_xmp: bool,
    dry_run: bool,
    json: bool,
    fields: Option<&str>,
) -> ExitCode {
    let projected = match parse_and_validate_fields(fields, IMPORT_ALLOWED_FIELDS) {
        Ok(f) => f,
        Err(err) => return report_error(json, err.code, &err.message),
    };
    let (paths, _) = match config_paths(config_dir) {
        Ok(pair) => pair,
        Err(error) => return report_error(json, error.code(), &error),
    };
    if let Some(client) = tl_daemon::DaemonClient::discover(&paths) {
        let report = match client.import_folder(&tl_daemon::ImportRequest {
            folder,
            parse_xmp,
            dry_run,
            register_root: false,
            root_label: None,
        }) {
            Ok(r) => r,
            Err(error) => return report_error(json, error.code(), &error),
        };
        return emit_output(json, projected.as_deref(), &report, || {
            format!(
                "Imported {} (dry_run={}, folders={}, created={}, existing={}, renditions={}, warnings={})",
                report.imported_folder.display(),
                report.dry_run,
                report.folders_scanned,
                report.assets_created,
                report.existing_sidecars_ingested,
                report.renditions_indexed,
                report.warnings.len()
            )
        });
    }
    let mut db = match LibraryDb::open(&paths) {
        Ok(db) => db,
        Err(error) => return report_error(json, error.code(), &error),
    };
    let report = match import_folder(
        &mut db,
        &paths,
        &folder,
        ImportOptions { parse_xmp, dry_run },
    ) {
        Ok(r) => r,
        Err(error) => return report_error(json, error.code(), &error),
    };
    emit_output(json, projected.as_deref(), &report, || {
        format!(
            "Imported {} (dry_run={}, folders={}, created={}, existing={}, renditions={}, warnings={})",
            report.imported_folder.display(),
            report.dry_run,
            report.folders_scanned,
            report.assets_created,
            report.existing_sidecars_ingested,
            report.renditions_indexed,
            report.warnings.len()
        )
    })
}

fn run_sync(
    config_dir: Option<PathBuf>,
    mode: SyncMode,
    json: bool,
    fields: Option<&str>,
) -> ExitCode {
    let projected = match parse_and_validate_fields(fields, SYNC_ALLOWED_FIELDS) {
        Ok(f) => f,
        Err(err) => return report_error(json, err.code, &err.message),
    };
    let (paths, _) = match config_paths(config_dir) {
        Ok(pair) => pair,
        Err(error) => return report_error(json, error.code(), &error),
    };
    let mut db = match LibraryDb::open(&paths) {
        Ok(db) => db,
        Err(error) => return report_error(json, error.code(), &error),
    };
    let report = match sync_library(&mut db, &paths, mode) {
        Ok(r) => r,
        Err(error) => return report_error(json, error.code(), &error),
    };
    emit_output(json, projected.as_deref(), &report, || {
        format!(
            "Sync complete (checked={}, applied_disk={}, applied_db={}, pending={}, conflicts={}, warnings={})",
            report.sidecars_checked,
            report.applied_from_disk,
            report.applied_from_db,
            report.pending_confirmation,
            report.conflicts.len(),
            report.warnings.len()
        )
    })
}

#[allow(clippy::too_many_arguments)]
fn run_query(
    config_dir: Option<PathBuf>,
    folder: Option<String>,
    collections: Vec<String>,
    states: Vec<String>,
    tags: Vec<String>,
    field_filters: Vec<String>,
    text: Option<String>,
    stacks_only: bool,
    limit: usize,
    json: bool,
    fields: Option<&str>,
) -> ExitCode {
    let projected = match parse_and_validate_fields(fields, QUERY_ALLOWED_FIELDS) {
        Ok(f) => f,
        Err(err) => return report_error(json, err.code, &err.message),
    };
    let mut parsed_fields = Vec::with_capacity(field_filters.len());
    for raw in field_filters {
        let Some((key, val)) = raw.split_once('=') else {
            return report_error(
                json,
                "invalid_field_filter",
                &format!("--field expects key=value, got {raw:?}"),
            );
        };
        parsed_fields.push(FieldPredicate {
            key: key.trim().to_owned(),
            value: val.trim().to_owned(),
        });
    }
    let paths = match AppPaths::resolve(config_dir) {
        Ok(p) => p,
        Err(error) => return report_error(json, error.code(), &error),
    };
    if let Some(client) = tl_daemon::DaemonClient::discover(&paths) {
        let mut qs_parts = Vec::new();
        if let Some(f) = &folder {
            qs_parts.push(format!("folder={}", tl_daemon::client::url_encode(f)));
        }
        if !collections.is_empty() {
            qs_parts.push(format!(
                "collection={}",
                tl_daemon::client::url_encode(&collections.join(","))
            ));
        }
        if !states.is_empty() {
            qs_parts.push(format!(
                "state={}",
                tl_daemon::client::url_encode(&states.join(","))
            ));
        }
        if !tags.is_empty() {
            qs_parts.push(format!(
                "tag={}",
                tl_daemon::client::url_encode(&tags.join(","))
            ));
        }
        if !parsed_fields.is_empty() {
            let joined = parsed_fields
                .iter()
                .map(|fp| format!("{}={}", fp.key, fp.value))
                .collect::<Vec<_>>()
                .join(",");
            qs_parts.push(format!("field={}", tl_daemon::client::url_encode(&joined)));
        }
        if let Some(t) = &text {
            qs_parts.push(format!("text={}", tl_daemon::client::url_encode(t)));
        }
        if stacks_only {
            qs_parts.push("stacks_only=true".to_owned());
        }
        qs_parts.push(format!("limit={limit}"));
        let resp = match client.list_assets(&qs_parts.join("&")) {
            Ok(v) => v,
            Err(error) => return report_error(json, error.code(), &error),
        };
        let assets_val = resp
            .get("assets")
            .cloned()
            .unwrap_or_else(|| serde_json::json!([]));
        return emit_output(json, projected.as_deref(), &assets_val, || {
            let arr = assets_val.as_array();
            if arr.is_none_or(Vec::is_empty) {
                "No matching assets.".to_owned()
            } else {
                arr.into_iter()
                    .flatten()
                    .map(|h| {
                        format!(
                            "{}  [{}]  {}",
                            h["asset_id"].as_str().unwrap_or("-"),
                            h["state"].as_str().unwrap_or("-"),
                            h["primary_path"].as_str().unwrap_or("-")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            }
        });
    }
    let db = if paths.database.is_file() {
        match LibraryDb::open_read_only(&paths.database) {
            Ok(db) => db,
            Err(error) => return report_error(json, error.code(), &error),
        }
    } else {
        match LibraryDb::open(&paths) {
            Ok(db) => db,
            Err(error) => return report_error(json, error.code(), &error),
        }
    };
    let hits = match db.query_assets(&AssetQuery {
        folder,
        include_subfolders: true,
        collections,
        states,
        tags,
        fields: parsed_fields,
        text,
        stacks_only,
        limit,
        offset: 0,
        ..AssetQuery::default()
    }) {
        Ok(h) => h,
        Err(error) => return report_error(json, error.code(), &error),
    };
    emit_output(json, projected.as_deref(), &hits, || {
        if hits.is_empty() {
            "No matching assets.".to_owned()
        } else {
            hits.iter()
                .map(|h| {
                    format!(
                        "{}  [{}]  {}",
                        h.asset_id,
                        h.state.as_deref().unwrap_or("-"),
                        h.primary_path.display()
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
    })
}

fn run_info(
    config_dir: Option<PathBuf>,
    target: &str,
    include_notes: bool,
    include_stack: bool,
    json: bool,
    fields: Option<&str>,
) -> ExitCode {
    let projected = match parse_and_validate_fields(fields, INFO_ALLOWED_FIELDS) {
        Ok(f) => f,
        Err(err) => return report_error(json, err.code, &err.message),
    };
    let paths = match AppPaths::resolve(config_dir) {
        Ok(p) => p,
        Err(error) => return report_error(json, error.code(), &error),
    };
    if let Some(client) = tl_daemon::DaemonClient::discover(&paths) {
        let detail = match client.get_asset(target, include_notes, include_stack) {
            Ok(d) => d,
            Err(error) => return report_error(json, error.code(), &error),
        };
        return emit_output(json, projected.as_deref(), &detail, || {
            format!(
                "Asset {} ({}) at {} [state={}]",
                detail.asset_id,
                detail.stem,
                detail.primary_path.display(),
                detail.state.as_deref().unwrap_or("-")
            )
        });
    }
    let db = if paths.database.is_file() {
        match LibraryDb::open_read_only(&paths.database) {
            Ok(db) => db,
            Err(error) => return report_error(json, error.code(), &error),
        }
    } else {
        match LibraryDb::open(&paths) {
            Ok(db) => db,
            Err(error) => return report_error(json, error.code(), &error),
        }
    };
    let asset_id = match db.resolve_asset_id(target) {
        Ok(id) => id,
        Err(error) => return report_error(json, error.code(), &error),
    };
    let detail = match db.get_asset_detail(asset_id, include_notes, include_stack) {
        Ok(d) => d,
        Err(error) => return report_error(json, error.code(), &error),
    };
    emit_output(json, projected.as_deref(), &detail, || {
        format!(
            "Asset {} ({}) at {} [state={}]",
            detail.asset_id,
            detail.stem,
            detail.primary_path.display(),
            detail.state.as_deref().unwrap_or("-")
        )
    })
}

fn run_tag(
    config_dir: Option<PathBuf>,
    command: TagCommand,
    json: bool,
    fields: Option<&str>,
) -> ExitCode {
    let projected = match parse_and_validate_fields(fields, MUTATION_ALLOWED_FIELDS) {
        Ok(f) => f,
        Err(err) => return report_error(json, err.code, &err.message),
    };
    let (is_add, target, ns_raw, values) = match command {
        TagCommand::Add {
            target,
            namespace,
            values,
        } => (true, target, namespace, values),
        TagCommand::Rm {
            target,
            namespace,
            values,
        } => (false, target, namespace, values),
    };
    let ns: TagNamespace = match ns_raw.parse() {
        Ok(ns) => ns,
        Err(err) => return report_error(json, "invalid_tag_namespace", &err),
    };
    let (paths, _) = match config_paths(config_dir) {
        Ok(pair) => pair,
        Err(error) => return report_error(json, error.code(), &error),
    };
    if let Some(client) = tl_daemon::DaemonClient::discover(&paths) {
        let patches: Vec<tl_daemon::TagPatch> = values
            .iter()
            .map(|v| tl_daemon::TagPatch {
                namespace: ns,
                value: v.clone(),
            })
            .collect();
        let req = if is_add {
            tl_daemon::AssetMutationRequest {
                add_tags: patches,
                ..Default::default()
            }
        } else {
            tl_daemon::AssetMutationRequest {
                remove_tags: patches,
                ..Default::default()
            }
        };
        let detail = match client.patch_asset(&target, &req) {
            Ok(d) => d,
            Err(error) => return report_error(json, error.code(), &error),
        };
        let payload = serde_json::json!({
            "asset_id": detail.asset_id,
            "namespace": ns,
            "tags": detail.tags,
            "updated_at": detail.updated_at.to_rfc3339(),
        });
        return emit_output(json, projected.as_deref(), &payload, || {
            format!("Updated {ns} tags on asset {}", detail.asset_id)
        });
    }
    let mut db = match LibraryDb::open(&paths) {
        Ok(db) => db,
        Err(error) => return report_error(json, error.code(), &error),
    };
    let asset_id = match db.resolve_asset_id(&target) {
        Ok(id) => id,
        Err(error) => return report_error(json, error.code(), &error),
    };
    for value in &values {
        let res = if is_add {
            db.add_asset_tag(asset_id, ns, value).map(|_| ())
        } else {
            db.remove_asset_tag(asset_id, ns, value).map(|_| ())
        };
        if let Err(error) = res {
            return report_error(json, error.code(), &error);
        }
    }
    let updated_at = match write_through_asset(&mut db, asset_id) {
        Ok(ts) => ts,
        Err(error) => return report_error(json, error.code(), &error),
    };
    let tags = match db.get_asset_tags(asset_id) {
        Ok(t) => t,
        Err(error) => return report_error(json, error.code(), &error),
    };
    let payload = serde_json::json!({
        "asset_id": asset_id,
        "namespace": ns,
        "tags": tags,
        "updated_at": updated_at.to_rfc3339(),
    });
    emit_output(json, projected.as_deref(), &payload, || {
        format!("Updated {ns} tags on asset {asset_id}")
    })
}

fn run_field(
    config_dir: Option<PathBuf>,
    command: FieldCommand,
    json: bool,
    fields: Option<&str>,
) -> ExitCode {
    match command {
        FieldCommand::Define {
            key,
            label,
            field_type,
            options,
            sort_order,
        } => {
            let projected = match parse_and_validate_fields(fields, FIELD_DEF_ALLOWED_FIELDS) {
                Ok(f) => f,
                Err(err) => return report_error(json, err.code, &err.message),
            };
            let parsed_type: CustomFieldType = match field_type.parse() {
                Ok(t) => t,
                Err(err) => return report_error(json, "invalid_custom_field_type", &err),
            };
            let (paths, _) = match config_paths(config_dir) {
                Ok(pair) => pair,
                Err(error) => return report_error(json, error.code(), &error),
            };
            let db = match LibraryDb::open(&paths) {
                Ok(db) => db,
                Err(error) => return report_error(json, error.code(), &error),
            };
            let def = CustomFieldDef {
                key,
                label,
                field_type: parsed_type,
                options,
                sort_order,
            };
            if let Err(error) = db.define_custom_field(&paths, &def) {
                return report_error(json, error.code(), &error);
            }
            emit_output(json, projected.as_deref(), &def, || {
                format!("Defined custom field {} ({})", def.key, def.field_type)
            })
        }
        FieldCommand::List => {
            let projected = match parse_and_validate_fields(fields, FIELD_DEF_ALLOWED_FIELDS) {
                Ok(f) => f,
                Err(err) => return report_error(json, err.code, &err.message),
            };
            let (paths, _) = match config_paths(config_dir) {
                Ok(pair) => pair,
                Err(error) => return report_error(json, error.code(), &error),
            };
            let db = match LibraryDb::open(&paths) {
                Ok(db) => db,
                Err(error) => return report_error(json, error.code(), &error),
            };
            let defs = match db.list_custom_field_defs() {
                Ok(d) => d,
                Err(error) => return report_error(json, error.code(), &error),
            };
            emit_output(json, projected.as_deref(), &defs, || {
                if defs.is_empty() {
                    "No custom fields defined.".to_owned()
                } else {
                    defs.iter()
                        .map(|d| format!("{}  ({})  {}", d.key, d.field_type, d.label))
                        .collect::<Vec<_>>()
                        .join("\n")
                }
            })
        }
        FieldCommand::Set { target, key, value } => {
            let projected = match parse_and_validate_fields(fields, MUTATION_ALLOWED_FIELDS) {
                Ok(f) => f,
                Err(err) => return report_error(json, err.code, &err.message),
            };
            let (paths, _) = match config_paths(config_dir) {
                Ok(pair) => pair,
                Err(error) => return report_error(json, error.code(), &error),
            };
            let mut db = match LibraryDb::open(&paths) {
                Ok(db) => db,
                Err(error) => return report_error(json, error.code(), &error),
            };
            let asset_id = match db.resolve_asset_id(&target) {
                Ok(id) => id,
                Err(error) => return report_error(json, error.code(), &error),
            };
            let def = match db.get_custom_field_def(&key) {
                Ok(Some(d)) => d,
                Ok(None) => {
                    return report_error(
                        json,
                        "unknown_custom_field",
                        &format!(
                            "custom field {key:?} is not defined; define it with `tl field define`"
                        ),
                    );
                }
                Err(error) => return report_error(json, error.code(), &error),
            };
            let typed_val = match def.parse_str_value(&value) {
                Ok(v) => v,
                Err(err) => return report_error(json, "invalid_custom_field_value", &err),
            };
            let (_, updated_at) = match commit_metadata(&mut db, &[asset_id], |db| {
                db.set_custom_field_value(EntityKind::Asset, &asset_id.to_string(), &key, &typed_val)
                    .map_err(SyncError::from)
            }) {
                Ok(result) => result,
                Err(error) => return report_error(json, error.code(), &error),
            };
            let payload = serde_json::json!({
                "asset_id": asset_id,
                "key": key,
                "value": typed_val,
                "updated_at": updated_at.to_rfc3339(),
            });
            emit_output(json, projected.as_deref(), &payload, || {
                format!("Set {key} on asset {asset_id}")
            })
        }
        FieldCommand::Rm { target, key } => {
            let projected = match parse_and_validate_fields(fields, MUTATION_ALLOWED_FIELDS) {
                Ok(f) => f,
                Err(err) => return report_error(json, err.code, &err.message),
            };
            let (paths, _) = match config_paths(config_dir) {
                Ok(pair) => pair,
                Err(error) => return report_error(json, error.code(), &error),
            };
            let mut db = match LibraryDb::open(&paths) {
                Ok(db) => db,
                Err(error) => return report_error(json, error.code(), &error),
            };
            let asset_id = match db.resolve_asset_id(&target) {
                Ok(id) => id,
                Err(error) => return report_error(json, error.code(), &error),
            };
            let (removed, updated_at) = match commit_metadata(&mut db, &[asset_id], |db| {
                db.remove_custom_field_value(EntityKind::Asset, &asset_id.to_string(), &key)
                    .map_err(SyncError::from)
            }) {
                Ok(result) => result,
                Err(error) => return report_error(json, error.code(), &error),
            };
            let payload = serde_json::json!({
                "asset_id": asset_id,
                "key": key,
                "removed": removed,
                "updated_at": updated_at.to_rfc3339(),
            });
            emit_output(json, projected.as_deref(), &payload, || {
                format!("Removed custom field {key} from asset {asset_id}")
            })
        }
    }
}

fn run_note(
    config_dir: Option<PathBuf>,
    command: NoteCommand,
    json: bool,
    fields: Option<&str>,
) -> ExitCode {
    let projected = match parse_and_validate_fields(fields, MUTATION_ALLOWED_FIELDS) {
        Ok(f) => f,
        Err(err) => return report_error(json, err.code, &err.message),
    };
    let NoteCommand::Add {
        target,
        author,
        message,
    } = command;
    let (paths, _) = match config_paths(config_dir) {
        Ok(pair) => pair,
        Err(error) => return report_error(json, error.code(), &error),
    };
    let mut db = match LibraryDb::open(&paths) {
        Ok(db) => db,
        Err(error) => return report_error(json, error.code(), &error),
    };
    let asset_id = match db.resolve_asset_id(&target) {
        Ok(id) => id,
        Err(error) => return report_error(json, error.code(), &error),
    };
    let note = AgentNote::new(author, message);
    let (_, updated_at) = match commit_metadata(&mut db, &[asset_id], |db| {
        db.add_agent_note(EntityKind::Asset, &asset_id.to_string(), &note)
            .map_err(SyncError::from)
    }) {
        Ok(result) => result,
        Err(error) => return report_error(json, error.code(), &error),
    };
    let payload = serde_json::json!({
        "asset_id": asset_id,
        "note": note,
        "updated_at": updated_at.to_rfc3339(),
    });
    emit_output(json, projected.as_deref(), &payload, || {
        format!("Added note {} to asset {asset_id}", note.id)
    })
}

fn run_stack(
    config_dir: Option<PathBuf>,
    command: StackCommand,
    json: bool,
    fields: Option<&str>,
) -> ExitCode {
    let (paths, _) = match config_paths(config_dir) {
        Ok(pair) => pair,
        Err(error) => return report_error(json, error.code(), &error),
    };
    let mut db = match LibraryDb::open(&paths) {
        Ok(db) => db,
        Err(error) => return report_error(json, error.code(), &error),
    };
    match command {
        StackCommand::Create {
            assets,
            title,
            slug,
            cover,
        } => {
            let projected = match parse_and_validate_fields(fields, STACK_ALLOWED_FIELDS) {
                Ok(f) => f,
                Err(err) => return report_error(json, err.code, &err.message),
            };
            let asset_ids = match resolve_asset_list(&db, &assets) {
                Ok(ids) => ids,
                Err(error) => return report_error(json, error.code(), &error),
            };
            let cover_id = match cover {
                Some(c) => match db.resolve_asset_id(&c) {
                    Ok(id) => Some(id),
                    Err(error) => return report_error(json, error.code(), &error),
                },
                None => None,
            };
            let stack = match create_stack(
                &mut db,
                &asset_ids,
                title.as_deref(),
                slug.as_deref(),
                cover_id,
            ) {
                Ok(s) => s,
                Err(error) => return report_error(json, error.code(), &error),
            };
            emit_output(json, projected.as_deref(), &stack, || {
                format!(
                    "Created stack {} ({}, {} members)",
                    stack.stack_id,
                    stack.title,
                    stack.members.len()
                )
            })
        }
        StackCommand::Add { stack_id, assets } => {
            let projected = match parse_and_validate_fields(fields, STACK_ALLOWED_FIELDS) {
                Ok(f) => f,
                Err(err) => return report_error(json, err.code, &err.message),
            };
            let sid: StackId = match stack_id.parse() {
                Ok(id) => id,
                Err(err) => return report_error(json, "invalid_stack_id", &err),
            };
            let asset_ids = match resolve_asset_list(&db, &assets) {
                Ok(ids) => ids,
                Err(error) => return report_error(json, error.code(), &error),
            };
            let stack = match add_to_stack(&mut db, sid, &asset_ids) {
                Ok(s) => s,
                Err(error) => return report_error(json, error.code(), &error),
            };
            emit_output(json, projected.as_deref(), &stack, || {
                format!(
                    "Updated stack {} ({} members)",
                    stack.stack_id,
                    stack.members.len()
                )
            })
        }
        StackCommand::Remove { stack_id, asset } => {
            let projected = match parse_and_validate_fields(fields, MUTATION_ALLOWED_FIELDS) {
                Ok(f) => f,
                Err(err) => return report_error(json, err.code, &err.message),
            };
            let sid: StackId = match stack_id.parse() {
                Ok(id) => id,
                Err(err) => return report_error(json, "invalid_stack_id", &err),
            };
            let asset_id = match db.resolve_asset_id(&asset) {
                Ok(id) => id,
                Err(error) => return report_error(json, error.code(), &error),
            };
            let remaining = match remove_from_stack(&mut db, sid, asset_id) {
                Ok(r) => r,
                Err(error) => return report_error(json, error.code(), &error),
            };
            let payload = serde_json::json!({
                "asset_id": asset_id,
                "dissolved": remaining.is_none(),
                "stack": remaining,
            });
            emit_output(json, projected.as_deref(), &payload, || {
                if remaining.is_none() {
                    format!("Removed {asset_id} and dissolved stack {sid}")
                } else {
                    format!("Removed {asset_id} from stack {sid}")
                }
            })
        }
        StackCommand::SetCover { stack_id, asset } => {
            let projected = match parse_and_validate_fields(fields, STACK_ALLOWED_FIELDS) {
                Ok(f) => f,
                Err(err) => return report_error(json, err.code, &err.message),
            };
            let sid: StackId = match stack_id.parse() {
                Ok(id) => id,
                Err(err) => return report_error(json, "invalid_stack_id", &err),
            };
            let asset_id = match db.resolve_asset_id(&asset) {
                Ok(id) => id,
                Err(error) => return report_error(json, error.code(), &error),
            };
            let stack = match set_stack_cover(&mut db, sid, asset_id) {
                Ok(s) => s,
                Err(error) => return report_error(json, error.code(), &error),
            };
            emit_output(json, projected.as_deref(), &stack, || {
                format!("Set cover of stack {} to {}", stack.stack_id, asset_id)
            })
        }
    }
}

fn run_db(
    config_dir: Option<PathBuf>,
    command: DbCommand,
    json: bool,
    fields: Option<&str>,
) -> ExitCode {
    let projected = match parse_and_validate_fields(fields, DB_ALLOWED_FIELDS) {
        Ok(f) => f,
        Err(err) => return report_error(json, err.code, &err.message),
    };
    let (paths, config) = match config_paths(config_dir) {
        Ok(pair) => pair,
        Err(error) => return report_error(json, error.code(), &error),
    };
    match command {
        DbCommand::ShadowBackup => {
            let report = match shadow_backup(&paths, config.shadow_backups.keep) {
                Ok(report) => report,
                Err(error) => return report_error(json, error.code(), &error),
            };
            emit_output(json, projected.as_deref(), &report, || {
                format!(
                    "Shadow backup created at {} ({} bytes, quick_check={}, kept={})",
                    report.backup_path.display(),
                    report.bytes,
                    report.quick_check,
                    report.kept_slots.len()
                )
            })
        }
        DbCommand::Verify => {
            let report = match verify_database(&paths.database) {
                Ok(report) => report,
                Err(error) => return report_error(json, error.code(), &error),
            };
            emit_output(json, projected.as_deref(), &report, || {
                format!(
                    "Database verified: {} (quick_check={}, fk_violations={}, journal_mode={})",
                    report.database.display(),
                    report.quick_check,
                    report.foreign_key_violations,
                    report.pragmas.journal_mode
                )
            })
        }
        DbCommand::RebuildFromSidecars => {
            let report = match rebuild_from_sidecars(&paths) {
                Ok(report) => report,
                Err(error) => return report_error(json, error.code(), &error),
            };
            emit_output(json, projected.as_deref(), &report, || {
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
        DbCommand::RecoverMetadata => {
            let mut db = match LibraryDb::open(&paths) {
                Ok(db) => db,
                Err(error) => return report_error(json, error.code(), &error),
            };
            let recovered_sidecars = match recover_metadata(&mut db) {
                Ok(count) => count,
                Err(error) => return report_error(json, error.code(), &error),
            };
            let payload = serde_json::json!({ "recovered_sidecars": recovered_sidecars });
            emit_output(json, projected.as_deref(), &payload, || {
                format!("Finished publishing {recovered_sidecars} sidecar revision(s)")
            })
        }
        DbCommand::Restore { slot } => {
            let report = match restore_from_shadow(&paths, slot) {
                Ok(report) => report,
                Err(error) => return report_error(json, error.code(), &error),
            };
            emit_output(json, projected.as_deref(), &report, || {
                format!(
                    "Restored {} from {}",
                    report.database.display(),
                    report.restored_from.display()
                )
            })
        }
    }
}

fn resolve_asset_list(
    db: &LibraryDb,
    targets: &[String],
) -> Result<Vec<AssetId>, tl_core::storage::StorageError> {
    let mut ids = Vec::with_capacity(targets.len());
    for target in targets {
        ids.push(db.resolve_asset_id(target)?);
    }
    Ok(ids)
}

fn emit_output<T: Serialize>(
    json: bool,
    fields: Option<&[String]>,
    value: &T,
    human: impl FnOnce() -> String,
) -> ExitCode {
    let mut stdout = io::stdout().lock();
    let written = if json || fields.is_some() {
        let encoded = match serde_json::to_value(value) {
            Ok(v) => {
                let projected = match fields {
                    Some(f) => project_value(v, f),
                    None => v,
                };
                match serde_json::to_string(&projected) {
                    Ok(s) => s,
                    Err(error) => return report_error(json, "json_encoding", &error),
                }
            }
            Err(error) => return report_error(json, "json_encoding", &error),
        };
        writeln!(stdout, "{encoded}")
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
