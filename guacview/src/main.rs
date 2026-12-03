//! A window showing a Guacamole connection, the mouse and the keyboard going to it.
//!
//! ```text
//! guacview <url> <username | _ | -> [<connection id>] [options]
//! ```
//!
//! Without a connection id, a window lists the connections the user can open, and `--list`
//! prints them instead. The username selects how to log in, see the `login` module.

use std::process::ExitCode;
use std::cell::RefCell;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::error::Error;
use std::path::{Path, PathBuf};

use clap::Parser;
use libadwaita::Application;
use tokio::runtime::Runtime;
use tokio::sync::mpsc;
use guactun::client::{Connection, Group, Session};

use crate::remote::Remote;
use crate::picture::Picture;


mod keys;
mod login;
mod picker;
mod picture;
mod remote;
mod tunnel;
mod window;

/// The command line.
#[derive(Debug, Parser)]
#[command(version, about)]
struct Options {
    /// The address of the Guacamole server, for instance `http://host:8080/guacamole`
    url: String,
    /// The user to log in as: a name asks for a password, `_` for an authentication token,
    /// and `-` is a single sign-on
    username: String,
    /// The connection to open, which is chosen in a window without it
    id: Option<String>,
    /// The size of the remote display
    #[arg(long, value_name = "WIDTHxHEIGHT", default_value = "1280x800", value_parser = parse_size)]
    size: (u32, u32),
    /// Print the connections instead of opening a window
    #[arg(long, conflicts_with_all = ["id", "screenshot"])]
    list: bool,
    /// Print the parameters of the connection instead of opening a window, the secrets hidden
    #[arg(long, requires = "id", conflicts_with_all = ["list", "args", "screenshot"])]
    params: bool,
    /// Print the names of the parameters the protocol of the connection accepts, which any
    /// user may read, instead of opening a window
    #[arg(long, requires = "id", conflicts_with_all = ["list", "params", "screenshot"])]
    args: bool,
    /// Save what the server sends as streams, such as the clipboard, files and named pipes, to
    /// files of a directory, and tell on the terminal when one opens
    #[arg(long, value_name = "DIR")]
    streams: Option<PathBuf>,
    /// Open no window: save the picture to a PNG file after a few seconds
    #[arg(long, value_name = "FILE", requires = "id")]
    screenshot: Option<PathBuf>,
    /// Tell on the terminal which instructions of the server are not drawn
    #[arg(long)]
    debug: bool,
    /// The TUN device tunnel mode opens, which must already exist
    #[arg(long, value_name = "NAME", default_value = "tun0")]
    tun: String,
    /// How long a screenshot waits, in seconds
    #[arg(long, value_name = "SECONDS", default_value_t = 8)]
    wait: u64,
}

/// Understand a size written `WIDTHxHEIGHT`.
fn parse_size(text: &str) -> Result<(u32, u32), String> {

    let invalid = || "The size is WIDTHxHEIGHT".to_owned();
    let (width, height) = text.split_once('x').ok_or_else(invalid)?;
    let width: u32 = width.parse().map_err(|_| invalid())?;
    let height: u32 = height.parse().map_err(|_| invalid())?;

    if width == 0 || height == 0 {
        return Err("The size cannot be 0".to_owned());
    }

    Ok((width, height))

}

