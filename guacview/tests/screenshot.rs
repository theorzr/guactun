//! The whole viewer, run as a program against a minimal server that streams a small desktop:
//! the login, the tunnel, the display, and the picture it writes.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream as StdTcpStream;
use std::sync::{Arc, Mutex};
use std::process::Command;
use std::thread;

use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use base64::engine::general_purpose::STANDARD;
use tokio_tungstenite::tungstenite::Message;
use image::{ImageFormat, Rgba, RgbaImage};
use tokio::net::{TcpListener, TcpStream};
use futures_util::{SinkExt, StreamExt};
use base64::Engine as _;


/// What the client sent to the tunnel.
#[derive(Default)]
struct Received {
    messages: Mutex<Vec<String>>,
}

/// Wrap texts as the elements of an instruction.
fn instruction(elements: &[&str]) -> String {
    let parts: Vec<String> = elements
        .iter()
        .map(|element| format!("{}.{element}", element.chars().count()))
        .collect();

    format!("{};", parts.join(","))
}

/// The messages of the server: a display of 160x90 with a red square, a PNG of two colors
/// drawn from a stream, and the sync ending the frame.
fn desktop() -> Vec<String> {

    let mut image = RgbaImage::new(4, 2);
    for x in 0..4 {
        image.put_pixel(x, 0, Rgba([0, 255, 0, 255]));
        image.put_pixel(x, 1, Rgba([0, 0, 255, 255]));
    }

    let mut png = std::io::Cursor::new(Vec::new());
    image.write_to(&mut png, ImageFormat::Png).unwrap();
    let png = STANDARD.encode(png.into_inner());

    vec![
        instruction(&["", "uuid-1"]),
        instruction(&["name", "test desktop"]),
        instruction(&["size", "0", "160", "90"]),
        instruction(&["rect", "0", "20", "10", "30", "30"]),
        instruction(&["cfill", "14", "0", "255", "0", "0", "255"]),
        instruction(&["img", "5", "14", "0", "image/png", "100", "60"]),
        instruction(&["blob", "5", &png]),
        instruction(&["end", "5"]),
        instruction(&["clipboard", "3", "text/plain"]),
        instruction(&["blob", "3", &STANDARD.encode("hello")]),
        instruction(&["end", "3"]),
        instruction(&["pipe", "4", "text/plain", "build log"]),
        instruction(&["blob", "4", &STANDARD.encode("one\n")]),
        instruction(&["blob", "4", &STANDARD.encode("two\n")]),
        instruction(&["end", "4"]),
        instruction(&["sync", "1000", "1"]),
    ]

}

async fn serve(received: Arc<Received>) -> u16 {

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    tokio::spawn(async move {
        loop {

            let (stream, _) = listener.accept().await.unwrap();
            let received = Arc::clone(&received);

            let mut start = [0u8; 48];
            let len = stream.peek(&mut start).await.unwrap();

            if start[..len].starts_with(b"GET /guacamole/websocket-tunnel") {
                tokio::spawn(tunnel(stream, received));
            } else {
                let stream = stream.into_std().unwrap();
                stream.set_nonblocking(false).unwrap();
                thread::spawn(move || rest(stream));
            }

        }
    });

    port

}

async fn tunnel(stream: TcpStream, received: Arc<Received>) {

    /// Accept the `guacamole` subprotocol the client asks for.
    fn accept(_: &Request, mut response: Response) -> Result<Response, ErrorResponse> {
        response.headers_mut().insert("Sec-WebSocket-Protocol", "guacamole".parse().unwrap());
        Ok(response)
    }

    let socket = tokio_tungstenite::accept_hdr_async(stream, accept).await.unwrap();
    let (mut sink, mut stream) = socket.split();

    for message in desktop() {
        sink.send(Message::text(message)).await.unwrap();
    }

    while let Some(Ok(message)) = stream.next().await {
        if let Message::Text(text) = message {
            received.messages.lock().unwrap().push(text.to_string());
        }
    }

}

