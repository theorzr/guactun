//! The window listing the connections of the user, in the groups the server keeps them in,
//! to pick the one to open.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::{ApplicationWindow, Box as Row, Button, Label, ListBox, ListBoxRow, Orientation};
use gtk4::{PolicyType, ScrolledWindow, SearchEntry, SelectionMode, SpinButton};
use gtk4::prelude::*;
use guactun::client::{Connection, Group, GroupKind, Tree};
use libadwaita::Application;


/// The smallest and the largest side, in pixels, the display of a connection can be given.
const SIDES: (f64, f64) = (200.0, 16384.0);

/// How far, in pixels, each level of groups is indented.
const INDENT: i32 = 20;

/// The sign before the name of a group that shows what is in it, and of one that does not.
const OPEN_SIGN: &str = "▾";
const CLOSED_SIGN: &str = "▸";

/// What a row of the list is.
enum Kind {
    /// A group, which a click opens or closes.
    Group,
    Connection(Connection),
}

/// A row of the list, kept in the order the rows are in.
struct Node {
    kind: Kind,
    /// The index of the group the row is in, which always comes before it.
    parent: Option<usize>,
    /// What the search is looked for in, lowercase: for a connection, its identifier, its
    /// name, its protocol and the names of the groups it is in.
    haystack: String,
    /// The sign of a group.
    sign: Option<Label>,
    /// Whether a group has no connection in it, nor in the groups inside it.
    empty: bool,
}

/// What is listed, and which of it is open or shown.
struct Listing {
    nodes: Vec<Node>,
    /// Whether a group is open, which shows what is in it. The value is of no use for rows
    /// that are not groups.
    open: Vec<bool>,
    shown: Vec<bool>,
}

impl Listing {

    /// Decide which rows are shown for a search: without one, those in groups that are all
    /// open; with one, the connections that match, and the groups they are in.
    fn update(&mut self, query: &str) {

        for index in 0..self.nodes.len() {
            let node = &self.nodes[index];
            self.shown[index] = if query.is_empty() {
                node.parent.is_none_or(|parent| self.shown[parent] && self.open[parent])
            } else {
                matches!(node.kind, Kind::Connection(_)) && node.haystack.contains(query)
            };
        }

        if query.is_empty() {
            return;
        }

        for index in (0..self.nodes.len()).rev() {
            if let (true, Some(parent)) = (self.shown[index], self.nodes[index].parent) {
                self.shown[parent] = true;
            }
        }

    }

    /// Open or close a group, and show it by its sign.
    fn toggle(&mut self, index: usize) {
        self.open[index] = !self.open[index];
        if let Some(sign) = &self.nodes[index].sign {
            sign.set_label(if self.open[index] { OPEN_SIGN } else { CLOSED_SIGN });
        }
    }

}

/// Open the window listing the connections of the trees. `choose` is called with the
/// connection picked and the size asked for, once, and the window is closed after it.
pub fn open(
    application: &Application,
    trees: &[Tree],
    size: (u32, u32),
    choose: impl Fn(&Connection, (u32, u32)) + 'static,
) {

    let search = SearchEntry::builder().placeholder_text("Search a connection").build();
    let list = ListBox::builder().selection_mode(SelectionMode::Browse).build();

    let mut listing = Listing { nodes: Vec::new(), open: Vec::new(), shown: Vec::new() };
    let mut rows = Vec::new();

    // The data sources are not told apart: what they hold is listed together.
    let mut merged = Group {
        identifier: "ROOT".to_owned(),
        name: "ROOT".to_owned(),
        kind: GroupKind::Organizational,
        groups: Vec::new(),
        connections: Vec::new(),
    };

    for tree in trees {
        merged.groups.extend(tree.root.groups.iter().cloned());
        merged.connections.extend(tree.root.connections.iter().cloned());
    }

    add_group(&mut listing, &mut rows, &merged, None, 0, "");

    for (index, row) in rows.iter().enumerate() {
        list.append(row);

        // A group with no connection in it cannot be picked, nor opened.
        if listing.nodes[index].empty {
            if let Some(row) = list.row_at_index(index as i32) {
                row.set_sensitive(false);
            }
        }
    }

    listing.update("");
    let listing = Rc::new(RefCell::new(listing));

    let filter = Rc::clone(&listing);
    list.set_filter_func(move |row| {
        let index = usize::try_from(row.index()).ok();
        index.is_some_and(|index| filter.borrow().shown[index])
    });

    let scrolled = ScrolledWindow::builder()
        .child(&list)
        .hscrollbar_policy(PolicyType::Never)
        .vexpand(true)
        .build();

    let width = SpinButton::with_range(SIDES.0, SIDES.1, 10.0);
    let height = SpinButton::with_range(SIDES.0, SIDES.1, 10.0);
    width.set_value(f64::from(size.0));
    height.set_value(f64::from(size.1));

    let open_button = Button::builder().label("Open").css_classes(["suggested-action"]).build();

    let controls = Row::builder().orientation(Orientation::Horizontal).spacing(8).build();
    controls.append(&Label::new(Some("Size")));
    controls.append(&width);
    controls.append(&Label::new(Some("×")));
    controls.append(&height);
    controls.append(&Row::builder().hexpand(true).build());
    controls.append(&open_button);

    let content = Row::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .margin_top(8)
        .margin_bottom(8)
        .margin_start(8)
        .margin_end(8)
        .build();

    content.append(&search);
    content.append(&scrolled);
    content.append(&controls);

    let window = ApplicationWindow::builder()
        .application(application)
        .title("Connections")
        .default_width(560)
        .default_height(520)
        .child(&content)
        .build();

    // The first connection the search leaves is selected, so that Enter opens it.
    let searched = Rc::clone(&listing);
    let filtered = list.clone();
    search.connect_search_changed(move |search| {
        searched.borrow_mut().update(&search.text().to_lowercase());
        filtered.invalidate_filter();
        select_first_connection(&filtered, &searched.borrow());
    });

    let done = Rc::new(Cell::new(false));

    let open_row = {
        let (listing, list, window) = (Rc::clone(&listing), list.clone(), window.clone());
        let (search, width, height) = (search.clone(), width, height);

        Rc::new(move |row: Option<ListBoxRow>| {

            let row = row.or_else(|| list.selected_row());
            let Some(index) = row.and_then(|row| usize::try_from(row.index()).ok()) else {
                return;
            };

            // A group is opened or closed, a connection is opened.
            let mut listing = listing.borrow_mut();
            let Kind::Connection(connection) = &listing.nodes[index].kind else {

                // While a search shows what matches, the groups are not opened nor closed.
                let query = search.text().to_lowercase();
                if query.is_empty() {
                    listing.toggle(index);
                    listing.update(&query);
                    drop(listing);
                    list.invalidate_filter();
                }

                return;
            };

            if done.replace(true) {
                return;
            }

            let size = (width.value_as_int() as u32, height.value_as_int() as u32);
            choose(connection, size);
            drop(listing);
            window.close();

        })
    };

    let activated = Rc::clone(&open_row);
    list.connect_row_activated(move |_, row| activated(Some(row.clone())));

    let entered = Rc::clone(&open_row);
    search.connect_activate(move |_| entered(None));

    let clicked = Rc::clone(&open_row);
    open_button.connect_clicked(move |_| clicked(None));

    select_first_connection(&list, &listing.borrow());
    window.present();
    search.grab_focus();

}

