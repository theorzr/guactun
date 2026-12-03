//! The window showing the picture, and sending the mouse and the keyboard to the server.
//!
//! The window is a GTK one, so that its title bar and its buttons are the ones of the
//! desktop it runs on.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use std::cell::RefCell;
use std::error::Error;
use std::rc::Rc;

use gtk4::gio::{ApplicationFlags, Cancellable, Menu, SimpleAction};
use gtk4::glib::{self, Propagation, SendWeakRef};
use gtk4::cairo::{Filter, Format, ImageSurface};
use gtk4::gdk::{Key, ModifierType};
use gtk4::{ApplicationWindow, Box as Container, Button, DrawingArea, Entry, HeaderBar, Label};
use gtk4::{MenuButton, Orientation, PasswordEntry, Window};
use gtk4::{EventControllerKey, EventControllerMotion, EventControllerScroll};
use gtk4::{EventControllerScrollFlags, GestureClick, PropagationPhase};
use gtk4::prelude::*;
use guactun::protocol::{Instruction, button};
use libadwaita::Application;
use tokio::sync::mpsc::UnboundedSender;

use crate::remote::Outgoing;
use crate::picture::Picture;
use crate::keys::keysym_of;
use crate::tunnel::Bridge;


/// How long the window must keep its size before the server is asked for the same.
const RESIZE_DELAY: Duration = Duration::from_millis(300);

/// The most wheel notches one event is worth.
const MAX_NOTCHES: u32 = 8;

/// How often the time the window takes to draw is told of.
const REPORT_EVERY: Duration = Duration::from_secs(10);

/// How many surfaces are kept to draw the picture on, which is more than GTK holds at once.
const MAX_SURFACES: usize = 4;

/// How dark the picture is painted while the window is locked, out of 1.0.
const LOCKED_DIMMING: f64 = 0.4;

/// What a thread other than the one of the window uses to have the window follow the
/// picture, or close.
pub struct Waker {
    window: SendWeakRef<ApplicationWindow>,
    area: SendWeakRef<DrawingArea>,
    picture: Arc<Mutex<Picture>>,
    /// Where the answers to the dialogs are sent.
    input: UnboundedSender<Outgoing>,
    /// Set while a refresh is waiting for the window, so that a busy server does not queue
    /// one per frame.
    pending: Arc<AtomicBool>,
    /// Whether tunnel mode is on, and where its tunnel wants the remote clipboard delivered.
    bridge: Arc<Bridge>,
}

impl Waker {

    /// Have the window show the picture as it is now.
    pub fn redraw(&self) {

        if self.pending.swap(true, Ordering::SeqCst) {
            return;
        }

        let window = self.window.clone();
        let area = self.area.clone();
        let picture = Arc::clone(&self.picture);
        let input = self.input.clone();
        let pending = Arc::clone(&self.pending);
        let bridge = Arc::clone(&self.bridge);

        glib::idle_add_once(move || {
            pending.store(false, Ordering::SeqCst);
            if let (Some(window), Some(area)) = (window.upgrade(), area.upgrade()) {
                refresh(&window, &area, &picture, &input, &bridge);
            }
        });

    }

    /// Close the window, which ends the program.
    pub fn close(&self) {
        let window = self.window.clone();
        glib::idle_add_once(move || {
            if let Some(window) = window.upgrade() {
                window.close();
            }
        });
    }

}

/// How the picture is placed in the window: centered, and scaled down to fit when it is
/// larger, never scaled up.
#[derive(Debug, Clone, Copy)]
struct Fit {
    scale: f64,
    left: f64,
    top: f64,
}

impl Fit {

    /// Place a picture in a window, as large as it can be with its proportions kept, and at
    /// most as large as it is.
    fn new(window: (i32, i32), picture: (usize, usize)) -> Self {

        let scale = (f64::from(window.0) / picture.0 as f64)
            .min(f64::from(window.1) / picture.1 as f64)
            .min(1.0);

        Self {
            scale,
            left: (f64::from(window.0) - picture.0 as f64 * scale) / 2.0,
            top: (f64::from(window.1) - picture.1 as f64 * scale) / 2.0,
        }

    }

}

