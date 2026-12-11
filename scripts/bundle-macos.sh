#!/usr/bin/env bash
# Package an already-built native executable; do not build or launch the app.
# Development bundles use separate data; release bundles use installed app data.
set -euo pipefail
cd "$(dirname "$0")/.."
if [ "$(uname -s)" != Darwin ]; then
  echo 'macOS app bundles must be packaged on macOS.' >&2
  exit 1
fi

native_profile="${1:-release}"
native_target="${2:-${CARGO_TARGET_DIR:-crates/socode-gpui/target}}/$native_profile"
native_version="${3:-}"
# The workspace version ([workspace.package] in crates/socode-gpui/Cargo.toml)
# becomes CFBundleShortVersionString and CFBundleVersion.
[ -n "$native_version" ] || native_version="$(sed -n '/^\[workspace\.package\]/,/^\[/s/^version = "\([^"]*\)".*/\1/p' crates/socode-gpui/Cargo.toml)"
if [ "$native_profile" = release ]; then
  native_data_mode="${4:-installed-data}"
else
  native_data_mode="${4:-dev-data}"
fi
case "$native_data_mode" in
  dev-data|installed-data) ;;
  monocode-data) native_data_mode=installed-data ;;
  *) echo "Unknown data mode: $native_data_mode" >&2; exit 1 ;;
esac
# The name people see (Finder, Dock, menu bar) and the bundle's file name. The
# bundle identifier and the executable never change with it, so a build under
# another name keeps the same data, keychain items and website sign-ins.
native_name="${SOCODE_APP_NAME:-SOCode}"
native_bundle="$native_target/$native_name.app"
native_binary="$native_target/socode-gpui"
native_helper="$native_target/socode-cef-helper"
native_pty_exec="$native_target/socode-pty-exec"
for native_built in "$native_binary" "$native_helper" "$native_pty_exec"; do
  if [ ! -f "$native_built" ]; then
    echo "Missing native executable: $native_built" >&2
    echo 'Build it with cargo first (-p socode-gpui -p socode-cef -p socode-core), or use scripts/build.sh.' >&2
    exit 1
  fi
done

mkdir -p "$native_bundle/Contents/MacOS" "$native_bundle/Contents/Resources"
# Clear any custom Finder icon from a previous development build before signing;
# codesign refuses bundles carrying Icon\r or com.apple.FinderInfo detritus.
rm -f "$native_bundle/Icon"$'\r'
xattr -d com.apple.FinderInfo "$native_bundle" 2>/dev/null || true
# Replace the inode atomically so macOS does not reuse an older signature cache.
cp "$native_binary" "$native_bundle/Contents/MacOS/socode-gpui.next"
mv -f "$native_bundle/Contents/MacOS/socode-gpui.next" "$native_bundle/Contents/MacOS/socode-gpui"
# Starts terminal children without fork (crates/socode-core/src/process/pty.rs),
# found beside the app.
cp "$native_pty_exec" "$native_bundle/Contents/MacOS/socode-pty-exec"
# Development builds (any profile other than release) omit the production
# Assets.car / CFBundleIconName and ship socode-dev.icns as the fallback icon;
# the full PNG is applied as a custom Finder icon after signing.
# SOCodeDevelopmentBuild tells app_icon.rs to keep the bundle icon at run time.
if [ "$native_profile" = release ]; then
  native_icon_source=crates/socode-gpui/icons/icon.icns
  native_icon_file=socode.icns
  native_icon_plist="<key>CFBundleIconFile</key><string>socode.icns</string>
<key>CFBundleIconName</key><string>AppIcon</string>"
else
  native_icon_source=crates/socode-gpui/icons/socode-dev.icns
  native_icon_file=socode-dev.icns
  native_icon_plist="<key>CFBundleIconFile</key><string>socode-dev.icns</string>