/// Whether a parameter of a connection holds a secret, which is not printed.
fn is_secret(name: &str) -> bool {
    name.contains("password") || name.contains("passphrase") || name.contains("private-key")
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("Error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn Error>> {

    let options = Options::parse();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let login = login::login(&options.url, &options.username);
    let (session, trees) = runtime.block_on(login)?;
    let mut entries = Vec::new();

    for tree in &trees {
        collect(&tree.root, &mut Vec::new(), &mut entries);
    }

    entries.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.connection.identifier.cmp(&b.connection.identifier)));

    if options.list {
        for entry in &entries {
            let connection = &entry.connection;
            println!(
                "{:>6}  {:<6} {:<12} {}",
                connection.identifier, connection.protocol, connection.data_source, entry.path,
            );
        }
        return Ok(());
    }

    if options.args {
        let position = options.id.as_ref().and_then(|id| {
            entries.iter().position(|entry| &entry.connection.identifier == id)
        });
        let connection = &entries[position.ok_or("No such connection")?].connection;
        let request = session.list_protocol_parameters(&connection.data_source, &connection.protocol);

        for name in runtime.block_on(request)? {
            println!("{name}");
        }

        return Ok(());
    }

    if options.params {
        let position = options.id.as_ref().and_then(|id| {
            entries.iter().position(|entry| &entry.connection.identifier == id)
        });
        let connection = &entries[position.ok_or("No such connection")?].connection;
        let request = session.get_connection_parameters(&connection.data_source, &connection.identifier);
        let parameters = runtime.block_on(request)?;

        for (name, value) in &parameters {
            let value = if is_secret(name) { "<hidden>" } else { value };
            println!("{name}={value}");
        }

        return Ok(());
    }

    let size = options.size;
    let debug = options.debug;
    let streams = options.streams;
    let tun_name = options.tun;

    // A connection asked for is found before any window opens, to fail on the terminal.
    let mut selected = None;

    if let Some(id) = &options.id {
        let position = entries.iter().position(|entry| &entry.connection.identifier == id);
        selected = Some(position.ok_or_else(|| format!("No connection {id:?}"))?);
    }

    if let Some(path) = options.screenshot {
        let connection = &entries[selected.unwrap_or_default()].connection;
        let wait = Duration::from_secs(options.wait);
        return screenshot(&runtime, &session, connection, size, &path, wait, debug, streams.as_deref());
    }

    window::run(move |application| {

        if let Some(index) = selected {
            let connection = entries[index].connection.clone();
            open_connection(application, runtime, session, connection, size, debug, streams, tun_name);
            return;
        }

        // The connection is opened once, by the window that lists them.
        let application_again = application.clone();
        let opening = RefCell::new(Some((runtime, session)));

        picker::open(application, &trees, size, move |connection, size| {
            let Some((runtime, session)) = opening.borrow_mut().take() else { return };
            let tun_name = tun_name.clone();
            open_connection(&application_again, runtime, session, connection.clone(), size, debug, streams.clone(), tun_name);
        });

    })

}

/// A connection with the groups it is in, which is how it is listed.
struct Entry {
    /// The names of the groups and of the connection, separated by ` / `.
    path: String,
    connection: Connection,
}

/// Add the connections of a group, and of the groups inside it, to a list.
fn collect(group: &Group, names: &mut Vec<String>, entries: &mut Vec<Entry>) {

    for connection in &group.connections {
        let path = names.iter().map(String::as_str).chain([connection.name.as_str()]).collect::<Vec<_>>().join(" / ");
        entries.push(Entry { path, connection: connection.clone() });
    }

    for group in &group.groups {
        names.push(group.name.clone());
        collect(group, names, entries);
        names.pop();
    }

}

/// Save the picture of a connection to a file, once the wait is over or the connection ends.
fn screenshot(
    runtime: &Runtime,
    session: &Session,
    connection: &Connection,
    size: (u32, u32),
    path: &Path,
    wait: Duration,
    debug: bool,
    streams: Option<&Path>,
) -> Result<(), Box<dyn Error>> {

    let picture = Arc::new(Mutex::new(Picture::default()));
    let (_input_sender, input_receiver) = mpsc::unbounded_channel();
    let remote = Remote { session, connection, width: size.0, height: size.1, debug, streams };

    // No window: the connection runs until the wait is over, or it ends.
    let connected = remote::run(remote, Arc::clone(&picture), input_receiver, || {});
    let outcome = runtime.block_on(async {
        tokio::select! {
            result = connected => result.map_err(Box::<dyn Error>::from),
            () = tokio::time::sleep(wait) => Ok(()),
        }
    });

    let picture = picture.lock().unwrap();
    if picture.width == 0 {
        outcome?;
        return Err("The server did not send any picture".into());
    }

    picture.save_png(path)?;
    println!("Saved {}x{} to {}", picture.width, picture.height, path.display());
    outcome

}

/// Open the window of a connection, which is driven by a thread of its own, the window
/// needing this one. The window closes with the connection, whatever way it ended.
fn open_connection(
    application: &Application,
    runtime: Runtime,
    session: Session,
    connection: Connection,
    size: (u32, u32),
    debug: bool,
    streams: Option<PathBuf>,
    tun_name: String,
) {

    let picture = Arc::new(Mutex::new(Picture::default()));
    let (input_sender, input_receiver) = mpsc::unbounded_channel();
    let remote_picture = Arc::clone(&picture);

    window::open(application, picture, input_sender, size, debug, tun_name, move |waker| {
        std::thread::spawn(move || {

            let remote = Remote {
                session: &session,
                connection: &connection,
                width: size.0,
                height: size.1,
                debug,
                streams: streams.as_deref(),
            };
            let wake = || waker.redraw();
            let picture = Arc::clone(&remote_picture);
            let result = runtime.block_on(remote::run(remote, picture, input_receiver, wake));

            // What the user did not see is told on the terminal.
            if let Err(err) = result {
                eprintln!("Error: {err}");
            }

            if let Some(reason) = &remote_picture.lock().unwrap().ended {
                eprintln!("Disconnected: {reason}");
            }

            waker.close();

        });
    });

}
