# Phase Fix Ledger — P00

- **Phase:** `P00` — Workspace Bootstrap, Ecosystem Pinning & Domain Contracts
- **Pass:** 1
- **Reviewed UTC:** 2026-11-30T04:21:00Z
- **Reviewed revision:** `286f116db44e4c8ca32fc3aaf127758f2fa32e45` (`main`)
- **Verdict:** `NEEDS_FIXES`
- **Summary:** 4 open · 0 verified fixed · 0 regressed

## Slice audit

| Slice | Issue | GitHub state | Tested rev | Status | Notes |
| --- | --- | --- | --- | --- | --- |
| `P00-S01` | `#1` | OPEN (reopened) | `6ff169b65e85` (audited at `286f116db44e`) | FAIL | Workspace, lints, `craft-libs`/`egui`/`winit` pins, `tl-core` zero-GUI boundary, and `egui_ltreeview` smoke test pass; reopened for `F04` (`ADR-0001` omits `craft-docpath`). |
| `P00-S02` | `#2` | OPEN (reopened) | `b62dcef98ed2` (audited at `286f116db44e`) | FAIL | Path precedence, `$HOME` isolation, atomic first-create/save, broken-pipe handling, and all error/symlink/budget controls pass; reopened for `F01` (default cache quota is 1 GiB vs PRD §5.2 2 GB). |
| `P00-S03` | `#3` | OPEN (reopened) | `b62dcef98ed2` (audited at `286f116db44e`) | FAIL | Golden round-trips, PRD §3.1 match, primary priority, atomic writes, hostile paths, ULID/RFC 3339 bounds, and 2 MiB / 32-level budgets pass; reopened for `F02` and `F03`. |
| `P00-S04` | `#4` | CLOSED (`completed`) | `751bdb56a61f` (HEAD CI green at `286f116db44e`) | PASS | Public-repo `ubuntu-latest` workflow, runner probe (`46348174676`), remote lint control (`46348189362`), and HEAD push CI (`46351278278`) all verified. |
| `P00-S05` | `#5` | OPEN (reopened) | `b62dcef98ed2` (audited at `286f116db44e`) | FAIL | Reopened pending resolution of `F01`–`F04` and clean Pass 2 re-verification. |

## Open findings

- [ ] **F01** (`Minor`) — **Slice:** `P00-S02` (`#2`) · **Ref:** `crates/tl-core/src/config.rs:157`
  - **First seen:** Pass 1 (`286f116db44e4c8ca32fc3aaf127758f2fa32e45`) · **Last checked:** Pass 1 (`286f116db44e4c8ca32fc3aaf127758f2fa32e45`)
  - **Defect:** `CacheSettings::default()` sets `quota_bytes` to `1 << 30` (1 GiB / `1,073,741,824` bytes), contradicting `PRD.md` §5.2 (`default: 2 GB`) and `ROADMAP.md` (`P03`: `2 GB default LRU quota`). Because `AppConfig::load_or_create` writes `AppConfig::default()` to `config.json` on first run, every newly initialized configuration persists half the specified default cache quota.
  - **Reproduce:** Run `tl --config-dir <scratch> config paths --json` and inspect `<scratch>/config.json`, or inspect `tl_core::config::AppConfig::default().cache.quota_bytes`.
  - **Expected vs observed:** Expected 2 GB default (`2 << 30` = `2,147,483,648` bytes or `2_000_000_000` bytes aligned with PRD §5.2); observed `1073741824` (`1 << 30`, 1 GiB).
  - **Required to close:** Update `CacheSettings::default().quota_bytes` in `crates/tl-core/src/config.rs` to the PRD §5.2 2 GB default, add a unit test assertion verifying the default quota, and re-verify `cargo fmt`, `cargo clippy`, and `cargo test`.

