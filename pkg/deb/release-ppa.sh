#!/bin/bash
set -euo pipefail

KEY="${ZESTVIEW_GPG_KEY:-12F24433CE578B2C8195286A042673C3B3528E1D}"
PPA="${ZESTVIEW_PPA:-ppa:lemonxah/tools}"
UPLOAD_IMAGE="ubuntu:26.04"

usage() {
    cat <<'EOT'
Build, sign and upload the released version to the Launchpad PPA.

usage: just ppa [--rev N] [--force] [--no-upload] [--dry-run] [SERIES...]

  --rev N       Package revision, default 1. Use the next number to upload the
                same version again after Launchpad accepted a broken package.
  --force       Upload again after Launchpad rejected an upload.
  --no-upload   Only build, sign and verify.
  --dry-run     Show what would be uploaded and change nothing.
  SERIES        Ubuntu series, default: noble resolute

ZESTVIEW_GPG_KEY and ZESTVIEW_PPA override the key and the PPA.
EOT
}

die() {
    echo "error: $*" >&2
    exit 1
}

main() {
    REV=1 FORCE="" UPLOAD=1 DRY="" SERIES=()
    while [ $# -gt 0 ]; do
        case "$1" in
            --rev) REV="${2:?}"; shift 2 ;;
            --force) FORCE=--force; shift ;;
            --no-upload) UPLOAD=""; shift ;;
            --dry-run) DRY=1; shift ;;
            -h | --help) usage; exit 0 ;;
            -*) usage >&2; exit 1 ;;
            *) SERIES+=("$1"); shift ;;
        esac
    done
    [ ${#SERIES[@]} -gt 0 ] || SERIES=(noble resolute)
    [[ "$REV" =~ ^[1-9][0-9]*$ ]] || die "--rev needs a number"

    cd "$(dirname "$0")/../.."
    OUT="$PWD/pkg/deb/ppa"
    VERSION=$(grep '^version' Cargo.toml | head -1 | sed 's/.*"\(.*\)".*/\1/')
    DEBIAN_VERSION="${VERSION/-/\~}"

    CHANGES=()
    for series in "${SERIES[@]}"; do
        CHANGES+=("zestview_$DEBIAN_VERSION-0ppa$REV~${series}_source.changes")
    done
    echo "zestview $VERSION, revision $REV -> $PPA for ${SERIES[*]}"

    for tool in cargo dpkg-buildpackage git gpg python3 xz; do
        command -v "$tool" >/dev/null || die "$tool is not installed"
    done
    [ -z "$UPLOAD" ] || command -v podman >/dev/null || die "podman is needed for the upload"
    gpg --list-secret-keys "$KEY" >/dev/null 2>&1 || die "the secret key $KEY is not in your keyring"
    git rev-parse --quiet --verify "refs/tags/v$VERSION" >/dev/null || die "v$VERSION is not released yet, run just release first"
    git cat-file -e "v$VERSION:LICENSE" 2>/dev/null || die "v$VERSION has no LICENSE file"

    if [ -z "$FORCE" ]; then
        for changes in "${CHANGES[@]}"; do
            [ ! -f "$OUT/${changes%.changes}.ppa.upload" ] || die "$changes is already uploaded. Use --rev $((REV + 1)), or --force if Launchpad rejected it."
        done
    fi
    if [ -n "$DRY" ]; then
        printf 'would upload %s\n' "${CHANGES[@]}"
        exit 0
    fi

    ORIG=$(pkg/deb/make-orig.sh --out "$OUT")
    SRC="$OUT/zestview-$DEBIAN_VERSION"
    for series in "${SERIES[@]}"; do
        echo "=== $series"
        rm -rf "$SRC"
        tar -C "$OUT" -xJf "$ORIG"
        cp -r pkg/deb/debian "$SRC/debian"
        printf 'zestview (%s) %s; urgency=medium\n\n  * Release %s.\n\n -- lemonxah <1177450+lemonxah@users.noreply.github.com>  %s\n' \
            "$DEBIAN_VERSION-0ppa$REV~$series" "$series" "$VERSION" "$(date -R)" > "$SRC/debian/changelog"
        (cd "$SRC" && dpkg-buildpackage -S -sa -d -nc -k"$KEY")
        rm -rf "$SRC"
    done
    for changes in "${CHANGES[@]}"; do
        [[ "$(LC_ALL=C gpg --verify "$OUT/$changes" 2>&1)" == *"Good signature"* ]] || die "bad or missing signature on $changes"
        echo "signature OK: $changes"
    done
    if [ -z "$UPLOAD" ]; then
        echo "Built and signed in $OUT. Nothing was uploaded."
        exit 0
    fi

    podman run --rm --network=host -v "$OUT:/ppa:Z" "$UPLOAD_IMAGE" bash -c \
        "apt-get update -qq && apt-get install -y -qq dput >/dev/null 2>&1 && cd /ppa && dput -u $FORCE $PPA ${CHANGES[*]}"
    NAME="${PPA#ppa:}"
    echo "Uploaded. Launchpad emails you whether it accepted it, then builds it:"
    echo "https://launchpad.net/~${NAME%%/*}/+archive/ubuntu/${NAME##*/}/+packages"
}

main "$@"; exit
