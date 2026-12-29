# ZestView

Image viewer for Linux. It draws on the GPU and shows HDR images on HDR screens.

```sh
zestview [FILE | FOLDER]...
```

With one file it also shows the other images in the folder of the file. With several files it shows only those files.

## Formats

| Kind | Formats |
|---|---|
| Images | PNG, JPEG, WebP, BMP, ICO, TIFF, TGA, DDS, PNM, QOI, farbfeld, Radiance HDR, OpenEXR, HEIC, AVIF, JPEG XL, JPEG 2000 |
| Animations | GIF, APNG, WebP, AVIF, HEIC sequences, JPEG XL |
| Vector | SVG, drawn again at the zoom level |
| Layered | PSD and PSB, only the merged image |
| Camera RAW | CR2, CR3, NEF, ARW, RAF, DNG, ORF, RW2, PEF, SRW and others |

- ICC profiles, CICP tags and EXIF orientation are applied.
- HDR images with PQ, HLG or linear data, and gain maps (Ultra HDR, Apple HDR, ISO 21496-1) are shown in HDR on an HDR screen. On an SDR screen they are tone mapped to SDR.
- A camera RAW file is shown with its embedded preview if the preview is nearly as large as the image. Other RAW files are developed with an automatic brightness, so they can differ from the camera's own JPEG.

## Keys

| Key | Action |
|---|---|
| Right, Page Down / Left, Page Up | Next / previous image |
| Home / End | First / last image |
| Wheel, `+` / `-` | Zoom |
| `F` or `0` / `1` | Fit the window / actual size |
| `K` | Keep the zoom between images |
| `R` / Shift+`R` | Rotate right / left |
| `X` / `Y` | Flip horizontally / vertically |
| `S` | Slideshow |
| Space, `,` and `.` | Pause an animation, previous and next frame |
| `B` / `E` / `I` / `T` | Thumbnails / details / info / bars |
| F11 | Fullscreen |
| F2 | Rename |
| Delete / Ctrl+`Z` | Move to the trash / undo |
| Ctrl+`C` / Ctrl+Shift+`C` | Copy the image / the path |
| Ctrl+`O` / Ctrl+Shift+`O` | Open files / a folder |
| `H` | Change the output: SDR, scRGB or PQ |
| `[` / `]` | Lower / raise the brightness of SDR white on an HDR screen |
| Esc | Close the dialog, menu, slideshow, fullscreen or window |
| `Q` | Quit |

On a touchpad two fingers move the image, and a pinch or Ctrl with two fingers zooms. Files can be dropped on the window.

Rotating and flipping change only the view, not the file, and are forgotten when the program closes. A copied image is lost when the program closes, unless a clipboard manager runs.

## Settings

The settings are in `~/.config/zestview/config.toml`. The program writes the file when a setting changes. These have no control in the window:

| Setting | Meaning |
|---|---|
| `slideshow_seconds` | Time for each image, default 5 |
| `peak_nits` | Peak brightness of the screen. If it is set, brighter highlights are tone mapped to it. If not, the compositor or the screen handles them. |

`ZESTVIEW_OUTPUT` (`sdr`, `scrgb` or `pq`) and `ZESTVIEW_WHITE_NITS` override the settings for one run.

## Install

| System | Package |
|---|---|
| Ubuntu 24.04 and 26.04 | `sudo add-apt-repository ppa:lemonxah/tools && sudo apt install zestview` |
| Ubuntu 24.04 and newer, without the PPA | `zestview_VERSION-ubuntu24.04_amd64.deb` |
| Debian 12 | `zestview_VERSION-debian12_amd64.deb` |
| Debian 13 | `zestview_VERSION-debian13_amd64.deb` |
| Fedora | `zestview-VERSION-1.fcNN.x86_64.rpm` |
| Other distributions | `zestview-VERSION-x86_64.AppImage`, or `zestview-VERSION-linux-x86_64.tar.xz` with `install.sh`, which copies the program to `~/.local` |

The files are on the [releases page](https://github.com/lemonxah/zestview/releases). The AppImage and the archive need glibc 2.35 or newer. All packages are for x86_64.

## Build

Rust 1.97 or newer, `pkg-config` and libheif 1.23 or newer are needed.

```sh
cargo build --release --locked
```

If the distribution has an older libheif, add `--features embedded-libheif`. That builds libheif from source and needs CMake, a C++ compiler, and the development files of libde265 and dav1d.

`just install` builds the program and installs it to `/usr`. `just packages` builds all packages in containers with podman or docker.

`--no-default-features` leaves out camera RAW and its decoder [rawler](https://github.com/dnglab/dnglab), which has the LGPL-2.1 license.

`just test` runs the tests. The drawing tests are skipped if there is no GPU driver. With `ZESTVIEW_REQUIRE_GPU=1` they fail instead.

## License

[MIT](LICENSE). The camera RAW decoder rawler, which is part of the default build, has the LGPL-2.1 license.
