//! The incremental reader of instructions.

use std::io::{self, Read};
use std::str;

use thiserror::Error;

use super::Instruction;


/// The default cap on the size of one instruction, in bytes.
pub const DEFAULT_MAX_INSTRUCTION_BYTES: usize = 1 << 20;

/// The most a parser keeps allocated while it holds nothing, so that one large instruction
/// does not make a connection hold its memory for good.
const RETAINED_CAPACITY: usize = 64 * 1024;

/// The longest length prefix of an element, in digits.
const MAX_LENGTH_DIGITS: usize = 5;


/// An error in the text a parser was given, after which the stream cannot be read any
/// further and the parser must be dropped.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ParseError {
    /// An element length was missing, malformed, or not followed by a `.`.
    #[error("Malformed element length")]
    BadLength,
    /// An element was not followed by a `,` or a `;`.
    #[error("Element not followed by ',' or ';'")]
    BadTerminator,
    /// An element held bytes that are not valid UTF-8.
    #[error("Invalid UTF-8 in an element")]
    InvalidUtf8,
    /// An instruction grew past the size limit of the parser.
    #[error("Instruction exceeds the size limit")]
    InstructionTooLarge,
    /// A text that was to be exactly one instruction is not.
    #[error("Text is not exactly one instruction")]
    NotOneInstruction,
    /// An instruction of a known opcode whose arguments are not what it takes. Unlike the other
    /// errors this one leaves the stream readable: the instruction is skipped by the next call.
    #[error("Instruction {0:?} is missing an argument or has an invalid one")]
    Malformed(String),
}

/// A reader of instructions, fed with bytes in chunks of any size: a chunk may end inside an
/// element, or inside a multi-byte character.
///
/// The instructions are not copied out of the parser: [`advance`](Self::advance) finds the
/// next one in the buffer, and [`current`](Self::current) understands it from there, its texts
/// borrowed from the buffer until the parser is fed or advanced again. Reading a whole stream
/// therefore costs no allocation beyond the growth of the one buffer, which is reused.
#[derive(Debug)]
pub struct Parser {
    buf: Vec<u8>,
    /// The offset in the buffer of the current instruction, or of the next one to read.
    start: usize,
    /// The length of the current instruction, or 0 when there is none.
    current_len: usize,
    max_instruction_bytes: usize,
}

impl Default for Parser {
    fn default() -> Self {
        Self::new()
    }
}

impl Parser {

    /// Create a parser with the default size limit, [`DEFAULT_MAX_INSTRUCTION_BYTES`].
    pub fn new() -> Self {
        Self::with_max_instruction_bytes(DEFAULT_MAX_INSTRUCTION_BYTES)
    }

    /// Create a parser failing on an instruction larger than the given number of bytes, which
    /// bounds what a peer can make it buffer.
    pub fn with_max_instruction_bytes(max: usize) -> Self {
        Self { buf: Vec::new(), start: 0, current_len: 0, max_instruction_bytes: max }
    }

    /// Append bytes to what is to be read, which ends the current instruction.
    pub fn feed(&mut self, bytes: &[u8]) {
        self.release();
        self.buf.extend_from_slice(bytes);
    }

    /// Append what a reader gives, at most `chunk` bytes of it, straight into the buffer of
    /// the parser, and return how many bytes that was: 0 is the end of the reader. This ends
    /// the current instruction.
    pub fn read_from(&mut self, reader: &mut impl Read, chunk: usize) -> io::Result<usize> {

        self.release();

        let len = self.buf.len();
        self.buf.resize(len + chunk, 0);
        let read = reader.read(&mut self.buf[len..]);
        self.buf.truncate(len + read.as_ref().copied().unwrap_or(0));
        read

    }

    /// Find the next instruction, which then is [`current`](Self::current), and return false
    /// if the bytes given so far do not hold a whole one.
    pub fn advance(&mut self) -> Result<bool, ParseError> {

        self.release();

        let end = scan(&self.buf[self.start..], self.max_instruction_bytes)?;
        let Some(len) = end else { return Ok(false) };

        // The structure was checked byte by byte, the text as a whole is checked here, once.
        let wire = &self.buf[self.start..self.start + len];
        str::from_utf8(wire).map_err(|_| ParseError::InvalidUtf8)?;
        self.current_len = len;
        Ok(true)

    }

