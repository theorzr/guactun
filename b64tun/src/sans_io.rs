//! The tunnel logic without any I/O.
//!
//! [`Core`] consumes IP packets (from a TUN device) and [`Message`]s (from the remote
//! side), and produces packets to write back to the TUN device and messages to send to the
//! remote side. TCP is terminated in a userspace stack (smoltcp), so only byte streams
//! cross the message link; UDP datagrams and ICMP echo payloads are forwarded one by one.
//! The caller owns all sockets, threads and timers: feed input, call [`Core::poll`], then
//! drain the output queues, and call `poll` again no later than [`Core::poll_delay`].

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::Ipv4Addr;
use std::time::{Duration, Instant as StdInstant};

use smoltcp::iface::{Config as IfaceConfig, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::tcp;
use smoltcp::time::Instant;
use smoltcp::wire::{HardwareAddress, IpAddress, IpCidr, IpEndpoint, Ipv4Address};

use crate::message::{FlowId, Message};
use crate::Config;

/// Largest raw payload carried by a single `Data` or `Udp` message.
const CHUNK: usize = 600;
const TCP_BUF: usize = 32 * 1024;
const UDP_IDLE: Duration = Duration::from_secs(60);
const LISTENER_IDLE: Duration = Duration::from_secs(60);
const ICMP_IDLE: Duration = Duration::from_secs(30);

// --- Queues --- //

/// IP packets queued back to back in one buffer, each preceded by its length, so that queueing
/// a packet allocates nothing once the buffer has grown to its working size.
#[derive(Default)]
struct Frames {
    buf: Vec<u8>,
    /// Start of the first packet not yet popped.
    pos: usize,
}

impl Frames {
    /// Queues a packet of `len` zeroed bytes, which `fill` sets, and returns what `fill` returns.
    fn push<R>(&mut self, len: usize, fill: impl FnOnce(&mut [u8]) -> R) -> R {
        if self.pos == self.buf.len() {
            self.buf.clear();
            self.pos = 0;
        }
        self.buf.extend_from_slice(&(len as u32).to_le_bytes());
        let start = self.buf.len();
        self.buf.resize(start + len, 0);
        fill(&mut self.buf[start..])
    }

    fn pop(&mut self) -> Option<&[u8]> {
        if self.pos == self.buf.len() {
            self.buf.clear();
            self.pos = 0;
            return None;
        }
        let start = self.pos + 4;
        let len = u32::from_le_bytes(self.buf[self.pos..start].try_into().unwrap());
        self.pos = start + len as usize;
        Some(&self.buf[start..self.pos])
    }
}

/// What a queued [`Pending`] message is.
#[derive(Clone, Copy)]
enum Kind {
    Connect,
    Data,
    HalfClose,
    Close,
    Udp,
    Icmp,
}

/// A message for the remote side, whose payload is the next `len` bytes of [`Output::data`].
struct Pending {
    kind: Kind,
    flow: FlowId,
    addr: Ipv4Addr,
    port: u16,
    len: usize,
}

/// Messages for the remote side. Their payloads are queued back to back in one buffer, which
/// is emptied whenever the queue is, so messages are handed out as borrows of it.
#[derive(Default)]
struct Output {
    queue: VecDeque<Pending>,
    data: Vec<u8>,
    /// Start of the payload of the first queued message.
    pos: usize,
}

impl Output {
    fn event(&mut self, kind: Kind, flow: FlowId) {
        self.queue.push_back(Pending { kind, flow, addr: Ipv4Addr::UNSPECIFIED, port: 0, len: 0 });
    }

    fn connect(&mut self, flow: FlowId, addr: Ipv4Addr, port: u16) {
        self.queue.push_back(Pending { kind: Kind::Connect, flow, addr, port, len: 0 });
    }

    fn copy(&mut self, kind: Kind, flow: FlowId, addr: Ipv4Addr, port: u16, data: &[u8]) {
        self.data.extend_from_slice(data);
        self.queue.push_back(Pending { kind, flow, addr, port, len: data.len() });
    }

    /// Queues a `Data` message with what the socket has to read, up to [`CHUNK`] bytes, and
    /// tells whether there was any.
    fn recv_data(&mut self, flow: FlowId, sock: &mut tcp::Socket) -> bool {
        let start = self.data.len();
        self.data.resize(start + CHUNK, 0);
        let len = sock.recv_slice(&mut self.data[start..]).unwrap_or(0);
        self.data.truncate(start + len);
        if len > 0 {
            self.queue.push_back(Pending { kind: Kind::Data, flow, addr: Ipv4Addr::UNSPECIFIED, port: 0, len });
        }
        len > 0
    }

    fn next(&mut self) -> Option<Message<'_>> {
        let Some(Pending { kind, flow, addr, port, len }) = self.queue.pop_front() else {
            self.data.clear();
            self.pos = 0;
            return None;
        };
        let data = &self.data[self.pos..self.pos + len];
        self.pos += len;
        Some(match kind {
            Kind::Connect => Message::Connect { flow, addr, port },
            Kind::Data => Message::Data { flow, data },
            Kind::HalfClose => Message::HalfClose { flow },
            Kind::Close => Message::Close { flow },
            Kind::Udp => Message::Udp { flow, addr, port, data },
            Kind::Icmp => Message::Icmp { flow, addr, data },
        })
    }
}

