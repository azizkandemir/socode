#!/usr/bin/env bash
# Puts the pinned Sparkle release (the app's updater) in
# target/sparkle/<version> and prints that folder. It holds
# Sparkle.framework, which scripts/bundle-macos.sh embeds, and bin/ with
# generate_keys and sign_update, which scripts/release-macos.sh uses.
#
#   scripts/fetch-sparkle.sh
#
# The archive comes from Sparkle's own GitHub release and is checked against
# the SHA-256 pinned below (GitHub's digest of the release asset). To move to
# another 2.x release, change both lines and read Sparkle's release notes for
# changes to the SPUUserDriver protocol (crates/monocode-gpui/src/app_update).
set -euo pipefail
cd "$(dirname "$0")/.."

version=2.10.1
sha=1a856d2a9edb8e628de88121d7be04cf0e2167f8641650b78fca00b14244cf27

root="target/sparkle/$version"
stamp="$root/.sha256"
if [ -f "$root/Sparkle.framework/Versions/B/Sparkle" ] && [ "$(cat "$stamp" 2>/dev/null)" = "$sha" ]; then
  printf '%s\n' "$root"
  exit 0
fi

url="https://github.com/sparkle-project/Sparkle/releases/download/$version/Sparkle-$version.tar.xz"
mkdir -p target/sparkle
work="$(mktemp -d target/sparkle/.download.XXXXXX)"
trap 'rm -rf "$work"' EXIT
echo "Downloading Sparkle $version..." >&2
curl -fL --retry 3 --silent --show-error -o "$work/sparkle.tar.xz" "$url"
echo "$sha  $work/sparkle.tar.xz" | shasum -a 256 -c - >/dev/null || {
  echo "Sparkle's SHA-256 does not match the pin: $url" >&2
  exit 1
}
mkdir "$work/out"
tar -xJf "$work/sparkle.tar.xz" -C "$work/out"
if [ ! -f "$work/out/Sparkle.framework/Versions/B/Sparkle" ] || [ ! -x "$work/out/bin/sign_update" ]; then
  echo "Unexpected layout in $url" >&2
  exit 1
fi
rm -rf "$root"
mkdir -p "$root"
# Only what the build and the release need.
mv "$work/out/Sparkle.framework" "$work/out/bin" "$root/"
[ -f "$work/out/LICENSE" ] && mv "$work/out/LICENSE" "$root/LICENSE"
printf '%s' "$sha" > "$stamp"
printf '%s\n' "$root"
