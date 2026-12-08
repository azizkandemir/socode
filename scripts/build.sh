#!/usr/bin/env bash
# Build SOCode: the optimized app, and on macOS its bundle.
#   scripts/build.sh            release build (uses your installed app data)
# Needs only a Rust toolchain (and Xcode on macOS).
set -euo pipefail
cd "$(dirname "$0")/.."

manifest=crates/socode-gpui/Cargo.toml
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-8}"
if [ "$(uname -s)" = Darwin ]; then
  . scripts/cef-path.sh
  # The bundle carries Chromium's helper processes and the terminal's exec
  # step beside the app. Naming one --bin limits every package to the named
  # ones, so the app's is named too.
  cargo build --manifest-path "$manifest" --locked --release \
    -p socode-gpui -p socode-cef -p socode-core \
    --bin socode-gpui --bin socode-cef-helper --bin socode-pty-exec
  target="${CARGO_TARGET_DIR:-crates/socode-gpui/target}"
  if [ -n "${CARGO_BUILD_TARGET:-}" ]; then
    target="$target/$CARGO_BUILD_TARGET"
  fi
  bash scripts/bundle-macos.sh release "$target"
else
  cargo build --manifest-path "$manifest" --locked --release -p socode-gpui
  echo "Executable: ${CARGO_TARGET_DIR:-crates/socode-gpui/target}/release/socode-gpui"
fi
