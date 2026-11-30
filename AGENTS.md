# Agent workflow

## Start or resume

Read the authoritative [PRD](PRD.md), [roadmap](ROADMAP.md), relevant decisions under `docs/decisions/` and recent [.progress](.progress/README.md) entries. Check the working tree, branch and destination repository (`ndx-au/ThumbLib`, default branch `main`). For an active phase, fetch the mapped issues and comments before choosing work. Use [PRD.md](PRD.md) for product intent, [ROADMAP.md](ROADMAP.md) for scope and gates, GitHub issues for execution state and dotProgress for history.

## Plan the product and enter a phase

1. Translate the PRD into milestones with user outcomes and qualification criteria. Give phases stable IDs starting at P00. Record each phase's dependencies, scope, entry conditions and measurable integrated exit gates. Track setup as General work until real milestones exist.
2. At phase entry, verify prerequisites and search open and closed issues for existing work or regressions. Compose all known slices for this phase (using [.agents/skills/ndx-compose-workslices/SKILL.md](.agents/skills/ndx-compose-workslices/SKILL.md) where applicable). Size each around one independently verifiable outcome. Keep later phases at roadmap level.
3. Create one issue per slice before implementation. Use the [workslice template](.github/ISSUE_TEMPLATE/workslice.md). Map each Pnn-Snn ID, issue link and dependency in the roadmap. Assign every phase deliverable and integrated gate to a slice. Make external qualification explicit at the milestone where it is needed.
4. Reconcile state and select the earliest unblocked slice. After each verified result, refine remaining issues. Preserve IDs and history. Document scope changes, rationale and replacement mappings in the roadmap and affected issues.

## ThumbLib engineering standards

Apply these project-specific invariants across all slices and reviews:

- **Workspace & architecture boundaries:** Build a pure-Rust Cargo workspace (Edition 2024, MSRV aligned with pinned `storytold/craft-libs`, >= 1.95) separating `tl-core`, `tl-cli`, `tl-gui` and `tl-daemon`. Keep `tl-core` strictly engine-first with zero `egui`/`eframe`/`wgpu` dependencies; keep `tl-gui` as a thin presentation and command-dispatch frontend.
- **`storytold/craft-libs` integration:** Reuse primitives from the pinned `storytold/craft-libs` revision (`craft-ui`, `craft-settings`, `craft-atomic`, `craft-platform`, `craft-keymap`, `craft-quit`, `craft-doc`, `craft-kra`, `craft-affinity`, and other audited crates in that workspace) instead of reimplementing them. Keep `[patch.crates-io]` entries (`storytold/egui` 0.37, `storytold/winit`) and required dev-profile overrides (such as `[profile.dev.package.craft-affinity] opt-level = 1`) aligned with the pinned `craft-libs` manifest.
- **Zero-panic & lint discipline:** Enforce `#![forbid(unsafe_code)]` (any narrow FFI/OS exception requires an ADR under `docs/decisions/`). Do not ship `unwrap()`, `expect()`, `panic!()` or `todo!()` in non-test library or binary code. Once the workspace exists in `P00`, every code slice must pass `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace`.
- **Bounded parsing:** Enforce explicit size, pixel-dimension and nesting budgets when decoding images, SVG, layered source files, `.xmp` XML, EXIF/IPTC headers and `*.tl.json`/`*.tlstack.json` sidecars so corrupt or hostile inputs return structured errors instead of panicking or exhausting memory.
- **Filesystem & metadata integrity:**
  - Map folders 1:1 to real OS directories; never introduce a hidden blob vault.
  - Never write absolute paths or parent-traversal segments (`..`) into `*.tl.json` or `*.tlstack.json`; normalize stored relative paths with forward slashes (`/`) and convert to native OS separators only for OS calls and clipboard output.
  - Route every sidecar and `config.json` write through atomic temp-file → fsync → rename (`craft-atomic`).
  - Stay non-destructive by default: never modify or delete legacy `.xmp` files, and never delete user image files unless the user explicitly invokes an OS Trash/Recycle Bin action (`trash` crate).
  - Run SQLite in `WAL` mode with `synchronous = NORMAL` and `foreign_keys = ON`, and validate rolling shadow backups with `PRAGMA quick_check` before rotation.
- **Security & test isolation:**
  - Bind `tl daemon` strictly to loopback (`127.0.0.1`) and/or a local IPC socket (Unix domain socket / Windows Named Pipe) authenticated by a `0600` local bearer token (`daemon.token`).
  - Ship zero telemetry and zero unsolicited outbound network calls; outbound network access is permitted only for an explicit, user-initiated PhotoCraft release check/download from `storytold/photocraft` with SHA-256 verification.
  - Always isolate tests and local verification runs with temporary directories via `--config-dir` or `THUMBLIB_CONFIG_DIR` so developer home directories are never mutated.
  - Never place Rust `CARGO_TARGET_DIR`, scratch git worktrees, or CI parity checkouts under `/tmp` (RAM-backed `tmpfs` on Linux workstations); use disk-backed `/var/tmp` or repo-local directories, respect the host `~/.cargo/config.toml` parallelism cap (never override `CARGO_BUILD_JOBS` above `4`), avoid running redundant back-to-back builds across multiple Rust toolchains (use the pinned MSRV `+1.95.0` directly when checking CI parity), and remove temporary worktrees/targets after verification.

