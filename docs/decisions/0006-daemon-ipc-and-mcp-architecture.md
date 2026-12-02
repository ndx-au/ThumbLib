# ADR-0006: Local Daemon, Loopback/IPC Security, Single-Writer SQLite Coordinator & MCP Architecture

- **Status:** Accepted
- **Date:** 2026-11-30
- **Phase / Slices:** `P04` (`P04-S01` `#27`, `P04-S02` `#28`, `P04-S03` `#29`, `P04-S04` `#30`)

## Context

ThumbLib (`tl`) must support concurrent access from the desktop GUI (`thumblib`), headless CLI (`tl`), live `notify` filesystem watcher, background preview worker pool, and external AI agents (`tl mcp` over `stdio` or Streamable HTTP) without SQLite write-lock contention (`SQLITE_BUSY`) or exposing local library data to the network.

At the same time, the workspace enforces strict invariants:
- `tl-core` must remain pure engine-first with zero GUI (`egui`/`eframe`/`wgpu`/`winit`) and zero HTTP/MCP framework (`axum`/`tokio`/`rmcp`) dependencies.
- All crates enforce `#![forbid(unsafe_code)]` and zero `unwrap()`/`expect()`/`panic!()`/`todo!()` in non-test code.
- Rust MSRV is `1.95.0` (Edition 2024).
- Zero telemetry and zero unsolicited outbound network calls; daemon binds strictly to loopback (`127.0.0.1` / `::1`) and/or a local IPC socket.

## Decision

### 1. Crate & Dependency Boundaries

- `tl-core` stays synchronous and framework-free; it adds only `DaemonSettings` and `AppPaths` daemon metadata (`daemon.pid`, `daemon.sock`, `daemon.token`) plus pure `std::net` loopback address validation (`parse_loopback_bind_addr`).
- `tl-daemon` owns the async runtime (`tokio` 1), HTTP/SSE server (`axum` 0.8), constant-time bearer auth (`subtle` 2 + `getrandom` 0.3), reusable daemon client, and (`P04-S03`) the official Rust MCP SDK (`rmcp` 3).
- `tl-cli` depends on `tl-daemon` to expose `tl daemon start|status|stop`, `tl mcp [--transport stdio|http]`, and transparent CLI daemon proxying with direct SQLite WAL fallback.
- `tl-gui` attaches to a running `tl-daemon` over loopback HTTP/IPC + `/v1/events` SSE (`P04-S02`) while keeping standalone in-process `tl-core` fallback when no daemon is running.

### 2. Single-Writer SQLite Coordinator

Because `rusqlite::Connection` is not `Sync` and concurrent multi-process/multi-thread writers can still hit `SQLITE_BUSY` under bursts even in WAL mode, `tl-daemon` runs a dedicated OS thread (`tl-daemon-db`) that owns `LibraryDb` (WAL mode, `synchronous = NORMAL`, `foreign_keys = ON`), `WriteSuppressor`, `DirtyShadowScheduler`, and `DiskPreviewCache`.

All HTTP, IPC, MCP, and watcher operations enqueue typed commands over an unbounded/bounded `mpsc` channel and await `tokio::sync::oneshot` replies. This guarantees:
- Strict write serialization with zero `SQLITE_BUSY` errors.
- Accurate live `sync_queue_depth` telemetry for `GET /v1/health`.
- Atomic write-through to `*.tl.json` / `*.tlstack.json` via `craft-atomic` paired with `WriteSuppressor` echo suppression so daemon writes never bounce back through the `notify` watcher.
- Automatic dirty tracking for the 30-minute rolling shadow backup scheduler (`thumblib.shadow.01..07.sqlite`) and clean flush on daemon shutdown.

### 3. Security Boundary: Loopback-Only Bind, Local IPC & `0600` Bearer Token

