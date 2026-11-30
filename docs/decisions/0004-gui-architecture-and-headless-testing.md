# ADR-0004: Desktop GUI Architecture (`tl-gui`) and Headless UI Testing

- **Status:** Accepted
- **Date:** 2026-11-30
- **Slice:** `P02-S01` ([#14](https://github.com/ndx-au/ThumbLib/issues/14))
- **Related:** `ADR-0001` (Workspace & `craft-libs` Pinning), `ADR-0003` (SQLite Storage & Shadow Recovery)

## Context

ThumbLib's desktop application (`thumblib`, crate `tl-gui`) must render a responsive `egui` 0.37 / `eframe` (`wgpu`) studio on Linux (and later macOS/Windows) while keeping `tl-core` strictly headless for `tl` CLI, `tl daemon`, and `tl mcp`. Furthermore, CI runners (`ubuntu-latest`) have no physical GPU display server, yet every `P02` UI workflow (shell layout, folder tree filtering, taxonomy queries, virtualized grid selection, clipboard path copy, lightbox camera math, RHS inspector single/batch editing, and `craft-quit` clean shutdown) must be deterministically verified in automated tests.

## Decision

1. **Strict Engine-First Crate Boundary:**
   - `tl-core` never depends on `egui`, `eframe`, `wgpu`, `egui_ltreeview`, `craft-ui`, `craft-keymap`, `craft-platform`, `craft-dialogs`, or `craft-quit`.
   - Pure-data UI preferences (`UiPreferences`, `SortOrder`, `CopyPathModifier`, `ThemePreference`) live in `tl-core::config` and serialize atomically to `config.json` via `craft-settings` + `craft-atomic`.
2. **Library + Thin Binary Split in `tl-gui`:**
   - `crates/tl-gui/src/lib.rs` exports the entire studio state machine, command reducer, engine bridge, platform adapters, and `egui` views; `crates/tl-gui/src/main.rs` is a minimal entry point delegating to `tl_gui::run_cli()`.
   - `tl-cli` exposes `tl gui [--config-dir <dir>] [--open <path>]` which launches the sibling `thumblib` binary while preserving isolated `--config-dir` / `THUMBLIB_CONFIG_DIR` semantics.
3. **Pure-Data Command Architecture (`StudioState` / `StudioCommand` / `EngineBridge`):**
   - `EngineBridge` owns `AppPaths`, `AppConfig`, `LibraryDb`, and a `dirty` mutation flag.
   - `StudioState` owns view state, selection, filter predicates, toast queue, non-blocking error banner, `craft-keymap` registry (`StudioKeymap`), and `craft-quit` `CloseGuard`.
   - UI panels emit `StudioCommand` values rather than mutating SQLite or disk sidecars inline during layout, enabling deterministic unit tests and clean error handling without panics.
4. **Reused `storytold/craft-libs` Primitives:**
   - `craft-settings` + `craft-atomic` for atomic preference persistence.
   - `craft-keymap` for cross-platform chord lookup (`I`, `Ctrl+A`, `Esc`, `Space`/`Enter`, `0`/`F`/`1`, `Tab`/`[`/`]`, `Ctrl+Shift+C`).
   - `craft-platform` (`appearance` + `open::reveal`) and `craft-dialogs` (with deterministic test overrides) for OS theme tracking, native folder selection, and OS file manager reveal.
   - `craft-quit` (`intercept_close`, `CloseGuard`, `quit`) for clean shutdown that flushes a `PRAGMA quick_check`-validated rolling shadow backup (`shadows/thumblib.shadow.01.sqlite`) when dirty and skips redundant rotation when clean.
5. **Headless `egui::Context::run_ui` Testing:**
   - UI integration tests drive `StudioShell::show` through `egui::Context::run_ui` with synthetic `RawInput` (screen rect, keyboard/pointer events) against isolated `tempfile` `--config-dir` directories, clearing `textures_delta` so tests run cleanly on headless CI without a GPU context.

## Consequences

- `cargo tree -p tl-core` remains 100% free of GUI/windowing crates, keeping `tl` CLI and future `tl-daemon`/`tl-mcp` builds lean.
- All `P02-S02`..`P02-S06` features plug cleanly into `StudioState`, `StudioCommand`, and `StudioShell` slots with full headless test coverage in CI.
- Live Wayland/X11 `wgpu` rendering, `arboard` clipboard persistence, and native portal dialogs remain explicitly qualified in `P02-S06` (`M1` Linux desktop session matrix).
