use std::io::Cursor;

use guactun::display::{Display, DisplayError, Event};
use base64::engine::general_purpose::STANDARD;
use image::{ImageFormat, Rgba, RgbaImage};
use guactun::protocol::Instruction;
use base64::Engine as _;


/// Write an instruction as the server does: the opcode and its arguments.
fn wire(opcode: &str, args: &[&str]) -> String {
    let elements = std::iter::once(&opcode).chain(args);
    let elements: Vec<String> = elements.map(|e| format!("{}.{e}", e.chars().count())).collect();
    format!("{};", elements.join(","))
}

/// Build an instruction and apply it, returning what it meant.
fn apply(display: &mut Display, opcode: &str, args: &[&str]) -> Result<String, DisplayError> {
    let text = wire(opcode, args);
    let event = display.apply(Instruction::parse(&text).unwrap())?;
    Ok(format!("{event:?}"))
}

/// Apply an instruction that must succeed.
fn run(display: &mut Display, opcode: &str, args: &[&str]) {
    apply(display, opcode, args).unwrap();
}

/// The pixel of a layer, premultiplied RGBA.
fn pixel(display: &Display, layer: i32, x: usize, y: usize) -> [u8; 4] {
    let layer = display.layer(layer).unwrap();
    let start = (y * layer.width() as usize + x) * 4;
    layer.data()[start..start + 4].try_into().unwrap()
}

/// A display of 8x8 pixels.
fn display() -> Display {
    let mut display = Display::new();
    run(&mut display, "size", &["0", "8", "8"]);
    display
}

#[test]
fn fills_a_rectangle() {

    let mut display = display();
    run(&mut display, "rect", &["0", "2", "1", "3", "2"]);
    run(&mut display, "cfill", &["14", "0", "10", "20", "30", "255"]);

    assert_eq!(pixel(&display, 0, 2, 1), [10, 20, 30, 255]);
    assert_eq!(pixel(&display, 0, 4, 2), [10, 20, 30, 255]);
    assert_eq!(pixel(&display, 0, 5, 1), [0, 0, 0, 0]);
    assert_eq!(pixel(&display, 0, 2, 3), [0, 0, 0, 0]);

    // The path was used up: filling again draws nothing.
    run(&mut display, "cfill", &["12", "0", "255", "255", "255", "255"]);
    assert_eq!(pixel(&display, 0, 2, 1), [10, 20, 30, 255]);

}

#[test]
fn composite_masks() {

    let mut display = display();

    // ROUT with an opaque source clears, which is how servers wipe a layer.
    run(&mut display, "rect", &["0", "0", "0", "8", "8"]);
    run(&mut display, "cfill", &["14", "0", "200", "100", "50", "255"]);
    run(&mut display, "rect", &["0", "0", "0", "2", "2"]);
    run(&mut display, "cfill", &["2", "0", "0", "0", "0", "255"]);
    assert_eq!(pixel(&display, 0, 1, 1), [0, 0, 0, 0]);
    assert_eq!(pixel(&display, 0, 2, 2), [200, 100, 50, 255]);

    // A translucent color over an opaque one mixes them, and over nothing keeps its alpha.
    run(&mut display, "rect", &["0", "4", "4", "2", "2"]);
    run(&mut display, "cfill", &["14", "0", "0", "0", "255", "128"]);
    let mixed = pixel(&display, 0, 4, 4);
    assert_eq!(mixed[3], 255);
    assert!((i32::from(mixed[0]) - 100).abs() <= 1);
    assert!((i32::from(mixed[2]) - 153).abs() <= 1);

    run(&mut display, "rect", &["0", "0", "0", "1", "1"]);
    run(&mut display, "cfill", &["14", "0", "255", "0", "0", "128"]);
    assert_eq!(pixel(&display, 0, 0, 0), [128, 0, 0, 128]);

    // SRC replaces, whatever was there.
    run(&mut display, "rect", &["0", "4", "4", "1", "1"]);
    run(&mut display, "cfill", &["12", "0", "1", "2", "3", "255"]);
    assert_eq!(pixel(&display, 0, 4, 4), [1, 2, 3, 255]);

}

