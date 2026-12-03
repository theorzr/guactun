//! Remote end of the b64tun tunnel: turns text messages into real sockets.
//!
//! Reads messages from the OS clipboard and writes replies to it, both ends meeting through
//! whatever syncs it with the other side, such as guactun's tunnel mode. The protocol is
//! described in [`b64tun::message`]. Needs no privileges and no network configuration,
//! besides `net.ipv4.ping_group_range` including this user, for ICMP echo. Every TCP flow is
//! driven by a task of its own, so a slow connect or a slow peer on one flow never delays the
//! others.
//!
//! A clipboard change is read right away when `wl-paste --watch` (Wayland) or `clipnotify`
//! (X11) is there; otherwise the clipboard is read every [`POLL_EVERY`] instead.
//!
//! Passing `--debug` prints, every [`REPORT_EVERY`], how many messages and bytes have moved
//! in each direction.

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use arboard::Clipboard;
use socket2::{Domain, Protocol as SocketProtocol, Socket, Type};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpStream, UdpSocket};
use tokio::process::{Child, ChildStdout, Command};
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use b64tun::{FlowId, LineBuffer, Message};


/// How often the clipboard is read for new messages, and pending replies are written to it,
/// without a [`Watch`] to tell of a change right away.
const POLL_EVERY: Duration = Duration::from_millis(200);

/// How long a TCP connect, or an ICMP echo reply, is waited for.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// How many bytes of a TCP stream one `Data` message carries.
const CHUNK: usize = 600;

/// How often [`Stats`] are printed, when enabled with `--debug`.
const REPORT_EVERY: Duration = Duration::from_secs(5);

/// Whether `--debug` was passed: besides the periodic [`Stats`], prints why a flow failed.
static DEBUG: AtomicBool = AtomicBool::new(false);

/// Whether an ICMP socket, ping or raw, could be made, the first time one was tried: once
/// this says no, later echoes go straight to [`ping_command`] instead of retrying sockets that
/// need `net.ipv4.ping_group_range` or `CAP_NET_RAW` and plainly have neither.
static ICMP_SOCKET_AVAILABLE: OnceLock<bool> = OnceLock::new();


/// What one of a TCP flow's messages asks the task driving its socket to do.
enum TcpOp {
    Data(Vec<u8>),
    HalfClose,
    Close,
}

/// A UDP flow: its socket, and the task reading the replies it brings back.
struct Datagram {
    socket: Arc<UdpSocket>,
    reader: JoinHandle<()>,
}

/// The flows this end is relaying: TCP by a channel to the task driving its socket, UDP by
/// the socket itself, since sending needs no task of its own.
#[derive(Default)]
struct Flows {
    tcp: Mutex<HashMap<FlowId, UnboundedSender<TcpOp>>>,
    udp: Mutex<HashMap<FlowId, Datagram>>,
}

impl Flows {

    /// Ends and forgets the UDP flow, if there is one of that id: a flow closed by the other
    /// side that is not a TCP one, since that is handled where it is sent to.
    fn close_udp(&self, flow: FlowId) {
        if let Some(datagram) = self.udp.lock().unwrap().remove(&flow) {
            datagram.reader.abort();
        }
    }

}

/// The replies waiting for the next write to the clipboard.
#[derive(Default)]
struct Outbox(Mutex<Vec<u8>>);

impl Outbox {

    fn emit(&self, message: Message) {
        message.write_line(&mut self.0.lock().unwrap());
    }

    /// Takes what is pending, if anything, as text ready for the clipboard.
    fn take(&self) -> Option<String> {
        let mut pending = self.0.lock().unwrap();
        (!pending.is_empty()).then(|| String::from_utf8_lossy(&std::mem::take(&mut *pending)).into_owned())
    }

}

/// Counts of the messages and bytes moved through the clipboard in each direction, printed
/// every [`REPORT_EVERY`] when `--debug` is passed on the command line.
struct Stats {
    started: Instant,
    last_report: Instant,
    received: u64,
    received_bytes: u64,
    sent: u64,
    sent_bytes: u64,
}

