//! A b64tun tunnel whose transport is the clipboard synchronized with the remote desktop.
//!
//! Tunnel mode locks the mouse and the keyboard out of the window, which stays live: the
//! clipboard, instead of following the user's, carries the lines of the tunnel. What the
//! remote desktop puts on its clipboard is fed to the tunnel, and what the tunnel has for the
//! remote side is sent as the clipboard the server syncs to it, so the two ends meet through
//! whatever reads and writes the clipboard there, such as `python/remote.py` of `b64tun`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use b64tun::{open_tun, Config, LineBuffer, Tunnel};
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio::sync::oneshot;

use crate::remote::Outgoing;


/// How often the packets moved are told of, for `--debug` to tell.
const REPORT_EVERY: Duration = Duration::from_secs(5);


/// Shared between the window, which locks its mouse and keyboard out while this is active, and
/// the task driving the tunnel.
pub struct Bridge {
    active: AtomicBool,
    /// Where the text the remote desktop put on its clipboard is sent, once a tunnel is
    /// running.
    incoming: Mutex<Option<UnboundedSender<String>>>,
    /// Told to end the tunnel that is running, if any.
    stop: Mutex<Option<oneshot::Sender<()>>>,
}

impl Bridge {

    pub fn new() -> Self {
        Bridge { active: AtomicBool::new(false), incoming: Mutex::new(None), stop: Mutex::new(None) }
    }

    /// Whether tunnel mode is on, which is why the window locks its mouse and keyboard out.
    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::SeqCst)
    }

    /// Give the text the remote desktop put on its clipboard to the tunnel, if one is running;
    /// otherwise it is for the user, as usual.
    pub fn deliver(&self, text: String) -> Option<String> {
        let incoming = self.incoming.lock().unwrap();
        match &*incoming {
            Some(sender) => {
                let _ = sender.send(text);
                None
            }
            None => Some(text),
        }
    }

    /// End the tunnel that is running, if any, and unlock the window right away: the tunnel's
    /// own thread may still be closing the TUN device for a moment longer.
    pub fn stop(&self) {

        self.active.store(false, Ordering::SeqCst);
        *self.incoming.lock().unwrap() = None;

        if let Some(stop) = self.stop.lock().unwrap().take() {
            let _ = stop.send(());
        }

    }

    /// Switch to tunnel mode: lock the window's mouse and keyboard, open the TUN device named
    /// `tun_name`, and run the tunnel on a runtime of its own, its outgoing lines sent to the
    /// server as clipboard text through `output`, until [`Bridge::stop`] is called. `debug`
    /// tells, every few seconds, how many packets moved each way.
    pub fn start(&self, tun_name: String, output: UnboundedSender<Outgoing>, debug: bool) {

        self.active.store(true, Ordering::SeqCst);

        let (incoming_tx, incoming_rx) = mpsc::unbounded_channel();
        let (stop_tx, stop_rx) = oneshot::channel();
        *self.incoming.lock().unwrap() = Some(incoming_tx);
        *self.stop.lock().unwrap() = Some(stop_tx);

        std::thread::spawn(move || {

            let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(runtime) => runtime,
                Err(err) => {
                    eprintln!("Tunnel mode: {err}");
                    return;
                }
            };

            runtime.block_on(run(tun_name, output, incoming_rx, stop_rx, debug));

        });

    }

}

/// What a running tunnel moves, for `--debug` to tell.
struct Stats {
    started: Instant,
    last_report: Instant,
    to_server: u64,
    to_server_bytes: u64,
    from_server: u64,
    from_server_bytes: u64,
}

impl Stats {

    fn new() -> Self {
        let now = Instant::now();
        Stats {
            started: now,
            last_report: now,
            to_server: 0,
            to_server_bytes: 0,
            from_server: 0,
            from_server_bytes: 0,
        }
    }

    /// Tell, once `REPORT_EVERY` has passed since the last report, how many packets moved.
    fn report_if_due(&mut self) {

        let now = Instant::now();
        if now.duration_since(self.last_report) < REPORT_EVERY {
            return;
        }

        println!(
            "Tunnel mode: {} packets ({} bytes) to the server, {} packets ({} bytes) from it, \
             after {:.0}s",
            self.to_server,
            self.to_server_bytes,
            self.from_server,
            self.from_server_bytes,
            self.started.elapsed().as_secs_f64(),
        );
        self.last_report = now;

    }

}

/// Drive the tunnel until it is told to stop, or the clipboard channel to the server, or the
/// tunnel itself, fails.
async fn run(
    tun_name: String,
    output: UnboundedSender<Outgoing>,
    mut incoming: mpsc::UnboundedReceiver<String>,
    mut stop: oneshot::Receiver<()>,
    debug: bool,
) {

    let tun = match open_tun(&tun_name) {
        Ok(tun) => tun,
        Err(err) => {
            eprintln!(
                "Tunnel mode: cannot open {tun_name} (create it with \
                 `ip tuntap add dev {tun_name} mode tun user $USER`): {err}",
            );
            return;
        }
    };

    let mut tunnel = match Tunnel::new(tun, Config::default()) {
        Ok(tunnel) => tunnel,
        Err(err) => {
            eprintln!("Tunnel mode: {err}");
            return;
        }
    };

    let mut lines = LineBuffer::new();
    let mut line = Vec::new();
    let mut stats = debug.then(Stats::new);

    loop {
        tokio::select! {

            received = tunnel.recv() => {

                let Ok(message) = received else { break };
                message.write_line(&mut line);
                let text = String::from_utf8_lossy(&line).into_owned();

                if let Some(stats) = &mut stats {
                    stats.to_server += 1;
                    stats.to_server_bytes += line.len() as u64;
                    stats.report_if_due();
                }

                line.clear();

                if output.send(Outgoing::Clipboard(text)).is_err() {
                    break;
                }

            }

            text = incoming.recv() => {

                let Some(text) = text else { break };
                lines.push(text.as_bytes());

                while let Some(message) = lines.next_message() {
                    if let Ok(message) = message {

                        if let Some(stats) = &mut stats {
                            message.write_line(&mut line);
                            stats.from_server += 1;
                            stats.from_server_bytes += line.len() as u64;
                            line.clear();
                            stats.report_if_due();
                        }

                        tunnel.send(message);

                    }
                }

            }

            _ = &mut stop => break,

        }
    }

    if let Some(stats) = &mut stats {
        println!(
            "Tunnel mode: ended after {:.0}s, {} packets to the server, {} from it",
            stats.started.elapsed().as_secs_f64(),
            stats.to_server,
            stats.from_server,
        );
    }

}
