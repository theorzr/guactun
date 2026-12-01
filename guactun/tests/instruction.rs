use guactun::protocol::{Instruction, ParseError, elements};


fn parse(wire: &str) -> Result<Instruction<'_>, ParseError> {
    Instruction::parse(wire)
}

fn malformed(opcode: &str) -> ParseError {
    ParseError::Malformed(opcode.to_owned())
}

#[test]
fn reads_the_arguments_of_drawing_instructions() {

    let size = parse("4.size,2.-2,2.32,2.16;").unwrap();
    assert_eq!(size, Instruction::Size { layer: -2, width: 32, height: 16 });

    assert_eq!(parse("4.rect,1.0,3.256,3.512,2.64,2.64;").unwrap(), Instruction::Rect {
        layer: 0,
        x: 256,
        y: 512,
        width: 64,
        height: 64,
    });

    assert_eq!(parse("5.cfill,2.14,1.0,3.222,3.222,3.222,3.255;").unwrap(), Instruction::Cfill {
        mask: 14,
        layer: 0,
        red: 222,
        green: 222,
        blue: 222,
        alpha: 255,
    });

    let copy = parse("4.copy,1.0,1.1,1.2,1.3,1.4,2.12,2.-1,1.5,1.6;").unwrap();
    assert_eq!(copy, Instruction::Copy {
        src_layer: 0,
        src_x: 1,
        src_y: 2,
        src_width: 3,
        src_height: 4,
        mask: 12,
        dst_layer: -1,
        dst_x: 5,
        dst_y: 6,
    });

    let image = parse("3.img,1.5,2.14,1.0,9.image/png,3.512,3.128;").unwrap();
    assert_eq!(image, Instruction::Img {
        stream: 5,
        mask: 14,
        layer: 0,
        mimetype: "image/png",
        x: 512,
        y: 128,
    });

}

#[test]
fn keeps_masks_and_channels_in_range() {

    // Only four bits of a mask count, and a channel is clamped.
    let instruction = parse("5.cfill,2.30,1.0,3.300,2.-5,1.0,3.255;").unwrap();
    assert!(matches!(instruction, Instruction::Cfill { mask: 14, red: 255, green: 0, .. }));

}

#[test]
fn reads_input_instructions_in_both_directions() {

    // The server's pointer has a timestamp after the buttons, which is not read.
    let server_pointer = parse("5.mouse,1.0,1.5,1.0,12.110538055431;").unwrap();
    assert_eq!(server_pointer, Instruction::Mouse { x: 0, y: 5, buttons: 0 });

    assert_eq!(parse("5.mouse,1.7,1.8,1.4;").unwrap(), Instruction::Mouse { x: 7, y: 8, buttons: 4 });
    assert_eq!(parse("5.mouse,1.7,1.8;").unwrap(), Instruction::Mouse { x: 7, y: 8, buttons: 0 });

    assert_eq!(parse("3.key,5.65293,1.0;").unwrap(), Instruction::Key { keysym: 65293, pressed: false });

    // A `size` of two arguments is the client's, of three the server's.
    assert_eq!(parse("4.size,3.800,3.600;").unwrap(), Instruction::Resize { width: 800, height: 600 });
    let server_size = parse("4.size,1.0,3.800,3.600;").unwrap();
    assert_eq!(server_size, Instruction::Size { layer: 0, width: 800, height: 600 });

}

#[test]
fn reads_stream_and_connection_instructions() {

    assert_eq!(parse("4.pipe,1.3,10.text/plain,3.out;").unwrap(), Instruction::Pipe {
        stream: 3,
        mimetype: "text/plain",
        name: "out",
    });

    assert_eq!(parse("4.blob,1.3,4.aGk6;").unwrap(), Instruction::Blob { stream: 3, data: "aGk6" });
    assert_eq!(parse("3.end,1.3;").unwrap(), Instruction::End { stream: 3 });
    let ack = parse("3.ack,1.3,2.OK,1.0;").unwrap();
    assert_eq!(ack, Instruction::Ack { stream: 3, message: "OK", code: 0 });

    assert_eq!(parse("4.sync,4.1234,1.0;").unwrap(), Instruction::Sync { timestamp: "1234" });
    assert_eq!(parse("10.disconnect;").unwrap(), Instruction::Disconnect);
    assert_eq!(parse("3.nop;").unwrap(), Instruction::Nop);

    // The status of an error is optional.
    assert_eq!(parse("5.error,4.Gone;").unwrap(), Instruction::Error { message: "Gone", status: "" });

}

