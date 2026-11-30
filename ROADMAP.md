# Roadmap

**Authoritative PRD:** [PRD.md](PRD.md) (Version 1.0 Draft — ThumbLib `tl`)  
**Plan revision:** `2026-11-30` (`M0` (`P00`, `P01`) complete; `P02` workslices composed and mapped)  
**Destination repository:** `ndx-au/ThumbLib` (default branch `main`)

Keep live execution state, test transcripts, known-bad control results, and phase-exit evidence on the mapped GitHub issues. Derived reconciliation state is tracked in [ROADMAP.state.json](ROADMAP.state.json).

## Hierarchy & Phase Map

| Milestone | Release / Qualification Point | Contributing Phases | PRD Coverage |
| --- | --- | --- | --- |
| **M0** | Headless Core & CLI Alpha (Linux) | `P00`, `P01` | §1–§3, §6.1–§6.2 (core CLI), §7, §9 (storage/query/safety), §10 Phase 1 |
| **M1** | Desktop Studio Beta (Linux) | `P02`, `P03` | §3.3–§3.5 (live watcher, conflict UI, cache), §4 (excl. §4.5 `Y` overlay), §5, §6.2 (`op`, `gui`), §9 (UI perf/safety), §10 Phases 2–3 |
| **M2** | Agent-Ready Daemon & MCP Release | `P04` | §6.1–§6.4 (daemon, REST/SSE, `rmcp` MCP, companion skill), §9 (security), §10 Phase 4 |
| **M3** | Cross-Platform v1.0 GA Release | `P05` | §3.2 (cross-OS portability), §4.5 (`Y` YouTube overlay), §4.1/§8 (keymap UI, Linux/macOS/Windows packaging), §9–§10 Phase 5 |

---

## Milestones

### M0 — Headless Core & CLI Alpha (Linux)

- **User outcome:** Creators, developers, and shell-based agents on Linux can register OS directories as Library Roots, import existing thumbnail folders (including multi-format stem grouping and non-destructive `.xmp`/EXIF/IPTC metadata ingestion), organize logical assets into A/B stacks, collections, workflow states, tags, custom fields, and notes, query with token-efficient `--json` / `--fields` output, synchronize sidecars bidirectionally, and recover SQLite cleanly from sidecars or rolling shadow backups.
- **Contributing phases:** `P00`, `P01`.
- **Dependencies:** None (starts from [PRD.md](PRD.md) v1.0).
- **Release criteria:**
  1. All `P00` and `P01` exit gates pass on GitHub-hosted Linux CI (`ubuntu-latest`) and local Linux verification with zero `unwrap`/`expect`/`panic` in shipped code and `cargo clippy --workspace --all-targets -- -D warnings` clean.
  2. Filtered tag/field/FTS5 queries complete in **< 15 ms** p95 against a documented 10,000-asset synthetic library fixture via the `tl query` entry point.
  3. Disaster recovery (`tl db rebuild-from-sidecars` and restore from a `PRAGMA quick_check`-validated rolling shadow backup) reproduces 100% of logical assets, stacks, tags, custom fields, and notes on an isolated fixture.
  4. Independent phase-exit review verifies decisive checks and known-bad controls for both `P00` and `P01`.
- **External qualification:** None beyond repository CI runner routing (GitHub-hosted `ubuntu-latest` for public `ndx-au/ThumbLib`) and pinned `storytold/craft-libs` Git dependency resolution (recorded on `P00` issues).

### M1 — Desktop Studio Beta (Linux)

- **User outcome:** Creators on Linux can use the `thumblib` (`egui`/`eframe` `wgpu`) desktop app for daily thumbnail management: filter real OS folders and typed taxonomies, browse a smooth virtualized gallery grid with standard multi-select and modifier-key absolute-path clipboard copy, inspect and compare stack variants in a full-screen lightbox (cursor zoom, middle-drag / LMB+RMB pan, locked-zoom A/B stepping), batch-edit metadata/notes/custom fields in a collapsible inspector, preview raster/modern/vector/layered source formats (`.pcraft`, `.psd`, `.kra`, `.af`, WebP, AVIF, JXL, HEIF, SVG) from an LRU cache, perform built-in Resize/Crop/Convert (including the YouTube 2 MB auto-solver), launch PhotoCraft or a custom external editor, and observe live filesystem updates with configurable conflict confirmation.
- **Contributing phases:** `P02`, `P03`.
- **Dependencies:** `M0` complete (`P00`, `P01`).
- **Release criteria:**
  1. All `P02` and `P03` exit gates pass with independent reproduction and known-bad controls.
  2. Cold startup to interactive grid at 10,000 indexed assets measures **< 400 ms** on the documented Linux desktop test machine.
  3. Virtualized gallery grid maintains **>= 60 FPS** while scrolling across cached and streaming preview textures with bounded background worker concurrency (`num_cpus - 1`).
  4. Hostile/corrupt image, SVG, XMP, and layered source fixtures decode or fail cleanly with structured errors and zero panics or unbounded memory growth.
  5. Live `notify` watching, conflict review confirmation, built-in image ops (including <= 2 MB YouTube solver), and external PhotoCraft edit/save-back loop pass end-to-end.
- **External qualification:**
  - **Linux desktop session matrix (Wayland & X11):** Verify `wgpu` rendering, `arboard` clipboard persistence after copy, `craft-platform` native file dialogs, and configurable modifier-key path copy without WM capture conflict. Evidence recorded on owning `P02`/`P03` issues.
  - **PhotoCraft release download flow:** Verify against live `https://github.com/storytold/photocraft/releases` metadata (SHA-256 verification and automatic path registration, plus graceful handling when no matching platform asset is published). Evidence recorded on the owning `P03` issue.

### M2 — Agent-Ready Daemon & MCP Release

