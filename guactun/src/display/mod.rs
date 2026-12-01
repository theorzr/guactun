//! The remote display: the layers a server draws on, and the instructions that draw on them.
//!
//! [`Display`] follows the instructions of a connection and keeps the picture they make, in
//! memory, without any window: a renderer shows [`Display::frame`], and the server is
//! answered as [`Event`] says. It is given [`Instruction`]s, which are already understood, and
//! decodes images, so that what is kept is pixels.
//!
//! Layer 0 is the display, the layers above it are shown on it where the server moves them,
//! and the negative ones are buffers the server draws from. Of the paths the protocol has,
//! only rectangles are drawn, since that is what servers fill and clip to, and strokes, curves,
//! lines and the transformations are ignored.

use std::io::Cursor as IoCursor;
use std::collections::BTreeMap;

use image::{ImageReader, Limits};
use thiserror::Error;

use crate::protocol::{Instruction, decode_base64, elements};


mod layer;

pub use layer::{Layer, MAX_LAYER_BYTES, MAX_LAYER_SIDE, Rect, blend_pixel, premultiply, raster_op};


/// The most bytes of encoded data an image of the server may be made of.
const MAX_IMAGE_BYTES: usize = 64 * 1024 * 1024;

/// An instruction that cannot be drawn.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DisplayError {
    /// The data of an image is not one that can be decoded.
    #[error("Image cannot be decoded: {0}")]
    Decode(String),
    /// A layer or an image of the server is beyond the limits, which the text names.
    #[error("{0} exceeds the limits")]
    TooLarge(&'static str),
}

/// What an instruction means for whoever shows the display, beyond what it drew.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event<'a> {
    /// Nothing more than the display being updated, or the instruction being ignored.
    None,
    /// The frame is complete, as the server's `sync` says, with its timestamp. The server is
    /// to be answered with it, see [`Instruction::Sync`], once the frame is shown.
    Sync(&'a str),
    /// The data of an image arrived, which is to be acknowledged with [`Instruction::Ack`].
    Ack(u32),
    /// The pointer or its image changed, see [`Display::cursor`].
    Cursor,
    /// The server gave a name to the connection.
    Name(&'a str),
    /// The server failed, with a message and a status code of Guacamole.
    Error { message: &'a str, status: &'a str },
    /// The server ended the connection.
    Disconnect,
}

/// The pointer of the remote desktop.
#[derive(Debug, Clone, Default)]
pub struct Cursor {
    pub x: i32,
    pub y: i32,
    /// The point of the image that is at the position of the pointer.
    pub hotspot_x: i32,
    pub hotspot_y: i32,
    pub width: u32,
    pub height: u32,
    /// The image, premultiplied RGBA.
    pub rgba: Vec<u8>,
    /// Whether the server has told where the pointer is.
    pub visible: bool,
}

/// The picture of the display, to be shown: layer 0 with the layers above it drawn on it.
#[derive(Debug, Clone, Copy)]
pub struct Frame<'a> {
    pub width: u32,
    pub height: u32,
    /// The pixels, row after row, premultiplied RGBA: over black, the color channels are
    /// the picture.
    pub rgba: &'a [u8],
}

/// An image being received.
struct ImageStream {
    stream: u32,
    mask: u8,
    layer: i32,
    x: i32,
    y: i32,
    data: Vec<u8>,
}

/// The state of the display of a connection.
pub struct Display {
    layers: BTreeMap<i32, Layer>,
    images: Vec<ImageStream>,
    /// The buffers of finished images, kept to be used by the next ones.
    spare: Vec<Vec<u8>>,
    /// The pixels being copied from a layer to another.
    scratch: Vec<u8>,
    /// The layers composed into one, when there are some above the display.
    composed: Vec<u8>,
    order: Vec<i32>,
    cursor: Cursor,
    generation: u64,
    /// How many instructions of each opcode were given that the display does not know.
    unsupported: BTreeMap<String, u64>,
}

impl Default for Display {
    fn default() -> Self {
        Self::new()
    }
}

impl Display {

    /// Create a display with no layer.
    pub fn new() -> Self {
        Self {
            layers: BTreeMap::new(),
            images: Vec::new(),
            spare: Vec::new(),
            scratch: Vec::new(),
            composed: Vec::new(),
            order: Vec::new(),
            cursor: Cursor::default(),
            generation: 0,
            unsupported: BTreeMap::new(),
        }
    }

