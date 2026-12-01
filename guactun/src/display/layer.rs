//! A layer of the remote display: a surface of pixels, and the state drawing operations use.

use std::cmp::{max, min};


/// The largest width or height of a layer, which bounds what a server makes the client
/// allocate.
pub const MAX_LAYER_SIDE: u32 = 16384;

/// The most bytes of pixels a layer may hold.
pub const MAX_LAYER_BYTES: usize = 512 * 1024 * 1024;


/// A rectangle of pixels, possibly out of the layer it is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {

    /// Create a rectangle from its corner and its size.
    pub fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self { x, y, width, height }
    }

    /// Return the part the two rectangles share, which may be empty.
    pub fn intersect(self, other: Rect) -> Rect {

        let left = max(self.x, other.x);
        let top = max(self.y, other.y);
        let right = min(self.x.saturating_add(self.width), other.x.saturating_add(other.width));
        let bottom = min(self.y.saturating_add(self.height), other.y.saturating_add(other.height));

        Rect { x: left, y: top, width: max(right - left, 0), height: max(bottom - top, 0) }

    }

    /// Return the smallest rectangle holding both.
    pub fn union(self, other: Rect) -> Rect {

        let left = min(self.x, other.x);
        let top = min(self.y, other.y);
        let right = max(self.x.saturating_add(self.width), other.x.saturating_add(other.width));
        let bottom = max(self.y.saturating_add(self.height), other.y.saturating_add(other.height));

        Rect { x: left, y: top, width: right - left, height: bottom - top }

    }

    /// Return true if the rectangle covers no pixel.
    pub fn is_empty(self) -> bool {
        self.width <= 0 || self.height <= 0
    }

}

/// A layer: its pixels, premultiplied RGBA with 8 bits per channel, and the state of the
/// drawing operations on it.
///
/// A layer is a visible layer, which the server places on its parent with `move`, or a buffer,
/// which is only drawn from and never shown. The default layer is the display.
#[derive(Debug, Clone)]
pub struct Layer {
    width: u32,
    height: u32,
    data: Vec<u8>,
    /// The rectangles of the current path, which the next fill or clip consumes.
    path: Vec<Rect>,
    /// What drawing is limited to, if anything is.
    clip: Option<Rect>,
    /// The clips saved by `push`.
    saved_clips: Vec<Option<Rect>>,
    /// Whether the layer grows to hold what is drawn on it, which a buffer does.
    pub autosize: bool,
    pub parent: i32,
    pub x: i32,
    pub y: i32,
    pub z: i32,
    /// The opacity of the layer when it is shown, from 0 to 255.
    pub opacity: u8,
}

impl Layer {

    /// Create a layer with no pixel, opaque, at the origin of its parent.
    pub fn new() -> Self {
        Self {
            width: 0,
            height: 0,
            data: Vec::new(),
            path: Vec::new(),
            clip: None,
            saved_clips: Vec::new(),
            autosize: false,
            parent: 0,
            x: 0,
            y: 0,
            z: 0,
            opacity: 255,
        }
    }

