//! The task driving a connection: reading the instructions of the server into a display,
//! answering it, and sending what the user does.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use std::path::{Path, PathBuf};

use guactun::protocol::{Instruction, ParseError, StreamEvent, StreamKind, Streams};
use guactun::client::{ConnectParams, Connection, Session, TunnelWriter};
use tokio::io::AsyncWriteExt;
use tokio::fs::File;
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use tokio::sync::mpsc::UnboundedReceiver;
use guactun::display::{Display, Event};
use guactun::error::{Error, Result};

use crate::picture::Picture;


/// How often the instructions that are not drawn are told of.
const REPORT_EVERY: Duration = Duration::from_secs(10);

/// What a connection measures about itself, for `--debug` to tell.
struct Stats {
    started: Instant,
    bytes: u64,
    syncs: u32,
    last_sync: Option<Instant>,
    worst_gap: Duration,
    /// The time spent doing something with what was received, rather than waiting for it.
    busy: Duration,
    busy_since: Option<Instant>,
    images: Timing,
    others: Timing,
    conversions: Timing,
}

/// How long something took, how many times.
#[derive(Default)]
struct Timing {
    count: u32,
    total: Duration,
    worst: Duration,
}

impl Timing {

    fn add(&mut self, took: Duration) {
        self.count += 1;
        self.total += took;
        self.worst = self.worst.max(took);
    }

    fn describe(&self) -> String {
        let average = self.total.as_secs_f64() * 1000.0 / f64::from(self.count.max(1));
        format!("{} avg {average:.2} ms worst {:.1} ms", self.count, self.worst.as_secs_f64() * 1000.0)
    }

}

impl Stats {

    fn new(bytes: u64) -> Self {
        Self {
            started: Instant::now(),
            bytes,
            syncs: 0,
            last_sync: None,
            worst_gap: Duration::ZERO,
            busy: Duration::ZERO,
            busy_since: None,
            images: Timing::default(),
            others: Timing::default(),
            conversions: Timing::default(),
        }
    }

    /// Note that the connection starts waiting for the server.
    fn waiting(&mut self) {
        if let Some(since) = self.busy_since.take() {
            self.busy += since.elapsed();
        }
    }

    /// Note that something was received, and is being dealt with.
    fn received(&mut self) {
        self.busy_since = Some(Instant::now());
    }

    fn sync(&mut self) {
        let now = Instant::now();
        if let Some(last) = self.last_sync {
            self.worst_gap = self.worst_gap.max(now - last);
        }
        self.last_sync = Some(now);
        self.syncs += 1;
    }

    /// Tell what was measured since the last time, and start over.
    fn report(&mut self, bytes: u64) {

        let seconds = self.started.elapsed().as_secs_f64();
        let megabytes = (bytes - self.bytes) as f64 / 1_048_576.0 / seconds;
        let busy = self.busy.as_secs_f64() / seconds * 100.0;

        eprintln!(
            "Received {megabytes:.2} MB/s, {:.0} syncs/s (longest gap {:.0} ms), busy {busy:.0}%",
            f64::from(self.syncs) / seconds,
            self.worst_gap.as_secs_f64() * 1000.0,
        );
        eprintln!(
            "  images {}, other instructions {}, pictures converted {}",
            self.images.describe(),
            self.others.describe(),
            self.conversions.describe(),
        );

        *self = Self::new(bytes);

    }

}

/// What the user sends to the server.
pub enum Outgoing {
    Instruction(Instruction<'static>),
    /// The value of a parameter the server asked for.
    Argument { name: String, value: String },
    /// Text for the clipboard of the remote desktop.
    Clipboard(String),
}

/// The most text of a clipboard that is sent or received, which is what guacd keeps.
const MAX_CLIPBOARD: usize = 256 * 1024;

/// How many bytes of text one `blob` of the clipboard carries, small enough for the base64 of
/// it to fit an instruction.
const CLIPBOARD_CHUNK: usize = 3072;

/// Write the text of a clipboard as the base64 data of the `blob`s that carry it.
fn encode_clipboard(text: &str) -> Vec<String> {
    text.as_bytes().chunks(CLIPBOARD_CHUNK).map(|chunk| STANDARD.encode(chunk)).collect()
}

/// The text of the clipboard of the remote desktop, collected as it is received.
#[derive(Default)]
struct Incoming {
    /// The stream being collected, when it carries text.
    stream: Option<u32>,
    text: Vec<u8>,
    /// Whether what was received is more than [`MAX_CLIPBOARD`], and is dropped.
    overflowed: bool,
}

impl Incoming {