<key>SOCodeDevelopmentBuild</key><true/>"
fi
cp "$native_icon_source" "$native_bundle/Contents/Resources/$native_icon_file"
if [ "$native_profile" = release ]; then
  # macOS 26 draws the Liquid Glass icon from Assets.car; the .icns covers older releases.
  cp crates/socode-gpui/macos/Assets.car "$native_bundle/Contents/Resources/Assets.car"
  rm -f "$native_bundle/Contents/Resources/socode-dev.icns"
else
  # Remove production icon assets left behind when reusing an existing bundle.
  rm -f "$native_bundle/Contents/Resources/socode.icns" "$native_bundle/Contents/Resources/Assets.car"
fi
# Ship the app's attribution and the license texts for GPUI and embedded assets.
# Add these before signing so the signature covers the notices too.
native_licenses="$native_bundle/Contents/Resources/licenses"
mkdir -p "$native_licenses"
cp LICENSE NOTICE docs/native/LICENSE-GPUI-APACHE docs/native/LICENSE-MERMAID-MIT "$native_licenses/"
cp crates/socode-gpui/assets/hugeicons.LICENSE \
  crates/socode-gpui/assets/dark-plus.LICENSE \
  crates/socode-gpui/assets/native-editor.LICENSE.txt "$native_licenses/"
cp crates/socode-gpui/assets/material/LICENSE "$native_licenses/material-icons.LICENSE"
rm -f "$native_licenses/Geist-OFL.txt"
# Launch the binary itself: an exec'ing launcher changes the pid version, and macOS
# then refuses the menu bar item. The app reads SOCodeDataMode from Info.plist.
native_executable="socode-gpui"
native_short_version="${native_version%%-*}"
native_build_version="$native_short_version"
# The bundle identifier. Data, Keychain items and macOS permissions hang on it;
# the app moves what the earlier "dev.usemono.gpui" kept (app_dirs.rs).
# SOCODE_BUNDLE_ID is for test bundles only (the updater's end-to-end test in
# docs/native/release.md), so they share nothing with the installed app.
native_bundle_id="${SOCODE_BUNDLE_ID:-dev.socode.desktop}"
# The oldest macOS release we test on.
native_minimum_macos="14.0"
# Updates: release bundles carry Sparkle, the feed and the EdDSA
# public key the updates are checked against (docs/native/release.md). The
# key comes from SOCODE_SPARKLE_PUBLIC_KEY or the committed
# crates/socode-gpui/macos/sparkle-public-key; without one the bundle has
# no updater. Development bundles never have one; SOCODE_UPDATER=0 leaves it
# out of a release bundle too.
native_update_key="${SOCODE_SPARKLE_PUBLIC_KEY:-}"
if [ -z "$native_update_key" ] && [ -f crates/socode-gpui/macos/sparkle-public-key ]; then
  native_update_key="$(tr -d ' \n\r\t' < crates/socode-gpui/macos/sparkle-public-key)"
fi
native_update_feed="${SOCODE_UPDATE_FEED_URL:-https://updates.socode.dev/appcast.xml}"
native_updater=0
native_update_plist=
if [ "$native_profile" = release ] && [ "${SOCODE_UPDATER:-1}" != 0 ]; then
  if [ -n "$native_update_key" ]; then
    native_updater=1
    # Checks a few seconds after launch (app_update.rs) and every four
    # hours; asks before downloading (no automatic downloads); verifies the
    # EdDSA signature before it unpacks the archive.
    native_update_plist="<key>SUFeedURL</key><string>$native_update_feed</string>
<key>SUPublicEDKey</key><string>$native_update_key</string>
<key>SUEnableAutomaticChecks</key><true/>
<key>SUScheduledCheckInterval</key><integer>14400</integer>
<key>SUAutomaticallyUpdate</key><false/>
<key>SUAllowsAutomaticUpdates</key><false/>
<key>SUEnableSystemProfiling</key><false/>
<key>SUVerifyUpdateBeforeExtraction</key><true/>"
  else
    echo 'warning: no Sparkle public key (SOCODE_SPARKLE_PUBLIC_KEY or crates/socode-gpui/macos/sparkle-public-key); this build cannot update itself.' >&2
  fi
