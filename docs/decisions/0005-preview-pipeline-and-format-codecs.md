# ADR-0005: Bounded Multi-Format Preview Pipeline, Codec Feature-Gating & Two-Tier WebP LRU Cache

- **Status:** Accepted
- **Date:** 2026-11-30
- **Phase / Slice:** `P03-S01` ([#21](https://github.com/ndx-au/ThumbLib/issues/21))

## Context

ThumbLib (`tl-core` + `tl-gui`) must preview four creator media tiers — Common Raster, Modern Web/HDR, Vector SVG/SVGZ, and Layered Source (`.pcraft`, `.psd`, `.kra`, `.af`) — while enforcing:

1. Pure-Rust compilation on GitHub-hosted `ubuntu-latest` (`rustc 1.95.0`) without requiring system C/C++ codec libraries.
2. `#![forbid(unsafe_code)]`, zero non-test `unwrap`/`expect`/`panic`/`todo`, and zero GUI/windowing dependencies inside `tl-core`.
3. Explicit file-size, pixel-dimension, decompression, and memory budgets so truncated, polyglot, or decompression-bomb inputs return structured errors instead of panicking or exhausting RAM.
4. A content-addressed two-tier disk preview cache (`512 px` grid + `1280 px` medium/agent) with atomic writes and deterministic LRU eviction.

## Decision

### 1. Codec Selection & `storytold/craft-libs` Reuse

All layered, vector, and modern decoders reuse the pinned `storytold/craft-libs` revision (`f9371995bc583827e4c7c48a3c83f605d0db7fc8`, ADR-0001) alongside `image 0.25` (default features disabled):

| Tier | Formats | Crate / Implementation | Feature Gate |
| --- | --- | --- | --- |
| Common Raster | PNG, JPEG, GIF, BMP, TIFF, TGA, ICO | `image` (`0.25`, pure-Rust codecs) | Always enabled |
| Modern Web / HDR | WebP | `image` (`webp` pure-Rust codec) | Always enabled |
| Modern Web / HDR | JPEG XL (`.jxl`) | `craft-jxl` (`jxl-oxide` + bounded `brotli-decompressor`) | Always enabled |
| Modern Web / HDR | HEIF / HEIC (`.heif`, `.heic`) | `craft-heif` (pure-Rust `heic-rs`, `catch_unwind` guarded) | `modern-heif` (default-on) |
| Modern Web / HDR | AVIF (`.avif`) | `craft-image-codecs` (`avif` + `avif-decode`, pure-Rust `ravif`/`craft-video`) | `modern-avif` (opt-in; returns `PreviewError::UnsupportedFormat` when disabled) |
| Vector | SVG, SVGZ | `craft-svg` (`draw` feature: bounded gunzip + XML/entity/depth preflight + `usvg`/`resvg`) | Always enabled |
| Layered Source | `.pcraft` | `craft-doc` (`RenditionKind::Composite` → `Thumbnail` fallback) | Always enabled |
| Layered Source | `.psd`, `.psb` | `craft-psd` (`PsdFile::from_bytes` + `composite_rgba8`) | Always enabled |
| Layered Source | `.kra`, `.krz` | `craft-kra` (`Archive::open` + `merged_image` → `preview.png` fallback) | Always enabled |
| Layered Source | `.af`, `.afphoto`, `.afdesign`, `.afpub` | `craft-affinity` (`craft_affinity::preview` CRC-checked embedded PNG) | Always enabled |

Per `AGENTS.md` and `ADR-0001`, root `Cargo.toml` sets:

```toml
[profile.dev.package.craft-affinity]
opt-level = 1
```

### 2. Explicit Decode Budgets (`tl-core::preview`)

- `MAX_PREVIEW_SOURCE_BYTES`: `64 MiB`
- `MAX_PREVIEW_DIMENSION`: `16,384 px` per axis
- `MAX_PREVIEW_PIXELS`: `32,000,000 px` (`128 MiB` straight RGBA8)
- `MAX_PREVIEW_ALLOC_BYTES`: `128 MiB`
- `MAX_SVG_UNCOMPRESSED_BYTES`: `8 MiB` (enforced on SVGZ gunzip before XML parsing)
- `MAX_SVG_TREE_DEPTH`: `64` (safe on standard 2–8 MiB Rust worker thread stacks; `allow_dtd = false`, `refuse_entity_markup = true`)
- `MAX_EMBEDDED_PREVIEW_BYTES`: `16 MiB`
- Polyglot rejection: when an extension implies a specific raster format, `image::ImageReader::with_guessed_format()` is checked against the expected format before decoding.

### 3. Content-Addressed Two-Tier WebP LRU Disk Cache

- Directory: `<cache_dir>/previews/` (`AppPaths::preview_cache`).
- File naming:
  - Grid tier (`<= 512 px` long edge): `<blake3>_grid.webp`
  - Medium / quick-view / agent tier (`<= 1280 px` long edge): `<blake3>_medium.webp`
- Persistence: WebP bytes are written via `craft_atomic::atomic_write` (temp file → fsync → rename) so partial/corrupt files are never visible.
- Read budgets: Check the size on the opened handle and cap reads at the byte budget plus one probe byte. Source decoding and preview-only hashing use the 64 MiB source budget. A WebP cache artifact may use at most eight bytes per pixel at its tier’s maximum square dimensions plus 64 KiB of framing headroom (2,162,688 bytes for grid and 13,172,736 bytes for medium). Enforce the tier’s dimension limit before decoding the cache file. Regenerate unreadable or over-budget artifacts from a valid source. Consumers use the encoded bytes returned by the cache.
- Eviction: `DiskPreviewCache` tracks per-entry size and monotonic access sequence (seeded by `mtime` on startup) and evicts least-recently-used entries whenever `total_bytes > config.cache.quota_bytes` (default `2,000,000,000` bytes; configurable down to KB/MB for tests).

### 4. GUI Worker Pool

`tl-gui::preview::PreviewCache` delegates decoding to `tl-core::preview::DiskPreviewCache` on `max(1, num_cpus - 1)` background threads, uploads bounded texture batches per frame so `tl-gui-bench` maintains `>= 60 FPS`, and renders non-panicking error placeholder tiles on `CachedPreview::Failed`.

## Consequences

- `tl-core` remains 100% free of `egui`/`eframe`/`wgpu`/`winit` dependencies (`cargo tree -p tl-core`).
- All 4 format tiers share one bounded, tested pipeline reusable by `tl-gui`, `tl-cli` (`tl op`), and `P04` MCP `get_visual_preview`.
- Disabling optional modern codec features produces deterministic `PreviewError::UnsupportedFormat` errors rather than compile failures on constrained environments.
