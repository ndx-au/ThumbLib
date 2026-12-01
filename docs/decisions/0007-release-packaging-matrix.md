# ADR-0007: Release packaging matrix for v1.0 GA

- **Status:** Accepted
- **Date:** 2026-12-01
- **Phase:** P05 / M3

## Context

ThumbLib v1.0 GA (`M3`) must ship native installers for Linux, macOS (Universal arm64 + x86_64), and Windows without relying on self-hosted runners for a public repository. Arch AUR and Flatpak were explicitly deferred post-1.0 at `P05` entry.

## Decision

| Platform | Artifacts | Install / config roots | Notes |
| --- | --- | --- | --- |
| **Linux** | `.tar.gz` (primary), `.deb`, AppImage | `~/.config/ThumbLib/`, `~/.cache/ThumbLib/` (or `--config-dir`) | Built on `ubuntu-latest` / local Linux; smoke: `tl --version`, `tl daemon`, `tl mcp --help` |
| **macOS** | Universal `.app` + `.dmg` (arm64 + x86_64) | `~/Library/Application Support/ThumbLib/` | Requires macOS packaging host/CI; `Cmd` keymap defaults; Unix socket + loopback daemon |
| **Windows** | `.msi` + portable `.zip` | `%APPDATA%\ThumbLib\` | Requires Windows packaging host/CI; Named Pipe + loopback daemon; clipboard uses native separators, sidecars keep `/` |
| **Deferred** | Arch AUR, Flatpak | — | Post-1.0; not promoted at `P05` |

Security invariants for all packages:

- Daemon binds loopback / local IPC only; `daemon.token` mode `0600`.
- Zero telemetry; outbound network only for explicit PhotoCraft download with SHA-256 verify.
- Tests and smokes isolate via `--config-dir` / `THUMBLIB_CONFIG_DIR` (never mutate developer `$HOME` accidentally).

## Consequences

- Linux packaging scripts and smoke live in-tree and are verified on Linux during `P05-S05`.
- macOS/Windows artifact builds and clean-machine smokes remain external qualifications recorded on `#36` when runners/hosts are available; do not invent evidence.
- CI for quality gates uses GitHub-hosted `ubuntu-latest` / `macos-latest` / `windows-latest` only (never `linux-ci` for this public repo).