#[test]
fn clips_drawing() {

    let mut display = display();
    run(&mut display, "rect", &["0", "2", "2", "2", "2"]);
    run(&mut display, "clip", &["0"]);

    run(&mut display, "rect", &["0", "0", "0", "8", "8"]);
    run(&mut display, "cfill", &["14", "0", "9", "9", "9", "255"]);
    assert_eq!(pixel(&display, 0, 2, 2), [9, 9, 9, 255]);
    assert_eq!(pixel(&display, 0, 0, 0), [0, 0, 0, 0]);

    // Pop restores what push saved, and reset forgets the clip.
    run(&mut display, "push", &["0"]);
    run(&mut display, "reset", &["0"]);
    run(&mut display, "rect", &["0", "0", "0", "1", "1"]);
    run(&mut display, "cfill", &["14", "0", "9", "9", "9", "255"]);
    assert_eq!(pixel(&display, 0, 0, 0), [9, 9, 9, 255]);

}

#[test]
fn copies_between_layers_and_onto_itself() {

    let mut display = display();

    // A buffer, drawn into then copied to the display.
    run(&mut display, "size", &["-1", "2", "2"]);
    run(&mut display, "rect", &["-1", "0", "0", "2", "2"]);
    run(&mut display, "cfill", &["12", "-1", "7", "8", "9", "255"]);
    run(&mut display, "copy", &["-1", "0", "0", "2", "2", "12", "0", "3", "3"]);
    assert_eq!(pixel(&display, 0, 3, 3), [7, 8, 9, 255]);
    assert_eq!(pixel(&display, 0, 4, 4), [7, 8, 9, 255]);
    assert_eq!(pixel(&display, 0, 5, 5), [0, 0, 0, 0]);

    // Scrolling: a region copied over itself, overlapping, is read before it is written.
    run(&mut display, "copy", &["0", "3", "3", "2", "2", "12", "0", "4", "4"]);
    assert_eq!(pixel(&display, 0, 5, 5), [7, 8, 9, 255]);
    assert_eq!(pixel(&display, 0, 3, 3), [7, 8, 9, 255]);

    // A source partly outside its layer draws what is inside, where it belongs.
    run(&mut display, "copy", &["-1", "-1", "-1", "3", "3", "12", "0", "0", "0"]);
    assert_eq!(pixel(&display, 0, 1, 1), [7, 8, 9, 255]);
    assert_eq!(pixel(&display, 0, 0, 0), [0, 0, 0, 0]);

}

#[test]
fn transfers_with_raster_operations() {

    let mut display = display();
    run(&mut display, "size", &["-1", "1", "1"]);
    run(&mut display, "rect", &["-1", "0", "0", "1", "1"]);
    run(&mut display, "cfill", &["12", "-1", "255", "0", "15", "255"]);
    run(&mut display, "rect", &["0", "0", "0", "1", "1"]);
    run(&mut display, "cfill", &["12", "0", "15", "255", "15", "255"]);

    // XOR, AND, OR, NOT SRC, and the one leaving the destination alone.
    run(&mut display, "transfer", &["-1", "0", "0", "1", "1", "6", "0", "0", "0"]);
    assert_eq!(pixel(&display, 0, 0, 0)[..3], [240, 255, 0]);

    run(&mut display, "transfer", &["-1", "0", "0", "1", "1", "1", "0", "0", "0"]);
    assert_eq!(pixel(&display, 0, 0, 0)[..3], [240, 0, 0]);

    run(&mut display, "transfer", &["-1", "0", "0", "1", "1", "7", "0", "0", "0"]);
    assert_eq!(pixel(&display, 0, 0, 0)[..3], [255, 0, 15]);

    run(&mut display, "transfer", &["-1", "0", "0", "1", "1", "12", "0", "0", "0"]);
    assert_eq!(pixel(&display, 0, 0, 0)[..3], [0, 255, 240]);

    run(&mut display, "transfer", &["-1", "0", "0", "1", "1", "5", "0", "0", "0"]);
    assert_eq!(pixel(&display, 0, 0, 0)[..3], [0, 255, 240]);

    // SRC is a copy.
    run(&mut display, "transfer", &["-1", "0", "0", "1", "1", "3", "0", "0", "0"]);
    assert_eq!(pixel(&display, 0, 0, 0), [255, 0, 15, 255]);

}

