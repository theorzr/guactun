//! The messages exchanged with the remote side, and their ASCII line encoding.
//!
//! One message is one line starting with `@`; binary data is base64. Lines without an
//! `@` (shell prompts, noise) are ignored by [`LineBuffer`].
//!
//! ```text
//! @C <flow> <ip> <port>           Connect     TCP connect request
//! @D <flow> <base64>              Data        TCP stream data, both directions
//! @H <flow>                       HalfClose   no more TCP data from the sender
//! @X <flow>                       Close       flow finished, both directions
//! @E <flow> <reason>              Error       TCP connect failed
//! @U <flow> <ip> <port> <base64>  Udp         UDP datagram to send
//! @R <flow> <base64>              UdpReply    UDP datagram received
//! @P <flow> <ip> <base64>         Icmp        ICMP echo request payload
//! @Q <flow> <base64>              IcmpReply   ICMP echo reply payload
//! ```

use std::fmt;
use std::io::Write;
use std::net::Ipv4Addr;
use std::str::{self, FromStr};

use base64::Engine;
use base64::display::Base64Display;
use base64::engine::general_purpose::STANDARD as B64;

/// Identifies one TCP connection, UDP flow or ICMP echo exchange.
pub type FlowId = u32;

/// A message between the local and the remote end.
///
/// `Connect`, `Udp` and `Icmp` only travel from the local end to the remote end;
/// `Error`, `UdpReply` and `IcmpReply` only travel back. The others go both ways.
///
/// Payloads are borrowed: from the buffer a message was parsed from, or from the queue of the
/// [`Core`](crate::sans_io::Core) that produced it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Message<'a> {
    /// A TCP connection to `addr:port` is wanted.
    Connect { flow: FlowId, addr: Ipv4Addr, port: u16 },
    /// Bytes of a TCP stream.
    Data { flow: FlowId, data: &'a [u8] },
    /// The sender will send no more TCP data.
    HalfClose { flow: FlowId },
    /// The flow is finished in both directions.
    Close { flow: FlowId },
    /// The TCP connection could not be made.
    Error { flow: FlowId, reason: &'a str },
    /// A UDP datagram for `addr:port`.
    Udp { flow: FlowId, addr: Ipv4Addr, port: u16, data: &'a [u8] },
    /// A UDP datagram received for the flow.
    UdpReply { flow: FlowId, data: &'a [u8] },
    /// The payload of an ICMP echo request for `addr`.
    Icmp { flow: FlowId, addr: Ipv4Addr, data: &'a [u8] },
    /// The payload of an ICMP echo reply.
    IcmpReply { flow: FlowId, data: &'a [u8] },
}

impl<'a> Message<'a> {
    /// The flow this message belongs to.
    pub fn flow(&self) -> FlowId {
        match self {
            Message::Connect { flow, .. } |
            Message::Data { flow, .. } |
            Message::HalfClose { flow } |
            Message::Close { flow } |
            Message::Error { flow, .. } |
            Message::Udp { flow, .. } |
            Message::UdpReply { flow, .. } |
            Message::Icmp { flow, .. } |
            Message::IcmpReply { flow, .. } => *flow,
        }
    }

    /// Appends the line for this message to `out`, starting with `@` and ending with `\n`.
    /// Nothing is allocated besides the growth of `out`.
    pub fn write_line(&self, out: &mut Vec<u8>) {
        writeln!(out, "{self}").expect("Writing to a Vec cannot fail");
    }

    /// Parses one line, which must start with `@` (surrounding whitespace is ignored).
    ///
    /// Base64 data is decoded into `scratch`, which is cleared first, and the message borrows
    /// from it and from `line`.
    pub fn parse(line: &'a str, scratch: &'a mut Vec<u8>) -> Result<Self, ParseError> {
        let body = line.trim().strip_prefix('@').ok_or(ParseError::MissingAt)?;
        let mut rest = body;
        let kind = word(&mut rest).ok_or(ParseError::Missing("kind"))?;
        let flow: FlowId = parsed(&mut rest, "flow id")?;

        Ok(match kind {
            "C" => Message::Connect { flow, addr: parsed(&mut rest, "address")?, port: parsed(&mut rest, "port")? },
            "D" => Message::Data { flow, data: base64_field(&mut rest, scratch)? },
            "H" => Message::HalfClose { flow },
            "X" => Message::Close { flow },
            "E" => Message::Error { flow, reason: rest.trim_start_matches(' ') },
            "U" => {
                let addr = parsed(&mut rest, "address")?;
                let port = parsed(&mut rest, "port")?;
                Message::Udp { flow, addr, port, data: base64_field(&mut rest, scratch)? }
            }
            "R" => Message::UdpReply { flow, data: base64_field(&mut rest, scratch)? },
            "P" => {
                let addr = parsed(&mut rest, "address")?;
                Message::Icmp { flow, addr, data: base64_field(&mut rest, scratch)? }
            }
            "Q" => Message::IcmpReply { flow, data: base64_field(&mut rest, scratch)? },
            _ => return Err(ParseError::UnknownKind),
        })
    }
}

impl fmt::Display for Message<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Message::Connect { flow, addr, port } => write!(f, "@C {flow} {addr} {port}"),
            Message::Data { flow, data } => write!(f, "@D {flow} {}", Base64Display::new(data, &B64)),
            Message::HalfClose { flow } => write!(f, "@H {flow}"),
            Message::Close { flow } => write!(f, "@X {flow}"),
            Message::Error { flow, reason } => write!(f, "@E {flow} {reason}"),
            Message::Udp { flow, addr, port, data } => {
                write!(f, "@U {flow} {addr} {port} {}", Base64Display::new(data, &B64))
            }
            Message::UdpReply { flow, data } => write!(f, "@R {flow} {}", Base64Display::new(data, &B64)),
            Message::Icmp { flow, addr, data } => {
                write!(f, "@P {flow} {addr} {}", Base64Display::new(data, &B64))
            }
            Message::IcmpReply { flow, data } => write!(f, "@Q {flow} {}", Base64Display::new(data, &B64)),
        }
    }
}

/// A line that is not a valid message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseError {
    /// The line is not valid UTF-8.
    NotText,
    /// The line does not start with `@`.
    MissingAt,
    /// A field is absent; carries its name.
    Missing(&'static str),
    /// A field cannot be parsed; carries its name.
    Bad(&'static str),
    /// The data field is not valid base64.
    BadBase64,
    /// The message kind letter is not known.
    UnknownKind,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParseError::NotText => f.write_str("Message is not valid UTF-8"),
            ParseError::MissingAt => f.write_str("Message does not start with '@'"),
            ParseError::Missing(what) => write!(f, "Missing {what} in message"),
            ParseError::Bad(what) => write!(f, "Bad {what} in message"),
            ParseError::BadBase64 => f.write_str("Bad base64 in message"),
            ParseError::UnknownKind => f.write_str("Unknown message kind"),
        }
    }
}

impl std::error::Error for ParseError {}

/// Takes the next space-separated word of `rest`, skipping any leading spaces.
fn word<'a>(rest: &mut &'a str) -> Option<&'a str> {
    let trimmed = rest.trim_start_matches(' ');
    let end = trimmed.find(' ').unwrap_or(trimmed.len());
    let (word, tail) = trimmed.split_at(end);
    *rest = tail;
    (!word.is_empty()).then_some(word)
}

