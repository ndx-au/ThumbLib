# Packaging & install notes (v1.0)

See [ADR-0007](decisions/0007-release-packaging-matrix.md) for the authoritative artifact matrix. Arch AUR and Flatpak remain **post-1.0**.

## Security boundary

- `tl daemon` binds **loopback only** (`127.0.0.1` / `::1`) and/or a local IPC socket (Unix domain socket / Windows Named Pipe).
- `daemon.token` is written with mode `0600` (Unix) and required as `Authorization: Bearer`.
- **Zero telemetry.** Outbound network is permitted only for an explicit, user-initiated PhotoCraft download from `storytold/photocraft` with SHA-256 verification.
- Sidecars store **relative forward-slash paths only**; absolute paths and `..` are rejected. Native OS separators are used only for OS calls and clipboard output.

## Config / cache isolation

| Flag / env | Purpose |
| --- | --- |
| `--config-dir <path>` | Highest-precedence config root override |
| `THUMBLIB_CONFIG_DIR` | Same override via environment |

Always isolate tests and packaging smokes with a temporary config directory under **`/var/tmp`** (or another disk-backed path). Never use `/tmp` for `CARGO_TARGET_DIR` or large smoke trees on Linux tmpfs hosts.

## Linux

```bash
export CARGO_BUILD_JOBS=2
./scripts/package-linux.sh /var/tmp/tl-p05-linux-pkg
```

Produces `thumblib-linux-x86_64.tar.gz` and, when `dpkg-deb` is available, `thumblib_0.1.0_amd64.deb`. AppImage requires `appimagetool` on the build host (deferred note written beside the artifacts).

Smoke (isolated):

```bash
CFG=/var/tmp/tl-p05-smoke-cfg
mkdir -p "$CFG"
tar -C /var/tmp/tl-p05-smoke -xzf /var/tmp/tl-p05-linux-pkg/thumblib-linux-x86_64.tar.gz
/var/tmp/tl-p05-smoke/thumblib/bin/tl --config-dir "$CFG" --version
/var/tmp/tl-p05-smoke/thumblib/bin/tl --config-dir "$CFG" mcp --help
/var/tmp/tl-p05-smoke/thumblib/bin/tl --config-dir "$CFG" daemon start
/var/tmp/tl-p05-smoke/thumblib/bin/tl --config-dir "$CFG" daemon status
/var/tmp/tl-p05-smoke/thumblib/bin/tl --config-dir "$CFG" daemon stop
```

## macOS / Windows

Universal `.dmg`/`.app`, `.msi`, and portable `.zip` builds are part of `P05-S05` external qualification. Record evidence on GitHub issue `#36` when packaging hosts/CI produce artifacts; do not invent macOS/Windows smoke transcripts from Linux alone.