fi
rm -f "$native_bundle/Contents/MacOS/monocode-launcher"
cat > "$native_bundle/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>$native_executable</string>
<key>SOCodeDataMode</key><string>$native_data_mode</string>
<key>CFBundleIdentifier</key><string>$native_bundle_id</string>
<key>CFBundleName</key><string>$native_name</string>
<key>CFBundleDisplayName</key><string>$native_name</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>$native_short_version</string>
<key>CFBundleVersion</key><string>$native_build_version</string>
<key>LSMinimumSystemVersion</key><string>$native_minimum_macos</string>
$native_icon_plist
<key>NSPrincipalClass</key><string>NSApplication</string>
<key>NSHighResolutionCapable</key><true/>
<key>NSBluetoothAlwaysUsageDescription</key><string>Websites in the browser can use Bluetooth, for example to sign in with a passkey on your phone.</string>
<key>NSBluetoothPeripheralUsageDescription</key><string>Websites in the browser can use Bluetooth, for example to sign in with a passkey on your phone.</string>
<key>NSCameraUsageDescription</key><string>Websites in the browser can ask to use your camera.</string>
<key>NSMicrophoneUsageDescription</key><string>Websites in the browser can ask to use your microphone.</string>
<key>NSLocationUsageDescription</key><string>Websites in the browser can ask for your location.</string>
<key>NSLocationWhenInUseUsageDescription</key><string>Websites in the browser can ask for your location.</string>
<key>CFBundleURLTypes</key><array><dict>
<key>CFBundleURLName</key><string>Web site URL</string>
<key>CFBundleTypeRole</key><string>Viewer</string>
<key>CFBundleURLSchemes</key><array><string>http</string><string>https</string></array>
</dict></array>
$native_update_plist
</dict></plist>
PLIST
# Signed with the stable local certificate scripts/signing-cert.sh makes, when
# this Mac has it, else ad hoc. SOCODE_SIGNING_IDENTITY names another
# identity, or "-" for ad hoc. Neither is notarized: the app is for this Mac.
native_local_name="${SOCODE_SIGNING_IDENTITY:-Monocode Local Signing}"
native_identity=-
if [ "$native_local_name" != - ]; then
  native_local_hash="$(security find-identity -v -p codesigning 2>/dev/null \
    | awk -v name="\"$native_local_name\"" 'index($0, name) { print $2; exit }')"
  if [ -n "$native_local_hash" ]; then
    native_identity="$native_local_hash"
    printf 'Signing with "%s" (%s).\n' "$native_local_name" "$native_local_hash"
  fi
fi
if [ "$native_identity" = - ]; then
  # An ad-hoc signature is the code's hash: macOS ties what the user allowed
  # to it, so every build starts over.
  echo 'warning: signing ad hoc. macOS forgets the Bluetooth, camera and microphone permissions and the keychain'"'"'s "Always Allow" with every build.' >&2
  echo 'warning: run scripts/signing-cert.sh once to sign every build with the same local certificate.' >&2
fi
# A certificate made on this Mac keeps the signature the same from build to
# build, so the keychain's "Always Allow" survives. Neither it nor an ad-hoc
# signature has a hardened runtime, so no entitlements are needed to load the
# downloaded Chromium framework.
native_sign() {
  codesign --force --sign "$native_identity" "$1"
}

native_frameworks="$native_bundle/Contents/Frameworks"
mkdir -p "$native_frameworks"