// --- Device handed to smoltcp --- //

/// Packets are queued by hand, in both directions.
struct QueueDevice {
    mtu: usize,
    /// Packets read from the TUN device.
    rx: Frames,
    /// Packets to write to the TUN device.
    tx: Frames,
}

struct Rx<'a> {
    packet: &'a [u8],
}

struct Tx<'a> {
    frames: &'a mut Frames,
}

impl RxToken for Rx<'_> {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(self.packet)
    }
}

impl TxToken for Tx<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        self.frames.push(len, f)
    }
}

impl Device for QueueDevice {
    type RxToken<'a> = Rx<'a>;
    type TxToken<'a> = Tx<'a>;

    fn receive(&mut self, _: Instant) -> Option<(Rx<'_>, Tx<'_>)> {
        let packet = self.rx.pop()?;
        Some((Rx { packet }, Tx { frames: &mut self.tx }))
    }

    fn transmit(&mut self, _: Instant) -> Option<Tx<'_>> {
        Some(Tx { frames: &mut self.tx })
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ip;
        caps.max_transmission_unit = self.mtu;
        caps
    }
}

// --- Raw IPv4 helpers for the packets we build and parse ourselves --- //

fn checksum(data: &[u8]) -> u16 {
    let mut sum = 0u32;
    for pair in data.chunks(2) {
        sum += u32::from(pair[0]) << 8 | u32::from(*pair.get(1).unwrap_or(&0));
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// Queues an IPv4 packet whose payload of `payload_len` bytes is set by `fill`.
fn push_ipv4(frames: &mut Frames, src: Ipv4Addr, dst: Ipv4Addr, proto: u8, payload_len: usize, fill: impl FnOnce(&mut [u8])) {
    frames.push(20 + payload_len, |p| {
        p[0] = 0x45;
        p[2..4].copy_from_slice(&((20 + payload_len) as u16).to_be_bytes());
        p[8] = 64;
        p[9] = proto;
        p[12..16].copy_from_slice(&src.octets());
        p[16..20].copy_from_slice(&dst.octets());
        let c = checksum(&p[..20]);
        p[10..12].copy_from_slice(&c.to_be_bytes());
        fill(&mut p[20..]);
    });
}

struct Ipv4View<'a> {
    src: Ipv4Addr,
    dst: Ipv4Addr,
    proto: u8,
    payload: &'a [u8],
}

fn parse_ipv4(p: &[u8]) -> Option<Ipv4View<'_>> {
    if p.len() < 20 || p[0] >> 4 != 4 {
        return None;
    }
    let ihl = usize::from(p[0] & 0xf) * 4;
    let total = usize::from(u16::from_be_bytes([p[2], p[3]]));
    // Fragments are not reassembled.
    if ihl < 20 || total > p.len() || total < ihl || u16::from_be_bytes([p[6], p[7]]) & 0x3fff != 0 {
        return None;
    }
    Some(Ipv4View {
        src: Ipv4Addr::new(p[12], p[13], p[14], p[15]),
        dst: Ipv4Addr::new(p[16], p[17], p[18], p[19]),
        proto: p[9],
        payload: &p[ihl..total],
    })
}

// --- Tunnel state --- //

type Tuple = (Ipv4Addr, u16, Ipv4Addr, u16);