/// The REST API: only what the viewer needs to find the connection.
fn rest(stream: StdTcpStream) {

    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut writer = stream;

    loop {

        let mut request_line = String::new();
        if reader.read_line(&mut request_line).unwrap() == 0 {
            return;
        }

        let mut length = 0;
        loop {
            let mut header = String::new();
            reader.read_line(&mut header).unwrap();
            let header = header.trim_end();
            if header.is_empty() {
                break;
            }
            if let Some((name, value)) = header.split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse().unwrap();
                }
            }
        }

        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();

        let target = request_line.split_whitespace().nth(1).unwrap();
        let (status, answer) = match target {
            "/guacamole/api/session/data/mysql/connectionGroups/ROOT/tree?token=tok" => (
                "200 OK",
                r#"{"identifier":"ROOT","name":"ROOT","type":"ORGANIZATIONAL","childConnections":[{"identifier":"7","name":"desk","protocol":"rdp"}],"childConnectionGroups":[{"identifier":"9","name":"Spare","type":"ORGANIZATIONAL"},{"identifier":"2","name":"Lab","type":"ORGANIZATIONAL","childConnections":[{"identifier":"8","name":"bench","protocol":"ssh"}]}]}"#,
            ),
            _ => ("403 Forbidden", r#"{"message":"Permission Denied.","type":"INVALID_CREDENTIALS"}"#),
        };

        let head = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n", answer.len());
        writer.write_all(head.as_bytes()).unwrap();
        writer.write_all(answer.as_bytes()).unwrap();

    }

}

/// Run the viewer against the server, with a token to log in.
fn viewer(port: u16, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_guacview"))
        .arg(format!("http://127.0.0.1:{port}/guacamole"))
        .arg("_")
        .args(args)
        .env("GUACTUN_TOKEN", "tok")
        .env("GUACTUN_DATA_SOURCES", "mysql")
        .env("GUACTUN_NO_CACHE", "1")
        .output()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn lists_the_connections() {

    let port = serve(Arc::default()).await;
    let output = tokio::task::spawn_blocking(move || viewer(port, &["--list"])).await.unwrap();

    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let listing = String::from_utf8_lossy(&output.stdout);
    assert!(listing.contains("7  rdp"), "{listing}");
    assert!(listing.contains("mysql"), "{listing}");
    assert!(listing.contains("desk"), "{listing}");
    assert!(listing.contains("Lab / bench"), "{listing}");

}

#[tokio::test(flavor = "multi_thread")]
async fn saves_the_picture_of_the_desktop() {

    let received = Arc::<Received>::default();
    let port = serve(Arc::clone(&received)).await;

    let path = std::env::temp_dir().join(format!("guacview-test-{}.png", std::process::id()));
    let arg = path.to_str().unwrap().to_owned();
    let output = tokio::task::spawn_blocking(move || viewer(port, &["7", "--screenshot", &arg, "--wait", "2"])).await.unwrap();

    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(String::from_utf8_lossy(&output.stdout).contains("Saved 160x90"));

    let picture = image::open(&path).unwrap().to_rgb8();
    std::fs::remove_file(&path).unwrap();

    assert_eq!(picture.dimensions(), (160, 90));

    // The red square the server filled, the two rows of the image it sent, and what it left
    // alone.
    assert_eq!(picture.get_pixel(20, 10).0, [255, 0, 0]);
    assert_eq!(picture.get_pixel(49, 39).0, [255, 0, 0]);
    assert_eq!(picture.get_pixel(50, 40).0, [0, 0, 0]);
    assert_eq!(picture.get_pixel(100, 60).0, [0, 255, 0]);
    assert_eq!(picture.get_pixel(103, 61).0, [0, 0, 255]);
    assert_eq!(picture.get_pixel(104, 60).0, [0, 0, 0]);

    // The client answered the server: the sync, and the data of the image.
    let received = received.messages.lock().unwrap();
    assert!(received.contains(&"4.sync,4.1000;".to_owned()), "{received:?}");
    assert!(received.contains(&"3.ack,1.5,2.OK,1.0;".to_owned()), "{received:?}");

}

#[tokio::test(flavor = "multi_thread")]
async fn saves_the_streams() {

    let received = Arc::<Received>::default();
    let port = serve(Arc::clone(&received)).await;

    let dir = std::env::temp_dir().join(format!("guacview-streams-{}", std::process::id()));
    let picture = dir.join("picture.png");
    let (dir_arg, picture_arg) = (dir.to_str().unwrap().to_owned(), picture.to_str().unwrap().to_owned());

    let output = tokio::task::spawn_blocking(move || {
        viewer(port, &["7", "--screenshot", &picture_arg, "--wait", "2", "--streams", &dir_arg])
    }).await.unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("Stream 3: Clipboard"), "{stderr}");
    assert!(stderr.contains("Stream 4: Pipe \"build log\""), "{stderr}");

    assert_eq!(std::fs::read(dir.join("3-clipboard-unnamed")).unwrap(), b"hello");
    assert_eq!(std::fs::read(dir.join("4-pipe-build_log")).unwrap(), b"one\ntwo\n");

    // The server waits for an acknowledgement of each chunk.
    let received = received.messages.lock().unwrap();
    assert!(received.contains(&"3.ack,1.3,2.OK,1.0;".to_owned()), "{received:?}");
    assert!(received.contains(&"3.ack,1.4,2.OK,1.0;".to_owned()), "{received:?}");

    std::fs::remove_dir_all(&dir).unwrap();

}