#[test]
fn decodes_images_received_in_pieces() {

    let mut source = RgbaImage::new(3, 2);
    source.put_pixel(0, 0, Rgba([255, 0, 0, 255]));
    source.put_pixel(1, 0, Rgba([0, 255, 0, 255]));
    source.put_pixel(2, 0, Rgba([0, 0, 255, 128]));

    let mut png = Cursor::new(Vec::new());
    source.write_to(&mut png, ImageFormat::Png).unwrap();
    let png = png.into_inner();

    // The bytes are cut at a multiple of three, each blob being a base64 text of its own.
    let cut = png.len() / 6 * 3;
    let (first, second) = (STANDARD.encode(&png[..cut]), STANDARD.encode(&png[cut..]));

    let mut display = display();
    run(&mut display, "img", &["5", "14", "0", "image/png", "2", "3"]);

    // Each piece is to be acknowledged, and the image is drawn once it ends.
    assert_eq!(apply(&mut display, "blob", &["5", &first]).unwrap(), "Ack(5)");
    assert_eq!(pixel(&display, 0, 2, 3), [0, 0, 0, 0]);
    assert_eq!(apply(&mut display, "blob", &["5", &second]).unwrap(), "Ack(5)");
    run(&mut display, "end", &["5"]);

    assert_eq!(pixel(&display, 0, 2, 3), [255, 0, 0, 255]);
    assert_eq!(pixel(&display, 0, 3, 3), [0, 255, 0, 255]);

    // A translucent pixel is premultiplied.
    assert_eq!(pixel(&display, 0, 4, 3), [0, 0, 128, 128]);
    assert_eq!(pixel(&display, 0, 2, 4), [0, 0, 0, 0]);

}

#[test]
fn survives_what_is_not_an_image() {

    let mut display = display();
    run(&mut display, "img", &["1", "14", "0", "image/png", "0", "0"]);
    run(&mut display, "blob", &["1", &STANDARD.encode(b"not an image")]);
    assert!(matches!(apply(&mut display, "end", &["1"]), Err(DisplayError::Decode(_))));

    // The stream is gone, and the display still works.
    assert_eq!(apply(&mut display, "blob", &["1", "AAAA"]).unwrap(), "None");
    run(&mut display, "rect", &["0", "0", "0", "1", "1"]);
    run(&mut display, "cfill", &["12", "0", "1", "1", "1", "255"]);
    assert_eq!(pixel(&display, 0, 0, 0), [1, 1, 1, 255]);

    assert!(matches!(apply(&mut display, "size", &["0", "100000", "10"]), Err(DisplayError::TooLarge(_))));
    assert_eq!(display.layer(0).unwrap().width(), 8);

}

#[test]
fn composes_the_layers_above_the_display() {

    let mut display = display();
    run(&mut display, "rect", &["0", "0", "0", "8", "8"]);
    run(&mut display, "cfill", &["12", "0", "0", "0", "0", "255"]);

    // Without other layers, the picture is the display itself.
    let frame = display.frame();
    assert_eq!((frame.width, frame.height), (8, 8));

    run(&mut display, "size", &["1", "2", "2"]);
    run(&mut display, "rect", &["1", "0", "0", "2", "2"]);
    run(&mut display, "cfill", &["12", "1", "200", "100", "0", "255"]);
    run(&mut display, "move", &["1", "0", "5", "6", "1"]);

    let frame = display.frame();
    let start = (6 * 8 + 5) * 4;
    assert_eq!(frame.rgba[start..start + 4], [200, 100, 0, 255]);
    assert_eq!(frame.rgba[..4], [0, 0, 0, 255]);

    // Shading makes it translucent, and the display itself is left alone.
    run(&mut display, "shade", &["1", "128"]);
    let frame = display.frame();
    assert!((i32::from(frame.rgba[start]) - 100).abs() <= 1);
    assert_eq!(pixel(&display, 0, 5, 6), [0, 0, 0, 255]);

    run(&mut display, "dispose", &["1"]);
    assert_eq!(display.frame().rgba[start..start + 4], [0, 0, 0, 255]);

}

