version := `grep '^version' Cargo.toml | head -1 | sed 's/.*"\(.*\)"/\1/'`

[doc("Show current version")]
current:
    @echo "{{version}}"

[doc("Run all tests")]
test:
    cargo test --workspace

[doc("Build release binary")]
build:
    cargo build --release

[doc("Build and install locally")]
install: build
    sudo install -Dm755 target/release/zestview /usr/bin/zestview
    sudo install -Dm644 zestview.desktop /usr/share/applications/zestview.desktop
    -sudo update-desktop-database -q /usr/share/applications
    @echo "Installed"

[doc("Make zestview the default app for every image type it supports")]
set-default:
    #!/usr/bin/env bash
    set -euo pipefail
    mimes=$(grep '^MimeType=' zestview.desktop | cut -d= -f2 | tr ';' ' ')
    xdg-mime default zestview.desktop $mimes
    echo "zestview is now the default for: $mimes"

[doc("Remove the installed binary and desktop entry")]
uninstall:
    sudo rm -f /usr/bin/zestview /usr/share/applications/zestview.desktop
    -sudo update-desktop-database -q /usr/share/applications
    @echo "Uninstalled"

[doc("Build the packages for every distribution in containers: target/packages")]
packages:
    pkg/build-all.sh

[doc("Release a version. GitHub builds the packages: just release [--alpha | --beta] [VERSION] [--dry-run]")]
release *args:
    @pkg/release.sh {{ args }}

[doc("Upload the released version to the Ubuntu PPA: just ppa [--rev N] [--no-upload] [--dry-run]")]
ppa *args:
    @pkg/deb/release-ppa.sh {{ args }}

[doc("Push the released version to the AUR. just release does it for stable versions once the package is there: just aur [--build] [--no-push]")]
aur *args:
    @pkg/arch/release-aur.sh {{ args }}
