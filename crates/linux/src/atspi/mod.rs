//! Screen readers for the windows the app draws itself on Linux (item 912): one AT-SPI2 layer, shared by the engine
//! window, the key-term panel, the pill with its rename field, and the pill's menu. AT-SPI2 is the D-Bus protocol
//! every Linux screen reader reads (Orca, the GNOME one, through libatspi); GTK and Qt speak it for their own widgets,
//! and these windows are one pixel buffer each, so they speak it here.
//!
//! THE SHAPE. A window describes itself as a [`Tree`] of [`Obj`]s: role, name, description, states, place, actions,
//! a progress bar's value, an editable field's text and caret. It hands a new tree to [`Bridge::set`] after every
//! change, and the bridge compares it with the last one and sends the events a screen reader follows (focus, state,
//! name, value, text, children). Calls from the screen reader are answered from the last tree; the ones that act
//! (press, focus, edit) come back to the window as [`Request`]s from [`Bridge::pump`], so the window's own code does
//! what a key or a click does. No thread: the bridge's sockets join the window's own `poll` ([`Bridge::fds`]).
//!
//! WHAT IT COSTS WITHOUT A SCREEN READER (memory first). Nothing is connected to the accessibility bus until one is
//! wanted: the bridge keeps one session-bus connection that only listens for two things, the accessibility bus
//! appearing (`NameOwnerChanged` for `org.a11y.Bus`, which it never starts itself: no call that could activate it is
//! made while it has no owner) and the bus's `org.a11y.Status` (`IsEnabled`, `ScreenReaderEnabled`) changing. When
//! either is true it connects, registers (`org.a11y.atspi.Socket.Embed` on the registry) and serves; when both turn
//! false it drops that connection, and with it every buffer. A screen reader started later is found the same way.
//!
//! WHAT IT NEVER DOES. It never moves the X input focus (a window that never takes it, the pill and its menu, refuses
//! `GrabFocus`), and it never announces dictated text: announcements are the window's own short sentences
//! ([`Bridge::announce`]), and a node that shows a transcript is only read when the person moves to it.
//!
//! The constants are at-spi2-core's (`atspi/atspi-constants.h`, checked 2026-12-25).

use std::collections::HashMap;

/// `ATSPI_ROLE_*`.
pub mod role {
    pub const APPLICATION: u32 = 75;
    pub const FRAME: u32 = 23;
    pub const WINDOW: u32 = 69;
    pub const DIALOG: u32 = 16;
    pub const HEADING: u32 = 83;
    pub const LABEL: u32 = 29;
    pub const STATIC: u32 = 116;
    pub const PANEL: u32 = 39;
    pub const GROUPING: u32 = 99;
    pub const RADIO_BUTTON: u32 = 44;
    pub const PUSH_BUTTON: u32 = 43;
    pub const TOGGLE_BUTTON: u32 = 62;
    pub const PROGRESS_BAR: u32 = 42;
    pub const STATUS_BAR: u32 = 54;
    pub const NOTIFICATION: u32 = 101;
    pub const ENTRY: u32 = 79;
    pub const POPUP_MENU: u32 = 41;
    pub const MENU: u32 = 33;
    pub const MENU_ITEM: u32 = 35;
    pub const RADIO_MENU_ITEM: u32 = 45;
    pub const CHECK_MENU_ITEM: u32 = 8;
    pub const SEPARATOR: u32 = 50;
    pub const TABLE: u32 = 55;
    pub const TABLE_ROW: u32 = 90;
    pub const TABLE_CELL: u32 = 56;
    pub const TABLE_COLUMN_HEADER: u32 = 57;
    pub const COMBO_BOX: u32 = 11;
    pub const LIST: u32 = 31;
    pub const LIST_ITEM: u32 = 32;