#[test]
fn reads_the_internal_instructions_of_a_tunnel() {

    let uuid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
    let wire = format!("0.,36.{uuid};");
    assert_eq!(parse(&wire).unwrap(), Instruction::TunnelId { uuid });

    assert_eq!(parse("0.,4.ping,3.123;").unwrap(), Instruction::Ping { timestamp: 123 });
    assert_eq!(parse("0.,4.ping,1.x;"), Err(malformed("")));

}

#[test]
fn rejects_malformed_instructions() {

    assert_eq!(parse("4.rect,1.0,1.x;"), Err(malformed("rect")));
    assert_eq!(parse("4.rect,1.0;"), Err(malformed("rect")));
    assert_eq!(parse("3.end;"), Err(malformed("end")));
    assert_eq!(parse("4.size,1.0,2.-1,1.5;"), Err(malformed("size")));
    assert_eq!(parse("4.pipe,1.x;"), Err(malformed("pipe")));

}

#[test]
fn every_known_instruction_reads_back_as_written() {

    let instructions = [
        Instruction::Size { layer: 1, width: 2, height: 3 },
        Instruction::Rect { layer: -1, x: -2, y: 3, width: 4, height: 5 },
        Instruction::Clip { layer: 0 },
        Instruction::Push { layer: 0 },
        Instruction::Pop { layer: 0 },
        Instruction::Reset { layer: 0 },
        Instruction::Cfill { mask: 14, layer: 0, red: 1, green: 2, blue: 3, alpha: 4 },
        Instruction::Copy {
            src_layer: 1,
            src_x: 2,
            src_y: 3,
            src_width: 4,
            src_height: 5,
            mask: 12,
            dst_layer: 0,
            dst_x: 6,
            dst_y: 7,
        },
        Instruction::Transfer {
            src_layer: 1,
            src_x: 2,
            src_y: 3,
            src_width: 4,
            src_height: 5,
            function: 6,
            dst_layer: 0,
            dst_x: 7,
            dst_y: 8,
        },
        Instruction::Img { stream: 1, mask: 14, layer: 0, mimetype: "image/png", x: 2, y: 3 },
        Instruction::InlineImage { mask: 14, layer: 0, x: 1, y: 2, data: "AAAA" },
        Instruction::Cursor { hotspot_x: 1, hotspot_y: 2, layer: -3, x: 4, y: 5, width: 6, height: 7 },
        Instruction::Move { layer: 1, parent: 0, x: 2, y: 3, z: 4 },
        Instruction::Shade { layer: 1, opacity: 128 },
        Instruction::Dispose { layer: 1 },
        Instruction::Mouse { x: 1, y: 2, buttons: 3 },
        Instruction::Key { keysym: 97, pressed: true },
        Instruction::Resize { width: 1, height: 2 },
        Instruction::Pipe { stream: 1, mimetype: "text/plain", name: "out" },
        Instruction::Clipboard { stream: 1, mimetype: "text/plain" },
        Instruction::Argv { stream: 1, mimetype: "text/plain", name: "password" },
        Instruction::Required { names: elements("8.username,8.password;") },
        Instruction::File { stream: 1, mimetype: "application/octet-stream", name: "a.txt" },
        Instruction::Blob { stream: 1, data: "AAAA" },
        Instruction::End { stream: 1 },
        Instruction::Ack { stream: 1, message: "OK", code: 0 },
        Instruction::Sync { timestamp: "1234" },
        Instruction::Name { name: "desk" },
        Instruction::Error { message: "Gone", status: "519" },
        Instruction::Nop,
        Instruction::Disconnect,
        Instruction::TunnelId { uuid: "u" },
        Instruction::Ping { timestamp: 9 },
    ];

    for instruction in instructions {
        let wire = instruction.encode();
        assert_eq!(Instruction::parse(&wire).unwrap(), instruction, "{wire}");
    }

}