    /// Return the width of the layer in pixels.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Return the height of the layer in pixels.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// The pixels, row after row, premultiplied RGBA.
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// Return the rectangle of the pixels of the layer, which is at the origin.
    pub fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.width as i32, self.height as i32)
    }

    /// Resize the layer, keeping what remains of its pixels in place. Returns false, and keeps
    /// the layer as it is, if the new size is above the limits.
    pub fn resize(&mut self, width: u32, height: u32) -> bool {

        let bytes = (width as usize).saturating_mul(height as usize).saturating_mul(4);
        if width > MAX_LAYER_SIDE || height > MAX_LAYER_SIDE || bytes > MAX_LAYER_BYTES {
            return false;
        }

        if width == self.width && height == self.height {
            return true;
        }

        let mut data = vec![0; bytes];
        let kept_width = min(width, self.width) as usize * 4;

        for row in 0..min(height, self.height) as usize {
            let from = row * self.width as usize * 4;
            let to = row * width as usize * 4;
            data[to..to + kept_width].copy_from_slice(&self.data[from..from + kept_width]);
        }

        self.width = width;
        self.height = height;
        self.data = data;
        true

    }

    // --- Path and clip --- //

    /// Add a rectangle to the current path.
    pub fn add_rect(&mut self, rect: Rect) {
        self.fit(rect.x + rect.width, rect.y + rect.height);
        self.path.push(rect);
    }

    /// Grow the layer to reach a point, when it grows to hold what is drawn on it. A layer is
    /// never shrunk, and the origin does not move.
    fn fit(&mut self, right: i32, bottom: i32) {

        let (right, bottom) = (right.max(0) as u32, bottom.max(0) as u32);
        if !self.autosize || (right <= self.width && bottom <= self.height) {
            return;
        }

        // A size above the limits leaves the layer as it is, and the drawing is clipped.
        self.resize(right.max(self.width), bottom.max(self.height));

    }

    /// Limit the drawing to the current path, which is consumed. Only the bounding box of the
    /// path is kept, which is exact for the single rectangle servers clip to.
    pub fn clip_to_path(&mut self) {

        let first = self.path.first().copied();
        let Some(first) = first else { return };
        let bounds = self.path.iter().fold(first, |bounds, rect| bounds.union(*rect));
        self.path.clear();

        self.clip = Some(match self.clip {
            Some(clip) => clip.intersect(bounds),
            None => bounds,
        });

    }

    /// Save the clip, for a later [`pop`](Self::pop) to restore.
    pub fn push(&mut self) {
        self.saved_clips.push(self.clip);
    }

    /// Restore the clip [`push`](Self::push) saved, if one was.
    pub fn pop(&mut self) {
        if let Some(clip) = self.saved_clips.pop() {
            self.clip = clip;
        }
    }

    /// Forget the path, the clip and what was saved.
    pub fn reset(&mut self) {
        self.path.clear();
        self.clip = None;
        self.saved_clips.clear();
    }

    /// Return the part of a rectangle that can be drawn on: inside the layer and the clip.
    pub fn drawable(&self, rect: Rect) -> Rect {
        let rect = rect.intersect(self.bounds());
        match self.clip {
            Some(clip) => rect.intersect(clip),
            None => rect,
        }
    }

    // --- Drawing --- //

    /// Fill the current path, which is consumed, with a color given premultiplied.
    pub fn fill_path(&mut self, mask: u8, color: [u8; 4]) {

        let path = std::mem::take(&mut self.path);
        for &rect in &path {
            let area = self.drawable(rect);
            for row in area.y..area.y + area.height {
                let start = (row as usize * self.width as usize + area.x as usize) * 4;
                let pixels = &mut self.data[start..start + area.width as usize * 4];
                fill_row(mask, color, pixels);
            }
        }

        // The vector is given back for its capacity to be reused by the next path.
        self.path = path;
        self.path.clear();

    }

    /// Draw rows of premultiplied pixels, `width` pixels wide, at a position of the layer,
    /// with a composite mask.
    pub fn draw_pixels(&mut self, mask: u8, x: i32, y: i32, width: i32, pixels: &[u8]) {

        if width <= 0 {
            return;
        }

        let height = (pixels.len() / (width as usize * 4)) as i32;
        self.fit(x + width, y + height);
        let area = self.drawable(Rect::new(x, y, width, height));

        for row in area.y..area.y + area.height {

            let from = (((row - y) * width + (area.x - x)) as usize) * 4;
            let source = &pixels[from..from + area.width as usize * 4];
            let start = (row as usize * self.width as usize + area.x as usize) * 4;
            let target = &mut self.data[start..start + area.width as usize * 4];

            blend_row(mask, source, target);

        }

    }

    /// Draw rows of straight RGBA pixels, as decoded images give them.
    pub fn draw_straight_pixels(&mut self, mask: u8, x: i32, y: i32, width: i32, pixels: &[u8]) {

        if width <= 0 {
            return;
        }

        let height = (pixels.len() / (width as usize * 4)) as i32;
        self.fit(x + width, y + height);
        let area = self.drawable(Rect::new(x, y, width, height));

        for row in area.y..area.y + area.height {

            let from = (((row - y) * width + (area.x - x)) as usize) * 4;
            let source = &pixels[from..from + area.width as usize * 4];
            let start = (row as usize * self.width as usize + area.x as usize) * 4;
            let target = &mut self.data[start..start + area.width as usize * 4];

            for (src, dst) in source.chunks_exact(4).zip(target.chunks_exact_mut(4)) {
                let premultiplied = premultiply([src[0], src[1], src[2], src[3]]);
                blend_pixel(mask, premultiplied, dst);
            }

        }

    }

    /// Apply a raster operation of the transfer instruction, of the source pixels onto the
    /// pixels of the layer, on the color channels.
    pub fn transfer_pixels(&mut self, function: u8, x: i32, y: i32, width: i32, pixels: &[u8]) {

        if width <= 0 {
            return;
        }

        let height = (pixels.len() / (width as usize * 4)) as i32;
        self.fit(x + width, y + height);
        let area = self.drawable(Rect::new(x, y, width, height));

        for row in area.y..area.y + area.height {

            let from = (((row - y) * width + (area.x - x)) as usize) * 4;
            let source = &pixels[from..from + area.width as usize * 4];
            let start = (row as usize * self.width as usize + area.x as usize) * 4;
            let target = &mut self.data[start..start + area.width as usize * 4];

            for (src, dst) in source.chunks_exact(4).zip(target.chunks_exact_mut(4)) {
                for channel in 0..3 {
                    dst[channel] = raster_op(function, src[channel], dst[channel]);
                }
                // Only the operations that give the source back give its transparency.
                if function == 0x3 || function == 0xC {
                    dst[3] = src[3];
                }
            }

        }

    }

    /// Copy a rectangle of pixels, clipped to the layer, to the buffer, which is resized to
    /// hold it: returns its width, which is 0 when nothing was copied.
    pub fn read_rect(&self, rect: Rect, out: &mut Vec<u8>) -> (Rect, i32) {

        let area = rect.intersect(self.bounds());
        out.clear();

        if area.is_empty() {
            return (area, 0);
        }

        for row in area.y..area.y + area.height {
            let start = (row as usize * self.width as usize + area.x as usize) * 4;
            out.extend_from_slice(&self.data[start..start + area.width as usize * 4]);
        }

        (area, area.width)

    }

}