    /// The name a screen reader logs for a role (at-spi2-core's `atspi_role_get_name` spelling: 2.60 says "button").
    pub fn name(r: u32) -> &'static str {
        match r {
            APPLICATION => "application",
            FRAME => "frame",
            WINDOW => "window",
            DIALOG => "dialog",
            HEADING => "heading",
            LABEL => "label",
            STATIC => "static",
            PANEL => "panel",
            GROUPING => "grouping",
            RADIO_BUTTON => "radio button",
            PUSH_BUTTON => "button",
            TOGGLE_BUTTON => "toggle button",
            PROGRESS_BAR => "progress bar",
            STATUS_BAR => "status bar",
            NOTIFICATION => "notification",
            ENTRY => "entry",
            POPUP_MENU => "popup menu",
            MENU => "menu",
            MENU_ITEM => "menu item",
            RADIO_MENU_ITEM => "radio menu item",
            CHECK_MENU_ITEM => "check menu item",
            SEPARATOR => "separator",
            TABLE => "table",
            TABLE_ROW => "table row",
            TABLE_CELL => "table cell",
            TABLE_COLUMN_HEADER => "table column header",
            COMBO_BOX => "combo box",
            LIST => "list",
            LIST_ITEM => "list item",
            _ => "unknown",
        }
    }
}

/// `ATSPI_STATE_*`, as bit numbers of [`Obj::states`].
pub mod state {
    pub const ACTIVE: u32 = 1;
    pub const BUSY: u32 = 3;
    pub const CHECKED: u32 = 4;
    pub const EDITABLE: u32 = 7;
    pub const ENABLED: u32 = 8;
    pub const EXPANDABLE: u32 = 9;
    pub const EXPANDED: u32 = 10;
    pub const FOCUSABLE: u32 = 11;
    pub const FOCUSED: u32 = 12;
    pub const MODAL: u32 = 16;
    pub const MULTI_LINE: u32 = 17;
    pub const SELECTABLE: u32 = 22;
    pub const SELECTED: u32 = 23;
    pub const SENSITIVE: u32 = 24;
    pub const SHOWING: u32 = 25;
    pub const SINGLE_LINE: u32 = 26;
    pub const TRANSIENT: u32 = 28;
    pub const VISIBLE: u32 = 30;
    pub const SELECTABLE_TEXT: u32 = 38;
    pub const IS_DEFAULT: u32 = 39;
    pub const CHECKABLE: u32 = 41;
    pub const HAS_POPUP: u32 = 42;
    pub const READ_ONLY: u32 = 43;

    /// The name a screen reader logs for a state (at-spi2-core's spelling), for the change events.
    pub fn name(s: u32) -> &'static str {
        match s {
            ACTIVE => "active",
            BUSY => "busy",
            CHECKED => "checked",
            EDITABLE => "editable",
            ENABLED => "enabled",
            EXPANDABLE => "expandable",
            EXPANDED => "expanded",
            FOCUSABLE => "focusable",
            FOCUSED => "focused",
            MODAL => "modal",
            MULTI_LINE => "multi-line",
            SELECTABLE => "selectable",
            SELECTED => "selected",
            SENSITIVE => "sensitive",
            SHOWING => "showing",
            SINGLE_LINE => "single-line",
            TRANSIENT => "transient",
            VISIBLE => "visible",
            SELECTABLE_TEXT => "selectable-text",
            IS_DEFAULT => "is-default",
            CHECKABLE => "checkable",
            HAS_POPUP => "has-popup",
            READ_ONLY => "read-only",
            _ => "",
        }
    }

    pub const fn bit(s: u32) -> u64 {
        1 << s
    }
}

/// An editable or readable text: the field's characters, the caret and a selection, in characters (AT-SPI's offsets
/// count characters, not bytes).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Text {
    pub content: String,
    pub caret: usize,
    /// Start and end, start < end.
    pub selection: Option<(usize, usize)>,
    pub editable: bool,
}

