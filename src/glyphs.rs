use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{ConnectionExt as _, Gcontext, ImageFormat, Window};
use x11rb::rust_connection::RustConnection;

use crate::capture::{ByteOrder, Masks};

pub const GLYPH_WIDTH: usize = 5;
pub const GLYPH_HEIGHT: usize = 7;
pub const GLYPH_SPACING: usize = 1;

type Bitmap = [u8; GLYPH_WIDTH];

const FONT: &[(char, Bitmap)] = &[
    (' ', [0x00, 0x00, 0x00, 0x00, 0x00]),
    ('!', [0x00, 0x00, 0x5f, 0x00, 0x00]),
    ('"', [0x00, 0x07, 0x00, 0x07, 0x00]),
    ('#', [0x14, 0x7f, 0x14, 0x7f, 0x14]),
    ('$', [0x24, 0x2a, 0x7f, 0x2a, 0x12]),
    ('%', [0x23, 0x13, 0x08, 0x64, 0x62]),
    ('&', [0x36, 0x49, 0x55, 0x22, 0x50]),
    ('\'', [0x00, 0x05, 0x03, 0x00, 0x00]),
    ('(', [0x00, 0x1c, 0x22, 0x41, 0x00]),
    (')', [0x00, 0x41, 0x22, 0x1c, 0x00]),
    ('*', [0x14, 0x08, 0x3e, 0x08, 0x14]),
    ('+', [0x08, 0x08, 0x3e, 0x08, 0x08]),
    (',', [0x00, 0x50, 0x30, 0x00, 0x00]),
    ('-', [0x08, 0x08, 0x08, 0x08, 0x08]),
    ('.', [0x00, 0x60, 0x60, 0x00, 0x00]),
    ('/', [0x20, 0x10, 0x08, 0x04, 0x02]),
    ('0', [0x3e, 0x51, 0x49, 0x45, 0x3e]),
    ('1', [0x00, 0x42, 0x7f, 0x40, 0x00]),
    ('2', [0x42, 0x61, 0x51, 0x49, 0x46]),
    ('3', [0x21, 0x41, 0x45, 0x4b, 0x31]),
    ('4', [0x18, 0x14, 0x12, 0x7f, 0x10]),
    ('5', [0x27, 0x45, 0x45, 0x45, 0x3d]),
    ('6', [0x3c, 0x4a, 0x49, 0x49, 0x30]),
    ('7', [0x01, 0x71, 0x09, 0x05, 0x03]),
    ('8', [0x36, 0x49, 0x49, 0x49, 0x36]),
    ('9', [0x06, 0x49, 0x49, 0x29, 0x1e]),
    (':', [0x00, 0x36, 0x36, 0x00, 0x00]),
    (';', [0x00, 0x56, 0x36, 0x00, 0x00]),
    ('<', [0x08, 0x14, 0x22, 0x41, 0x00]),
    ('=', [0x14, 0x14, 0x14, 0x14, 0x14]),
    ('>', [0x00, 0x41, 0x22, 0x14, 0x08]),
    ('?', [0x02, 0x01, 0x51, 0x09, 0x06]),
    ('@', [0x32, 0x49, 0x79, 0x41, 0x3e]),
    ('A', [0x7e, 0x11, 0x11, 0x11, 0x7e]),
    ('B', [0x7f, 0x49, 0x49, 0x49, 0x36]),
    ('C', [0x3e, 0x41, 0x41, 0x41, 0x22]),
    ('D', [0x7f, 0x41, 0x41, 0x22, 0x1c]),
    ('E', [0x7f, 0x49, 0x49, 0x49, 0x41]),
    ('F', [0x7f, 0x09, 0x09, 0x01, 0x01]),
    ('G', [0x3e, 0x41, 0x49, 0x49, 0x7a]),
    ('H', [0x7f, 0x08, 0x08, 0x08, 0x7f]),
    ('I', [0x00, 0x41, 0x7f, 0x41, 0x00]),
    ('J', [0x20, 0x40, 0x41, 0x3f, 0x01]),
    ('K', [0x7f, 0x08, 0x14, 0x22, 0x41]),
    ('L', [0x7f, 0x40, 0x40, 0x40, 0x40]),
    ('M', [0x7f, 0x02, 0x0c, 0x02, 0x7f]),
    ('N', [0x7f, 0x04, 0x08, 0x10, 0x7f]),
    ('O', [0x3e, 0x41, 0x41, 0x41, 0x3e]),
    ('P', [0x7f, 0x09, 0x09, 0x09, 0x06]),
    ('Q', [0x3e, 0x41, 0x51, 0x21, 0x5e]),
    ('R', [0x7f, 0x09, 0x19, 0x29, 0x46]),
    ('S', [0x46, 0x49, 0x49, 0x49, 0x31]),
    ('T', [0x01, 0x01, 0x7f, 0x01, 0x01]),
    ('U', [0x3f, 0x40, 0x40, 0x40, 0x3f]),
    ('V', [0x1f, 0x20, 0x40, 0x20, 0x1f]),
    ('W', [0x7f, 0x20, 0x18, 0x20, 0x7f]),
    ('X', [0x63, 0x14, 0x08, 0x14, 0x63]),
    ('Y', [0x07, 0x08, 0x70, 0x08, 0x07]),
    ('Z', [0x61, 0x51, 0x49, 0x45, 0x43]),
    ('[', [0x00, 0x7f, 0x41, 0x41, 0x00]),
    ('\\', [0x02, 0x04, 0x08, 0x10, 0x20]),
    (']', [0x00, 0x41, 0x41, 0x7f, 0x00]),
    ('^', [0x04, 0x02, 0x01, 0x02, 0x04]),
    ('_', [0x40, 0x40, 0x40, 0x40, 0x40]),
    ('`', [0x00, 0x01, 0x02, 0x04, 0x00]),
    ('a', [0x20, 0x54, 0x54, 0x54, 0x78]),
    ('b', [0x7f, 0x48, 0x44, 0x44, 0x38]),
    ('c', [0x38, 0x44, 0x44, 0x44, 0x20]),
    ('d', [0x38, 0x44, 0x44, 0x48, 0x7f]),
    ('e', [0x38, 0x54, 0x54, 0x54, 0x18]),
    ('f', [0x08, 0x7e, 0x09, 0x01, 0x02]),
    ('g', [0x0c, 0x52, 0x52, 0x52, 0x3e]),
    ('h', [0x7f, 0x08, 0x04, 0x04, 0x78]),
    ('i', [0x00, 0x44, 0x7d, 0x40, 0x00]),
    ('j', [0x20, 0x40, 0x44, 0x3d, 0x00]),
    ('k', [0x7f, 0x10, 0x28, 0x44, 0x00]),
    ('l', [0x00, 0x41, 0x7f, 0x40, 0x00]),
    ('m', [0x7c, 0x04, 0x18, 0x04, 0x78]),
    ('n', [0x7c, 0x08, 0x04, 0x04, 0x78]),
    ('o', [0x38, 0x44, 0x44, 0x44, 0x38]),
    ('p', [0x7c, 0x14, 0x14, 0x14, 0x0c]),
    ('q', [0x7c, 0x44, 0x44, 0x44, 0x3c]),
    ('r', [0x7c, 0x08, 0x04, 0x04, 0x08]),
    ('s', [0x48, 0x54, 0x54, 0x54, 0x20]),
    ('t', [0x04, 0x3f, 0x44, 0x40, 0x20]),
    ('u', [0x3c, 0x40, 0x40, 0x20, 0x7c]),
    ('v', [0x1c, 0x20, 0x40, 0x20, 0x1c]),
    ('w', [0x3c, 0x40, 0x30, 0x40, 0x3c]),
    ('x', [0x44, 0x28, 0x10, 0x28, 0x44]),
    ('y', [0x0c, 0x50, 0x50, 0x50, 0x3c]),
    ('z', [0x44, 0x64, 0x54, 0x4c, 0x44]),
    ('{', [0x00, 0x08, 0x36, 0x41, 0x00]),
    ('|', [0x00, 0x00, 0x7f, 0x00, 0x00]),
    ('}', [0x00, 0x41, 0x36, 0x08, 0x00]),
    ('~', [0x08, 0x04, 0x08, 0x10, 0x08]),
    ('ç', [0x38, 0x44, 0x44, 0x44, 0x60]),
    ('ğ', [0x0c, 0x53, 0x53, 0x53, 0x3e]),
    ('ı', [0x00, 0x40, 0x7c, 0x40, 0x00]),
    ('İ', [0x00, 0x45, 0x7c, 0x40, 0x00]),
    ('ö', [0x38, 0x45, 0x44, 0x45, 0x38]),
    ('ş', [0x48, 0x54, 0x94, 0x54, 0x20]),
    ('ü', [0x3c, 0x41, 0x40, 0x21, 0x7c]),
];

