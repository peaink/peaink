//! X11 for the XFCE seat, in pure Rust (x11rb's own connection, no libxcb): the clipboard, the
//! focused window's class, and the paste chord through XTest. Replaces the Python client's
//! `xclip`, `xdotool` and `xprop` (`deliver.py`) with the same steps:
//!
//! 1. save the clipboard: every target its owner offers, byte for byte ([`X::save_selection`];
//!    an image, a file list and the HTML beside a copied passage too, as Mac and Windows do), and
//!    the selection's text;
//! 2. own CLIPBOARD and PRIMARY with the dictation, each only if nobody has copied since it was saved; else it is
//!    saved again first, so the newer copy is the one put back ([`X::save_and_own`]; until 2026-12-27 it was lost);
//! 3. Ctrl+V, or Ctrl+Shift+V when the focused window's WM_CLASS is a terminal, Orca or VS Code
//!    (held modifiers released first, xdotool's `--clearmodifiers`);
//! 4. after 0.6 s for the app to read it, put the saved targets back on CLIPBOARD (served by
//!    this process), and the old selection text on PRIMARY, each unless someone else took it
//!    meanwhile (the Mac's rule; the Python client restored blindly, and only CLIPBOARD). A
//!    selection that had no owner is given up again, so an empty clipboard stays empty (until
//!    6.6.0 the dictation was left there, and an image was lost).
//!
//! This process then owns the restored text until another program copies, as xclip's forked
//! server did. X keeps no copy of a selection whose owner is gone, so at exit the pill hands
//! CLIPBOARD to the session's clipboard manager (ICCCM `SAVE_TARGETS`, as GTK and Qt apps do;
//! XFCE's xfsettingsd is one), [`X::hand_over_clipboard`]. Without that a pill restart emptied
//! the person's clipboard whenever their last action was a dictation (validate-live-linux on
//! ALE, 2026-11-29T20:58Z), where on Windows the clipboard outlives the resident. Large texts
//! go out in INCR chunks and come in the same way. One connection serves the pill too ([`crate::pill`]); events that arrive while a delivery waits are kept in
//! [`X::pending`] for the main loop.

use std::collections::VecDeque;
use std::os::fd::{AsRawFd, RawFd};
use std::time::{Duration, Instant};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::xfixes::{ConnectionExt as _, SelectionEvent, SelectionEventMask};
use x11rb::protocol::xproto::*;
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::CURRENT_TIME;

x11rb::atom_manager! {
    pub Atoms: AtomsCookie {
        CLIPBOARD, TARGETS, UTF8_STRING, TEXT, INCR, TIMESTAMP, DICTATION_SEL, MULTIPLE, ATOM_PAIR,
        CLIPBOARD_MANAGER, SAVE_TARGETS, DICTATION_SAVE,
        _NET_ACTIVE_WINDOW, _NET_WM_NAME, _NET_WM_WINDOW_TYPE, _NET_WM_WINDOW_TYPE_UTILITY,
        _NET_WM_WINDOW_TYPE_POPUP_MENU, _NET_WM_WINDOW_TYPE_TOOLTIP,
        _NET_WM_STATE, _NET_WM_STATE_ABOVE, _NET_WM_STATE_BELOW, _NET_WM_STATE_STICKY, _NET_WM_STATE_SKIP_TASKBAR,
        _NET_WM_STATE_SKIP_PAGER, _NET_WM_DESKTOP, _MOTIF_WM_HINTS, WM_PROTOCOLS, WM_DELETE_WINDOW,
        _NET_WORKAREA, _NET_CURRENT_DESKTOP,
        _NET_STARTUP_ID, _NET_STARTUP_INFO_BEGIN, _NET_STARTUP_INFO, _NET_WM_USER_TIME,
    }
}

/// WM_CLASS names (first field, lower case) that paste with Ctrl+Shift+V (the Python list).
pub const TERMINAL_CLASSES: &[&str] = &["xfce4-terminal", "gnome-terminal-server", "gnome-terminal", "terminator", "tilix", "kitty", "alacritty", "konsole", "xterm", "uxterm", "urxvt", "orca", "code", "vscodium", "wezterm", "org.wezfurlong.wezterm", "ghostty", "com.mitchellh.ghostty"];

const XK_CONTROL_L: u32 = 0xffe3;
const XK_SHIFT_L: u32 = 0xffe1;
const XK_V: u32 = 0x0076;
const STEP_TIMEOUT: Duration = Duration::from_millis(1500);
/// How often a selection that keeps changing is saved again before the dictation goes on all the same, the latest save
/// the one put back (the same number on every system).
const SAVE_TRIES: usize = 5;

pub struct X {
    pub conn: RustConnection,
    pub screen: usize,
    pub root: Window,
    pub atoms: Atoms,
    /// An unmapped window that owns our selections.
    owner: Window,
    /// What we serve for CLIPBOARD and PRIMARY while we own them.
    owned: Vec<(Atom, Served)>,
    /// How often another program has taken CLIPBOARD and PRIMARY: its copies, counted from XFixes' events, which come
    /// for a second copy by the same window too (the owner alone would not tell).
    copies: Vec<(Atom, u32)>,
    /// The server has XFixes. Without it only a change of the owner's window is seen.
    xfixes: bool,
    /// INCR transfers in flight: (requestor, property, target type, format, bytes left).
    incr: Vec<(Window, Atom, Atom, u8, Vec<u8>)>,
    /// Events for the main loop that arrived while a delivery waited.
    pub pending: VecDeque<Event>,
    keymap: Option<(u8, u8, Vec<u32>)>,
}