    /// Follow what happens on the streams, and return the text of a clipboard once it is
    /// complete. An empty one, which the server sends when the connection opens, is not text
    /// worth replacing the clipboard of the user with.
    fn follow(&mut self, event: StreamEvent<'_>) -> Option<String> {

        match event {

            StreamEvent::Open { stream, kind: StreamKind::Clipboard, mimetype, .. } => {
                self.text.clear();
                self.overflowed = false;
                self.stream = mimetype.starts_with("text/").then_some(stream);
                None
            }

            StreamEvent::Data { stream, bytes, .. } if self.stream == Some(stream) => {
                if self.text.len() + bytes.len() > MAX_CLIPBOARD {
                    self.overflowed = true;
                } else {
                    self.text.extend_from_slice(bytes);
                }
                None
            }

            StreamEvent::End { stream, .. } if self.stream == Some(stream) => {
                self.stream = None;
                if self.overflowed || self.text.is_empty() {
                    return None;
                }
                std::str::from_utf8(&self.text).ok().map(str::to_owned)
            }

            _ => None,

        }

    }

}

/// What a connection is opened with.
pub struct Remote<'a> {
    pub session: &'a Session,
    pub connection: &'a Connection,
    pub width: u32,
    pub height: u32,
    /// Whether to tell on the terminal which instructions the display does not draw.
    pub debug: bool,
    /// The directory the data of the streams the server opens is saved in: the clipboard, the
    /// files, and the named pipes.
    pub streams: Option<&'a Path>,
}

/// The streams the server opens, saved to files of a directory, one per stream.
struct Capture {
    dir: PathBuf,
    /// The files being written, with how many bytes they hold, by stream.
    files: BTreeMap<u32, (File, u64)>,
}

impl Capture {

    /// Create the directory the streams are saved in.
    async fn new(dir: &Path) -> Result<Self> {
        tokio::fs::create_dir_all(dir).await?;
        Ok(Self { dir: dir.to_owned(), files: BTreeMap::new() })
    }

    /// Save what happens on a stream.
    async fn handle(&mut self, event: StreamEvent<'_>) -> Result<()> {

        match event {

            StreamEvent::Open { stream, kind, mimetype, name } => {

                let label = if name.is_empty() { "unnamed" } else { name };
                let label: String = label.chars().map(|c| if c.is_alphanumeric() || "-_.".contains(c) { c } else { '_' }).collect();
                let path = self.dir.join(format!("{stream}-{kind:?}-{label}").to_lowercase());

                eprintln!("Stream {stream}: {kind:?} {name:?} ({mimetype}) saved to {}", path.display());
                self.files.insert(stream, (File::create(path).await?, 0));

            }

            StreamEvent::Data { stream, bytes, .. } => {
                if let Some((file, size)) = self.files.get_mut(&stream) {
                    file.write_all(bytes).await?;
                    *size += bytes.len() as u64;
                }
            }

            StreamEvent::End { stream, .. } => {
                if let Some((mut file, size)) = self.files.remove(&stream) {
                    file.flush().await?;
                    eprintln!("Stream {stream} ended after {size} bytes");
                }
            }

        }

        Ok(())

    }

}

/// Acknowledge what a stream carried, which the server waits for before it sends more.
async fn acknowledge(event: StreamEvent<'_>, writer: &TunnelWriter) -> Result<()> {

    let (StreamEvent::Open { stream, .. } | StreamEvent::Data { stream, .. }) = event else {
        return Ok(());
    };

    writer.send(&Instruction::Ack { stream, message: "OK", code: 0 }).await

}

