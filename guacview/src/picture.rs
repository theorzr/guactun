//! The picture of the remote desktop, shared between the task driving the connection and the
//! window showing it.

use std::path::Path;

use guactun::display::{Cursor, Frame};


/// What the window shows, kept as the pixels it draws: one `u32` each, `0x00RRGGBB`.
#[derive(Default)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u32>,
    pub cursor: CursorSprite,
    /// Where the server says the pointer is, used until the window knows where its own is.
    pub server_pointer: Option<(i32, i32)>,
    pub title: Option<String>,
    /// Why the connection ended, once it did.
    pub ended: Option<String>,
    /// Changes whenever the picture does.
    pub revision: u64,
    /// The parameters the server asked for, one list for each request, not yet asked for.
    pub prompts: Vec<Vec<String>>,
    /// The text the remote desktop copied, not yet put on the clipboard of the user.
    pub clipboard: Option<String>,
}

/// The image of the pointer, premultiplied RGBA.
#[derive(Default)]
pub struct CursorSprite {
    pub width: u32,
    pub height: u32,
    pub hotspot_x: i32,
    pub hotspot_y: i32,
    pub rgba: Vec<u8>,
}

impl Picture {

    /// Take the frame and the pointer of the display, reusing the buffers.
    pub fn update(&mut self, frame: Frame<'_>, cursor: &Cursor) {

        self.width = frame.width;
        self.height = frame.height;
        self.pixels.clear();
        let pixels = frame.rgba.chunks_exact(4).map(|pixel| rgb(pixel[0], pixel[1], pixel[2]));
        self.pixels.extend(pixels);

        self.cursor.width = cursor.width;
        self.cursor.height = cursor.height;
        self.cursor.hotspot_x = cursor.hotspot_x;
        self.cursor.hotspot_y = cursor.hotspot_y;
        self.cursor.rgba.clear();
        self.cursor.rgba.extend_from_slice(&cursor.rgba);

        self.server_pointer = cursor.visible.then_some((cursor.x, cursor.y));
        self.revision += 1;

    }

    /// Draw the picture onto a buffer of `width` by `height` pixels, which is black where
    /// the picture does not reach.
    pub fn draw_onto(&self, target: &mut [u32], width: usize, height: usize) {

        target.fill(0);

        let shown_width = width.min(self.width as usize);
        for row in 0..height.min(self.height as usize) {
            let from = row * self.width as usize;
            let to = row * width;
            target[to..to + shown_width].copy_from_slice(&self.pixels[from..from + shown_width]);
        }

    }

    /// Draw the pointer onto a buffer, its hotspot at the given position.
    pub fn draw_cursor_onto(
        &self,
        target: &mut [u32],
        width: usize,
        height: usize,
        x: i32,
        y: i32,
    ) {

        let sprite = &self.cursor;
        let (left, top) = (x - sprite.hotspot_x, y - sprite.hotspot_y);

        for row in 0..sprite.height as i32 {
            for column in 0..sprite.width as i32 {

                let (px, py) = (left + column, top + row);
                if px < 0 || py < 0 || px >= width as i32 || py >= height as i32 {
                    continue;
                }

                let from = (row as usize * sprite.width as usize + column as usize) * 4;
                let Some(src) = sprite.rgba.get(from..from + 4) else { continue };

                let dst = &mut target[py as usize * width + px as usize];
                *dst = over(*dst, [src[0], src[1], src[2], src[3]]);

            }
        }

    }

    /// Write the picture to a PNG file.
    pub fn save_png(&self, path: &Path) -> Result<(), image::ImageError> {

        let mut rgb_bytes = Vec::with_capacity(self.pixels.len() * 3);
        for &pixel in &self.pixels {
            rgb_bytes.extend_from_slice(&[(pixel >> 16) as u8, (pixel >> 8) as u8, pixel as u8]);
        }

        image::save_buffer(path, &rgb_bytes, self.width, self.height, image::ColorType::Rgb8)

    }

}

/// Pack a color, over black, which is how a premultiplied pixel reads.
#[inline]
fn rgb(red: u8, green: u8, blue: u8) -> u32 {
    u32::from(red) << 16 | u32::from(green) << 8 | u32::from(blue)
}

/// Draw a premultiplied pixel over a packed one.
#[inline]
fn over(dst: u32, src: [u8; 4]) -> u32 {

    let keep = 255 - u32::from(src[3]);
    let mix = |shift: u32, source: u8| {
        let below = (dst >> shift & 0xFF) * keep / 255;
        (below + u32::from(source)).min(255) << shift
    };

    mix(16, src[0]) | mix(8, src[1]) | mix(0, src[2])

}
