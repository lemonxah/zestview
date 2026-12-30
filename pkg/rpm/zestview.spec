%global debug_package %{nil}
%{!?cargo_target:%global cargo_target target}

Name:           zestview
Version:        0.1.3
Release:        1%{?dist}
Summary:        Image viewer with HDR output

License:        MIT
URL:            https://github.com/lemonxah/zestview
Source0:        %{name}-%{version}.tar.gz

BuildRequires:  rust >= 1.97
BuildRequires:  cargo >= 1.97
BuildRequires:  gcc
BuildRequires:  pkgconfig(libheif) >= 1.23

Requires:       libX11
Requires:       libX11-xcb
Requires:       libXcursor
Requires:       libXi
Requires:       libglvnd-egl
Requires:       libwayland-client
Requires:       libxkbcommon
Requires:       libxkbcommon-x11
Requires:       vulkan-loader
Recommends:     mesa-vulkan-drivers
Recommends:     xdg-desktop-portal

%description
Shows PNG, JPEG, GIF, WebP, TIFF, OpenEXR, SVG, HEIC, AVIF, JPEG XL, PSD,
camera RAW and other images, plays animations, and shows HDR images on HDR
screens.

%prep
%autosetup -n %{name}-%{version}

%build
export CARGO_TARGET_DIR=%{cargo_target}
export RUSTFLAGS="${RUSTFLAGS/-Cdebuginfo=2/-Cdebuginfo=0}"
cargo build --release --locked

%install
pkg/stage.sh %{buildroot}%{_prefix} %{cargo_target}/release

%files
%license LICENSE
%{_docdir}/zestview
%{_bindir}/zestview
%{_datadir}/applications/zestview.desktop