- [ ] **F02** (`Minor`) — **Slice:** `P00-S03` (`#3`) · **Ref:** `crates/tl-core/src/sidecar.rs:64-68,81-86,248-259`
  - **First seen:** Pass 1 (`286f116db44e4c8ca32fc3aaf127758f2fa32e45`) · **Last checked:** Pass 1 (`286f116db44e4c8ca32fc3aaf127758f2fa32e45`)
  - **Defect:** Two structured-error classification defects in `Sidecar::decode`:
    1. `decode_payload` (`crates/tl-core/src/sidecar.rs:251`) maps any deserialization error whose final path segment is map key `"filename"` to `SidecarError::InvalidRelativePath` (`"invalid rendition path at ..."`), so an invalid value in a user custom field named `"filename"` (e.g., `"custom_fields": {"filename": [1, 2, 3]}` or `"custom_fields_override": {"filename": null}`) is misclassified as a rendition path error instead of `SidecarError::Json`.
    2. `Header` (`crates/tl-core/src/sidecar.rs:64-68`) requires `"kind": String` before checking `schema_version`, so an unknown-version payload omitting or renaming `"kind"` (e.g., `{"schema_version": 99}`) fails with `SidecarError::Json("missing field \`kind\`")` instead of `SidecarError::UnsupportedSchemaVersion(99)`.
  - **Reproduce:**
    1. Set `custom_fields["filename"] = [1, 2, 3]` in `crates/tl-core/tests/fixtures/ep42_hero.tl.json` and call `Sidecar::decode(...)`.
    2. Call `Sidecar::decode(br#"{"schema_version": 99}"#)`.
  - **Expected vs observed:**
    1. Expected `Err(SidecarError::Json(_))`; observed `Err(InvalidRelativePath { location: "custom_fields.filename", source: Error("data did not match any variant of untagged enum CustomFieldValue", line: 1, column: 253) })`.
    2. Expected `Err(SidecarError::UnsupportedSchemaVersion(99))`; observed `Err(Json(Error("missing field \`kind\`", line: 1, column: 22)))`.
  - **Required to close:** Restrict `InvalidRelativePath` mapping in `decode_payload` strictly to rendition paths (`renditions[i].filename` / `members[i].renditions[j].filename`), check `schema_version` before requiring `"kind"`, and add regression tests for both cases in `crates/tl-core/tests/sidecar_v1.rs`.

- [ ] **F03** (`Minor`) — **Slice:** `P00-S03` (`#3`) · **Ref:** `crates/tl-core/src/domain/rendition.rs:31-84`
  - **First seen:** Pass 1 (`286f116db44e4c8ca32fc3aaf127758f2fa32e45`) · **Last checked:** Pass 1 (`286f116db44e4c8ca32fc3aaf127758f2fa32e45`)
  - **Defect:** `RenditionFormat` and `RenditionFormat::from_extension` implement 15 of the 17 formats defined in `PRD.md` §5.1 (including `Gif`, `Bmp`, `Tiff`, `Heif`, `Svg`, `Svgz`, `Pcraft`, `Psd`, `Kra`, `Af`) but omit `Tga` (`.tga`) and `Ico` (`.ico`) from the Common Raster tier, leaving the locked v1 sidecar format enum unable to represent `.tga` or `.ico` renditions for `P01`/`P02` import.
  - **Reproduce:** Compare `crates/tl-core/src/domain/rendition.rs:33-83` with `PRD.md` §5.1 line 365 (`Common Raster: PNG, JPEG, GIF, BMP, TIFF, TGA, ICO`), or call `RenditionFormat::from_extension("tga")` and `RenditionFormat::from_extension("ico")`.
  - **Expected vs observed:** Expected `Some(RenditionFormat::Tga)` and `Some(RenditionFormat::Ico)` at priority tier 5 (matching `Gif | Bmp | Tiff`, ahead of layered sources); observed `None` (variants absent).
  - **Required to close:** Add `Tga` and `Ico` variants to `RenditionFormat`, map `"tga"` and `"ico"` in `from_extension` and `primary_priority` (tier 5), and add test coverage.

