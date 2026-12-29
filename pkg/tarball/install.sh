#!/bin/bash
set -euo pipefail

cd "$(dirname "$0")"
BIN="$HOME/.local/bin"
SHARE="${XDG_DATA_HOME:-$HOME/.local/share}"
LIB="$HOME/.local/lib/zestview"
mkdir -p "$BIN" "$LIB" "$SHARE/applications"

cp -r --remove-destination bin/. "$BIN/"
cp -r --remove-destination lib/zestview/. "$LIB/"
sed "s|^Exec=\(.*\)|Exec=\"$BIN/\1\"|; s|^TryExec=\(.*\)|TryExec=$BIN/\1|" \
    share/applications/zestview.desktop > "$SHARE/applications/zestview.desktop"

echo "zestview is in $BIN"