/// Open the real window for a few seconds. This needs a display, so it is run by hand:
/// `cargo test -p guacview -- --ignored`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "opens a window"]
async fn opens_a_window() {
    open_window("7").await;
}

async fn open_window(id: &'static str) {

    let port = serve(Arc::default()).await;

    let output = tokio::task::spawn_blocking(move || {

        let mut child = Command::new(env!("CARGO_BIN_EXE_guacview"))
            .arg(format!("http://127.0.0.1:{port}/guacamole"))
            .args(["_", id, "--size", "480x300"])
            .env("GUACTUN_TOKEN", "tok")
            .env("GUACTUN_DATA_SOURCES", "mysql")
            .env("GUACTUN_NO_CACHE", "1")
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();

        thread::sleep(std::time::Duration::from_secs(4));
        let exited = child.try_wait().unwrap();
        child.kill().ok();
        (exited, child.wait_with_output().unwrap())

    }).await.unwrap();

    let (exited, output) = output;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(exited.is_none(), "The viewer exited early: {stderr}");
    assert!(!stderr.contains("panicked") && !stderr.contains("could not be"), "{stderr}");

}

/// Open the picker for a few seconds, with no connection asked for. This needs a display, so
/// it is run by hand: `cargo test -p guacview -- --ignored`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "opens a window"]
async fn opens_the_picker() {

    let port = serve(Arc::default()).await;

    let output = tokio::task::spawn_blocking(move || {

        let mut child = Command::new(env!("CARGO_BIN_EXE_guacview"))
            .arg(format!("http://127.0.0.1:{port}/guacamole"))
            .arg("_")
            .env("GUACTUN_TOKEN", "tok")
            .env("GUACTUN_DATA_SOURCES", "mysql")
            .env("GUACTUN_NO_CACHE", "1")
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();

        thread::sleep(std::time::Duration::from_secs(3));
        let exited = child.try_wait().unwrap();
        child.kill().ok();
        (exited, child.wait_with_output().unwrap())

    }).await.unwrap();

    let (exited, output) = output;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(exited.is_none(), "The picker exited early: {stderr}");
    assert!(!stderr.contains("panicked") && !stderr.contains("CRITICAL"), "{stderr}");

}