/// The largest clipboard saved whole (the Mac's and Windows' cap); past it only the text is kept.
pub const SAVE_CAP_BYTES: usize = 256 << 20;
/// How long the save may take altogether before it settles for the text.
const SAVE_BUDGET: Duration = Duration::from_millis(1500);

/// One target of a saved selection, as its owner gave it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub target: Atom,
    pub typ: Atom,
    pub format: u8,
    pub data: Vec<u8>,
}

/// What we serve for a selection we own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Served {
    /// Text, offered as UTF8_STRING, STRING and TEXT (a dictation, or restored text).
    Text(Vec<u8>),
    /// The person's own selection put back: exactly the targets its owner offered.
    Saved(Vec<Target>),
}

/// The person's clipboard before a delivery ([`X::save_selection`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Saved {
    /// No owner: nothing on it.
    Empty,
    /// Every target it offered.
    Whole(Served),
    /// Only its text (over the cap or the time budget): why.
    TextOnly(Vec<u8>, &'static str),
    /// Nothing could be saved: why.
    Not(&'static str),
}

/// Targets that describe a selection rather than hold it, or ask its owner to act.
fn meta_target(name: &str) -> bool {
    matches!(name, "TARGETS" | "MULTIPLE" | "TIMESTAMP" | "SAVE_TARGETS" | "DELETE" | "INSERT_SELECTION" | "INSERT_PROPERTY" | "_GTK_TEXT_BUFFER_CONTENTS")
}

/// Which of the offered targets to save, by name (in order): everything but the meta targets,
/// and of the image/* targets only image/png (else the first), since toolkits offer one picture
/// encoded on demand in every format they know, which would cost seconds and hundreds of MB.
pub fn targets_to_save(names: &[String]) -> Vec<usize> {
    let image = names.iter().position(|n| n == "image/png").or_else(|| names.iter().position(|n| n.starts_with("image/")));
    (0..names.len()).filter(|&i| !meta_target(&names[i]) && (!names[i].starts_with("image/") || Some(i) == image)).collect()
}

/// What the clipboard held before a delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OldClipboard {
    Empty,
    Text(Vec<u8>),
    /// Something that is not text (an image, files): not saved.
    NotText,
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

impl X {
    pub fn connect() -> Result<X, String> {
        let (conn, screen) = RustConnection::connect(None).map_err(|e| format!("cannot open the X display ({e})"))?;
        let atoms = Atoms::new(&conn).map_err(err)?.reply().map_err(err)?;
        let root = conn.setup().roots[screen].root;
        let owner = conn.generate_id().map_err(err)?;
        conn.create_window(0, owner, root, -10, -10, 1, 1, 0, WindowClass::INPUT_ONLY, x11rb::COPY_FROM_PARENT, &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE)).map_err(err)?;
        let xfixes = conn.xfixes_query_version(5, 0).map_err(err)?.reply().is_ok();
        if xfixes {
            for sel in [atoms.CLIPBOARD, AtomEnum::PRIMARY.into()] {
                conn.xfixes_select_selection_input(owner, sel, SelectionEventMask::SET_SELECTION_OWNER).map_err(err)?;
            }
        }
        conn.flush().map_err(err)?;
        Ok(X { conn, screen, root, atoms, owner, owned: Vec::new(), copies: Vec::new(), xfixes, incr: Vec::new(), pending: VecDeque::new(), keymap: None })
    }

    pub fn flush(&self) -> Result<(), String> {
        self.conn.flush().map_err(err)
    }

    pub fn fd(&self) -> RawFd {
        self.conn.stream().as_raw_fd()
    }

    /// The next event: kept ones first, then the connection's (None: nothing waiting).
    pub fn next_event(&mut self) -> Result<Option<Event>, String> {
        if let Some(e) = self.pending.pop_front() {
            return Ok(Some(e));
        }
        self.conn.poll_for_event().map_err(err)
    }

    /// Selection traffic is handled here; true when the event was ours.
    pub fn handle_selection(&mut self, ev: &Event) -> bool {
        match ev {
            Event::SelectionRequest(r) => {
                self.serve(r);
                true
            }
            Event::XfixesSelectionNotify(n) => {
                if n.subtype == SelectionEvent::SET_SELECTION_OWNER && n.owner != self.owner {
                    match self.copies.iter_mut().find(|(s, _)| *s == n.selection) {
                        Some((_, k)) => *k += 1,
                        None => self.copies.push((n.selection, 1)),
                    }
                }
                true
            }
            Event::SelectionClear(c) => {
                self.owned.retain(|(s, _)| *s != c.selection);
                true
            }
            Event::PropertyNotify(p) if p.state == Property::DELETE && self.incr.iter().any(|(w, a, _, _, _)| *w == p.window && *a == p.atom) => {
                self.incr_next(p.window, p.atom);
                true
            }
            Event::MappingNotify(_) => {
                self.keymap = None;
                false
            }
            _ => false,
        }
    }

    fn serve(&mut self, r: &SelectionRequestEvent) {
        let prop = if r.property == x11rb::NONE { r.target } else { r.property };
        let ok = if r.target == self.atoms.MULTIPLE && r.property != x11rb::NONE { self.serve_multiple(r) } else { self.convert_for(r.requestor, r.selection, r.target, prop) };
        let reply = SelectionNotifyEvent { response_type: SELECTION_NOTIFY_EVENT, sequence: 0, time: r.time, requestor: r.requestor, selection: r.selection, target: r.target, property: if ok { prop } else { x11rb::NONE } };
        let _ = self.conn.send_event(false, r.requestor, EventMask::NO_EVENT, reply);
        let _ = self.conn.flush();
    }

    /// ICCCM's MULTIPLE: the requestor's property lists (target, property) pairs; each is
    /// converted into its property, and a pair that fails has its property replaced by None.
    /// A clipboard manager saving our text asks this way.
    fn serve_multiple(&mut self, r: &SelectionRequestEvent) -> bool {
        let Ok(Ok(p)) = self.conn.get_property(false, r.requestor, r.property, AtomEnum::ANY, 0, 1024).map(|c| c.reply()) else { return false };
        let Some(v) = p.value32() else { return false };
        let mut pairs: Vec<u32> = v.collect();
        for i in (0..pairs.len() / 2 * 2).step_by(2) {
            let (target, property) = (pairs[i], pairs[i + 1]);
            if property == x11rb::NONE || !self.convert_for(r.requestor, r.selection, target, property) {
                pairs[i + 1] = x11rb::NONE;
            }
        }
        self.conn.change_property32(PropMode::REPLACE, r.requestor, r.property, self.atoms.ATOM_PAIR, &pairs).is_ok()
    }

    /// Write `selection`'s `target` into `prop` on `requestor`; false if we cannot.
    fn convert_for(&mut self, requestor: Window, selection: Atom, target: Atom, prop: Atom) -> bool {
        let a = self.atoms;
        let string = u32::from(AtomEnum::STRING);
        let Some(served) = self.owned.iter().find(|(s, _)| *s == selection).map(|(_, d)| d.clone()) else { return false };
        if target == a.TIMESTAMP {
            return self.conn.change_property32(PropMode::REPLACE, requestor, prop, AtomEnum::INTEGER, &[0]).is_ok();
        }
        match served {
            Served::Text(_) if target == a.TARGETS => {
                let t = [a.TARGETS, a.MULTIPLE, a.UTF8_STRING, string, a.TEXT, a.TIMESTAMP];
                self.conn.change_property32(PropMode::REPLACE, requestor, prop, AtomEnum::ATOM, &t).is_ok()
            }
            Served::Text(d) if target == a.UTF8_STRING || target == a.TEXT || target == string => {
                let typ = if target == string { string } else { a.UTF8_STRING };
                self.put_prop(requestor, prop, typ, 8, d)
            }
            Served::Saved(ts) if target == a.TARGETS => {
                let mut t = vec![a.TARGETS, a.MULTIPLE, a.TIMESTAMP];
                for x in &ts {
                    if !t.contains(&x.target) {
                        t.push(x.target);
                    }
                }
                self.conn.change_property32(PropMode::REPLACE, requestor, prop, AtomEnum::ATOM, &t).is_ok()
            }
            Served::Saved(ts) => match ts.into_iter().find(|x| x.target == target) {
                Some(x) => self.put_prop(requestor, prop, x.typ, x.format, x.data),
                None => false,
            },
            _ => false,
        }
    }

    /// One property of `typ` and `format`, or INCR when it is larger than one request may carry.
    fn put_prop(&mut self, requestor: Window, prop: Atom, typ: Atom, format: u8, d: Vec<u8>) -> bool {
        let format = if matches!(format, 8 | 16 | 32) { format } else { 8 };
        let unit = usize::from(format / 8);
        let max = self.conn.maximum_request_bytes().saturating_sub(64).min(256 * 1024);
        if d.len() > max {
            // INCR: announce the size, then a chunk each time the requestor deletes it.
            let _ = self.conn.change_window_attributes(requestor, &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE));
            let _ = self.conn.change_property32(PropMode::REPLACE, requestor, prop, self.atoms.INCR, &[d.len() as u32]);
            self.incr.retain(|(w, p, _, _, _)| !(*w == requestor && *p == prop));
            self.incr.push((requestor, prop, typ, format, d));
            true
        } else {
            self.conn.change_property(PropMode::REPLACE, requestor, prop, typ, format, (d.len() / unit) as u32, &d).is_ok()
        }
    }

    fn incr_next(&mut self, w: Window, p: Atom) {
        let Some(i) = self.incr.iter().position(|(ww, pp, _, _, _)| *ww == w && *pp == p) else { return };
        let chunk = 64 * 1024;
        let (_, _, typ, format, rest) = &mut self.incr[i];
        let n = rest.len().min(chunk);
        let piece: Vec<u8> = rest.drain(..n).collect();
        let (typ, format) = (*typ, *format);
        let _ = self.conn.change_property(PropMode::REPLACE, w, p, typ, format, (piece.len() / usize::from(format / 8)) as u32, &piece);
        if n == 0 {
            self.incr.swap_remove(i);
        }
        let _ = self.conn.flush();
    }

    /// Own `selection` with `text`; false if the server gave it to someone else.
    pub fn own(&mut self, selection: Atom, text: &[u8]) -> Result<bool, String> {
        self.own_served(selection, Served::Text(text.to_vec()))
    }

    /// Own `selection`, serving `what`; false if the server gave it to someone else.
    pub fn own_served(&mut self, selection: Atom, what: Served) -> Result<bool, String> {
        self.conn.set_selection_owner(self.owner, selection, CURRENT_TIME).map_err(err)?;
        let got = self.conn.get_selection_owner(selection).map_err(err)?.reply().map_err(err)?.owner == self.owner;
        if got {
            self.owned.retain(|(s, _)| *s != selection);
            self.owned.push((selection, what));
        }
        Ok(got)
    }

    fn owner_of(&self, selection: Atom) -> Result<Window, String> {
        Ok(self.conn.get_selection_owner(selection).map_err(err)?.reply().map_err(err)?.owner)
    }

    /// What tells one state of `selection` from a later one: the copies counted so far, and its owner.
    fn stamp(&mut self, selection: Atom) -> Result<(u32, Window), String> {
        // The reply comes after every event the server sent before it, so the count is up to date.
        let owner = self.owner_of(selection)?;
        self.pump(Duration::ZERO)?;
        Ok((self.copies.iter().find(|(s, _)| *s == selection).map_or(0, |(_, k)| *k), owner))
    }

    /// [`X::own_served`] (`what` None: [`X::disown`]) if nobody has copied since `at`; false if someone has. The server
    /// is grabbed from the comparison to the change, so no other program can copy in between.
    fn set_if(&mut self, selection: Atom, what: Option<Served>, at: (u32, Window)) -> Result<bool, String> {
        self.conn.grab_server().map_err(err)?;
        let done = self.set_if_grabbed(selection, what, at);
        let ungrabbed = self.conn.ungrab_server().map_err(err).map(|_| ()).and_then(|_| self.flush());
        let done = done?;
        ungrabbed.map(|_| done)
    }

    fn set_if_grabbed(&mut self, selection: Atom, what: Option<Served>, at: (u32, Window)) -> Result<bool, String> {
        let now = self.stamp(selection)?;
        // An owner that has left is no newer copy: what was saved is still the person's.
        let newer = if self.xfixes { now.0 != at.0 } else { now.1 != at.1 && now.1 != x11rb::NONE };
        if newer {
            return Ok(false);
        }
        match what {
            Some(w) => self.own_served(selection, w),
            None => self.disown(selection).map(|_| true),
        }
    }

    /// `save` the selection, then own it with `text`: what was saved, and the stamp with ours on it for the put-back.
    /// When another program copies in between, its copy is saved instead ([`SAVE_TRIES`]).
    fn save_and_own<T>(&mut self, selection: Atom, text: &[u8], save: impl Fn(&mut X) -> T) -> Result<(T, (u32, Window)), String> {
        for _ in 1..SAVE_TRIES {
            let at = self.stamp(selection)?;
            let saved = save(self);
            if self.set_if(selection, Some(Served::Text(text.to_vec())), at)? {
                return Ok((saved, self.stamp(selection)?));
            }
        }
        let saved = save(self);
        if !self.own(selection, text)? {
            return Err("another program holds the clipboard".into());
        }
        Ok((saved, self.stamp(selection)?))
    }

    /// Give up `selection` (no owner: empty), as it was before we took it.
    pub fn disown(&mut self, selection: Atom) -> Result<(), String> {
        self.conn.set_selection_owner(x11rb::NONE, selection, CURRENT_TIME).map_err(err)?;
        self.conn.flush().map_err(err)?;
        self.owned.retain(|(s, _)| *s != selection);
        Ok(())
    }

    pub fn owns(&self, selection: Atom) -> bool {
        self.owned.iter().any(|(s, _)| *s == selection)
    }

    /// Wait up to `timeout` for an event `want` accepts, serving selections meanwhile and
    /// keeping every other event for the main loop.
    fn wait_for(&mut self, timeout: Duration, mut want: impl FnMut(&Event) -> bool) -> Result<Option<Event>, String> {
        let end = Instant::now() + timeout;
        loop {
            while let Some(ev) = self.conn.poll_for_event().map_err(err)? {
                if want(&ev) {
                    return Ok(Some(ev));
                }
                if !self.handle_selection(&ev) {
                    self.pending.push_back(ev);
                }
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            let mut pfd = libc::pollfd { fd: self.fd(), events: libc::POLLIN, revents: 0 };
            unsafe { libc::poll(&mut pfd, 1, left.as_millis().max(1) as i32) };
        }
    }

    /// Serve selections (and keep other events) for `d`.
    pub fn pump(&mut self, d: Duration) -> Result<(), String> {
        self.wait_for(d, |_| false).map(|_| ())
    }

    /// Ask the selection's owner for `target`; the bytes, or None if refused or timed out.
    fn convert(&mut self, selection: Atom, target: Atom) -> Result<Option<(Atom, Vec<u8>)>, String> {
        Ok(self.convert_full(selection, target)?.map(|(t, _, d)| (t, d)))
    }

    /// [`X::convert`] with the property's format (8, 16 or 32).
    fn convert_full(&mut self, selection: Atom, target: Atom) -> Result<Option<(Atom, u8, Vec<u8>)>, String> {
        let prop = self.atoms.DICTATION_SEL;
        self.conn.delete_property(self.owner, prop).map_err(err)?;
        self.conn.convert_selection(self.owner, selection, target, prop, CURRENT_TIME).map_err(err)?;
        self.conn.flush().map_err(err)?;
        let owner = self.owner;
        let ev = self.wait_for(STEP_TIMEOUT, |e| matches!(e, Event::SelectionNotify(n) if n.requestor == owner && n.selection == selection))?;
        let Some(Event::SelectionNotify(n)) = ev else { return Ok(None) };
        if n.property == x11rb::NONE {
            return Ok(None);
        }
        let r = self.conn.get_property(true, owner, prop, AtomEnum::ANY, 0, u32::MAX / 4).map_err(err)?.reply().map_err(err)?;
        if r.type_ != self.atoms.INCR {
            return Ok(Some((r.type_, r.format, r.value)));
        }
        // INCR: each new value is a chunk, an empty one ends it.
        let mut data = Vec::new();
        let (mut typ, mut format) = (x11rb::NONE, 8);
        loop {
            let ev = self.wait_for(STEP_TIMEOUT, |e| matches!(e, Event::PropertyNotify(p) if p.window == owner && p.atom == prop && p.state == Property::NEW_VALUE))?;
            if ev.is_none() {
                return Ok(None);
            }
            let r = self.conn.get_property(true, owner, prop, AtomEnum::ANY, 0, u32::MAX / 4).map_err(err)?.reply().map_err(err)?;
            if r.value.is_empty() {
                return Ok(Some((typ, format, data)));
            }
            (typ, format) = (r.type_, r.format);
            data.extend_from_slice(&r.value);
        }
    }

    /// The clipboard's text now (the Python client's `clipboard_get_text`).
    pub fn clipboard_text(&mut self) -> Result<OldClipboard, String> {
        self.selection_text(self.atoms.CLIPBOARD)
    }

    /// A selection's text now (CLIPBOARD or PRIMARY).
    pub fn selection_text(&mut self, sel: Atom) -> Result<OldClipboard, String> {
        if let Some((_, d)) = self.owned.iter().find(|(s, _)| *s == sel) {
            let (a, string) = (self.atoms, u32::from(AtomEnum::STRING));
            return Ok(match d {
                Served::Text(t) => OldClipboard::Text(t.clone()),
                Served::Saved(ts) => match ts.iter().find(|x| x.target == a.UTF8_STRING).or_else(|| ts.iter().find(|x| x.target == string)) {
                    Some(x) => OldClipboard::Text(x.data.clone()),
                    None => OldClipboard::NotText,
                },
            });
        }
        if self.conn.get_selection_owner(sel).map_err(err)?.reply().map_err(err)?.owner == x11rb::NONE {
            return Ok(OldClipboard::Empty);
        }
        let Some((_, targets)) = self.convert(sel, self.atoms.TARGETS)? else { return Ok(OldClipboard::Empty) };
        let targets: Vec<u32> = targets.as_chunks::<4>().0.iter().map(|c| u32::from_ne_bytes(*c)).collect();
        let utf8 = targets.contains(&self.atoms.UTF8_STRING);
        if !utf8 && !targets.contains(&u32::from(AtomEnum::STRING)) {
            return Ok(OldClipboard::NotText);
        }
        let target = if utf8 { self.atoms.UTF8_STRING } else { u32::from(AtomEnum::STRING) };
        Ok(match self.convert(sel, target)? {
            Some((_, d)) => OldClipboard::Text(d),
            None => OldClipboard::NotText,
        })
    }

    /// Everything `sel` holds now, to put back after a delivery: every target its owner offers
    /// ([`targets_to_save`]), as (type, format, bytes). Past [`SAVE_CAP_BYTES`] or
    /// [`SAVE_BUDGET`] only the text is kept, the behaviour before.
    pub fn save_selection(&mut self, sel: Atom) -> Saved {
        if let Some((_, d)) = self.owned.iter().find(|(s, _)| *s == sel) {
            return Saved::Whole(d.clone());
        }
        match self.conn.get_selection_owner(sel).map_err(err).and_then(|c| c.reply().map_err(err)) {
            Ok(r) if r.owner == x11rb::NONE => return Saved::Empty,
            Ok(_) => {}
            Err(_) => return Saved::Not("X did not say who owns it"),
        }
        let Ok(Some((_, list))) = self.convert(sel, self.atoms.TARGETS) else { return Saved::Not("its owner did not list what it holds") };
        let atoms: Vec<Atom> = list.as_chunks::<4>().0.iter().map(|c| u32::from_ne_bytes(*c)).collect();
        let names: Vec<String> = atoms.iter().map(|&t| self.atom_name(t)).collect();
        let start = Instant::now();
        let (mut saved, mut total) = (Vec::new(), 0usize);
        let mut short = None;
        for i in targets_to_save(&names) {
            if start.elapsed() > SAVE_BUDGET {
                short = Some("its owner took longer than 1.5 s to hand it all over");
                break;
            }
            if let Ok(Some((typ, format, data))) = self.convert_full(sel, atoms[i]) {
                total += data.len();
                if total > SAVE_CAP_BYTES {
                    short = Some("it held more than the 256 MB saved whole");
                    break;
                }
                saved.push(Target { target: atoms[i], typ, format, data });
            }
        }
        match short {
            None if !saved.is_empty() => Saved::Whole(Served::Saved(saved)),
            None => Saved::Not("its owner handed over none of what it listed"),
            Some(why) => match self.selection_text(sel) {
                Ok(OldClipboard::Text(t)) => Saved::TextOnly(t, why),
                _ => Saved::Not(why),
            },
        }
    }

    fn atom_name(&self, a: Atom) -> String {
        self.conn.get_atom_name(a).ok().and_then(|c| c.reply().ok()).map(|r| String::from_utf8_lossy(&r.name).into_owned()).unwrap_or_default()
    }

    /// WM_CLASS (first field, lower case) of `_NET_ACTIVE_WINDOW`, or "".
    pub fn active_class(&self) -> String {
        let active = (|| -> Option<u32> {
            let r = self.conn.get_property(false, self.root, self.atoms._NET_ACTIVE_WINDOW, AtomEnum::WINDOW, 0, 1).ok()?.reply().ok()?;
            let w = r.value32()?.next().filter(|w| *w != 0);
            w
        })();
        let Some(w) = active else { return String::new() };
        let Ok(Ok(r)) = self.conn.get_property(false, w, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 256).map(|c| c.reply()) else { return String::new() };
        String::from_utf8_lossy(r.value.split(|b| *b == 0).next().unwrap_or(&[])).to_lowercase()
    }

    /// The keysym a key press types: the keycode's first or (Shift, or Caps Lock on a letter)
    /// second keysym; 0 when the map has none (the rename field's keys, 2026-11-29).
    pub fn keysym(&mut self, keycode: u8, state: u16) -> u32 {
        if self.load_keymap().is_err() {
            return 0;
        }
        let Some((min, per, syms)) = self.keymap.as_ref() else { return 0 };
        let i = keycode.wrapping_sub(*min) as usize * *per as usize;
        let row = syms.get(i..i + *per as usize).unwrap_or(&[]);
        let (lower, upper) = (row.first().copied().unwrap_or(0), row.get(1).copied().filter(|&s| s != 0));
        let letter = (0x61..=0x7a).contains(&lower);
        let shift = state & 1 != 0;
        // Num Lock (Mod2) turns the keypad's second keysym on (KP_7 rather than KP_Home), and
        // Shift turns it off again, as Xlib does.
        if let Some(u) = upper.filter(|u| (0xff80..=0xffbd).contains(u)) {
            return if (state & 0x10 != 0) != shift { u } else { lower };
        }
        let caps = state & 2 != 0 && letter;
        match upper {
            Some(u) if shift != caps => u,
            None if letter && shift != caps => lower - 0x20,
            _ => lower,
        }
    }

    /// The keyboard map, read once and again after a MappingNotify.
    fn load_keymap(&mut self) -> Result<(), String> {
        if self.keymap.is_none() {
            let s = self.conn.setup();
            let (min, max) = (s.min_keycode, s.max_keycode);
            let r = self.conn.get_keyboard_mapping(min, max - min + 1).map_err(err)?.reply().map_err(err)?;
            self.keymap = Some((min, r.keysyms_per_keycode, r.keysyms));
        }
        Ok(())
    }

    fn keycode(&mut self, keysym: u32) -> Result<Option<u8>, String> {
        self.load_keymap()?;
        let (min, per, syms) = self.keymap.as_ref().unwrap();
        Ok(syms.chunks(*per as usize).position(|c| c.first() == Some(&keysym)).map(|i| min + i as u8))
    }

    /// Release modifiers that are down (xdotool's --clearmodifiers, without pressing them again).
    fn clear_modifiers(&mut self) -> Result<(), String> {
        let down = self.conn.query_keymap().map_err(err)?.reply().map_err(err)?.keys;
        let mods = self.conn.get_modifier_mapping().map_err(err)?.reply().map_err(err)?.keycodes;
        for kc in mods.into_iter().filter(|k| *k != 0) {
            if down[kc as usize / 8] >> (kc % 8) & 1 == 1 {
                self.conn.xtest_fake_input(KEY_RELEASE_EVENT, kc, CURRENT_TIME, self.root, 0, 0, 0).map_err(err)?;
            }
        }
        Ok(())
    }

    /// Press a chord through XTest: modifiers down, key down, key up, modifiers up.
    pub fn chord(&mut self, shift: bool) -> Result<(), String> {
        let ctrl = self.keycode(XK_CONTROL_L)?.ok_or("no Control key in the keymap")?;
        let v = self.keycode(XK_V)?.ok_or("no V key in the keymap")?;
        let sh = if shift { Some(self.keycode(XK_SHIFT_L)?.ok_or("no Shift key in the keymap")?) } else { None };
        self.clear_modifiers()?;
        let mut keys = vec![ctrl];
        keys.extend(sh);
        for k in &keys {
            self.conn.xtest_fake_input(KEY_PRESS_EVENT, *k, CURRENT_TIME, self.root, 0, 0, 0).map_err(err)?;
        }
        self.conn.xtest_fake_input(KEY_PRESS_EVENT, v, CURRENT_TIME, self.root, 0, 0, 0).map_err(err)?;
        self.conn.xtest_fake_input(KEY_RELEASE_EVENT, v, CURRENT_TIME, self.root, 0, 0, 0).map_err(err)?;
        for k in keys.iter().rev() {
            self.conn.xtest_fake_input(KEY_RELEASE_EVENT, *k, CURRENT_TIME, self.root, 0, 0, 0).map_err(err)?;
        }
        self.conn.sync().map_err(err)?;
        Ok(())
    }

    /// Paste `text` where the user is typing (module header). A short description for the log.
    pub fn deliver(&mut self, text: &str) -> Result<Delivery, String> {
        let (clipboard, primary) = (self.atoms.CLIPBOARD, u32::from(AtomEnum::PRIMARY));
        let bytes = text.as_bytes();
        let (old, ours) = self.save_and_own(clipboard, bytes, |x| x.save_selection(clipboard))?;
        // PRIMARY is a courtesy (middle click): a dictation is pasted without it.
        let old_primary = self.save_and_own(primary, bytes, |x| x.selection_text(primary).unwrap_or(OldClipboard::NotText)).ok();
        let class = self.active_class();
        let shift = TERMINAL_CLASSES.contains(&class.as_str());
        self.pump(Duration::from_millis(150))?;
        self.chord(shift)?;
        // Let the app read the clipboard.
        self.pump(Duration::from_millis(600))?;
        let (back, said) = match old {
            Saved::Whole(w) => (Some(Some(w)), "yes".to_string()),
            Saved::TextOnly(t, why) => (Some(Some(Served::Text(t))), format!("yes, text only ({why})")),
            // "was-empty" first, the word every harness since 6.3.0 looks for.
            Saved::Empty => (Some(None), "was-empty (left empty)".into()),
            Saved::Not(why) => (None, format!("no ({why})")),
        };
        let still_ours = self.owns(clipboard)
            && match back {
                Some(what) => self.set_if(clipboard, what, ours)?,
                None => true,
            };
        let restored = if still_ours { said } else { "no (another program copied meanwhile)".into() };
        // The person's selection text too (middle click), on the same rule. An empty or
        // non-text selection keeps the dictation, the latest text selected (Mac and Windows have
        // no PRIMARY to compare with).
        if let (Some((OldClipboard::Text(t), ours)), true) = (old_primary, self.owns(primary)) {
            if !t.is_empty() {
                let _ = self.set_if(primary, Some(Served::Text(t)), ours);
            }
        }
        Ok(Delivery { class, chord: if shift { "ctrl+shift+v" } else { "ctrl+v" }, restored })
    }
}

