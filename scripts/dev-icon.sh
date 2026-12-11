#!/usr/bin/env bash
# Generate crates/socode-gpui/icons/socode-dev.icns from
# crates/socode-gpui/icons/socode-dev.png using native macOS tools.
#   scripts/dev-icon.sh
# Run it only when socode-dev.png changes and commit both files; normal builds
# read the committed socode-dev.icns directly.
set -euo pipefail
cd "$(dirname "$0")/.."
if [ "$(uname -s)" != Darwin ]; then
  echo 'macOS .icns files must be generated on macOS (sips, iconutil).' >&2
  exit 1
fi

source_png=crates/socode-gpui/icons/socode-dev.png
output_icns=crates/socode-gpui/icons/socode-dev.icns

if [ ! -f "$source_png" ]; then
  echo "Missing source icon: $source_png" >&2
  exit 1
fi

width="$(sips -g pixelWidth "$source_png" | awk '/pixelWidth:/ { print $2 }')"
height="$(sips -g pixelHeight "$source_png" | awk '/pixelHeight:/ { print $2 }')"
has_alpha="$(sips -g hasAlpha "$source_png" | awk '/hasAlpha:/ { print $2 }')"
if [ -z "$width" ] || [ -z "$height" ] || [ "$width" != "$height" ] || [ "$width" -lt 1024 ]; then
  echo "Expected a square PNG at least 1024x1024 at $source_png (found ${width:-?}x${height:-?})." >&2
  exit 1
fi
if [ "$has_alpha" != yes ]; then
  echo "Expected an RGBA PNG with alpha channel at $source_png (hasAlpha=${has_alpha:-?})." >&2
  exit 1
fi

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
iconset="$work/socode-dev.iconset"
mkdir -p "$iconset"

render() {
  local size="$1" name="$2"
  sips -s format png -z "$size" "$size" "$source_png" --out "$iconset/$name" >/dev/null
}

render 16 icon_16x16.png
render 32 icon_16x16@2x.png
render 32 icon_32x32.png
render 64 icon_32x32@2x.png
render 128 icon_128x128.png
render 256 icon_128x128@2x.png
render 256 icon_256x256.png
render 512 icon_256x256@2x.png
render 512 icon_512x512.png
render 1024 icon_512x512@2x.png

iconutil -c icns "$iconset" -o "$output_icns"
printf 'Generated %s from %s (%sx%s).\n' "$output_icns" "$source_png" "$width" "$height"