pub fn glyph(character: char) -> Option<Bitmap> {
    FONT.iter()
        .find(|(candidate, _)| *candidate == character)
        .map(|(_, bitmap)| *bitmap)
}

pub fn text_width(characters: usize, scale: u32) -> u32 {
    if characters == 0 {
        return 0;
    }
    let cells = characters * (GLYPH_WIDTH + GLYPH_SPACING) - GLYPH_SPACING;
    (cells as u32) * scale
}

pub fn char_advance(scale: u32) -> u32 {
    ((GLYPH_WIDTH + GLYPH_SPACING) as u32) * scale
}

pub fn pixel_value(color: [u8; 3], masks: &Masks) -> u32 {
    channel_value(color[0], masks.red)
        | channel_value(color[1], masks.green)
        | channel_value(color[2], masks.blue)
}

fn channel_value(value: u8, mask: u32) -> u32 {
    if mask == 0 {
        return 0;
    }
    let bits = mask.count_ones();
    let shift = mask.trailing_zeros();
    let packed = if bits >= 8 {
        u32::from(value) >> (bits - 8)
    } else {
        u32::from(value) >> (8 - bits)
    };
    packed << shift
}

pub struct Surface {
    width: u32,
    height: u32,
    masks: Masks,
    byte_order: ByteOrder,
    pixels: Vec<u8>,
}

