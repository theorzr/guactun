//! Runs a tunnel with messages as lines on stdin and stdout.
//!
//! Usage: `stdio [tun-name] [stack-ip]` (defaults `tun0` and `10.9.0.2`). When stdin is a
//! terminal, echo and line buffering are switched off so that messages can be pasted.

use std::io;
use std::net::Ipv4Addr;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use b64tun::{Config, LineBuffer, Tunnel, open_tun};

/// Turns off echo and line buffering on stdin when it is a terminal, restoring it on drop.
struct RawStdin(Option<libc::termios>);

impl RawStdin {
    fn enable() -> Self {
        unsafe {
            if libc::isatty(0) == 0 {
                return RawStdin(None);
            }
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut t) < 0 {
                return RawStdin(None);
            }
            let saved = t;
            t.c_lflag &= !(libc::ECHO | libc::ECHONL | libc::ICANON);
            t.c_cc[libc::VMIN] = 1;
            t.c_cc[libc::VTIME] = 0;
            libc::tcsetattr(0, libc::TCSANOW, &t);
            RawStdin(Some(saved))
        }
    }
}

impl Drop for RawStdin {
    fn drop(&mut self) {
        if let Some(t) = &self.0 {
            unsafe { libc::tcsetattr(0, libc::TCSANOW, t) };
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    let mut args = std::env::args().skip(1);
    let tun_name = args.next().unwrap_or_else(|| "tun0".into());
    let stack_ip: Ipv4Addr = match args.next() {
        Some(ip) => ip.parse().map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "usage: stdio [tun-name] [stack-ip]")
        })?,
        None => Config::default().stack_ip,
    };

    let tun = open_tun(&tun_name).map_err(|e| {
        io::Error::new(
            e.kind(),
            format!("cannot open {tun_name} (create it with `ip tuntap add dev {tun_name} mode tun user $USER`): {e}"),
        )
    })?;
    let mut tunnel = Tunnel::new(tun, Config::default().stack_ip(stack_ip))?;
    let _raw = RawStdin::enable();

    // tokio reads stdin on a blocking thread, which leaves the terminal's file flags untouched.
    let mut stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut input = [0u8; 8192];
    let mut output = Vec::new();
    let mut lines = LineBuffer::new();

    loop {
        tokio::select! {
            msg = tunnel.recv() => {
                msg?.write_line(&mut output);
                stdout.write_all(&output).await?;
                stdout.flush().await?;
                output.clear();
            }
            n = stdin.read(&mut input) => {
                let n = n?;
                if n == 0 {
                    break;
                }
                lines.push(&input[..n]);
                while let Some(msg) = lines.next_message() {
                    if let Ok(msg) = msg {
                        tunnel.send(msg);
                    }
                }
            }
            _ = tokio::signal::ctrl_c() => break,
        }
    }

    Ok(())
}