impl X {
    /// At exit: hand the CLIPBOARD we own to the session's clipboard manager (ICCCM
    /// `SAVE_TARGETS`), which converts our text (through MULTIPLE) and takes the clipboard, so
    /// the person's text outlives the pill. A description for the log, or None when we own no
    /// clipboard (no dictation since the pill started, or another app took it since). Waits at
    /// most 1.5 s, serving the manager's requests meanwhile.
    pub fn hand_over_clipboard(&mut self) -> Option<String> {
        let a = self.atoms;
        if !self.owns(a.CLIPBOARD) {
            return None;
        }
        let manager = match self.conn.get_selection_owner(a.CLIPBOARD_MANAGER).map_err(err).and_then(|c| c.reply().map_err(err)) {
            Ok(r) => r.owner,
            Err(e) => return Some(format!("could not ask X who the clipboard manager is ({e}): the clipboard empties with the pill")),
        };
        if manager == x11rb::NONE {
            return Some("no clipboard manager: the clipboard empties with the pill".into());
        }
        let targets: Vec<Atom> = match self.owned.iter().find(|(s, _)| *s == a.CLIPBOARD) {
            Some((_, Served::Saved(ts))) => ts.iter().map(|x| x.target).collect(),
            _ => vec![a.UTF8_STRING, u32::from(AtomEnum::STRING)],
        };
        let owner = self.owner;
        let sent = self.conn.change_property32(PropMode::REPLACE, owner, a.DICTATION_SAVE, AtomEnum::ATOM, &targets).is_ok()
            && self.conn.convert_selection(owner, a.CLIPBOARD_MANAGER, a.SAVE_TARGETS, a.DICTATION_SAVE, CURRENT_TIME).is_ok()
            && self.conn.flush().is_ok();
        if !sent {
            return Some("could not ask the clipboard manager to keep the clipboard".into());
        }
        let ev = self.wait_for(STEP_TIMEOUT, |e| matches!(e, Event::SelectionNotify(n) if n.requestor == owner && n.selection == a.CLIPBOARD_MANAGER)).ok().flatten();
        Some(match ev {
            Some(Event::SelectionNotify(n)) if n.property != x11rb::NONE => "handed to the clipboard manager".into(),
            Some(_) => "the clipboard manager refused it: the clipboard empties with the pill".into(),
            None => "the clipboard manager did not answer within 1.5 s: the clipboard empties with the pill".into(),
        })
    }
}

