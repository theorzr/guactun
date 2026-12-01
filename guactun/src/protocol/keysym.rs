//! The X11 keysyms the protocol identifies keys with.

/// The keysym of the key that types a character: its code point when it is in Latin-1 or is
/// a control the keyboard has a key for, and the Unicode keysym of the others.
pub fn from_char(c: char) -> u32 {
    match c {
        '\n' |
        '\r' => RETURN,
        '\t' => TAB,
        '\x08' => BACKSPACE,
        '\x1b' => ESCAPE,
        '\x7f' => DELETE,
        ' '..='~' |
        '\u{a0}'..='\u{ff}' => u32::from(c),
        _ => 0x0100_0000 + u32::from(c),
    }
}

/// The Backspace key.
pub const BACKSPACE: u32 = 0xFF08;
/// The Tab key.
pub const TAB: u32 = 0xFF09;
/// The Return key, which ends a line.
pub const RETURN: u32 = 0xFF0D;
/// The Pause key.
pub const PAUSE: u32 = 0xFF13;
/// The Scroll Lock key.
pub const SCROLL_LOCK: u32 = 0xFF14;
/// The Escape key.
pub const ESCAPE: u32 = 0xFF1B;
/// The Home key.
pub const HOME: u32 = 0xFF50;
/// The left arrow.
pub const LEFT: u32 = 0xFF51;
/// The up arrow.
pub const UP: u32 = 0xFF52;
/// The right arrow.
pub const RIGHT: u32 = 0xFF53;
/// The down arrow.
pub const DOWN: u32 = 0xFF54;
/// The Page Up key.
pub const PAGE_UP: u32 = 0xFF55;
/// The Page Down key.
pub const PAGE_DOWN: u32 = 0xFF56;
/// The End key.
pub const END: u32 = 0xFF57;
/// The Print Screen key.
pub const PRINT: u32 = 0xFF61;
/// The Insert key.
pub const INSERT: u32 = 0xFF63;
/// The key opening the menu of the context.
pub const MENU: u32 = 0xFF67;
/// The Num Lock key.
pub const NUM_LOCK: u32 = 0xFF7F;
/// The Delete key.
pub const DELETE: u32 = 0xFFFF;

/// The keysym of the function key `n`, from 1 to 35.
pub const fn function(n: u32) -> u32 {
    0xFFBE + n - 1
}

/// The left Shift key.
pub const SHIFT_L: u32 = 0xFFE1;
/// The right Shift key.
pub const SHIFT_R: u32 = 0xFFE2;
/// The left Control key.
pub const CONTROL_L: u32 = 0xFFE3;
/// The right Control key.
pub const CONTROL_R: u32 = 0xFFE4;
/// The Caps Lock key.
pub const CAPS_LOCK: u32 = 0xFFE5;
/// The left Meta key.
pub const META_L: u32 = 0xFFE7;
/// The right Meta key.
pub const META_R: u32 = 0xFFE8;
/// The left Alt key.
pub const ALT_L: u32 = 0xFFE9;
/// The right Alt key.
pub const ALT_R: u32 = 0xFFEA;
/// The left Super key, which is the Windows key.
pub const SUPER_L: u32 = 0xFFEB;
/// The right Super key, which is the Windows key.
pub const SUPER_R: u32 = 0xFFEC;
/// The AltGr key, which selects the third level of a keyboard.
pub const ALT_GRAPH: u32 = 0xFE03;