/// Show a connection in the picture until it ends, calling `wake` whenever the picture
/// changed. A server telling why it ended the connection is shown in `ended` of the picture. What is received on `input` is sent to the server.
pub async fn run(
    remote: Remote<'_>,
    picture: Arc<Mutex<Picture>>,
    mut input: UnboundedReceiver<Outgoing>,
    wake: impl Fn(),
) -> Result<()> {

    let params = ConnectParams::new(&remote.connection.identifier)
        .data_source(&remote.connection.data_source)
        .size(remote.width, remote.height)
        .audio(&[]);

    let tunnel = remote.session.connect(&params).await?;
    let (mut reader, writer) = tunnel.split();

    // What the user does goes to the server on a task of its own, so that it is not held
    // up by what the server is sending.
    let debug = remote.debug;
    let input_writer = writer.clone();
    let forwarding = tokio::spawn(async move {

        let mut next_stream = 0;

        while let Some(outgoing) = input.recv().await {

            let sent = match outgoing {
                Outgoing::Clipboard(text) => {

                    if text.len() > MAX_CLIPBOARD {
                        eprintln!("The clipboard is too large to send");
                        continue;
                    }

                    if debug {
                        println!("Clipboard: sending {} bytes to the server: {text:?}", text.len());
                    }

                    // The text is sent as a stream of its own.
                    let stream = next_stream;
                    next_stream += 1;

                    let encoded = encode_clipboard(&text);
                    let mut instructions = Vec::with_capacity(encoded.len() + 2);
                    instructions.push(Instruction::Clipboard { stream, mimetype: "text/plain" });
                    instructions.extend(encoded.iter().map(|data| Instruction::Blob { stream, data }));
                    instructions.push(Instruction::End { stream });
                    input_writer.send_all(&instructions).await

                }
                Outgoing::Instruction(instruction) => input_writer.send(&instruction).await,
                Outgoing::Argument { name, value } => {

                    // A value is sent as a stream of its own.
                    let stream = next_stream;
                    next_stream += 1;

                    let data = STANDARD.encode(value);
                    let argv = Instruction::Argv { stream, mimetype: "text/plain", name: &name };
                    let blob = Instruction::Blob { stream, data: &data };
                    input_writer.send_all(&[argv, blob, Instruction::End { stream }]).await

                }
            };

            if sent.is_err() {
                break;
            }

        }

    });

    let mut display = Display::new();
    let mut shown = u64::MAX;
    let mut result = Ok(());
    let mut reported = (Instant::now(), 0);
    let mut stats = remote.debug.then(|| Stats::new(0));

    let mut streams = Streams::new();
    let mut incoming = Incoming::default();

    let mut capture = match remote.streams {
        Some(dir) => Some(Capture::new(dir).await?),
        None => None,
    };

    loop {

        if let Some(stats) = &mut stats {
            stats.waiting();
        }

        // What was received before the instruction at hand, which is borrowed from the reader.
        let bytes = reader.bytes_received();
        let received = reader.recv().await;

        if let Some(stats) = &mut stats {
            stats.received();
        }

        let instruction = match received {
            Ok(Some(instruction)) => instruction,
            Ok(None) => break,
            // An instruction the client does not understand is skipped, the connection goes on.
            Err(Error::Parse(err @ ParseError::Malformed(_))) => {
                eprintln!("{err}");
                continue;
            }
            Err(err) => {
                result = Err(err);
                break;
            }
        };

        // What the server sends outside of the picture is told as it comes, to see whether the
        // clipboard, a file or a pipe is offered at all.
        if remote.debug {
            if let Instruction::Clipboard { .. } |
                   Instruction::Pipe { .. } |
                   Instruction::File { .. } |
                   Instruction::Argv { .. } |
                   Instruction::Required { .. } |
                   Instruction::Error { .. } = instruction {
                eprintln!("Received {instruction:?}");
            }
        }

        let event = match streams.handle(instruction) {
            Ok(event) => event,
            Err(err) => {
                eprintln!("A stream was skipped: {err}");
                None
            }
        };

        if let Some(event) = event {

            if let Some(text) = incoming.follow(event) {

                if remote.debug {
                    println!("Clipboard: received {} bytes from the server: {text:?}", text.len());
                }

                picture.lock().unwrap().clipboard = Some(text);
                wake();

            }

            // Everything is saved when asked for, and acknowledged; otherwise only the
            // clipboard is taken.
            let is_clipboard = matches!(event, StreamEvent::Open { kind: StreamKind::Clipboard, .. })
                || incoming.stream.is_some();

            if let Some(capture) = &mut capture {
                capture.handle(event).await?;
                acknowledge(event, &writer).await?;
            } else if is_clipboard {
                acknowledge(event, &writer).await?;
            }

        }

        // The server asks for what it needs to go on, such as the login of a terminal.
        if let Instruction::Required { names } = instruction {
            let names = names.map(str::to_owned).collect();
            picture.lock().unwrap().prompts.push(names);
            wake();
        }

        let is_image = matches!(instruction, Instruction::End { .. } | Instruction::InlineImage { .. });
        let started = stats.is_some().then(Instant::now);

        let event = match display.apply(instruction) {
            Ok(event) => event,
            Err(err) => {
                eprintln!("An instruction was skipped: {err}");
                continue;
            }
        };

        if let (Some(stats), Some(started)) = (&mut stats, started) {
            let timing = if is_image { &mut stats.images } else { &mut stats.others };
            timing.add(started.elapsed());
        }

        match event {

            Event::Sync(timestamp) => {

                // The picture is only converted when something was drawn since the last one.
                if display.generation() != shown {
                    shown = display.generation();
                    let started = Instant::now();
                    let (frame, cursor) = display.frame_and_cursor();
                    let mut picture = picture.lock().unwrap();

                    if (picture.width, picture.height) != (frame.width, frame.height) {
                        eprintln!("The remote display is {}x{}", frame.width, frame.height);
                    }

                    picture.update(frame, cursor);
                    drop(picture);

                    if let Some(stats) = &mut stats {
                        stats.conversions.add(started.elapsed());
                    }

                    wake();
                }

                if let Some(stats) = &mut stats {
                    stats.sync();
                    if stats.started.elapsed() >= REPORT_EVERY {
                        stats.report(bytes);
                    }
                }

                if remote.debug && reported.0.elapsed() >= REPORT_EVERY {
                    report_unsupported(&display, &mut reported.1);
                    reported.0 = Instant::now();
                }

                writer.send(&Instruction::Sync { timestamp }).await?;

            }

            Event::Ack(stream) => {
                writer.send(&Instruction::Ack { stream, message: "OK", code: 0 }).await?;
            }

            Event::Name(name) => {
                picture.lock().unwrap().title = Some(name.to_owned());
                wake();
            }

            Event::Error { message, status } => {
                picture.lock().unwrap().ended = Some(format!("{message} ({status})"));
                wake();
            }

            Event::Disconnect => break,
            Event::Cursor |
            Event::None => {}

        }

    }

    forwarding.abort();

    if remote.debug {
        report_unsupported(&display, &mut reported.1);
    }

    result

}