- **Hard non-loopback rejection:** `parse_loopback_bind_addr` parses the configured bind address as a `SocketAddr` and requires `addr.ip().is_loopback()`. Non-loopback addresses (`0.0.0.0`, `::`, LAN IPs) or hostnames fail startup immediately with a structured error before any listening socket is opened.
- **Local IPC transport:** On Unix, `tl-daemon` optionally binds a Unix domain socket (`<config-dir>/daemon.sock`, chmod `0600`) served by the exact same `axum` router (`axum::serve(unix_listener, app)`). On Windows, `DaemonSettings` provides a deterministic Named Pipe name abstraction (`\\.\pipe\thumblib-<hash>`).
- **Bearer token authentication:** `daemon.token` is generated from 32 cryptographically random bytes (`getrandom::fill`), hex-encoded (64 chars), written atomically via `craft-atomic`, and restricted to `0600` permissions on Unix. Every `/v1/*` route (and Streamable HTTP MCP route) requires `Authorization: Bearer <token>` verified using constant-time byte comparison (`subtle::ConstantTimeEq`); missing or invalid tokens return HTTP `401 Unauthorized`.

### 4. Lifecycle & Crash Recovery

- `tl daemon start` validates the bind address before spawning, writes `<config-dir>/daemon.pid` (JSON containing `pid`, `bind_addr`, `ipc_socket`, `started_at`, `version`) atomically, and starts background services (`LibraryWatcher`, bounded preview worker pool sized to `max(1, num_cpus - 1)`, and 30-minute dirty shadow timer).
- Stale PID/socket files left behind by an abrupt crash (`SIGKILL`) are detected via safe process liveness probing (`/proc/<pid>` on Linux / `kill -0` fallback on non-Linux Unix — zero `unsafe` code) and cleaned up automatically on next `start` or `stop`.
- `tl daemon stop` sends an authenticated `POST /v1/shutdown` request (or cleans up stale PID/socket files if dead), causing the daemon to stop accepting connections, flush any dirty shadow backup, shut down the coordinator, and remove `daemon.pid` and `daemon.sock`.

### 5. Event Bus & Real-Time Sync (`P04-S02`)

- An in-process `tokio::sync::broadcast` bus publishes monotonic sequenced events (`asset_added`, `metadata_updated`, `conflict_detected`) whenever watcher batches or API/MCP mutations commit.
- `GET /v1/events` streams these events as Server-Sent Events (SSE) to `thumblib` GUI and external subscribers.

### 6. MCP Server (`P04-S03`)

- `tl mcp` uses the official `rmcp` crate over `stdio` and Streamable HTTP transports, advertising all 8 token-optimized tools (`library_overview`, `search_assets`, `get_asset_bundle`, `get_visual_preview`, `mutate_metadata`, `manage_stack`, `register_generated_asset`, `transform_image`) with Craft gateway discovery metadata.
- When `tl daemon` is running, `tl mcp` proxies operations through the authenticated daemon API; when stopped, it falls back transparently to direct `tl-core` SQLite WAL access.

## Consequences

- `tl-core` stays lean and pure, preserving fast unit test compilation and clean separation of concerns.
- Concurrent GUI, CLI, MCP, and watcher workloads share one serialized writer without lock errors.
- All security boundaries (loopback-only, `0600` token, constant-time auth, canonical root containment) are enforceable by deterministic automated tests and known-bad controls under `#![forbid(unsafe_code)]`.

### Linux lifecycle deadlines

The background start command gives the child 10 seconds from launch to report
its own PID through authenticated health. Each attempt has at most three
seconds and consumes the remaining startup budget. On failure, the launcher
uses its owned child handle to signal termination and allows up to two seconds
for reaping. It removes PID and socket files only when the published PID
identifies that child.

Status gives the authenticated health request three seconds. Stop gives the
shutdown request and subsequent process exit a shared ten-second budget. It
reports a timeout if the process has not stopped and leaves the existing
process available for diagnosis. The lifecycle client never uses environment
proxies or follows redirects. Linux process checks treat already-exited
zombies as stopped. The CLI integration harness uses file-backed output,
bounds individual commands to 15 seconds and reaps a command it terminates.
