# ADR 0001. Workspace boundaries and Craft dependency pins

Status: Accepted

Workslice: [P00-S01](https://github.com/ndx-au/ThumbLib/issues/1)

## Decision

ThumbLib uses a Cargo resolver 3 workspace on Rust 1.95 and Edition 2024.

- `tl-core` owns headless domain, persistence, and processing. It can use
  `craft-settings` for settings primitives, `craft-atomic` for durable
  writes, and `craft-docpath` for portable filename and relative path
  validation. Its dependency graph excludes the GUI stack.
- `tl-cli` owns the `tl` command line and delegates engine behavior to
  `tl-core`.
- `tl-gui` owns the `thumblib` desktop frontend and dispatches engine
  commands to `tl-core`. It builds `eframe` with WGPU and both Linux window
  system integrations. This slice exercises the layout headlessly.
- `tl-daemon` owns future local service, watcher, and protocol integration
  around `tl-core`.

Each member inherits `unsafe_code = "forbid"`. Clippy also denies
`unwrap`, `expect`, `panic!` and `todo!` in each production crate root.
Tests may use those assertions to make failures explicit.

## Dependency alignment

Use [craft-libs at `f9371995bc58`](https://github.com/storytold/craft-libs/tree/f9371995bc583827e4c7c48a3c83f605d0db7fc8)
for `craft-atomic`, `craft-docpath`, `craft-settings`, `craft-ui`,
`craft-platform`, `craft-keymap`, and `craft-quit`. The upstream roles
inspected for this workspace are atomic replacement, portable filename
validation, settings paths and disk I/O, shared widgets, platform services,
shortcut conversion, and quit handling.
`craft-doc`, `craft-kra`, and `craft-affinity` offer bounded document,
Krita, and Affinity readers respectively. The preview phase will select
and enable their features as needed.

The workspace mirrors the pinned Craft manifest's UI fork revisions.
The egui family comes from [storytold/egui at `14c39fed1817`](https://github.com/storytold/egui/tree/14c39fed181756be6f357c284354e0ab55b64443)
and winit from [storytold/winit at `a517b3846ee8`](https://github.com/storytold/winit/tree/a517b3846ee8457d84ee4975110bfda6797c44dc).
Track `Cargo.lock` so builds use one resolved dependency graph. Review
the upstream patches and applicable dev-profile overrides whenever the
Craft revision changes. Carry over `craft-affinity`'s dev
`opt-level = 1` when enabling that parser, which needs smaller debug
stack frames. The Craft manifest's other vendor patches are workspace-local path
overrides. ThumbLib resolves those packages from the registry for this
build. The audio and video profile overrides apply when their affected
decoders enter the graph.

`egui_ltreeview` 0.10.0 declares egui 0.37. The workspace patch supplies
that version to both the widget and ThumbLib. The headless smoke test
checks the WGPU backend selection and the paint positions of two nested
folder labels through the same egui context. It uses the fork's current
ID API and clears the intentionally unsubmitted texture delta.

## Config file publication

`craft-settings` provides the same `DiskFiles::write` path for first-time
`config.json` creation and replacement. Both stage and sync the JSON
before renaming it into place through `craft-atomic`. This keeps the
destination complete on filesystems where hard links are unavailable.

ThumbLib writers coordinate through an exclusive advisory lock on
`.config.json.lock` in the selected config directory. An initializer
checks for the config again after acquiring the lock so it preserves a
concurrent save. The empty lock file persists between writes to keep
all writers locking the same file. Readers can open a published config
without taking the lock.