- **User outcome:** External AI agents (Claude Code, Codex, OpenCode, or custom harnesses) can inspect library taxonomy, query thumbnails, fetch cached vision previews, batch-mutate metadata/notes, create/update stacks with remix lineage, immediately register freshly generated images, and invoke built-in image transforms via `tl mcp` (`rmcp`, `stdio` or Streamable HTTP) or the loopback authenticated `tl daemon` REST + SSE API—while `thumblib` GUI reflects agent edits in real time with zero SQLite lock errors.
- **Contributing phases:** `P04`.
- **Dependencies:** `M1` complete (`P02`, `P03`).
- **Release criteria:**
  1. All `P04` exit gates pass with independent reproduction and known-bad controls.
  2. `tl daemon` binds strictly to `127.0.0.1` / local IPC socket with a `0600` bearer token (`daemon.token`) and rejects unauthenticated or non-loopback requests.
  3. All 8 MCP tools and all 12 `/v1/*` REST + SSE endpoints pass end-to-end tests; `library_overview` stays **< 500 tokens** on the documented reference library fixture.
  4. Concurrent CLI, MCP, HTTP, watcher, and GUI operations produce zero `SQLITE_BUSY` failures and deliver live SSE updates to the GUI.
  5. Companion Agent Skill (`SKILL.md`) completes a full generate → register → stack → tag → export workflow cleanly.
- **External qualification:**
  - **External MCP client interoperability:** Smoke-test `tl mcp` (`stdio` and Streamable HTTP) from at least one real external MCP client/harness using the shipped companion `SKILL.md`. Evidence recorded on the owning `P04` issue.

### M3 — Cross-Platform v1.0 GA Release

- **User outcome:** Creators on Linux, macOS (Universal arm64 + x86_64), and Windows can install native ThumbLib packages, customize keybindings in Preferences, toggle the YouTube safe-zone & downscale preview overlay in the lightbox, and zip/move sidecar-backed folders across operating systems without path breakage.
- **Contributing phases:** `P05`.
- **Dependencies:** `M2` complete (`P04`).
- **Release criteria:**
  1. All `P05` exit gates pass with independent reproduction and known-bad controls.
  2. Cross-platform CI matrix (Linux, macOS, Windows) passes unit, integration, conflict/recovery fuzz/property tests, and `clippy -D warnings`.
  3. YouTube safe-zone/downscale overlay (`Y` in lightbox) and keybinding customization UI (`craft-keymap` conflict detection + persistence) pass acceptance checks.
  4. Zipped folder containing images, `*.tl.json`, and `*.tlstack.json` round-trips across Linux, macOS, and Windows with zero path rewriting or metadata loss.
  5. Native release bundles build cleanly and pass clean-machine smoke tests on Linux, macOS, and Windows.
- **External qualification:**
  - **macOS (arm64 + x86_64):** `.dmg` / `.app` Universal bundle, `~/Library/Application Support/ThumbLib/`, `Cmd` keymaps, native quit via `craft-quit`, Unix socket/loopback daemon.
  - **Windows (x86_64):** `.msi` / portable `.zip`, `%APPDATA%\ThumbLib\`, Named Pipe / loopback daemon, forward-slash sidecars vs native backslash clipboard copy.
  - **Linux packaging:** `.tar.gz`, AppImage, and `.deb` clean-install smoke tests (Arch AUR and Flatpak tracked explicitly as optional/post-1.0 packaging extensions per PRD §8 unless promoted in `P05` entry).
  - Evidence for all external qualifications is recorded on the owning `P05` workslice issues.

---

## Phases

### P00 — Workspace Bootstrap, Ecosystem Pinning & Domain Contracts

- **Milestone and entry conditions:**
  - **Parent milestone:** `M0 — Headless Core & CLI Alpha (Linux)`.
  - **Predecessor gates:** None. Requires [PRD.md](PRD.md) v1.0, confirmed GitHub Issues write access on `ndx-au/ThumbLib`, Rust toolchain >= 1.95 (Edition 2024), and network access to resolve pinned `storytold/craft-libs` + `storytold/egui` (0.37) / `storytold/winit` commits.
- **Outcome and scope:**
  - **Risk resolved & user/contributor outcome:** Eliminates upfront ecosystem integration risk by establishing the multi-crate Cargo workspace (`tl-core`, `tl-cli`, `tl-gui`, `tl-daemon`) pinned to a known-good `storytold/craft-libs` revision, verifying `egui` 0.37 / `eframe` / `wgpu` + `egui_ltreeview` compatibility, verifying CI execution on GitHub-hosted Linux (`ubuntu-latest`), implementing OS config/cache path resolution (`--config-dir` / `THUMBLIB_CONFIG_DIR`), and locking down versioned `schema_version: 1` domain and sidecar data contracts (`*.tl.json`, `*.tlstack.json`) with canonical ADRs under `docs/decisions/`.
  - **Scope refinement (`2026-11-30`):** `P00-S04` originally targeted the org self-hosted `linux-ci` (`ndx-linux`) runner group inherited from `ndx-au/ndx-dev-template`. Because `ndx-au/ThumbLib` is a public repository and `ndx-au/github-runners` restricts `linux-ci` strictly to private repositories (`allows_public_repositories=false`) to avoid exposing persistent Docker-enabled VMs to untrusted public triggers, Linux CI for `ThumbLib` is routed to ephemeral GitHub-hosted `ubuntu-latest` runners (and `macos-latest`/`windows-latest` in `P05`). Slice ID `P00-S04` ([#4](https://github.com/ndx-au/ThumbLib/issues/4)) is preserved with this rationale recorded on the issue.
  - **PRD requirements covered:** §1 (workspace & `craft-libs` principle), §2 (domain model types: ULID IDs, roots, folders, assets, renditions, stacks, typed tag namespaces, custom field definitions), §3.1–§3.2 (sidecar schema v1 JSON contract, portability/relative-path invariant, primary rendition priority rules, resolving canonical rendition `role` vs `is_primary` naming), §3.3 (cross-platform config/cache directory resolution and overrides), §4.1 (`craft-libs` + `egui` 0.37 + `egui_ltreeview` build compatibility), §9 (workspace lints: `unsafe_code = "forbid"`, zero `unwrap`/`expect`/`panic` policy, bounded JSON deserialization).
  - **Exclusions:** SQLite storage engine, FTS5 indexing, `.xmp`/EXIF ingestion, CLI business commands, GUI panels/rendering, preview decoding, and daemon HTTP/MCP endpoints (deferred to `P01`–`P04`).
- **Exit gates:**
  1. **Workspace & CI green (Owner: `P00-S04`, local foundation `P00-S01`, independent exit review `P00-S05`):** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` pass locally and in GitHub Actions on `ubuntu-latest`, including compiling the pinned `storytold/craft-libs` dependencies (`craft-ui`, `craft-settings`, `craft-atomic`, `craft-platform`, `craft-keymap`, `craft-quit`) and an `egui_ltreeview` compile/layout smoke test. *Known-bad control:* Introduce a deliberate `unwrap()` or `unsafe` block (or invalid lint violation) in a temporary check branch/fixture and confirm the CI/clippy gate fails as expected.
  2. **Sidecar v1 contract & portability enforcement (Owner: `P00-S03`, independent exit review `P00-S05`):** Golden round-trip tests pass for both `<stem>.tl.json` and `<stack_slug>.tlstack.json` (including PRD §3.1 example payload) with atomic write-temp-fsync-rename via `craft-atomic`, bounded parser limits, and strict rejection of absolute or parent-escaping (`..`) rendition paths. *Known-bad control:* Feed sidecar fixtures containing an absolute path (`/tmp/a.png`, `C:\a.png`), path traversal (`../escape.png`), unknown `schema_version`, and oversized/deeply nested JSON; confirm structured rejection with zero panics.
  3. **Isolated path & config resolution (Owner: `P00-S02`, independent exit review `P00-S05`):** Config/DB/cache path resolution respects `--config-dir`, `THUMBLIB_CONFIG_DIR`, and OS defaults without writing outside the configured directory; `config.json` round-trips cleanly via `craft-settings` + `craft-atomic`. *Known-bad control:* Pass a read-only/unwritable `--config-dir` and malformed `config.json`; confirm clear error return and no fallback writes into `$HOME`.
  4. **ADRs recorded (Owners: `P00-S01` ADR-0001 & `P00-S03` ADR-0002, audit in `P00-S05`):** Architecture decisions for `craft-libs` pinning/patches, canonical sidecar v1 schema enums (`role` / `is_primary` / CLI naming), and workspace crate boundaries are committed under `docs/decisions/`.
