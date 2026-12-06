#!/usr/bin/env bash
# Builds the release workspace and packages a macOS .app and .dmg into phlox-dist/.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
OUT_DIR="$REPO_ROOT/phlox-dist"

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
"$SCRIPT_DIR/package-macos.sh" --out-dir "$OUT_DIR" "$@"