    /// Understand the instruction [`advance`](Self::advance) found, if there is one. A
    /// malformed instruction is an error that the stream survives, see
    /// [`ParseError::Malformed`].
    pub fn current(&self) -> Result<Option<Instruction<'_>>, ParseError> {

        if self.current_len == 0 {
            return Ok(None);
        }

        let wire = &self.buf[self.start..self.start + self.current_len];

        // SAFETY: the text was checked to be UTF-8 when the instruction was found, and the
        // buffer cannot change while it is borrowed.
        let wire = unsafe { str::from_utf8_unchecked(wire) };
        Instruction::from_wire(wire).map(Some)

    }

    /// Find the next instruction and understand it, or return `None` if more bytes are needed.
    pub fn next_instruction(&mut self) -> Result<Option<Instruction<'_>>, ParseError> {

        if !self.advance()? {
            return Ok(None);
        }

        self.current()

    }

    /// Drop the current instruction from the buffer, and the bytes read already when they
    /// make for most of it.
    fn release(&mut self) {

        self.start += self.current_len;
        self.current_len = 0;

        if self.start == self.buf.len() {
            self.buf.clear();
            self.start = 0;
            if self.buf.capacity() > RETAINED_CAPACITY {
                self.buf.shrink_to(RETAINED_CAPACITY);
            }
        } else if self.start * 2 >= self.buf.len() {
            self.buf.drain(..self.start);
            self.start = 0;
        }

    }

}


// --- Scanning --- //

/// The width of the UTF-8 sequence starting with the given byte.
fn utf8_width(lead: u8) -> Result<usize, ParseError> {
    match lead {
        0x00..=0x7F => Ok(1),
        0xC2..=0xDF => Ok(2),
        0xE0..=0xEF => Ok(3),
        0xF0..=0xF4 => Ok(4),
        _ => Err(ParseError::InvalidUtf8),
    }
}

/// Check the structure of the instruction a text starts with, without copying anything, and
/// return its length in bytes, or `None` if the text ends before it does.
///
/// Characters are only skipped, their lead and continuation bytes being checked for the text
/// not to be misread: that the text as a whole is UTF-8 is for the caller to check.
pub fn scan(data: &[u8], max: usize) -> Result<Option<usize>, ParseError> {

    /// Tell that more bytes are needed, unless the instruction is already too large for
    /// them ever to be enough.
    fn incomplete(len: usize, max: usize) -> Result<Option<usize>, ParseError> {
        if len > max {
            return Err(ParseError::InstructionTooLarge);
        }
        Ok(None)
    }

    let mut i = 0;

    loop {

        let digits_start = i;
        let mut length = 0usize;

        while i < data.len() && data[i].is_ascii_digit() {
            length = length * 10 + usize::from(data[i] - b'0');
            i += 1;
            if i - digits_start > MAX_LENGTH_DIGITS {
                return Err(ParseError::BadLength);
            }
        }

        if i == data.len() {
            return incomplete(data.len(), max);
        }
        if i == digits_start || data[i] != b'.' {
            return Err(ParseError::BadLength);
        }
        i += 1;

        for _ in 0..length {
            if i >= data.len() {
                return incomplete(data.len(), max);
            }

            let width = utf8_width(data[i])?;
            let available = data.len().min(i + width);
            if data[i + 1..available].iter().any(|byte| byte & 0xC0 != 0x80) {
                return Err(ParseError::InvalidUtf8);
            }

            i += width;

        }

        if i >= data.len() {
            return incomplete(data.len(), max);
        }

        let terminator = data[i];
        i += 1;

        match terminator {
            b',' => {}
            b';' => break,
            _ => return Err(ParseError::BadTerminator),
        }

    }

    if i > max {
        return Err(ParseError::InstructionTooLarge);
    }

    Ok(Some(i))

}