/// One accessible object of a window.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Obj {
    /// Stable within its window across trees (`"button:Download"`, `"size:0"`): the bridge keys object paths, and the
    /// changes it reports, on it.
    pub key: String,
    pub role: u32,
    pub name: String,
    pub description: String,
    /// Bits of [`state`].
    pub states: u64,
    /// Indices in the tree.
    pub children: Vec<usize>,
    pub parent: Option<usize>,
    /// x, y, width, height in the window, pixels.
    pub rect: Option<(i32, i32, i32, i32)>,
    /// Action names, in order ("click", "press", "activate").
    pub actions: Vec<&'static str>,
    /// A progress bar: minimum, maximum, current; and the value in words.
    pub value: Option<(f64, f64, f64)>,
    pub value_text: String,
    pub text: Option<Text>,
    pub attributes: Vec<(&'static str, String)>,
    /// Labelled-by relations, as indices.
    pub labelled_by: Vec<usize>,
}

impl Obj {
    pub fn new(key: impl Into<String>, role: u32, name: impl Into<String>) -> Obj {
        Obj { key: key.into(), role, name: name.into(), states: state::bit(state::ENABLED) | state::bit(state::SENSITIVE) | state::bit(state::VISIBLE) | state::bit(state::SHOWING), ..Obj::default() }
    }

    pub fn has(&self, s: u32) -> bool {
        self.states & state::bit(s) != 0
    }

    pub fn set(&mut self, s: u32, on: bool) -> &mut Obj {
        if on {
            self.states |= state::bit(s);
        } else {
            self.states &= !state::bit(s);
        }
        self
    }

    /// The interfaces it answers, as a screen reader asks for them.
    pub fn interfaces(&self) -> Vec<&'static str> {
        let mut v = vec![ACCESSIBLE];
        if self.rect.is_some() {
            v.push(COMPONENT);
        }
        if !self.actions.is_empty() {
            v.push(ACTION);
        }
        if self.value.is_some() {
            v.push(VALUE);
        }
        if let Some(t) = &self.text {
            v.push(TEXT);
            if t.editable {
                v.push(EDITABLE_TEXT);
            }
        }
        v
    }
}

/// One window's objects: index 0 is the window itself (FRAME, WINDOW or POPUP_MENU), its parent the application.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Tree {
    pub objs: Vec<Obj>,
    /// The window's top-left corner on the screen (X's root coordinates; 0,0 when unknown, as under Wayland).
    pub origin: (i32, i32),
    /// The object with the keyboard focus inside the window, if any.
    pub focus: Option<usize>,
    /// The window is the active one (it has the keyboard: X focus or a grab).
    pub active: bool,
}

impl Tree {
    /// A tree holding the window object only.
    pub fn new(key: &str, role: u32, name: &str, rect: (i32, i32, i32, i32)) -> Tree {
        let mut w = Obj::new(key, role, name);
        w.rect = Some(rect);
        Tree { objs: vec![w], origin: (rect.0, rect.1), focus: None, active: false }
    }

    /// Adds `o` under `parent` and returns its index.
    pub fn push(&mut self, parent: usize, mut o: Obj) -> usize {
        let i = self.objs.len();
        o.parent = Some(parent);
        self.objs.push(o);
        self.objs[parent].children.push(i);
        i
    }

    pub fn find(&self, key: &str) -> Option<usize> {
        self.objs.iter().position(|o| o.key == key)
    }

    /// The deepest object whose rectangle holds the window point (x, y), else the window.
    pub fn at(&self, x: i32, y: i32) -> usize {
        let mut cur = 0;
        loop {
            let next = self.objs[cur].children.iter().rev().copied().find(|&c| self.objs[c].rect.is_some_and(|(rx, ry, rw, rh)| x >= rx && y >= ry && x < rx + rw && y < ry + rh));
            match next {
                Some(c) => cur = c,
                None => return cur,
            }
        }
    }