#[test]
fn reports_what_the_shower_must_answer() {

    let mut display = display();
    assert_eq!(apply(&mut display, "sync", &["1234", "0"]).unwrap(), r#"Sync("1234")"#);
    assert_eq!(apply(&mut display, "name", &["desk"]).unwrap(), r#"Name("desk")"#);
    assert_eq!(apply(&mut display, "disconnect", &[]).unwrap(), "Disconnect");
    assert_eq!(apply(&mut display, "nop", &[]).unwrap(), "None");
    assert_eq!(apply(&mut display, "arc", &["0", "1", "2", "3", "0", "1", "0"]).unwrap(), "None");

    let error = apply(&mut display, "error", &["Gone", "519"]).unwrap();
    assert_eq!(error, r#"Error { message: "Gone", status: "519" }"#);

    // A sync is not a drawing, the generation moves with what is drawn.
    let before = display.generation();
    run(&mut display, "sync", &["1"]);
    assert_eq!(display.generation(), before);
    run(&mut display, "rect", &["0", "0", "0", "1", "1"]);
    run(&mut display, "cfill", &["12", "0", "1", "1", "1", "255"]);
    assert!(display.generation() > before);

}

#[test]
fn follows_the_pointer() {

    let mut display = display();
    run(&mut display, "size", &["-2", "4", "4"]);
    run(&mut display, "rect", &["-2", "0", "0", "4", "4"]);
    run(&mut display, "cfill", &["12", "-2", "255", "255", "255", "255"]);

    assert_eq!(apply(&mut display, "cursor", &["1", "2", "-2", "0", "0", "3", "3"]).unwrap(), "Cursor");
    assert_eq!(apply(&mut display, "mouse", &["10", "20", "0", "5"]).unwrap(), "Cursor");

    let cursor = display.cursor();
    assert_eq!((cursor.x, cursor.y, cursor.hotspot_x, cursor.hotspot_y), (10, 20, 1, 2));
    assert_eq!((cursor.width, cursor.height, cursor.rgba.len()), (3, 3, 36));
    assert!(cursor.visible);

}

#[test]
fn counts_the_instructions_it_does_not_know() {

    let mut display = Display::new();

    for wire in ["3.arc,1.0,1.5;", "3.arc,1.0,1.6;", "6.stroke,1.0;"] {
        let instruction = Instruction::parse(wire).unwrap();
        assert_eq!(display.apply(instruction).unwrap(), Event::None);
    }

    let unsupported = display.unsupported();
    let counts: Vec<_> = unsupported.iter().map(|(opcode, count)| (opcode.as_str(), *count)).collect();
    assert_eq!(counts, [("arc", 2), ("stroke", 1)]);

}

#[test]
fn buffers_grow_to_hold_what_is_drawn() {

    let mut display = Display::new();

    let wires = [
        "4.size,1.0,2.10,2.10;",
        // The buffer was given no size: it grows to hold what is drawn in it.
        "4.rect,2.-1,1.2,1.3,1.4,1.5;",
        "5.cfill,2.15,2.-1,3.255,1.0,1.0,3.255;",
        "4.copy,2.-1,1.2,1.3,1.4,1.5,2.14,1.0,1.0,1.1,1.1;",
    ];

    for wire in wires {
        display.apply(Instruction::parse(wire).unwrap()).unwrap();
    }

    let frame = display.frame();
    let pixel = |x: usize, y: usize| &frame.rgba[(y * 10 + x) * 4..(y * 10 + x) * 4 + 4];
    assert_eq!(pixel(1, 1), [255, 0, 0, 255]);
    assert_eq!(pixel(0, 0), [0, 0, 0, 0]);

}