impl Surface {
    pub fn new(width: u32, height: u32, masks: Masks, byte_order: ByteOrder) -> Surface {
        let size = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .unwrap_or(0);
        Surface {
            width,
            height,
            masks,
            byte_order,
            pixels: vec![0; size],
        }
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn data(&self) -> &[u8] {
        &self.pixels
    }

    pub fn fill(&mut self, color: [u8; 3]) {
        self.fill_rect(0, 0, self.width as i32, self.height as i32, color);
    }

    pub fn fill_rect(&mut self, x: i32, y: i32, width: i32, height: i32, color: [u8; 3]) {
        let pixel = pixel_value(color, &self.masks);
        for row in y.max(0)..(y + height).min(self.height as i32) {
            for column in x.max(0)..(x + width).min(self.width as i32) {
                self.write_pixel(column as u32, row as u32, pixel);
            }
        }
    }

    pub fn draw_text(&mut self, x: i32, y: i32, text: &str, scale: u32, color: [u8; 3]) -> i32 {
        let mut pen = x;
        for character in text.chars() {
            if let Some(bitmap) = glyph(character) {
                for (column, bits) in bitmap.iter().enumerate() {
                    for row in 0..GLYPH_HEIGHT {
                        if bits & (1 << row) != 0 {
                            self.fill_rect(
                                pen + (column as u32 * scale) as i32,
                                y + (row as u32 * scale) as i32,
                                scale as i32,
                                scale as i32,
                                color,
                            );
                        }
                    }
                }
            }
            pen += char_advance(scale) as i32;
        }
        pen
    }

    fn write_pixel(&mut self, x: u32, y: u32, pixel: u32) {
        let offset = (y as usize * self.width as usize + x as usize) * 4;
        if offset + 4 > self.pixels.len() {
            return;
        }
        let bytes = match self.byte_order {
            ByteOrder::Little => pixel.to_le_bytes(),
            ByteOrder::Big => pixel.to_be_bytes(),
        };
        self.pixels[offset..offset + 4].copy_from_slice(&bytes);
    }
}

pub fn put_surface(
    conn: &RustConnection,
    gc: Gcontext,
    window: Window,
    depth: u8,
    surface: &Surface,
) -> Result<(), String> {
    let width = surface.width() as u16;
    let height = surface.height() as u16;
    let bytes_per_row = width as usize * 4;
    if bytes_per_row == 0 {
        return Ok(());
    }
    const MAX_SLICE_BYTES: usize = 131072;
    let rows_per_slice = (MAX_SLICE_BYTES / bytes_per_row).max(1) as u16;
    let data = surface.data();
    let mut y = 0u16;
    while y < height {
        let rows = rows_per_slice.min(height - y);
        let start = y as usize * bytes_per_row;
        let end = start + rows as usize * bytes_per_row;
        conn.put_image(
            ImageFormat::Z_PIXMAP,
            window,
            gc,
            width,
            rows,
            0,
            y as i16,
            0,
            depth,
            &data[start..end],
        )
        .map_err(|error| error.to_string())?;
        y += rows;
    }
    conn.flush().map_err(|error| error.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRUECOLOR: Masks = Masks {
        red: 0xff0000,
        green: 0xff00,
        blue: 0xff,
    };

    #[test]
    fn font_covers_the_dialog_alphabet() {
        for character in "Screen capture permission Auto-deny in 30 s".chars() {
            assert!(glyph(character).is_some(), "missing glyph {character}");
        }
        for character in
            "Ekran görüntüsü izni İzin ver Reddet alınıyor içinde ç ğ ı İ ö ş ü".chars()
        {
            if character == ' ' {
                continue;
            }
            assert!(glyph(character).is_some(), "missing glyph {character}");
        }
        assert!(glyph('é').is_none());
    }

    #[test]
    fn text_width_measures_the_advance() {
        assert_eq!(text_width(0, 2), 0);
        assert_eq!(text_width(1, 2), 10);
        assert_eq!(text_width(3, 2), 34);
        assert_eq!(text_width(1, 1), 5);
    }

    #[test]
    fn pixel_values_follow_the_channel_masks() {
        assert_eq!(pixel_value([255, 0, 0], &TRUECOLOR), 0xff0000);
        assert_eq!(pixel_value([0, 255, 0], &TRUECOLOR), 0x00ff00);
        assert_eq!(pixel_value([0x10, 0x20, 0x30], &TRUECOLOR), 0x102030);
        assert_eq!(
            pixel_value(
                [255, 255, 255],
                &Masks {
                    red: 0,
                    green: 0,
                    blue: 0
                }
            ),
            0
        );
    }

    #[test]
    fn fill_rect_clips_to_the_surface() {
        let mut surface = Surface::new(4, 4, TRUECOLOR, ByteOrder::Little);
        surface.fill_rect(-2, 0, 6, 2, [10, 20, 30]);
        surface.fill_rect(-2, 3, 6, 3, [10, 20, 30]);
        surface.fill_rect(1, 2, 2, 1, [255, 0, 0]);
        for row in 0..2 {
            for column in 0..4 {
                assert_eq!(pixel_at(&surface, column, row), [10, 20, 30]);
            }
        }
        for row in 3..4 {
            for column in 0..4 {
                assert_eq!(pixel_at(&surface, column, row), [10, 20, 30]);
            }
        }
        assert_eq!(pixel_at(&surface, 1, 2), [255, 0, 0]);
        assert_eq!(pixel_at(&surface, 3, 2), [0, 0, 0]);
    }

    #[test]
    fn draw_text_paints_glyph_pixels_and_advances() {
        let mut surface = Surface::new(40, 10, TRUECOLOR, ByteOrder::Little);
        let end = surface.draw_text(0, 0, "l", 1, [1, 2, 3]);
        assert_eq!(end, 6);
        assert!(surface.data().contains(&1));
        assert!(surface.data().contains(&2));
        let mut counted = Surface::new(40, 10, TRUECOLOR, ByteOrder::Little);
        counted.draw_text(0, 0, "  ", 1, [1, 2, 3]);
        assert!(counted.data().iter().all(|byte| *byte == 0));
    }

    #[test]
    fn surfaces_use_the_reported_byte_order() {
        let mut little = Surface::new(1, 1, TRUECOLOR, ByteOrder::Little);
        little.fill([0x10, 0x20, 0x30]);
        assert_eq!(&little.data()[..4], &[0x30, 0x20, 0x10, 0x00]);
        let mut big = Surface::new(1, 1, TRUECOLOR, ByteOrder::Big);
        big.fill([0x10, 0x20, 0x30]);
        assert_eq!(&big.data()[..4], &[0x00, 0x10, 0x20, 0x30]);
    }

    fn pixel_at(surface: &Surface, x: u32, y: u32) -> [u8; 3] {
        let offset = (y as usize * surface.width as usize + x as usize) * 4;
        let data = surface.data();
        [data[offset + 2], data[offset + 1], data[offset]]
    }
}