fn parsed<T: FromStr>(rest: &mut &str, what: &'static str) -> Result<T, ParseError> {
    let word = word(rest).ok_or(ParseError::Missing(what))?;
    word.parse().map_err(|_| ParseError::Bad(what))
}

fn base64_field<'a>(rest: &mut &str, scratch: &'a mut Vec<u8>) -> Result<&'a [u8], ParseError> {
    let word = word(rest).ok_or(ParseError::Missing("data"))?;
    scratch.clear();
    B64.decode_vec(word, scratch).map_err(|_| ParseError::BadBase64)?;
    Ok(scratch)
}

/// Longest line kept while waiting for its terminator.
const MAX_LINE: usize = 1 << 20;

/// Splits incoming bytes into lines and parses the ones that carry a message.
///
/// Lines end at `\r` or `\n`. Everything before the first `@` of a line is skipped, and
/// lines without an `@` are dropped, so terminal noise around messages is tolerated.
///
/// Both buffers are reused from one message to the next: [`push`](Self::push) the received
/// bytes, then call [`next_message`](Self::next_message) until it returns `None`.
#[derive(Debug, Default)]
pub struct LineBuffer {
    /// Received bytes, of which those before `pos` have been consumed.
    buf: Vec<u8>,
    pos: usize,
    /// Where the base64 data of the message being returned is decoded.
    data: Vec<u8>,
}

