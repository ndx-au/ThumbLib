# ADR 0002. Sidecar v1 schema and recovery command

Status: Accepted

Workslice: [P00-S03](https://github.com/ndx-au/ThumbLib/issues/3)

## Document shape

Each document starts with `schema_version: 1` and a `kind`. An `asset`
document belongs at `<stem>.tl.json` and describes one logical asset
and all its renditions. A `stack` document belongs at
`<stack_slug>.tlstack.json` and stores shared metadata, a designated
cover, and ordered member assets. Each member carries its own renditions,
lineage and overrides. Individual asset documents can carry a shared
`stack_id` for cross-folder stacks. The index phase will implement
reconstruction and inheritance across those documents.

IDs are serialized as ULID strings. Values above the 128-bit ULID range
are rejected. BLAKE3 digests use 64 hexadecimal digits. Timestamps
serialize as RFC 3339 UTC. Parsing normalizes offsets to UTC and rejects
values outside the four-digit year range after normalization. The writer updates
`updated_at` on a successful save and returns the same value for index
updates. Field values are JSON strings, numbers or booleans. Field
definitions distinguish text, multiline text, single-select, date and URL
strings. Tags sit in the `user`, `collection` and `state` namespaces.

## Rendition role and primary selection

Use `source`, `master` and `export` as the role values. The
`is_primary` flag records an explicit selection independently of the
role. An omitted flag defaults to false. With zero explicit flags,
the selector ranks PNG, WebP, JPG, AVIF and JXL in that order, then
other previewable formats, then layered sources. The stored path
breaks format ties. A document with multiple explicit selections for
one asset fails validation.

The PRD example now uses the canonical role and flag and complete
ULIDs and hashes. An integration test compares the published example
with its golden stack fixture.

## Validation and persistence

V1 accepts up to 2 MiB of JSON and 32 levels of object or array
nesting, counting the top-level object. The reader bounds allocation
even if the file grows after it opens. The decoder checks nesting
before the JSON parser and rejects unsupported versions, invalid
rendition paths and inconsistent covers or member order. An empty
folder path represents the library root. Every rendition path has at
least one component. Paths use forward slashes and reject absolute
paths, empty and dot components, parent traversal, backslashes, control
characters and Windows-reserved names and characters. Path conversion
to the native separator occurs at the filesystem boundary.

Writes validate and serialize before invoking `craft-atomic` to stage,
sync and rename the document. An invalid document leaves the prior
file and the caller's timestamp intact. The writer checks the
destination suffix and rejects an existing symlink.

## CLI naming

The recovery entry point specified for P01 is
`tl db rebuild-from-sidecars`. The other database operations retain
`tl db shadow-backup` and `tl db verify`.
