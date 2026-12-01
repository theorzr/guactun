//! The WebSocket tunnel: the instructions of a connection, in text messages.
//!
//! A tunnel is a WebSocket opened with the parameters of the connection in its URL, on which
//! the server first announces the identifier of the tunnel, and then sends the instructions
//! of the connection. Both directions are independent, so a tunnel [`split`](Tunnel::split)s
//! into a reader, owned by one task, and a writer, which any task can clone.

use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::fmt::Write as _;
use std::sync::Arc;

use tokio_tungstenite::tungstenite::{Bytes, Error as WsError, Message, Utf8Bytes};
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use futures_util::stream::{SplitSink, SplitStream};
use tokio::time::{self, MissedTickBehavior};
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use rustls::ClientConfig;
use tokio::sync::Mutex;

use crate::protocol::{Instruction, Parser};
use crate::error::{Error, Result};

use super::session::push_encoded;


/// The default delay between the keep-alive pings of a tunnel, well below the time after
/// which a server closes a tunnel it hears nothing from.
pub const DEFAULT_KEEPALIVE: Duration = Duration::from_secs(5);


/// What a tunnel is opened to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// A connection, by its identifier.
    Connection,
    /// A group of balanced connections, by its identifier.
    Group,
    /// A connection already active, which the tunnel joins, by the identifier of the active
    /// connection.
    Active,
}

impl Target {

    fn code(self) -> &'static str {
        match self {
            Self::Connection => "c",
            Self::Group => "g",
            Self::Active => "a",
        }
    }

}

/// The parameters a tunnel is opened with, which the server forwards to the handshake it
/// does with guacd on behalf of the client.
#[derive(Debug, Clone)]
pub struct ConnectParams<'a> {
    id: &'a str,
    target: Target,
    width: u32,
    height: u32,
    dpi: u32,
    audio: &'a [&'a str],
    video: &'a [&'a str],
    image: &'a [&'a str],
    timezone: Option<&'a str>,
    data_source: Option<&'a str>,
    keepalive: Duration,
}

impl<'a> ConnectParams<'a> {

    /// Parameters for the connection of the given identifier, with a 1024x768 display at 96
    /// DPI, no audio, no video, and the image formats of a browser.
    pub fn new(id: &'a str) -> Self {
        Self {
            id,
            target: Target::Connection,
            width: 1024,
            height: 768,
            dpi: 96,
            audio: &[],
            video: &[],
            image: &["image/png", "image/jpeg", "image/webp"],
            timezone: None,
            data_source: None,
            keepalive: DEFAULT_KEEPALIVE,
        }
    }

    /// Open the tunnel to another kind of target than a connection.
    pub fn target(mut self, target: Target) -> Self {
        self.target = target;
        self
    }

    /// Set the size of the remote display, in pixels.
    pub fn size(mut self, width: u32, height: u32) -> Self {
        self.width = width;
        self.height = height;
        self
    }

    /// Set the resolution of the remote display, in dots per inch.
    pub fn dpi(mut self, dpi: u32) -> Self {
        self.dpi = dpi;
        self
    }

    /// The audio mimetypes the client can play.
    pub fn audio(mut self, mimetypes: &'a [&'a str]) -> Self {
        self.audio = mimetypes;
        self
    }

    /// The video mimetypes the client can play.
    pub fn video(mut self, mimetypes: &'a [&'a str]) -> Self {
        self.video = mimetypes;
        self
    }

    /// The image mimetypes the client can decode.
    pub fn image(mut self, mimetypes: &'a [&'a str]) -> Self {
        self.image = mimetypes;
        self
    }

    /// The time zone of the client, as an IANA name.
    pub fn timezone(mut self, timezone: &'a str) -> Self {
        self.timezone = Some(timezone);
        self
    }

    /// The data source the connection is in, which is the one of the session by default.
    /// It is [`crate::Connection::data_source`] when the session was authenticated by a single
    /// sign-on provider, whose own data source holds no connection.
    pub fn data_source(mut self, data_source: &'a str) -> Self {
        self.data_source = Some(data_source);
        self
    }

    /// The delay between the pings keeping the tunnel alive.
    pub fn keepalive(mut self, delay: Duration) -> Self {
        self.keepalive = delay;
        self
    }

    /// Write the URL of the tunnel, the parameters being those of its query.
    fn url(&self, base: &str, token: &str, data_source: &str) -> Result<String> {

        let rest = if let Some(rest) = base.strip_prefix("https://") {
            ("wss://", rest)
        } else if let Some(rest) = base.strip_prefix("http://") {
            ("ws://", rest)
        } else {
            return Err(Error::InvalidUrl(base.to_owned()));
        };

        let mut url = String::with_capacity(base.len() + 256);
        url.push_str(rest.0);
        url.push_str(rest.1);
        url.push_str("/websocket-tunnel?token=");
        push_encoded(&mut url, token);
        url.push_str("&GUAC_DATA_SOURCE=");
        push_encoded(&mut url, self.data_source.unwrap_or(data_source));
        url.push_str("&GUAC_ID=");
        push_encoded(&mut url, self.id);
        let _ = write!(url, "&GUAC_TYPE={}", self.target.code());
        let _ = write!(url, "&GUAC_WIDTH={}", self.width);
        let _ = write!(url, "&GUAC_HEIGHT={}", self.height);
        let _ = write!(url, "&GUAC_DPI={}", self.dpi);

        let kinds = [("AUDIO", self.audio), ("VIDEO", self.video), ("IMAGE", self.image)];
        for (name, values) in kinds {
            for value in values {
                let _ = write!(url, "&GUAC_{name}=");
                push_encoded(&mut url, value);
            }
        }

        if let Some(timezone) = self.timezone {
            url.push_str("&GUAC_TIMEZONE=");
            push_encoded(&mut url, timezone);
        }

        Ok(url)

    }

}

