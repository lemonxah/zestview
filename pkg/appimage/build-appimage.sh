#!/bin/bash
set -euo pipefail

cd "$(dirname "$0")/../.."
[ "${ZESTVIEW_INNER:-}" = 1 ] || exec pkg/container.sh appimage "${1:-ubuntu:22.04}" pkg/appimage/build-appimage.sh

VERSION=$(grep '^version' Cargo.toml | head -1 | sed 's/.*"\(.*\)".*/\1/')
APPDIR="$CARGO_TARGET_DIR/AppDir"
OUT="$PWD/target/packages"
NAME="zestview-$VERSION-x86_64.AppImage"

export RUSTFLAGS='-Clink-arg=-Wl,-rpath,$ORIGIN/../lib/zestview'
cargo build --release --locked --features embedded-libheif
rm -rf "$APPDIR"
mkdir -p "$OUT"
pkg/stage.sh "$APPDIR/usr" "$CARGO_TARGET_DIR/release"
SYSTEM="/usr/lib/$(gcc -print-multiarch)"
for lib in libaom.so.3 libde265.so.0; do
    install -Dm644 "$SYSTEM/$lib" "$APPDIR/usr/lib/zestview/$lib"
    package=$(dpkg-query -S "$SYSTEM/$lib" | cut -d: -f1)
    install -Dm644 "/usr/share/doc/$package/copyright" "$APPDIR/usr/share/doc/zestview/$package.copyright"
done
pkg/tarball/build-tarball.sh "$APPDIR/usr" "$VERSION"

for lib in libxkbcommon.so.0 libxkbcommon-x11.so.0 libxcb-xkb.so.1 libX11-xcb.so.1 libXcursor.so.1 libXrender.so.1 libXfixes.so.3 libXi.so.6 libwayland-client.so.0; do
    install -Dm644 "$SYSTEM/$lib" "$APPDIR/usr/lib/fallback/$lib/$lib"
done
for package in libxkbcommon0 libxkbcommon-x11-0 libxcb-xkb1 libx11-xcb1 libxcursor1 libxrender1 libxfixes3 libxi6 libwayland-client0; do
    install -Dm644 "/usr/share/doc/$package/copyright" "$APPDIR/usr/share/doc/$package/copyright"
done

install -Dm644 LICENSE "$APPDIR/usr/share/doc/zestview/LICENSE"
install -m755 pkg/appimage/AppRun "$APPDIR/AppRun"
sed 's/^Icon=.*/Icon=zestview/' zestview.desktop > "$APPDIR/zestview.desktop"
rsvg-convert -w 256 -h 256 pkg/appimage/icon.svg -o "$APPDIR/zestview.png"
cp "$APPDIR/zestview.png" "$APPDIR/.DirIcon"

cd "$OUT"
rm -f "$NAME" "$NAME.zsync"
ARCH=x86_64 VERSION="$VERSION" appimagetool --runtime-file /opt/runtime-x86_64 "$APPDIR" "$NAME"