struct TcpFlow {
    id: Option<FlowId>,
    created: StdInstant,
    tuple: Tuple,
    /// Bytes from the remote still waiting for room in the socket's send buffer.
    outbuf: VecDeque<u8>,
    sent_half_close: bool,
    /// The remote will send no more data: send a FIN once `outbuf` is flushed.
    remote_done: bool,
}

struct UdpFlow {
    src: Ipv4Addr,
    sport: u16,
    dst: Ipv4Addr,
    dport: u16,
    last: StdInstant,
}

struct IcmpPending {
    src: Ipv4Addr,
    dst: Ipv4Addr,
    ident: u16,
    seq: u16,
    at: StdInstant,
}

/// The tunnel state machine. See the [module documentation](self).
pub struct Core {
    start: StdInstant,
    dev: QueueDevice,
    iface: Interface,
    sockets: SocketSet<'static>,
    next_id: FlowId,
    tcp: HashMap<SocketHandle, TcpFlow>,
    tcp_by_id: HashMap<FlowId, SocketHandle>,
    tuples: HashSet<Tuple>,
    udp: HashMap<FlowId, UdpFlow>,
    udp_by_key: HashMap<Tuple, FlowId>,
    icmp: HashMap<FlowId, IcmpPending>,
    out: Output,
    /// Sockets visited by one [`service`](Core::service) pass, kept to reuse its allocation.
    handles: Vec<SocketHandle>,
}