    /// Every object's line for a dump: depth, role, name, description, states, value and text, the way a screen
    /// reader client prints them (the tests compare this with what the client reads back).
    pub fn lines(&self) -> Vec<String> {
        let mut out = vec![];
        fn walk(t: &Tree, i: usize, depth: usize, out: &mut Vec<String>) {
            let o = &t.objs[i];
            // As GetState answers: the focus and the active window are the tree's, not the object's own bits.
            let mut bits = o.states;
            if t.focus == Some(i) {
                bits |= state::bit(state::FOCUSED);
            }
            if i == 0 && t.active {
                bits |= state::bit(state::ACTIVE);
            }
            let states: Vec<&str> = (0..44).filter(|s| bits & state::bit(*s) != 0).map(state::name).filter(|n| !n.is_empty()).collect();
            let mut l = format!("{}{} {:?}", "  ".repeat(depth), role::name(o.role), o.name);
            if !o.description.is_empty() {
                l += &format!(" desc={:?}", o.description);
            }
            l += &format!(" [{}]", states.join(","));
            if let Some((_, max, cur)) = o.value {
                l += &format!(" value={cur}/{max}");
            }
            if let Some(tx) = &o.text {
                l += &format!(" text={:?} caret={}", tx.content, tx.caret);
            }
            if !o.actions.is_empty() {
                l += &format!(" actions={}", o.actions.join(","));
            }
            out.push(l);
            for &c in &o.children {
                walk(t, c, depth + 1, out);
            }
        }
        if !self.objs.is_empty() {
            walk(self, 0, 0, &mut out);
        }
        out
    }
}

/// What the screen reader asked a window to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// `Action.DoAction`: the object's action at this index.
    Act { window: u32, key: String, action: usize },
    /// `Component.GrabFocus`, for a window that takes the keyboard.
    Focus { window: u32, key: String },
    /// `EditableText`: the field's new text and caret (characters).
    SetText { window: u32, key: String, text: String, caret: usize },
    /// `Text.SetCaretOffset` / `SetSelection`.
    Caret { window: u32, key: String, caret: usize, selection: Option<(usize, usize)> },
}

pub const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
pub const APPLICATION: &str = "org.a11y.atspi.Application";
pub const COMPONENT: &str = "org.a11y.atspi.Component";
pub const ACTION: &str = "org.a11y.atspi.Action";
pub const VALUE: &str = "org.a11y.atspi.Value";
pub const TEXT: &str = "org.a11y.atspi.Text";
pub const EDITABLE_TEXT: &str = "org.a11y.atspi.EditableText";

/// Character offsets of the word around `at` (letters and digits; other characters are words of one).
pub fn word_at(chars: &[char], at: usize) -> (usize, usize) {
    if chars.is_empty() {
        return (0, 0);
    }
    let at = at.min(chars.len() - 1);
    let w = |c: char| c.is_alphanumeric();
    if !w(chars[at]) {
        return (at, at + 1);
    }
    let mut s = at;
    while s > 0 && w(chars[s - 1]) {
        s -= 1;
    }
    let mut e = at;
    while e < chars.len() && w(chars[e]) {
        e += 1;
    }
    (s, e)
}

/// Every change a screen reader is told about when `old` becomes `new` (one window), as (key, event) pairs for the
/// bridge to send; platform-free so the rules are tested anywhere.
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    /// The window appeared or went (children-changed on the application, window create/destroy).
    WindowAdded,
    WindowRemoved,
    /// The window became the active one, or stopped being it.
    Activate(bool),
    /// state-changed:<name> on the object.
    State { key: String, state: u32, on: bool },
    /// property-change:accessible-name / -description / -value.
    Name { key: String, name: String },
    Description { key: String, description: String },
    Value { key: String, value: f64 },
    /// An object's children changed (added or removed), on the parent.
    Children { key: String },
    /// text-changed:delete then :insert, and text-caret-moved.
    TextDeleted { key: String, at: usize, text: String },
    TextInserted { key: String, at: usize, text: String },
    Caret { key: String, at: usize },
}

/// The states whose change a screen reader is told about.
const WATCHED: [u32; 10] = [state::FOCUSED, state::CHECKED, state::SELECTED, state::SENSITIVE, state::ENABLED, state::SHOWING, state::EXPANDED, state::BUSY, state::ACTIVE, state::IS_DEFAULT];