# The Chromium framework. It must be in
# the bundle: Chromium's macOS sandbox lets the helpers read only inside the
# app. It comes from the CEF SDK cef-dll-sys fetched for this build, so it is
# the exact build the app was compiled against.
native_cef="${SOCODE_CEF_FRAMEWORK:-${MONOCODE_CEF_FRAMEWORK:-}}"
if [ -z "$native_cef" ]; then
  native_cef_version="$(sed -n '/^name = "cef-dll-sys"$/{n;s/^version = ".*+\(.*\)"$/\1/p;}' crates/socode-gpui/Cargo.lock)"
  case "$(lipo -archs "$native_binary" 2>/dev/null || uname -m)" in
    arm64) native_cef_arch=aarch64 ;;
    x86_64) native_cef_arch=x86_64 ;;
    *) echo "Unknown architecture of $native_binary" >&2; exit 1 ;;
  esac
  native_cef="${CEF_PATH:-crates/socode-gpui/target/cef-sdk}/$native_cef_version/cef_macos_$native_cef_arch/Chromium Embedded Framework.framework"
  # The same CEF version built with H.264/AAC, when one is pinned
  # (scripts/fetch-cef-codecs.sh); SOCODE_CEF_CODECS=0 keeps the CDN build
  # (MONOCODE_CEF_* before 2026-12-08).
  if [ "${SOCODE_CEF_CODECS:-${MONOCODE_CEF_CODECS:-1}}" != 0 ]; then
    if native_cef_codecs="$(bash scripts/fetch-cef-codecs.sh "$native_cef_version" "$native_cef_arch")"; then
      native_cef="$native_cef_codecs"
    else
      echo 'warning: bundling the CDN Chromium framework, which cannot play H.264/AAC video.' >&2
    fi
  fi
fi
if [ ! -f "$native_cef/Chromium Embedded Framework" ]; then
  echo "Missing the Chromium framework: $native_cef" >&2
  echo 'Build the app with cargo first; cef-dll-sys fetches it (see .cargo/config.toml).' >&2
  exit 1
fi
# ~250 MB: copied and signed again only when it or the signing identity changed.
native_cef_dest="$native_frameworks/Chromium Embedded Framework.framework"
native_cef_stamp="$native_target/.cef-framework-$native_name.stamp"
native_cef_state="$native_identity|$(stat -f '%z %m' "$native_cef/Chromium Embedded Framework")"
if [ ! -d "$native_cef_dest" ] || [ "$(cat "$native_cef_stamp" 2>/dev/null)" != "$native_cef_state" ]; then
  rm -rf "$native_cef_dest"
  ditto "$native_cef" "$native_cef_dest"
  # Inside out: its libraries, then the framework.
  for native_cef_library in "$native_cef_dest/Libraries/"*.dylib; do
    native_sign "$native_cef_library"
  done
  native_sign "$native_cef_dest"
  printf '%s' "$native_cef_state" > "$native_cef_stamp"
fi

# Chromium's child processes: one small executable in five helper bundles.
# Chromium finds the GPU, Renderer, Plugin and Alerts helpers by adding their
# suffix to the main helper's name, so all five carry the app's visible name.
find "$native_frameworks" -maxdepth 1 -name '* Helper*.app' -exec rm -rf {} +
for native_variant in "" " (GPU)" " (Renderer)" " (Plugin)" " (Alerts)"; do
  native_helper_name="$native_name Helper$native_variant"
  native_helper_app="$native_frameworks/$native_helper_name.app"
  native_helper_id="$native_bundle_id.helper"
  case "$native_variant" in
    " (GPU)") native_helper_id="$native_helper_id.gpu" ;;
    " (Renderer)") native_helper_id="$native_helper_id.renderer" ;;
    " (Plugin)") native_helper_id="$native_helper_id.plugin" ;;
    " (Alerts)") native_helper_id="$native_helper_id.alerts" ;;
  esac
  mkdir -p "$native_helper_app/Contents/MacOS" "$native_helper_app/Contents/Resources"
  cp "$native_helper" "$native_helper_app/Contents/MacOS/$native_helper_name"
  # macOS shows a helper's own icon where it speaks for the app: the
  # notification permission prompt and System Settings → Notifications.
  cp "$native_icon_source" "$native_helper_app/Contents/Resources/$native_icon_file"
  cat > "$native_helper_app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>$native_helper_name</string>