impl Core {
    pub fn new(config: &Config) -> Self {
        let mut dev = QueueDevice { mtu: config.mtu, rx: Frames::default(), tx: Frames::default() };
        let mut iface_config = IfaceConfig::new(HardwareAddress::Ip);
        iface_config.random_seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64);
        let mut iface = Interface::new(iface_config, &mut dev, Instant::from_millis(0));
        let ip = Ipv4Address::from(config.stack_ip);
        iface.update_ip_addrs(|addrs| addrs.push(IpCidr::new(IpAddress::Ipv4(ip), 30)).unwrap());
        // AnyIP: the default route's gateway is the interface itself, so the stack
        // accepts packets for every destination address.
        iface.routes_mut().add_default_ipv4_route(ip).unwrap();
        iface.set_any_ip(true);
        Core {
            start: StdInstant::now(),
            dev,
            iface,
            sockets: SocketSet::new(vec![]),
            next_id: 1,
            tcp: HashMap::new(),
            tcp_by_id: HashMap::new(),
            tuples: HashSet::new(),
            udp: HashMap::new(),
            udp_by_key: HashMap::new(),
            icmp: HashMap::new(),
            out: Output::default(),
            handles: Vec::new(),
        }
    }

    /// Takes the next message to send to the remote side. It borrows from the queue, so it
    /// must be used before the core is called again.
    pub fn next_message(&mut self) -> Option<Message<'_>> {
        self.out.next()
    }

    /// Whether [`next_message`](Self::next_message) would return a message.
    pub fn has_messages(&self) -> bool {
        !self.out.queue.is_empty()
    }

    /// Takes the next IP packet to write to the TUN device. It borrows from the queue, so it
    /// must be used before the core is called again.
    pub fn next_packet(&mut self) -> Option<&[u8]> {
        self.dev.tx.pop()
    }

    /// How long until [`poll`](Self::poll) must run again if nothing else arrives
    /// (zero means now), or `None` when nothing is scheduled.
    pub fn poll_delay(&mut self) -> Option<Duration> {
        let now = self.now();
        self.iface
            .poll_delay(now, &self.sockets)
            .map(|d| Duration::from_micros(d.total_micros()))
    }

    /// Runs the TCP stack, moves data between its sockets and the message queue, and
    /// expires idle flows. Call it after feeding input and whenever `poll_delay` elapses.
    pub fn poll(&mut self) {
        self.pump();
        self.service();
        self.pump();
        self.expire();
    }

    /// Feeds one IP packet read from the TUN device. Non-IPv4 packets, fragments and
    /// protocols other than TCP, UDP and ICMP echo are dropped.
    pub fn handle_packet(&mut self, pkt: &[u8]) {
        let Some(ip) = parse_ipv4(pkt) else { return };
        match ip.proto {
            1 => self.icmp_request(&ip),
            17 => self.udp_request(&ip),
            6 => {
                let tcp = ip.payload;
                if tcp.len() >= 20 {
                    let sport = u16::from_be_bytes([tcp[0], tcp[1]]);
                    let dport = u16::from_be_bytes([tcp[2], tcp[3]]);
                    let (syn, ack) = (tcp[13] & 0x02 != 0, tcp[13] & 0x10 != 0);
                    let tuple = (ip.src, sport, ip.dst, dport);
                    if syn && !ack && !self.tuples.contains(&tuple) {
                        self.listen(tuple);
                    }
                }
                self.dev.rx.push(pkt.len(), |queued| queued.copy_from_slice(pkt));
            }
            _ => {}
        }
    }

    /// Feeds one message received from the remote side. Messages for unknown flows and
    /// messages that only travel from the local to the remote side are ignored.
    pub fn handle_message(&mut self, msg: Message<'_>) {
        match msg {
            Message::UdpReply { flow, data } => self.udp_reply(flow, data),
            Message::IcmpReply { flow, data } => self.icmp_reply(flow, data),
            Message::Data { flow, data } => {
                if let Some(f) = self.tcp_flow(flow) {
                    f.outbuf.extend(data);
                }
            }
            Message::HalfClose { flow } |
            Message::Close { flow } => {
                if let Some(f) = self.tcp_flow(flow) {
                    f.remote_done = true;
                }
            }
            Message::Error { flow, .. } => {
                if let Some(&handle) = self.tcp_by_id.get(&flow) {
                    self.sockets.get_mut::<tcp::Socket>(handle).abort();
                }
            }
            Message::Connect { .. } |
            Message::Udp { .. } |
            Message::Icmp { .. } => {}
        }
    }

    fn now(&self) -> Instant {
        Instant::from_micros(self.start.elapsed().as_micros() as i64)
    }

    fn new_id(&mut self) -> FlowId {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn tcp_flow(&mut self, id: FlowId) -> Option<&mut TcpFlow> {
        let handle = self.tcp_by_id.get(&id)?;
        self.tcp.get_mut(handle)
    }

    /// Creates a listening socket bound to the destination of a fresh SYN.
    fn listen(&mut self, tuple: Tuple) {
        let mut sock = tcp::Socket::new(
            tcp::SocketBuffer::new(vec![0; TCP_BUF]),
            tcp::SocketBuffer::new(vec![0; TCP_BUF]),
        );
        sock.set_nagle_enabled(false);
        let local = IpEndpoint::new(IpAddress::Ipv4(Ipv4Address::from(tuple.2)), tuple.3);
        if sock.listen(local).is_err() {
            return;
        }
        let handle = self.sockets.add(sock);
        self.tuples.insert(tuple);
        self.tcp.insert(
            handle,
            TcpFlow {
                id: None,
                created: StdInstant::now(),
                tuple,
                outbuf: VecDeque::new(),
                sent_half_close: false,
                remote_done: false,
            },
        );
    }

    fn udp_request(&mut self, ip: &Ipv4View) {
        let u = ip.payload;
        if u.len() < 8 {
            return;
        }
        let sport = u16::from_be_bytes([u[0], u[1]]);
        let dport = u16::from_be_bytes([u[2], u[3]]);
        let len = usize::from(u16::from_be_bytes([u[4], u[5]])).clamp(8, u.len());
        let key = (ip.src, sport, ip.dst, dport);
        let flow = match self.udp_by_key.get(&key) {
            Some(&id) => id,
            None => {
                let id = self.new_id();
                self.udp_by_key.insert(key, id);
                self.udp.insert(
                    id,
                    UdpFlow { src: ip.src, sport, dst: ip.dst, dport, last: StdInstant::now() },
                );
                id
            }
        };
        if let Some(f) = self.udp.get_mut(&flow) {
            f.last = StdInstant::now();
        }
        self.out.copy(Kind::Udp, flow, ip.dst, dport, &u[8..len]);
    }

    fn udp_reply(&mut self, flow: FlowId, data: &[u8]) {
        let Some(f) = self.udp.get_mut(&flow) else { return };
        f.last = StdInstant::now();
        push_ipv4(&mut self.dev.tx, f.dst, f.src, 17, 8 + data.len(), |u| {
            u[0..2].copy_from_slice(&f.dport.to_be_bytes());
            u[2..4].copy_from_slice(&f.sport.to_be_bytes());
            u[4..6].copy_from_slice(&((8 + data.len()) as u16).to_be_bytes());
            u[8..].copy_from_slice(data);
        });
    }

    fn icmp_request(&mut self, ip: &Ipv4View) {
        let m = ip.payload;
        if m.len() < 8 || m[0] != 8 {
            return;
        }
        let flow = self.new_id();
        self.icmp.insert(
            flow,
            IcmpPending {
                src: ip.src,
                dst: ip.dst,
                ident: u16::from_be_bytes([m[4], m[5]]),
                seq: u16::from_be_bytes([m[6], m[7]]),
                at: StdInstant::now(),
            },
        );
        self.out.copy(Kind::Icmp, flow, ip.dst, 0, &m[8..]);
    }

    fn icmp_reply(&mut self, flow: FlowId, data: &[u8]) {
        let Some(p) = self.icmp.remove(&flow) else { return };
        push_ipv4(&mut self.dev.tx, p.dst, p.src, 1, 8 + data.len(), |m| {
            m[4..6].copy_from_slice(&p.ident.to_be_bytes());
            m[6..8].copy_from_slice(&p.seq.to_be_bytes());
            m[8..].copy_from_slice(data);
            let c = checksum(m);
            m[2..4].copy_from_slice(&c.to_be_bytes());
        });
    }

    /// Moves data between the TCP sockets and the message queue and retires finished flows.
    fn service(&mut self) {
        let mut handles = std::mem::take(&mut self.handles);
        handles.clear();
        handles.extend(self.tcp.keys().copied());
        for &handle in &handles {
            let sock = self.sockets.get_mut::<tcp::Socket>(handle);
            let flow = self.tcp.get_mut(&handle).unwrap();
            let state = sock.state();

            if state == tcp::State::Listen {
                if flow.created.elapsed() > LISTENER_IDLE {
                    self.retire(handle);
                }
                continue;
            }
            if state == tcp::State::SynReceived {
                continue;
            }
            if matches!(state, tcp::State::Closed | tcp::State::TimeWait) {
                if state == tcp::State::TimeWait {
                    sock.abort();
                }
                if let Some(id) = flow.id {
                    self.out.event(Kind::Close, id);
                }
                self.retire(handle);
                continue;
            }

            let id = match flow.id {
                Some(id) => id,
                None => {
                    let Some(local) = sock.local_endpoint() else { continue };
                    let IpAddress::Ipv4(addr) = local.addr;
                    let id = self.next_id;
                    self.next_id += 1;
                    flow.id = Some(id);
                    self.tcp_by_id.insert(id, handle);
                    self.out.connect(id, addr, local.port);
                    id
                }
            };

            while sock.can_recv() && self.out.recv_data(id, sock) {}
            if !sock.may_recv() && !flow.sent_half_close {
                flow.sent_half_close = true;
                self.out.event(Kind::HalfClose, id);
            }
            while sock.can_send() && !flow.outbuf.is_empty() {
                let (head, _) = flow.outbuf.as_slices();
                match sock.send_slice(head) {
                    Ok(n) if n > 0 => drop(flow.outbuf.drain(..n)),
                    _ => break,
                }
            }
            if flow.remote_done && flow.outbuf.is_empty() && sock.may_send() {
                sock.close();
            }
        }
        self.handles = handles;
    }

    fn retire(&mut self, handle: SocketHandle) {
        if let Some(flow) = self.tcp.remove(&handle) {
            self.tuples.remove(&flow.tuple);
            if let Some(id) = flow.id {
                self.tcp_by_id.remove(&id);
            }
        }
        self.sockets.remove(handle);
    }

    fn expire(&mut self) {
        let now = StdInstant::now();
        self.udp.retain(|&flow, f| {
            if now - f.last <= UDP_IDLE {
                return true;
            }
            self.udp_by_key.remove(&(f.src, f.sport, f.dst, f.dport));
            self.out.event(Kind::Close, flow);
            false
        });
        self.icmp.retain(|_, p| now - p.at < ICMP_IDLE);
    }

    /// Runs the stack, which queues the packets it produces in the device.
    fn pump(&mut self) {
        let now = self.now();
        self.iface.poll(now, &mut self.dev, &mut self.sockets);
    }
}

