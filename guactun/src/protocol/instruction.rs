//! The unit of the Guacamole protocol, an instruction, understood.
//!
//! On the wire an instruction is text: `LENGTH.VALUE` elements separated by `,` and ended by
//! `;`, the first element being the opcode and the others the arguments, and a length counting
//! code points, not bytes. [`Instruction`] is what that text means, with the arguments of each
//! instruction read: what acts on one, such as a [`Display`](crate::display::Display), is given
//! numbers and texts of the right kind and never parses anything.

use std::fmt::{self, Display};

use super::parser::{ParseError, scan};


/// How many arguments of an instruction are read, which is more than any of these has.
const MAX_ARGS: usize = 12;


/// An instruction, in either direction: what a server asks a client to do, and what a client
/// tells a server.
///
/// Layers are numbered as the protocol does: 0 is the display, the positive ones are shown on
/// it, and the negative ones are buffers drawn from. A composite `mask` is the four bits of a
/// channel mask, and a color channel goes from 0 to 255. The texts are borrowed from where the
/// instruction was read, and nothing is copied.
///
/// An instruction that is not one of these, such as `audio` or an extension of a server, is
/// [`Other`](Self::Other), which keeps it as it is written on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Instruction<'a> {
    /// Resize a layer, which is created if it does not exist.
    Size { layer: i32, width: u32, height: u32 },
    /// Add a rectangle to the path of a layer.
    Rect { layer: i32, x: i32, y: i32, width: i32, height: i32 },
    /// Limit the drawing on a layer to its path.
    Clip { layer: i32 },
    /// Save the clip of a layer.
    Push { layer: i32 },
    /// Restore the clip a layer saved.
    Pop { layer: i32 },
    /// Forget the path, the clip and what a layer saved.
    Reset { layer: i32 },
    /// Fill the path of a layer with a color.
    Cfill { mask: u8, layer: i32, red: u8, green: u8, blue: u8, alpha: u8 },
    /// Draw a rectangle of a layer onto another, with a composite mask.
    Copy {
        src_layer: i32,
        src_x: i32,
        src_y: i32,
        src_width: i32,
        src_height: i32,
        mask: u8,
        dst_layer: i32,
        dst_x: i32,
        dst_y: i32,
    },
    /// Like `Copy`, with a raster operation `function` instead of a composite mask.
    Transfer {
        src_layer: i32,
        src_x: i32,
        src_y: i32,
        src_width: i32,
        src_height: i32,
        function: u8,
        dst_layer: i32,
        dst_x: i32,
        dst_y: i32,
    },
    /// An image, whose data follows as a stream.
    Img { stream: u32, mask: u8, layer: i32, mimetype: &'a str, x: i32, y: i32 },
    /// An image sent whole, base64 encoded.
    InlineImage { mask: u8, layer: i32, x: i32, y: i32, data: &'a str },
    /// Set the image of the pointer from a layer, and the point of it that is at the pointer.
    Cursor { hotspot_x: i32, hotspot_y: i32, layer: i32, x: i32, y: i32, width: i32, height: i32 },
    /// Place a visible layer on its parent, at a position and a depth.
    Move { layer: i32, parent: i32, x: i32, y: i32, z: i32 },
    /// Set the opacity of a layer.
    Shade { layer: i32, opacity: u8 },
    /// Remove a layer.
    Dispose { layer: i32 },
    /// The pointer: where the server says it is, or where the user moved it, with the buttons
    /// held, see [`button`](super::button).
    Mouse { x: i32, y: i32, buttons: u8 },
    /// A key pressed or released, as an X11 keysym, see [`keysym`](super::keysym).
    Key { keysym: u32, pressed: bool },
    /// Ask for the display to be resized, which is a `size` of the client.
    Resize { width: u32, height: u32 },
    /// A named stream of text, such as what a terminal redirects its output to.
    Pipe { stream: u32, mimetype: &'a str, name: &'a str },
    /// A stream carrying the clipboard.
    Clipboard { stream: u32, mimetype: &'a str },
    /// A stream carrying the value of a parameter of the connection, which the client sends
    /// to answer a [`Required`](Self::Required).
    Argv { stream: u32, mimetype: &'a str, name: &'a str },
    /// The parameters the server needs a value of, such as `username` and `password`, to go on.
    Required { names: Elements<'a> },
    /// A stream carrying a file.
    File { stream: u32, mimetype: &'a str, name: &'a str },
    /// Data of a stream, base64 encoded.
    Blob { stream: u32, data: &'a str },
    /// The end of a stream.
    End { stream: u32 },
    /// Acknowledge what was received on a stream, a non-zero code reporting an error.
    Ack { stream: u32, message: &'a str, code: u32 },
    /// The frame is complete, which the client answers with the same timestamp.
    Sync { timestamp: &'a str },
    /// The name of the connection.
    Name { name: &'a str },
    /// The server failed, with a message and a status code of Guacamole.
    Error { message: &'a str, status: &'a str },
    /// An instruction that does nothing, which keeps a connection alive.
    Nop,
    /// The end of the connection.
    Disconnect,
    /// What a server announces a tunnel by, first of all.
    TunnelId { uuid: &'a str },
    /// A keep-alive of a WebSocket tunnel, the timestamp being a millisecond clock.
    Ping { timestamp: u64 },
    /// An instruction that is none of these, as it is written on the wire, terminator included.
    Other(&'a str),
}

impl<'a> Instruction<'a> {

    /// Understand a text that is exactly one instruction, terminator included. The ones that
    /// are not known are [`Other`](Self::Other), and the ones that are known but malformed are
    /// an error.
    pub fn parse(wire: &'a str) -> Result<Self, ParseError> {
        let end = scan(wire.as_bytes(), usize::MAX)?;
        match end {
            Some(len) if len == wire.len() => Self::from_wire(wire),
            _ => Err(ParseError::NotOneInstruction),
        }
    }

    /// Understand a text already known to be exactly one instruction.
    pub(crate) fn from_wire(wire: &'a str) -> Result<Self, ParseError> {

        let args = Args::new(wire);
        let malformed = || ParseError::Malformed(args.opcode.to_owned());

        let instruction = Self::from_args(&args).map_err(|()| malformed())?;
        Ok(instruction.unwrap_or(Self::Other(wire)))

    }

    /// Read the arguments of the opcode, which is `None` when it is not one of the known ones
    /// and an error when its arguments are not what it takes.
    fn from_args(args: &Args<'a>) -> Result<Option<Self>, ()> {

        let instruction = match args.opcode {
            "size" if args.len == 2 => Self::Resize { width: args.uint(0)?, height: args.uint(1)? },
            "size" => Self::Size {
                layer: args.int(0)?,
                width: args.uint(1)?,
                height: args.uint(2)?,
            },
            "rect" => Self::Rect {
                layer: args.int(0)?,
                x: args.int(1)?,
                y: args.int(2)?,
                width: args.int(3)?,
                height: args.int(4)?,
            },
            "clip" => Self::Clip { layer: args.int(0)? },
            "push" => Self::Push { layer: args.int(0)? },
            "pop" => Self::Pop { layer: args.int(0)? },
            "reset" => Self::Reset { layer: args.int(0)? },
            "cfill" => Self::Cfill {
                mask: args.mask(0)?,
                layer: args.int(1)?,
                red: args.channel(2)?,
                green: args.channel(3)?,
                blue: args.channel(4)?,
                alpha: args.channel(5)?,
            },
            "copy" => Self::Copy {
                src_layer: args.int(0)?,
                src_x: args.int(1)?,
                src_y: args.int(2)?,
                src_width: args.int(3)?,
                src_height: args.int(4)?,
                mask: args.mask(5)?,
                dst_layer: args.int(6)?,
                dst_x: args.int(7)?,
                dst_y: args.int(8)?,
            },
            "transfer" => Self::Transfer {
                src_layer: args.int(0)?,
                src_x: args.int(1)?,
                src_y: args.int(2)?,
                src_width: args.int(3)?,
                src_height: args.int(4)?,
                function: args.mask(5)?,
                dst_layer: args.int(6)?,
                dst_x: args.int(7)?,
                dst_y: args.int(8)?,
            },
            "img" => Self::Img {
                stream: args.uint(0)?,
                mask: args.mask(1)?,
                layer: args.int(2)?,
                mimetype: args.str(3)?,
                x: args.int(4)?,
                y: args.int(5)?,
            },
            "png" |
            "jpeg" => Self::InlineImage {
                mask: args.mask(0)?,
                layer: args.int(1)?,
                x: args.int(2)?,
                y: args.int(3)?,
                data: args.str(4)?,
            },
            "cursor" => Self::Cursor {
                hotspot_x: args.int(0)?,
                hotspot_y: args.int(1)?,
                layer: args.int(2)?,
                x: args.int(3)?,
                y: args.int(4)?,
                width: args.int(5)?,
                height: args.int(6)?,
            },
            "move" => Self::Move {
                layer: args.int(0)?,
                parent: args.int(1)?,
                x: args.int(2)?,
                y: args.int(3)?,
                z: args.int(4)?,
            },
            "shade" => Self::Shade { layer: args.int(0)?, opacity: args.channel(1)? },
            "dispose" => Self::Dispose { layer: args.int(0)? },
            "mouse" => Self::Mouse {
                x: args.int(0)?,
                y: args.int(1)?,
                buttons: if args.len > 2 { args.int(2)? as u8 } else { 0 },
            },
            "key" => Self::Key { keysym: args.uint(0)?, pressed: args.str(1)? == "1" },
            "pipe" => Self::Pipe {
                stream: args.uint(0)?,
                mimetype: args.str(1)?,
                name: args.str(2)?,
            },
            "clipboard" => Self::Clipboard { stream: args.uint(0)?, mimetype: args.str(1)? },
            "argv" => Self::Argv {
                stream: args.uint(0)?,
                mimetype: args.str(1)?,
                name: args.str(2)?,
            },
            "required" => Self::Required { names: args.rest() },
            "file" => Self::File {
                stream: args.uint(0)?,
                mimetype: args.str(1)?,
                name: args.str(2)?,
            },
            "blob" => Self::Blob { stream: args.uint(0)?, data: args.str(1)? },
            "end" => Self::End { stream: args.uint(0)? },
            "ack" => Self::Ack {
                stream: args.uint(0)?,
                message: args.str(1)?,
                code: args.uint(2)?,
            },
            "sync" => Self::Sync { timestamp: args.str(0)? },
            "name" => Self::Name { name: args.str(0)? },
            "error" => Self::Error {
                message: args.str(0)?,
                status: args.str(1).unwrap_or_default(),
            },
            "nop" => Self::Nop,
            "disconnect" => Self::Disconnect,
            "" => match (args.str(0), args.len) {
                (Ok("ping"), 2) => Self::Ping { timestamp: args.uint64(1)? },
                (Ok(name), 1) if name != "ping" => Self::TunnelId { uuid: name },
                _ => return Ok(None),
            },
            _ => return Ok(None),
        };

        Ok(Some(instruction))

    }

    /// Append the instruction to a text, as it is written on the wire.
    pub fn encode_into(&self, out: &mut String) {

        match *self {

            Self::Size { layer, width, height } => {
                Wire::new(out, "size").int(layer).uint(width).uint(height).end();
            }
            Self::Rect { layer, x, y, width, height } => {
                Wire::new(out, "rect").int(layer).int(x).int(y).int(width).int(height).end();
            }
            Self::Clip { layer } => Wire::new(out, "clip").int(layer).end(),
            Self::Push { layer } => Wire::new(out, "push").int(layer).end(),
            Self::Pop { layer } => Wire::new(out, "pop").int(layer).end(),
            Self::Reset { layer } => Wire::new(out, "reset").int(layer).end(),
            Self::Cfill { mask, layer, red, green, blue, alpha } => {
                Wire::new(out, "cfill")
                    .uint(mask)
                    .int(layer)
                    .uint(red)
                    .uint(green)
                    .uint(blue)
                    .uint(alpha)
                    .end();
            }
            Self::Copy {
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
                Wire::new(out, "copy")
                    .int(src_layer)
                    .int(src_x)
                    .int(src_y)
                    .int(src_width)
                    .int(src_height)
                    .uint(mask)
                    .int(dst_layer)
                    .int(dst_x)
                    .int(dst_y)
                    .end();
            }
            Self::Transfer {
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
                Wire::new(out, "transfer")
                    .int(src_layer)
                    .int(src_x)
                    .int(src_y)
                    .int(src_width)
                    .int(src_height)
                    .uint(function)
                    .int(dst_layer)
                    .int(dst_x)
                    .int(dst_y)
                    .end();
            }
            Self::Img { stream, mask, layer, mimetype, x, y } => {
                Wire::new(out, "img")
                    .uint(stream)
                    .uint(mask)
                    .int(layer)
                    .str(mimetype)
                    .int(x)
                    .int(y)
                    .end();
            }
            Self::InlineImage { mask, layer, x, y, data } => {
                Wire::new(out, "png").uint(mask).int(layer).int(x).int(y).str(data).end();
            }
            Self::Cursor { hotspot_x, hotspot_y, layer, x, y, width, height } => {
                Wire::new(out, "cursor")
                    .int(hotspot_x)
                    .int(hotspot_y)
                    .int(layer)
                    .int(x)
                    .int(y)
                    .int(width)
                    .int(height)
                    .end();
            }
            Self::Move { layer, parent, x, y, z } => {
                Wire::new(out, "move").int(layer).int(parent).int(x).int(y).int(z).end();
            }
            Self::Shade { layer, opacity } => {
                Wire::new(out, "shade").int(layer).uint(opacity).end();
            }
            Self::Dispose { layer } => Wire::new(out, "dispose").int(layer).end(),
            Self::Mouse { x, y, buttons } => {
                Wire::new(out, "mouse").int(x).int(y).uint(buttons).end();
            }
            Self::Key { keysym, pressed } => {
                Wire::new(out, "key").uint(keysym).str(if pressed { "1" } else { "0" }).end();
            }
            Self::Resize { width, height } => Wire::new(out, "size").uint(width).uint(height).end(),
            Self::Pipe { stream, mimetype, name } => {
                Wire::new(out, "pipe").uint(stream).str(mimetype).str(name).end();
            }
            Self::Clipboard { stream, mimetype } => {
                Wire::new(out, "clipboard").uint(stream).str(mimetype).end();
            }
            Self::Argv { stream, mimetype, name } => {
                Wire::new(out, "argv").uint(stream).str(mimetype).str(name).end();
            }
            Self::Required { names } => {
                let mut wire = Wire::new(out, "required");
                for name in names {
                    wire = wire.str(name);
                }
                wire.end();
            }
            Self::File { stream, mimetype, name } => {
                Wire::new(out, "file").uint(stream).str(mimetype).str(name).end();
            }
            Self::Blob { stream, data } => Wire::new(out, "blob").uint(stream).str(data).end(),
            Self::End { stream } => Wire::new(out, "end").uint(stream).end(),
            Self::Ack { stream, message, code } => {
                Wire::new(out, "ack").uint(stream).str(message).uint(code).end();
            }
            Self::Sync { timestamp } => Wire::new(out, "sync").str(timestamp).end(),
            Self::Name { name } => Wire::new(out, "name").str(name).end(),
            Self::Error { message, status } => {
                Wire::new(out, "error").str(message).str(status).end();
            }
            Self::Nop => Wire::new(out, "nop").end(),
            Self::Disconnect => Wire::new(out, "disconnect").end(),
            Self::TunnelId { uuid } => Wire::new(out, "").str(uuid).end(),
            Self::Ping { timestamp } => Wire::new(out, "").str("ping").uint(timestamp).end(),
            Self::Other(wire) => out.push_str(wire),

        }

    }

    /// Write the instruction as it is on the wire.
    pub fn encode(&self) -> String {
        let mut wire = String::with_capacity(self.size_hint());
        self.encode_into(&mut wire);
        wire
    }

    /// Return a size the wire form of the instruction does not exceed by much, for the buffer
    /// it is written into to be allocated once. The texts count for what they are, and the rest
    /// of the instruction, which is its opcode and its numbers, for a fixed size.
    pub fn size_hint(&self) -> usize {

        const FIXED: usize = 96;

        let text = match *self {
            Self::Img { mimetype, .. } => mimetype.len(),
            Self::InlineImage { data, .. } => data.len(),
            Self::Pipe { mimetype, name, .. } |
            Self::Argv { mimetype, name, .. } |
            Self::File { mimetype, name, .. } => mimetype.len() + name.len(),
            Self::Required { names } => names.map(|name| name.len() + 8).sum(),
            Self::Clipboard { mimetype, .. } => mimetype.len(),
            Self::Blob { data, .. } => data.len(),
            Self::Ack { message, .. } => message.len(),
            Self::Sync { timestamp } => timestamp.len(),
            Self::Name { name } => name.len(),
            Self::Error { message, status } => message.len() + status.len(),
            Self::TunnelId { uuid } => uuid.len(),
            Self::Other(wire) => wire.len(),
            _ => 0,
        };

        FIXED + text

    }

}

impl Display for Instruction<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.encode())
    }
}


// --- Reading --- //

/// Iterate over the elements of an instruction written on the wire, the opcode first, each
/// borrowed from the text. This is how [`Instruction::Other`] is read.
pub fn elements(wire: &str) -> Elements<'_> {
    Elements { rest: wire }
}

/// The iterator over the elements of an instruction, see [`elements`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Elements<'a> {
    rest: &'a str,
}

impl<'a> Iterator for Elements<'a> {

    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {

        if self.rest.is_empty() {
            return None;
        }

        // The text was checked when it was read, so a missing part can only end the iteration.
        let (length, value) = self.rest.split_once('.')?;
        let length = length.parse::<usize>().ok()?;
        let end = value.char_indices().nth(length).map_or(value.len(), |(index, _)| index);

        // What follows an element is its terminator, `,` or `;`.
        self.rest = value.get(end + 1..)?;
        Some(&value[..end])

    }

}

/// The arguments of an instruction, read once.
struct Args<'a> {
    wire: &'a str,
    opcode: &'a str,
    values: [&'a str; MAX_ARGS],
    len: usize,
}

impl<'a> Args<'a> {

    fn new(wire: &'a str) -> Self {

        let mut elements = elements(wire);
        let opcode = elements.next().unwrap_or_default();

        let mut values = [""; MAX_ARGS];
        let mut len = 0;

        for (slot, arg) in values.iter_mut().zip(elements) {
            *slot = arg;
            len += 1;
        }

        Self { wire, opcode, values, len }

    }

    /// The elements after the opcode, however many there are.
    fn rest(&self) -> Elements<'a> {
        let mut elements = elements(self.wire);
        elements.next();
        elements
    }

    fn str(&self, index: usize) -> Result<&'a str, ()> {
        if index < self.len {
            return Ok(self.values[index]);
        }
        Err(())
    }

    fn int(&self, index: usize) -> Result<i32, ()> {
        self.str(index)?.parse().map_err(|_| ())
    }

    fn uint(&self, index: usize) -> Result<u32, ()> {
        self.str(index)?.parse().map_err(|_| ())
    }

    fn uint64(&self, index: usize) -> Result<u64, ()> {
        self.str(index)?.parse().map_err(|_| ())
    }

    /// A composite mask or a raster operation, whose four bits are all that count.
    fn mask(&self, index: usize) -> Result<u8, ()> {
        Ok(self.int(index)? as u8 & 0xF)
    }

    /// A value of a color channel, from 0 to 255.
    fn channel(&self, index: usize) -> Result<u8, ()> {
        Ok(self.int(index)?.clamp(0, 255) as u8)
    }

}


// --- Writing --- //

/// An instruction being written, element by element, straight into the text, numbers
/// included, which are formatted without building a text for them.
struct Wire<'o> {
    out: &'o mut String,
}

impl<'o> Wire<'o> {

    fn new(out: &'o mut String, opcode: &str) -> Self {
        write_element(out, opcode);
        Self { out }
    }

    fn str(self, value: &str) -> Self {
        self.out.push(',');
        write_element(self.out, value);
        self
    }

    fn uint(self, value: impl Into<u64>) -> Self {
        self.out.push(',');
        write_number(self.out, false, value.into());
        self
    }

    fn int(self, value: i32) -> Self {
        self.out.push(',');
        write_number(self.out, value < 0, u64::from(value.unsigned_abs()));
        self
    }

    fn end(self) {
        self.out.push(';');
    }

}

/// Append a text as an element, its length being the number of code points.
fn write_element(out: &mut String, value: &str) {
    push_decimal(out, value.chars().count() as u64);
    out.push('.');
    out.push_str(value);
}

/// Append a number as an element, which is its digits, its length being their count.
fn write_number(out: &mut String, negative: bool, magnitude: u64) {
    let digits = magnitude.checked_ilog10().map_or(1, |log| log as usize + 1);
    push_decimal(out, (digits + usize::from(negative)) as u64);
    out.push('.');
    if negative {
        out.push('-');
    }
    push_decimal(out, magnitude);
}

/// Append the decimal digits of a number, formatted on the stack.
fn push_decimal(out: &mut String, mut value: u64) {

    let mut digits = [0u8; 20];
    let mut start = digits.len();

    loop {
        start -= 1;
        digits[start] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }

    for &digit in &digits[start..] {
        out.push(char::from(digit));
    }

}