impl LineBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds received bytes.
    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// Returns the next message completed by the bytes pushed so far, if any. Malformed
    /// message lines are returned as errors.
    pub fn next_message(&mut self) -> Option<Result<Message<'_>, ParseError>> {
        let Some((start, end)) = self.next_line() else {
            self.compact();
            return None;
        };
        let Ok(line) = str::from_utf8(&self.buf[start..end]) else {
            return Some(Err(ParseError::NotText));
        };
        Some(Message::parse(line, &mut self.data))
    }

    /// Finds the next terminated line that holds an `@`, consumes it and returns the range of
    /// its bytes from that `@` on.
    fn next_line(&mut self) -> Option<(usize, usize)> {
        loop {
            let pending = &self.buf[self.pos..];
            let end = pending.iter().position(|&b| b == b'\n' || b == b'\r')?;
            let start = self.pos;
            self.pos += end + 1;
            if let Some(at) = pending[..end].iter().position(|&b| b == b'@') {
                return Some((start + at, start + end));
            }
        }
    }

    /// Drops the consumed bytes, and an unterminated line that grew past [`MAX_LINE`].
    fn compact(&mut self) {
        self.buf.drain(..self.pos);
        self.pos = 0;
        if self.buf.len() > MAX_LINE {
            self.buf.clear();
        }
    }
}

#[cfg(test)]
mod tests {

    use super::*;

    fn samples() -> [Message<'static>; 9] {
        let addr = Ipv4Addr::new(93, 184, 216, 34);
        [
            Message::Connect { flow: 1, addr, port: 443 },
            Message::Data { flow: 2, data: &[0, 1, 2, 255] },
            Message::HalfClose { flow: 3 },
            Message::Close { flow: 4 },
            Message::Error { flow: 5, reason: "connection refused" },
            Message::Udp { flow: 6, addr, port: 53, data: b"query" },
            Message::UdpReply { flow: 7, data: b"answer" },
            Message::Icmp { flow: 8, addr, data: &[9; 56] },
            Message::IcmpReply { flow: 9, data: &[9; 56] },
        ]
    }

    #[test]
    fn lines_round_trip() {
        let mut scratch = Vec::new();

        for msg in samples() {
            let line = msg.to_string();
            assert_eq!(Message::parse(&line, &mut scratch).unwrap(), msg);
        }
    }

    #[test]
    fn write_line_ends_with_a_newline() {
        let mut out = Vec::new();
        Message::Close { flow: 4 }.write_line(&mut out);
        Message::HalfClose { flow: 5 }.write_line(&mut out);

        assert_eq!(out, b"@X 4\n@H 5\n");
    }

    #[test]
    fn malformed_lines_are_rejected() {
        let mut scratch = Vec::new();

        for bad in ["", "C 1 1.2.3.4 80", "@Z 1", "@C x 1.2.3.4 80", "@C 1 nope 80", "@D 1 !!!", "@D 1"] {
            assert!(Message::parse(bad, &mut scratch).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn line_buffer_handles_noise_and_split_input() {
        let mut lines = LineBuffer::new();
        lines.push(b"$ prompt\r\n@X 4");
        assert!(lines.next_message().is_none());

        lines.push(b"\r@D 2 AAEC/w==\nnoise\n");
        assert_eq!(lines.next_message(), Some(Ok(Message::Close { flow: 4 })));
        assert_eq!(lines.next_message(), Some(Ok(Message::Data { flow: 2, data: &[0, 1, 2, 255] })));
        assert!(lines.next_message().is_none());
    }
}