impl Stats {

    fn new() -> Self {
        let now = Instant::now();
        Stats { started: now, last_report: now, received: 0, received_bytes: 0, sent: 0, sent_bytes: 0 }
    }

    /// Counts one clipboard read that held new messages from the other side.
    fn received(&mut self, messages: u64, bytes: usize) {
        self.received += messages;
        self.received_bytes += bytes as u64;
    }

    /// Counts one clipboard write carrying messages to the other side.
    fn sent(&mut self, messages: u64, bytes: usize) {
        self.sent += messages;
        self.sent_bytes += bytes as u64;
    }

    fn report_if_due(&mut self) {
        if self.last_report.elapsed() < REPORT_EVERY {
            return;
        }

        self.last_report = Instant::now();
        eprintln!(
            "guacremote: {} messages ({} bytes) from it, {} messages ({} bytes) to it, over {:.0?}",
            self.received, self.received_bytes, self.sent, self.sent_bytes, self.started.elapsed(),
        );

    }

}

#[tokio::main(flavor = "current_thread")]
async fn main() {

    let debug = std::env::args().any(|arg| arg == "--debug");
    DEBUG.store(debug, Ordering::Relaxed);

    let mut clipboard = Clipboard::new().expect("No clipboard on this desktop");
    let outbox = Arc::new(Outbox::default());
    let flows = Arc::new(Flows::default());
    let mut watch = Watch::start().await;
    let mut lines = LineBuffer::new();
    let mut stats = Stats::new();

    // What was last read from the clipboard, and what was last written to it: a reply is not
    // read back as if it were a message from the other side.
    let mut seen = None;
    let mut written = None;

    loop {

        Watch::wait(&mut watch).await;

        if let Ok(text) = clipboard.get_text() {
            if Some(&text) != seen.as_ref() && Some(&text) != written.as_ref() {

                let mut received = 0;
                lines.push(text.as_bytes());
                while let Some(message) = lines.next_message() {
                    if let Ok(message) = message {
                        handle(message, &outbox, &flows);
                        received += 1;
                    }
                }

                if debug && received > 0 {
                    stats.received(received, text.len());
                }

                seen = Some(text);

            }
        }

        if let Some(text) = outbox.take() {
            if clipboard.set_text(text.clone()).is_ok() {
                if debug {
                    stats.sent(text.matches('\n').count() as u64, text.len());
                }
                written = Some(text);
            }
        }

        if debug {
            stats.report_if_due();
        }

    }

}

/// Acts on one message from the other side.
fn handle(message: Message<'_>, outbox: &Arc<Outbox>, flows: &Arc<Flows>) {
    match message {

        Message::Connect { flow, addr, port } => {
            let (ops_tx, ops_rx) = mpsc::unbounded_channel();
            flows.tcp.lock().unwrap().insert(flow, ops_tx.clone());
            tokio::spawn(tcp_flow(flow, addr, port, Arc::clone(outbox), Arc::clone(flows), ops_tx, ops_rx));
        }

        Message::Data { flow, data } => send_tcp_op(flows, flow, TcpOp::Data(data.to_vec())),
        Message::HalfClose { flow } => send_tcp_op(flows, flow, TcpOp::HalfClose),

        Message::Close { flow } => {
            if flows.tcp.lock().unwrap().contains_key(&flow) {
                send_tcp_op(flows, flow, TcpOp::Close);
            } else {
                flows.close_udp(flow);
            }
        }

        Message::Udp { flow, addr, port, data } => {
            let outbox = Arc::clone(outbox);
            let flows = Arc::clone(flows);
            let data = data.to_vec();
            tokio::spawn(async move {
                let _ = send_udp(&flows, &outbox, flow, addr, port, &data).await;
            });
        }

        Message::Icmp { flow, addr, data } => {
            tokio::spawn(icmp_echo(flow, addr, data.to_vec(), Arc::clone(outbox)));
        }

        // `Error`, `UdpReply` and `IcmpReply` only ever travel from here to the other side.
        Message::Error { .. } |
        Message::UdpReply { .. } |
        Message::IcmpReply { .. } => {}

    }
}

