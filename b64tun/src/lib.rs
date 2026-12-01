//! Tunnels IP traffic over a text channel.
//!
//! The local end reads IP packets from a TUN device. TCP connections are terminated in a
//! userspace stack, so only their byte streams are relayed; UDP datagrams and ICMP echo
//! requests are relayed one by one. Everything crosses to the remote end as [`Message`]s,
//! which have a one-line ASCII encoding (base64 for binary data) for transports that only
//! carry text. The remote end needs no TUN device: it turns the messages into ordinary
//! sockets (see `remote.py` in the repository).
//!
//! Three layers, from lowest to highest:
//!
//! * [`Core`](sans_io::Core): the state machine, with no I/O and no runtime.
//! * [`open_tun`](tun::open_tun): opens the TUN device.
//! * [`Tunnel`](rt::Tunnel): runs a `Core` on a tokio runtime and exposes it as `send` and
//!   `recv` of [`Message`]s.
//!
//! ```no_run
//! # async fn demo() -> std::io::Result<()> {
//! use b64tun::{open_tun, Config, LineBuffer, Tunnel};
//!
//! let mut tunnel = Tunnel::new(open_tun("tun0")?, Config::default())?;
//! let mut lines = LineBuffer::new();
//! # let received_bytes: &[u8] = b"";
//!
//! // Bytes arrived from the remote side: feed the messages they contain to the tunnel.
//! lines.push(received_bytes);
//! while let Some(msg) = lines.next_message() {
//!     if let Ok(msg) = msg {
//!         tunnel.send(msg);
//!     }
//! }
//! // The tunnel has something for the remote side: encode it and transmit it.
//! let mut out = Vec::new();
//! loop {
//!     tunnel.recv().await?.write_line(&mut out);
//!     // transmit `out`, then reuse it
//!     out.clear();
//! }
//! # }
//! ```

use std::net::Ipv4Addr;

pub mod message;
pub mod rt;
pub mod sans_io;
pub mod tun;

pub use message::{FlowId, LineBuffer, Message, ParseError};
pub use rt::Tunnel;
pub use sans_io::Core;
pub use tun::open_tun;

/// Settings for a tunnel.
#[derive(Debug, Clone)]
pub struct Config {
    /// Address the userspace stack answers from. It must differ from the address given to
    /// the TUN device and sit in the same /30, for example `10.9.0.2` for `10.9.0.1/30`.
    pub stack_ip: Ipv4Addr,
    /// IP MTU of the TUN device. Smaller packets give shorter encoded lines.
    pub mtu: usize,
}

impl Default for Config {
    fn default() -> Self {
        Config { stack_ip: Ipv4Addr::new(10, 9, 0, 2), mtu: 1000 }
    }
}

impl Config {
    pub fn stack_ip(mut self, ip: Ipv4Addr) -> Self {
        self.stack_ip = ip;
        self
    }

    pub fn mtu(mut self, mtu: usize) -> Self {
        self.mtu = mtu;
        self
    }
}