/// What the window measures about its drawing, for `--debug` to tell.
struct DrawStats {
    started: Instant,
    frames: u32,
    total: Duration,
    worst: Duration,
}

impl DrawStats {

    fn new() -> Self {
        Self { started: Instant::now(), frames: 0, total: Duration::ZERO, worst: Duration::ZERO }
    }

    /// Note a frame that took the given time to draw, and tell what was measured once enough
    /// time has gone by.
    fn add(&mut self, took: Duration) {

        self.frames += 1;
        self.total += took;
        self.worst = self.worst.max(took);

        let seconds = self.started.elapsed().as_secs_f64();
        if seconds < REPORT_EVERY.as_secs_f64() {
            return;
        }

        let average = self.total.as_secs_f64() * 1000.0 / f64::from(self.frames);
        eprintln!(
            "Drawn {:.0} frames/s, avg {average:.2} ms worst {:.1} ms",
            f64::from(self.frames) / seconds,
            self.worst.as_secs_f64() * 1000.0,
        );

        *self = Self::new();

    }

}

/// The window, and the state of the user's mouse and keyboard.
struct State {
    picture: Arc<Mutex<Picture>>,
    input: UnboundedSender<Outgoing>,
    /// The size of the remote display, which the window is made as large as.
    remote_size: (u32, u32),
    /// Where the pointer is on the remote display, if it is in the window.
    pointer: Option<(i32, i32)>,
    /// Where the picture was last drawn in the window, which the pointer is placed by.
    fit: Fit,
    buttons: u8,
    /// The part of a wheel notch that was scrolled and not yet sent.
    wheel: f64,
    /// The keys held, with the keysym each was pressed as: a key is released as it was
    /// pressed, whatever it would be now, so that none stays held on the server.
    held: Vec<(u32, u32)>,
    /// Whether the clipboard of the user is being read to be sent before a paste, the keys
    /// pressed meanwhile being kept in `deferred` to go after it.
    pasting: bool,
    deferred: Vec<(u32, u32, bool)>,
    /// Counts the changes of size, so that only the last of a burst is sent.
    resizes: u64,
    scratch: Vec<u32>,
    /// The surfaces the picture is drawn on, a few being kept for each frame to find one that
    /// GTK is done with.
    surfaces: Vec<ImageSurface>,
    /// What the drawing is measured with, when asked for.
    draw_stats: Option<DrawStats>,
    /// Whether tunnel mode is on, which locks the mouse and the keyboard out.
    bridge: Arc<Bridge>,
}

impl State {

    fn send(&self, instruction: Instruction<'static>) {
        let _ = self.input.send(Outgoing::Instruction(instruction));
    }

    /// Whether the window is locked, because tunnel mode is on.
    fn locked(&self) -> bool {
        self.bridge.is_active()
    }

    /// Move the pointer to a place of the window, which is a place of the remote display.
    fn point_at(&mut self, x: f64, y: f64) {
        let fit = self.fit;
        self.pointer = Some((((x - fit.left) / fit.scale) as i32, ((y - fit.top) / fit.scale) as i32));
    }

    /// Note that a button went down or up with the pointer at a place of the window, and
    /// tell the server.
    fn click(&mut self, bit: u8, down: bool, x: f64, y: f64) {

        self.point_at(x, y);

        if down {
            self.buttons |= bit;
        } else {
            self.buttons &= !bit;
        }

        self.send_pointer(0);

    }

    fn send_pointer(&self, extra_buttons: u8) {
        if let Some((x, y)) = self.pointer {
            self.send(Instruction::Mouse { x, y, buttons: self.buttons | extra_buttons });
        }
    }

    fn handle_key(&mut self, keysym: u32, keycode: u32, pressed: bool) {

        if self.pasting {
            self.deferred.push((keysym, keycode, pressed));
            return;
        }

        let held = self.held.iter().position(|(code, _)| *code == keycode);

        // A key released is released as it was pressed.
        let keysym = match held {
            Some(position) if !pressed => self.held.remove(position).1,
            Some(position) => self.held[position].1,
            None => keysym,
        };

        if pressed && held.is_none() {
            self.held.push((keycode, keysym));
        }

        self.send(Instruction::Key { keysym, pressed });

    }

