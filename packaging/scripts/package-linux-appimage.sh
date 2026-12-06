#!/usr/bin/env bash
# Builds a Linux AppDir and AppImage containing phlox, phloxd, and phlox-shim.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

BIN_DIR="$REPO_ROOT/target/release"
OUT_DIR="$REPO_ROOT/dist"
VERSION=""
ARCH=""
DIR_ONLY=0

# Prints CLI usage information.
usage() {
  cat <<'EOF'
Usage: package-linux-appimage.sh [options]

Options:
  --bin-dir <dir>   Directory containing phlox, phloxd, phlox-shim (default: target/release)
  --out-dir <dir>   Output directory for AppDir and .AppImage (default: dist)
  --version <ver>   Release version string (default: read from Cargo.toml)
  --arch <arch>     Target arch label: x86_64 or aarch64 (default: host arch)
  --dir-only        Assemble Phlox.AppDir only without invoking appimagetool
  -h, --help        Show this help message
EOF
}

# Reads the workspace package version from Cargo.toml.
read_cargo_version() {
  sed -n '/^\[workspace\.package\]/,/^\[/s/^version *= *"\([^"]*\)".*/\1/p' "$REPO_ROOT/Cargo.toml" | head -n 1
}

# Normalizes arch values to x86_64 or aarch64.
normalize_arch() {
  case "$1" in
    arm64|aarch64) echo "aarch64" ;;
    x86_64|amd64) echo "x86_64" ;;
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
    --dir-only)
      DIR_ONLY=1
      shift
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
  ARCH="$(normalize_arch "$(uname -m)")"
else
  ARCH="$(normalize_arch "$ARCH")"
fi

for bin in phlox phloxd phlox-shim; do
  if [ ! -x "$BIN_DIR/$bin" ]; then
    echo "Error: missing executable binary: $BIN_DIR/$bin" >&2
    exit 1
  fi
done

mkdir -p "$OUT_DIR"

APPDIR="$OUT_DIR/Phlox.AppDir"
rm -rf "$APPDIR"
mkdir -p \
  "$APPDIR/usr/bin" \
  "$APPDIR/usr/share/applications" \
  "$APPDIR/usr/share/metainfo" \
  "$APPDIR/usr/share/icons/hicolor/512x512/apps" \
  "$APPDIR/usr/share/icons/hicolor/scalable/apps"

for bin in phlox phloxd phlox-shim; do
  cp "$BIN_DIR/$bin" "$APPDIR/usr/bin/$bin"
  chmod 0755 "$APPDIR/usr/bin/$bin"
done

cp "$REPO_ROOT/packaging/linux/AppRun" "$APPDIR/AppRun"
chmod 0755 "$APPDIR/AppRun"

cp "$REPO_ROOT/packaging/linux/phlox.desktop" "$APPDIR/usr/share/applications/phlox.desktop"
cp "$REPO_ROOT/packaging/linux/phlox.desktop" "$APPDIR/phlox.desktop"
cp "$REPO_ROOT/packaging/linux/dev.phlox.Phlox.metainfo.xml" \
  "$APPDIR/usr/share/metainfo/dev.phlox.Phlox.metainfo.xml"

cp "$REPO_ROOT/packaging/icons/phlox.png" "$APPDIR/usr/share/icons/hicolor/512x512/apps/phlox.png"
cp "$REPO_ROOT/packaging/icons/phlox.svg" "$APPDIR/usr/share/icons/hicolor/scalable/apps/phlox.svg"
cp "$REPO_ROOT/packaging/icons/phlox.png" "$APPDIR/phlox.png"
ln -sf phlox.png "$APPDIR/.DirIcon"

echo "Built AppDir: $APPDIR (version $VERSION, arch $ARCH)"

if [ "$DIR_ONLY" -eq 1 ]; then
  echo "Skipping AppImage bundling (--dir-only)."
  exit 0
fi

APPIMAGETOOL_BIN="${APPIMAGETOOL:-$(command -v appimagetool || true)}"
if [ -z "$APPIMAGETOOL_BIN" ]; then
  echo "Error: appimagetool not found in PATH or APPIMAGETOOL env var." >&2
  echo "Install appimagetool or re-run with --dir-only to inspect Phlox.AppDir." >&2
  exit 1
fi

OUT_FILE="$OUT_DIR/Phlox-${VERSION}-linux-${ARCH}.AppImage"
rm -f "$OUT_FILE"

export ARCH
export APPIMAGE_EXTRACT_AND_RUN=1
"$APPIMAGETOOL_BIN" "$APPDIR" "$OUT_FILE"
chmod 0755 "$OUT_FILE"

echo "Built AppImage: $OUT_FILE"