<key>CFBundleIdentifier</key><string>$native_helper_id</string>
<key>CFBundleName</key><string>$native_helper_name</string>
<key>CFBundleDisplayName</key><string>$native_helper_name</string>
<key>CFBundleIconFile</key><string>$native_icon_file</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>$native_short_version</string>
<key>CFBundleVersion</key><string>$native_build_version</string>
<key>LSMinimumSystemVersion</key><string>$native_minimum_macos</string>
<key>LSUIElement</key><true/>
<key>LSFileQuarantineEnabled</key><true/>
<key>NSSupportsAutomaticGraphicsSwitching</key><true/>
</dict></plist>
PLIST
  native_sign "$native_helper_app"
done
# Sparkle (scripts/fetch-sparkle.sh), loaded by the app at run time only
# when it is here (app_update/sparkle.rs). Not sandboxed, the app needs none
# of its XPC services; the headers are for compiling against it.
native_sparkle_dest="$native_frameworks/Sparkle.framework"
rm -rf "$native_sparkle_dest"
if [ "$native_updater" = 1 ]; then
  native_sparkle="$(bash scripts/fetch-sparkle.sh)/Sparkle.framework"
  ditto "$native_sparkle" "$native_sparkle_dest"
  rm -rf "$native_sparkle_dest/Versions/B/XPCServices" "$native_sparkle_dest/XPCServices" \
    "$native_sparkle_dest/Versions/B/Headers" "$native_sparkle_dest/Headers" \
    "$native_sparkle_dest/Versions/B/PrivateHeaders" "$native_sparkle_dest/PrivateHeaders" \
    "$native_sparkle_dest/Versions/B/Modules" "$native_sparkle_dest/Modules"
  # Inside out, with the app's identity: the installer tool, the helper
  # app that shows authorization prompts, then the framework.
  native_sign "$native_sparkle_dest/Versions/B/Autoupdate"
  native_sign "$native_sparkle_dest/Versions/B/Updater.app"
  native_sign "$native_sparkle_dest"
  printf 'Updates: %s (Sparkle %s)\n' "$native_update_feed" "$(basename "$(dirname "$native_sparkle")")"
fi

# Nested code first: the app's signature seals it.
native_sign "$native_bundle/Contents/MacOS/socode-pty-exec"
native_sign "$native_bundle"
if [ "$native_profile" != release ]; then
  # Apply the development PNG as a custom Finder icon after signing so macOS 26+
  # renders the artwork directly without a grey legacy plate or an actool-built
  # Assets.car. Plain `codesign --verify` still passes; `--strict` rejects the
  # Icon\r / FinderInfo detritus by design.
  native_dev_icon_png="$(pwd)/crates/socode-gpui/icons/socode-dev.png"
  case "$native_bundle" in
    /*) native_bundle_abs="$native_bundle" ;;
    *) native_bundle_abs="$(pwd)/$native_bundle" ;;
  esac
  if ! osascript -l JavaScript - "$native_dev_icon_png" "$native_bundle_abs" >/dev/null <<'JXA'
ObjC.import("AppKit");
function run(argv) {
  var image = $.NSImage.alloc.initWithContentsOfFile(argv[0]);
  if (image.isNil()) {
    throw new Error("Cannot load development icon image: " + argv[0]);
  }
  if (!$.NSWorkspace.sharedWorkspace.setIconForFileOptions(image, argv[1], 0)) {
    throw new Error("NSWorkspace.setIcon failed for: " + argv[1]);
  }
}
JXA
  then
    echo "Failed to apply custom development icon ($native_dev_icon_png) to $native_bundle." >&2
    exit 1
  fi
fi
printf 'App: %s\n' "$native_bundle"