    /// Send the text of the clipboard of the user, then the keys that waited for it.
    fn finish_paste(&mut self, text: Option<String>) {

        self.pasting = false;

        if let Some(text) = text {
            let _ = self.input.send(Outgoing::Clipboard(text));
        }

        for (keysym, keycode, pressed) in std::mem::take(&mut self.deferred) {
            self.handle_key(keysym, keycode, pressed);
        }

    }

    /// Release everything held, which is what a window that lost the focus does, since it will
    /// not see the keys be released.
    fn release_all(&mut self) {

        for (_, keysym) in std::mem::take(&mut self.held) {
            self.send(Instruction::Key { keysym, pressed: false });
        }

        if self.buttons != 0 {
            self.buttons = 0;
            self.send_pointer(0);
        }

    }

    /// Send the whole notches of a scroll, `dy` being positive when it goes down.
    fn handle_wheel(&mut self, dy: f64) {

        self.wheel -= dy;

        let notches = (self.wheel.abs().floor() as u32).min(MAX_NOTCHES);
        let wheel = if self.wheel > 0.0 { button::SCROLL_UP } else { button::SCROLL_DOWN };
        self.wheel = self.wheel.fract();

        for _ in 0..notches {
            self.send_pointer(wheel);
            self.send_pointer(0);
        }

    }

    /// Draw the picture, and the pointer, onto the context of the window, centered in it. The
    /// picture is dimmed while the window is locked, so that it is seen to still be live, only
    /// not interactive.
    fn draw(&mut self, context: &gtk4::cairo::Context, width: i32, height: i32) {

        let started = Instant::now();
        self.draw_picture(context, width, height);

        if self.locked() {
            context.set_source_rgba(0.0, 0.0, 0.0, LOCKED_DIMMING);
            let _ = context.paint();
        }

        if let Some(stats) = &mut self.draw_stats {
            stats.add(started.elapsed());
        }

    }

    /// Write the scratch pixels to a surface of the given size that GTK is done with, and
    /// give its index in `surfaces`.
    ///
    /// GTK keeps a reference to the surface it was last given until it has rendered it, and
    /// pixels cannot be written to a surface that is shared: a surface that has been let go
    /// of is reused, and another is made only when there is none.
    fn free_surface(&mut self, width: i32, height: i32, columns: usize) -> Option<usize> {

        self.surfaces.retain(|surface| (surface.width(), surface.height()) == (width, height));

        for (index, surface) in self.surfaces.iter_mut().enumerate() {
            if let Ok(mut data) = surface.data() {
                write_pixels(&mut data, &self.scratch, columns);
                return Some(index);
            }
        }

        let mut surface = ImageSurface::create(Format::Rgb24, width, height).ok()?;
        write_pixels(&mut surface.data().ok()?, &self.scratch, columns);

        if self.surfaces.len() >= MAX_SURFACES {
            self.surfaces.remove(0);
        }

        self.surfaces.push(surface);
        Some(self.surfaces.len() - 1)

    }

    fn draw_picture(&mut self, context: &gtk4::cairo::Context, width: i32, height: i32) {

        context.set_source_rgb(0.0, 0.0, 0.0);
        let _ = context.paint();

        let picture = self.picture.lock().unwrap();
        let (wide, high) = (picture.width as usize, picture.height as usize);

        let (Ok(sw), Ok(sh)) = (i32::try_from(wide), i32::try_from(high)) else { return };

        if wide == 0 || high == 0 {
            return;
        }

        self.scratch.resize(wide * high, 0);
        picture.draw_onto(&mut self.scratch, wide, high);

        // The pointer is drawn where the user's is, and where the server's is until then.
        if let Some((x, y)) = self.pointer.or(picture.server_pointer) {
            picture.draw_cursor_onto(&mut self.scratch, wide, high, x, y);
        }

        drop(picture);

        let Some(index) = self.free_surface(sw, sh, wide) else { return };

        self.fit = Fit::new((width, height), (wide, high));

        let _ = context.save();
        context.translate(self.fit.left, self.fit.top);
        context.scale(self.fit.scale, self.fit.scale);

        if context.set_source_surface(&self.surfaces[index], 0.0, 0.0).is_ok() {
            context.source().set_filter(Filter::Good);
            let _ = context.paint();
        }

        let _ = context.restore();

    }

}

