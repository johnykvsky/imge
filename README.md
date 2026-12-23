# imge `v0.0.8`

A fast, lightweight, and easy-to-use native image viewer and manipulation application for Linux (Manjaro, Arch, Ubuntu, Fedora, etc.) and macOS, built in **Rust** and inspired by IrfanView.

Designed for quick edits without unnecessary complexity: open, paste from clipboard, crop, resize, rotate, flip, and export to any popular image format. No layers, no heavy drawing tools, minimal memory footprint.

[![CI](https://github.com/johnykvsky/imge/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/johnykvsky/imge/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](LICENSE)
[![Rust 1.95+](https://img.shields.io/badge/rust-1.95%2B-orange)](Cargo.toml)
![Platforms: Linux and macOS](https://img.shields.io/badge/platform-Linux%20%7C%20macOS-lightgrey)

---

![Screenshot](imge.jpg)

---

## Features

- ⚡ **Fast Startup & Native Performance**: A single native binary (about 17 MB) whose window appears in about 0.1 s, with no CPU use while idle. See [Performance](#performance).
- 🖥️ **Fullscreen (`F11`)**: Shows just the image.
- 📋 **Paste from Clipboard (`Ctrl+V`)**: Instant paste from screenshots (`PrintScreen`), browsers, or other apps directly into an editable canvas, ready to save.
- 📐 **Smart Resize (`Ctrl+R`)**:
  - Pixel dimensions or percentage scale.
  - Linked aspect ratio lock/unlock.
  - High-quality resampling filters (Lanczos3, Catmull-Rom, Triangle/Bilinear, Nearest Neighbor).
- ✂️ **Rubber-Band Cropping**: Drag a selection box over the image and hit `Enter` or double-click to crop.
- 🔄 **Quick Transforms**:
  - Rotate 90° clockwise (`R`) or counter-clockwise (`L`).
  - Flip horizontal (`H`) or vertical (`V`).
- ⚡ **Lossless JPEG Transforms (`Shift+J`)**:
  - Rotate (90° CW, 180°, 90° CCW) and flip JPEG images directly in the DCT frequency domain without recompressing or losing quality.
  - Automatic EXIF orientation reset, optional `.bak` backup (existing backups are never replaced), a warning before edge pixels are affected, and overwrite or save-as support.
- 📷 **HEIC / HEIF Photos**: Opens HEIC and HEIF images natively on macOS (via ImageIO) and on Linux when `heif-convert` from libheif is installed. Saving exports them to PNG, JPEG, WebP, GIF, BMP, or TIFF.
- 💾 **Multi-Format Export**:
  - Save as PNG, JPEG, WebP, GIF, BMP, TIFF.
  - Interactive quality slider for lossy JPEG compression; the last quality is remembered.
  - Transparent areas are filled with a background color of your choice when saving as JPEG.
  - Color profiles are kept in PNG, JPEG, WebP and TIFF. Images saved as GIF, BMP or ICO are converted to sRGB.
- ⏪ **Undo / Redo (`Ctrl+Z` / `Ctrl+Y`)**: Up to 3 steps of history.
- 🛡️ **Safe Saving**: Files are replaced atomically, JPEG metadata is kept when saving as JPEG (without the embedded EXIF, XMP and Photoshop previews, which would still show the unedited picture), and you are asked before unsaved changes are discarded, another file is replaced, or an animation or multi-page file is reduced to one image.
- ℹ️ **Image Information & EXIF (`I`)**: View image properties (dimensions, aspect ratio, color depth, memory footprint) and detailed camera EXIF tags.
- 📁 **Folder Navigation**: Browse previous/next images in the same folder using arrow keys or `Space`/`Backspace`. For instant switching, turn on **View → Preload Adjacent Images** (off by default to save memory; stored as `preload=true` in `~/.config/imge/config` on Linux or `~/Library/Application Support/imge/config` on macOS). HEIC/HEIF files are not preloaded and are decoded when you open them.
- 🖱️ **Drag and Drop**: Drag any image file from Dolphin, Nautilus, or your desktop directly into the window. Not available in native Wayland sessions; there, start the app through XWayland with `env -u WAYLAND_DISPLAY -u WAYLAND_SOCKET imge`.

---

## Keyboard Shortcuts

On macOS, use **Cmd** wherever the table below lists `Ctrl`.

| Shortcut | Action |
| :--- | :--- |
| `Ctrl + O` | Open image file |
| `Ctrl + V` | **Paste image from clipboard** |
| `Ctrl + C` | **Copy to clipboard** (selection if active, otherwise full image) |
| `Ctrl + S` | Save image (asks for quality when overwriting a JPEG) |
| `Ctrl + Shift + S` | Save As (choose format / location) |
| `Ctrl + R` | **Resize image** |
| `Enter` / Double-Click | **Crop** to selected rectangle |
| `Escape` | **Close application** (first clears the crop selection or leaves fullscreen) |
| `Ctrl + Q` | **Quit application** |
| `I` | **Image Information & EXIF metadata** |
| `Shift + J` | **JPG Lossless Operations dialog** |
| `R` | Rotate 90° Clockwise |
| `L` | Rotate 90° Counter-Clockwise |
| `H` | Flip Horizontal |
| `V` | Flip Vertical |
| `Ctrl + Z` | Undo |
| `Ctrl + Shift + Z` / `Ctrl + Y` | Redo |
| `1` / `Ctrl + 0` | 100% Actual Size |
| `F` | Fit image to window |
| `F11` (macOS also `Cmd+Ctrl+F`) | Toggle fullscreen |
| `Left-Click Drag` | Draw rubber-band crop selection |
| `Right-Click Drag` | **Pan / move image** in window |
| `Right-Click` | Clear crop selection |
| `Middle-Click Drag` / `Ctrl + Drag` | Pan / move image in window |
| `+` / `-` or `Mouse Wheel` | Zoom In / Zoom Out (centered on cursor) |
| `Right` / `Space` | Next image in directory |
| `Left` / `Backspace` | Previous image in directory |

---

## Performance

Measured on a mid-range laptop running Linux. Results vary with hardware and graphics drivers.

| Opening | Time to window | Private memory | Total memory (PSS) |
| :--- | :--- | :--- | :--- |
| Nothing | ~90 ms | ~27 MB | 70–85 MB |
| 1080p JPEG | ~110 ms | ~37 MB | 80–95 MB |
| 4K JPEG | ~150 ms | ~55 MB | 95–115 MB |

Private memory is what imge alone uses. PSS adds its proportional share of libraries it shares with other programs, mostly the OpenGL driver, so it varies with what else is running. Turning on image preloading uses more memory, depending on the size of the neighboring images. Run `make bench` to measure on your machine.

---

## Building from Source

### Prerequisites
- **Rust & Cargo** (1.95+):
  ```bash
  # Available via rustup:
  rustup default stable
  ```
- **Optional** for HEIC/HEIF on Linux: install `heif-convert` (from libheif, e.g. `libheif-examples` on Debian/Ubuntu; `libheif` on Arch). macOS decodes HEIC natively and needs nothing extra.
- **System Dependencies** (libjpeg-turbo **3.0 or newer** is required):
  - Arch / Manjaro: `sudo pacman -S libjpeg-turbo pkgconf` (usually pre-installed)
  - Ubuntu / Debian: `sudo apt install libturbojpeg0-dev pkg-config`, only if your release ships version 3. Ubuntu 24.04 and older ship 2.1, so install 3.x from the [libjpeg-turbo releases](https://github.com/libjpeg-turbo/libjpeg-turbo/releases).
  - Fedora: `sudo dnf install turbojpeg-devel pkgconf-pkg-config`
  - macOS: `brew install jpeg-turbo pkgconf`

### Quick Commands (Makefile)
A [`Makefile`](Makefile) is provided for building, desktop integration, and system installation:
```bash
make build             # Compile optimized release binary (target/release/imge)
make run [FILE=x.png]  # Build and run imge (optional file argument)
make test              # Run unit test suite
make install           # Install binary to ~/.local/bin/imge
make install-desktop   # Install binary, desktop shortcut, icon & associate files
make associate-mime    # Set imge as default viewer for all supported image formats
make uninstall         # Remove binary, desktop shortcut, and icon
make bundle-macos      # Build macOS app bundle (target/imge.app)
make install-macos     # Build and install imge.app to /Applications
make uninstall-macos   # Remove /Applications/imge.app
make clean             # Clean cargo build artifacts
make distclean         # Deep clean target/ and local temporary caches
make help              # Show all available targets
```

### macOS App Bundle
On macOS you can build a regular `.app` bundle (with icon, version metadata and image file associations):
```bash
make bundle-macos          # produces target/imge.app
make install-macos         # copies it to /Applications
```
The bundle is ad-hoc signed, so it runs locally without extra steps. If `/Applications` is not writable, use `sudo make install-macos` or `make install-macos MACOS_INSTALL_DIR=~/Applications`. Open images from the app's File → Open dialog, by dragging them onto the window, or from the terminal:
```bash
open -a imge.app /path/to/image.png
./target/release/imge /path/to/image.png
```

### Manual Cargo Commands
To build the optimized release binary directly with Cargo:
```bash
cargo build --release
```
Unlike `make build`, this leaves local paths (including your username) in the binary, so use `make build` for binaries you plan to share.

The compiled binary will be located at:
```bash
target/release/imge
```

You can optionally copy it to your system path:
```bash
cp target/release/imge ~/.local/bin/
```

---

## Usage

Run directly:
```bash
./target/release/imge
```

Open a specific image file:
```bash
./target/release/imge /path/to/my_image.png
```

Run test suite:
```bash
cargo test
```

Format and lint before committing (CI fails on unformatted code or any warning):
```bash
cargo fmt
cargo clippy --all-targets -- -D warnings
```

---

## License

This project is licensed under the MIT License. See [LICENSE](LICENSE) for details.
