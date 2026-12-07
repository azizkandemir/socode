#!/usr/bin/env bash
# Render the disk image's window background from
# crates/monocode-gpui/macos/dmg/background.html with headless Google Chrome:
#   background.png      660x400 (1x)
#   background@2x.png   1320x800 (Retina)
#   background.tiff     both in one HiDPI TIFF, which the DMG uses
#   scripts/dmg-background.sh
# Run it after changing background.html or aurora.webp and commit the three
# images; scripts/release-macos.sh only reads background.tiff, so a release
# needs no Chrome. CHROME names another Chrome or Chromium binary.
set -euo pipefail
cd "$(dirname "$0")/.."
if [ "$(uname -s)" != Darwin ]; then
  echo 'The background is rendered on macOS (system font, tiffutil).' >&2
  exit 1
fi

chrome="${CHROME:-/Applications/Google Chrome.app/Contents/MacOS/Google Chrome}"
if [ ! -x "$chrome" ]; then
  echo "No Chrome at $chrome; set CHROME to a Chrome or Chromium binary." >&2
  exit 1
fi
dir="$(pwd)/crates/monocode-gpui/macos/dmg"
width=660
height=400

# Each render runs with its own throwaway profile, so an open Chrome window
# does not take the request over.
render() {
  local scale="$1" out="$2" profile
  profile="$(mktemp -d)"
  "$chrome" --headless=new --disable-gpu --hide-scrollbars \
    --user-data-dir="$profile" --no-first-run --no-default-browser-check \
    --allow-file-access-from-files --window-size="$width,$height" \
    --force-device-scale-factor="$scale" --virtual-time-budget=2000 \
    --screenshot="$out" "file://$dir/background.html" >/dev/null 2>&1
  rm -rf "$profile"
  local got
  got="$(sips -g pixelWidth -g pixelHeight "$out" | awk '/pixel(Width|Height)/ { printf "%s ", $2 }')"
  if [ "$got" != "$((width * scale)) $((height * scale)) " ]; then
    echo "Unexpected size for $out: $got" >&2
    exit 1
  fi
}

render 1 "$dir/background.png"
render 2 "$dir/background@2x.png"
tiffutil -cathidpicheck "$dir/background.png" "$dir/background@2x.png" \
  -out "$dir/background.tiff" >/dev/null 2>&1
echo "Rendered $dir/background.png, background@2x.png and background.tiff."