/// Write packed pixels to the data of a surface, whose rows may be longer than the pixels.
fn write_pixels(data: &mut [u8], pixels: &[u32], width: usize) {

    let stride = data.len() / (pixels.len() / width);

    for (row, line) in pixels.chunks_exact(width).enumerate() {
        let target = &mut data[row * stride..row * stride + width * 4];
        for (bytes, pixel) in target.chunks_exact_mut(4).zip(line) {
            bytes.copy_from_slice(&pixel.to_ne_bytes());
        }
    }

}

/// Show what the server sent that the window has not shown yet: the title, the pointer, and
/// the questions to ask the user.
fn refresh(
    window: &ApplicationWindow,
    area: &DrawingArea,
    picture: &Mutex<Picture>,
    input: &UnboundedSender<Outgoing>,
    bridge: &Bridge,
) {

    let mut picture = picture.lock().unwrap();

    let title = match (&picture.ended, &picture.title) {
        (Some(reason), _) => format!("Disconnected: {reason}"),
        (None, Some(name)) => name.clone(),
        (None, None) => "guactun".to_owned(),
    };

    let has_sprite = picture.cursor.width > 0;
    let prompts = std::mem::take(&mut picture.prompts);
    let clipboard = picture.clipboard.take();
    drop(picture);

    window.set_title(Some(&title));

    if let Some(text) = clipboard.and_then(|text| bridge.deliver(text)) {
        window.clipboard().set_text(&text);
    }

    area.set_cursor_from_name(has_sprite.then_some("none"));
    area.queue_draw();

    for names in prompts {
        ask(window, names, input.clone());
    }

}

/// Ask the user for the values of the parameters the server needs, and send them back. A
/// dialog closed without an answer sends nothing.
fn ask(window: &ApplicationWindow, names: Vec<String>, input: UnboundedSender<Outgoing>) {

    let fields = Container::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .margin_top(12)
        .margin_bottom(12)
        .margin_start(12)
        .margin_end(12)
        .build();

    let dialog = Window::builder()
        .transient_for(window)
        .modal(true)
        .title("The server asks for")
        .default_width(360)
        .child(&fields)
        .build();

    // What the user types, read back by the name of the parameter.
    let mut entries: Vec<(String, gtk4::Editable)> = Vec::new();

    for name in names {

        fields.append(&Label::builder().label(&name).xalign(0.0).build());

        // What is secret is not shown as it is typed.
        let secret = ["password", "passphrase", "private-key"].iter().any(|word| name.contains(word));
        let entry: gtk4::Editable = if secret {
            PasswordEntry::builder().show_peek_icon(true).build().upcast()
        } else {
            Entry::new().upcast()
        };

        fields.append(&entry);
        entries.push((name, entry));

    }

    let cancel = Button::with_label("Cancel");
    let accept = Button::builder().label("OK").css_classes(["suggested-action"]).build();
    let buttons = Container::builder().orientation(Orientation::Horizontal).spacing(8).build();
    buttons.append(&Container::builder().hexpand(true).build());
    buttons.append(&cancel);
    buttons.append(&accept);
    fields.append(&buttons);

    let closing = dialog.clone();
    cancel.connect_clicked(move |_| closing.close());

    let closing = dialog.clone();
    accept.connect_clicked(move |_| {
        for (name, entry) in &entries {
            let value = entry.text().to_string();
            let _ = input.send(Outgoing::Argument { name: name.clone(), value });
        }
        closing.close();
    });

    dialog.present();

}