pub struct Delivery {
    pub class: String,
    pub chord: &'static str,
    pub restored: String,
}

#[cfg(test)]
mod tests {
    #[test]
    fn saves_every_target_but_meta_ones_and_one_picture() {
        let n = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let gtk = n(&["TIMESTAMP", "TARGETS", "MULTIPLE", "SAVE_TARGETS", "image/jpeg", "image/png", "image/bmp", "text/html", "UTF8_STRING"]);
        assert_eq!(super::targets_to_save(&gtk), vec![5, 7, 8]);
        assert_eq!(super::targets_to_save(&n(&["TARGETS", "image/bmp", "image/tiff"])), vec![1]);
        assert_eq!(super::targets_to_save(&n(&["TARGETS", "TIMESTAMP"])), Vec::<usize>::new());
    }

    #[test]
    fn terminals_paste_with_shift() {
        for c in ["xfce4-terminal", "orca", "code"] {
            assert!(super::TERMINAL_CLASSES.contains(&c));
        }
        assert!(!super::TERMINAL_CLASSES.contains(&"mousepad"));
    }
}

// ── The polish styles' quick keys (2026-11-29) ──────────────────────────────────────────

/// X key codes (evdev + 8) of the top-row digits 1..9, 0 and Left / Right: what Alt grabs while
/// a dictation records.
pub const STYLE_KEYCODES: [(u8, dictation_core::polish_styles::Key); 12] = {
    use dictation_core::polish_styles::Key;
    [(10, Key::Digit(1)), (11, Key::Digit(2)), (12, Key::Digit(3)), (13, Key::Digit(4)), (14, Key::Digit(5)), (15, Key::Digit(6)), (16, Key::Digit(7)), (17, Key::Digit(8)), (18, Key::Digit(9)), (19, Key::Digit(0)), (113, Key::Left), (114, Key::Right)]
};

