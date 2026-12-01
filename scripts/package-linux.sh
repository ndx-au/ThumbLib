#!/usr/bin/env bash
# Build Linux release artifacts under a disk-backed work directory (never /tmp tmpfs).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="${1:-/var/tmp/tl-p05-linux-pkg}"
RUST_VERSION="${RUST_VERSION:-1.95.0}"
JOBS="${CARGO_BUILD_JOBS:-2}"

mkdir -p "$OUT"
export CARGO_BUILD_JOBS="$JOBS"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"

echo "==> Building release binaries (+$RUST_VERSION, jobs=$JOBS)"
cargo "+$RUST_VERSION" build --release -p tl-cli -p tl-gui

STAGE="$OUT/stage/thumblib"
rm -rf "$OUT/stage"
mkdir -p "$STAGE/bin" "$STAGE/share/doc/thumblib" "$STAGE/share/thumblib/skills"

install -m 0755 "$CARGO_TARGET_DIR/release/tl" "$STAGE/bin/tl"
install -m 0755 "$CARGO_TARGET_DIR/release/thumblib" "$STAGE/bin/thumblib"
cp -a "$ROOT/README.md" "$ROOT/PRD.md" "$ROOT/AGENTS.md" "$STAGE/share/doc/thumblib/"
cp -a "$ROOT/docs/decisions/0007-release-packaging-matrix.md" "$STAGE/share/doc/thumblib/"
if [[ -d "$ROOT/skills/thumblib" ]]; then
  cp -a "$ROOT/skills/thumblib/." "$STAGE/share/thumblib/skills/"
fi

TAR="$OUT/thumblib-linux-x86_64.tar.gz"
tar -C "$OUT/stage" -czf "$TAR" thumblib
echo "==> Wrote $TAR"

# Optional .deb when dpkg-deb is available.
if command -v dpkg-deb >/dev/null 2>&1; then
  DEB_ROOT="$OUT/deb"
  rm -rf "$DEB_ROOT"
  # dpkg-deb requires DEBIAN/ mode in 0755..0775 (reject restrictive umask 0077).
  mkdir -m 0755 -p "$DEB_ROOT/DEBIAN" "$DEB_ROOT/usr"
  cp -a "$STAGE/bin" "$DEB_ROOT/usr/"
  cp -a "$STAGE/share" "$DEB_ROOT/usr/"
  cat >"$DEB_ROOT/DEBIAN/control" <<EOF
Package: thumblib
Version: 0.1.0
Section: utils
Priority: optional
Architecture: amd64
Maintainer: NDX Pty Ltd <agents@ndx.video>
Description: ThumbLib local-first thumbnail studio (tl / thumblib)
EOF
  chmod 0755 "$DEB_ROOT/DEBIAN"
  chmod 0644 "$DEB_ROOT/DEBIAN/control"
  dpkg-deb --root-owner-group --build "$DEB_ROOT" "$OUT/thumblib_0.1.0_amd64.deb"
  echo "==> Wrote $OUT/thumblib_0.1.0_amd64.deb"
else
  echo "==> dpkg-deb not found; skipping .deb"
fi

# AppImage is deferred to a follow-up host with appimagetool; record placeholder note.
cat >"$OUT/APPIMAGE.deferred.txt" <<EOF
AppImage packaging requires appimagetool on the build host.
Use the .tar.gz / .deb artifacts for Linux v1.0 smoke until AppImage CI is wired.
EOF

echo "==> Linux package stage complete under $OUT"
