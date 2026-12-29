#!/bin/bash
set -euo pipefail

cd "$(dirname "$0")/.."
[ $# -gt 0 ] || { echo "usage: pkg/try.sh IMAGE..." >&2; exit 1; }
ENGINE=$(command -v podman || command -v docker || true)
[ -n "$ENGINE" ] || { echo "podman or docker is required" >&2; exit 1; }

inside() {
    set -Eeuo pipefail
    trap 'echo "FAILED on $IMAGE: $BASH_COMMAND" >&2' ERR
    export DEBIAN_FRONTEND=noninteractive
    . /etc/os-release
    shopt -s nullglob
    add() {
        if [ "$ID" = fedora ]; then
            dnf install -y -q --setopt=install_weak_deps=False "$@" >/dev/null
        else
            apt-get update -qq
            apt-get install -y -qq --no-install-recommends "$@" >/dev/null 2>&1
        fi
    }
    libraries() {
        for library in libEGL.so.1 libvulkan.so.1 libwayland-client.so.0 libX11.so.6 libX11-xcb.so.1 libXcursor.so.1 libXi.so.6 libxkbcommon.so.0 libxkbcommon-x11.so.0; do
            ldconfig -p | grep -F "$library " >/dev/null
        done
    }
    display() {
        [ -z "${DISPLAY:-}" ] || return 0
        if [ "$ID" = fedora ]; then
            add xorg-x11-server-Xvfb mesa-vulkan-drivers
        else
            add xvfb mesa-vulkan-drivers
        fi
        Xvfb :7 -screen 0 1280x800x24 >/dev/null 2>&1 &
        for _ in {1..50}; do
            [ ! -S /tmp/.X11-unix/X7 ] || break
            sleep 0.1
        done
        [ -S /tmp/.X11-unix/X7 ]
        export DISPLAY=:7
    }
    starts() {
        display
        code=0
        timeout 6 "$@" > /tmp/output 2>&1 || code=$?
        [ "$code" = 124 ] || { cat /tmp/output >&2; false; }
        echo "OK $KIND on $IMAGE"
    }
    tried=
    release="$ID${VERSION_ID%%.*}"
    [ "$ID" != ubuntu ] || release=ubuntu24.04
    deb=(/packages/*"-${release}"_*.deb)
    if [ "$ID" != fedora ] && [ ${#deb[@]} -gt 0 ] && [ -n "$NATIVE" ]; then
        KIND=deb
        add "${deb[0]}"
        libraries
        [ -s /usr/share/applications/zestview.desktop ]
        starts zestview
        tried=1
    fi
    rpm=(/packages/*.rpm)
    if [ "$ID" = fedora ] && [ ${#rpm[@]} -gt 0 ]; then
        KIND=rpm
        add "${rpm[0]}"
        libraries
        [ -s /usr/share/applications/zestview.desktop ]
        starts zestview
        tried=1
    fi
    export HOME=/tmp/home
    mkdir -p "$HOME"
    image=(/packages/*.AppImage)
    if [ ${#image[@]} -gt 0 ]; then
        KIND=AppImage
        cp "${image[0]}" /tmp/zestview.AppImage
        chmod +x /tmp/zestview.AppImage
        APPIMAGE_EXTRACT_AND_RUN=1 starts /tmp/zestview.AppImage
        tried=1
    fi
    tarball=(/packages/*.tar.xz)
    if [ ${#tarball[@]} -gt 0 ]; then
        KIND=tarball
        if [ "$ID" = fedora ]; then
            add xz libxkbcommon-x11 libXcursor libXi libX11-xcb vulkan-loader
        else
            add xz-utils libxkbcommon-x11-0 libxcursor1 libxi6 libx11-xcb1 libvulkan1
        fi
        mkdir -p /tmp/tree
        tar -xJf "${tarball[0]}" -C /tmp/tree
        /tmp/tree/*/install.sh
        [ -s "$HOME/.local/share/applications/zestview.desktop" ]
        starts "$HOME/.local/bin/zestview"
        tried=1
    fi
    [ -n "$tried" ] || { echo "no package for $IMAGE in target/packages" >&2; exit 1; }
}

for image in "$@"; do
    case "$image" in
        ubuntu:22*) native= ;;
        *) native=1 ;;
    esac
    "$ENGINE" run --rm -v "$PWD/target/packages:/packages:ro,Z" -e "IMAGE=$image" -e "NATIVE=$native" \
        "$image" bash -c "$(declare -f inside); inside"
done
