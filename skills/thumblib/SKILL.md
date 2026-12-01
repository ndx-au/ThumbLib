---
name: thumblib
description: Token-efficient ThumbLib MCP workflow for inspecting libraries, registering generated variants, stacking with lineage, tagging, and exporting YouTube-ready WebP.
---

# ThumbLib companion Agent Skill

Use this skill when an agent needs to browse a ThumbLib library, fetch cached vision previews, register newly generated images, manage stacks with remix lineage, mutate metadata, or export YouTube-ready WebP (`<= 2 MB`) without crawling the filesystem.

## MCP server configuration

### stdio (default)

```json
{
  "mcpServers": {
    "thumblib": {
      "command": "tl",
      "args": ["mcp", "--transport", "stdio", "--config-dir", "/path/to/isolated-config"]
    }
  }
}
```

When `tl daemon` is running for that config directory, `tl mcp` proxies through the authenticated daemon API. When stopped, it falls back to direct SQLite WAL mode.

### Streamable HTTP (daemon-hosted)

1. Start the daemon: `tl daemon start --config-dir /path/to/isolated-config`
2. Read the bearer token from `$CONFIG/daemon.token` (`0600` permissions).
3. Connect to `http://127.0.0.1:<port>/mcp` with `Authorization: Bearer <token>`.

Standalone MCP HTTP (without full daemon services):

```bash
tl mcp --transport http --bind 127.0.0.1:0 --config-dir /path/to/isolated-config
```

### Craft gateway discovery

ThumbLib advertises Craft-compatible server info (`name: thumblib`, tools capability, instructions, website URL) over MCP `server/discover` / `initialize`. Prefer the shipped tool schemas rather than inventing paths.

## Token-efficient workflow recipe

1. `library_overview` — one compact call for roots, folder counts, states/collections/tags, and custom field schemas (`< 500` tokens on the reference fixture; tokenizer: UTF-8 bytes / 4).
2. `search_assets` — filter with `folder` / `state` / `collection` / `tag` / `field` / `text` + cursor pagination; minimal projection only.
3. `get_visual_preview` — request `tier: "grid"` (512) or `"medium"` (1280). Prefer path/size metadata; set `include_bytes: true` only when vision is required. Never load raw full-resolution sources.
4. Generate/save a new image **inside a registered Library Root**.
5. `register_generated_asset` — pass absolute path, optional `parent_asset_id`, `prompt`, `model`, `variant_label`. Immediate SQLite + `.tl.json` write-through (no watcher debounce wait). Out-of-root paths and `..` traversal are rejected with structured MCP errors and zero writes.
6. `manage_stack` — create/update stacks; set variant labels, cover, and `parent_links` remix lineage.
7. `mutate_metadata` — batch `state` / tags / custom fields / agent notes with atomic sidecar write-through.
8. `transform_image` — `operation: "convert"`, `format: "webp"`, `max_kb: 2000` for YouTube-ready export (`<= 2,048,000` bytes).

## CLI `--json --fields` fallback

```bash
tl --config-dir "$CFG" --json query --state wip --limit 20
tl --config-dir "$CFG" --json --fields asset_id,primary_path,state info <asset_id>
tl --config-dir "$CFG" --json tag add <asset_id> --type user mcp
tl --config-dir "$CFG" --json op convert <asset_id> --format webp --max-kb 2000
```

## Security & portability guardrails

- Daemon / MCP HTTP binds **loopback only** (`127.0.0.1`); non-loopback binds are rejected at startup.
- Keep `daemon.token` mode `0600`; never commit or paste tokens into shared logs.
- Never write absolute paths or `..` into `*.tl.json` / `*.tlstack.json` (forward-slash relative paths only).
- Non-destructive defaults: no silent deletes; overwrite modes use OS Trash unless explicitly disabled.
- Isolate agent runs with `--config-dir` / `THUMBLIB_CONFIG_DIR` under a temp directory (prefer `/var/tmp` on Linux).

## Tools (8)

| Tool | Purpose |
| --- | --- |
| `library_overview` | Compact taxonomy snapshot |
| `search_assets` | Filtered FTS5/SQLite search + cursor |
| `get_asset_bundle` | Batched full metadata/notes/stack |
| `get_visual_preview` | Cached downscaled WebP preview |
| `mutate_metadata` | Batched tags/fields/notes |
| `manage_stack` | Create/patch stacks + lineage |
| `register_generated_asset` | Immediate register of on-disk image |
| `transform_image` | resize / crop / convert (+ YouTube solver) |
