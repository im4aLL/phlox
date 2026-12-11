#!/usr/bin/env bash
# Builds a macOS Phlox.app bundle and optional .dmg installer.
# Supports optional codesign and Apple notarytool notarization when
# APPLE_SIGNING_IDENTITY / APPLE_ID / APPLE_TEAM_ID / APPLE_APP_PASSWORD
# are set in the environment; skips them gracefully on unsigned local/PR builds.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

BIN_DIR="$REPO_ROOT/target/release"
OUT_DIR="$REPO_ROOT/dist"
VERSION=""
ARCH=""
SKIP_DMG=0

# Prints CLI usage information.
usage() {
  cat <<'EOF'
Usage: package-macos.sh [options]

Options:
  --bin-dir <dir>   Directory containing phlox, phloxd, phlox-shim (default: target/release)
  --out-dir <dir>   Output directory for Phlox.app and .dmg (default: dist)
  --version <ver>   Bundle version string (default: read from Cargo.toml)
  --arch <arch>     Target arch label: aarch64 or x86_64 (default: host arch)
  --skip-dmg        Build Phlox.app only without creating a .dmg
  -h, --help        Show this help message
EOF
}

# Reads the workspace package version from Cargo.toml.
read_cargo_version() {
  sed -n '/^\[workspace\.package\]/,/^\[/s/^version *= *"\([^"]*\)".*/\1/p' "$REPO_ROOT/Cargo.toml" | head -n 1
}

# Normalizes uname -m values to aarch64 or x86_64.
normalize_arch() {
  case "$1" in
    arm64|aarch64) echo "aarch64" ;;
    x86_64|amd64) echo "x86_64" ;;
    *) echo "$1" ;;
  esac
}

# Generates an .icns file from packaging/icons/phlox.png if needed.
generate_icns() {
  local src_png="$1"
  local dest_icns="$2"
  local tmp_dir
  tmp_dir="$(mktemp -d)"
  local iconset="$tmp_dir/phlox.iconset"
  mkdir -p "$iconset"

  local sz sz2
  for sz in 16 32 128 256 512; do
    sips -z "$sz" "$sz" "$src_png" --out "$iconset/icon_${sz}x${sz}.png" >/dev/null
    sz2=$((sz * 2))
    if [ "$sz2" -le 512 ]; then
      sips -z "$sz2" "$sz2" "$src_png" --out "$iconset/icon_${sz}x${sz}@2x.png" >/dev/null
    else
      cp "$src_png" "$iconset/icon_${sz}x${sz}@2x.png"
    fi
  done

  iconutil -c icns "$iconset" -o "$dest_icns"
  rm -rf "$tmp_dir"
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
    --skip-dmg)
      SKIP_DMG=1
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

APP_DIR="$OUT_DIR/Phlox.app"
CONTENTS_DIR="$APP_DIR/Contents"
MACOS_DIR="$CONTENTS_DIR/MacOS"
RESOURCES_DIR="$CONTENTS_DIR/Resources"

rm -rf "$APP_DIR"
mkdir -p "$MACOS_DIR" "$RESOURCES_DIR"

for bin in phlox phloxd phlox-shim; do
  cp "$BIN_DIR/$bin" "$MACOS_DIR/$bin"
  chmod 0755 "$MACOS_DIR/$bin"
done

sed "s/@VERSION@/$VERSION/g" \
  "$REPO_ROOT/packaging/macos/Info.plist.template" \
  > "$CONTENTS_DIR/Info.plist"

if command -v plutil >/dev/null 2>&1; then
  plutil -lint "$CONTENTS_DIR/Info.plist" >/dev/null
fi

if [ -f "$REPO_ROOT/packaging/icons/phlox.icns" ]; then
  cp "$REPO_ROOT/packaging/icons/phlox.icns" "$RESOURCES_DIR/phlox.icns"
elif [ -f "$REPO_ROOT/packaging/icons/phlox.png" ]; then
  generate_icns "$REPO_ROOT/packaging/icons/phlox.png" "$RESOURCES_DIR/phlox.icns"
else
  echo "Error: missing packaging/icons/phlox.icns and packaging/icons/phlox.png" >&2
  exit 1
fi

echo "Built bundle: $APP_DIR (version $VERSION, arch $ARCH)"

SIGNING_IDENTITY="${APPLE_SIGNING_IDENTITY:-}"
ENTITLEMENTS="$REPO_ROOT/packaging/macos/entitlements.plist"

if [ -n "$SIGNING_IDENTITY" ]; then
  echo "Signing Phlox.app with identity: $SIGNING_IDENTITY"
  for bin in phloxd phlox-shim phlox; do
    codesign --force --options runtime --timestamp \
      --entitlements "$ENTITLEMENTS" \
      --sign "$SIGNING_IDENTITY" \
      "$MACOS_DIR/$bin"
  done

  codesign --force --deep --options runtime --timestamp \
    --entitlements "$ENTITLEMENTS" \
    --sign "$SIGNING_IDENTITY" \
    "$APP_DIR"

  codesign --verify --deep --strict --verbose=2 "$APP_DIR"
else
  echo "APPLE_SIGNING_IDENTITY not set; applying ad-hoc macOS signature (not notarized)."
  for bin in phloxd phlox-shim phlox; do
    codesign --force --sign - "$MACOS_DIR/$bin"
  done
  codesign --force --deep --sign - "$APP_DIR"
  codesign --verify --deep --strict "$APP_DIR"
fi

if [ "$SKIP_DMG" -eq 1 ]; then
  echo "Skipping .dmg creation (--skip-dmg)."
  exit 0
fi

DMG_NAME="Phlox-${VERSION}-macos-${ARCH}.dmg"
DMG_PATH="$OUT_DIR/$DMG_NAME"
STAGING_DIR="$(mktemp -d)"
trap 'rm -rf "$STAGING_DIR"' EXIT

cp -R "$APP_DIR" "$STAGING_DIR/Phlox.app"
ln -s /Applications "$STAGING_DIR/Applications"

rm -f "$DMG_PATH"
hdiutil create \
  -volname "Phlox" \
  -srcfolder "$STAGING_DIR" \
  -ov \
  -format UDZO \
  "$DMG_PATH"

echo "Built disk image: $DMG_PATH"

if [ -n "$SIGNING_IDENTITY" ]; then
  echo "Signing disk image: $DMG_PATH"
  codesign --force --timestamp --sign "$SIGNING_IDENTITY" "$DMG_PATH"
  codesign --verify --verbose=2 "$DMG_PATH"
fi

if [ -n "$SIGNING_IDENTITY" ] \
  && [ -n "${APPLE_ID:-}" ] \
  && [ -n "${APPLE_TEAM_ID:-}" ] \
  && [ -n "${APPLE_APP_PASSWORD:-}" ]; then
  echo "Submitting $DMG_PATH for Apple notarization..."
  xcrun notarytool submit "$DMG_PATH" \
    --apple-id "$APPLE_ID" \
    --team-id "$APPLE_TEAM_ID" \
    --password "$APPLE_APP_PASSWORD" \
    --wait

  echo "Stapling notarization ticket to $DMG_PATH..."
  xcrun stapler staple "$DMG_PATH"
  xcrun stapler validate "$DMG_PATH"
else
  echo "Apple notarization credentials not fully set; skipping notarization."
fi