    /// Return how many instructions of each opcode were given that the display does not know,
    /// which are the ones that draw nothing of what the server meant to show, such as the
    /// strokes and the curves.
    pub fn unsupported(&self) -> &BTreeMap<String, u64> {
        &self.unsupported
    }

    /// Return a number that changes whenever something was drawn, which tells whether the
    /// frame has to be shown again.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Return the pointer of the remote desktop.
    pub fn cursor(&self) -> &Cursor {
        &self.cursor
    }

    /// Return a layer, if the server created it.
    pub fn layer(&self, index: i32) -> Option<&Layer> {
        self.layers.get(&index)
    }

    /// Return the picture to show. The layers above the display are composed onto it, which
    /// costs a copy of the picture, only made when there are some.
    pub fn frame(&mut self) -> Frame<'_> {
        self.prepare_frame();
        self.current_frame()
    }

    /// Return the picture to show, and the pointer to draw on it.
    pub fn frame_and_cursor(&mut self) -> (Frame<'_>, &Cursor) {
        self.prepare_frame();
        (self.current_frame(), &self.cursor)
    }

    /// Compose the layers above the display, if there are some, into the buffer the frame is
    /// made of.
    fn prepare_frame(&mut self) {

        self.layers.entry(0).or_default();

        self.order.clear();
        for (&index, layer) in &self.layers {
            let shown = layer.opacity > 0 && layer.width() > 0 && is_shown(&self.layers, index);
            if index > 0 && shown {
                self.order.push(index);
            }
        }

        if self.order.is_empty() {
            return;
        }

        // The layers are drawn from the lowest to the highest, the oldest first among equals.
        let layers = &self.layers;
        self.order.sort_by_key(|index| layers[index].z);

        let base = &self.layers[&0];
        self.composed.clear();
        self.composed.extend_from_slice(base.data());

        let (width, height) = (base.width() as i32, base.height() as i32);
        for &index in &self.order {

            let layer = &self.layers[&index];
            let (mut x, mut y) = (layer.x, layer.y);
            let mut parent = layer.parent;
            for _ in 0..16 {
                match self.layers.get(&parent) {
                    Some(parent_layer) if parent > 0 => {
                        x += parent_layer.x;
                        y += parent_layer.y;
                        parent = parent_layer.parent;
                    }
                    _ => break,
                }
            }

            compose(&mut self.composed, width, height, layer, x, y);

        }

    }

    /// The frame [`prepare_frame`](Self::prepare_frame) made ready.
    fn current_frame(&self) -> Frame<'_> {

        let base = &self.layers[&0];
        let rgba = if self.order.is_empty() { base.data() } else { &self.composed };

        Frame { width: base.width(), height: base.height(), rgba }

    }

    /// Follow an instruction of the server. The ones that are not about the display are
    /// ignored, and an error does not harm the display: the next instruction can be applied.
    pub fn apply<'a>(&mut self, instruction: Instruction<'a>) -> Result<Event<'a>, DisplayError> {

        match instruction {

            Instruction::Size { layer, width, height } => {
                if !self.layer_mut(layer).resize(width, height) {
                    return Err(DisplayError::TooLarge("The size of a layer"));
                }
            }

            Instruction::Rect { layer, x, y, width, height } => {
                self.layer_mut(layer).add_rect(Rect::new(x, y, width, height));
                return Ok(Event::None);
            }

            Instruction::Clip { layer } => {
                self.layer_mut(layer).clip_to_path();
                return Ok(Event::None);
            }

            Instruction::Push { layer } => {
                self.layer_mut(layer).push();
                return Ok(Event::None);
            }

            Instruction::Pop { layer } => {
                self.layer_mut(layer).pop();
                return Ok(Event::None);
            }

            Instruction::Reset { layer } => {
                self.layer_mut(layer).reset();
                return Ok(Event::None);
            }

            Instruction::Cfill { mask, layer, red, green, blue, alpha } => {
                self.layer_mut(layer).fill_path(mask, premultiply([red, green, blue, alpha]));
            }

            Instruction::Copy {
                src_layer,
                src_x,
                src_y,
                src_width,
                src_height,
                mask,
                dst_layer,
                dst_x,
                dst_y,
            } => {
                let source = Rect::new(src_x, src_y, src_width, src_height);
                self.copy(src_layer, source, mask, dst_layer, dst_x, dst_y);
            }

            Instruction::Transfer {
                src_layer,
                src_x,
                src_y,
                src_width,
                src_height,
                function,
                dst_layer,
                dst_x,
                dst_y,
            } => {
                let source = Rect::new(src_x, src_y, src_width, src_height);
                self.transfer(src_layer, source, function, dst_layer, dst_x, dst_y);
            }

            Instruction::Img { stream, mask, layer, x, y, .. } => {
                let mut data = self.spare.pop().unwrap_or_default();
                data.clear();
                self.images.push(ImageStream { stream, mask, layer, x, y, data });
                return Ok(Event::None);
            }

            Instruction::Blob { stream, data } => {

                let image = self.images.iter_mut().find(|image| image.stream == stream);
                let Some(image) = image else {
                    return Ok(Event::None);
                };

                if decode_base64(data, &mut image.data).is_err() {
                    return Err(DisplayError::Decode("Invalid base64".to_owned()));
                }

                if image.data.len() > MAX_IMAGE_BYTES {
                    return Err(DisplayError::TooLarge("An image"));
                }

                return Ok(Event::Ack(stream));

            }

            Instruction::End { stream } => {

                let position = self.images.iter().position(|image| image.stream == stream);
                let Some(position) = position else {
                    return Ok(Event::None);
                };

                let image = self.images.swap_remove(position);
                let (layer, mask, x, y) = (image.layer, image.mask, image.x, image.y);
                let result = self.draw_image(layer, mask, x, y, &image.data);
                self.spare.push(image.data);
                result?;

            }

            // The images the older protocol sends whole, in one instruction.
            Instruction::InlineImage { mask, layer, x, y, data } => {
                let mut bytes = std::mem::take(&mut self.scratch);
                bytes.clear();
                let decoded = decode_base64(data, &mut bytes);
                let result = match decoded {
                    Ok(()) => self.draw_image(layer, mask, x, y, &bytes),
                    Err(_) => Err(DisplayError::Decode("Invalid base64".to_owned())),
                };
                self.scratch = bytes;
                result?;
            }

            Instruction::Cursor { hotspot_x, hotspot_y, layer, x, y, width, height } => {

                let source = Rect::new(x, y, width, height);
                let mut rgba = std::mem::take(&mut self.cursor.rgba);

                let area = match self.layers.get(&layer) {
                    Some(layer) => layer.read_rect(source, &mut rgba).0,
                    None => Rect::new(0, 0, 0, 0),
                };

                self.cursor.rgba = rgba;
                self.cursor.width = area.width as u32;
                self.cursor.height = area.height as u32;
                self.cursor.hotspot_x = hotspot_x;
                self.cursor.hotspot_y = hotspot_y;

                self.generation += 1;
                return Ok(Event::Cursor);

            }

            Instruction::Mouse { x, y, .. } => {
                self.cursor.x = x;
                self.cursor.y = y;
                self.cursor.visible = true;
                self.generation += 1;
                return Ok(Event::Cursor);
            }

            Instruction::Move { layer, parent, x, y, z } => {
                if layer > 0 && parent >= 0 {
                    let layer = self.layer_mut(layer);
                    layer.parent = parent;
                    layer.x = x;
                    layer.y = y;
                    layer.z = z;
                }
            }

            Instruction::Shade { layer, opacity } => {
                if layer >= 0 {
                    self.layer_mut(layer).opacity = opacity;
                }
            }

            Instruction::Dispose { layer } => {
                if layer != 0 {
                    self.layers.remove(&layer);
                }
            }

            Instruction::Sync { timestamp } => return Ok(Event::Sync(timestamp)),
            Instruction::Name { name } => return Ok(Event::Name(name)),
            Instruction::Error { message, status } => return Ok(Event::Error { message, status }),
            Instruction::Disconnect => return Ok(Event::Disconnect),

            Instruction::Other(wire) => {
                let opcode = elements(wire).next().unwrap_or_default();
                match self.unsupported.get_mut(opcode) {
                    Some(count) => *count += 1,
                    None => {
                        self.unsupported.insert(opcode.to_owned(), 1);
                    }
                }
                return Ok(Event::None);
            }

            // The streams are those of `Streams`, and the rest is not about the display.
            _ => return Ok(Event::None),

        }

        self.generation += 1;
        Ok(Event::None)

    }

    /// Return a layer, which is created if there is none: a buffer grows to hold what is
    /// drawn on it, so that the server does not have to give it a size.
    fn layer_mut(&mut self, index: i32) -> &mut Layer {
        self.layers.entry(index).or_insert_with(|| {
            let mut layer = Layer::new();
            layer.autosize = index < 0;
            layer
        })
    }

    /// Draw a rectangle of a layer onto another, or onto itself.
    fn copy(&mut self, source: i32, rect: Rect, mask: u8, target: i32, x: i32, y: i32) {

        let mut pixels = std::mem::take(&mut self.scratch);

        if let Some(layer) = self.layers.get(&source) {
            let (area, width) = layer.read_rect(rect, &mut pixels);
            if width > 0 {
                let (x, y) = (x + area.x - rect.x, y + area.y - rect.y);
                self.layer_mut(target).draw_pixels(mask, x, y, width, &pixels);
            }
        }

        self.scratch = pixels;

    }

    /// Apply a raster operation of a rectangle of a layer onto another.
    fn transfer(&mut self, source: i32, rect: Rect, function: u8, target: i32, x: i32, y: i32) {

        // Replacing is a copy, and 5 leaves the destination as it is.
        if function == 0x5 {
            return;
        }

        let mut pixels = std::mem::take(&mut self.scratch);

        if let Some(layer) = self.layers.get(&source) {
            let (area, width) = layer.read_rect(rect, &mut pixels);
            if width > 0 {
                let (x, y) = (x + area.x - rect.x, y + area.y - rect.y);
                let target = self.layer_mut(target);
                match function {
                    0x3 => target.draw_pixels(0xC, x, y, width, &pixels),
                    _ => target.transfer_pixels(function, x, y, width, &pixels),
                }
            }
        }

        self.scratch = pixels;

    }

    /// Decode an image, of any format that is known, and draw it.
    fn draw_image(
        &mut self,
        layer: i32,
        mask: u8,
        x: i32,
        y: i32,
        data: &[u8],
    ) -> Result<(), DisplayError> {

        let mut limits = Limits::default();
        limits.max_image_width = Some(MAX_LAYER_SIDE);
        limits.max_image_height = Some(MAX_LAYER_SIDE);
        limits.max_alloc = Some(MAX_LAYER_BYTES as u64);

        let reader = ImageReader::new(IoCursor::new(data)).with_guessed_format();
        let mut reader = reader.map_err(|err| DisplayError::Decode(err.to_string()))?;
        reader.limits(limits);

        let image = reader.decode().map_err(|err| DisplayError::Decode(err.to_string()))?;
        let rgba = image.to_rgba8();

        self.layer_mut(layer).draw_straight_pixels(mask, x, y, rgba.width() as i32, rgba.as_raw());
        Ok(())

    }

}

