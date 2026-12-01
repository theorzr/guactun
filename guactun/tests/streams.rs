use guactun::protocol::{Instruction, StreamError, StreamEvent, StreamKind, Streams};
use guactun::terminal;


/// Feed an instruction to the streams, and render what it did.
fn handle(streams: &mut Streams, wire: &str) -> Result<String, StreamError> {
    let instruction = Instruction::parse(wire).unwrap();
    let event = streams.handle(instruction)?;
    Ok(format!("{event:?}"))
}

#[test]
fn follows_a_pipe() {

    let mut streams = Streams::new();
    let opened = handle(&mut streams, "4.pipe,1.3,10.text/plain,3.out;").unwrap();
    assert_eq!(opened, r#"Some(Open { stream: 3, kind: Pipe, mimetype: "text/plain", name: "out" })"#);

    let data = handle(&mut streams, "4.blob,1.3,8.aGk6CiE=;").unwrap();
    assert_eq!(data, "Some(Data { stream: 3, kind: Pipe, bytes: [104, 105, 58, 10, 33] })");

    let ended = handle(&mut streams, "3.end,1.3;").unwrap();
    assert_eq!(ended, "Some(End { stream: 3, kind: Pipe })");

    // The stream is closed: its data is not followed any further.
    assert_eq!(handle(&mut streams, "4.blob,1.3,4.aGk6;").unwrap(), "None");

}

#[test]
fn ignores_other_instructions() {
    let mut streams = Streams::new();
    assert_eq!(handle(&mut streams, "4.sync,1.1;").unwrap(), "None");
    assert_eq!(handle(&mut streams, "4.blob,1.9,4.aGk6;").unwrap(), "None");
}

#[test]
fn decodes_every_padding() {

    let mut streams = Streams::new();
    handle(&mut streams, "9.clipboard,1.0,10.text/plain;").unwrap();

    let cases = [("", ""), ("Zg==", "f"), ("Zm8=", "fo"), ("Zm9v", "foo"), ("Zm9vYg==", "foob")];
    for (text, expected) in cases {
        let wire = format!("4.blob,1.0,{}.{};", text.len(), text);
        let instruction = Instruction::parse(&wire).unwrap();
        let event = streams.handle(instruction).unwrap();
        let Some(StreamEvent::Data { bytes, kind, .. }) = event else {
            panic!("no data for {text:?}");
        };
        assert_eq!((kind, bytes), (StreamKind::Clipboard, expected.as_bytes()));
    }

}

#[test]
fn rejects_invalid_base64() {

    let mut streams = Streams::new();
    handle(&mut streams, "4.pipe,1.0,10.text/plain,1.p;").unwrap();
    assert_eq!(handle(&mut streams, "4.blob,1.0,3.Zm9;"), Err(StreamError::Base64));
    assert_eq!(handle(&mut streams, "4.blob,1.0,4.Zm=v;"), Err(StreamError::Base64));
    assert_eq!(handle(&mut streams, "4.blob,1.0,4.Zm*v;"), Err(StreamError::Base64));

}

#[test]
fn capture_line_is_a_shell_line() {

    let line = terminal::capture_line("out", "ls -l").unwrap();
    assert_eq!(line, "printf '\\033]482202;2;out\\007'; ls -l; printf '\\033]482203;\\007'\n");

    assert!(terminal::capture_line("", "ls").is_none());
    assert!(terminal::capture_line("a'b", "ls").is_none());

}

#[test]
fn types_text_as_keys() {

    let keys: Vec<String> = terminal::type_text("a\n€").map(|key| key.to_string()).collect();
    assert_eq!(keys, [
        "3.key,2.97,1.1;", "3.key,2.97,1.0;",
        "3.key,5.65293,1.1;", "3.key,5.65293,1.0;",
        "3.key,8.16785580,1.1;", "3.key,8.16785580,1.0;",
    ]);

}