pub fn diff(old: Option<&Tree>, new: Option<&Tree>) -> Vec<Change> {
    let mut out = vec![];
    match (old, new) {
        (None, Some(n)) => {
            out.push(Change::WindowAdded);
            if n.active {
                out.push(Change::Activate(true));
            }
            if let Some(f) = n.focus {
                out.push(Change::State { key: n.objs[f].key.clone(), state: state::FOCUSED, on: true });
            }
        }
        (Some(o), None) => {
            // A window that held the keyboard deactivates before it goes, as toolkits' windows do: Orca clears its
            // focus on the active window's deactivation and ignores window:destroy, so it does not stay on an object
            // that is gone when the person's own window does not announce itself again (GTK's does, when the grab
            // ends).
            if o.active {
                out.push(Change::Activate(false));
            }
            out.push(Change::WindowRemoved);
        }
        (Some(o), Some(n)) => {
            if o.active != n.active && !n.active {
                out.push(Change::Activate(false));
            }
            let old: HashMap<&str, &Obj> = o.objs.iter().map(|x| (x.key.as_str(), x)).collect();
            let kids = |t: &Tree, x: &Obj| x.children.iter().map(|&c| t.objs[c].key.clone()).collect::<Vec<_>>();
            for x in &n.objs {
                let Some(p) = old.get(x.key.as_str()) else { continue };
                if kids(o, p) != kids(n, x) {
                    out.push(Change::Children { key: x.key.clone() });
                }
                if p.name != x.name {
                    out.push(Change::Name { key: x.key.clone(), name: x.name.clone() });
                }
                if p.description != x.description {
                    out.push(Change::Description { key: x.key.clone(), description: x.description.clone() });
                }
                if let (Some((_, _, a)), Some((_, _, b))) = (p.value, x.value) {
                    if a != b {
                        out.push(Change::Value { key: x.key.clone(), value: b });
                    }
                }
                for s in WATCHED {
                    if s == state::FOCUSED {
                        continue;
                    }
                    if p.has(s) != x.has(s) {
                        out.push(Change::State { key: x.key.clone(), state: s, on: x.has(s) });
                    }
                }
                if let (Some(a), Some(b)) = (&p.text, &x.text) {
                    if a.content != b.content {
                        // The common head and tail; what lies between was deleted and inserted.
                        let (ac, bc): (Vec<char>, Vec<char>) = (a.content.chars().collect(), b.content.chars().collect());
                        let head = ac.iter().zip(&bc).take_while(|(p, q)| p == q).count();
                        let tail = ac[head..].iter().rev().zip(bc[head..].iter().rev()).take_while(|(p, q)| p == q).count();
                        let del: String = ac[head..ac.len() - tail].iter().collect();
                        let ins: String = bc[head..bc.len() - tail].iter().collect();
                        if !del.is_empty() {
                            out.push(Change::TextDeleted { key: x.key.clone(), at: head, text: del });
                        }
                        if !ins.is_empty() {
                            out.push(Change::TextInserted { key: x.key.clone(), at: head, text: ins });
                        }
                    }
                    if a.caret != b.caret || a.content != b.content {
                        out.push(Change::Caret { key: x.key.clone(), at: b.caret });
                    }
                }
            }
            if o.active != n.active && n.active {
                out.push(Change::Activate(true));
            }
            // Focus last, so a screen reader reads the new focus with every other change already made.
            let fk = |t: &Tree| t.focus.map(|f| t.objs[f].key.clone());
            if fk(o) != fk(n) {
                if let Some(k) = fk(o).filter(|k| n.find(k).is_some()) {
                    out.push(Change::State { key: k, state: state::FOCUSED, on: false });
                }
                if let Some(k) = fk(n) {
                    out.push(Change::State { key: k, state: state::FOCUSED, on: true });
                }
            }
        }
        (None, None) => {}
    }
    out
}

#[cfg(target_os = "linux")]
pub use bridge::Bridge;