/// The modifier states a grab must name for Alt alone to match whatever Num Lock and Caps Lock
/// are doing: Alt (Mod1), with Num Lock (Mod2), with Caps Lock (Lock), with both.
fn alt_masks() -> [x11rb::protocol::xproto::ModMask; 4] {
    use x11rb::protocol::xproto::ModMask;
    [ModMask::M1, ModMask::M1 | ModMask::M2, ModMask::M1 | ModMask::LOCK, ModMask::M1 | ModMask::M2 | ModMask::LOCK]
}

impl X {
    /// Alt + 1-9 / 0 / ← → on the root window, only while a dictation records: the keys never
    /// reach the focused window then, and come to us as KeyPress events. A key another client
    /// already grabbed is skipped (its BadAccess arrives as an error event and is ignored).
    pub fn grab_style_keys(&self) {
        use x11rb::protocol::xproto::{ConnectionExt as _, GrabMode};
        for (code, _) in STYLE_KEYCODES {
            for m in alt_masks() {
                let _ = self.conn.grab_key(false, self.root, m, code, GrabMode::ASYNC, GrabMode::ASYNC);
            }
        }
        let _ = self.conn.flush();
    }

    pub fn ungrab_style_keys(&self) {
        use x11rb::protocol::xproto::ConnectionExt as _;
        for (code, _) in STYLE_KEYCODES {
            for m in alt_masks() {
                let _ = self.conn.ungrab_key(code, self.root, m);
            }
        }
        let _ = self.conn.flush();
    }
}