/// Tell which instructions the display did not draw, unless it is what was last told, which
/// is the total of `told`.
fn report_unsupported(display: &Display, told: &mut u64) {

    let unsupported = display.unsupported();
    let total: u64 = unsupported.values().sum();

    if total == *told {
        return;
    }

    *told = total;

    let counts: Vec<String> = unsupported.iter().map(|(opcode, count)| format!("{opcode} ×{count}")).collect();
    eprintln!("Not drawn: {}", counts.join(", "));

}


#[cfg(test)]
mod tests {

    use super::*;

    fn open(stream: u32, mimetype: &str) -> StreamEvent<'_> {
        StreamEvent::Open { stream, kind: StreamKind::Clipboard, mimetype, name: "" }
    }

    fn data(stream: u32, bytes: &[u8]) -> StreamEvent<'_> {
        StreamEvent::Data { stream, kind: StreamKind::Clipboard, bytes }
    }

    fn end(stream: u32) -> StreamEvent<'static> {
        StreamEvent::End { stream, kind: StreamKind::Clipboard }
    }

    #[test]
    fn collects_the_text_of_a_clipboard() {

        let mut incoming = Incoming::default();

        assert_eq!(incoming.follow(open(3, "text/plain")), None);
        assert_eq!(incoming.follow(data(3, b"hel")), None);
        assert_eq!(incoming.follow(data(3, "lo é".as_bytes())), None);
        assert_eq!(incoming.follow(end(3)).as_deref(), Some("hello é"));

        // The next one starts over.
        incoming.follow(open(5, "text/plain"));
        incoming.follow(data(5, b"again"));
        assert_eq!(incoming.follow(end(5)).as_deref(), Some("again"));

    }

    #[test]
    fn ignores_what_is_not_worth_taking() {

        let mut incoming = Incoming::default();

        // An empty clipboard, such as the one sent when the connection opens.
        incoming.follow(open(1, "text/plain"));
        assert_eq!(incoming.follow(end(1)), None);

        // An image.
        incoming.follow(open(2, "image/png"));
        incoming.follow(data(2, b"png"));
        assert_eq!(incoming.follow(end(2)), None);

        // Too much text.
        incoming.follow(open(3, "text/plain"));
        incoming.follow(data(3, &vec![b'a'; MAX_CLIPBOARD]));
        incoming.follow(data(3, b"b"));
        assert_eq!(incoming.follow(end(3)), None);

    }

    #[test]
    fn splits_the_text_to_send() {

        let text = "é".repeat(5000);
        let chunks = encode_clipboard(&text);

        assert!(chunks.len() > 1);
        assert!(chunks.iter().all(|chunk| chunk.len() <= 4096));

        let mut bytes = Vec::new();
        for chunk in &chunks {
            bytes.extend(STANDARD.decode(chunk).unwrap());
        }

        assert_eq!(String::from_utf8(bytes).unwrap(), text);

    }

}
