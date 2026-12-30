#!/bin/bash
set -euo pipefail

REPO="lemonxah/zestview"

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

runs() {
    gh run list --repo "$REPO" --workflow release.yml --branch "v$1" --limit 1 \
        --json databaseId,status,conclusion --jq ".[] | $2"
}

has_failed() {
    local published state
    published=$(gh release list --repo "$REPO" --limit 100 --json tagName --jq '.[].tagName') \
        || fail "cannot read the releases on GitHub, so it is not known if v$1 is published"
    ! grep -qxF "v$1" <<<"$published" || return 1
    state=$(runs "$1" '"\(.status) \(.conclusion)"') \
        || fail "cannot read the release runs on GitHub, so it is not known if v$1 failed"
    case "$state" in
        "completed success") return 1 ;;
        "completed "*) return 0 ;;
        "") fail "v$1 has a tag, but no release and no release run on GitHub. To skip it, give the next version: just release VERSION" ;;
        *) fail "the release of v$1 is still being built: https://github.com/$REPO/actions" ;;
    esac
}

taken() {
    tagged "$1" || return 1
    ! has_failed "$1"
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
    git fetch --quiet --tags --force origin

    if [ -z "$BASE" ]; then
        BASE=$(grep '^version' Cargo.toml | head -1 | sed 's/.*"\(.*\)".*/\1/; s/-.*//')
        while taken "$BASE"; do
            BASE="${BASE%.*}.$((${BASE##*.} + 1))"
        done
    elif taken "$BASE"; then
        fail "$BASE is already released"
    fi

    if [ "$CHANNEL" = stable ]; then
        VERSION="$BASE"
    else
        if [ "$CHANNEL" = alpha ] && [ -n "$(git tag --list "v$BASE-beta*")" ]; then
            fail "$BASE already has a beta, so an alpha would count as older. Use --beta, or give a new version."
        fi
        VERSION="$BASE-$CHANNEL"
        COUNT=2
        LAST=
        while tagged "$VERSION"; do
            LAST="$VERSION"
            VERSION="$BASE-$CHANNEL.$COUNT"
            COUNT=$((COUNT + 1))
        done
        if [ -n "$LAST" ] && has_failed "$LAST"; then
            VERSION="$LAST"
        fi
    fi
    TAG="v$VERSION"
    FAILED=$(git rev-parse --quiet --verify "refs/tags/$TAG" || true)
    FAILED_RUN=0
    if [ -n "$FAILED" ]; then
        FAILED_RUN=$(runs "$VERSION" .databaseId)
        echo "Next release: $TAG again, because its last release failed"
    else
        echo "Next release: $TAG"
    fi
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
    git tag --force --annotate "$TAG" --message "zestview $VERSION"
    if ! git push --atomic --force-with-lease="refs/tags/$TAG:$FAILED" origin main "refs/tags/$TAG"; then
        if [ -n "$FAILED" ]; then
            git update-ref "refs/tags/$TAG" "$FAILED"
        else
            git tag --delete "$TAG" >/dev/null
        fi
        fail "$TAG is not pushed and nothing is released"
    fi
    echo "$TAG is pushed. GitHub Actions now tests it, builds the packages and publishes the release: https://github.com/$REPO/actions"
    [ "$CHANNEL" = stable ] || exit 0
    if [ -z "$AUR" ]; then
        echo "zestview is not in the AUR. To add it, run just aur once the release is published."
        exit 0
    fi

    echo "Waiting for the release before updating the AUR. If you stop here, run just aur once it is published."
    RUN=
    for _ in {1..30}; do
        RUN=$(runs "$VERSION" "select(.databaseId > $FAILED_RUN) | .databaseId" || true)
        [ -z "$RUN" ] || break
        sleep 5
    done
    [ -n "$RUN" ] || fail "no release run found for $TAG. Run just aur once it is published."
    gh run watch "$RUN" --repo "$REPO" --interval 30 --exit-status >/dev/null \
        || fail "the release run did not succeed or could not be followed, so the AUR was not updated. If it failed, commit a fix and run just release again: it replaces $TAG. If $TAG is published, run just aur."
    pkg/arch/release-aur.sh
}

main "$@"; exit