#[cfg(test)]
mod tests {

    use super::*;

    fn core() -> Core {
        Core::new(&Config::default())
    }

    fn udp_packet(src: Ipv4Addr, dst: Ipv4Addr, sport: u16, dport: u16, data: &[u8]) -> Vec<u8> {
        let mut frames = Frames::default();
        push_ipv4(&mut frames, src, dst, 17, 8 + data.len(), |u| {
            u[0..2].copy_from_slice(&sport.to_be_bytes());
            u[2..4].copy_from_slice(&dport.to_be_bytes());
            u[4..6].copy_from_slice(&((8 + data.len()) as u16).to_be_bytes());
            u[8..].copy_from_slice(data);
        });
        frames.pop().unwrap().to_vec()
    }

    fn icmp_packet(src: Ipv4Addr, dst: Ipv4Addr, echo: &[u8]) -> Vec<u8> {
        let mut frames = Frames::default();
        push_ipv4(&mut frames, src, dst, 1, echo.len(), |m| m.copy_from_slice(echo));
        frames.pop().unwrap().to_vec()
    }

    #[test]
    fn frames_keep_packets_apart() {
        let mut frames = Frames::default();
        frames.push(3, |p| p.copy_from_slice(&[1, 2, 3]));
        frames.push(0, |_| {});
        frames.push(2, |p| p.copy_from_slice(&[4, 5]));

        assert_eq!(frames.pop(), Some(&[1, 2, 3][..]));
        assert_eq!(frames.pop(), Some(&[][..]));
        assert_eq!(frames.pop(), Some(&[4, 5][..]));
        assert_eq!(frames.pop(), None);

        frames.push(1, |p| p[0] = 9);
        assert_eq!(frames.pop(), Some(&[9][..]));
    }

