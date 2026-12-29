#!/bin/bash
set -euo pipefail

USAGE="usage: pkg/stage.sh DESTINATION [RELEASE_DIR]"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DEST="${1:?$USAGE}"
BUILD="${2:-$ROOT/target/release}"

install -Dm755 "$BUILD/zestview" "$DEST/bin/zestview"
install -Dm644 "$ROOT/zestview.desktop" "$DEST/share/applications/zestview.desktop"
install -Dm644 "$ROOT/README.md" "$DEST/share/doc/zestview/README.md"
