#!/usr/bin/env bash
#
# make-icns.sh — regenerate the Tentakit app-icon artifacts: the mascot
# (assets/brand/tentakit.png) composited onto the tile by make-icon.swift. Run
# this whenever either changes; it produces the reviewable, committed artifacts:
#
#   assets/macos/Tentakit-1024.png   the 1024x1024 master render
#   assets/macos/Tentakit.icns       the packaged icon (all sizes + @2x)
#
# Requires macOS (swift, sips, iconutil). No arguments.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/.." && pwd)"
macos="$repo/assets/macos"

master="$macos/Tentakit-1024.png"
icns="$macos/Tentakit.icns"

echo "==> Rendering 1024 master"
swift "$macos/make-icon.swift" "$master" "$repo/assets/brand/tentakit.png"

iconset="$(mktemp -d)/Tentakit.iconset"
mkdir -p "$iconset"
trap 'rm -rf "$(dirname "$iconset")"' EXIT

# Apple's iconset ladder: each logical size at 1x and 2x, downscaled from the
# 1024 master with high-quality resampling.
emit() { # <pixels> <filename>
  sips -s format png -z "$1" "$1" "$master" --out "$iconset/$2" >/dev/null
}
echo "==> Building iconset"
emit 16   icon_16x16.png
emit 32   icon_16x16@2x.png
emit 32   icon_32x32.png
emit 64   icon_32x32@2x.png
emit 128  icon_128x128.png
emit 256  icon_128x128@2x.png
emit 256  icon_256x256.png
emit 512  icon_256x256@2x.png
emit 512  icon_512x512.png
emit 1024 icon_512x512@2x.png

echo "==> Packing icns"
iconutil -c icns "$iconset" -o "$icns"

echo "wrote $master"
echo "wrote $icns"
