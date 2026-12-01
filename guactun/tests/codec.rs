use guactun::protocol::{Instruction, ParseError, Parser, button, elements};


/// Parse every instruction of a text, each one written back out to be compared.
fn parse_all(input: &[u8]) -> Result<Vec<String>, ParseError> {

    let mut parser = Parser::new();
    let mut all = Vec::new();
    parser.feed(input);

    while let Some(instruction) = parser.next_instruction()? {
        all.push(instruction.encode());
    }

    Ok(all)

}

#[test]
fn encodes_known_example() {
    assert_eq!(Instruction::Name { name: "vnc" }.encode(), "4.name,3.vnc;");
}

#[test]
fn length_counts_code_points() {

    let instruction = Instruction::Clipboard { stream: 0, mimetype: "héllo→😀" };
    assert_eq!(instruction.encode(), "9.clipboard,1.0,7.héllo→😀;");
    assert_eq!(Instruction::parse(&instruction.encode()).unwrap(), instruction);

}

#[test]
fn roundtrips_special_characters_and_empty_elements() {

    let instruction = Instruction::Error { message: "a,b;c.d", status: "" };
    assert_eq!(instruction.encode(), "5.error,7.a,b;c.d,0.;");
    assert_eq!(Instruction::parse(&instruction.encode()).unwrap(), instruction);

}

#[test]
fn numbers_are_written_in_place() {

    let mouse = Instruction::Mouse { x: i32::MIN, y: 0, buttons: 255 };
    assert_eq!(mouse.encode(), "5.mouse,11.-2147483648,1.0,3.255;");
    assert_eq!(Instruction::parse(&mouse.encode()).unwrap(), mouse);

    let ping = Instruction::Ping { timestamp: u64::MAX };
    assert_eq!(ping.encode(), "0.,4.ping,20.18446744073709551615;");
    assert_eq!(Instruction::parse(&ping.encode()).unwrap(), ping);

}

#[test]
fn parses_multiple_instructions_in_one_chunk() {
    assert_eq!(parse_all(b"4.sync,3.123;3.nop;").unwrap(), ["4.sync,3.123;", "3.nop;"]);
}

#[test]
fn parses_byte_by_byte() {

    let mut parser = Parser::new();
    let mut parsed = Vec::new();

    for &byte in "4.size,1.0,3.800,3.600;0.,4.ping,2.12;".as_bytes() {
        parser.feed(&[byte]);
        while let Some(instruction) = parser.next_instruction().unwrap() {
            parsed.push(instruction.encode());
        }
    }

    assert_eq!(parsed, ["4.size,1.0,3.800,3.600;", "0.,4.ping,2.12;"]);

}

#[test]
fn rejects_malformed_input() {
    assert_eq!(parse_all(b"x.nop;"), Err(ParseError::BadLength));
    assert_eq!(parse_all(b"3nop;"), Err(ParseError::BadLength));
    assert_eq!(parse_all(b"3.nop!"), Err(ParseError::BadTerminator));
    assert_eq!(parse_all(b"1.\xff;"), Err(ParseError::InvalidUtf8));
    assert_eq!(parse_all(b"2.\xc3(;"), Err(ParseError::InvalidUtf8));
    assert_eq!(parse_all(b"123456.a;"), Err(ParseError::BadLength));
}

#[test]
fn parse_wants_exactly_one_instruction() {
    assert!(Instruction::parse("3.nop;3.nop;").is_err());
    assert!(Instruction::parse("3.nop").is_err());
    assert!(Instruction::parse("").is_err());
}

#[test]
fn enforces_size_limit() {

    let mut parser = Parser::with_max_instruction_bytes(16);
    parser.feed(b"100.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    assert_eq!(parser.advance(), Err(ParseError::InstructionTooLarge));

}

#[test]
fn incomplete_input_waits() {

    let mut parser = Parser::new();
    parser.feed(b"4.sync,3.12");
    assert_eq!(parser.advance(), Ok(false));

    parser.feed(b"3;");
    assert_eq!(parser.next_instruction().unwrap(), Some(Instruction::Sync { timestamp: "123" }));

}

#[test]
fn reads_from_a_reader_and_reuses_its_buffer() {

    let text = "3.nop;".repeat(10_000);
    let mut reader = text.as_bytes();
    let mut parser = Parser::new();
    let mut count = 0;

    while parser.read_from(&mut reader, 4096).unwrap() > 0 {
        while parser.advance().unwrap() {
            count += 1;
        }
    }

    assert_eq!(count, 10_000);

}

#[test]
fn a_malformed_instruction_does_not_end_the_stream() {

    let mut parser = Parser::new();
    parser.feed(b"4.rect,1.0,1.x;3.nop;");

    assert_eq!(parser.next_instruction(), Err(ParseError::Malformed("rect".to_owned())));
    assert_eq!(parser.next_instruction(), Ok(Some(Instruction::Nop)));

}

#[test]
fn what_is_not_known_is_kept_as_written() {

    let instruction = Instruction::parse("3.arc,1.0,1.1;").unwrap();
    assert_eq!(instruction, Instruction::Other("3.arc,1.0,1.1;"));
    assert_eq!(instruction.encode(), "3.arc,1.0,1.1;");

    // Its elements are read from the text, the opcode first.
    let Instruction::Other(wire) = instruction else { panic!("not an unknown instruction") };
    assert_eq!(elements(wire).collect::<Vec<_>>(), ["arc", "0", "1"]);

    // So is an internal instruction of no name, such as the end of a response of an HTTP tunnel.
    assert_eq!(Instruction::parse("0.;").unwrap(), Instruction::Other("0.;"));

}

#[test]
fn builds_what_a_client_sends() {

    let key = Instruction::Key { keysym: 65307, pressed: true };
    assert_eq!(key.encode(), "3.key,5.65307,1.1;");

    let mouse = Instruction::Mouse { x: 10, y: -20, buttons: button::LEFT };
    assert_eq!(mouse.encode(), "5.mouse,2.10,3.-20,1.1;");

    assert_eq!(Instruction::Ping { timestamp: 1700000000000 }.encode(), "0.,4.ping,13.1700000000000;");
    assert_eq!(Instruction::Disconnect.encode(), "10.disconnect;");
    assert_eq!(Instruction::Resize { width: 800, height: 600 }.encode(), "4.size,3.800,3.600;");
    assert_eq!(Instruction::Ack { stream: 7, message: "OK", code: 0 }.encode(), "3.ack,1.7,2.OK,1.0;");

}

#[test]
fn the_size_hint_covers_what_is_written() {

    let blob = "x".repeat(10_000);
    let instruction = Instruction::Blob { stream: 3, data: &blob };
    assert!(instruction.size_hint() >= instruction.encode().len());

    // One allocation: the buffer is not outgrown.
    let mut wire = String::with_capacity(instruction.size_hint());
    let capacity = wire.capacity();
    instruction.encode_into(&mut wire);
    assert_eq!(wire.capacity(), capacity);

}
