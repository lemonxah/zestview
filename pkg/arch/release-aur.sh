#!/bin/bash
set -euo pipefail

AUR="${ZESTVIEW_AUR:-ssh://aur@aur.archlinux.org/zestview.git}"
REPO="lemonxah/zestview"

die() {
    echo "error: $*" >&2
    exit 1
}

main() {
    PUSH=1 BUILD=
    for arg in "$@"; do
        case "$arg" in
            --no-push) PUSH= ;;
            --build) BUILD=1 ;;
            *) echo "usage: just aur [--build] [--no-push]" >&2; exit 1 ;;
        esac
    done
    cd "$(dirname "$0")/../.."
    for tool in curl gh git makepkg; do
        command -v "$tool" >/dev/null || die "$tool is not installed"
    done
    VERSION=$(grep '^version' Cargo.toml | head -1 | sed 's/.*"\(.*\)".*/\1/')
    [[ "$VERSION" != *-* ]] || die "$VERSION is a pre-release, the AUR only gets stable versions"
    gh release view "v$VERSION" --repo "$REPO" >/dev/null 2>&1 || die "v$VERSION is not published on GitHub yet"

    WORK=$(mktemp -d)
    trap 'rm -rf "$WORK"' EXIT
    git clone --quiet "$AUR" "$WORK/aur"
    cp pkg/arch/zestview/PKGBUILD "$WORK/aur/PKGBUILD"
    curl -fsSL --retry 5 -o "$WORK/aur/zestview-$VERSION.tar.gz" "https://github.com/$REPO/archive/refs/tags/v$VERSION.tar.gz"
    SUM=$(sha256sum "$WORK/aur/zestview-$VERSION.tar.gz" | cut -d' ' -f1)
    sed -i "s/^sha256sums=.*/sha256sums=('$SUM')/" "$WORK/aur/PKGBUILD"

    cd "$WORK/aur"
    grep -qx "pkgver=$VERSION" PKGBUILD || die "the PKGBUILD is not at $VERSION"
    makepkg --verifysource --nodeps
    [ -z "$BUILD" ] || makepkg --force --noconfirm
    makepkg --printsrcinfo > .SRCINFO
    git add PKGBUILD .SRCINFO
    if git diff --cached --quiet; then
        echo "The AUR already has $VERSION"
        exit 0
    fi
    git diff --cached --stat
    if [ -z "$PUSH" ]; then
        cat .SRCINFO
        echo "Nothing was pushed."
        exit 0
    fi
    git -c user.name=lemonxah -c user.email=lemonxah@users.noreply.github.com -c commit.gpgsign=false \
        commit --quiet --message "Update to $VERSION"
    git push --quiet origin HEAD:master
    echo "The AUR now has $VERSION: https://aur.archlinux.org/packages/zestview"
}

main "$@"; exit
