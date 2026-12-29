#!/bin/bash
set -euo pipefail

main() {
    IMAGE="${1:-ubuntu:24.04}"
    REF="${2:-HEAD}"
    cd "$(dirname "$0")/../.."
    ENGINE=$(command -v podman || command -v docker || true)
    [ -n "$ENGINE" ] || { echo "podman or docker is required" >&2; exit 1; }
    VERSION=$(grep '^version' Cargo.toml | head -1 | sed 's/.*"\(.*\)".*/\1/')
    DEBIAN_VERSION="${VERSION/-/\~}"
    SLUG="${IMAGE//[:\/]/-}"
    WORK="$PWD/target/source-test-$SLUG"
    TAG="zestview-source-test:$SLUG"

    CONTEXT=$(mktemp -d)
    trap 'rm -rf "$CONTEXT"' EXIT
    cp pkg/deb/debian/control "$CONTEXT/control"
    "$ENGINE" build --build-arg "BASE=$IMAGE" -t "$TAG" -f "$PWD/pkg/deb/Containerfile.source" "$CONTEXT"

    rm -rf "$WORK"
    mkdir -p "$WORK"
    ORIG=$(pkg/deb/make-orig.sh --out "$WORK" --ref "$REF")
    SRC="zestview-$DEBIAN_VERSION"
    tar -C "$WORK" -xJf "$ORIG"
    cp -r pkg/deb/debian "$WORK/$SRC/debian"
    printf 'zestview (%s-1) unstable; urgency=medium\n\n  * Release %s.\n\n -- lemonxah <1177450+lemonxah@users.noreply.github.com>  %s\n' \
        "$DEBIAN_VERSION" "$VERSION" "$(date -R)" > "$WORK/$SRC/debian/changelog"

    USER_ARGS=()
    [[ "$ENGINE" == *docker ]] && USER_ARGS=(--user "$(id -u):$(id -g)" -e HOME=/work)
    "$ENGINE" run --rm --network none "${USER_ARGS[@]}" -v "$WORK:/work:Z" -w "/work/$SRC" "$TAG" dpkg-buildpackage -us -uc
    ls -1 "$WORK"/*.deb
}

main "$@"; exit