/// Run the application until its last window is closed. `activate` is called once the
/// application started, and opens the first window.
pub fn run(activate: impl FnOnce(&Application) + 'static) -> Result<(), Box<dyn Error>> {

    let application = Application::builder()
        .application_id("fr.guacview")
        .flags(ApplicationFlags::NON_UNIQUE)
        .build();

    let activate = RefCell::new(Some(activate));

    application.connect_activate(move |application| {
        if let Some(activate) = activate.borrow_mut().take() {
            activate(application);
        }
    });

    let code = application.run_with_args(&["guacview"]);
    if code != glib::ExitCode::SUCCESS {
        return Err("The window could not be opened".into());
    }

    Ok(())

}

/// Create the window of a connection, and connect the mouse and the keyboard to the server.
/// `start` is called once the window exists, and is given what wakes it; the connection is to
/// be driven by a thread of its own.
pub fn open(
    application: &Application,
    picture: Arc<Mutex<Picture>>,
    input: UnboundedSender<Outgoing>,
    remote_size: (u32, u32),
    debug: bool,
    tun_name: String,
    start: impl FnOnce(Waker),
) {

    let (width, height) = remote_size;
    let bridge = Arc::new(Bridge::new());

    let area = DrawingArea::builder()
        .hexpand(true)
        .vexpand(true)
        .focusable(true)
        .build();

    let header = HeaderBar::new();
    let menu_button = MenuButton::builder().icon_name("open-menu-symbolic").build();
    let menu = Menu::new();
    menu.append(Some("Tunnel mode"), Some("win.tunnel-mode"));
    menu_button.set_menu_model(Some(&menu));
    header.pack_end(&menu_button);

    let window = ApplicationWindow::builder()
        .application(application)
        .title("guactun")
        .default_width(width as i32)
        .default_height(height as i32)
        .child(&area)
        .build();

    window.set_titlebar(Some(&header));

    let state = State {
        picture: Arc::clone(&picture),
        input,
        remote_size,
        pointer: None,
        fit: Fit { scale: 1.0, left: 0.0, top: 0.0 },
        buttons: 0,
        wheel: 0.0,
        held: Vec::new(),
        pasting: false,
        deferred: Vec::new(),
        resizes: 0,
        scratch: Vec::new(),
        surfaces: Vec::new(),
        draw_stats: debug.then(DrawStats::new),
        bridge: Arc::clone(&bridge),
    };

    let state = Rc::new(RefCell::new(state));

    let drawn = Rc::clone(&state);
    area.set_draw_func(move |_, context, width, height| {
        drawn.borrow_mut().draw(context, width, height);
    });

    watch_size(&area, &state);
    connect_mouse(&area, &state);
    connect_keyboard(&window, &area, &state);

    let tunnel_mode = SimpleAction::new_stateful("tunnel-mode", None, &false.to_variant());
    let tunnel_bridge = Arc::clone(&bridge);
    let tunnel_input = state.borrow().input.clone();
    let tunnel_area = area.clone();
    tunnel_mode.connect_activate(move |action, _| {

        let was_on = action.state().and_then(|state| state.get::<bool>()).unwrap_or(false);
        action.set_state(&(!was_on).to_variant());

        if was_on {
            tunnel_bridge.stop();
        } else {
            tunnel_bridge.start(tun_name.clone(), tunnel_input.clone(), debug);
        }

        tunnel_area.queue_draw();

    });
    window.add_action(&tunnel_mode);

    window.present();
    area.grab_focus();

    let waker = Waker {
        window: window.downgrade().into(),
        area: area.downgrade().into(),
        picture,
        input: state.borrow().input.clone(),
        pending: Arc::new(AtomicBool::new(false)),
        bridge,
    };

    start(waker);

}

/// Ask the server for the size the area keeps, once it has kept it for a while.
fn watch_size(area: &DrawingArea, state: &Rc<RefCell<State>>) {

    let state = Rc::clone(state);

    area.connect_resize(move |_, width, height| {

        let wanted = (width as u32, height as u32);
        let generation = {
            let mut state = state.borrow_mut();
            state.resizes += 1;
            state.resizes
        };

        if wanted.0 == 0 || wanted.1 == 0 {
            return;
        }

        let state = Rc::clone(&state);
        glib::timeout_add_local_once(RESIZE_DELAY, move || {
            let mut state = state.borrow_mut();
            if state.resizes == generation && state.remote_size != wanted {
                state.remote_size = wanted;
                eprintln!("Asking the server for {}x{}", wanted.0, wanted.1);
                state.send(Instruction::Resize { width: wanted.0, height: wanted.1 });
            }
        });

    });

}

