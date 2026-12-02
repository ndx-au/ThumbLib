# Product Requirements Document: ThumbLib (`tl`)

**Version:** 1.0 (Draft)

**Target Platforms:** Linux creator pilot. macOS and Windows remain future release candidates.

**Core Stack:** Rust (Edition 2024), `egui`/`eframe` (`wgpu`), SQLite, `storytold/craft-libs`, `rmcp` (Model Context Protocol)

**Original Context** https://share.gemini.google/ha6c1Rs7sc1C
---

## 1. Product Vision & Scope

**Current delivery scope (2026-12-02).** The Linux pilot prepares thumbnail test variants in place, preserves the relationship between source and export, and records the result reported by YouTube Studio. The [roadmap](ROADMAP.md) defines the pilot gates and preserves the original cross-platform plan. The platform sections below document the longer-term design.

ThumbLib (`tl`) is a local-first, cross-platform visual asset manager, thumbnail studio, and agent-ready library daemon written in pure Rust. It solves thumbnail file sprawl for content creators working across AI-assisted, traditional, and hybrid creative pipelines.

Rather than embedding opaque AI generation inside the GUI, ThumbLib acts as the **structural backbone**: it organizes thumbnails across standard filesystem folders, tracks variants and A/B test stacks, maintains dual-redundant metadata (JSON sidecars + SQLite), handles fast previewing and lightweight image transforms, delegates heavy editing to external tools (defaulting to PhotoCraft), and exposes a token-efficient CLI, MCP server, and local HTTP API for any external AI agent harness.

### Core Design Principles

* **Filesystem Transparency:** "Folders" in the UI map 1:1 to OS filesystem directories—no hidden vault or proprietary blob store.
* **Agent-Agnostic, Token-Efficient:** Agents never need to crawl directories, guess filenames, or parse raw SQLite tables; `tl` serves compact, filtered context via CLI, MCP, and local API.
* **Dual-Redundant Resilience:** Human-readable JSON sidecars travel safely inside zipped folders and across external drives, while SQLite provides sub-millisecond search, filtering, and rolling shadow backups.
* **Standing on Existing Rust Craftsmanship:** Reuse battle-tested UI, platform, settings, atomic I/O, and document-format crates from the `storytold` ecosystem (`craft-libs`) rather than reinventing desktop primitives.

---

## 2. Application Vernacular & Domain Model

| Term | Definition | Implementation Mechanism |
| --- | --- | --- |
| **Library Root** | A user-registered top-level OS directory watched and indexed by ThumbLib. | Stored in `config.json` & SQLite `roots` table. |
| **Folder** | Strictly synonymous with an OS filesystem directory inside a Library Root. | Rendered in the left TreeView; paths stored relative to root in DB. |
| **Asset (Logical)** | A single conceptual thumbnail, which may have one or more format renditions (e.g., `.pcraft` source + `.png` master + `.webp` export). | Identified by a ULID (`asset_id`) and stem-grouped within a folder. |
| **Rendition** | A concrete image/source file on disk belonging to a Logical Asset (e.g., `ep42.png`, `ep42.webp`, `ep42.psd`). | Tracked with BLAKE3 hash, dimensions, format, and role (`source`, `master`, `export`) and a separate `is_primary` flag. |
| **Stack** | An ordered group of distinct visual variants tracked together (e.g., 3 YouTube A/B/C split-test thumbnails or iterative remixes). | Represented by a Stack Sidecar or `stack_id` grouping; displays a designated cover in the grid. |
| **Tag** | Typed taxonomy label attached to Assets or Stacks. | Three internal namespaces: `user`, `collection`, `state`. |
| **Collection** | A cross-folder logical grouping (e.g., *"Q4 Rust Series"*, *"High-CTR Templates"*). | Implemented internally as a `collection`-type tag (`collection:<slug>`). |
| **State** | Workflow stage of an asset or stack (e.g., `inbox`, `wip`, `candidate`, `testing`, `published`, `archived`). | Implemented internally as a `state`-type tag (`state:<slug>`). |
| **Custom Field** | User-defined typed metadata attribute (e.g., `ctr_percent`, `video_id`, `hook_text`). | Schema defined in `config.json`/DB; values persisted in sidecars & SQLite JSON/EAV index. |

---

## 3. Sidecar Architecture, Cardinality & Sync Model

### 3.1 Architectural Decision: Sidecar-to-File Cardinality

To prevent sidecar clutter while supporting both multi-format renditions and YouTube split-test stacks, ThumbLib uses a **Unified Sidecar Format (`*.tl.json`)** operating at two clean granularities:

1. **Stem-Grouped Asset Sidecar (`<stem>.tl.json`):**
Multiple file formats sharing the same filename stem in the same folder (e.g., `ep42_hero.pcraft`, `ep42_hero.png`, `ep42_hero.webp`, `ep42_hero.avif`) map to **one single sidecar**: `ep42_hero.tl.json`.
* *Why:* Tags, collection membership, state, agent notes, and custom fields describe the thumbnail *concept*, not a specific compression codec. Duplicating metadata across `.png` and `.webp` guarantees drift.
* Each physical file is listed inside the sidecar's `renditions` array with its relative filename, format, dimensions, byte size, BLAKE3 content hash, and role (`source`, `master`, `export`).
* One rendition is marked `is_primary: true` (default priority: `png` > `webp` > `jpg` > `avif` > `jxl` > source formats) for grid previewing and clipboard path copying.


2. **Multi-Variant Stack Sidecar (`<stack_slug>.tlstack.json`):**
When distinct image files in the same folder represent **variants in a stack** (e.g., `ep42_varA.png`, `ep42_varB.png`, `ep42_varC.png` for YouTube 3-way split testing), a single `<stack_slug>.tlstack.json` file can govern the entire stack.
* Shared metadata (collections, project tags, custom fields like `video_id`, and shared agent brief) lives at the stack level.
* Per-variant overrides (`variant_label`: `"A"`, `"B"`, `"C"`, individual `state`, `ctr_percent`, `agent_notes`, `parent_asset_id` lineage, and each variant's own `renditions` list) live in the `members` array inside that single file.
* *Cross-folder stacks:* If a user stacks assets located in different folders, each folder keeps its individual `<stem>.tl.json` referencing the shared `stack_id`, and SQLite stitches them seamlessly.
* *Dissolving/Moving a variant:* Removing a member from a stack automatically promotes its metadata (merged with inherited stack tags) into its own `<stem>.tl.json`.



#### Example Stack Sidecar (`ep42_ab_test.tlstack.json`)

```json
{
  "schema_version": 1,
  "kind": "stack",
  "stack_id": "01K9X2A7Q8M5V3R2T6Y9W1B4C0",
  "title": "EP42 - Why Rust Beats GC",
  "cover_asset_id": "01K9X2B1000000000000000000",
  "updated_at": "2026-11-30T01:15:42Z",
  "tags": {
    "collection": [
      "rust-deep-dives"
    ],
    "state": [
      "testing"
    ],
    "user": [
      "face-closeup",
      "high-contrast"
    ]
  },
  "custom_fields": {
    "video_id": "dQw4w9WgXcQ",
    "test_started": "2026-11-29"
  },
  "agent_notes": [
    {
      "id": "01K9X2AA000000000000000000",
      "author": "claude-thumb-skill",
      "created_at": "2026-11-30T00:50:00Z",
      "body": "Generated 3 framing variants; Variant B shifts subject left for title legibility."
    }
  ],
  "members": [
    {
      "asset_id": "01K9X2B1000000000000000000",
      "variant_label": "A - Red Arrow",
      "order": 0,
      "parent_asset_id": null,
      "state_override": "testing",
      "custom_fields_override": {
        "ctr_percent": 6.4
      },
      "renditions": [
        {
          "filename": "ep42_varA.pcraft",
          "role": "source",
          "blake3": "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262",
          "format": "pcraft",
          "is_primary": false,
          "bytes": 1122400
        },
        {
          "filename": "ep42_varA.png",
          "role": "master",
          "width": 1280,
          "height": 720,
          "blake3": "6666666666666666666666666666666666666666666666666666666666666666",
          "format": "png",
          "is_primary": true,
          "bytes": 174208
        },
        {
          "filename": "ep42_varA.webp",
          "role": "export",
          "width": 1280,
          "height": 720,
          "blake3": "7777777777777777777777777777777777777777777777777777777777777777",
          "format": "webp",
          "is_primary": false,
          "bytes": 32176
        }
      ]
    },
    {
      "asset_id": "01K9X2B9000000000000000000",
      "variant_label": "B - Clean Text",
      "order": 1,
      "parent_asset_id": "01K9X2B1000000000000000000",
      "renditions": [
        {
          "filename": "ep42_varB.png",
          "role": "master",
          "width": 1280,
          "height": 720,
          "blake3": "8888888888888888888888888888888888888888888888888888888888888888",
          "format": "png",
          "is_primary": true,
          "bytes": 174208
        }
      ],
      "agent_notes": [
        {
          "id": "01K9X2AD000000000000000000",
          "author": "studio",
          "created_at": "2026-11-30T01:01:00Z",
          "body": "Keep room for the title."
        }
      ]
    }
  ]
}
```

### 3.2 Portability Rules

* Sidecar files **never** store absolute filesystem paths; all file references are relative to the sidecar's containing folder.
* Zipping a folder (images + `*.tl.json` / `*.tlstack.json`) and dropping it into another user's or another machine's Library Root requires zero path rewriting.

### 3.3 SQLite Database & Rolling Shadow Persistence

* **Config & DB Location:**
* Linux: `~/.config/ThumbLib/` (honoring `$XDG_CONFIG_HOME/ThumbLib/`)
* macOS: `~/Library/Application Support/ThumbLib/`
* Windows: `%APPDATA%\ThumbLib\`
* Override via `THUMBLIB_CONFIG_DIR` env var or `--config-dir` flag.


* **Directory Contents:**
* `config.json` — Watch roots, UI preferences, editor paths, custom field definitions, sync conflict policy, keybindings.
* `thumblib.sqlite` — Primary index in `WAL` mode (`synchronous = NORMAL`, `foreign_keys = ON`, FTS5 virtual table for instant full-text search across notes, titles, tags, and custom fields).
* `shadows/` — Rolling shadow backups (e.g., `thumblib.shadow.01.sqlite` through `07`) created using SQLite's Online Backup API (`sqlite3_backup_init`) on a configurable schedule (default: on clean exit + every 30 minutes if dirty) and validated via `PRAGMA quick_check` before rotation.
* `cache/previews/` — Content-addressed preview cache (can live in OS cache dir like `~/.cache/ThumbLib/`).



### 3.4 Bidirectional Sync, Watching & Conflict Resolution

* **Live Watcher:** Uses `notify` (with debouncing, ~250 ms window) across all registered Library Roots to detect newly generated thumbnails, modified sidecars, renamed files, or newly dropped folders.
* **Atomic Writes:** All sidecar and `config.json` writes go through atomic write-temp-fsync-rename (`craft-atomic`) to prevent torn JSON reads by external agents.
* **Conflict Resolution ("Most Recent Wins"):**
* Every mutation stamps an RFC 3339 UTC `updated_at` timestamp in both the sidecar JSON and the SQLite row.
* When reconciling external sidecar edits (or imported folders) against SQLite, the record with the newer `updated_at` (falling back to filesystem `mtime` if an external tool edited the JSON without bumping `updated_at`) wins.
* **User Overwrite Confirmation Preference:** Configurable in Preferences:
* `Auto-apply newest (silent)` — Default for fluid agent workflows.
* `Confirm before overwriting SQLite` — Pops a non-blocking notification banner / conflict review modal showing field-level diffs (`DB Value` vs `Sidecar Value` + timestamps) before applying sidecar changes to SQLite.




* **Disaster Recovery:** A `Rebuild Database from Sidecars` command (UI + `tl db rebuild-from-sidecars`) scans all registered roots, parses every `*.tl.json` / `*.tlstack.json`, and reconstructs `thumblib.sqlite` cleanly—essential if a drive is remounted or the local DB is lost.

### 3.5 Folder Import & Legacy Sidecar Ingestion (`.xmp`, EXIF/IPTC)

When a user adds an existing folder (via drag-and-drop, File dialog, or `tl import <dir>`):

1. Scans recursively for supported image/source files and groups matching stems into Logical Assets.
2. **Existing ThumbLib sidecars:** Merges directly into SQLite (respecting the conflict policy).
3. **Legacy `.xmp` Sidecars & Embedded Metadata:** If no `.tl.json` exists, parses accompanying `.xmp` XML files (Adobe Bridge/Lightroom, Darktable, DigiKam) and embedded EXIF/IPTC/XMP headers:
* `dc:subject` / `lr:hierarchicalSubject` → mapped to `user` tags (with optional rule mapping specific prefixes to `collection` tags).
* `xmp:Label` → mapped to `state` tag (via configurable mapping table, e.g., Red → `wip`, Green → `candidate`).
* `dc:description` / `dc:title` → imported as initial asset title and note.
* `xmp:Rating` → imported into default `rating` custom field.
* Original `.xmp` files are **never deleted or modified**; ThumbLib writes new `.tl.json` files alongside them.


4. Generates background preview thumbnails and writes initial `.tl.json` files (atomic batch with progress bar).

---

## 4. Desktop GUI Specification (`egui` / `eframe`)

Built on `egui` 0.37 / `eframe` with `wgpu` rendering, mirroring the architecture of the `storytold` Craft apps (engine-first pure-data command layer + thin `egui` frontend, zero `unwrap`/`expect`/`panic` in shipped code).

### 4.1 Reused Ecosystem Crates

* `storytold/craft-libs` (pinned Git rev):
* `craft-ui` — Shared widgets (`ComboBox`, sections, recessed inputs, split panes via `layout::split_rect`, dock/floating panel adapters, SVG icon catalog, AccessKit-friendly focus handling).
* `craft-settings` — Persistent typed preferences (`config.json`).
* `craft-atomic` — Safe atomic file writes for sidecars and configs.
* `craft-platform` — Native file dialogs and OS dark/light appearance tracking.
* `craft-keymap` — Customizable keyboard chords, conflict detection, and override storage.
* `craft-quit` — Clean shutdown hooks and unsaved-operation guards.
* `craft-doc`, `craft-kra`, `craft-affinity` — Fast, bounded, panic-free rendition/preview extraction for `.pcraft`, `.kra`, and `.af` source files.


* `egui_ltreeview` (v0.10+, `egui` 0.37 compatible) — High-performance hierarchical folder tree (handles 100k nodes in ~3 ms) with multi-select, arrow-key navigation, context menus, and drag-and-drop.

### 4.2 Workspace Layout

```
+---------------------------------------------------------------------------------+
| Top Bar: [Search / Filter Query]  [Sort v]  [Grid Size ===o=]  [Sync Status] [⚙]|
+-------------------+-----------------------------------------+-------------------+
| LEFT SIDEBAR      | CENTER GALLERY GRID                     | OPTIONAL RHS      |
| (Collapsible)     |                                         | INSPECTOR         |
|                   |  +---------+  +---------+  +---------+  | (Collapsible)     |
| [Filter folders]  |  | [3] A/B |  |  PNG    |  |  WEBP   |  |                   |
| ▼ 📁 YouTube      |  |  THUMB  |  |  THUMB  |  |  THUMB  |  | [Selected Preview]|
|   ▶ 📁 2026-Q4    |  | ep42... |  | rust... |  | ai_...  |  | Path | 1280x720   |
|   ▼ 📁 Thumbnails |  | ● test  |  | ● wip   |  | ● pub   |  | Renditions: [3]   |
|     📁 Ep42       |  +---------+  +---------+  +---------+  |                   |
| ----------------- |                                         | State: [testing v]|
| COLLECTIONS       |  +---------+  +---------+  +---------+  | Collections: [+]  |
|  # rust-series    |  |  THUMB  |  |  THUMB  |  |  THUMB  |  | User Tags:   [+]  |
|  # high-ctr       |  +---------+  +---------+  +---------+  |                   |
| STATES            |                                         | Stack Members (3) |
|  ● inbox (12)     |                                         | Agent Notes       |
|  ● testing (3)    |                                         | Custom Fields [+] |
| USER TAGS         |                                         | [Resize][Crop][↗] |
+-------------------+-----------------------------------------+-------------------+
| Status Bar: 142 assets (3 selected) | Alt+Click: Copy Path | Daemon: Active     |
+---------------------------------------------------------------------------------+

```

### 4.3 Left Sidebar: Folder Tree & Taxonomy Filters

* **Folder TreeView (`egui_ltreeview`):**
* Top filter input (`Filter folders...`) filters the tree live to show only matching folder paths (and their ancestor chains) so large directory trees stay manageable.
* Clicking a folder scopes the grid to that directory; toggleable **"Include Subfolders"** switch.
* Context menu on folders: *Import/Rescan Folder*, *Open in OS File Manager*, *Copy Folder Path*, *Remove Root from Library* (non-destructive to disk).


* **Taxonomy Filter Panel (below Folder Tree):**
* Collapsible sections for **States**, **Collections**, and **User Tags** with live asset counts.
* Supports AND/OR multi-tag filtering and negation (`Alt`-click or right-click → *Exclude tag*).
* Special quick filters: *Stacks Only*, *Has Agent Notes*, *Unassigned / Inbox*, *Over 2 MB (YouTube limit warning)*.



### 4.4 Center Gallery Grid & Interaction Mechanics

* **Virtualized Grid:** Only decodes/uploads GPU textures (`wgpu`) for visible viewport rows + lookahead buffer; supports smooth thumbnail size slider (from compact filmstrip to large 16:9 cards).
* **Card Overlays (subtle, toggleable):**
* Stack badge (`3` with layered-card corner visual) + quick inline scrub/hover preview across stack members.
* State color dot/pill.
* Rendition format pill (e.g., `PNG +2`).
* Warning icon if primary export exceeds platform size limit (configurable, default 2 MB for YouTube).


* **Standard Selection Behavior:**
* **Single Left-Click:** Selects asset (replaces current selection) and populates the RHS Inspector.
* **`Ctrl`+Click (`Cmd`+Click on macOS):** Toggles clicked asset's membership in the active selection.
* **`Shift`+Click:** Selects contiguous range from the anchor item to the clicked item.
* **Keyboard Navigation:** Arrow keys move selection; `Ctrl+A` selects all visible; `Esc` clears selection.


* **Modifier-Key Clipboard Path Copy:**
* **`Alt`+Left-Click** (configurable in Preferences to `Ctrl+Shift+Click`, `Super+Click`, etc. to avoid Linux WM conflicts) copies the **absolute filesystem path** of the clicked asset's primary rendition to the system clipboard.
* If multiple assets are selected and the user presses `Ctrl+Shift+C` (or `Alt`-clicks within the selection), copies newline-separated absolute paths (with optional quoting preference for shell/prompt pasting).
* Triggers a brief, non-intrusive toast notification (`Copied: /home/user/thumbs/ep42_varA.png`).


* **Context Menu (Right-Click):**
* *Copy Absolute Path* / *Copy Specific Rendition Path*
* *Open Full Screen*
* *Edit in PhotoCraft* (or configured external editor)
* *Quick Ops:* Resize / Crop / Convert Format
* *Stack:* Group Selected into Stack / Expand Stack / Set as Stack Cover / Remove from Stack
* *Reveal in OS File Manager*



### 4.5 Full-Screen Lightbox Viewer

* **Entry/Exit:** Double-click any asset (or press `Space`/`Enter`) to enter full-screen viewer; `Esc` or double-click exits.
* **Zoom & Pan Controls:**
* **Mouse Wheel:** Smooth zoom centered on the cursor position (10% to 1600%, with crisp pixel-grid rendering above 400%).
* **Pan:** **Middle Mouse Button drag** OR **simultaneous Left + Right Mouse Button drag** (plus `Space` + Left-drag as an ergonomic fallback).
* **Quick View Shortcuts:** `0` / `F` Fit to screen, `1` 100% actual pixels, `Y` YouTube Preview Overlay (shows safe-zone timestamp badge in bottom-right corner and simulates YouTube sidebar/mobile thumbnail downscaling!).


* **Stack & Grid Stepping:** Left/Right arrows step through gallery; `Tab` or `[`/`]` cycles rapidly between variants inside the current Stack at locked zoom/pan coordinates for instant A/B comparison.

### 4.6 Optional Right-Hand Side (RHS) Inspector Panel

Toggleable via toolbar button or `I` shortcut; resizable via `craft-ui` split divider. Supports single-asset editing and **multi-select batch editing** (shows `Mixed` state for differing values):

1. **Asset Summary & Renditions:** Mini preview, filename, dimensions, aspect ratio, file size, and clickable list of all sibling renditions (`.pcraft`, `.png`, `.webp`) with a star toggle to choose the primary rendition.
2. **Taxonomy Editor:**
* **State:** Dropdown / pill selector (`inbox`, `wip`, `candidate`, `testing`, `published`, `archived` — customizable).
* **Collections:** Autocomplete multi-chip input (`collection` tags).
* **User Tags:** Autocomplete multi-chip input (`user` tags).


3. **Stack & Remix Lineage:**
* If in a stack: reorderable variant list, variant label editor, cover toggle.
* Remix lineage link (`Derived from: <parent asset>`) — clickable to jump to parent or view descendants.


4. **Agent & Creator Notes:** Chronological, editable list of timestamped notes showing author (`user` vs agent name like `claude-code` or `codex`) so users can read agent reasoning and leave instructions for the next agent run.
5. **User-Defined Custom Fields:**
* Users define field schemas in *Preferences → Custom Fields* (or inline `+ Add Field`):
* Supported types: `Text`, `Multiline Text`, `Number (Float/Int)`, `Boolean`, `Single Select (Enum)`, `Date`, `URL`.


* Rendered dynamically in the Inspector with appropriate typed widgets (`craft-ui` controls) and indexed in SQLite for filtering and agent queries.



---

## 5. Image Formats, Preview Pipeline & Editing

### 5.1 Supported Formats

| Tier | Formats | Decoding / Preview Strategy |
| --- | --- | --- |
| **Common Raster** | PNG, JPEG, GIF, BMP, TIFF, TGA, ICO | Pure-Rust `image` crate (SIMD-accelerated) |
| **Modern Web / HDR** | WebP, AVIF, JPEG XL (`.jxl`), HEIF/HEIC | `image` + `image-webp`, `rav1d`/`dav1d` or `libavif`, `jxl-oxide`, `libheif-rs` (feature-gated cleanly per OS) |
| **Vector** | SVG, SVGZ | `resvg` / `usvg` rasterized to cache |
| **Layered / Source** | PhotoCraft (`.pcraft`), PSD (`.psd`), Krita (`.kra`), Affinity (`.af`) | Embedded composite/rendition extraction via `storytold/craft-libs` (`craft-doc`, `craft-kra`, `craft-affinity`) + `psd` crate |

### 5.2 Preview Generation & Disk Cache

* Background worker pool (Tokio/Rayon bounded by `num_cpus - 1` so UI stays at 60–120 FPS).
* Generates two cached preview tiers per Logical Asset primary rendition:
* **Grid Thumbnail:** Max 512 px long edge, WebP encoded (~15–40 KB).
* **Quick-View / Agent Preview:** Max 1280 px long edge, WebP/JPEG encoded (reused by MCP/API to save agent vision tokens).


* Cache key: `<blake3_hash>_<tier>.webp`. Automatic LRU eviction with configurable disk quota (default: 2 GB).

### 5.3 Built-in Basic Image Operations

Accessible from the Inspector, Context Menu, Lightbox, CLI, and MCP:

* **Resize:** Pixel width/height, percentage scale, aspect-ratio lock, high-quality Lanczos3/CatmullRom filters, and built-in creator presets (`YouTube 1280×720`, `4K 1920×1080`, `Shorts/Vertical 1080×1920`, `Square 1080×1080`).
* **Crop:** Interactive aspect-ratio crop overlay (`16:9`, `9:16`, `4:3`, `1:1`, `Free`) with rule-of-thirds guides.
* **Format Conversion:** Convert between PNG, JPEG, WebP, AVIF, and JXL with quality slider, strip-metadata toggle, and **"Fit under 2 MB"** auto-quality solver for YouTube uploads.
* **Non-Destructive Output Modes:**
* *Save as Sibling Rendition* (same stem, new extension — automatically attaches to the existing `.tl.json`).
* *Save as New Stack Variant* (creates `<stem>_vN.<ext>`, links `parent_asset_id`, adds to stack).
* *Overwrite Original* (with optional trash/backup safeguard).



### 5.4 External Editor Integration (PhotoCraft Default)

* Operations beyond resize/crop/convert (layering, masking, typography, color grading, compositing) delegate to an external image editor.
* **Default Editor: PhotoCraft** (`storytold/photocraft`):
* ThumbLib auto-detects PhotoCraft by checking: (1) user-configured path in `config.json`, (2) system `PATH`, (3) standard OS install paths (Linux `/usr/bin/photocraft`, `~/.local/bin/photocraft`, Flatpak/AppImage locations; macOS `/Applications/PhotoCraft.app`; Windows `%LOCALAPPDATA%\Programs\PhotoCraft\` / `Program Files`).
* **Missing PhotoCraft Prompt:** When the user invokes *Edit Externally* and no editor is configured or detected, ThumbLib displays a dialog:
* **Download PhotoCraft:** Fetches the latest matching platform release metadata from `[https://github.com/storytold/photocraft/releases](https://github.com/storytold/photocraft/releases)`, verifies SHA-256 checksums, downloads/installs (or opens the official release page/installer per OS security conventions), and registers the binary path automatically.
* **Choose Custom Editor:** Opens Preferences to browse/select any editor executable (GIMP, Krita, Photoshop, Affinity, etc.) with optional CLI argument templates (e.g., `"{file}"`).




* When the user saves changes in PhotoCraft (whether updating a `.pcraft`/`.psd` source or exporting a `.png`), ThumbLib's live watcher detects the write, refreshes the rendition hash/preview, and updates the grid immediately.

---

## 6. Agent-Ready Architecture: CLI, Daemon, MCP & Local API

To eliminate redundant filesystem crawling and save LLM context tokens, `tl` acts as a unified single-binary (or thin client + daemon) interface.

### 6.1 Binary & Execution Modes

* `thumblib` (or `tl gui`) — Launches the `egui` desktop app. Connects to an existing `tl daemon` over IPC if running, or spawns an in-process engine.
* `tl <subcommand>` — Fast headless CLI for scripts, terminal workflows, and shell-based agent skills.
* `tl daemon` — Long-running background service owning the SQLite write lock, `notify` filesystem watcher, preview worker, local HTTP API, and optional Streamable HTTP MCP endpoint.
* `tl mcp` — Runs an MCP server over `stdio` (proxying to `tl daemon` if active, or opening SQLite in WAL mode directly), built with the official Rust MCP SDK (`rmcp`). Also compatible with Craft ecosystem gateway conventions (`craft-ai-mcp` style discovery).

### 6.2 Token-Saving CLI Command Surface (`tl`)

All commands support `--json` (compact single-line JSON for agents) and `--fields path,tags,state` (strict projection to minimize token usage):

```text
tl roots list | add <path> | remove <path>
tl import <folder> [--parse-xmp] [--dry-run]
tl sync [--prefer-disk | --prefer-db | --report]
tl query [--folder <rel>] [--collection <c>] [--state <s>] [--tag <t>]
         [--field <key=val>] [--text <fts>] [--stacks-only] [--limit 20]
tl info <asset_id|path> [--include-notes] [--include-stack]
tl tag add|rm <asset_id|path> --type <user|collection|state> <value>...
tl field set|rm <asset_id|path> <key> <value>
tl note add <asset_id|path> --author <name> "<message>"
tl stack create|add|remove|set-cover <stack_id> <asset_ids...>
tl op resize|crop|convert <asset_id|path> [--width W --height H --format webp --max-kb 2000 --as-variant]
tl db shadow-backup | verify | rebuild-from-sidecars
tl daemon start|stop|status
tl mcp [--transport stdio|http]

```

### 6.3 Model Context Protocol (MCP) Service (`tl mcp`)

Designed specifically to **minimize agent round-trips and token burn**:

| MCP Tool | Purpose & Token-Optimization Design |
| --- | --- |
| `library_overview` | Returns watch roots, folder summary counts, all defined `state`/`collection`/`user` tags, and custom field schemas in **one compact call** (< 500 tokens). |
| `search_assets` | Structured filter over SQLite + FTS5 (folders, tags, states, custom fields, stacks). Returns minimal projection (`asset_id`, `primary_path`, `stack_id`, `state`, `tags`, `snippet`) + cursor pagination. |
| `get_asset_bundle` | Fetches complete metadata, all renditions, sibling stack variants, remix lineage, and agent notes for 1–N assets in a single batched call. |
| `get_visual_preview` | Returns the cached downscaled preview (e.g., 512 px WebP or path to cached preview) instead of forcing the agent to load a 12 MB 4K PNG into its vision window. |
| `mutate_metadata` | Batched atomic update of tags (`user`/`collection`/`state`), custom fields, and `agent_notes` across one or many assets; updates SQLite and writes `.tl.json` atomically. |
| `manage_stack` | Creates or updates a thumbnail stack (e.g., grouping 3 newly generated A/B/C test variants), sets labels/cover, and records `parent_asset_id` remix lineage. |
| `register_generated_asset` | Called by an agent immediately after generating/saving an image file to disk: registers it in SQLite, creates/updates the sidecar with prompt/model notes and `parent_asset_id`, and avoids waiting for FS watcher lag. |
| `transform_image` | Executes built-in resize, crop, or format conversion (e.g., *"export YouTube-ready WebP under 2 MB"*) without needing external ImageMagick/Python scripts. |

### 6.4 Local Service API (Daemon HTTP / IPC)

Bound strictly to `127.0.0.1:<port>` (default `127.0.0.1:47821`, configurable, with optional Unix domain socket on Linux/macOS and Named Pipe on Windows, plus auto-generated local bearer token stored in `~/.config/ThumbLib/daemon.token` with `0600` permissions):

* `GET /v1/health` — Daemon status, DB health, active roots, sync queue depth.
* `GET /v1/taxonomy` — Lists all `state`, `collection`, and `user` tags + custom field definitions.
* `GET /v1/folders` — Hierarchical folder tree with asset counts.
* `GET /v1/assets` — Paginated search/filter query with `fields` projection.
* `GET /v1/assets/{id}` — Full asset/rendition/lineage/notes payload.
* `PATCH /v1/assets/{id}` — Partial update for tags, state, custom fields, notes (syncs to sidecar).
* `POST /v1/assets/batch` — Batch metadata mutations.
* `GET /v1/assets/{id}/preview?tier=grid|medium` — Streams cached WebP preview bytes.
* `POST /v1/stacks` / `PATCH /v1/stacks/{id}` — Create and modify stacks.
* `POST /v1/import` — Trigger folder scan & XMP/sidecar scaffolding.
* `POST /v1/ops` — Invoke resize/crop/convert job.
* `GET /v1/events` — Server-Sent Events (SSE) stream pushing real-time index changes (`asset_added`, `metadata_updated`, `conflict_detected`) to the GUI and external clients.

---

## 7. Data Schema Overview (SQLite)

Key normalized tables inside `thumblib.sqlite`:

* `roots (id, label, abs_path, created_at)`
* `folders (id, root_id, rel_path, parent_folder_id)`
* `stacks (id, folder_id, sidecar_rel_path, title, cover_asset_id, updated_at)`
* `assets (id, folder_id, stack_id, stem, title, variant_label, stack_order, parent_asset_id, sidecar_rel_path, updated_at)`
* `renditions (id, asset_id, filename, format, role, is_primary, width, height, bytes, blake3, mtime)`
* `tags (id, kind CHECK(kind IN ('user','collection','state')), name, color, sort_order)`
* `asset_tags (asset_id, tag_id)` & `stack_tags (stack_id, tag_id)`
* `custom_field_defs (key, label, field_type, options_json, sort_order)`
* `custom_field_values (entity_kind, entity_id, field_key, value_text, value_num, value_bool)`
* `agent_notes (id, entity_kind, entity_id, author, body, created_at)`
* `search_fts` (SQLite FTS5 virtual table indexing asset titles, stems, tags, custom text fields, and agent notes)

---

## 8. Cross-Platform & Packaging Plan

| Platform | Config / DB Path | Cache Path | Packaging Formats | Notes |
| --- | --- | --- | --- | --- |
| **Linux (Primary)** | `~/.config/ThumbLib/` (`$XDG_CONFIG_HOME`) | `~/.cache/ThumbLib/` | `.tar.gz`, AppImage, `.deb`, Arch AUR, Flatpak (planned) | Wayland & X11 via `eframe`/`wgpu`; clipboard via `arboard` with Wayland/X11 persistence handling. |
| **macOS** | `~/Library/Application Support/ThumbLib/` | `~/Library/Caches/ThumbLib/` | `.dmg` / `.app` bundle (Universal arm64 + x86_64) | `Cmd` modifier mappings via `craft-keymap`; native quit via `craft-quit`. |
| **Windows** | `%APPDATA%\ThumbLib\` | `%LOCALAPPDATA%\ThumbLib\Cache\` | `.msi` / portable `.zip` | Path normalization (forward slashes in sidecars, native OS separators on clipboard copy). |

---

## 9. Non-Functional Requirements & Guardrails

* **Performance Targets:**
* Cold startup to interactive grid (10,000 indexed assets): **< 400 ms**.
* Filter/tag/FTS5 query latency: **< 15 ms**.
* Grid scroll framerate: steady **60+ FPS** with async texture streaming.


* **Safety & Reliability:**
* Non-destructive by default: ThumbLib never deletes user image files unless explicitly commanded via a Trash/Recycle Bin action (using the `trash` crate).
* Panic-free parsing: Enforce strict memory/depth budgets on hostile/corrupt images, XMP XML, and JSON sidecars (following `craft-libs` bounded-parser conventions).
* Rolling shadow backups guarantee recovery from abrupt power loss or filesystem corruption.


* **Security:**
* Daemon API binds strictly to loopback (`127.0.0.1`) or local IPC socket; no telemetry or outbound network calls except an explicit, user-initiated PhotoCraft download/update check.



---

## 10. Phased Implementation Roadmap

### Phase 1: Core Engine, Storage & Import (`tl-core`, `tl-cli`)

* Define Cargo workspace (Edition 2024) separating `tl-core` (pure data, SQLite, sidecar sync, XMP parser, image ops), `tl-daemon` (watcher, HTTP API, MCP), `tl-cli`, and `tl-gui`.
* Implement SQLite schema, FTS5 search, rolling shadow backups, atomic `*.tl.json` / `*.tlstack.json` persistence, stem grouping, and `.xmp`/EXIF scaffolding import.
* Ship `tl` CLI core commands (`roots`, `import`, `query`, `tag`, `stack`, `note`, `sync`, `db`).

### Phase 2: Desktop GUI MVP (`tl-gui`)

* Scaffold `eframe`/`egui` 0.37 app integrating `storytold/craft-libs` (`craft-ui`, `craft-settings`, `craft-platform`, `craft-keymap`) and `egui_ltreeview`.
* Build left filterable Folder Tree + Taxonomy filters, virtualized Gallery Grid with standard `Ctrl`/`Shift` multi-select and modifier-key absolute-path clipboard copy.
* Implement Full-Screen Lightbox (cursor-anchored wheel zoom, middle-drag + LMB+RMB drag pan, stack stepping).
* Implement collapsible RHS Inspector with typed tags, stack management, agent notes, and user-defined custom fields.

### Phase 3: Preview Pipeline, Image Ops & PhotoCraft Integration

* Build async preview cache supporting common, modern (WebP/AVIF/JXL/HEIF/SVG), and layered source formats (`.pcraft`, `.psd`, `.kra`, `.af`) via `craft-doc`/`craft-kra`/`craft-affinity`.
* Add built-in Resize, Crop, and Format Conversion (with YouTube 2 MB target solver).
* Implement PhotoCraft auto-detection, download/install prompt modal, and Preferences custom editor selector.
* Add live `notify` watcher and conflict-resolution confirmation dialog.

### Phase 4: Daemon, Local API & MCP Server (`tl-daemon`, `tl-mcp`)

* Implement `tl daemon` with loopback REST API + SSE event stream.
* Build `tl mcp` using `rmcp` exposing the token-optimized toolset (`library_overview`, `search_assets`, `get_asset_bundle`, `get_visual_preview`, `mutate_metadata`, `manage_stack`, `register_generated_asset`, `transform_image`).
* Author a reference companion **Agent Skill** (`SKILL.md`) demonstrating how Claude Code / Codex / OpenCode / custom harnesses drive `tl mcp` and `tl` CLI.

### Phase 5: Cross-Platform Polish & Release Packaging

* CI matrix on Linux, macOS, and Windows (unit tests, conflict/recovery fuzz tests, `clippy -D warnings`, binary packaging).
* Finalize YouTube safe-zone preview overlay, keyboard shortcut customization UI, and documentation.
