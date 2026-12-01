//! The session, the tunnel and the shell capture against a minimal in-process server, which
//! speaks the REST API and the WebSocket tunnel of Guacamole on one port.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream as StdTcpStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::thread;

use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use guactun::client::{ConnectParams, Credentials, GroupKind, Session, TokenCache};
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use guactun::protocol::{Instruction, Streams, button};
use tokio_tungstenite::tungstenite::Message;
use tokio::net::{TcpListener, TcpStream};
use futures_util::{SinkExt, StreamExt};
use guactun::terminal::capture;
use guactun::error::Error;


/// What the server saw, for the tests to check.
#[derive(Default)]
struct Seen {
    tunnel_uri: String,
    messages: Vec<String>,
    logged_out: bool,
}

/// Start the server and return its URL.
async fn serve(seen: Arc<Mutex<Seen>>) -> String {

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/guacamole", listener.local_addr().unwrap());

    tokio::spawn(async move {
        loop {

            let (stream, _) = listener.accept().await.unwrap();
            let seen = Arc::clone(&seen);

            // The kind of the request is known from its first bytes, which are left in place.
            let mut start = [0u8; 48];
            let len = stream.peek(&mut start).await.unwrap();
            let is_tunnel = start[..len].starts_with(b"GET /guacamole/websocket-tunnel");

            if is_tunnel {
                tokio::spawn(tunnel(stream, seen));
            } else {
                let stream = stream.into_std().unwrap();
                stream.set_nonblocking(false).unwrap();
                thread::spawn(move || handle(stream, &seen));
            }

        }
    });

    url

}

// --- Tunnel --- //

async fn tunnel(stream: TcpStream, seen: Arc<Mutex<Seen>>) {

    let callback = |request: &Request, mut response: Response| {
        seen.lock().unwrap().tunnel_uri = request.uri().to_string();
        response.headers_mut().insert("Sec-WebSocket-Protocol", "guacamole".parse().unwrap());
        Ok(response)
    };

    let socket = tokio_tungstenite::accept_hdr_async(stream, callback).await.unwrap();
    let is_shell = seen.lock().unwrap().tunnel_uri.contains("GUAC_ID=shell");
    let (mut sink, mut stream) = socket.split();

    sink.send(Message::text("0.,6.uuid-1;")).await.unwrap();

    if !is_shell {
        // An instruction split in two messages, and a sync before it.
        sink.send(Message::text("4.sync,1.1;3.no")).await.unwrap();
        sink.send(Message::text("p;")).await.unwrap();
    }

    let mut seen_mouse = false;
    let mut seen_ping = false;

    while let Some(Ok(message)) = stream.next().await {

        let Message::Text(text) = message else { continue };
        let text = text.to_string();
        seen.lock().unwrap().messages.push(text.clone());

        if is_shell {
            // The Return key was released: the line is typed, answer with the output.
            if text == "3.key,5.65293,1.0;" {
                sink.send(Message::text("4.sync,1.5;")).await.unwrap();
                sink.send(Message::text("4.pipe,1.0,10.text/plain,15.guactun-capture;")).await.unwrap();
                sink.send(Message::text("4.blob,1.0,8.aGVsbG8K;4.blob,1.0,4.d29y;")).await.unwrap();
                sink.send(Message::text("4.blob,1.0,4.bGQ=;3.end,1.0;")).await.unwrap();
            }
        } else {

            seen_mouse |= text.starts_with("5.mouse");
            seen_ping |= text.starts_with("0.,4.ping");

            if seen_mouse && seen_ping {
                let frame = CloseFrame { code: CloseCode::Normal, reason: "".into() };
                sink.send(Message::Close(Some(frame))).await.unwrap();
            }

        }

    }

}

// --- REST --- //

