# Phase Fix Ledger — P02

- **Phase:** `P02` — Desktop GUI MVP (`tl-gui`)
- **Pass:** 1
- **Reviewed UTC:** 2026-11-30T08:46:44Z
- **Reviewed revision:** `ed603c939c9aca2db80287a260b08f55d4753e5d` (`main`)
- **Verdict:** `NEEDS_FIXES`
- **Summary:** 1 open (0 actionable code/test/evidence defects · 1 external interactive qualification blocker) · 0 verified fixed · 0 regressed

## Slice audit

| Slice | Issue | GitHub state | Tested rev | Status | Notes |
| --- | --- | --- | --- | --- | --- |
| `P02-S01` | `#14` | CLOSED (`completed`) | `e9fb3e4` / `ed603c9` | PASS | Shell, `tl gui` launcher, pure-data `EngineBridge`, `craft-settings`/`craft-atomic`, `craft-quit` shadow flush + unwritable `shadows/` control, `ADR-0004`, zero GUI deps in `tl-core` independently reproduced. |
| `P02-S02` | `#15` | CLOSED (`completed`) | `c19e835` / `ed603c9` | PASS | `egui_ltreeview` 1:1 folder tree, ancestor-preserving live filter, Include Subfolders, folder context menu + non-destructive root removal, taxonomy AND/OR/NOT counts, all 4 quick filters, and no-match control reproduced. |
| `P02-S03` | `#16` | CLOSED (`completed`) | `21400c5` / `ed603c9` | PASS | Row-virtualized grid + lookahead prefetch, bounded Common Raster decoder (64 MiB / 16,384 px / 128 MiB + header-bomb control), `max(1, num_cpus - 1)` worker pool, multi-select, modifier-key clipboard copy + plain-click non-overwrite control, context menu stack actions & explicit `trash` crate routing reproduced. |
| `P02-S04` | `#17` | CLOSED (`completed`) | `2d20479` / `ed603c9` | PASS | Full-screen lightbox entry/exit, cursor-anchored 10%–1600% zoom, pixel grid >400%, MMB / LMB+RMB / `Space`+LMB pan, `0`/`F`/`1` shortcuts, gallery stepping, locked-zoom `Tab`/`[`/`]` stack stepping, and extreme-delta/missing-media control reproduced. |
| `P02-S05` | `#18` | CLOSED (`completed`) | `06dd9cd` / `ed603c9` | PASS | Collapsible RHS Inspector, single & multi-select `Mixed` aggregation/batch apply, primary rendition star, taxonomy chips, stack reorder/label/cover + clickable remix lineage, editable chronological notes, all 7 custom field schema types, and invalid-number + `0555` read-only `SAVEPOINT` rollback controls reproduced. |
| `P02-S06` | `#19` | OPEN | `d030665` / `ed603c9` | BLOCKED (External) | Automated 10,000-asset cold startup (`222.64 ms < 400 ms`), scroll (`1377.52 FPS >= 60 FPS`), and `--disable-virtualization` control (`684.60 ms / 2.10 FPS`, exit `2`) independently reproduced and PASS. Held open solely for external interactive Linux Wayland/X11 desktop session qualification (`F01`). |
| `P02-S07` | `#20` | OPEN | `ed603c9` | BLOCKED (External) | Integrated `P02` phase-exit gate cannot close until `P02-S06` (`#19`) completes `F01` and closes as `completed`. |

## Open findings

### Actionable code / test / evidence defects (0)

