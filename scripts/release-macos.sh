#!/usr/bin/env bash
# Build a SOCode release for macOS on Apple Silicon: the app, signed with the
# release certificate, in a drag-to-Applications disk image.
#   scripts/release-macos.sh [--allow-adhoc] [--package-only]
# Writes dist/SOCode-<version>-arm64.dmg and dist/SOCode-<version>-arm64.dmg.sha256.
# --package-only skips the build and packages the SOCode.app already in the
# release target directory (it must be signed with the chosen identity).
#
# Signing: the identity "SOCode Release Signing"
# (scripts/signing-cert.sh --release makes it once; SOCODE_SIGNING_IDENTITY
# names another). Without it the script stops, unless --allow-adhoc is given
# to try the packaging locally: an ad-hoc release would make every user's
# macOS forget the app's permissions with each update. No hardened runtime,
# no notarization. The version is the workspace version in
# crates/monocode-gpui/Cargo.toml. The disk image is made with dmgbuild
# (installed into target/dmgbuild-venv on first use; needs python3) from
# crates/monocode-gpui/macos/dmg/settings.py. The image is also the update
# Sparkle installs: the script prints its EdDSA signature and length for the
# appcast and writes them to the .dmg.sparkle file. See docs/native/release.md.
set -euo pipefail
cd "$(dirname "$0")/.."
if [ "$(uname -s)" != Darwin ]; then
  echo 'macOS releases are built on macOS.' >&2
  exit 1
fi

allow_adhoc=0
package_only=0
while [ $# -gt 0 ]; do
  case "$1" in
    --allow-adhoc) allow_adhoc=1; shift ;;
    --package-only) package_only=1; shift ;;
    -h|--help) sed -n '2,19p' "$0"; exit 0 ;;
    *) echo "Unknown option: $1" >&2; exit 1 ;;
  esac
done

