#!/bin/bash
set -euo pipefail

cd "$(dirname "$0")/../.."
[ "${ZESTVIEW_INNER:-}" = 1 ] || exec pkg/container.sh deb "${1:-debian:13}" pkg/deb/build-deb.sh

VERSION=$(grep '^version' Cargo.toml | head -1 | sed 's/.*"\(.*\)".*/\1/')
FULL="${VERSION/-/\~}-$SUFFIX"
WORK="$CARGO_TARGET_DIR/package"
TREE="$WORK/zestview"
OUT="$PWD/target/packages"

rm -rf "$WORK"
mkdir -p "$TREE" "$OUT"
tar -c --exclude-vcs --exclude=./target --exclude=./pkg/deb/ppa . | tar -x -C "$TREE"
cp -r pkg/deb/debian "$TREE/debian"
printf 'zestview (%s) unstable; urgency=medium\n\n  * Release %s.\n\n -- lemonxah <1177450+lemonxah@users.noreply.github.com>  %s\n' \
    "$FULL" "$VERSION" "$(date -R)" > "$TREE/debian/changelog"
(cd "$TREE" && DEB_BUILD_OPTIONS=noautodbgsym dpkg-buildpackage -us -uc -b -d)
cp "$WORK"/*.deb "$OUT/"