- [ ] **F04** (`Minor`) — **Slice:** `P00-S01` (`#1`) & `P00-S05` (`#5`) · **Ref:** `docs/decisions/0001-workspace-and-craft-libs-pinning.md:11-13,28-35` (Exit Gate 4)
  - **First seen:** Pass 1 (`286f116db44e4c8ca32fc3aaf127758f2fa32e45`) · **Last checked:** Pass 1 (`286f116db44e4c8ca32fc3aaf127758f2fa32e45`)
  - **Defect:** `docs/decisions/0001-workspace-and-craft-libs-pinning.md` omits `craft-docpath`, even though `Cargo.toml:15` pins `craft-docpath` from `storytold/craft-libs@f9371995bc58` and `crates/tl-core/Cargo.toml:14` depends on it (introduced in `4ea48719`). ADR-0001 states `tl-core` uses only `craft-settings` and `craft-atomic` and lists only six pinned `craft-libs` crates, creating undocumented drift under Exit Gate 4.
  - **Reproduce:** Compare `[workspace.dependencies]` (`Cargo.toml:14-20`) and `crates/tl-core/Cargo.toml:13-15` against `docs/decisions/0001-workspace-and-craft-libs-pinning.md:11-13,28-35`.
  - **Expected vs observed:** Expected all pinned `storytold/craft-libs` workspace dependencies and `tl-core` Craft crates to be documented accurately in ADR-0001 with zero drift; observed `craft-docpath` is missing from both ADR-0001 and ADR-0002.
  - **Required to close:** Update `docs/decisions/0001-workspace-and-craft-libs-pinning.md` to document `craft-docpath` and its portable filename validation role in `tl-core`, matching `Cargo.toml` and `Cargo.lock`.

## Verified fixed (awaiting full phase clearance)

_None yet (Pass 1)._

## Executor fix pass (awaiting independent Pass 2)

- Implemented F01–F04 at `061155ada9dd9729e8bb38ffda9dbb6d431850b1` on `main`.
- F01: the default cache quota is now decimal 2 GB (`2_000_000_000` bytes); the isolated config save/reload test checks the persisted default.
- F02: rendition path classification now matches only `renditions[i].filename` or `members[i].renditions[j].filename`; the sidecar suite checks invalid root and member custom fields named `filename` return `Json`. A Pass 2 challenge at `4da99e8` found that a future schema with a non-string `kind` still failed before version precedence. The follow-up now parses `schema_version` first; tests assert missing and object-valued `kind` at version 99 return `UnsupportedSchemaVersion(99)`, while an object-valued kind at supported version 1 returns `Json`.
- F03: `Tga` and `Ico` are recognized, serialized using the lower-case names, and ranked with common raster formats before layered sources; regression coverage checks both extensions and selection.
- F04: ADR-0001 now documents `craft-docpath` and its portable filename and relative-path validation role.
- Local evidence at the implementation revision: Rust 1.95 `fmt --check`, locked workspace Clippy with `-D warnings`, locked workspace tests (20 passed), and locked workspace build all passed using `/var/tmp/thumblib-p00-fix-target` and isolated HOME/XDG/ThumbLib config paths. The focused `tl-core` sidecar suite passed 10/10.
- Hosted Rust CI run `46354066643` passed for this revision. Issues `#1` and `#2` are closed with evidence; #3 was later reopened for the additional F02 precedence variant, and #5 remains open pending independent Pass 2.

### Follow-up after the Pass 2 challenge

