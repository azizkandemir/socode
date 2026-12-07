# dmgbuild settings for the SOCode disk image (scripts/release-macos.sh).
# dmgbuild runs this file with `defines` from its -D options:
#   app      path of the built SOCode.app
#   version  version shown in the volume name (optional)
# The window background is background.tiff here, rendered from
# background.html by scripts/dmg-background.sh; icon_locations are the icon
# centres the picture is drawn around. See docs/native/release.md.
import os.path
import sys

# dmgbuild execs this file with its own namespace (no __file__); the code
# object still carries the file name.
here = os.path.dirname(os.path.abspath(sys._getframe().f_code.co_filename))
app = defines["app"]  # noqa: F821
app_name = os.path.basename(app)
version = defines.get("version")  # noqa: F821

volume_name = f"SOCode {version}" if version else "SOCode"

# lzfse-compressed, read-only. Opens on macOS 10.11 and later (SOCode needs
# 14), decompresses faster than zlib (UDZO) and came out slightly smaller
# (190.8 MB against 192.1 MB at zlib level 9 for 0.16.0).
format = "ULFO"
filesystem = "HFS+"

files = [app]
symlinks = {"Applications": "/Applications"}
icon = os.path.join(app, "Contents", "Resources", "monocode.icns")

background = os.path.join(here, "background.tiff")
# ((left, bottom), (width, height)) of the window frame on screen, from the
# screen's bottom-left corner. The frame includes the title bar (32 pt on
# macOS 26, 28 on 14 and 15), so 432 leaves a 660x400 content area, the
# picture's size, on macOS 26.
window_rect = ((400, 340), (660, 432))
default_view = "icon-view"
show_status_bar = False
show_tab_view = False
show_toolbar = False
show_pathbar = False
show_sidebar = False
show_icon_preview = False
show_item_info = False
include_icon_view_settings = True
include_list_view_settings = False

arrange_by = None
label_pos = "bottom"
icon_size = 128
text_size = 13
icon_locations = {
    app_name: (165, 176),
    "Applications": (495, 176),
}