app_name=SOCode
arch=arm64
version="$(sed -n '/^\[workspace\.package\]/,/^\[/s/^version = "\([^"]*\)".*/\1/p' crates/monocode-gpui/Cargo.toml)"
if [ -z "$version" ]; then
  echo 'Cannot read [workspace.package] version from crates/monocode-gpui/Cargo.toml.' >&2
  exit 1
fi
dist=dist
dmg="$dist/$app_name-$version-$arch.dmg"

# --- Signing identity -------------------------------------------------------
identity_name="${SOCODE_SIGNING_IDENTITY:-SOCode Release Signing}"
identity_hash=
if [ "$identity_name" != - ]; then
  identity_hash="$(security find-identity -v -p codesigning 2>/dev/null \
    | awk -v name="\"$identity_name\"" 'index($0, name) { print $2; exit }')"
fi
if [ -n "$identity_hash" ]; then
  printf 'Signing with "%s" (%s).\n' "$identity_name" "$identity_hash"
  if [ "$identity_name" != 'SOCode Release Signing' ]; then
    echo "warning: \"$identity_name\" is not the release certificate; do not publish this build." >&2
  fi
  sign_identity="$identity_name"
elif [ "$allow_adhoc" = 1 ]; then
  echo "warning: no \"$identity_name\" identity; signing ad hoc (--allow-adhoc). Do not publish this build." >&2
  sign_identity=-
else
  echo "No code-signing identity \"$identity_name\" in the keychain." >&2
  echo 'Make it once with scripts/signing-cert.sh --release --export PATH.p12 (or import the backup .p12),' >&2
  echo 'or pass --allow-adhoc to test the packaging locally.' >&2
  exit 1
fi

# --- Build and bundle (arm64 only) -------------------------------------------
target_root="${CARGO_TARGET_DIR:-crates/monocode-gpui/target}"
if [ "$(uname -m)" = arm64 ]; then
  unset CARGO_BUILD_TARGET
  target="$target_root"
else
  export CARGO_BUILD_TARGET=aarch64-apple-darwin
  target="$target_root/$CARGO_BUILD_TARGET"
fi
if [ "$package_only" = 1 ]; then
  echo 'Skipping the build (--package-only).'
else
  SOCODE_APP_NAME="$app_name" SOCODE_SIGNING_IDENTITY="$sign_identity" bash scripts/build.sh
fi
app="$target/release/$app_name.app"
if [ ! -d "$app" ]; then
  echo "The build did not produce $app." >&2
  exit 1
fi
binary_archs="$(lipo -archs "$app/Contents/MacOS/monocode-gpui")"
if [ "$binary_archs" != "$arch" ]; then
  echo "Expected an $arch executable, found: $binary_archs" >&2
  exit 1
fi
codesign --verify --deep --strict "$app"
codesign -dvv "$app" 2>&1 | grep -E '^(Identifier|Authority|Signature)=' || true

# --- Disk image ---------------------------------------------------------------
# A styled drag-to-install window: the app and an Applications link on the
# picture in crates/monocode-gpui/macos/dmg (rendered by
# scripts/dmg-background.sh), laid out by settings.py there. dmgbuild writes
# the window's .DS_Store itself, with no Finder scripting, so it works in CI.
dmg_dir=crates/monocode-gpui/macos/dmg
dmgbuild_version=2.0.0
dmgbuild_venv=target/dmgbuild-venv

# Prints the path of a dmgbuild $dmgbuild_version, installing it into
# $dmgbuild_venv when it is not there yet.
ensure_dmgbuild() {
  local bin="$dmgbuild_venv/bin/dmgbuild"
  if [ ! -x "$bin" ] || ! "$dmgbuild_venv/bin/python" -c \
      "import importlib.metadata as m, sys; sys.exit(m.version('dmgbuild') != '$dmgbuild_version')" \
      >/dev/null 2>&1; then
    echo "Installing dmgbuild $dmgbuild_version into $dmgbuild_venv." >&2
    rm -rf "$dmgbuild_venv"
    python3 -m venv "$dmgbuild_venv" >&2
    "$dmgbuild_venv/bin/python" -m pip install --quiet --disable-pip-version-check \
      "dmgbuild==$dmgbuild_version" >&2
  fi
  echo "$bin"
}

# Writes $2 (a compressed, read-only image) holding the app $1 and a link to
# /Applications to drag it onto, in the styled window.
package_dmg() {
  local source_app="$1" out="$2" dmgbuild
  dmgbuild="$(ensure_dmgbuild)"
  rm -f "$out"
  "$dmgbuild" -s "$dmg_dir/settings.py" -D app="$source_app" -D version="$version" \
    "$app_name $version" "$out"
}

mkdir -p "$dist"
package_dmg "$app" "$dmg"
if [ "$sign_identity" != - ]; then
  codesign --force --sign "$sign_identity" "$dmg"
fi
hdiutil verify -quiet "$dmg"
(cd "$dist" && shasum -a 256 "$(basename "$dmg")" > "$(basename "$dmg").sha256")
printf 'Disk image: %s (%s)\n' "$dmg" "$(du -h "$dmg" | cut -f1 | tr -d ' ')"
printf 'SHA-256: %s\n' "$(cut -d' ' -f1 "$dmg.sha256")"

# --- Update signature ---------------------------------------------------------
# The same disk image is the update: Sparkle downloads it from the GitHub
# release, checks its EdDSA signature against the app's SUPublicEDKey, mounts
# it and copies the app out. The appcast item's enclosure needs the
# signature and the length printed here (also written to $dmg.sparkle).
# The private key is read from the login keychain (made once with
# generate_keys, docs/native/release.md), or from the file
# SOCODE_SPARKLE_PRIVATE_KEY_FILE names (release CI).
update_key="$(/usr/libexec/PlistBuddy -c 'Print :SUPublicEDKey' "$app/Contents/Info.plist" 2>/dev/null || true)"
if [ -z "$update_key" ]; then
  echo 'warning: the app has no SUPublicEDKey, so it cannot update itself and this image cannot be offered as an update.' >&2
  exit 0
fi
if [ ! -d "$app/Contents/Frameworks/Sparkle.framework" ]; then
  echo "The app has an update key but no Sparkle.framework: $app" >&2
  exit 1
fi
sign_update="$(bash scripts/fetch-sparkle.sh)/bin/sign_update"
sign_args=()
if [ -n "${SOCODE_SPARKLE_PRIVATE_KEY_FILE:-}" ]; then
  sign_args=(--ed-key-file "$SOCODE_SPARKLE_PRIVATE_KEY_FILE")
fi
if ! update_signature="$("$sign_update" ${sign_args[@]+"${sign_args[@]}"} "$dmg")"; then
  echo 'Cannot sign the update with the EdDSA key; see "Once: the update signing key" in docs/native/release.md.' >&2
  exit 1
fi
printf '%s\n' "$update_signature" > "$dmg.sparkle"
printf 'Update enclosure: %s\n' "$update_signature"