- The reviewer independently confirmed the future-version/non-string-kind F02 variant at `4da99e881e9b55f9d37f66e1925e919f08492cc8`: `{"schema_version":99,"kind":{"name":"asset"}}` returned `Json` instead of `UnsupportedSchemaVersion(99)`. See the reproduction on [#3](https://github.com/ndx-au/ThumbLib/issues/3#issuecomment-7269040532).
- The two-stage header parser and regression assertions were published in `e28c1a26f26c3bc52f1d8f0ce2ec02e18d9d900b`. Local Rust 1.95 formatting, workspace Clippy, all 20 workspace tests, workspace build, and hosted CI run `46355372059` passed at this revision. Issue #3 was reclosed with evidence; fresh independent Pass 2 is required before P00 closure.

## Exit gate & known-bad control log (Pass 1)

| Gate | Passing check | Known-bad control | Expected vs observed failure | Result |
| --- | --- | --- | --- | --- |
| Gate 1 — Workspace, lints & CI | `cargo +1.95.0 fmt --all -- --check`, `clippy --locked --workspace --all-targets -- -D warnings`, `test --locked --workspace` (19/19), `build --locked --workspace`, `tl-core` zero-GUI `cargo tree`, `--version` under `strace` + closed stdout, and hosted `ubuntu-latest` CI run `46351278278` all passed. | Isolated `/var/tmp` worktree: (a) bad formatting, (b) production `unwrap()`/`expect()`/`panic!()`/`todo!()`, (c) `unsafe {}` block, (d) mutated `egui_ltreeview` child label, (e) synthetic `egui` line in `tl-core` tree, plus remote CI control run `46348189362`. | Expected non-zero exits with explicit diagnostics; observed (a) `fmt` exit 1, (b) Clippy exit 101 catching all 4 macros/methods, (c) Clippy exit 101 `usage of an unsafe block`, (d) `tl-gui` test exit 101 `the child folder should be painted`, (e) grep guard matched synthetic `egui` line, remote CI `46348189362` failed at `clippy::unwrap_used`. | PASS |
| Gate 2 — Sidecar v1 contract & portability | Golden asset & PRD §3.1 stack round-trips, primary rendition selection, `strace` atomic temp→fsync→rename→dir-fsync, ULID overflow bounds, RFC 3339 UTC year bounds, and 2 MiB / 32-level limits passed. | 18 hostile paths, symlink write/read, suffix mismatch & `NUL.tl.json` destination, oversized/deep JSON, plus adversarial probes: `custom_fields["filename"] = [1,2,3]` and `{"schema_version": 99}` without `kind`; PRD §5.1 format audit. | Hostile paths, symlinks, bad destinations, and budgets failed as expected; however `custom_fields.filename` misclassified as `InvalidRelativePath`, `{"schema_version": 99}` returned `Json(missing field kind)` instead of `UnsupportedSchemaVersion(99)` (`F02`), and `RenditionFormat` lacks `Tga`/`Ico` (`F03`). | FAIL (`F02`, `F03`) |
| Gate 3 — Isolated path & config resolution | `--config-dir` > `THUMBLIB_CONFIG_DIR` > XDG/OS defaults, `strace` zero sentinel touches, atomic first-create under `link`/`linkat` `EOPNOTSUPP`, and closed stdout/stderr pipes passed. | `fsync` `EIO` injection, mode `0555` dir, truncated/version-99/non-UTF-8/512-deep/16 MiB+1 `config.json`, empty overrides, plus PRD §5.2 default quota audit. | All error/isolation/durability controls failed cleanly with exit 1 and zero `$HOME`/sentinel writes; however `CacheSettings::default().quota_bytes` is `1 << 30` (1 GiB) instead of PRD §5.2's 2 GB default (`F01`). | FAIL (`F01`) |
| Gate 4 — ADRs & roadmap state | `Cargo.toml`/`Cargo.lock` Craft (`f9371995bc58`), `egui` (`14c39fed1817`), and `winit` (`a517b3846ee8`) pins and ADR-0002 wire rules match code; `ROADMAP.state.json` matched live GitHub API and `ROADMAP.md` SHA-256 prior to reopenings. | Tampered Craft SHA in scratch ADR caught by pin audit; dependency-list comparison against `Cargo.toml:14-20`. | Tampered SHA caught as expected; dependency-list audit detected `craft-docpath` missing from ADR-0001 (`F04`). | FAIL (`F04`) |
