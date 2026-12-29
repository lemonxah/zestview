#!/bin/bash
set -euo pipefail

usage() {
    echo "usage: just release [--alpha | --beta] [VERSION] [--dry-run]" >&2
    exit 1
}

fail() {
    echo "$1" >&2
    exit 1
}

tagged() {
    git rev-parse --quiet --verify "refs/tags/v$1" >/dev/null
}

main() {
    CHANNEL=stable
    BASE=
    DRY=
    for arg in "$@"; do
        case "$arg" in
            --alpha | --beta) [ "$CHANNEL" = stable ] || usage; CHANNEL="${arg#--}" ;;
            --dry-run) DRY=1 ;;
            *) [[ "$arg" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ && -z "$BASE" ]] || usage; BASE="$arg" ;;
        esac
    done
    cd "$(dirname "$0")/.."
    git fetch --quiet --tags origin

    if [ -z "$BASE" ]; then
        BASE=$(grep '^version' Cargo.toml | head -1 | sed 's/.*"\(.*\)".*/\1/; s/-.*//')
        while tagged "$BASE"; do
            BASE="${BASE%.*}.$((${BASE##*.} + 1))"
        done
    fi
    tagged "$BASE" && fail "$BASE is already released"

    if [ "$CHANNEL" = stable ]; then
        VERSION="$BASE"
    else
        if [ "$CHANNEL" = alpha ] && [ -n "$(git tag --list "v$BASE-beta*")" ]; then
            fail "$BASE already has a beta, so an alpha would count as older. Use --beta, or give a new version."
        fi
        VERSION="$BASE-$CHANNEL"
        COUNT=2
        while tagged "$VERSION"; do
            VERSION="$BASE-$CHANNEL.$COUNT"
            COUNT=$((COUNT + 1))
        done
    fi
    TAG="v$VERSION"

    echo "Next release: $TAG"
    [ -z "$DRY" ] || exit 0

    [ -f LICENSE ] || fail "add a LICENSE file first"
    [ "$(git branch --show-current)" = main ] || fail "switch to main first"
    [ -z "$(git status --porcelain)" ] || fail "commit or stash your changes first"
    git merge-base --is-ancestor origin/main HEAD || fail "GitHub has newer commits, run git pull --rebase first"

    AUR=
    if [ "$CHANNEL" = stable ]; then
        AUR=$(GIT_SSH_COMMAND="ssh -o BatchMode=yes" git ls-remote ssh://aur@aur.archlinux.org/zestview.git 2>/dev/null) \
            || fail "cannot log in to the AUR over SSH"
    fi
    if [ -n "$AUR" ]; then
        command -v makepkg >/dev/null || fail "makepkg is needed to update the AUR"
        gh auth status >/dev/null 2>&1 || fail "log in with gh auth login first"
    fi

    pkg/set-version.sh "$VERSION"
    if ! git diff --quiet; then
        git commit --quiet --all --message "Release $VERSION"
    fi
    git tag --annotate "$TAG" --message "zestview $VERSION"
    git push --atomic origin main "$TAG"
    echo "$TAG is pushed. GitHub Actions now tests it, builds the packages and publishes the release: https://github.com/lemonxah/zestview/actions"
    [ "$CHANNEL" = stable ] || exit 0
    if [ -z "$AUR" ]; then
        echo "zestview is not in the AUR. To add it, run just aur once the release is published."
        exit 0
    fi

    echo "Waiting for the release before updating the AUR. If you stop here, run just aur once it is published."
    RUN=
    for _ in {1..30}; do
        RUN=$(gh run list --repo lemonxah/zestview --workflow release.yml --branch "$TAG" --limit 1 --json databaseId --jq '.[].databaseId' || true)
        [ -z "$RUN" ] || break
        sleep 5
    done
    [ -n "$RUN" ] || fail "no release run found for $TAG. Run just aur once it is published."
    gh run watch "$RUN" --repo lemonxah/zestview --interval 30 --exit-status >/dev/null \
        || fail "the release run did not succeed or could not be followed, so the AUR was not updated. Run just aur once $TAG is published."
    pkg/arch/release-aur.sh
}

main "$@"; exit
