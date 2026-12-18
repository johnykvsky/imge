#!/bin/sh
# Builds an .icns file from the PNG icons in assets/icons.
# Usage: build_icns.sh <icons-dir> <output.icns>
set -eu

ICON_DIR="${1:-assets/icons}"
OUT="${2:-imge.icns}"
SRC_256="$ICON_DIR/256x256.png"

if [ ! -f "$SRC_256" ]; then
	echo "error: $SRC_256 not found" >&2
	exit 1
fi

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
ICONSET="$WORK/imge.iconset"
mkdir -p "$ICONSET"

# place <source-size> <destination-name>; copies the existing icon or scales
# down/up from the 256px source for sizes that are not in the repo.
place() {
	src="$ICON_DIR/${1}x${1}.png"
	dest="$ICONSET/$2"
	if [ -f "$src" ]; then
		cp "$src" "$dest"
	else
		size="${2#icon_}"
		size="${size%%x*}"
		size="${size%%@*}"
		sips -z "$size" "$size" "$SRC_256" --out "$dest" >/dev/null
	fi
}

place 16  icon_16x16.png
place 32  icon_16x16@2x.png
place 32  icon_32x32.png
place 64  icon_32x32@2x.png
place 128 icon_128x128.png
place 256 icon_128x128@2x.png
place 256 icon_256x256.png
place 512 icon_256x256@2x.png
place 512 icon_512x512.png
place 1024 icon_512x512@2x.png

iconutil -c icns "$ICONSET" -o "$OUT"