#[cfg(target_os = "linux")]
mod bridge;

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Tree {
        let mut t = Tree::new("window", role::FRAME, "App: speech on this computer", (100, 50, 600, 400));
        let mut b = Obj::new("button:Download", role::PUSH_BUTTON, "Download (860 MB)");
        b.rect = Some((380, 340, 120, 30));
        b.actions = vec!["click"];
        b.set(state::FOCUSABLE, true).set(state::IS_DEFAULT, true);
        let bi = t.push(0, b);
        let mut p = Obj::new("progress", role::PROGRESS_BAR, "Download progress");
        p.value = Some((0.0, 1.0, 0.25));
        p.rect = Some((20, 300, 560, 10));
        t.push(0, p);
        t.focus = Some(bi);
        t
    }

    #[test]
    fn a_new_window_says_it_appeared_and_where_the_focus_is() {
        let t = sample();
        let c = diff(None, Some(&t));
        assert_eq!(c[0], Change::WindowAdded);
        assert_eq!(c.last(), Some(&Change::State { key: "button:Download".into(), state: state::FOCUSED, on: true }));
        assert_eq!(diff(Some(&t), None), vec![Change::WindowRemoved]);
        assert!(diff(Some(&t), Some(&t)).is_empty(), "no change, no event");
    }

    #[test]
    fn changes_become_events_and_the_focus_comes_last() {
        let a = sample();
        let mut b = a.clone();
        b.objs[1].name = "Cancel".into();
        b.objs[2].value = Some((0.0, 1.0, 0.5));
        b.objs[1].set(state::SENSITIVE, false);
        b.focus = None;
        let c = diff(Some(&a), Some(&b));
        assert!(c.contains(&Change::Name { key: "button:Download".into(), name: "Cancel".into() }));
        assert!(c.contains(&Change::Value { key: "progress".into(), value: 0.5 }));
        assert!(c.contains(&Change::State { key: "button:Download".into(), state: state::SENSITIVE, on: false }));
        assert_eq!(c.last(), Some(&Change::State { key: "button:Download".into(), state: state::FOCUSED, on: false }));
    }

    #[test]
    fn a_window_that_held_the_keyboard_deactivates_before_it_goes() {
        let mut t = sample();
        t.active = true;
        assert_eq!(diff(Some(&t), None), vec![Change::Activate(false), Change::WindowRemoved]);
        t.active = false;
        assert_eq!(diff(Some(&t), None), vec![Change::WindowRemoved]);
    }

    #[test]
    fn a_text_edit_is_a_delete_an_insert_and_the_caret() {
        let mut a = Tree::new("w", role::WINDOW, "", (0, 0, 10, 10));
        let mut f = Obj::new("field", role::ENTRY, "Name");
        f.text = Some(Text { content: "Notebook pill".into(), caret: 13, selection: None, editable: true });
        a.push(0, f);
        let mut b = a.clone();
        b.objs[1].text = Some(Text { content: "Notebook 笔".into(), caret: 10, selection: None, editable: true });
        let c = diff(Some(&a), Some(&b));
        assert_eq!(c, vec![Change::TextDeleted { key: "field".into(), at: 9, text: "pill".into() }, Change::TextInserted { key: "field".into(), at: 9, text: "笔".into() }, Change::Caret { key: "field".into(), at: 10 }]);
    }

    #[test]
    fn the_point_finds_the_deepest_object_and_the_dump_reads_like_a_client() {
        let t = sample();
        assert_eq!(t.at(390, 350), 1);
        assert_eq!(t.at(5, 5), 0);
        let l = t.lines();
        assert_eq!(l[0], r#"frame "App: speech on this computer" [enabled,sensitive,showing,visible]"#);
        assert_eq!(l[1], r#"  button "Download (860 MB)" [enabled,focusable,focused,sensitive,showing,visible,is-default] actions=click"#);
        assert!(l[2].ends_with("value=0.25/1"), "{}", l[2]);
        assert_eq!(word_at(&"ab cd".chars().collect::<Vec<_>>(), 4), (3, 5));
    }
}
