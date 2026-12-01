# ThumbLib (`tl`)

**Local-first, cross-platform visual asset manager, thumbnail studio, and agent-ready library daemon written in pure Rust.**

> **Project status:** Implementation through `P05` (M3 cross-platform GA). See [ROADMAP.md](ROADMAP.md), [docs/packaging.md](docs/packaging.md), and [ADR-0007](docs/decisions/0007-release-packaging-matrix.md) for the release packaging matrix. Linux `.tar.gz` / `.deb` scripts are in-tree; macOS/Windows installers are external packaging qualifications.

ThumbLib solves thumbnail file sprawl for content creators working across AI-assisted, traditional, and hybrid creative pipelines. Instead of trapping files in an opaque vault or embedding black-box AI generation into the GUI, ThumbLib serves as the **structural backbone**: it organizes thumbnails directly on your real filesystem, tracks multi-format renditions and YouTube A/B/C split-test stacks, keeps dual-redundant metadata (portable JSON sidecars + fast SQLite FTS5), handles fast previewing and lightweight image transforms, delegates heavy editing to external tools (defaulting to [PhotoCraft](https://github.com/storytold/photocraft)), and exposes a token-efficient CLI, MCP server, and loopback HTTP/SSE daemon for external AI agents.

---

## Core Design Principles

- **Filesystem Transparency:** Folders in ThumbLib map 1:1 to real OS directories—no hidden blob store or proprietary vault.
- **Dual-Redundant Resilience:** Human-readable JSON sidecars (`<stem>.tl.json` and `<stack_slug>.tlstack.json`) store only relative paths so zipped folders travel cleanly across drives and operating systems, while SQLite (`WAL` + `FTS5`) powers sub-15 ms search and rolling shadow backups.
- **Agent-Agnostic & Token-Efficient:** Agents never need to crawl folders, guess filenames, or query raw SQLite tables; `tl` serves compact, field-projected context via CLI (`--json --fields`), `rmcp` MCP tools, and a loopback REST + SSE API.
- **Non-Destructive & Panic-Free:** Legacy `.xmp` sidecars are read without modification, user files are never deleted unless explicitly sent to OS Trash, and all image/XML/JSON parsers enforce bounded resource limits.
- **Standing on Rust Craftsmanship:** Reuses desktop UI, settings, atomic I/O, platform, keymap, quit, and source-format crates from [`storytold/craft-libs`](https://github.com/storytold/craft-libs).

---

## Planned Capabilities

### Domain Model & Dual-Redundant Storage
- **Logical Assets & Multi-Format Renditions:** Groups sibling files sharing a filename stem (e.g., `ep42.pcraft`, `ep42.png`, `ep42.webp`, `ep42.avif`) under a single `<stem>.tl.json` sidecar with BLAKE3 hashes, dimensions, roles, and primary selection.
- **A/B/C Test Stacks & Remix Lineage:** Tracks visual variants together via `<stack_slug>.tlstack.json` (or cross-folder `stack_id` links) with variant labels, designated covers, per-variant overrides, and `parent_asset_id` lineage.
- **Typed Taxonomy, Custom Fields & Notes:** Organizes assets with `state`, `collection`, and `user` tags, user-defined typed custom fields (`Text`, `Multiline`, `Number`, `Boolean`, `Single Select`, `Date`, `URL`), and timestamped creator/agent notes.
- **Legacy Import & Disaster Recovery:** Non-destructively ingests `.xmp` sidecars and embedded EXIF/IPTC headers, reconciles live filesystem edits with configurable Most-Recent-Wins conflict resolution, and rebuilds SQLite cleanly from sidecars or validated rolling shadow backups.

### Desktop Studio (`thumblib` / `tl gui`)
- **Workspace (`egui` 0.37 / `eframe` / `wgpu`):** Live-filterable OS folder tree (`egui_ltreeview`), AND/OR/negated taxonomy filters, virtualized 60+ FPS gallery grid, and collapsible single/multi-select batch inspector.
- **Creator Ergonomics:** Configurable modifier-key absolute-path clipboard copy (`Alt+Left-Click` / `Ctrl+Shift+C`), full-screen lightbox (10%–1600% cursor-anchored zoom, pixel grid >400%, MMB / LMB+RMB / `Space`+LMB pan, locked-zoom stack stepping, and `Y` YouTube safe-zone & downscale preview overlay).
- **Preview Cache & Lightweight Image Ops:** Bounded background preview pipeline covering common rasters, WebP/AVIF/JXL/HEIF, SVG/SVGZ, and layered source formats (`.pcraft`, `.psd`, `.kra`, `.af`), plus built-in Resize, Crop, and Format Conversion with a **"Fit under 2 MB"** YouTube auto-solver.
- **External Editor Handoff:** Auto-detects [PhotoCraft](https://github.com/storytold/photocraft) (with SHA-256 verified release download prompt or custom editor fallback) and refreshes previews live on save.

### Headless CLI, Daemon & MCP (`tl`, `tl daemon`, `tl mcp`)
- **CLI (`tl`):** `roots`, `import`, `sync`, `query`, `info`, `tag`, `field`, `note`, `stack`, `op`, `db`, `daemon`, `mcp`, `gui`—with `--json` and `--fields` projection.
- **MCP Server (`tl mcp` via `rmcp`):** Exposes 8 token-optimized tools (`library_overview`, `search_assets`, `get_asset_bundle`, `get_visual_preview`, `mutate_metadata`, `manage_stack`, `register_generated_asset`, `transform_image`) over `stdio` or Streamable HTTP, plus a companion Agent Skill (`SKILL.md`).
- **Loopback Service API (`tl daemon`):** Loopback-only (`127.0.0.1:47821` / Unix socket / Named Pipe) authenticated REST API + `/v1/events` SSE stream synchronizing GUI, CLI, watcher, and agents without SQLite lock contention.

---

## Planned Architecture & Platforms

Target toolchain: **Rust (Edition 2024, MSRV >= 1.95)**, `egui` 0.37 / `eframe` (`wgpu`), SQLite (`WAL` + `FTS5`), [`storytold/craft-libs`](https://github.com/storytold/craft-libs), and `rmcp`.

| Planned Crate | Responsibility |
| --- | --- |
| `tl-core` | Pure domain model, sidecar v1 codec & atomic sync (`craft-atomic`), SQLite/FTS5 index & rolling shadows, `.xmp`/EXIF importer, preview pipeline, and image transforms (no GUI dependencies) |
| `tl-cli` | Headless `tl` CLI with `--json` / `--fields` projection and daemon/local dispatch |
| `tl-gui` | Thin `egui`/`eframe` (`wgpu`) desktop studio (`thumblib`) consuming `tl-core` / daemon IPC+SSE |
| `tl-daemon` | Background service owning SQLite write lock, `notify` watcher, preview worker, loopback REST+SSE API, and `rmcp` MCP server |

| Platform | Config & Database Path | Preview Cache Path |
| --- | --- | --- |
| **Linux (Primary)** | `~/.config/ThumbLib/` (`$XDG_CONFIG_HOME/ThumbLib/`) | `~/.cache/ThumbLib/` |
| **macOS** | `~/Library/Application Support/ThumbLib/` | `~/Library/Caches/ThumbLib/` |
| **Windows** | `%APPDATA%\ThumbLib\` | `%LOCALAPPDATA%\ThumbLib\Cache\` |

Run `tl config paths --json` to initialize or read `config.json` and see the effective database, shadow, token, and cache paths. A `--config-dir <path>` flag takes precedence over `THUMBLIB_CONFIG_DIR`. Either override places the default cache under the same directory. An empty environment override returns an error. Set `cache.directory` in `config.json` to use a different cache location.

---

## Install (developer / packaging smoke)

```bash
# Prefer a disk-backed work dir (never /tmp tmpfs for targets on Linux workstations).
export CARGO_BUILD_JOBS=2
cargo +1.95.0 build --release -p tl-cli -p tl-gui
# or: ./scripts/package-linux.sh /var/tmp/tl-p05-linux-pkg
```

Run with an isolated config directory:

```bash
tl --config-dir /var/tmp/tl-dev-cfg --version
# THUMBLIB_CONFIG_DIR=/var/tmp/tl-dev-cfg tl daemon start|status|stop
# tl mcp --help
```

Full packaging notes, security boundary, and platform paths: [docs/packaging.md](docs/packaging.md).

## Documentation & Contributor Entry Points

| Document | Purpose |
| --- | --- |
| [PRD.md](PRD.md) | Authoritative Product Requirements Document (product intent, domain model, sidecar schemas, GUI/CLI/MCP/API contracts, NFRs) |
| [ROADMAP.md](ROADMAP.md) | Delivery plan organized into Milestones (`M0`–`M3`), Phases (`P00`–`P05`), exit gates, and workslice mappings |
| [docs/packaging.md](docs/packaging.md) | Install paths, security boundary, Linux packaging script, smoke recipe |
| [AGENTS.md](AGENTS.md) | Complete delivery workflow, ThumbLib engineering standards, verification/known-bad control rules, commit signing, and CI runner policy |
| [GitHub Issues](https://github.com/ndx-au/ThumbLib/issues) | Live execution state and acceptance evidence per workslice ([workslice template](.github/ISSUE_TEMPLATE/workslice.md)) |
| [.progress/README.md](.progress/README.md) | Append-only session history (`dotProgress`) |
| `docs/decisions/` | Architecture Decision Records (ADRs), created as consequential design decisions are made |

### How Delivery Works

1. Read [PRD.md](PRD.md), [ROADMAP.md](ROADMAP.md), [AGENTS.md](AGENTS.md), and recent entries in [`.progress/`](.progress/README.md).
2. Enter the next roadmap phase by composing its workslices into GitHub issues (starting with `P00` via `.agents/skills/ndx-compose-workslices/SKILL.md`), mapping links into [ROADMAP.md](ROADMAP.md), and generating `ROADMAP.state.json`.
3. Pick the earliest unblocked issue, implement and verify every acceptance criterion (plus known-bad controls for phase gates), record evidence directly on the issue, and append one entry under `.progress/`.

---

## Repository Attribution

The bundled dotProgress specification and optional agent integration come from upstream revision `64c6d08`. Its MIT notice covers those materials. [Progress specification](.progress/README.md) · [Upstream](https://github.com/ndx-au/dotProgress) · [License](.progress/LICENSE)
