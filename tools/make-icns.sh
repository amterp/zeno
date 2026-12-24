#!/usr/bin/env bash
#
# Regenerate the app icon and brand PNGs after editing the SVGs. The bundle
# uses the checked-in .icns so it can build offline without an SVG renderer.
set -euo pipefail

cd "$(dirname "$0")/.."

if ! command -v rsvg-convert >/dev/null; then
  echo "Install librsvg to render the Fold gradients and shadow: brew install librsvg" >&2
  exit 1
fi

svg=packaging/icon.svg
small=packaging/icon-16.svg
brand=packaging/brand
out=packaging/Zeno.icns
set=$(mktemp -d)/Zeno.iconset
trap 'rm -rf "$(dirname "$set")"' EXIT

mkdir -p "$set"

render() {
  rsvg-convert --width "$2" --output "$3" "$1"
}

render_icon() {
  local size_px=$2
  rsvg-convert --width "$size_px" --height "$size_px" --output "$3" "$1"
}

# Both the 16-point Retina icon and the 32-point standard icon are 32 px,
# so they share the full drawing. Only the 16 px entry needs the simplified SVG.
render_icon "$small" 16   "$set/icon_16x16.png"
render_icon "$svg"   32   "$set/icon_16x16@2x.png"
cp "$set/icon_16x16@2x.png" "$set/icon_32x32.png"
render_icon "$svg"   64   "$set/icon_32x32@2x.png"
render_icon "$svg"   128  "$set/icon_128x128.png"
render_icon "$svg"   256  "$set/icon_128x128@2x.png"
cp "$set/icon_128x128@2x.png" "$set/icon_256x256.png"
render_icon "$svg"   512  "$set/icon_256x256@2x.png"
cp "$set/icon_256x256@2x.png" "$set/icon_512x512.png"
render_icon "$svg"   1024 "$set/icon_512x512@2x.png"

iconutil -c icns "$set" -o "$out"
render_icon packaging/readme-icon.svg 512 packaging/readme-icon.png
cp "$svg" "$brand/zeno-icon.svg"
cp "$set/icon_512x512@2x.png" "$brand/zeno-icon-1024.png"
render_icon "$svg"                     2048 "$brand/zeno-icon-2048.png"
render "$brand/zeno-mark.svg"           1024 "$brand/zeno-mark-1024.png"
render "$brand/zeno-wordmark-dark.svg"  2048 "$brand/zeno-wordmark-dark-2048.png"
render "$brand/zeno-wordmark-light.svg" 2048 "$brand/zeno-wordmark-light-2048.png"

echo "Wrote $out, packaging/readme-icon.png, and brand renders in $brand."