/// Sends an operation to the task of a TCP flow, if it is still running.
fn send_tcp_op(flows: &Flows, flow: FlowId, op: TcpOp) {
    if let Some(ops) = flows.tcp.lock().unwrap().get(&flow) {
        let _ = ops.send(op);
    }
}

/// Drives one TCP flow: connects, relays what comes from the peer as `Data` messages, and
/// writes to it what `ops` is told to, until the peer or the other side ends the flow.
async fn tcp_flow(
    flow: FlowId,
    addr: Ipv4Addr,
    port: u16,
    outbox: Arc<Outbox>,
    flows: Arc<Flows>,
    ops_tx: UnboundedSender<TcpOp>,
    mut ops: mpsc::UnboundedReceiver<TcpOp>,
) {

    let connected = timeout(CONNECT_TIMEOUT, TcpStream::connect((addr, port))).await;
    let stream = match connected {
        Ok(Ok(stream)) => stream,
        Ok(Err(err)) => {
            flows.tcp.lock().unwrap().remove(&flow);
            outbox.emit(Message::Error { flow, reason: &err.to_string() });
            return;
        }
        Err(_) => {
            flows.tcp.lock().unwrap().remove(&flow);
            outbox.emit(Message::Error { flow, reason: "Timed out" });
            return;
        }
    };

    let (mut reader, mut writer) = stream.into_split();

    // Tells of the peer's bytes as they come, until it closes or fails, and then tells both
    // the other side and the loop below, which is otherwise waiting for more to write.
    let reading = tokio::spawn({
        let outbox = Arc::clone(&outbox);
        async move {

            let mut buf = [0; CHUNK];
            loop {
                match reader.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => outbox.emit(Message::Data { flow, data: &buf[..n] }),
                }
            }

            outbox.emit(Message::Close { flow });
            let _ = ops_tx.send(TcpOp::Close);

        }
    });

    while let Some(op) = ops.recv().await {
        match op {
            TcpOp::Data(data) => {
                if writer.write_all(&data).await.is_err() {
                    break;
                }
            }
            TcpOp::HalfClose => {
                let _ = writer.shutdown().await;
            }
            TcpOp::Close => break,
        }
    }

    reading.abort();
    flows.tcp.lock().unwrap().remove(&flow);

}

/// Sends a UDP datagram, opening the flow's socket first if this is its first one, which
/// also starts the task telling of what it receives.
async fn send_udp(
    flows: &Arc<Flows>,
    outbox: &Arc<Outbox>,
    flow: FlowId,
    addr: Ipv4Addr,
    port: u16,
    data: &[u8],
) -> std::io::Result<()> {

    let existing = flows.udp.lock().unwrap().get(&flow).map(|datagram| Arc::clone(&datagram.socket));
    let socket = match existing {
        Some(socket) => socket,
        None => {
            let socket = Arc::new(UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?);
            let reader = spawn_udp_reader(flow, Arc::clone(&socket), Arc::clone(outbox));
            flows.udp.lock().unwrap().insert(flow, Datagram { socket: Arc::clone(&socket), reader });
            socket
        }
    };

    socket.send_to(data, (addr, port)).await?;
    Ok(())

}

/// Tells of every datagram the UDP socket of a flow receives, until it fails.
fn spawn_udp_reader(flow: FlowId, socket: Arc<UdpSocket>, outbox: Arc<Outbox>) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut buf = [0; 65535];
        while let Ok(n) = socket.recv(&mut buf).await {
            outbox.emit(Message::UdpReply { flow, data: &buf[..n] });
        }
    })
}