impl Default for Layer {
    fn default() -> Self {
        Self::new()
    }
}


// --- Pixels --- //

/// Premultiply a straight color.
#[inline]
pub fn premultiply(color: [u8; 4]) -> [u8; 4] {
    let alpha = u32::from(color[3]);
    let scale = |channel: u8| ((u32::from(channel) * alpha + 127) / 255) as u8;
    [scale(color[0]), scale(color[1]), scale(color[2]), color[3]]
}

/// Draw a premultiplied pixel on another, with a composite mask.
///
/// The mask has a bit for each of the four regions the two pixels cut their area into, as the
/// Guacamole protocol defines it: 8 keeps the source where there is no destination, 4 keeps the
/// source where both are, 2 keeps the destination where there is no source, and 1 keeps the
/// destination where both are. `OVER` is 14 and `SRC` is 12, for instance.
#[inline]
pub fn blend_pixel(mask: u8, src: [u8; 4], dst: &mut [u8]) {

    // The factor of each pixel is the part of the other one's alpha its regions keep.
    let source_alpha = u32::from(src[3]);
    let dest_alpha = u32::from(dst[3]);

    let mut source_factor = 0;
    let mut dest_factor = 0;

    if mask & 8 != 0 {
        source_factor += 255 - dest_alpha;
    }
    if mask & 4 != 0 {
        source_factor += dest_alpha;
    }
    if mask & 2 != 0 {
        dest_factor += 255 - source_alpha;
    }
    if mask & 1 != 0 {
        dest_factor += source_alpha;
    }

    for channel in 0..4 {
        let mixed = u32::from(src[channel]) * source_factor + u32::from(dst[channel]) * dest_factor;
        dst[channel] = min((mixed + 127) / 255, 255) as u8;
    }

}

/// Blend a row of premultiplied pixels onto another, the fast ways being taken when the mask
/// allows them.
fn blend_row(mask: u8, source: &[u8], target: &mut [u8]) {

    // SRC replaces what is there, and OVER does the same with what is opaque.
    if mask == 0xC {
        target.copy_from_slice(source);
        return;
    }

    for (src, dst) in source.chunks_exact(4).zip(target.chunks_exact_mut(4)) {
        match (mask, src[3]) {
            (0xE, 255) => dst.copy_from_slice(src),
            (0xE, 0) => {}
            _ => blend_pixel(mask, [src[0], src[1], src[2], src[3]], dst),
        }
    }

}

/// Fill a row of pixels with a premultiplied color.
fn fill_row(mask: u8, color: [u8; 4], pixels: &mut [u8]) {

    let replaces = mask == 0xC || (mask == 0xE && color[3] == 255);
    if replaces {
        for pixel in pixels.chunks_exact_mut(4) {
            pixel.copy_from_slice(&color);
        }
        return;
    }

    for pixel in pixels.chunks_exact_mut(4) {
        blend_pixel(mask, color, pixel);
    }

}

/// Apply a raster operation of the protocol to a channel: the function has a bit for each of
/// the four combinations of a source bit and a destination bit, the highest being for none of
/// them.
#[inline]
pub fn raster_op(function: u8, src: u8, dst: u8) -> u8 {

    let mut result = 0;
    if function & 8 != 0 {
        result |= !src & !dst;
    }
    if function & 4 != 0 {
        result |= !src & dst;
    }
    if function & 2 != 0 {
        result |= src & !dst;
    }
    if function & 1 != 0 {
        result |= src & dst;
    }

    result

}