/// Return true if a visible layer is on the display, through its parents.
fn is_shown(layers: &BTreeMap<i32, Layer>, index: i32) -> bool {

    let mut current = index;
    for _ in 0..16 {
        let Some(layer) = layers.get(&current) else { return false };
        if layer.parent == 0 {
            return true;
        }
        current = layer.parent;
    }

    false

}

/// Draw a layer onto the composed picture at a position, with the opacity of the layer.
fn compose(target: &mut [u8], width: i32, height: i32, layer: &Layer, x: i32, y: i32) {

    let bounds = Rect::new(0, 0, width, height);
    let area = Rect::new(x, y, layer.width() as i32, layer.height() as i32).intersect(bounds);
    let opacity = u32::from(layer.opacity);

    for row in area.y..area.y + area.height {

        let from = (((row - y) * layer.width() as i32 + (area.x - x)) as usize) * 4;
        let source = &layer.data()[from..from + area.width as usize * 4];
        let start = (row as usize * width as usize + area.x as usize) * 4;
        let pixels = &mut target[start..start + area.width as usize * 4];

        for (src, dst) in source.chunks_exact(4).zip(pixels.chunks_exact_mut(4)) {
            let scale = |channel: u8| ((u32::from(channel) * opacity + 127) / 255) as u8;
            blend_pixel(0xE, [scale(src[0]), scale(src[1]), scale(src[2]), scale(src[3])], dst);
        }

    }

}