None. Clean-room `cargo +1.95.0 fmt --all -- --check`, `cargo +1.95.0 clippy --locked --workspace --all-targets -- -D warnings`, `cargo +1.95.0 test --locked --workspace` (40/40 tests), `cargo +1.95.0 tree -p tl-core` (0 GUI crates), static audit (0 non-test `unwrap`/`expect`/`panic`/`todo`/`unsafe`), GitHub Actions `Rust CI` (`ubuntu-latest`, run [#46383991892](https://github.com/ndx-au/ThumbLib/actions/runs/46383991892) `success`), `ADR-0004`, and all 4 automated exit gates + known-bad controls passed at `ed603c939c9aca2db80287a260b08f55d4753e5d`.

### External qualification blockers (1)

- [ ] **F01** (`Blocker` — External Qualification Only) — **Slice:** `P02-S06` (`#19`) · **Ref:** `ROADMAP.md` `M1` Linux desktop session matrix (Wayland & X11)
  - **First seen:** Pass 1 (`ed603c939c9aca2db80287a260b08f55d4753e5d`) · **Last checked:** Pass 1 (`ed603c939c9aca2db80287a260b08f55d4753e5d`)
  - **Defect:** `P02-S06` (`#19`) has an unverified external interactive desktop qualification checklist required by `ROADMAP.md` (`M1` External qualification: Linux desktop session matrix on Wayland & X11). This check cannot be fabricated in headless/autonomous CI mode and keeps `#19` and `P02-S07` (`#20`) open.
  - **Reproduce:** On an interactive Linux desktop session (Wayland `WAYLAND_DISPLAY=wayland-0` and X11 `DISPLAY=:0`), run:
    ```bash
    cargo +1.95.0 run --release --bin thumblib -- --config-dir /var/tmp/tl-session-check
    ```
    and verify live `wgpu` rendering, `arboard` clipboard persistence after `Alt+Left-Click` and `Ctrl+Shift+C` (including across window focus changes), `craft-dialogs`/`craft-platform` native folder picker (`+ Root`), and configurable modifier-key path copy (`Alt+Left-Click` vs `Ctrl+Shift+Click`) without GNOME/WM capture conflict.
  - **Expected vs observed:** Expected: observed interactive Wayland & X11 session evidence recorded on `#19` with `#19` closed as `completed`. Observed: `#19` is intentionally `OPEN` with all 4 interactive checklist items unchecked (autonomous benchmark & control passed).
  - **Required to close:** Execute the interactive Linux Wayland/X11 session checklist on a live desktop session, record observed results (GPU adapter, compositor/session, clipboard persistence, portal dialog, modifier-key behavior) on `#19`, close `#19` as `completed`, and re-run `ndx-verify-phase P02` (Pass 2) to clear `P02-S07` (`#20`) and delete `phase-fix-P02.md`.

## Verified fixed (awaiting full phase clearance)

None yet.

## Exit gate & known-bad control log (Pass 1)

| Gate | Passing check | Known-bad control | Expected vs observed failure | Result |
| --- | --- | --- | --- | --- |
| **Gate 1** — Interactive studio E2E | `cargo +1.95.0 test --locked --workspace` (`sidebar_filters`, `gallery_grid`, `inspector`): folder tree, taxonomy AND/OR/NOT, quick filters, multi-select, stacks, `Mixed` batch edit, renditions, lineage, notes, all 7 custom fields PASS. | 1) Invalid `"not-a-number"` into `Number` field; 2) `0555` read-only sidecar directory mutation; 3) non-matching folder filter `"does-not-exist-anywhere"`. | Expected: non-blocking error banner, clean `SAVEPOINT` rollback, zero panics, DB passes `verify_database`. Observed: all 3 controls behaved as expected. | **PASS** (headless automated) |
| **Gate 2** — Clipboard path copy & lightbox ergonomics | `gallery_grid` + `lightbox`: `Alt+Left-Click`, `Ctrl+Shift+Click`, `Ctrl+Shift+C` with shell quoting & toast; cursor-anchored 10%–1600% zoom, pixel grid >400%, MMB / LMB+RMB / `Space`+LMB pan, `0`/`F`/`1`, locked-zoom `Tab`/`[`/`]` stack stepping PASS. | 1) Plain single-click without modifier leaves `MemoryClipboard` sentinel untouched (`write_count == 0`); 2) Extreme wheel deltas (`±1e9`, `NaN`), `±inf` pan, `0x0` rects, and missing image file stay clamped `[0.10, 16.0]` with placeholder. | Expected: clipboard untouched on plain click; finite/clamped camera and non-panicking placeholder on hostile/missing inputs. Observed: exact match. | **PASS** (headless; live Wayland/X11 clipboard & WM check tracked in `F01`) |
| **Gate 3** — 10,000-asset cold startup & scroll FPS | `cargo +1.95.0 run --locked --release --bin tl-gui-bench -- --assets 10000 --work-dir /var/tmp/tl-p02-review-bench`: cold startup **`222.64 ms`** (`< 400 ms`), median **`0.75 ms`**, p95 **`0.86 ms`**, effective **`1377.52 FPS`** (`>= 60 FPS`), exit `0`. | `tl-gui-bench --assets 10000 --disable-virtualization --work-dir /var/tmp/tl-p02-review-bench-bad`: synchronous full-corpus decode without row virtualization. | Expected: benchmark catches startup/FPS budget violation and exits non-zero (`2`). Observed: **`684.60 ms`** startup (`> 400 ms`), **`472.80 ms`** median frame (**`2.10 FPS`** `< 60 FPS`), exit code `2`. | **PASS** (headless benchmark; live Wayland/X11 `wgpu` check tracked in `F01`) |
| **Gate 4** — Engine-first architecture & clean shutdown | `cargo +1.95.0 tree -p tl-core` has 0 GUI/windowing/image/clipboard/trash crates; isolated `thumblib --print-paths` & `tl gui -- --print-paths` pass; `craft-quit` flushes `PRAGMA quick_check`-validated shadow on dirty exit and skips when clean; `ADR-0004` matches shipped code; `Rust CI` (`#46383991892`) `success`. | `shadows/` set to `0555` during dirty `craft-quit` shutdown. | Expected: structured error + non-blocking banner, zero panics, intact `thumblib.sqlite`. Observed: exact match. | **PASS** |
