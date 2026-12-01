//! Typing into a remote terminal, and reading what it prints.
//!
//! A terminal connection (SSH or telnet) draws its output as images on the display, which
//! cannot be read as text. The terminal of guacd can however be told, with an escape
//! sequence, to redirect its output to a named `pipe` stream, which carries it as plain text:
//! [`capture_line`] builds the line to type for that, and [`type_text`] turns it into keys.

use crate::protocol::{Instruction, keysym};


mod run;

pub use run::capture;


/// The flag of the pipe sequence asking for the output to be sent as it is written, rather
/// than when a buffer is full. Without the flag `1`, nothing is drawn on the display while
/// the pipe is open.
const PIPE_AUTOFLUSH: u32 = 2;


/// Iterate over the instructions typing a text: a press, then a release, of each character.
pub fn type_text(text: &str) -> impl Iterator<Item = Instruction<'static>> + '_ {
    text.chars().flat_map(|c| {
        let keysym = keysym::from_char(c);
        [Instruction::Key { keysym, pressed: true }, Instruction::Key { keysym, pressed: false }]
    })
}

/// Return true if a text can name a pipe: it is typed in a shell, between quotes, and the
/// terminal reads it up to a control character.
pub fn is_pipe_name(name: &str) -> bool {

    /// Return true for a character a pipe name can hold.
    fn is_valid(c: char) -> bool {
        c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')
    }

    !name.is_empty() && name.chars().all(is_valid)

}

/// Build the line to type in a shell to run a command with its output redirected to the
/// pipe of the given name, and the line ended, for it to run. The pipe is closed after
/// the command, whatever its status.
///
/// The name must be one [`is_pipe_name`] accepts, or `None` is returned. The command is
/// shell text that is typed as it is, and is not checked.
pub fn capture_line(name: &str, command: &str) -> Option<String> {

    if !is_pipe_name(name) {
        return None;
    }

    // `printf` writes the sequences of the terminal, which open (482202) and close (482203)
    // the pipe, so the shell is the one telling the terminal where its output goes.
    let mut line = String::with_capacity(command.len() + name.len() + 64);
    line.push_str("printf '\\033]482202;");
    line.push_str(&PIPE_AUTOFLUSH.to_string());
    line.push(';');
    line.push_str(name);
    line.push_str("\\007'; ");
    line.push_str(command);
    line.push_str("; printf '\\033]482203;\\007'\n");
    Some(line)

}