fn handle(stream: StdTcpStream, seen: &Mutex<Seen>) {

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
        let body = String::from_utf8(body).unwrap();

        let mut parts = request_line.split_whitespace();
        let method = parts.next().unwrap();
        let target = parts.next().unwrap();

        let (status, answer) = route(method, target, &body, seen);
        let head = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            answer.len(),
        );

        writer.write_all(head.as_bytes()).unwrap();
        writer.write_all(answer.as_bytes()).unwrap();

    }

}

fn route(
    method: &str,
    target: &str,
    body: &str,
    seen: &Mutex<Seen>,
) -> (&'static str, &'static str) {
    match (method, target) {
        ("POST", "/guacamole/api/tokens") if body.contains("password=s%C3%A9cret") => {
            ("200 OK", r#"{"authToken":"tok","username":"guacadmin","dataSource":"postgresql","availableDataSources":["postgresql","ldap"]}"#)
        }
        ("POST", "/guacamole/api/tokens") if body.contains("id_token=jwt") => {
            ("200 OK", r#"{"authToken":"tok","username":"sso-user","dataSource":"postgresql","availableDataSources":["postgresql"]}"#)
        }
        // Nothing was given: an OpenID provider is where to go.
        ("POST", "/guacamole/api/tokens") if body.is_empty() => {
            ("403 Forbidden", r#"{"message":"Invalid login.","type":"INVALID_CREDENTIALS","expected":[{"name":"id_token","type":"REDIRECT","redirectUrl":"https://idp.example/auth?nonce=1"}]}"#)
        }
        // The server lists the fields of its login form on a wrong password as well.
        ("POST", "/guacamole/api/tokens") => {
            ("403 Forbidden", r#"{"message":"Permission Denied.","type":"INVALID_CREDENTIALS","expected":[{"name":"username","type":"USERNAME"},{"name":"password","type":"PASSWORD"}]}"#)
        }
        ("GET", "/guacamole/api/session/data/postgresql/connections?token=tok") => {
            ("200 OK", r#"{"1":{"identifier":"1","name":"desk","parentIdentifier":"ROOT","protocol":"rdp","activeConnections":2,"attributes":{}}}"#)
        }
        ("GET", "/guacamole/api/session/data/postgresql/connectionGroups/ROOT/tree?token=tok") => {
            ("200 OK", r#"{"identifier":"ROOT","name":"ROOT","type":"ORGANIZATIONAL","childConnections":[{"identifier":"1","name":"desk","parentIdentifier":"ROOT","protocol":"rdp"}],"childConnectionGroups":[{"identifier":"3","name":"Lab","type":"ORGANIZATIONAL","childConnections":[{"identifier":"4","name":"bench","parentIdentifier":"3","protocol":"ssh"}]},{"identifier":"5","name":"Pool","type":"BALANCING"}]}"#)
        }
        ("DELETE", "/guacamole/api/session/tokens/tok") => {
            seen.lock().unwrap().logged_out = true;
            ("204 No Content", "")
        }
        // A token the server does not know is refused wherever it is used.
        ("GET", target) if target.starts_with("/guacamole/api/session/data/") && !target.ends_with("token=tok") => {
            ("403 Forbidden", r#"{"message":"Permission Denied.","type":"INVALID_CREDENTIALS"}"#)
        }
        _ => ("404 Not Found", r#"{"message":"Not found"}"#),
    }
}

// --- Tests --- //

#[tokio::test]
async fn connection_trees() {

    let url = serve(Arc::default()).await;
    let session = Session::from_token(&url, "tok", &["postgresql", "ldap"]).unwrap();

    let trees = session.connection_trees().await.unwrap();
    assert_eq!(trees.len(), 1);
    assert_eq!(trees[0].data_source, "postgresql");

    let root = &trees[0].root;
    assert_eq!(root.connections[0].name, "desk");
    assert_eq!(root.connections[0].data_source, "postgresql");
    assert_eq!(root.groups[0].name, "Lab");
    assert_eq!(root.groups[0].connections[0].name, "bench");
    assert_eq!(root.groups[0].connections[0].data_source, "postgresql");
    assert_eq!(root.groups[1].kind, GroupKind::Balancing);

}

#[tokio::test]
async fn login_and_list_connections() {

    let url = serve(Arc::default()).await;
    let session = Session::login(&url, "guacadmin", "sécret").await.unwrap();
    assert_eq!(session.token(), "tok");
    assert_eq!(session.data_source(), "postgresql");
    assert_eq!(session.data_sources(), ["postgresql", "ldap"]);

    let connections = session.connections().await.unwrap();
    assert_eq!(connections.len(), 1);
    assert_eq!(connections[0].name, "desk");
    assert_eq!(connections[0].protocol, "rdp");
    assert_eq!(connections[0].active_connections, 2);
    assert_eq!(connections[0].data_source, "postgresql");

}

#[tokio::test]
async fn wrong_credentials() {

    let url = serve(Arc::default()).await;
    let err = Session::login(&url, "guacadmin", "wrong").await.err().unwrap();
    assert!(err.is_invalid_credentials());

    // The server asked for fields that were all given: this is a rejection, not a challenge.
    assert!(!matches!(err, Error::Challenge { .. }));

    let err = Session::login("ftp://nowhere", "a", "b").await.err().unwrap();
    assert!(matches!(err, Error::InvalidUrl(_)));

}

#[tokio::test]
async fn tunnel_reads_writes_and_keeps_alive() {

    let seen = Arc::<Mutex<Seen>>::default();
    let url = serve(Arc::clone(&seen)).await;
    let session = Session::login(&url, "guacadmin", "sécret").await.unwrap();

    let params = ConnectParams::new("1")
        .size(1280, 720)
        .audio(&["audio/L16"])
        .timezone("Europe/Paris")
        .keepalive(Duration::from_millis(50));

    let tunnel = session.connect(&params).await.unwrap();
    assert_eq!(tunnel.uuid(), "uuid-1");

    let (mut reader, writer) = tunnel.split();

    assert_eq!(reader.recv().await.unwrap().unwrap(), Instruction::Sync { timestamp: "1" });

    // The instruction the server split in two messages is returned whole.
    assert_eq!(reader.recv().await.unwrap().unwrap(), Instruction::Nop);

    writer.send(&Instruction::Mouse { x: 5, y: 6, buttons: 0 }).await.unwrap();

    // Instructions sent together are one message, which the server reads as they are.
    let batch = [Instruction::Mouse { x: 1, y: 2, buttons: button::LEFT }, Instruction::Nop];
    writer.send_all(&batch).await.unwrap();

    // The server closes the tunnel normally once it has seen the mouse and a ping.
    assert!(reader.recv().await.unwrap().is_none());
    session.logout().await.unwrap();

    let seen = seen.lock().unwrap();
    let uri = &seen.tunnel_uri;
    assert!(uri.starts_with("/guacamole/websocket-tunnel?token=tok&GUAC_DATA_SOURCE=postgresql&GUAC_ID=1&GUAC_TYPE=c"));
    assert!(uri.contains("&GUAC_WIDTH=1280&GUAC_HEIGHT=720&GUAC_DPI=96"));
    assert!(uri.contains("&GUAC_AUDIO=audio%2FL16"));
    assert!(uri.contains("&GUAC_IMAGE=image%2Fpng&GUAC_IMAGE=image%2Fjpeg"));
    assert!(uri.ends_with("&GUAC_TIMEZONE=Europe%2FParis"));
    assert!(seen.messages.contains(&"5.mouse,1.5,1.6,1.0;".to_owned()));
    assert!(seen.messages.contains(&"5.mouse,1.1,1.2,1.1;3.nop;".to_owned()));
    assert!(seen.messages.iter().any(|message| {
        message.starts_with("0.,4.ping,") && message.ends_with(";3.nop;")
    }));
    assert!(seen.logged_out);

}

#[tokio::test]
async fn captures_the_output_of_a_command() {

    let seen = Arc::<Mutex<Seen>>::default();
    let url = serve(Arc::clone(&seen)).await;
    let session = Session::login(&url, "guacadmin", "sécret").await.unwrap();
    let tunnel = session.connect(&ConnectParams::new("shell")).await.unwrap();
    let (mut reader, writer) = tunnel.split();

    let mut streams = Streams::new();
    let timeout = Duration::from_secs(5);
    let output = capture(&mut reader, &writer, &mut streams, "echo hello", timeout).await.unwrap();

    // The data of the three blobs, one of them in two parts of its own, base64 decoded.
    assert_eq!(output, b"hello\nworld");

    // The server reads what the client sent on its own task, which may be a little behind.
    let acks = || {
        let seen = seen.lock().unwrap();
        seen.messages.iter().filter(|m| m.starts_with("3.ack,1.0,2.OK,1.0;")).count()
    };
    for _ in 0..200 {
        if acks() == 4 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    assert_eq!(acks(), 4);
    assert!(seen.lock().unwrap().messages.contains(&"4.sync,1.5;".to_owned()));

}

#[tokio::test]
async fn single_sign_on() {

    let url = serve(Arc::default()).await;

    // With nothing given, the server says where to sign in.
    let err = Session::login_with(&url, &Credentials::new()).await.err().unwrap();
    let Error::Challenge { fields } = err else { panic!("not a challenge: {err}") };
    assert_eq!(fields.len(), 1);
    assert!(fields[0].is_redirect());
    assert_eq!(fields[0].redirect_url.as_deref(), Some("https://idp.example/auth?nonce=1"));

    // What the provider hands back is in the URL the browser ends up on.
    let credentials = Credentials::from_callback_url("https://host/guacamole/#id_token=jwt&state=x");
    let session = Session::login_with(&url, &credentials).await.unwrap();
    assert_eq!(session.username(), "sso-user");

}

#[tokio::test]
async fn session_from_a_token() {

    let url = serve(Arc::default()).await;
    let session = Session::from_token(&url, "tok", &["openid", "postgresql"]).unwrap();

    // The data source that authenticated the session holds no connection, and is left out.
    let connections = session.connections().await.unwrap();
    assert_eq!(connections.len(), 1);
    assert_eq!(connections[0].data_source, "postgresql");

    assert!(Session::from_token(&url, "tok", &[]).is_err());

}

#[tokio::test]
async fn token_cache() {

    let url = serve(Arc::default()).await;
    let dir = std::env::temp_dir().join(format!("guactun-test-{}", std::process::id()));
    let cache = TokenCache::new(dir.join("nested").join("tokens.json"));

    // Nothing is kept yet.
    assert!(cache.resume(&url, "alice").await.unwrap().is_none());

    let session = Session::login(&url, "guacadmin", "sécret").await.unwrap();
    cache.store(&url, "alice", &session).await.unwrap();

    // The token is resumed, for the same account of the same server only.
    let resumed = cache.resume(&format!("{url}/"), "alice").await.unwrap().unwrap();
    assert_eq!(resumed.token(), "tok");
    assert_eq!(resumed.data_sources(), ["postgresql", "ldap"]);
    assert!(cache.resume(&url, "bob").await.unwrap().is_none());

    // The file is the owner's alone.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(cache.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    // A token the server refuses is forgotten, and does not come back.
    let stale = Session::from_token(&url, "stale", &["postgresql"]).unwrap();
    cache.store(&url, "bob", &stale).await.unwrap();
    assert!(std::fs::read_to_string(cache.path()).unwrap().contains("stale"));
    assert!(cache.resume(&url, "bob").await.unwrap().is_none());
    assert!(!std::fs::read_to_string(cache.path()).unwrap().contains("stale"));

    // The other entry is still there, until it is forgotten as well.
    assert!(cache.resume(&url, "alice").await.unwrap().is_some());
    cache.forget(&url, "alice").await.unwrap();
    assert!(cache.resume(&url, "alice").await.unwrap().is_none());

    std::fs::remove_dir_all(&dir).unwrap();

}