/// A tunnel to a connection of the server.
///
/// While a writer of the tunnel is alive, the tunnel is kept alive by pings sent from a task
/// of the runtime: dropping every writer ends them, and the server closes the tunnel soon
/// after.
pub struct Tunnel {
    uuid: String,
    reader: TunnelReader,
    writer: TunnelWriter,
}

impl Tunnel {

    pub(crate) async fn connect(
        base: &str,
        auth_token: &str,
        data_source: &str,
        params: &ConnectParams<'_>,
        tls: &Arc<ClientConfig>,
    ) -> Result<Self> {

        let url = params.url(base, auth_token, data_source)?;
        let mut request = url.into_client_request()?;
        let protocol = HeaderValue::from_static("guacamole");
        request.headers_mut().insert("Sec-WebSocket-Protocol", protocol);

        // Small messages, such as the answers to the syncs of the server, are sent at once
        // rather than held to be joined with the next: the server paces its frames by how
        // quickly it is answered.
        let connector = Connector::Rustls(Arc::clone(tls));
        let disable_nagle = true;
        let connecting = tokio_tungstenite::connect_async_tls_with_config(
            request,
            None,
            disable_nagle,
            Some(connector),
        );

        let (socket, _) = connecting.await?;
        let (sink, stream) = socket.split();

        let mut reader = TunnelReader { stream, parser: Parser::new(), received: 0 };
        let writer = TunnelWriter {
            sink: Arc::new(Mutex::new(sink)),
            pool: Arc::new(Pool::default()),
        };

        // The first instruction announces the tunnel, the others being those of the connection.
        let first = reader.recv().await?;
        let Some(first) = first else {
            return Err(Error::Protocol("The tunnel closed before announcing itself"));
        };

        let Instruction::TunnelId { uuid } = first else {
            return Err(Error::Protocol("The tunnel did not announce itself"));
        };

        let uuid = uuid.to_owned();
        let sink = Arc::downgrade(&writer.sink);
        tokio::spawn(keep_alive(sink, Arc::clone(&writer.pool), params.keepalive));
        Ok(Self { uuid, reader, writer })

    }

    /// Return the identifier of the tunnel, which the server also knows it by.
    pub fn uuid(&self) -> &str {
        &self.uuid
    }

    /// Split the tunnel into the half that reads and the half that writes.
    pub fn split(self) -> (TunnelReader, TunnelWriter) {
        (self.reader, self.writer)
    }

    /// See [`TunnelReader::recv`].
    pub async fn recv(&mut self) -> Result<Option<Instruction<'_>>> {
        self.reader.recv().await
    }

    /// See [`TunnelWriter::send`].
    pub async fn send(&self, instruction: &Instruction<'_>) -> Result<()> {
        self.writer.send(instruction).await
    }

}

/// The half of a tunnel that reads the instructions of the server.
pub struct TunnelReader {
    stream: SplitStream<WebSocketStream<MaybeTlsStream<TcpStream>>>,
    parser: Parser,
    received: u64,
}

impl TunnelReader {

    /// Return how many bytes of instructions the server sent through the tunnel so far.
    pub fn bytes_received(&self) -> u64 {
        self.received
    }