/// Sends one ICMP echo request for `addr`, and tells of the reply, if one comes within
/// [`CONNECT_TIMEOUT`]. Falls back to the `ping` command when no [`IcmpSocket`] can be made
/// at all, a check only ever made once, by [`ICMP_SOCKET_AVAILABLE`]. With `--debug`, a
/// failure to even try is reported on stderr, since it would otherwise look just like a reply
/// that never came.
async fn icmp_echo(flow: FlowId, addr: Ipv4Addr, payload: Vec<u8>, outbox: Arc<Outbox>) {

    if ICMP_SOCKET_AVAILABLE.get() == Some(&false) {
        return ping_command(flow, addr, payload, outbox).await;
    }

    let socket = match new_icmp_socket() {
        Ok(socket) => {
            ICMP_SOCKET_AVAILABLE.get_or_init(|| true);
            socket
        }
        Err(err) => {
            ICMP_SOCKET_AVAILABLE.get_or_init(|| false);
            if DEBUG.load(Ordering::Relaxed) {
                eprintln!("guacremote: no ping socket for {addr} ({err}); falling back to the ping command");
            }
            return ping_command(flow, addr, payload, outbox).await;
        }
    };

    let request = icmp_echo_request(&payload);

    if let Err(err) = socket.socket.send_to(&request, &(addr, 0)).await {
        if DEBUG.load(Ordering::Relaxed) {
            eprintln!("guacremote: could not send the ping to {addr}: {err}");
        }
        return;
    }

    let mut buf = [0; 65535];
    match timeout(CONNECT_TIMEOUT, socket.socket.recv(&mut buf)).await {
        Ok(Ok(n)) => {
            let header = if socket.raw { ip_header_len(&buf[..n]) } else { 0 };
            if n > header + 8 {
                outbox.emit(Message::IcmpReply { flow, data: &buf[header + 8..n] });
            }
        }
        Ok(Err(err)) if DEBUG.load(Ordering::Relaxed) => {
            eprintln!("guacremote: reading the ping reply from {addr} failed: {err}");
        }
        Err(_) if DEBUG.load(Ordering::Relaxed) => {
            eprintln!("guacremote: no ping reply from {addr} within {CONNECT_TIMEOUT:?}");
        }
        _ => {}
    }

}

/// Pings `addr` with the `ping` command instead of a raw socket, and tells of a reply with
/// `payload` echoed back unchanged, since this is only a reachability check: the command
/// does not hand back the actual bytes a real reply carried.
async fn ping_command(flow: FlowId, addr: Ipv4Addr, payload: Vec<u8>, outbox: Arc<Outbox>) {

    let seconds = CONNECT_TIMEOUT.as_secs().to_string();
    let status = Command::new("ping")
        .args(["-n", "-c", "1", "-W", &seconds, &addr.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await;

    match status {
        Ok(status) if status.success() => outbox.emit(Message::IcmpReply { flow, data: &payload }),
        Ok(status) if DEBUG.load(Ordering::Relaxed) => {
            eprintln!("guacremote: ping to {addr} failed ({status})");
        }
        Err(err) if DEBUG.load(Ordering::Relaxed) => {
            eprintln!("guacremote: could not run the ping command for {addr}: {err}");
        }
        _ => {}
    }

}

/// An ICMP socket: an unprivileged ping socket, needing `net.ipv4.ping_group_range` to
/// include this user, or, failing that, a raw socket, needing `CAP_NET_RAW` (granted to this
/// binary with, for example, `setcap cap_net_raw+ep`). A reply on the raw socket carries its
/// IP header along with it, which [`raw`](IcmpSocket::raw) says to skip; a reply on the ping
/// socket does not.
struct IcmpSocket {
    socket: UdpSocket,
    raw: bool,
}

/// Tries an unprivileged ping socket first, then a raw one; the error of whichever was tried
/// last is the one returned, since by then it is the more informative of the two.
fn new_icmp_socket() -> std::io::Result<IcmpSocket> {
    match icmp_socket_of_type(Type::DGRAM) {
        Ok(socket) => Ok(IcmpSocket { socket, raw: false }),
        Err(_) => icmp_socket_of_type(Type::RAW).map(|socket| IcmpSocket { socket, raw: true }),
    }
}

fn icmp_socket_of_type(kind: Type) -> std::io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, kind, Some(SocketProtocol::ICMPV4))?;
    socket.set_nonblocking(true)?;
    UdpSocket::from_std(socket.into())
}

