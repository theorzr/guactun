# b64tun

Tunnels IP traffic over a plain-text channel (stdin/stdout, a terminal, a pipe, anything
that carries lines).

- `src/`: Rust library crate `b64tun`. Reads IP packets from a TUN device,
  terminates TCP in a userspace stack (smoltcp), and relays UDP and ICMP echo. It exposes
  everything as typed `Message`s, with a one-line ASCII encoding for text transports.
- `python/remote.py`: the other end, Python 3 asyncio, standard library only. Needs no root, no
  TUN device and no network setup: it turns messages into ordinary sockets.
- `../guacremote/`: the same other end, as a compiled binary (`cargo build -p guacremote`),
  reading and writing the messages through the OS clipboard directly (`arboard`), rather than
  stdin/stdout. `--debug` prints packet and byte counts every 5 s.
- `examples/stdio.rs`: a small program wiring the library to stdin/stdout.
- `test.sh`: end-to-end test in a throwaway user+net namespace, no root required.

## Library API

```rust
use b64tun::{open_tun, Config, LineBuffer, Tunnel};

let mut tunnel = Tunnel::new(open_tun("tun0")?, Config::default())?;  // inside a tokio runtime
let mut lines = LineBuffer::new();

lines.push(bytes);                       // bytes that arrived from the remote side
while let Some(msg) = lines.next_message() {
    tunnel.send(msg?);                   // a Message for the stack
}
tunnel.recv().await?.write_line(&mut out);  // a Message for the remote side, as a line
```

- Nothing is allocated per message or per packet. `Message<'a>` borrows its payload: from
  the buffer `LineBuffer` decoded it into, or from the queue of the core that produced it, so
  a message is used (or encoded with `write_line` into a reused `Vec<u8>`) before the next
  call. Packets and messages are queued in buffers that are reused once they have grown.
- `Tunnel` owns the TUN device and a `Core`, and has no task of its own: `send` is
  synchronous, and `recv` drives the stack until a message is ready, so the TUN device is only
  read while `recv` is awaited and a slow transport slows down reading from it. `recv` can be
  used in `select!`: cancelling it loses nothing.
- `Message` is an enum (`Connect`, `Data`, `HalfClose`, `Close`, `Error`, `Udp`, `UdpReply`,
  `Icmp`, `IcmpReply`). `msg.write_line(&mut out)` and `Message::parse(line, &mut scratch)`
  convert to and from the line format; `LineBuffer::push(bytes)` buffers received bytes and
  `next_message()` splits them on `\r` or `\n`, skips lines without an `@`, and parses the
  rest.
- `Core` is the same logic without I/O or runtime: `handle_packet`, `handle_message`, `poll`,
  `poll_delay`, `next_message`, `next_packet`. Use it directly to drive the tunnel from another
  event loop.
- `Config { stack_ip, mtu }` with builder-style setters.

The line format is documented in `src/message.rs`.

## Setup

```sh
# once, as root
ip tuntap add dev tun0 mode tun user $USER
ip addr add 10.9.0.1/30 dev tun0        # throwaway address, only used as a source address
ip link set tun0 mtu 1000 up            # matches Config::mtu; small MTU keeps every line short

# route what should be tunneled (everything except more specific routes such as the LAN)
ip route add 0.0.0.0/1 dev tun0
ip route add 128.0.0.0/1 dev tun0
```

`Config::stack_ip` (default `10.9.0.2`) must be in the same /30 as the TUN address, and not
equal to it. For one user's traffic instead of everything:
`ip rule add uidrange 1001-1001 lookup 100 && ip route add default dev tun0 table 100`.

## Trying it

```sh
cargo build --release -p b64tun --example stdio
../target/release/examples/stdio      # local machine (arguments: TUN name, stack address)
python3 python/remote.py              # other machine
```

The two only need their stdin/stdout joined by something that moves text. When stdin is a
terminal both ends turn off echo and line buffering, so messages can be pasted by hand: each
side prints its messages on stdout, copy them to the other side. Hand relaying is slow, so
TCP handshakes may time out: `ping` and a single DNS query are realistic, anything
long-lived should go through a script or pipe.

## Behaviour

- TCP: terminated locally, so the application sees an immediate handshake. The remote end
  connects to the real destination (5 s timeout) and reports failures with an `Error`
  message. Each connection runs in its own task, so a slow destination delays nothing else.
- UDP: one remote socket per local flow, dropped after 60 s idle.
- ICMP echo: sent from the remote side with an unprivileged ping socket, which needs
  `net.ipv4.ping_group_range` to include the remote user.
- DNS: the resolver address is just another UDP destination, so queries resolve on the
  remote side as long as the resolver address is routed through `tun0`.
- IPv4 only; fragments are not reassembled. No encryption or authentication.