## Implement and verify

Read the issue body, full comments, dependencies and acceptance criteria. Keep one writer per slice. Use separate branches and worktrees for explicitly concurrent work. Preserve unrelated edits. Record consequential architecture decisions and their rationale under `docs/decisions/` as they arise.

Exercise the normal user or system entry point at the final implementation revision. Run the project's relevant build, test and lint checks, then test each acceptance criterion, including applicable failure, recovery and regression paths. Reproduce review findings and record how they were resolved.

On the issue, record the tested revision, environment, inputs, exact commands or steps, expected and observed results for each criterion, and artifact links. Keep the issue open while any criterion is unverified or an in-scope defect remains. Use ordinary issue references until verification passes, then close as completed. Reopen a regressed slice, attach the reproduction and reconcile the affected phase.

## Verify phase gates

- For each check used to decide whether a phase can pass, identify a plausible defect the check could miss. Run a known-bad control through the same check and record the expected and observed failure alongside the passing case. For example, start a recovery test from a verified failed state and confirm that skipping recovery makes the check fail.
- For quantitative claims, record the workload, environment, measurement method and stages covered. Reserve end-to-end claims for measurements through the full entry point.
- At phase exit, have a reviewer independent of the implementation rerun the decisive checks at the recorded revision and challenge the fixtures and thresholds. Record which results support the phase decision and link outstanding qualifications to their owning slices.

## Reconcile the roadmap state

Create tracked `ROADMAP.state.json` once the first real issue mappings exist. Refresh at phase entry or resume, after issue transitions and before reporting phase completion.

- Fetch every mapped issue's state, state reason, update time and relevant comments from the destination repository. Record schema version, repository, UTC reconciliation time, roadmap content hash, phases, required slices, issue numbers/URLs, observed state and verification or blocking evidence links.
- Flag missing mappings, closures lacking evidence and closures as not planned. An unmapped phase is unplanned. A phase is complete only when every required slice is closed as completed with evidence, in-scope defects are resolved and integrated phase acceptance passes.
- On an incomplete fetch, retain the last successful snapshot, report that it is stale and retry. Use live issues to resolve discrepancies. Publish a refreshed snapshot only after a complete fetch.

## Handover and publication

For partial work or an editor switch, leave an issue comment with branch/worktree, base and tested revisions, uncommitted paths, evidence so far, outstanding criteria and the exact next action. Include reproduction, impact and logs for defects. Distinguish hypotheses from findings and link follow-up evidence for resolved concerns. The incoming writer rereads the issue and checks the worktree before resuming.

At slice completion, inspect staged changes and publish scoped implementation, checks, documentation, derived state and progress under the repository's branch and PR policy. Keep the tested revision in the issue when a later commit records closure. Rerun affected checks after code changes. Confirm the remote revision. On publication failure retain local commits and report the error and recovery action.

For agent commits and tags, use the default shell's NDX Agent identity (`agents@ndx.video`) and its configured SSH signing key. Preserve signing and identity settings. Verify the author, committer and signature before pushing. Respect branch protection and shared history.

End a handover or completion summary with the next eligible slice and rationale, the action needed to unblock it, or the next phase-entry step. Create a harness phase goal only on explicit request. Its completion requires all mapped slices and integrated gates.

## Record one session in dotProgress

Append exactly one entry for each meaningful session, including partial work, decisions and reversals. The [dotProgress specification](.progress/README.md) governs naming, frontmatter and entry content. Use its full entry template and link the relevant issues and revisions.

- Milestone work uses `.progress/milestone/M###.###.descriptor.md` with a three-digit sequence per milestone, starting at 001.
- General work uses `.progress/general/G######.descriptor.md`. Repairs use `.progress/fixes/F######.descriptor.md`. Each prefix has its own six-digit sequence starting at 000001.
- Scan the relevant counter and take the next number. Keep entries tracked and immutable. Record corrections in a new entry.

## CI runner selection

`ndx-au/ThumbLib` is a **public** repository. Per `ndx-au/github-runners` security policy, the self-hosted `linux-ci` (`ndx-linux`) runner group is restricted to private `ndx-au` repositories (`allows_public_repositories=false`). Run public-repository CI jobs on ephemeral GitHub-hosted runners (`ubuntu-latest` for Linux in `P00`–`P05`, plus `macos-latest` and `windows-latest` for cross-platform qualification in `M3` / `P05`) with least-privilege permissions (`contents: read`) and `persist-credentials: false`. Reserve `linux-ci`, `lab` and `production` exclusively for private `ndx-au` repositories. Use the manual [CI runner check](.github/workflows/ci.yml) to verify runner assignment.