    /// Wait for the next instruction of the server, whose texts are borrowed until the next
    /// call. Messages hold any number of instructions, or only a part of one, which is not
    /// returned until it is whole.
    ///
    /// An instruction that is malformed is an error, [`Parse`](Error::Parse) with
    /// [`ParseError::Malformed`](crate::protocol::ParseError::Malformed), that the tunnel
    /// survives: the next call goes on with the instruction after it.
    ///
    /// This is cancel safe: nothing is lost if the future is dropped before it completes.
    ///
    /// Returns `None` once the server closed the tunnel normally, and an error if it closed
    /// it for a reason, as when the connection to the remote host failed.
    pub async fn recv(&mut self) -> Result<Option<Instruction<'_>>> {

        while !self.parser.advance()? {

            let next = self.stream.next().await;
            let message = match next {
                Some(Ok(message)) => message,
                Some(Err(WsError::ConnectionClosed | WsError::AlreadyClosed)) |
                None => return Ok(None),
                Some(Err(err)) => return Err(err.into()),
            };

            match message {
                Message::Text(text) => {
                    self.received += text.len() as u64;
                    self.parser.feed(text.as_bytes());
                }
                Message::Binary(bytes) => {
                    self.received += bytes.len() as u64;
                    self.parser.feed(&bytes);
                }
                Message::Close(frame) => return closed(frame),
                Message::Ping(_) |
                Message::Pong(_) |
                Message::Frame(_) => {}
            }

        }

        Ok(self.parser.current()?)

    }

}

/// What the close frame of the server means for the tunnel.
fn closed(frame: Option<CloseFrame>) -> Result<Option<Instruction<'static>>> {
    match frame {
        Some(frame) if frame.code != CloseCode::Normal => Err(Error::Closed {
            code: frame.code.into(),
            reason: frame.reason.to_string(),
        }),
        _ => Ok(None),
    }
}

/// The half of a tunnel that writes the instructions of the client, which can be cloned to
/// write from many tasks: the instructions are sent in the order the calls get their turn.
#[derive(Clone)]
pub struct TunnelWriter {
    sink: Arc<Mutex<SplitSink<WebSocketStream<MaybeTlsStream<TcpStream>>, Message>>>,
    /// The buffers the messages are written in, which come back once they are sent.
    pool: Arc<Pool>,
}

impl TunnelWriter {

    /// Send an instruction. It is written straight into a buffer of the message, which is
    /// allocated for its size once and used again for the next messages, see [`Pool`].
    pub async fn send(&self, instruction: &Instruction<'_>) -> Result<()> {
        let message = self.pool.message(std::slice::from_ref(instruction));
        self.send_message(message).await
    }

    /// Send instructions in a single message, which is what to do with many small ones, such
    /// as the moves of a mouse: the server reads them the same, in order.
    pub async fn send_all(&self, instructions: &[Instruction<'_>]) -> Result<()> {
        let message = self.pool.message(instructions);
        self.send_message(message).await
    }

    /// Tell the server to close the connection, then close the tunnel.
    pub async fn close(&self) -> Result<()> {
        self.send(&Instruction::Disconnect).await?;
        self.sink.lock().await.close().await?;
        Ok(())
    }

    async fn send_message(&self, message: Message) -> Result<()> {
        self.sink.lock().await.send(message).await?;
        Ok(())
    }

}

/// Ping the server until the tunnel is dropped or fails, which is how a tunnel is kept alive.
/// It holds the sink weakly, so as not to keep a tunnel nobody uses open.
///
/// The ping is for the web server, which answers it itself. A `nop` goes with it, which the web
/// server forwards: guacd ends the connection of a client it hears nothing from, which would
/// be the case of a user leaving a still picture alone.
async fn keep_alive(
    sink: std::sync::Weak<Mutex<SplitSink<WebSocketStream<MaybeTlsStream<TcpStream>>, Message>>>,
    pool: Arc<Pool>,
    delay: Duration,
) {

    let mut interval = time::interval(delay);
    interval.set_missed_tick_behavior(MissedTickBehavior::Delay);

    // The first tick is immediate.
    interval.tick().await;

    loop {

        interval.tick().await;

        let Some(sink) = sink.upgrade() else { return };
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let ping = Instruction::Ping { timestamp: now.as_millis() as u64 };

        if sink.lock().await.send(pool.message(&[ping, Instruction::Nop])).await.is_err() {
            return;
        }

    }

}


// --- Buffers --- //

/// How many buffers a pool keeps, which is what a few messages in flight need.
const POOLED_BUFFERS: usize = 8;

/// The largest buffer a pool keeps, a larger one being freed rather than held for good.
const POOLED_CAPACITY: usize = 1 << 20;

/// The buffers the messages of a tunnel are written in.
///
/// A message owns the memory of its text, so that each one would allocate its own. Instead
/// its buffer is lent by the pool and comes back as soon as the message is dropped, which is
/// once it was written to the socket: a tunnel that sends all along uses a few buffers, however
/// large the messages are. What remains per message is the small node holding the buffer in
/// the message, which does not depend on its size.
#[derive(Default)]
struct Pool {
    buffers: std::sync::Mutex<Vec<String>>,
}

impl Pool {

