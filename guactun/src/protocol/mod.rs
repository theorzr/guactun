//! The Guacamole wire protocol, which knows nothing of the network: the instructions, the
//! parser reading them from bytes, and the streams a server opens.

mod instruction;
mod parser;
mod streams;
pub mod keysym;

pub use instruction::{Elements, Instruction, elements};
pub use parser::{DEFAULT_MAX_INSTRUCTION_BYTES, ParseError, Parser};
pub use streams::{StreamError, StreamEvent, StreamKind, Streams};
pub(crate) use streams::decode_base64;

/// The bits of the button mask of [`Instruction::Mouse`].
pub mod button {
    /// The left button.
    pub const LEFT: u8 = 1 << 0;
    /// The middle button, which is usually the wheel pressed.
    pub const MIDDLE: u8 = 1 << 1;
    /// The right button.
    pub const RIGHT: u8 = 1 << 2;
    /// A turn of the wheel upwards, held for the time of one instruction.
    pub const SCROLL_UP: u8 = 1 << 3;
    /// A turn of the wheel downwards, held for the time of one instruction.
    pub const SCROLL_DOWN: u8 = 1 << 4;
}
