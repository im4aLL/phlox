#!/usr/bin/env bash
# Builds a Linux .rpm package installing phlox, phloxd, and phlox-shim into /usr/bin/.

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
Usage: package-linux-rpm.sh [options]

Options:
  --bin-dir <dir>   Directory containing phlox, phloxd, phlox-shim (default: target/release)
  --out-dir <dir>   Output directory for .rpm package (default: dist)
  --version <ver>   Package version string (default: read from Cargo.toml)
  --arch <arch>     Target arch: x86_64 or aarch64 (default: host arch)
  -h, --help        Show this help message
EOF
}

# Reads the workspace package version from Cargo.toml.
read_cargo_version() {
  sed -n '/^\[workspace\.package\]/,/^\[/s/^version *= *"\([^"]*\)".*/\1/p' "$REPO_ROOT/Cargo.toml" | head -n 1
}

# Maps common architecture names to RPM architecture names.
to_rpm_arch() {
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
# RPM Version field does not allow hyphens; replace any pre-release hyphen with tilde.
RPM_VERSION="${VERSION//-/\~}"

if [ -z "$RPM_VERSION" ]; then
  echo "Error: could not determine version from Cargo.toml; pass --version" >&2
  exit 1
fi

if [ -z "$ARCH" ]; then
  RPM_ARCH="$(to_rpm_arch "$(uname -m)")"
else
  RPM_ARCH="$(to_rpm_arch "$ARCH")"
fi

if ! command -v rpmbuild >/dev/null 2>&1; then
  echo "Error: rpmbuild is required to build .rpm packages (install the 'rpm' package)." >&2
  exit 1
fi

BIN_DIR_ABS="$(cd "$BIN_DIR" && pwd)"
for bin in phlox phloxd phlox-shim; do
  if [ ! -x "$BIN_DIR_ABS/$bin" ]; then
    echo "Error: missing executable binary: $BIN_DIR_ABS/$bin" >&2
    exit 1
  fi
done

mkdir -p "$OUT_DIR"

RPM_TOPDIR="$(mktemp -d)"
trap 'rm -rf "$RPM_TOPDIR"' EXIT
mkdir -p "$RPM_TOPDIR"/{BUILD,BUILDROOT,RPMS,SOURCES,SPECS,SRPMS}

rpmbuild -bb \
  --target "$RPM_ARCH" \
  --define "_topdir $RPM_TOPDIR" \
  --define "_phlox_version $RPM_VERSION" \
  --define "_phlox_bin_dir $BIN_DIR_ABS" \
  --define "_phlox_repo_root $REPO_ROOT" \
  "$REPO_ROOT/packaging/linux/phlox.spec"

RPM_FILE="$(find "$RPM_TOPDIR/RPMS" -name '*.rpm' -type f | head -n 1)"
if [ -z "$RPM_FILE" ]; then
  echo "Error: rpmbuild succeeded but no .rpm file was found under $RPM_TOPDIR/RPMS" >&2
  exit 1
fi

OUT_FILE="$OUT_DIR/$(basename "$RPM_FILE")"
cp "$RPM_FILE" "$OUT_FILE"
echo "Built RPM package: $OUT_FILE"
