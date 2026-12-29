#!/bin/bash
set -euo pipefail

KIND="${1:?usage: pkg/container.sh KIND IMAGE COMMAND...}"
IMAGE="${2:?}"
shift 2
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
ENGINE=$(command -v podman || command -v docker || true)
[ -n "$ENGINE" ] || { echo "podman or docker is required" >&2; exit 1; }
SLUG="${IMAGE//[:\/]/-}"
TAG="zestview-$KIND-build:$SLUG"
"$ENGINE" build --build-arg "BASE=$IMAGE" -t "$TAG" -f "$ROOT/pkg/$KIND/Containerfile" "$ROOT/pkg/$KIND"
USER_ARGS=()
[[ "$ENGINE" == *docker ]] && USER_ARGS=(--user "$(id -u):$(id -g)" -e HOME=/tmp)
exec "$ENGINE" run --rm "${USER_ARGS[@]}" \
    -v "$ROOT:/src:Z" -w /src \
    -e ZESTVIEW_INNER=1 \
    -e "SUFFIX=${IMAGE//[:\/]/}" \
    -e "CARGO_TARGET_DIR=/src/target/$KIND-$SLUG" \
    -e "CARGO_HOME=/src/target/$KIND-$SLUG/cargo-home" \
    "$TAG" "$@"
