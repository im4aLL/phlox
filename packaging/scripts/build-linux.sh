#!/usr/bin/env bash
# Builds the release workspace and packages Linux artifacts (.AppImage, .deb, .rpm) into phlox-dist/.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
OUT_DIR="$REPO_ROOT/phlox-dist"
FORMAT="all"
EXTRA_ARGS=()

# Prints CLI usage information.
usage() {
  cat <<'EOF'
Usage: build-linux.sh [options]

Options:
  --format <fmt>    Package format: all, appimage, deb, or rpm (default: all)
  --out-dir <dir>   Output directory for packages (default: phlox-dist)
  --version <ver>   Release version string (forwarded to packagers)
  --arch <arch>     Target architecture (forwarded to packagers)
  -h, --help        Show this help message
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    --format)
      if [ $# -lt 2 ]; then
        echo "Error: --format requires an argument" >&2
        exit 1
      fi
      FORMAT="$2"
      shift 2
      ;;
    --out-dir)
      if [ $# -lt 2 ]; then
        echo "Error: --out-dir requires an argument" >&2
        exit 1
      fi
      OUT_DIR="$2"
      shift 2
      ;;
    --version|--arch)
      if [ $# -lt 2 ]; then
        echo "Error: $1 requires an argument" >&2
        exit 1
      fi
      EXTRA_ARGS+=("$1" "$2")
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

case "$FORMAT" in
  all|appimage|deb|rpm) ;;
  *)
    echo "Error: invalid --format '$FORMAT' (expected: all, appimage, deb, or rpm)" >&2
    exit 1
    ;;
esac

cd "$REPO_ROOT"

if ! command -v cargo >/dev/null 2>&1; then
  for candidate in "$HOME/.cargo/bin" "/opt/homebrew/opt/rustup/bin" "/usr/local/opt/rustup/bin"; do
    if [ -x "$candidate/cargo" ]; then
      export PATH="$candidate:$PATH"
      break
    fi
  done
fi

cargo build --release --workspace

COMMON_ARGS=(--out-dir "$OUT_DIR")
if [ ${#EXTRA_ARGS[@]} -gt 0 ]; then
  COMMON_ARGS+=("${EXTRA_ARGS[@]}")
fi

if [ "$FORMAT" = "appimage" ]; then
  "$SCRIPT_DIR/package-linux-appimage.sh" "${COMMON_ARGS[@]}"
  exit 0
elif [ "$FORMAT" = "deb" ]; then
  "$SCRIPT_DIR/package-linux-deb.sh" "${COMMON_ARGS[@]}"
  exit 0
elif [ "$FORMAT" = "rpm" ]; then
  "$SCRIPT_DIR/package-linux-rpm.sh" "${COMMON_ARGS[@]}"
  exit 0
fi

built_count=0

if [ -n "${APPIMAGETOOL:-}" ] || command -v appimagetool >/dev/null 2>&1; then
  "$SCRIPT_DIR/package-linux-appimage.sh" "${COMMON_ARGS[@]}"
  built_count=$((built_count + 1))
else
  echo "Skipping AppImage: appimagetool not found in PATH or APPIMAGETOOL."
fi

if command -v dpkg-deb >/dev/null 2>&1; then
  "$SCRIPT_DIR/package-linux-deb.sh" "${COMMON_ARGS[@]}"
  built_count=$((built_count + 1))
else
  echo "Skipping .deb: dpkg-deb not found in PATH."
fi

if command -v rpmbuild >/dev/null 2>&1; then
  "$SCRIPT_DIR/package-linux-rpm.sh" "${COMMON_ARGS[@]}"
  built_count=$((built_count + 1))
else
  echo "Skipping .rpm: rpmbuild not found in PATH."
fi

if [ "$built_count" -eq 0 ]; then
  echo "Error: no Linux packaging tools found (appimagetool, dpkg-deb, or rpmbuild)." >&2
  exit 1
fi
