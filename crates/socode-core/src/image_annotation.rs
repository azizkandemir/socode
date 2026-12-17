//! Burns a viewer's annotations into a copy of an image: a numbered box for
//! each note, so the agent sees where each comment points.

/// A box over the image, in fractions of its width and height.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mark {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

const INK: [u8; 4] = [0xff, 0x3b, 0x30, 0xff];
const PAPER: [u8; 4] = [0xff, 0xff, 0xff, 0xff];

/// Each digit as five rows of three pixels, most significant bit leftmost.
const DIGITS: [[u8; 5]; 10] = [
    [0b111, 0b101, 0b101, 0b101, 0b111],
    [0b010, 0b110, 0b010, 0b010, 0b111],
    [0b111, 0b001, 0b111, 0b100, 0b111],
    [0b111, 0b001, 0b111, 0b001, 0b111],
    [0b101, 0b101, 0b111, 0b001, 0b001],
    [0b111, 0b100, 0b111, 0b001, 0b111],
    [0b111, 0b100, 0b111, 0b101, 0b111],
    [0b111, 0b001, 0b010, 0b010, 0b010],
    [0b111, 0b101, 0b111, 0b101, 0b111],
    [0b111, 0b101, 0b111, 0b001, 0b111],
];

fn fill(image: &mut image::RgbaImage, x0: i64, y0: i64, x1: i64, y1: i64, color: [u8; 4]) {
    let (w, h) = (i64::from(image.width()), i64::from(image.height()));
    for y in y0.max(0)..y1.min(h) {
        for x in x0.max(0)..x1.min(w) {
            image.put_pixel(x as u32, y as u32, image::Rgba(color));
        }
    }
}

/// The image with each mark drawn as a numbered box, as PNG bytes.
pub fn annotate_png(bytes: &[u8], marks: &[Mark]) -> Result<Vec<u8>, String> {
    let mut image = image::load_from_memory(bytes)
        .map_err(|error| error.to_string())?
        .into_rgba8();
    let (w, h) = (image.width() as f32, image.height() as f32);
    let unit = (w.min(h) / 400.).max(1.);
    let stroke = (unit * 3.).round() as i64;
    let dot = (unit * 3.).round().max(2.) as i64;
    for (ix, mark) in marks.iter().enumerate() {
        let x0 = (mark.x.clamp(0., 1.) * w).round() as i64;
        let y0 = (mark.y.clamp(0., 1.) * h).round() as i64;
        let x1 = ((mark.x + mark.width).clamp(0., 1.) * w).round() as i64;
        let y1 = ((mark.y + mark.height).clamp(0., 1.) * h).round() as i64;
        fill(&mut image, x0, y0, x1, y0 + stroke, INK);
        fill(&mut image, x0, y1 - stroke, x1, y1, INK);
        fill(&mut image, x0, y0, x0 + stroke, y1, INK);
        fill(&mut image, x1 - stroke, y0, x1, y1, INK);
        // The number sits in a tag on the box's top-left corner, inside the
        // image even when the box touches its edge.
        let label = (ix + 1).to_string();
        let pad = dot * 2;
        let tag_w = label.len() as i64 * dot * 4 - dot + pad * 2;
        let tag_h = dot * 5 + pad * 2;
        let tx = x0.min(i64::from(image.width()) - tag_w).max(0);
        let ty = if y0 >= tag_h { y0 - tag_h } else { y0 };
        fill(&mut image, tx, ty, tx + tag_w, ty + tag_h, INK);
        for (n, digit) in label.bytes().enumerate() {
            let glyph = DIGITS[usize::from(digit - b'0')];
            let gx = tx + pad + n as i64 * dot * 4;
            for (row, bits) in glyph.iter().enumerate() {
                for col in 0..3 {
                    if bits & (0b100 >> col) != 0 {
                        let px = gx + col * dot;
                        let py = ty + pad + row as i64 * dot;
                        fill(&mut image, px, py, px + dot, py + dot, PAPER);
                    }
                }
            }
        }
    }
    let mut out = std::io::Cursor::new(Vec::new());
    image
        .write_to(&mut out, image::ImageFormat::Png)
        .map_err(|error| error.to_string())?;
    Ok(out.into_inner())
}

/// The draft text that goes with an annotated image: one line per box.
pub fn notes_text(notes: &[String]) -> String {
    let mut text = String::from("Notes on the numbered boxes in the attached image:");
    for (ix, note) in notes.iter().enumerate() {
        let note = note.trim();
        text.push_str(&format!(
            "\n{}. {}",
            ix + 1,
            if note.is_empty() {
                "(no comment)"
            } else {
                note
            }
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_are_drawn_as_numbered_boxes() {
        let mut blank = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(400, 300, image::Rgba([0, 0, 0, 255]))
            .write_to(&mut blank, image::ImageFormat::Png)
            .unwrap();
        let marks = [
            Mark {
                x: 0.25,
                y: 0.5,
                width: 0.5,
                height: 0.25,
            },
            Mark {
                x: 0.9,
                y: 0.,
                width: 0.1,
                height: 0.1,
            },
        ];
        let png = annotate_png(blank.get_ref(), &marks).unwrap();
        let out = image::load_from_memory(&png).unwrap().into_rgba8();
        assert_eq!(out.dimensions(), (400, 300));
        // The first box's bottom edge and right edge are inked; its middle is not.
        assert_eq!(out.get_pixel(200, 224).0, INK);
        assert_eq!(out.get_pixel(298, 180).0, INK);
        assert_eq!(out.get_pixel(200, 190).0, [0, 0, 0, 255]);
        // Its tag sits above the box, the second's inside the image.
        assert_eq!(out.get_pixel(101, 149).0, INK);
        assert!(out.pixels().any(|p| p.0 == PAPER));
        assert!(annotate_png(b"not an image", &marks).is_err());
    }

    #[test]
    fn notes_are_numbered_like_their_boxes() {
        assert_eq!(
            notes_text(&["Too dark".into(), " ".into()]),
            "Notes on the numbered boxes in the attached image:\n1. Too dark\n2. (no comment)"
        );
    }
}
