//! The keys of the window, as the X11 keysyms the protocol knows them by.

use gtk4::gdk::Key;
use gtk4::glib::translate::IntoGlib;
use guactun::protocol::keysym;


/// The keysym GDK gives to a key that has none.
const VOID_SYMBOL: u32 = 0xFF_FFFF;

/// The keysym GDK gives to Tab when Shift is held.
const ISO_LEFT_TAB: u32 = 0xFE20;

/// Return the keysym of a key, or `None` for one the remote desktop has no use for. GDK
/// names keys by their X11 keysym, so it is nearly the value itself.
pub fn keysym_of(key: Key) -> Option<u32> {
    match key.into_glib() {
        0 |
        VOID_SYMBOL => None,
        ISO_LEFT_TAB => Some(keysym::TAB),
        raw => Some(raw),
    }
}