    #[test]
    fn udp_round_trip() {
        let (me, peer) = (Ipv4Addr::new(10, 9, 0, 1), Ipv4Addr::new(1, 1, 1, 1));
        let mut c = core();
        c.handle_packet(&udp_packet(me, peer, 4000, 53, b"query"));
        c.poll();

        let Some(Message::Udp { flow, addr, port, data }) = c.next_message() else { panic!() };
        assert_eq!((addr, port, data), (peer, 53, &b"query"[..]));
        assert!(c.next_message().is_none());

        c.handle_message(Message::UdpReply { flow, data: b"answer" });
        let pkt = c.next_packet().expect("reply packet");
        let ip = parse_ipv4(pkt).unwrap();
        assert_eq!((ip.src, ip.dst, ip.proto), (peer, me, 17));
        assert_eq!(&ip.payload[..4], &[0, 53, 0x0f, 0xa0]);
        assert_eq!(&ip.payload[8..], b"answer");
    }

    #[test]
    fn icmp_echo_round_trip() {
        let (me, peer) = (Ipv4Addr::new(10, 9, 0, 1), Ipv4Addr::new(1, 1, 1, 1));
        let mut echo = [8, 0, 0, 0, 0x12, 0x34, 0, 7, 1, 2, 3];
        let c = checksum(&echo);
        echo[2..4].copy_from_slice(&c.to_be_bytes());
        let mut core = core();
        core.handle_packet(&icmp_packet(me, peer, &echo));

        let Some(Message::Icmp { flow, addr, data }) = core.next_message() else { panic!() };
        assert_eq!((addr, data), (peer, &[1, 2, 3][..]));

        core.handle_message(Message::IcmpReply { flow, data: &[1, 2, 3] });
        let pkt = core.next_packet().expect("reply packet");
        let ip = parse_ipv4(pkt).unwrap();
        assert_eq!((ip.src, ip.dst, ip.proto), (peer, me, 1));
        assert_eq!(&ip.payload[..2], &[0, 0]);
        assert_eq!(&ip.payload[4..8], &[0x12, 0x34, 0, 7]);
        assert_eq!(checksum(ip.payload), 0);
    }

    #[test]
    fn replies_for_unknown_flows_are_ignored() {
        let mut c = core();
        c.handle_message(Message::UdpReply { flow: 99, data: &[1] });
        c.handle_message(Message::Data { flow: 99, data: &[1] });
        c.handle_message(Message::Close { flow: 99 });
        c.poll();

        assert!(c.next_packet().is_none() && !c.has_messages());
    }
}