/// Add the rows of a group: its groups, then the connections it holds, each sorted by name.
/// `path` is the names of the groups it is in, which the search looks in too. Return whether
/// there is a connection in the group, or in the groups inside it.
fn add_group(
    listing: &mut Listing,
    rows: &mut Vec<Row>,
    group: &Group,
    parent: Option<usize>,
    depth: i32,
    path: &str,
) -> bool {

    let mut groups: Vec<&Group> = group.groups.iter().collect();
    groups.sort_by(|a, b| a.name.cmp(&b.name));

    let mut holds = !group.connections.is_empty();

    for group in groups {
        let name = if group.kind == GroupKind::Balancing {
            format!("{} (balancing)", group.name)
        } else {
            group.name.clone()
        };

        let index = add_node(listing, rows, Kind::Group, &name, parent, depth);
        let path = format!("{path} {}", group.name.to_lowercase());
        let inside = add_group(listing, rows, group, Some(index), depth + 1, &path);

        listing.nodes[index].empty = !inside;
        holds |= inside;
    }

    let mut connections: Vec<&Connection> = group.connections.iter().collect();
    connections.sort_by(|a, b| a.name.cmp(&b.name));

    for connection in connections {
        let text = format!(
            "{} {} {}{path}",
            connection.identifier, connection.name, connection.protocol,
        );
        let kind = Kind::Connection(connection.clone());
        let index = add_node(listing, rows, kind, &connection.name, parent, depth);
        listing.nodes[index].haystack = text.to_lowercase();
    }

    holds

}

/// Add a row to what is listed, and return its index.
fn add_node(
    listing: &mut Listing,
    rows: &mut Vec<Row>,
    kind: Kind,
    name: &str,
    parent: Option<usize>,
    depth: i32,
) -> usize {

    let row = Row::builder()
        .orientation(Orientation::Horizontal)
        .spacing(12)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(8 + depth * INDENT)
        .margin_end(8)
        .build();

    let label = Label::builder().width_chars(5).xalign(0.0).css_classes(["dim-label"]).build();
    let name = Label::builder().label(name).xalign(0.0).hexpand(true).build();
    row.append(&label);
    row.append(&name);

    let mut sign = None;

    match &kind {
        Kind::Group => {
            label.set_label(OPEN_SIGN);
            name.add_css_class("heading");
            sign = Some(label);
        }
        Kind::Connection(connection) => {
            label.set_label(&connection.identifier);
            row.append(&Label::builder().label(&connection.protocol).xalign(1.0).build());
        }
    }

    // A group starts closed.
    if let Some(sign) = &sign {
        sign.set_label(CLOSED_SIGN);
    }

    let haystack = String::new();
    listing.nodes.push(Node { kind, parent, haystack, sign, empty: false });
    listing.open.push(false);
    listing.shown.push(false);
    rows.push(row);

    listing.nodes.len() - 1

}

/// Select the first connection the list shows, if there is one.
fn select_first_connection(list: &ListBox, listing: &Listing) {

    let first = listing.nodes.iter().enumerate().position(|(index, node)| {
        listing.shown[index] && matches!(node.kind, Kind::Connection(_))
    });

    let row = first.and_then(|index| list.row_at_index(index as i32));
    if let Some(row) = row {
        list.select_row(Some(&row));
    }

}
