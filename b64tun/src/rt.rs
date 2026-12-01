//! Async handle driving a [`Core`] on a tokio runtime.

use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::time::Duration;

use tokio::io::unix::AsyncFd;

use crate::message::Message;
use crate::sans_io::Core;
use crate::tun::{read_fd, set_nonblocking, write_fd};
use crate::Config;

/// Longest [`Tunnel::recv`] sleeps without polling the stack, even if nothing is scheduled.
const MAX_IDLE: Duration = Duration::from_secs(1);
/// Packets read from the TUN device before the stack and the queues get a turn.
const READ_BATCH: usize = 64;
/// Largest packet read from the TUN device.
const MAX_PACKET: usize = 65536;

/// A TUN device on one side and a stream of [`Message`]s on the other.
///
/// Messages that arrived from the remote side go in through [`send`](Self::send); messages for
/// the remote side come out of [`recv`](Self::recv), which also drives the stack, so it has to
/// be awaited for anything to happen. The TUN device is only read while `recv` runs, so a slow
/// transport slows down reading from it instead of growing memory.
pub struct Tunnel {
    tun: AsyncFd<OwnedFd>,
    core: Core,
    /// Where packets are read from the TUN device.
    packet: Vec<u8>,
}

impl Tunnel {
    /// Starts the tunnel on `tun`, which is switched to non-blocking mode.
    ///
    /// Must be called from within a tokio runtime.
    pub fn new(tun: OwnedFd, config: Config) -> io::Result<Self> {
        set_nonblocking(tun.as_raw_fd())?;
        // SAFETY: the `OwnedFd` stays open and unchanged for as long as the `AsyncFd` owns it.
        let tun = unsafe { AsyncFd::register(tun) }.map_err(|e| e.into_parts().1)?;
        Ok(Tunnel { tun, core: Core::new(&config), packet: vec![0; MAX_PACKET] })
    }

    /// Hands a message received from the remote side to the tunnel.
    pub fn send(&mut self, msg: Message<'_>) {
        self.core.handle_message(msg);
    }

    /// Waits for the next message to deliver to the remote side. The message borrows from the
    /// tunnel, so it must be encoded or dropped before the tunnel is used again.
    ///
    /// Cancelling the future loses nothing: the next call carries on from the same state.
    pub async fn recv(&mut self) -> io::Result<Message<'_>> {
        loop {
            self.core.poll();
            self.write_packets()?;
            if self.core.has_messages() {
                break;
            }

            let delay = self.core.poll_delay().map_or(MAX_IDLE, |d| d.min(MAX_IDLE));
            tokio::select! {
                guard = self.tun.readable() => {
                    let mut guard = guard?;
                    for _ in 0..READ_BATCH {
                        match guard.try_io(|fd| read_fd(fd.as_raw_fd(), &mut self.packet)) {
                            Ok(Ok(n)) if n > 0 => self.core.handle_packet(&self.packet[..n]),
                            Ok(Ok(_)) => break,
                            Ok(Err(e)) if e.kind() == io::ErrorKind::Interrupted => {}
                            Ok(Err(e)) => return Err(e),
                            Err(_would_block) => break,
                        }
                    }
                }
                _ = tokio::time::sleep(delay) => {}
            }
        }

        Ok(self.core.next_message().expect("has_messages was true"))
    }

    /// Writes the packets the stack produced to the TUN device. A packet that finds the
    /// device's queue full is dropped, as a router would: TCP sends it again and the
    /// other protocols already tolerate loss.
    fn write_packets(&mut self) -> io::Result<()> {
        let fd = self.tun.as_raw_fd();

        while let Some(packet) = self.core.next_packet() {
            match write_fd(fd, packet) {
                Err(e) if e.kind() != io::ErrorKind::WouldBlock => return Err(e),
                _ => {}
            }
        }

        Ok(())
    }
}