- **Workslice mappings:**

  | Slice ID | Issue | Dependencies | Assigned Gates / Role |
  | --- | --- | --- | --- |
  | `P00-S01` | [#1 — Scaffold Cargo workspace, lint policy, and craft-libs + egui_ltreeview pin](https://github.com/ndx-au/ThumbLib/issues/1) | None | Exit Gate 1 (local foundation), Exit Gate 4 (`ADR-0001`) |
  | `P00-S02` | [#2 — Implement cross-platform config/cache path resolution and atomic config.json persistence](https://github.com/ndx-au/ThumbLib/issues/2) | `P00-S01` ([#1](https://github.com/ndx-au/ThumbLib/issues/1)) | Exit Gate 3 |
  | `P00-S03` | [#3 — Define domain model and v1 sidecar codecs (*.tl.json, *.tlstack.json) with portability & bounded parsing](https://github.com/ndx-au/ThumbLib/issues/3) | `P00-S01` ([#1](https://github.com/ndx-au/ThumbLib/issues/1)) | Exit Gate 2, Exit Gate 4 (`ADR-0002`) |
  | `P00-S04` | [#4 — Configure Linux CI workflow on linux-ci (ndx-linux) and verify runner access](https://github.com/ndx-au/ThumbLib/issues/4) | `P00-S01` ([#1](https://github.com/ndx-au/ThumbLib/issues/1)) | Exit Gate 1 (GitHub-hosted `ubuntu-latest`; refined from private-only `linux-ci`) |
  | `P00-S05` | [#5 — Run P00 integrated phase-exit verification and independent gate review](https://github.com/ndx-au/ThumbLib/issues/5) | `P00-S01` ([#1](https://github.com/ndx-au/ThumbLib/issues/1)), `P00-S02` ([#2](https://github.com/ndx-au/ThumbLib/issues/2)), `P00-S03` ([#3](https://github.com/ndx-au/ThumbLib/issues/3)), `P00-S04` ([#4](https://github.com/ndx-au/ThumbLib/issues/4)) | Integrated `P00` Phase-Exit Gate (independent reproduction of Gates 1–4) |

---

### P01 — Core Engine, Dual-Redundant Storage, Import & Headless CLI (`tl-core`, `tl-cli`)

- **Milestone and entry conditions:**
  - **Parent milestone:** `M0 — Headless Core & CLI Alpha (Linux)`.
  - **Predecessor gates:** `P00` closed as completed with all exit gates verified.
  - **Fixtures required:** Synthetic 10,000-asset corpus generator; multi-format stem fixtures (`.pcraft`, `.png`, `.webp`, `.avif`, `.jxl`); same-folder and cross-folder stack fixtures; legacy `.xmp` (Adobe/Darktable/DigiKam style) + embedded EXIF/IPTC image fixtures; malformed/hostile `.xmp` and JSON fixtures.
- **Outcome and scope:**
  - **Outcome:** Users and shell-based agents can manage an entire thumbnail library headlessly through `tl`: register roots, import existing folders with stem grouping and non-destructive `.xmp`/EXIF/IPTC migration, tag/categorize/annotate assets and stacks, define and query custom fields, run sub-15 ms FTS5 searches with compact `--json` / `--fields` projections, reconcile external sidecar edits via Most-Recent-Wins conflict detection, and recover from DB corruption via rolling shadow backups or full sidecar rebuild.
  - **PRD requirements covered:** §2 (full domain model persistence), §3.1–§3.5 (stem grouping, `<stem>.tl.json`, `<stack_slug>.tlstack.json`, cross-folder stacks, stack dissolution/member promotion, SQLite WAL + FTS5, rolling shadow backups `01`..`07` via SQLite Online Backup API + `PRAGMA quick_check`, atomic writes, bidirectional sync, Most-Recent-Wins `updated_at` with `mtime` fallback, conflict reporting, `tl db rebuild-from-sidecars`, recursive import & non-destructive `.xmp`/EXIF/IPTC ingestion with configurable `xmp:Label` → state mapping), §6.2 (`tl roots`, `tl import`, `tl sync`, `tl query`, `tl info`, `tl tag`, `tl field`, `tl note`, `tl stack`, `tl db` with `--json` & `--fields`), §7 (all 11 normalized SQLite tables + `search_fts`), §9 (< 15 ms query latency, panic-free bounded XMP/JSON parsing, non-destructive default).
  - **Exclusions:** Live `notify` watcher daemon, GUI conflict confirmation modal, `tl op` image transforms, preview generation/cache, `tl gui`, `tl daemon`, and `tl mcp` (deferred to `P02`–`P04`).
- **Exit gates:**
  1. **End-to-end CLI workflow & token projection (Owner: `P01-S04`, storage foundation `P01-S01`, independent exit review `P01-S06`):** Full CLI journey (`roots add` → `import --parse-xmp` → `tag` → `field set` → `note add` → `stack create/add/remove/set-cover` → `query --json --fields` → `info`) succeeds through the compiled `tl` binary against an isolated `--config-dir`, producing valid single-line JSON restricted strictly to requested `--fields`. *Known-bad control:* Query with unknown `--fields`, invalid tag namespace, or mismatched custom-field type; confirm non-zero exit with structured error and unchanged DB/sidecars.
  2. **Legacy `.xmp` / EXIF / IPTC non-destructive import (Owner: `P01-S02`, CLI entry point `P01-S04`, independent exit review `P01-S06`):** `tl import --parse-xmp` maps `dc:subject`/`lr:hierarchicalSubject`, `xmp:Label`, `dc:title`/`dc:description`, and `xmp:Rating` into new `.tl.json` sidecars and SQLite while leaving original `.xmp` and image files byte-identical (verified by BLAKE3 before/after). *Known-bad control:* Feed XML bomb / deeply nested / truncated `.xmp` and corrupt EXIF headers; confirm bounded parser rejects them gracefully without panic or aborting valid siblings.
  3. **Bidirectional sync, conflict policy & stack portability (Owner: `P01-S03`, CLI entry point `P01-S04`, independent exit review `P01-S06`):** External sidecar edits reconcile deterministically via `tl sync` (newer RFC 3339 `updated_at` or `mtime` fallback wins; `--report`, `--prefer-disk`, `--prefer-db` honor policy); dissolving/moving a stack member promotes merged stack+override metadata into `<stem>.tl.json`; zipping and re-importing a folder under a different root path preserves 100% of metadata without path rewriting. *Known-bad control:* Mutate both DB and sidecar with diverging values and confirm `tl sync --report` flags the exact field-level conflict rather than silently losing the newer edit.
  4. **Disaster recovery & shadow backup verification (Owner: `P01-S01`, unified CLI formatting `P01-S04`, independent exit review `P01-S06`):** Rolling shadow rotation (`thumblib.shadow.01.sqlite`..`07`) validates each backup via `PRAGMA quick_check` before rotation; both shadow restore and `tl db rebuild-from-sidecars` reconstruct 100% of logical assets, renditions, stacks, tags, custom fields, and notes after deleting/corrupting `thumblib.sqlite`. *Known-bad control:* Corrupt `thumblib.sqlite` (truncated/zeroed header) and a staging shadow file; confirm `tl db verify` detects corruption and rotation refuses to overwrite healthy shadows with a corrupt backup.
  5. **Query performance benchmark (Owner: `P01-S05`, storage/index foundation `P01-S01`, independent exit review `P01-S06`):** Against a documented 10,000-asset, multi-folder, tagged/annotated SQLite corpus on Linux, filtered tag + custom field + FTS5 queries via `tl query` measure **< 15 ms** p95 (recording hardware, corpus shape, cold/warm cache, and measurement stages). *Known-bad control:* Run the same benchmark with FTS5/indexes intentionally disabled in a test harness and verify latency regression is caught by the threshold check.
- **Workslice mappings:**

  | Slice ID | Issue | Dependencies | Assigned Gates / Role |
  | --- | --- | --- | --- |
  | `P01-S01` | [#8 — Implement SQLite storage engine, 11-table schema, FTS5 search, rolling shadow backups & rebuild foundation](https://github.com/ndx-au/ThumbLib/issues/8) | None | Exit Gate 4 (`ADR-0003`); storage/index foundation for Exit Gates 1 & 5 |
  | `P01-S02` | [#9 — Implement recursive folder import, multi-format stem grouping & non-destructive .xmp/EXIF/IPTC ingestion](https://github.com/ndx-au/ThumbLib/issues/9) | `P01-S01` ([#8](https://github.com/ndx-au/ThumbLib/issues/8)) | Exit Gate 2 (core engine & fixtures) |
  | `P01-S03` | [#10 — Implement bidirectional sync, conflict resolution, stack lifecycle & folder portability](https://github.com/ndx-au/ThumbLib/issues/10) | `P01-S01` ([#8](https://github.com/ndx-au/ThumbLib/issues/8)), `P01-S02` ([#9](https://github.com/ndx-au/ThumbLib/issues/9)) | Exit Gate 3 (core engine & fixtures) |
  | `P01-S04` | [#11 — Build headless tl CLI surface with compact --json and strict --fields token projection](https://github.com/ndx-au/ThumbLib/issues/11) | `P01-S01` ([#8](https://github.com/ndx-au/ThumbLib/issues/8)), `P01-S02` ([#9](https://github.com/ndx-au/ThumbLib/issues/9)), `P01-S03` ([#10](https://github.com/ndx-au/ThumbLib/issues/10)) | Exit Gate 1; CLI entry-point verification for Exit Gates 2–4 |
  | `P01-S05` | [#12 — Build 10,000-asset synthetic corpus generator and < 15 ms p95 tl query benchmark](https://github.com/ndx-au/ThumbLib/issues/12) | `P01-S04` ([#11](https://github.com/ndx-au/ThumbLib/issues/11)) | Exit Gate 5 |
  | `P01-S06` | [#13 — Run P01 integrated phase-exit verification and independent gate review](https://github.com/ndx-au/ThumbLib/issues/13) | `P01-S01` ([#8](https://github.com/ndx-au/ThumbLib/issues/8)), `P01-S02` ([#9](https://github.com/ndx-au/ThumbLib/issues/9)), `P01-S03` ([#10](https://github.com/ndx-au/ThumbLib/issues/10)), `P01-S04` ([#11](https://github.com/ndx-au/ThumbLib/issues/11)), `P01-S05` ([#12](https://github.com/ndx-au/ThumbLib/issues/12)) | Integrated `P01` Phase-Exit Gate (independent reproduction of Gates 1–5 & `M0` release criteria) |

---

### P02 — Desktop GUI MVP (`tl-gui`)

- **Milestone and entry conditions:**
  - **Parent milestone:** `M1 — Desktop Studio Beta (Linux)`.
  - **Predecessor gates:** `M0` (`P00`, `P01`) closed as completed with evidence.
  - **Fixtures & access:** Linux desktop test environment (Wayland and/or X11) with `wgpu` GPU adapter (plus headless/software adapter for automated `egui_kittest` / `craft-ui-test-kit` UI tests); 10,000-asset indexed benchmark library; multi-variant stack and remix-lineage test corpus.
- **Outcome and scope:**
  - **Outcome:** Creators can launch `thumblib` (or `tl gui`) to visually manage their thumbnail libraries through a fast `egui`/`eframe` (`wgpu`) desktop studio: filter real OS folders in `egui_ltreeview`, slice by States/Collections/User Tags/quick filters, scroll a virtualized 60+ FPS gallery grid, multi-select (`Click`, `Ctrl`/`Shift`, keyboard) and copy absolute primary-rendition paths via configurable `Alt+Left-Click` / `Ctrl+Shift+C`, inspect and A/B-compare stack variants in a full-screen lightbox (cursor zoom 10%–1600%, pixel grid >400%, MMB / LMB+RMB / `Space`+LMB pan, locked-zoom stack stepping), and single- or batch-edit metadata, renditions, stack order/lineage, agent notes, and typed custom fields in a collapsible RHS inspector.
  - **PRD requirements covered:** §4.1–§4.4 (workspace shell, top bar, collapsible left sidebar with live folder filter + ancestor chains + Include Subfolders + folder context menu, taxonomy filter with AND/OR/negation/counts/quick filters, virtualized grid, toggleable card overlays, standard multi-select, configurable modifier-key clipboard copy + toast, gallery context menu wiring for copy/fullscreen/stack/reveal/trash), §4.5 (full-screen lightbox zoom, pixel grid, pan modes, `0`/`F`/`1` shortcuts, gallery & locked-zoom stack stepping), §4.6 (collapsible RHS Inspector via toolbar/`I`, single + multi-select `Mixed` batch edit, renditions + primary star, typed taxonomy chips, stack reorder/label/cover + clickable remix lineage, chronological editable agent/creator notes, custom field schema editor & dynamic typed widgets), §5.1 (common raster baseline decoding for MVP previews), §6.1 (`thumblib` / `tl gui` in-process engine launch), §9 (cold startup < 400 ms, >= 60 FPS scroll, non-destructive default with `trash` crate for explicit deletes, zero panics).
  - **Exclusions:** Multi-tier disk preview cache, modern/vector/layered format decoders (AVIF/JXL/HEIF/SVG/`.pcraft`/`.psd`/`.kra`/`.af`), built-in Resize/Crop/Convert UI & `tl op`, PhotoCraft auto-detect/download modal, live `notify` watcher & conflict confirmation modal (deferred to `P03`); daemon IPC/SSE attachment (deferred to `P04`); YouTube `Y` overlay and full keybinding customization UI (deferred to `P05`).
- **Exit gates:**
  1. **Interactive studio end-to-end verification (Owners: `P02-S02`, `P02-S03`, `P02-S05`; shell foundation `P02-S01`; independent exit review `P02-S07`):** Launching `thumblib` against a populated library renders folder tree, taxonomy counts, virtualized grid, lightbox, and RHS inspector; folder filter, AND/OR/negated taxonomy filters, multi-select (`Click`, `Ctrl`, `Shift`, arrows, `Ctrl+A`, `Esc`), stack grouping/cover/dissolve, batch metadata edits (`Mixed` state), custom field creation/editing, and agent note authoring all persist atomically to SQLite and sidecars. *Known-bad control:* Attempt an invalid custom-field value (e.g., non-numeric input into a `Number` field) or trigger a simulated write failure on a read-only sidecar; confirm UI displays a non-blocking error banner, preserves in-memory state cleanly, and never panics or corrupts SQLite.
  2. **Clipboard path copy & lightbox ergonomics (Owners: `P02-S03` clipboard, `P02-S04` lightbox; independent exit review `P02-S07`):** Configurable modifier-key click (`Alt+Left-Click` default) and `Ctrl+Shift+C` multi-select copy write exact absolute paths (with optional shell quoting) to the OS clipboard and emit a toast; lightbox verifies cursor-anchored wheel zoom (10%–1600% with pixel grid >400%), MMB / LMB+RMB / `Space`+LMB pan, and `Tab`/`[`/`]` stack stepping at locked zoom/pan coordinates. *Known-bad control:* Verify single-click without modifier does NOT overwrite the clipboard, and verify lightbox pan/zoom stays clamped within valid bounds on extreme wheel deltas or zero-sized/missing image files.
  3. **Cold startup & scroll performance (Owner: `P02-S06`; grid virtualization `P02-S03`; independent exit review `P02-S07`):** On the documented Linux test rig against a 10,000-asset indexed library, cold launch to first interactive grid frame measures **< 400 ms**, and scrolling across hundreds of rows sustains **>= 60 FPS** with viewport + lookahead texture virtualization (recording GPU/CPU, resolution, warm/cold disk state, and exact timing boundaries from process entry to interactive frame). *Known-bad control:* Disable viewport virtualization (or force synchronous full-corpus decode in a diagnostic toggle) and confirm the benchmark catches the startup/FPS violation.
  4. **Engine-first architecture & clean shutdown (Owner: `P02-S01`; independent exit review `P02-S07`):** `tl-core` compiles with zero GUI dependencies (`cargo tree -p tl-core` contains no `egui`/`eframe`/`wgpu`); closing `thumblib` triggers `craft-quit` clean shutdown and flushes dirty shadow backup cleanly.
- **Workslice mappings:**

  | Slice ID | Issue | Dependencies | Assigned Gates / Role |
  | --- | --- | --- | --- |
  | `P02-S01` | [#14 — Build tl-gui application shell, tl gui launcher, pure-data engine bridge, craft-settings preferences & craft-quit clean shutdown](https://github.com/ndx-au/ThumbLib/issues/14) | None | Exit Gate 4 (`ADR-0004`); studio shell & engine bridge foundation |
  | `P02-S02` | [#15 — Implement Left Sidebar filterable folder tree (egui_ltreeview) and typed taxonomy/quick-filter panel](https://github.com/ndx-au/ThumbLib/issues/15) | `P02-S01` ([#14](https://github.com/ndx-au/ThumbLib/issues/14)) | Exit Gate 1 (Left Sidebar folder tree, taxonomy & quick filters) |
  | `P02-S03` | [#16 — Implement virtualized Gallery Grid, bounded raster preview worker, multi-select, clipboard path copy & context menu](https://github.com/ndx-au/ThumbLib/issues/16) | `P02-S01` ([#14](https://github.com/ndx-au/ThumbLib/issues/14)), `P02-S02` ([#15](https://github.com/ndx-au/ThumbLib/issues/15)) | Exit Gate 1 (grid multi-select, stacks, trash), Exit Gate 2 (clipboard path copy + control), Exit Gate 3 (virtualization foundation), `M1` Linux clipboard/modifier qualification |
  | `P02-S04` | [#17 — Implement Full-Screen Lightbox Viewer with cursor-anchored zoom, pixel grid, multi-mode pan & locked-zoom stack stepping](https://github.com/ndx-au/ThumbLib/issues/17) | `P02-S01` ([#14](https://github.com/ndx-au/ThumbLib/issues/14)), `P02-S03` ([#16](https://github.com/ndx-au/ThumbLib/issues/16)) | Exit Gate 2 (lightbox ergonomics + clamping/missing-media control) |
  | `P02-S05` | [#18 — Implement collapsible RHS Inspector Panel with single/batch Mixed editing, renditions, stack lineage, notes & typed custom fields](https://github.com/ndx-au/ThumbLib/issues/18) | `P02-S01` ([#14](https://github.com/ndx-au/ThumbLib/issues/14)), `P02-S03` ([#16](https://github.com/ndx-au/ThumbLib/issues/16)) | Exit Gate 1 (RHS Inspector single/batch `Mixed`, renditions, lineage, notes, custom fields + invalid-input/read-only controls) |
  | `P02-S06` | [#19 — Build 10,000-asset GUI startup/scroll benchmark harness (< 400 ms startup, >= 60 FPS scroll) and Linux Wayland/X11 session qualification](https://github.com/ndx-au/ThumbLib/issues/19) | `P02-S02` ([#15](https://github.com/ndx-au/ThumbLib/issues/15)), `P02-S03` ([#16](https://github.com/ndx-au/ThumbLib/issues/16)), `P02-S04` ([#17](https://github.com/ndx-au/ThumbLib/issues/17)), `P02-S05` ([#18](https://github.com/ndx-au/ThumbLib/issues/18)) | Exit Gate 3 (10,000-asset startup/FPS benchmark + control), `M1` Linux Wayland/X11 desktop session qualification |
  | `P02-S07` | [#20 — Run P02 integrated phase-exit verification and independent gate review](https://github.com/ndx-au/ThumbLib/issues/20) | `P02-S01` ([#14](https://github.com/ndx-au/ThumbLib/issues/14)), `P02-S02` ([#15](https://github.com/ndx-au/ThumbLib/issues/15)), `P02-S03` ([#16](https://github.com/ndx-au/ThumbLib/issues/16)), `P02-S04` ([#17](https://github.com/ndx-au/ThumbLib/issues/17)), `P02-S05` ([#18](https://github.com/ndx-au/ThumbLib/issues/18)), `P02-S06` ([#19](https://github.com/ndx-au/ThumbLib/issues/19)) | Integrated `P02` Phase-Exit Gate (independent reproduction of Gates 1–4) |

---

### P03 — Preview Pipeline, Full Format Support, Built-in Image Ops, PhotoCraft & Live Watcher

- **Milestone and entry conditions:**
  - **Parent milestone:** `M1 — Desktop Studio Beta (Linux)`.
  - **Predecessor gates:** `P02` closed as completed with evidence.
  - **Fixtures & access:** Multi-format corpus covering PNG, JPEG, GIF, BMP, TIFF, TGA, ICO, WebP, AVIF, JXL, HEIF/HEIC, SVG/SVGZ, `.pcraft`, `.psd`, `.kra`, `.af`; hostile/corrupt/oversized files for every format family; oversized (> 2 MB) high-resolution PNG/JPEG inputs for the YouTube 2 MB solver; PhotoCraft binary (and mock/live GitHub release manifest for `storytold/photocraft/releases`).
- **Outcome and scope:**
  - **Outcome:** ThumbLib handles real-world creator media pipelines seamlessly: decodes common, modern web/HDR, vector, and layered source formats into a bounded content-addressed two-tier WebP preview cache (512 px grid + 1280 px quick-view/agent) with LRU eviction; provides built-in non-destructive Resize, Crop (with aspect presets & rule-of-thirds), and Format Conversion (including a "Fit under 2 MB" YouTube solver) across GUI and `tl op`; auto-detects or downloads PhotoCraft (with SHA-256 verification) or delegates to any custom editor; and watches registered roots live via `notify` (~250 ms debounce) with a field-level conflict review modal when configured.
  - **PRD requirements covered:** §3.3–§3.5 (two-tier `<blake3>_<tier>.webp` preview cache + 2 GB default LRU quota, 30-minute dirty shadow backup scheduler, live `notify` watcher with ~250 ms debounce, `Confirm before overwriting SQLite` conflict banner/modal with field-level diffs, UI `Rebuild Database from Sidecars`, GUI drag-drop/dialog folder import with progress bar), §5.1–§5.4 (all format tiers via `image`/`resvg`/`craft-doc`/`craft-kra`/`craft-affinity`/`psd`/feature-gated modern codecs, `num_cpus - 1` background worker pool, Resize/Crop/Convert + YouTube 2 MB solver + Sibling Rendition / New Stack Variant / Overwrite-with-trash modes, PhotoCraft auto-detection, SHA-256 verified release download prompt, custom editor Preferences with CLI arg templates, live save-back refresh), §6.2 (`tl op resize|crop|convert`), §9 (bounded panic-free decoding, no unsolicited outbound network calls).
  - **Exclusions:** `tl daemon` REST/SSE API, `tl mcp` server, GUI IPC attachment (deferred to `P04`); macOS/Windows native installer packaging and YouTube `Y` overlay (deferred to `P05`).
- **Exit gates:**
  1. **Multi-format decode & bounded cache verification:** All 4 format tiers (Common Raster, feature-enabled Modern Web/HDR, Vector SVG/SVGZ, Layered `.pcraft`/`.psd`/`.kra`/`.af`) decode into valid 512 px and 1280 px `<blake3>_<tier>.webp` cached previews on the bounded worker pool (`num_cpus - 1`) without dropping GUI responsiveness below 60 FPS; LRU eviction enforces a low configured quota (e.g., 5 MB test quota) accurately. *Known-bad control:* Feed truncated, polyglot, decompression-bomb, and >max-dimension files across raster, SVG, and layered formats; confirm bounded decoders fail with structured errors, emit error placeholder tiles, and never panic or exceed memory caps.
  2. **Built-in image ops & YouTube 2 MB solver (GUI + `tl op`):** Resize (presets + custom), Crop (aspect ratios + rule-of-thirds), and Convert (PNG/JPEG/WebP/AVIF/JXL, strip metadata, `--max-kb 2000`) execute via both GUI and `tl op`, correctly supporting Sibling Rendition attachment, New Stack Variant creation with `parent_asset_id` lineage, and Overwrite-with-trash safeguard; a > 5 MB 4K source reliably exports <= 2,000 KB under the YouTube solver. *Known-bad control:* Request an impossible target (e.g., `--max-kb 1` on a complex 4K image or invalid crop bounds outside canvas) and confirm clean failure with zero partial/corrupt files left on disk.
  3. **Live `notify` watcher & conflict confirmation UX:** External file creation, rename, edit, and sidecar updates across watched roots propagate to SQLite and the live GUI grid within 1 s (debounced ~250 ms); under `Confirm before overwriting SQLite`, an external sidecar edit triggers the non-blocking conflict banner/modal with accurate field-level `DB Value` vs `Sidecar Value` diffs and timestamps before applying or rejecting. *Known-bad control:* Confirm that rejecting a sidecar conflict leaves SQLite intact and does not enter an infinite watcher rewrite loop (write-suppression / echo guard verified).
  4. **PhotoCraft detection, download security & save-back loop:** Auto-detection resolves configured path → `PATH` → OS install paths; missing-editor dialog verifies SHA-256 checksums before accepting a downloaded PhotoCraft release and supports custom editor selection with CLI argument templates; saving an edited file externally refreshes BLAKE3 hash, preview, and grid tile automatically. *Known-bad control:* Serve a PhotoCraft download fixture with a tampered SHA-256 checksum and confirm download aborts, deletes temp bytes, and refuses execution/registration.
- **Workslice mappings:**
  - *Roadmap level only.* Compose at `P03` entry after `P02` exit gates pass.

---

### P04 — Local Daemon, Loopback REST/SSE API, MCP Server & Companion Agent Skill (`tl-daemon`, `tl-mcp`)

- **Milestone and entry conditions:**
  - **Parent milestone:** `M2 — Agent-Ready Daemon & MCP Release`.
  - **Predecessor gates:** `M1` (`P02`, `P03`) closed as completed with evidence.
  - **Fixtures & access:** Reference library fixture (multi-root, multiple folders, states, collections, tags, custom fields, stacks, notes, cached previews); `rmcp` crate compatibility verified; at least one external MCP client harness available for smoke testing.
- **Outcome and scope:**
  - **Outcome:** ThumbLib becomes a first-class, token-efficient backend for AI agents and concurrent desktop/CLI sessions. `tl daemon` owns the SQLite write lock, `notify` watcher, preview worker, rolling shadow backup schedule, loopback REST + SSE API (`127.0.0.1:47821` + Unix socket / Named Pipe, `0600` bearer token), and optional Streamable HTTP MCP transport. `tl mcp` exposes 8 token-optimized tools via `rmcp` (`stdio` and Streamable HTTP, Craft gateway discovery compatible). `thumblib` GUI and `tl` CLI seamlessly attach to a running daemon (or operate standalone when no daemon is active). A reference companion Agent Skill (`SKILL.md`) demonstrates end-to-end agent usage.
  - **PRD requirements covered:** §6.1 (`tl daemon`, `tl mcp`, `thumblib` IPC client attachment, Craft gateway discovery conventions), §6.2 (`tl daemon start|stop|status`, `tl mcp [--transport stdio|http]`), §6.3 (all 8 MCP tools: `library_overview`, `search_assets`, `get_asset_bundle`, `get_visual_preview`, `mutate_metadata`, `manage_stack`, `register_generated_asset`, `transform_image`), §6.4 (loopback-only bind, Unix socket / Named Pipe, `0600` `daemon.token`, all 12 `/v1/*` endpoints including `/v1/events` SSE), §9 (security boundary: loopback/IPC only, zero telemetry), §10 Phase 4 (companion Agent Skill `SKILL.md`).
  - **Exclusions:** Cross-platform macOS/Windows installer builds, YouTube `Y` lightbox overlay, keybinding customization UI, and cross-OS fuzz/packaging matrix (deferred to `P05`).
- **Exit gates:**
  1. **Daemon security & lifecycle:** `tl daemon start|status|stop` manages PID/lock lifecycle cleanly, binds strictly to `127.0.0.1:<port>` and/or local IPC socket, generates `daemon.token` with `0600` permissions, and authenticates all `/v1/*` endpoints. *Known-bad control:* Attempt requests with missing token, wrong token, or configuration attempting a non-loopback bind (`0.0.0.0`); confirm `401 Unauthorized` and hard startup rejection of non-loopback bind addresses.
  2. **REST + SSE API & GUI live sync:** All 12 `/v1/*` endpoints pass integration tests; `thumblib` GUI connected to a running `tl daemon` receives real-time `/v1/events` SSE notifications (`asset_added`, `metadata_updated`, `conflict_detected`) and updates views within 500 ms under concurrent CLI, HTTP, MCP, and watcher writes with zero `SQLITE_BUSY` errors. *Known-bad control:* Kill and restart the daemon while GUI is open; confirm GUI surfaces disconnected status cleanly and reconnects/resyncs without crashing or losing state.
  3. **MCP toolset & token budget:** All 8 `rmcp` tools pass over both `stdio` and Streamable HTTP (proxying to `tl daemon` when running and falling back cleanly to SQLite WAL mode when stopped); `library_overview` response measures **< 500 tokens** on the documented reference library fixture (recording tokenizer, fixture size, and exact payload); `get_visual_preview` serves cached downscaled previews instead of raw full-resolution images; `register_generated_asset` registers a new image and writes its sidecar immediately without waiting for watcher debounce. *Known-bad control:* Invoke `register_generated_asset` for a file outside any registered Library Root or with path traversal; confirm rejection with structured MCP error and zero DB/sidecar writes.
  4. **Companion Agent Skill & external MCP harness smoke test:** The shipped companion `SKILL.md` is executed end-to-end from an external MCP client harness against a test library (overview → search → preview → register generated variant → stack with lineage → tag → transform YouTube WebP <= 2 MB) with verified artifacts on the owning issue.
- **Workslice mappings:**
  - *Roadmap level only.* Compose at `P04` entry after `M1` (`P03`) exit gates pass.

---

### P05 — Cross-Platform Qualification, Polish & Release Packaging

- **Milestone and entry conditions:**
  - **Parent milestone:** `M3 — Cross-Platform v1.0 GA Release`.
  - **Predecessor gates:** `M2` (`P04`) closed as completed with evidence.
  - **Fixtures & access:** GitHub-hosted CI runners or qualification environments for Linux (`ubuntu-latest`), macOS (`macos-latest`, arm64 + x86_64), and Windows (`windows-latest`, x86_64); cross-OS portable archive fixture; fuzz/property test harnesses for sync/conflict/recovery/parsers.
- **Outcome and scope:**
  - **Outcome:** ThumbLib ships as a polished, cross-platform v1.0 release across Linux, macOS, and Windows: adds the YouTube safe-zone & downscale simulator overlay (`Y`) in the lightbox, completes the Preferences keyboard shortcut customization UI (`craft-keymap` conflict detection & overrides), hardens sync/conflict/recovery/parsers with automated property/fuzz tests across a 3-OS CI matrix, verifies cross-OS sidecar portability, builds native packages, and finalizes user/contributor documentation.
  - **PRD requirements covered:** §3.2 (cross-OS zip-and-drop sidecar portability), §4.1 & §4.4–§4.5 (`craft-keymap` customization UI + conflict detection, lightbox `Y` YouTube safe-zone timestamp badge + sidebar/mobile downscale simulator), §8 (Linux `.tar.gz`/AppImage/`.deb`, macOS Universal `.dmg`/`.app` + `Cmd` keymaps + `craft-quit`, Windows `.msi`/portable `.zip` + Named Pipe + separator normalization), §9 (full NFR re-verification: startup/query/FPS, panic-free fuzzing, security audit), §10 Phase 5 (3-OS CI matrix, conflict/recovery fuzz tests, `clippy -D warnings`, binary packaging, final docs).
  - **Exclusions:** Cloud sync, embedded AI image generation inside the GUI, proprietary blob vaults (explicitly out of scope per PRD §1). Arch AUR and Flatpak submissions remain post-1.0 / optional packaging follow-ups unless explicitly promoted at `P05` entry.
- **Exit gates:**
  1. **YouTube preview overlay & keybinding customization UI:** Pressing `Y` in the full-screen lightbox renders the accurate bottom-right YouTube timestamp safe-zone mask and sidebar/mobile downscale preview; Preferences → Keybindings edits chords, persists overrides via `craft-keymap`/`craft-settings`, and blocks/flags conflicting chords. *Known-bad control:* Assign an already-bound chord to a second action and confirm conflict detection surfaces immediately rather than silently breaking existing bindings.
  2. **Conflict, recovery & parser fuzz/property suite:** Automated property/fuzz suites covering bidirectional sync conflicts, concurrent watcher + daemon mutations, truncated/corrupt SQLite recovery, and hostile JSON/XMP/image inputs pass across Linux, macOS, and Windows CI with zero panics and `clippy -D warnings` clean. *Known-bad control:* Seed a deliberate invariant violation (e.g., bypassing atomic rename or dropping `updated_at` tie-breaker) in a test harness and verify the property suite fails deterministically.
  3. **Cross-OS portability round-trip:** A zipped library folder containing multi-format renditions, `<stem>.tl.json`, and `<stack_slug>.tlstack.json` created on Linux imports cleanly on macOS and Windows (and back) with zero path rewriting, forward-slash sidecars preserved, and native OS separators copied to clipboard on each platform. *Known-bad control:* Inject a Windows backslash path (`sub\img.png`) or drive-letter absolute path into a sidecar and verify strict portability validation flags/rejects it.
  4. **Native packaging & clean-machine smoke tests:** Release builds produce verified Linux (`.tar.gz`, AppImage, `.deb`), macOS Universal (`.dmg`/`.app` arm64 + x86_64), and Windows (`.msi`, portable `.zip`) artifacts; each package installs/launches cleanly (`thumblib`, `tl --version`, `tl daemon`, `tl mcp`) and passes final documentation review.
- **Workslice mappings:**
  - *Roadmap level only.* Compose at `P05` entry after `M2` (`P04`) exit gates pass.
