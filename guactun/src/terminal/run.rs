//! Running a command in a terminal connection and reading its output as text.

use std::time::Duration;

use tokio::time;

use crate::protocol::{Instruction, StreamEvent, StreamKind, Streams};
use crate::client::{TunnelReader, TunnelWriter};
use crate::error::{Error, Result};

use super::{capture_line, type_text};


/// Type a command in the shell of a terminal connection and collect what it prints, which
/// is sent back by the server as a text stream.
///
/// The terminal must be at a shell prompt, ready to read a line. The reader should not be used
/// meanwhile: the instructions that are not about the capture are consumed. The server is
/// answered the way a client must: its `sync` is echoed, and the data of the stream is
/// acknowledged.
///
/// This gives up with [`Error::Protocol`] if the output did not end within the timeout.
pub async fn capture(
    reader: &mut TunnelReader,
    writer: &TunnelWriter,
    streams: &mut Streams,
    command: &str,
    timeout: Duration,
) -> Result<Vec<u8>> {

    const PIPE_NAME: &str = "guactun-capture";

    let line = capture_line(PIPE_NAME, command).ok_or(Error::Protocol("Invalid pipe name"))?;
    for key in type_text(&line) {
        writer.send(&key).await?;
    }

    time::timeout(timeout, collect(reader, writer, streams, PIPE_NAME))
        .await
        .map_err(|_| Error::Protocol("The output of the command did not end in time"))?

}

/// Read the stream the pipe opens until it ends.
async fn collect(
    reader: &mut TunnelReader,
    writer: &TunnelWriter,
    streams: &mut Streams,
    pipe_name: &str,
) -> Result<Vec<u8>> {

    let mut output = Vec::new();
    let mut stream = None;

    loop {

        let received = reader.recv().await?;
        let Some(instruction) = received else {
            return Err(Error::Protocol("The tunnel closed before the output ended"));
        };

        // The server measures its lag with the timestamps it asks to be echoed.
        if let Instruction::Sync { timestamp } = instruction {
            writer.send(&Instruction::Sync { timestamp }).await?;
            continue;
        }

        let event = streams.handle(instruction);
        let event = event.map_err(|_| Error::Protocol("Invalid stream data"))?;

        let ack_stream = match event {
            Some(StreamEvent::Open { stream: opened, kind: StreamKind::Pipe, name, .. })
                if name == pipe_name =>
            {
                stream = Some(opened);
                output.clear();
                Some(opened)
            }
            Some(StreamEvent::Data { stream: current, bytes, .. }) if stream == Some(current) => {
                output.extend_from_slice(bytes);
                Some(current)
            }
            Some(StreamEvent::End { stream: current, .. }) if stream == Some(current) => {
                return Ok(output);
            }
            _ => None,
        };

        if let Some(ack_stream) = ack_stream {
            writer.send(&Instruction::Ack { stream: ack_stream, message: "OK", code: 0 }).await?;
        }

    }

}