/// The modifier states for Ctrl+Alt alone, whatever Num Lock and Caps Lock are doing. On X11
/// AltGr is ISO_Level3_Shift (Mod5), not Ctrl+Alt, so these chords type nothing on any layout.
fn ctrl_alt_masks() -> [x11rb::protocol::xproto::ModMask; 4] {
    use x11rb::protocol::xproto::ModMask;
    let ca = ModMask::CONTROL | ModMask::M1;
    [ca, ca | ModMask::M2, ca | ModMask::LOCK, ca | ModMask::M2 | ModMask::LOCK]
}

impl X {
    /// The idle style keys (2026-11-29): Ctrl+Alt+1-9 and Ctrl+Alt+0 on the root window, held
    /// for the resident's life, each only if no other client holds it (a checked grab; a
    /// BadAccess means the desktop or an app has it, and the digit is skipped). Returns the
    /// digits held.
    pub fn grab_idle_style_keys(&self) -> Vec<u8> {
        use x11rb::protocol::xproto::{ConnectionExt as _, GrabMode};
        let mut held = Vec::new();
        for (code, key) in STYLE_KEYCODES {
            let dictation_core::polish_styles::Key::Digit(d) = key else { continue };
            let ok = ctrl_alt_masks().iter().all(|m| self.conn.grab_key(false, self.root, *m, code, GrabMode::ASYNC, GrabMode::ASYNC).map(|c| c.check().is_ok()).unwrap_or(false));
            if ok {
                held.push(d);
            } else {
                for m in ctrl_alt_masks() {
                    let _ = self.conn.ungrab_key(code, self.root, m);
                }
            }
        }
        let _ = self.conn.flush();
        held
    }
}

