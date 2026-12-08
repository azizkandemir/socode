//! monday.com's label colours, shared by the monday note and the Sprint
//! board: a status or group colour as monday names it, or as `#rrggbb`.
use crate::theme::content;
use gpui::{Hsla, rgb};

/// monday's colour, given as `#rrggbb` or as a name.
pub(crate) fn swatch(color: Option<&str>) -> Hsla {
    let Some(color) = color.map(str::trim).filter(|c| !c.is_empty()) else {
        return content(0.3);
    };
    if let Some(hex) = color.strip_prefix('#')
        && hex.len() == 6
        && let Ok(value) = u32::from_str_radix(hex, 16)
    {
        return rgb(value).into();
    }
    let value = match color.to_lowercase().replace(['_', ' '], "-").as_str() {
        "green" | "done-green" | "grass-green" => 0x00c875,
        "bright-green" | "lime-green" | "saladish" => 0x9cd326,
        "orange" | "working-orange" => 0xfdab3d,
        "red" | "stuck-red" | "dark-red" => 0xe2445c,
        "blue" | "bright-blue" | "river" => 0x579bfc,
        "dark-blue" | "navy" => 0x0086c0,
        "purple" | "dark-purple" | "lavender" => 0xa25ddc,
        "pink" | "sofia-pink" | "lipstick" => 0xff5ac4,
        "yellow" | "egg-yolk" => 0xffcb00,
        "aquamarine" | "teal" | "australia" => 0x4eccc6,
        "brown" => 0x7f5347,
        "peach" => 0xffadad,
        "grey" | "gray" | "american-gray" | "explosive" => 0xc4c4c4,
        _ => return content(0.3),
    };
    rgb(value).into()
}
