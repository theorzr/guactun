//! The streams the server opens towards the client: text pipes, the clipboard and files.
//!
//! A stream is opened by an instruction naming it (`pipe`, `clipboard` or `file`), carries
//! its data in base64 `blob` instructions, and is closed by an `end`. [`Streams`] follows
//! those instructions, decoding the data into a buffer it reuses. The acknowledgements the
//! server expects are [`Instruction::Ack`], which cost nothing to build.

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use thiserror::Error;

use super::Instruction;


/// What a stream carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamKind {
    /// Named text output, such as what a terminal is told to redirect.
    Pipe,
    /// The clipboard of the remote desktop.
    Clipboard,
    /// A file.
    File,
}

/// Something that happened on a stream, borrowed from the instruction or from the buffer of
/// the [`Streams`] it came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamEvent<'a> {
    /// The server opened a stream, which has no name when it is the clipboard.
    Open { stream: u32, kind: StreamKind, mimetype: &'a str, name: &'a str },
    /// The server sent data, decoded.
    Data { stream: u32, kind: StreamKind, bytes: &'a [u8] },
    /// The server closed the stream.
    End { stream: u32, kind: StreamKind },
}

/// A stream whose data cannot be understood.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum StreamError {
    /// The data of a blob is not valid base64.
    #[error("Invalid base64 in a blob")]
    Base64,
}

/// The state of the streams opened by the server.
#[derive(Debug)]
pub struct Streams {
    open: Vec<(u32, StreamKind)>,
    data: Vec<u8>,
}

impl Default for Streams {
    fn default() -> Self {
        Self::new()
    }
}

impl Streams {

    /// Create the state of the streams, with none open.
    pub fn new() -> Self {
        Self { open: Vec::new(), data: Vec::new() }
    }

    /// Follow an instruction of the server, and return what it did to a stream, if it is about
    /// one. The other instructions, and the data of streams not opened here, are ignored.
    pub fn handle<'a>(
        &'a mut self,
        instruction: Instruction<'a>,
    ) -> Result<Option<StreamEvent<'a>>, StreamError> {

        let (stream, kind, mimetype, name) = match instruction {
            Instruction::Pipe { stream, mimetype, name } => {
                (stream, StreamKind::Pipe, mimetype, name)
            }
            Instruction::Clipboard { stream, mimetype } => {
                (stream, StreamKind::Clipboard, mimetype, "")
            }
            Instruction::File { stream, mimetype, name } => {
                (stream, StreamKind::File, mimetype, name)
            }
            Instruction::Blob { stream, data } => return self.handle_blob(stream, data),
            Instruction::End { stream } => return Ok(self.handle_end(stream)),
            _ => return Ok(None),
        };

        self.open.retain(|&(open, _)| open != stream);
        self.open.push((stream, kind));
        Ok(Some(StreamEvent::Open { stream, kind, mimetype, name }))

    }

    fn handle_blob(
        &mut self,
        stream: u32,
        text: &str,
    ) -> Result<Option<StreamEvent<'_>>, StreamError> {

        let open = self.open.iter().find(|&&(open, _)| open == stream);
        let Some(&(_, kind)) = open else {
            return Ok(None);
        };

        self.data.clear();
        decode_base64(text, &mut self.data)?;
        Ok(Some(StreamEvent::Data { stream, kind, bytes: &self.data }))

    }

    fn handle_end(&mut self, stream: u32) -> Option<StreamEvent<'static>> {
        let position = self.open.iter().position(|&(open, _)| open == stream)?;
        let (_, kind) = self.open.swap_remove(position);
        Some(StreamEvent::End { stream, kind })
    }

}


// --- Base64 --- //

/// Append the bytes a padded standard base64 text stands for.
pub(crate) fn decode_base64(text: &str, out: &mut Vec<u8>) -> Result<(), StreamError> {
    STANDARD.decode_vec(text, out).map_err(|_| StreamError::Base64)
}
