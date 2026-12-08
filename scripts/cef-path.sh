# Sourced by build.sh and dev.sh on macOS: exports CEF_PATH, one Chromium
# SDK for every checkout instead of one per worktree.
#
# Until 2026-12-08 the SDK sat in ~/Library/Caches/Monocode/cef-sdk; it is
# moved once (a rename on the same disk, so nothing is downloaded again).
if [ -z "${CEF_PATH:-}" ]; then
  CEF_PATH="$HOME/Library/Caches/SOCode/cef-sdk"
  cef_legacy="$HOME/Library/Caches/Monocode/cef-sdk"
  if [ ! -e "$CEF_PATH" ] && [ -d "$cef_legacy" ]; then
    mkdir -p "${CEF_PATH%/*}" && mv "$cef_legacy" "$CEF_PATH" &&
      { rmdir "${cef_legacy%/*}" 2>/dev/null || true; }
  fi
  unset cef_legacy
fi
export CEF_PATH