/// Send the motion, the buttons and the wheel of the mouse over the area to the server.
fn connect_mouse(area: &DrawingArea, state: &Rc<RefCell<State>>) {

    let motion = EventControllerMotion::new();

    let moved = Rc::clone(state);
    let moved_area = area.clone();
    motion.connect_motion(move |_, x, y| {
        let mut state = moved.borrow_mut();
        if state.locked() {
            return;
        }
        state.point_at(x, y);
        state.send_pointer(0);
        moved_area.queue_draw();
    });

    let left = Rc::clone(state);
    motion.connect_leave(move |_| left.borrow_mut().pointer = None);
    area.add_controller(motion);

    let clicks = GestureClick::builder().button(0).build();

    let pressed = Rc::clone(state);
    clicks.connect_pressed(move |gesture, _, x, y| {
        let mut state = pressed.borrow_mut();
        if state.locked() {
            return;
        }
        if let Some(bit) = button_bit(gesture.current_button()) {
            state.click(bit, true, x, y);
        }
    });

    let released = Rc::clone(state);
    clicks.connect_released(move |gesture, _, x, y| {
        let mut state = released.borrow_mut();
        if state.locked() {
            return;
        }
        if let Some(bit) = button_bit(gesture.current_button()) {
            state.click(bit, false, x, y);
        }
    });

    area.add_controller(clicks);

    let scroll = EventControllerScroll::new(EventControllerScrollFlags::VERTICAL);

    let scrolled = Rc::clone(state);
    scroll.connect_scroll(move |_, _, dy| {
        let mut state = scrolled.borrow_mut();
        if !state.locked() {
            state.handle_wheel(dy);
        }
        Propagation::Stop
    });

    area.add_controller(scroll);

}

/// Send the keys pressed in the window to the server, and release them when it loses the
/// focus.
fn connect_keyboard(window: &ApplicationWindow, area: &DrawingArea, state: &Rc<RefCell<State>>) {

    // The keys are taken before the window can use them as shortcuts.
    let keys = EventControllerKey::new();
    keys.set_propagation_phase(PropagationPhase::Capture);

    let key_down = Rc::clone(state);
    let paste_area = area.clone();
    keys.connect_key_pressed(move |_, key, keycode, modifiers| {

        if key_down.borrow().locked() {
            return Propagation::Proceed;
        }

        let Some(keysym) = keysym_of(key) else { return Propagation::Proceed };
        let is_paste = modifiers.contains(ModifierType::CONTROL_MASK) && matches!(key, Key::v | Key::V);

        // The text of the user is given to the remote desktop only when they paste: the
        // key goes after it, so that what is pasted is that text.
        if is_paste && !key_down.borrow().pasting {

            key_down.borrow_mut().pasting = true;

            let state = Rc::clone(&key_down);
            paste_area.clipboard().read_text_async(None::<&Cancellable>, move |result| {
                let text = result.ok().flatten().map(|text| text.to_string());
                state.borrow_mut().finish_paste(text.filter(|text| !text.is_empty()));
            });

        }

        key_down.borrow_mut().handle_key(keysym, keycode, true);
        Propagation::Stop

    });

    let key_up = Rc::clone(state);
    keys.connect_key_released(move |_, key, keycode, _| {
        let mut state = key_up.borrow_mut();
        if state.locked() {
            return;
        }
        if let Some(keysym) = keysym_of(key) {
            state.handle_key(keysym, keycode, false);
        }
    });

    window.add_controller(keys);

    let focus = Rc::clone(state);
    window.connect_is_active_notify(move |window| {
        if !window.is_active() {
            focus.borrow_mut().release_all();
        }
    });

}

/// The bit of the protocol for a button of the mouse, `None` for one it has no use for.
fn button_bit(which: u32) -> Option<u8> {
    match which {
        1 => Some(button::LEFT),
        2 => Some(button::MIDDLE),
        3 => Some(button::RIGHT),
        _ => None,
    }
}
