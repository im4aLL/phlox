#!/usr/bin/env bash
# Builds a Debian .deb package installing phlox, phloxd, and phlox-shim into /usr/bin/.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

BIN_DIR="$REPO_ROOT/target/release"
OUT_DIR="$REPO_ROOT/dist"
VERSION=""
ARCH=""

# Prints CLI usage information.
usage() {
  cat <<'EOF'
Usage: package-linux-deb.sh [options]

Options:
  --bin-dir <dir>   Directory containing phlox, phloxd, phlox-shim (default: target/release)
  --out-dir <dir>   Output directory for .deb package (default: dist)
  --version <ver>   Package version string (default: read from Cargo.toml)
  --arch <arch>     Target arch: x86_64/amd64 or aarch64/arm64 (default: host arch)
  -h, --help        Show this help message
EOF
}

# Reads the workspace package version from Cargo.toml.
read_cargo_version() {
  sed -n '/^\[workspace\.package\]/,/^\[/s/^version *= *"\([^"]*\)".*/\1/p' "$REPO_ROOT/Cargo.toml" | head -n 1
}

# Maps common architecture names to Debian architecture names.
to_deb_arch() {
  case "$1" in
    arm64|aarch64) echo "arm64" ;;
    x86_64|amd64) echo "amd64" ;;
    *) echo "$1" ;;
  esac
}

while [ $# -gt 0 ]; do
  case "$1" in
    --bin-dir)
      BIN_DIR="$2"
      shift 2
      ;;
    --out-dir)
      OUT_DIR="$2"
      shift 2
      ;;
    --version)
      VERSION="$2"
      shift 2
      ;;
    --arch)
      ARCH="$2"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Error: unknown argument: $1" >&2
      usage >&2
      exit 1
      ;;
  esac
done

if [ -z "$VERSION" ]; then
  VERSION="$(read_cargo_version)"
fi
VERSION="${VERSION#v}"

if [ -z "$VERSION" ]; then
  echo "Error: could not determine version from Cargo.toml; pass --version" >&2
  exit 1
fi

if [ -z "$ARCH" ]; then
  DEB_ARCH="$(to_deb_arch "$(uname -m)")"
else
  DEB_ARCH="$(to_deb_arch "$ARCH")"
fi

if ! command -v dpkg-deb >/dev/null 2>&1; then
  echo "Error: dpkg-deb is required to build .deb packages." >&2
  exit 1
fi

for bin in phlox phloxd phlox-shim; do
  if [ ! -x "$BIN_DIR/$bin" ]; then
    echo "Error: missing executable binary: $BIN_DIR/$bin" >&2
    exit 1
  fi
done

mkdir -p "$OUT_DIR"

WORK_DIR="$(mktemp -d)"
trap 'rm -rf "$WORK_DIR"' EXIT

PKG_ROOT="$WORK_DIR/phlox_${VERSION}_${DEB_ARCH}"
mkdir -p \
  "$PKG_ROOT/DEBIAN" \
  "$PKG_ROOT/usr/bin" \
  "$PKG_ROOT/usr/share/applications" \
  "$PKG_ROOT/usr/share/metainfo" \
  "$PKG_ROOT/usr/share/icons/hicolor/512x512/apps" \
  "$PKG_ROOT/usr/share/icons/hicolor/scalable/apps"

for bin in phlox phloxd phlox-shim; do
  install -m 0755 "$BIN_DIR/$bin" "$PKG_ROOT/usr/bin/$bin"
done

install -m 0644 "$REPO_ROOT/packaging/linux/phlox.desktop" \
  "$PKG_ROOT/usr/share/applications/phlox.desktop"
install -m 0644 "$REPO_ROOT/packaging/linux/dev.phlox.Phlox.metainfo.xml" \
  "$PKG_ROOT/usr/share/metainfo/dev.phlox.Phlox.metainfo.xml"
install -m 0644 "$REPO_ROOT/packaging/icons/phlox.png" \
  "$PKG_ROOT/usr/share/icons/hicolor/512x512/apps/phlox.png"
install -m 0644 "$REPO_ROOT/packaging/icons/phlox.svg" \
  "$PKG_ROOT/usr/share/icons/hicolor/scalable/apps/phlox.svg"

INSTALLED_SIZE="$(du -sk "$PKG_ROOT/usr" | awk '{print $1}')"

cat > "$PKG_ROOT/DEBIAN/control" <<EOF
Package: phlox
Version: ${VERSION}
Section: devel
Priority: optional
Architecture: ${DEB_ARCH}
Installed-Size: ${INSTALLED_SIZE}
Depends: libc6, libgtk-3-0 | libgtk-3-0t64, libayatana-appindicator3-1 | libappindicator3-1, libxcb1, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, libvulkan1, libfontconfig1
Maintainer: Phlox Contributors <maintainers@phlox.dev>
Homepage: https://github.com/phlox-dev/phlox
Description: Native local PHP development environment without Docker or containers
 Phlox is a pure-Rust desktop application and CLI shim suite for running PHP
 projects locally on Linux and macOS using native OS processes (Caddy, Apache
 httpd, PHP-FPM, MySQL, MariaDB, and PostgreSQL).
EOF

OUT_FILE="$OUT_DIR/phlox_${VERSION}_${DEB_ARCH}.deb"
rm -f "$OUT_FILE"

dpkg-deb --build --root-owner-group "$PKG_ROOT" "$OUT_FILE"
echo "Built Debian package: $OUT_FILE"
