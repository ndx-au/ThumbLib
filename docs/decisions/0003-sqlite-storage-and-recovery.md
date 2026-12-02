# ADR 0003. SQLite storage engine, FTS5 indexing, and disaster recovery

Status: Accepted

Workslice: [P01-S01](https://github.com/ndx-au/ThumbLib/issues/8)

## Decision

ThumbLib uses `rusqlite` with the `bundled` and `backup` features in `tl-core`.
Bundling SQLite eliminates host `libsqlite3` version skew across Linux, macOS, and Windows,
guarantees FTS5 availability, and enables SQLite's C Online Backup API (`sqlite3_backup_init`)
while keeping `#![forbid(unsafe_code)]` across every ThumbLib crate.

P06 requires `libsqlite3-sys` 0.39.0 or later for the bundled fix in SQLite 3.54.0.
Linux CI checks the lockfile, and the storage integration test verifies the SQLite
version reported at runtime. This upgrade retains schema version 1.
[RUSTSEC-2026-0459](https://rustsec.org/advisories/RUSTSEC-2026-0459.html)

## Connection pragmas and schema

Every SQLite connection opened by `tl-core` applies:

- `PRAGMA journal_mode = WAL`
- `PRAGMA synchronous = NORMAL`
- `PRAGMA foreign_keys = ON`
- `PRAGMA busy_timeout = 5000`
- `PRAGMA temp_store = MEMORY`

Schema version is tracked in SQLite's built-in `PRAGMA user_version` (`1`), preserving the exact
11 normalized tables specified in PRD §7 (`roots`, `folders`, `stacks`, `assets`, `renditions`,
`tags`, `asset_tags`, `stack_tags`, `custom_field_defs`, `custom_field_values`, `agent_notes`)
plus the `search_fts` FTS5 virtual table.

Key schema invariants:

- `tags.kind` is constrained by `CHECK(kind IN ('user', 'collection', 'state'))`.
- `renditions.role` is constrained by `CHECK(role IN ('source', 'master', 'export'))`.
- `custom_field_defs.field_type` is constrained to the seven canonical field types.
- `stacks.cover_asset_id` is stored without a circular foreign key to `assets` so transactional
  stack creation and rebuilds cannot deadlock; cover membership is enforced by repository writes
  and audited by `verify_database`.
- `search_fts` aligns its `rowid` 1:1 with `assets.rowid` and stores `asset_id UNINDEXED` plus
  indexed `title`, `stem`, `tags`, `custom_text`, and `notes` columns. Updating or deleting an
  asset's FTS entry uses an `O(log N)` primary-key `rowid` lookup, and filtered FTS queries join
  `search_fts.rowid = assets.rowid` directly.
- Covering secondary B-tree indexes cover folder prefix lookups, stack membership, primary
  rendition selection, tag joins (`asset_tags`, `stack_tags`), and typed custom field predicates
  (`value_text`, `value_num`, `value_bool`).

## Rolling shadow backups and disaster recovery

- **Online Backup API + pre-rotation validation:** `shadow_backup` copies `thumblib.sqlite`
  into a hidden staging file inside `AppPaths::shadow_dir` via `rusqlite::backup::Backup`,
  flushes it to disk, and validates the staged file with `PRAGMA quick_check`. Only after
  `quick_check` returns `"ok"` does rotation prune slots `>= keep` (default `7`), shift
  `06`→`07`..`01`→`02`, and atomically rename staging into `thumblib.shadow.01.sqlite`. Any
  validation failure deletes the staging file and leaves all existing shadow slots untouched.
- **Database verification:** `verify_database` checks that the file is a regular non-truncated
  SQLite database, runs `PRAGMA quick_check`, `PRAGMA foreign_key_check`, verifies all 11 tables
  plus `search_fts` exist, executes `INSERT INTO search_fts(search_fts) VALUES('integrity-check')`,
  and checks that every `stacks.cover_asset_id` belongs to a member of that stack.
- **Shadow restore:** `restore_from_shadow` verifies the chosen shadow slot before copying it to
  a staging file, syncing, clearing stale `-wal`/`-shm` files, atomically renaming into
  `thumblib.sqlite`, and re-verifying the restored database.
- **Sidecar rebuild:** `rebuild_from_sidecars` reads registered roots and custom field schemas
  from `config.json`, recursively scans all `*.tl.json` and `*.tlstack.json` sidecars through
  the bounded `Sidecar::read` decoder (skipping symlinks), hydrates a staged database with
  two-pass `parent_asset_id` linking and cross-folder `stack_id` stitching, rebuilds `search_fts`,
  checkpoints WAL, validates the staged database with `verify_database`, and atomically promotes
  it to `thumblib.sqlite`.