    /// Write instructions in a buffer of the pool, and make a message of it.
    fn message(self: &Arc<Self>, instructions: &[Instruction<'_>]) -> Message {

        let size = instructions.iter().map(Instruction::size_hint).sum();
        let mut wire = self.take(size);
        for instruction in instructions {
            instruction.encode_into(&mut wire);
        }

        let bytes = Bytes::from_owner(Lent { wire, pool: Arc::clone(self) });

        // SAFETY: the bytes are those of a `String`.
        Message::Text(unsafe { Utf8Bytes::from_bytes_unchecked(bytes) })

    }

    /// Take an empty buffer with room for the given size, a new one if there is none.
    fn take(&self, size: usize) -> String {
        let mut wire = self.buffers.lock().unwrap().pop().unwrap_or_default();
        wire.reserve(size);
        wire
    }

    fn give(&self, mut wire: String) {

        if wire.capacity() > POOLED_CAPACITY {
            return;
        }

        wire.clear();
        let mut buffers = self.buffers.lock().unwrap();
        if buffers.len() < POOLED_BUFFERS {
            buffers.push(wire);
        }

    }

}

/// A buffer lent by a pool to a message, which gives it back when it is dropped.
struct Lent {
    wire: String,
    pool: Arc<Pool>,
}

impl AsRef<[u8]> for Lent {
    fn as_ref(&self) -> &[u8] {
        self.wire.as_bytes()
    }
}

impl Drop for Lent {
    fn drop(&mut self) {
        self.pool.give(std::mem::take(&mut self.wire));
    }
}


#[cfg(test)]
mod tests {

    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    use super::*;

    /// An allocator counting the bytes the current thread allocates.
    struct Counting;

    thread_local! {
        static ALLOCATED: Cell<usize> = const { Cell::new(0) };
    }

    // SAFETY: every call is handed to the system allocator as it is.
    unsafe impl GlobalAlloc for Counting {

        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            ALLOCATED.with(|allocated| allocated.set(allocated.get() + layout.size()));
            unsafe { System.alloc(layout) }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            unsafe { System.dealloc(ptr, layout) }
        }

    }

    #[global_allocator]
    static COUNTING: Counting = Counting;

    fn allocated() -> usize {
        ALLOCATED.with(Cell::get)
    }

    #[test]
    fn messages_reuse_their_buffers() {

        let pool = Arc::new(Pool::default());
        let blob = "x".repeat(64 * 1024);
        let blob = Instruction::Blob { stream: 1, data: &blob };

        // The first message makes the buffer, which the following ones use again.
        drop(pool.message(&[blob]));

        let before = allocated();
        for _ in 0..100 {
            let message = pool.message(&[blob]);
            assert!(matches!(&message, Message::Text(text) if text.len() > 64 * 1024));
        }
        let pooled = allocated() - before;

        // What is not pooled allocates a buffer of the size of the message every time.
        let before = allocated();
        for _ in 0..100 {
            let mut wire = String::with_capacity(blob.size_hint());
            blob.encode_into(&mut wire);
            drop(Message::text(wire));
        }
        let unpooled = allocated() - before;

        assert!(unpooled >= 100 * 64 * 1024, "{unpooled}");
        assert!(pooled < 100 * 256, "{pooled} bytes allocated for 100 messages");

    }

    #[test]
    fn messages_hold_what_was_written() {

        let pool = Arc::new(Pool::default());
        let batch = [Instruction::Nop, Instruction::Key { keysym: 97, pressed: true }];

        let Message::Text(text) = pool.message(&batch) else { panic!("not a text message") };
        assert_eq!(text.as_str(), "3.nop;3.key,2.97,1.1;");

        // Only a few buffers are kept, and not the huge ones.
        let huge = "x".repeat(POOLED_CAPACITY + 1);
        drop(pool.message(&[Instruction::Blob { stream: 1, data: &huge }]));
        assert!(pool.buffers.lock().unwrap().is_empty());

        let messages: Vec<_> = (0..POOLED_BUFFERS + 4)
            .map(|_| pool.message(&[Instruction::Nop]))
            .collect();

        drop(messages);
        assert_eq!(pool.buffers.lock().unwrap().len(), POOLED_BUFFERS);

    }

}