/// The length of the IP header at the start of `packet`, from its IHL nibble.
fn ip_header_len(packet: &[u8]) -> usize {
    packet.first().map_or(0, |byte| (byte & 0x0F) as usize * 4)
}

/// An ICMP echo request of type 8, code 0, id 0 and sequence 1, carrying `payload`.
fn icmp_echo_request(payload: &[u8]) -> Vec<u8> {
    let mut packet = vec![8, 0, 0, 0, 0, 0, 0, 1];
    packet.extend_from_slice(payload);

    let checksum = icmp_checksum(&packet);
    packet[2..4].copy_from_slice(&checksum.to_be_bytes());

    packet
}

/// The checksum of an ICMP packet: the ones'-complement sum of its big-endian halfwords, an
/// odd last byte counted as its high half.
fn icmp_checksum(data: &[u8]) -> u16 {

    let mut halves = data.chunks_exact(2);
    let mut total: u32 = halves.by_ref().map(|half| u16::from_be_bytes([half[0], half[1]]) as u32).sum();

    if let [byte] = halves.remainder() {
        total += (*byte as u32) << 8;
    }

    while total >> 16 != 0 {
        total = (total & 0xFFFF) + (total >> 16);
    }

    !(total as u16)

}

/// What tells this end of a clipboard change right away, instead of only on [`POLL_EVERY`].
enum Watch {
    /// Nothing is there to tell of a change: the clipboard is only read on a timer.
    Polling,
    /// `wl-paste --watch` is left running (and kept, so it is not reaped early); a line on
    /// its stdout is one change.
    Wayland {
        #[allow(dead_code)]
        child: Child,
        lines: tokio::io::Lines<BufReader<ChildStdout>>,
    },
    /// `clipnotify` exits once a change happens, and is started again after.
    Clipnotify,
}

impl Watch {

    /// Starts watching the clipboard, with whatever of `wl-paste --watch` and `clipnotify`
    /// is there, falling back to [`Watch::Polling`].
    async fn start() -> Self {

        if std::env::var_os("WAYLAND_DISPLAY").is_some() && has("wl-paste") && has("wl-copy") {
            if let Some(watch) = Self::start_wayland().await {
                return watch;
            }
        }

        if has("clipnotify") {
            return Watch::Clipnotify;
        }

        Watch::Polling

    }

    async fn start_wayland() -> Option<Self> {

        let mut child = Command::new("wl-paste")
            .args(["--watch", "sh", "-c", "cat >/dev/null; echo"])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .ok()?;

        let stdout = child.stdout.take()?;
        Some(Watch::Wayland { child, lines: BufReader::new(stdout).lines() })

    }

    /// Waits for the clipboard to change, or for [`POLL_EVERY`] to pass without a way to
    /// tell. Falls back to polling if the watcher dies.
    async fn wait(this: &mut Self) {
        match this {

            Watch::Polling => tokio::time::sleep(POLL_EVERY).await,

            Watch::Wayland { lines, .. } => {
                if !matches!(lines.next_line().await, Ok(Some(_))) {
                    *this = Watch::Polling;
                }
            }

            Watch::Clipnotify => {
                let status = Command::new("clipnotify").status().await;
                if !matches!(status, Ok(status) if status.success()) {
                    *this = Watch::Polling;
                }
            }

        }
    }

}

/// Whether `name` is an executable found on `PATH`.
fn has(name: &str) -> bool {
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .any(|dir| dir.join(name).is_file())
}