/// A key press of a held idle style key: its digit (Ctrl and Alt down, no Shift or Super).
pub fn idle_style_digit(keycode: u8, state: u16) -> Option<u8> {
    let (shift, ctrl, alt, sup) = (state & 1 != 0, state & 4 != 0, state & 8 != 0, state & 64 != 0);
    if !(ctrl && alt) || shift || sup {
        return None;
    }
    match STYLE_KEYCODES.iter().find(|(c, _)| *c == keycode)?.1 {
        dictation_core::polish_styles::Key::Digit(d) => Some(d),
        _ => None,
    }
}

/// A grabbed key press as a quick key (the rule is dictation-core's; Alt is in the grab's mask).
pub fn style_quick(keycode: u8, state: u16) -> Option<dictation_core::polish_styles::Quick> {
    use dictation_core::polish_styles::{quick_key, Mods};
    let key = STYLE_KEYCODES.iter().find(|(c, _)| *c == keycode)?.1;
    // ShiftMask 1, ControlMask 4, Mod1 (Alt) 8, Mod4 (Super) 64.
    quick_key(Mods { alt: state & 8 != 0, shift: state & 1 != 0, ctrl: state & 4 != 0, meta: state & 64 != 0 }, key, false)
}

#[cfg(test)]
mod style_key_tests {
    use dictation_core::polish_styles::Quick;
    #[test]
    fn grabbed_keys_map_to_quick_keys() {
        assert_eq!(super::style_quick(11, 8), Some(Quick::Pick(2)));
        assert_eq!(super::style_quick(19, 8 | 16), Some(Quick::Pick(0)));
        assert_eq!(super::style_quick(114, 8), Some(Quick::Next));
        assert_eq!(super::style_quick(113, 8 | 2), Some(Quick::Prev));
        assert_eq!(super::style_quick(11, 8 | 4), None);
        assert_eq!(super::style_quick(11, 0), None);
        assert_eq!(super::style_quick(38, 8), None);
    }

    #[test]
    fn idle_keys_are_ctrl_alt_digits_only() {
        assert_eq!(super::idle_style_digit(11, 4 | 8), Some(2));
        assert_eq!(super::idle_style_digit(19, 4 | 8 | 16), Some(0), "Num Lock on");
        assert_eq!(super::idle_style_digit(11, 8), None, "Alt alone is the recording's key");
        assert_eq!(super::idle_style_digit(11, 4 | 8 | 1), None);
        assert_eq!(super::idle_style_digit(114, 4 | 8), None, "arrows are not idle keys");
        // Ctrl+Alt+digit is never a recording quick key, so the two never collide.
        assert_eq!(super::style_quick(11, 4 | 8), None);
    }
}
