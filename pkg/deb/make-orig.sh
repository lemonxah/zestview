#!/bin/bash
set -euo pipefail

usage() {
    echo "usage: pkg/deb/make-orig.sh --out DIRECTORY [--ref GIT_REF]" >&2
    exit 1
}

main() {
    cd "$(dirname "$0")/../.."
    VERSION=$(grep '^version' Cargo.toml | head -1 | sed 's/.*"\(.*\)".*/\1/')
    DEBIAN_VERSION="${VERSION/-/\~}"
    OUT="" REF="v$VERSION"
    while [ $# -gt 0 ]; do
        case "$1" in
            --out) OUT="${2:?}"; shift 2 ;;
            --ref) REF="${2:?}"; shift 2 ;;
            *) usage ;;
        esac
    done
    [ -n "$OUT" ] || usage

    mkdir -p "$OUT"
    ORIG="$(cd "$OUT" && pwd)/zestview_$DEBIAN_VERSION.orig.tar.xz"
    if [ -f "$ORIG" ]; then
        echo "$ORIG"
        return
    fi

    WORK=$(mktemp -d)
    trap 'rm -rf "$WORK"' EXIT
    SRC="zestview-$DEBIAN_VERSION"
    echo "Packing $REF with its crates..." >&2
    git archive --prefix="$SRC/" "$REF" | tar -x -C "$WORK"
    rm -rf "$WORK/$SRC/pkg/deb/debian"
    if ! (cd "$WORK/$SRC" && cargo vendor --locked vendor > vendor.toml 2> "$WORK/log" && [ -s vendor.toml ]); then
        cat "$WORK/log" >&2
        echo "cargo vendor failed" >&2
        exit 1
    fi
    python3 - "$WORK/$SRC/vendor" <<'PY'
import json, pathlib, sys
for checksum in pathlib.Path(sys.argv[1]).glob("*/.cargo-checksum.json"):
    data = json.loads(checksum.read_text())
    for name in [name for name in data["files"] if name.endswith(".orig")]:
        del data["files"][name]
        (checksum.parent / name).unlink(missing_ok=True)
    checksum.write_text(json.dumps(data, separators=(",", ":")))
PY
    tar -C "$WORK" --sort=name --mtime='2026-01-01 00:00:00' --owner=0 --group=0 --numeric-owner \
        -c "$SRC" | xz -T4 > "$ORIG.tmp"
    mv "$ORIG.tmp" "$ORIG"
    echo "$ORIG"
}

main "$@"; exit
