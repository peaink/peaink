//! The key-term panel's window on X11 (item 572): the single-use helper process the pill starts on a
//! click (`<seat> --keyterms-panel`), so the pill's own process holds nothing for it once it closes
//! (memory first: the resident's memory is the same before the panel opens and after it closes; the
//! panel's is used only while it is open, and given back when the helper exits). What it shows and
//! what each click and key does is [`crate::keyterm_panel`]; this file draws it with [`crate::draw`]
//! (one pixel buffer, PutImage; no toolkit) and runs it.
//!
//! The window is override-redirect, under the pill, like the pill's menu ([`crate::menu`]): no window
//! manager places, decorates or focuses it, and the person's window keeps the focus, so nothing a
//! dictation pastes can land in the panel. While it is open it holds the keyboard and the pointer by
//! X grabs, as the menu and the rename field do: typing goes to the panel, and a press anywhere else
//! (on the pill too) closes it. The keys reader is evdev, which no X grab hides, so a double tap still
//! starts a dictation, and the pill closes the panel first; Super+V, which the grab hides from the
//! desktop, is passed to the pill.
//!
//! Its input is one line from the pill ([`Spec`]: the pill's place and size and the click's time),
//! then `frame X TOP W H` when the pill moves or changes size (the panel follows) and `close`; the end
//! of its input closes it too (the pill is gone). With `DICTATION_KEYTERM_PANEL_PROBE=1` it grabs
//! nothing and takes the test commands of the Mac's panel (`add`, `change`, `kind`, `pick`, `type`, `remove`,
//! `drop`, `cancel`, `sort`, `dump`, `shot`) plus `click X Y` and `key KEYSYM`, each acting through the same
//! functions a click or a key does, and answers each with one JSON line on stdout.
//!
//! Each save is written at once (the dictation reads the files at its next use) and committed on a
//! thread of its own (`chore(keyterms): …`, `Edited-By: keyterm-panel`, pushed); a close waits for a
//! commit in flight, at most [`COMMIT_WAIT_S`] seconds, before the process exits. It also closes after
//! [`IDLE_TIMEOUT_S`] seconds untouched.

use crate::draw::{rgb, Canvas, Fonts, Rgb};
use crate::keyterm_panel::{self as km, Act, Focus, Hit, Model, Rect, Spec, COMMIT_WAIT_S, IDLE_TIMEOUT_S, SOURCE};
use crate::name_field::{Field, Key};
use crate::x11::{OldClipboard, X};
use dictation_core::keyterm_panel::{self as kp, Saved, Session};
use std::io::Write;
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::*;
use x11rb::protocol::Event;
use x11rb::wrapper::ConnectionExt as _;

const BG: Rgb = rgb(0x1f, 0x1f, 0x24);
const BORDER: Rgb = rgb(0x3a, 0x3a, 0x44);
const FG: Rgb = rgb(0xec, 0xec, 0xf2);
const DIM: Rgb = rgb(0x9d, 0x9d, 0xa8);
const GREY: Rgb = rgb(0x74, 0x74, 0x80);
const CHIP: Rgb = rgb(0x34, 0x34, 0x3d);
const CHIP_ON: Rgb = rgb(0x1f, 0x4e, 0x66);
const FOCUS: Rgb = rgb(0x64, 0xd2, 0xff);
const FIELD_BG: Rgb = rgb(0x13, 0x13, 0x17);
const ROW_ALT: Rgb = rgb(0x25, 0x25, 0x2b);
const SELECTED: Rgb = rgb(0x2b, 0x45, 0x5a);
const MENU_BG: Rgb = rgb(0x2a, 0x2a, 0x31);
const MENU_HOT: Rgb = rgb(0x3d, 0x5a, 0x9e);
const ERROR: Rgb = rgb(0xff, 0x8c, 0x80);
const PX_HEAD: f32 = 14.0;
const PX_ROW: f32 = 13.0;
const PX_SMALL: f32 = 12.0;
const PX_STATUS: f32 = 11.5;
const PLACEHOLDER: &str = "Add a name, term or email address";

/// The window's instance name (WM_CLASS), which the tests look for.
pub const WINDOW_INSTANCE: &str = "keyterm-panel";

pub struct Options {
    /// Test hooks on, no grab (`DICTATION_KEYTERM_PANEL_PROBE=1`).
    pub probe: bool,
    /// The seat's log.
    pub log: Box<dyn Fn(&str)>,
    /// Super+V: ask the pill for a dictation (its control socket's `toggle`).
    pub toggle: Box<dyn Fn()>,
}

/// One line drawn vertically centred in `r` at x `x`; the x after it.
fn text_in(cv: &mut Canvas, fonts: &mut Fonts, x: f32, r: Rect, s: &str, size: f32, c: Rgb) -> f32 {
    fonts.draw(cv, x, r.y + (r.h - fonts.height(size)) / 2.0, s, size, c)
}

/// The part of a field's text that fits `max` pixels with the caret in view: (shown, before the caret).
fn field_view(fonts: &mut Fonts, text: &str, before: &str, size: f32, max: f32) -> (String, String) {
    let mut start = 0;
    let chars: Vec<char> = text.chars().collect();
    let nb = before.chars().count();
    while start < nb && fonts.width(&chars[start..nb].iter().collect::<String>(), size) > max - 4.0 {
        start += 1;
    }
    let shown: String = chars[start..].iter().collect();
    (fonts.ellipsize(&shown, size, max), chars[start..nb].iter().collect())
}

/// A button: a plate and its label, centred.
fn button(cv: &mut Canvas, fonts: &mut Fonts, r: Rect, label: &str, bg: Rgb, fg: Rgb) {
    cv.round_rect(r.x, r.y, r.w, r.h, 6.0, bg);
    let l = fonts.ellipsize(label, PX_SMALL, r.w - 14.0);
    let lw = fonts.width(&l, PX_SMALL);
    text_in(cv, fonts, r.x + (r.w - lw) / 2.0, r, &l, PX_SMALL, fg);
}

/// A text field with its text, placeholder and caret; `focused` draws the ring.
fn field(cv: &mut Canvas, fonts: &mut Fonts, r: Rect, f: &crate::name_field::Field, placeholder: &str, focused: bool, size: f32) {
    if focused {
        cv.round_rect(r.x - 1.0, r.y - 1.0, r.w + 2.0, r.h + 2.0, 6.0, FOCUS);
    }
    cv.round_rect(r.x + 1.0, r.y + 1.0, r.w - 2.0, r.h - 2.0, 4.0, FIELD_BG);
    let text = f.text();
    let tx = r.x + 6.0;
    if text.is_empty() {
        if !placeholder.is_empty() {
            let p = fonts.ellipsize(placeholder, size, r.w - 12.0);
            text_in(cv, fonts, tx + 2.0, r, &p, size, GREY);
        }
    } else {
        let (shown, before) = field_view(fonts, &text, &f.before_cursor(), size, r.w - 12.0);
        if f.all_selected() && focused {
            let tw = fonts.width(&shown, size).min(r.w - 10.0);
            cv.round_rect(tx - 2.0, r.y + 4.0, tw + 4.0, r.h - 8.0, 3.0, CHIP_ON);
        }
        text_in(cv, fonts, tx, r, &shown, size, FG);
        if !focused || f.all_selected() {
            return;
        }
        let cx = tx + fonts.width(&before, size) + 1.0;
        cv.round_rect(cx - 1.0, r.y + 5.0, 2.0, r.h - 10.0, 1.0, FOCUS);
        return;
    }
    if focused {
        cv.round_rect(tx, r.y + 5.0, 2.0, r.h - 10.0, 1.0, FOCUS);
    }
}

/// The panel as it is now.
pub fn render(m: &Model, fonts: &mut Fonts) -> Canvas {
    let l = &m.lay;
    let (w, h) = (l.w as usize, l.h as usize);
    let mut cv = Canvas::new(w, h, BG);
    cv.frame(0, 0, w as i32, h as i32, BORDER);
    let s = &m.s;
    // The count, and the close ×.
    text_in(&mut cv, fonts, l.header.x, l.header, &s.header(), PX_HEAD, FG);
    let c = l.close;
    let (cx, cy) = (c.x + c.w / 2.0, c.y + c.h / 2.0);
    cv.line(cx - 5.0, cy - 5.0, cx + 5.0, cy + 5.0, 1.6, DIM);
    cv.line(cx + 5.0, cy - 5.0, cx - 5.0, cy + 5.0, 1.6, DIM);
    // The add row.
    field(&mut cv, fonts, l.field, &m.add, PLACEHOLDER, m.focus == Focus::Field && m.edit.is_none(), PX_ROW);
    for (i, r) in l.kinds.iter().enumerate() {
        let on = i == m.add_kind;
        cv.round_rect(r.x, r.y, r.w, r.h, 6.0, if on { CHIP_ON } else { CHIP });
        let label = km::add_kind_label(i);
        let lw = fonts.width(label, PX_SMALL);
        text_in(&mut cv, fonts, r.x + (r.w - lw) / 2.0, *r, label, PX_SMALL, if on { FG } else { DIM });
    }
    button(&mut cv, fonts, l.add, "Add", rgb(0x23, 0x7f, 0x52), FG);
    // The column titles; the sorted one lit, with its direction.
    let sorted = km::sort_col(s.sort);
    for (i, (key, title)) in kp::COLUMNS.iter().enumerate() {
        let (x, cw) = l.cols[i];
        let r = Rect::new(x, l.thead.y, cw, l.thead.h);
        let on = i == sorted;
        let right = *key == "uses";
        let tw = fonts.width(title, PX_SMALL);
        let tx = if right { x + cw - tw - 18.0 } else { x + 6.0 };
        let end = text_in(&mut cv, fonts, tx, r, title, PX_SMALL, if on { FG } else { DIM });
        if on {
            let (ax, ay) = (end + 5.0, r.y + r.h / 2.0);
            let d = if s.ascending { -2.5 } else { 2.5 };
            cv.line(ax, ay - d, ax + 3.5, ay + d, 1.3, FG);
            cv.line(ax + 3.5, ay + d, ax + 7.0, ay - d, 1.3, FG);
        }
    }
    cv.rect(l.thead.x as i32, l.thead.bottom() as i32, l.thead.w as i32, 1, BORDER);
    // The rows.
    let n = l.visible_rows();
    let selected = m.selected();
    for slot in 0..n {
        let v = m.top + slot;
        let Some(row) = s.row(v) else { break };
        let r = l.row(slot);
        let bg = if Some(v) == selected { SELECTED } else if v % 2 == 1 { ROW_ALT } else { BG };
        if bg != BG {
            cv.rect(r.x as i32, r.y as i32, r.w as i32, r.h as i32, bg);
        }
        let c = if row.editable() { FG } else { GREY };
        for (i, (key, _)) in kp::COLUMNS.iter().enumerate() {
            let cell = l.cell(slot, i);
            if i == 0 {
                if let Some((_, f)) = m.edit.as_ref().filter(|(ev, _)| *ev == v) {
                    field(&mut cv, fonts, Rect::new(cell.x + 1.0, cell.y, cell.w - 4.0, cell.h), f, "", true, PX_ROW);
                    continue;
                }
            }
            let t = s.cell(v, key);
            let room = cell.w - 12.0 - if i == 1 && row.editable() { 10.0 } else { 0.0 };
            let t = fonts.ellipsize(&t, PX_ROW, room);
            if *key == "uses" {
                let tw = fonts.width(&t, PX_ROW);
                text_in(&mut cv, fonts, cell.right() - tw - 8.0, cell, &t, PX_ROW, c);
            } else {
                let end = text_in(&mut cv, fonts, cell.x + 6.0, cell, &t, PX_ROW, c);
                if i == 1 && row.editable() {
                    // A chevron: the kind opens its choices.
                    let (vx, vy) = (end + 5.0, cell.y + cell.h / 2.0 - 1.0);
                    cv.line(vx, vy - 1.5, vx + 3.0, vy + 1.5, 1.2, DIM);
                    cv.line(vx + 3.0, vy + 1.5, vx + 6.0, vy - 1.5, 1.2, DIM);
                }
            }
        }
    }
    if s.is_empty() {
        let r = l.row(0);
        text_in(&mut cv, fonts, r.x + 6.0, r, "No key terms yet: add one above.", PX_ROW, GREY);
    }
    // The scroll bar, when the list is longer than the table.
    if s.len() > n {
        let t = l.track;
        cv.round_rect(t.x, t.y, t.w, t.h, 3.0, ROW_ALT);
        let (ty, th) = m.thumb();
        cv.round_rect(t.x + 1.0, ty, t.w - 2.0, th, 3.0, CHIP_HOT);
    }
    // The kind choices.
    if let Some(v) = m.choices {
        if let Some(slot) = v.checked_sub(m.top).filter(|s| *s < n) {
            let p = l.popup(slot);
            cv.round_rect(p.x - 1.0, p.y - 1.0, p.w + 2.0, p.h + 2.0, 5.0, BORDER);
            cv.round_rect(p.x, p.y, p.w, p.h, 5.0, MENU_BG);
            let current = s.kind_index(v);
            for (i, k) in kp::KINDS.iter().enumerate() {
                let r = l.popup_item(slot, i);
                if i == current {
                    cv.round_rect(r.x, r.y, r.w, r.h, 4.0, MENU_HOT);
                }
                text_in(&mut cv, fonts, r.x + 8.0, r, kp::kind_label(*k), PX_ROW, FG);
            }
        }
    }
    // The status, two lines at most.
    let (status, bad) = &s.status;
    if !status.is_empty() {
        let mut lines = fonts.wrap(status, PX_STATUS, l.status.w);
        if lines.len() > 2 {
            let rest = lines[1..].join(" ");
            lines.truncate(1);
            lines.push(fonts.ellipsize(&rest, PX_STATUS, l.status.w));
        }
        let lh = fonts.height(PX_STATUS).ceil();
        for (i, line) in lines.iter().enumerate() {
            fonts.draw(&mut cv, l.status.x, l.status.y + i as f32 * lh, line, PX_STATUS, if *bad { ERROR } else { DIM });
        }
    }
    // Cancel (a pending drop) and Remove / Drop and add.
    if s.pending.is_some() {
        button(&mut cv, fonts, l.cancel, "Cancel", CHIP, FG);
    }
    let (label, on) = m.action();
    button(&mut cv, fonts, l.action, &label, if on { CHIP_HOT } else { CHIP }, if on { FG } else { GREY });
    cv
}

const CHIP_HOT: Rgb = rgb(0x45, 0x45, 0x50);

fn eventfd() -> RawFd {
    unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) }
}

fn wake(fd: RawFd) {
    let one: u64 = 1;
    unsafe { libc::write(fd, (&one as *const u64).cast(), 8) };
}

fn drain(fd: RawFd) {
    let mut b = [0u8; 64];
    while unsafe { libc::read(fd, b.as_mut_ptr().cast(), b.len()) } > 0 {}
}

struct Win {
    x: X,
    win: Window,
    gc: Gcontext,
    fonts: Fonts,
    m: Model,
    /// The pill as last told, and the work area the panel stays in.
    spec: Spec,
    pos: (i32, i32),
    grabbed: bool,
    probe: bool,
    commits: Arc<AtomicUsize>,
    tx: mpsc::Sender<Vec<dictation_core::add::GitResult>>,
    rx: mpsc::Receiver<Vec<dictation_core::add::GitResult>>,
    wake: RawFd,
    log: Box<dyn Fn(&str)>,
    toggle: Box<dyn Fn()>,
    touched: Instant,
    /// The probe's presses: X times far apart, so no two are a double click unless asked.
    probe_time: u32,
    /// Screen readers (item 912): the panel's tree after every draw; their presses come back as clicks.
    a11y: crate::atspi::Bridge,
    /// What was last announced: the status line.
    said: String,
}

/// The panel's number in its process's screen-reader bridge.
const A11Y_WIN: u32 = 1;

/// The work area (x, y, w, h) of the monitor the pill is on.
fn area_for(x: &X, spec: &Spec) -> (i32, i32, i32, i32) {
    let (cx, cy) = (spec.x + spec.w / 2, spec.top + spec.h / 2);
    let areas = crate::pill::work_areas(x);
    let a = areas.iter().find(|a| (cx as f64) >= a.x && (cx as f64) < a.x + a.w && (cy as f64) >= a.y && (cy as f64) < a.y + a.h).copied().or(areas.first().copied());
    match a {
        Some(a) => (a.x as i32, a.y as i32, a.w as i32, a.h as i32),
        None => crate::pill::home_area(x),
    }
}

impl Win {
    fn place(&self) -> (i32, i32) {
        let area = area_for(&self.x, &self.spec);
        km::place(self.spec.x, self.spec.top, self.spec.top + self.spec.h, self.m.lay.w, area)
    }

    fn draw(&mut self) {
        let cv = render(&self.m, &mut self.fonts);
        crate::pill::put(&self.x, self.win, self.gc, &cv);
        self.speak();
    }

    /// The tree to the screen-reader bridge, and the status line announced when it changes (an error assertively).
    /// The panel holds the keyboard by a grab, never the X focus: its field or row is the screen reader's focus.
    fn speak(&mut self) {
        let mut t = km::accessible(&self.m, self.pos);
        // While it holds the keyboard (its grab) the panel is the active window to a screen reader, which follows focus
        // only in the active window; the X focus never moves.
        t.active = self.grabbed;
        self.a11y.set(A11Y_WIN, t, true);
        let (status, bad) = self.m.s.status.clone();
        if status != self.said {
            if !status.is_empty() {
                self.a11y.announce(A11Y_WIN, &status, bad);
            }
            self.said = status;
        }
    }

    /// What a screen reader asked for, done as the matching click (at the object's middle) or edit; false: close.
    fn requests(&mut self) -> bool {
        for r in self.a11y.pump() {
            self.touched = Instant::now();
            let tree = km::accessible(&self.m, self.pos);
            match r {
                crate::atspi::Request::Act { key, .. } | crate::atspi::Request::Focus { key, .. } => {
                    let Some((x, y, w, h)) = tree.find(&key).and_then(|i| tree.objs[i].rect) else { continue };
                    self.probe_time = self.probe_time.wrapping_add(10_000);
                    let a = self.m.press((x + w / 2) as f32, (y + h / 2) as f32, self.probe_time);
                    if !self.act(a) {
                        return false;
                    }
                }
                crate::atspi::Request::SetText { key, text, .. } if key == "field" => {
                    self.m.add = Field::with_cap("", dictation_core::keyterms::MAX_CHARS);
                    let a = self.m.paste(&text);
                    if !self.act(a) {
                        return false;
                    }
                }
                _ => {}
            }
        }
        true
    }

    /// Takes the keyboard and the pointer (a press elsewhere closes the panel); tries for a second,
    /// as another client's grab (the press that opened the panel, a menu) may still be ending.
    fn grab(&mut self, time: u32) {
        for _ in 0..20 {
            let kb = self.x.conn.grab_keyboard(false, self.win, time, GrabMode::ASYNC, GrabMode::ASYNC).ok().and_then(|c| c.reply().ok()).is_some_and(|r| r.status == GrabStatus::SUCCESS);
            if kb {
                let mask = EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE;
                let ptr = self.x.conn.grab_pointer(true, self.win, mask, GrabMode::ASYNC, GrabMode::ASYNC, x11rb::NONE, x11rb::NONE, time).ok().and_then(|c| c.reply().ok()).is_some_and(|r| r.status == GrabStatus::SUCCESS);
                if ptr {
                    self.grabbed = true;
                    return;
                }
                let _ = self.x.conn.ungrab_keyboard(x11rb::CURRENT_TIME);
            }
            let _ = self.x.conn.flush();
            std::thread::sleep(Duration::from_millis(50));
        }
        (self.log)("[keyterm-panel] another program holds the keyboard or the pointer: the panel is open without its grab (a press elsewhere does not close it; Esc or × does)");
    }

    fn act(&mut self, a: Act) -> bool {
        match a {
            Act::Nothing => {}
            Act::Redraw => self.draw(),
            Act::Commit(sv) => {
                self.commit(sv);
                self.draw();
            }
            Act::Paste => {
                if let Ok(OldClipboard::Text(t)) = self.x.clipboard_text() {
                    let t = String::from_utf8_lossy(&t).into_owned();
                    if self.m.paste(&t) == Act::Redraw {
                        self.draw();
                    }
                }
            }
            Act::Toggle => (self.toggle)(),
            Act::Close => return false,
        }
        true
    }

    fn commit(&mut self, sv: Saved) {
        (self.log)(&match sv.subject.as_str() {
            "" => "[keyterm-panel] committing what an earlier change still owes".to_string(),
            s => format!("[keyterm-panel] saved {} file(s): {s}", sv.files.len()),
        });
        self.commits.fetch_add(1, Ordering::SeqCst);
        let (tx, wake_fd, commits) = (self.tx.clone(), self.wake, self.commits.clone());
        let spawned = std::thread::Builder::new().name("keyterm-panel-commit".into()).spawn(move || {
            let r = dictation_core::add::commit_edited_files(&sv.files, &sv.subject, SOURCE, 5, &|a| std::thread::sleep(Duration::from_secs(1u64 << a.min(4))));
            let _ = tx.send(r);
            commits.fetch_sub(1, Ordering::SeqCst);
            wake(wake_fd);
        });
        if spawned.is_err() {
            self.commits.fetch_sub(1, Ordering::SeqCst);
            (self.log)("[keyterm-panel] the commit could not start: the change is saved, not committed");
        }
    }

    fn committed(&mut self) {
        drain(self.wake);
        let mut any = false;
        while let Ok(r) = self.rx.try_recv() {
            for g in &r {
                (self.log)(&format!("[keyterm-panel] git: commit {:?} pushed {} {}", g.commit, g.pushed, g.reason.as_deref().unwrap_or("")));
            }
            self.m.s.committed(&r);
            any = true;
        }
        if any {
            self.draw();
        }
    }

    /// One X event; false: close.
    fn on_x(&mut self, ev: Event) -> bool {
        match ev {
            Event::Expose(e) if e.window == self.win && e.count == 0 => self.draw(),
            Event::ButtonPress(b) => {
                self.touched = Instant::now();
                let (x, y) = if b.event == self.win { (b.event_x as f32, b.event_y as f32) } else { ((b.root_x as i32 - self.pos.0) as f32, (b.root_y as i32 - self.pos.1) as f32) };
                match b.detail {
                    1 => {
                        let a = self.m.press(x, y, b.time);
                        return self.act(a);
                    }
                    4 | 5 if self.m.hit(x, y) != Hit::Outside => {
                        self.m.scroll(if b.detail == 4 { -3 } else { 3 });
                        self.draw();
                    }
                    // Any other button outside closes it, as a left press does.
                    _ if self.m.hit(x, y) == Hit::Outside => return false,
                    _ => {}
                }
            }
            Event::KeyPress(k) => {
                self.touched = Instant::now();
                let state = u16::from(k.state);
                let keysym = self.x.keysym(k.detail, state);
                let key = Key { keysym, ctrl: state & 4 != 0, alt: state & 8 != 0, sup: state & 0x40 != 0 };
                let a = self.m.key(key);
                return self.act(a);
            }
            Event::MappingNotify(_) => {}
            _ => {}
        }
        true
    }

    /// One line from the pill (or, in probe mode, a test); false: close.
    fn on_line(&mut self, line: &str) -> bool {
        let (verb, rest) = line.split_once(' ').unwrap_or((line, ""));
        match verb {
            "close" => return false,
            "frame" => {
                if let Some(s) = Spec::parse_frame(rest, self.spec.time) {
                    self.spec = s;
                    let p = self.place();
                    if p != self.pos {
                        self.pos = p;
                        let _ = self.x.conn.configure_window(self.win, &ConfigureWindowAux::new().x(p.0).y(p.1).stack_mode(StackMode::ABOVE));
                        let _ = self.x.conn.flush();
                    }
                }
                if self.probe {
                    self.dump();
                }
            }
            _ if self.probe => {
                let go = self.probe_command(verb, rest);
                if go {
                    self.dump();
                }
                return go;
            }
            _ => {}
        }
        true
    }

    fn press_at(&mut self, r: Rect) -> bool {
        self.probe_time = self.probe_time.wrapping_add(10_000);
        let a = self.m.press(r.x + r.w / 2.0, r.y + r.h / 2.0, self.probe_time);
        self.act(a)
    }

    fn cell_of(&mut self, term: &str, col: usize) -> Option<Rect> {
        let v = self.m.s.view_row(term)?;
        self.m.reveal(v);
        Some(self.m.lay.cell(v - self.m.top, col))
    }

    /// The probe's commands: each through the clicks and keys a person would use.
    fn probe_command(&mut self, verb: &str, arg: &str) -> bool {
        const RETURN: u32 = 0xff0d;
        let key = |keysym: u32| Key { keysym, ctrl: false, alt: false, sup: false };
        match verb {
            // type TEXT: the add field emptied, then TEXT typed into it key by key (each character's keysym), as a
            // person's keystrokes arrive: each narrows the table (item 644).
            "type" => {
                self.m.focus = km::Focus::Field;
                self.m.add = crate::name_field::Field::with_cap("", dictation_core::keyterms::MAX_CHARS);
                let _ = self.m.key(key(0xff08)); // a Backspace on the empty field: the query follows it
                for c in arg.chars() {
                    let cp = c as u32;
                    let keysym = if (0x20..=0x7e).contains(&cp) || (0xa0..=0xff).contains(&cp) { cp } else { 0x0100_0000 + cp };
                    let a = self.m.key(key(keysym));
                    self.act(a);
                }
            }
            // pick KIND: a click on the add row's kind (the table shows that kind; Auto all).
            "pick" => {
                let i = kp::ADD_KINDS.iter().position(|x| x.eq_ignore_ascii_case(arg)).unwrap_or(0);
                let r = self.m.lay.kinds[i];
                self.press_at(r);
            }
            // add TERM[\tKIND]: the kind picked, the term typed into the field, then Return.
            "add" => {
                let (t, k) = arg.split_once('\t').unwrap_or((arg, "Auto"));
                let i = kp::ADD_KINDS.iter().position(|x| x.eq_ignore_ascii_case(k)).unwrap_or(0);
                let r = self.m.lay.kinds[i];
                self.press_at(r);
                let f = self.m.lay.field;
                self.press_at(f);
                self.m.add = crate::name_field::Field::with_cap("", dictation_core::keyterms::MAX_CHARS);
                self.m.paste(t);
                let a = self.m.key(key(RETURN));
                return self.act(a);
            }
            // change OLD\tNEW: a double click on the term, the new text over the selected old one, Return.
            "change" => {
                if let Some((old, new)) = arg.split_once('\t') {
                    if let Some(r) = self.cell_of(old, 0) {
                        self.probe_time = self.probe_time.wrapping_add(10_000);
                        let (x, y) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
                        self.m.press(x, y, self.probe_time);
                        self.m.press(x, y, self.probe_time + 100);
                        self.m.paste(new);
                        let a = self.m.key(key(RETURN));
                        return self.act(a);
                    }
                }
            }
            // kind TERM\tKIND: a click on the kind, then on the choice.
            "kind" => {
                if let Some((term, k)) = arg.split_once('\t') {
                    if let Some(r) = self.cell_of(term, 1) {
                        self.press_at(r);
                        if let (Some(v), Some(i)) = (self.m.choices, kp::KINDS.iter().position(|x| kp::kind_label(*x) == k)) {
                            let c = self.m.lay.popup_item(v - self.m.top, i);
                            return self.press_at(c);
                        }
                    }
                }
            }
            // remove TERM / drop TERM: a click on the row, then the bottom button.
            "remove" | "drop" => {
                if let Some(r) = self.cell_of(arg, 2) {
                    self.press_at(r);
                }
                let a = self.m.lay.action;
                return self.press_at(a);
            }
            "cancel" => {
                let a = self.m.escape();
                return self.act(a);
            }
            // sort KEY asc|desc: the column's title clicked until it sorts so.
            "sort" => {
                let (k, dir) = arg.split_once(' ').unwrap_or((arg, "asc"));
                if let Some(c) = kp::COLUMNS.iter().position(|(key, _)| *key == k) {
                    for _ in 0..3 {
                        if km::sort_col(self.m.s.sort) == c && self.m.s.ascending == (dir != "desc") {
                            break;
                        }
                        let (x, w) = self.m.lay.cols[c];
                        let r = Rect::new(x, self.m.lay.thead.y, w, self.m.lay.thead.h);
                        self.press_at(r);
                    }
                }
            }
            "click" => {
                let n: Vec<f32> = arg.split(' ').filter_map(|x| x.parse().ok()).collect();
                if let [x, y] = n.as_slice() {
                    self.probe_time = self.probe_time.wrapping_add(10_000);
                    let a = self.m.press(*x, *y, self.probe_time);
                    return self.act(a);
                }
            }
            "key" => {
                let (k, mods) = arg.split_once(' ').unwrap_or((arg, ""));
                if let Ok(keysym) = u32::from_str_radix(k.trim_start_matches("0x"), 16) {
                    let a = self.m.key(Key { keysym, ctrl: mods.contains("ctrl"), alt: mods.contains("alt"), sup: mods.contains("super") });
                    return self.act(a);
                }
            }
            "shot" => {
                let cv = render(&self.m, &mut self.fonts);
                let _ = std::fs::write(arg, cv.png());
            }
            _ => {}
        }
        true
    }

    fn dump(&self) {
        let v = km::dump(&self.m, (self.pos.0, self.pos.1, self.m.lay.w as i32, self.m.lay.h as i32), self.commits.load(Ordering::SeqCst));
        let mut o = std::io::stdout().lock();
        let _ = o.write_all(format!("{v}\n").as_bytes());
        let _ = o.flush();
    }

    /// An edit in a cell is saved and committed, the window goes, a commit in flight is waited for.
    fn finish(&mut self) {
        self.a11y.remove(A11Y_WIN);
        if let Some(sv) = self.m.closing() {
            self.commit(sv);
        }
        if self.grabbed {
            let _ = self.x.conn.ungrab_pointer(x11rb::CURRENT_TIME);
            let _ = self.x.conn.ungrab_keyboard(x11rb::CURRENT_TIME);
        }
        let _ = self.x.conn.destroy_window(self.win);
        let _ = self.x.conn.flush();
        // A round trip: the server has done the ungrabs and the destroy before the pill hears the window is gone.
        let _ = self.x.conn.get_input_focus().map(|c| c.reply());
        say_hidden();
        let t0 = Instant::now();
        while self.commits.load(Ordering::SeqCst) > 0 && t0.elapsed().as_secs() < COMMIT_WAIT_S {
            std::thread::sleep(Duration::from_millis(50));
        }
        if self.commits.load(Ordering::SeqCst) > 0 {
            (self.log)("[keyterm-panel] closed with a commit still running: the change is saved, and committed when the panel opens next (or by `dictation commit`)");
        }
    }
}

/// Tells the pill the window and its grabs are gone: standard output is pointed at /dev/null, so the pill's end of
/// the pipe reads its end and a delivery waiting for it goes on (item 644).
fn say_hidden() {
    let _ = std::io::stdout().flush();
    // SAFETY: plain descriptor calls on this process's own standard output.
    unsafe {
        let fd = libc::open(c"/dev/null".as_ptr(), libc::O_WRONLY);
        if fd >= 0 {
            libc::dup2(fd, 1);
            libc::close(fd);
        }
    }
}

/// Reads stdin's complete lines (non-blocking); None at its end.
fn read_lines(buf: &mut Vec<u8>) -> Option<Vec<String>> {
    let mut chunk = [0u8; 4096];
    loop {
        let n = unsafe { libc::read(0, chunk.as_mut_ptr().cast(), chunk.len()) };
        if n == 0 {
            return None;
        }
        if n < 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n as usize]);
    }
    let mut out = Vec::new();
    while let Some(i) = buf.iter().position(|b| *b == b'\n') {
        let line: Vec<u8> = buf.drain(..=i).collect();
        out.push(String::from_utf8_lossy(&line[..i]).into_owned());
    }
    Some(out)
}

/// The helper's whole life: the window under the pill, until it closes. Exit 0, 65 when the first line
/// is not a [`Spec`], 69 without an X display.
pub fn run(session: Session, opts: Options) -> i32 {
    let mut first = String::new();
    // The first line is read blocking (the pill writes it at once); the rest through poll.
    let mut b = [0u8; 1];
    while unsafe { libc::read(0, b.as_mut_ptr().cast(), 1) } == 1 && b[0] != b'\n' {
        first.push(b[0] as char);
    }
    let Some(spec) = Spec::parse(&first) else { return 65 };
    unsafe {
        let fl = libc::fcntl(0, libc::F_GETFL);
        libc::fcntl(0, libc::F_SETFL, fl | libc::O_NONBLOCK);
    }
    let x = match X::connect() {
        Ok(x) => x,
        Err(e) => {
            (opts.log)(&format!("[keyterm-panel] {e}"));
            return 69;
        }
    };
    let area = area_for(&x, &spec);
    let width = km::width_for(spec.w as f32, area.2 as f32);
    let (tx, rx) = mpsc::channel();
    let mut w = Win {
        win: 0,
        gc: 0,
        fonts: Fonts::load(),
        m: Model::new(session, width),
        spec,
        pos: (0, 0),
        grabbed: false,
        probe: opts.probe,
        commits: Arc::new(AtomicUsize::new(0)),
        tx,
        rx,
        wake: eventfd(),
        log: opts.log,
        toggle: opts.toggle,
        touched: Instant::now(),
        probe_time: 0,
        a11y: crate::atspi::Bridge::new(dictation_core::brand::DISPLAY_NAME, |_| {}),
        said: String::new(),
        x,
    };
    w.pos = w.place();
    let (ww, wh) = (w.m.lay.w as u16, w.m.lay.h as u16);
    let Ok(win) = w.x.conn.generate_id() else { return 69 };
    let Ok(gc) = w.x.conn.generate_id() else { return 69 };
    let aux = CreateWindowAux::new().override_redirect(1).background_pixel(BG).event_mask(EventMask::EXPOSURE | EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::KEY_PRESS);
    if w.x.conn.create_window(x11rb::COPY_DEPTH_FROM_PARENT, win, w.x.root, w.pos.0 as i16, w.pos.1 as i16, ww, wh, 0, WindowClass::INPUT_OUTPUT, x11rb::COPY_FROM_PARENT, &aux).is_err() {
        return 69;
    }
    let brand = dictation_core::brand::identity::NAME;
    let _ = w.x.conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_CLASS, AtomEnum::STRING, format!("{WINDOW_INSTANCE}\0{brand}\0").as_bytes());
    let _ = w.x.conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_NAME, AtomEnum::STRING, b"Key terms");
    let _ = w.x.conn.change_property8(PropMode::REPLACE, win, w.x.atoms._NET_WM_NAME, w.x.atoms.UTF8_STRING, b"Key terms");
    let _ = w.x.conn.change_property32(PropMode::REPLACE, win, w.x.atoms._NET_WM_WINDOW_TYPE, AtomEnum::ATOM, &[w.x.atoms._NET_WM_WINDOW_TYPE_POPUP_MENU]);
    let _ = w.x.conn.create_gc(gc, win, &CreateGCAux::new());
    w.win = win;
    w.gc = gc;
    let _ = w.x.conn.map_window(win);
    let _ = w.x.conn.configure_window(win, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE));
    let _ = w.x.conn.flush();
    w.draw();
    if let Some(sv) = w.m.s.owed() {
        w.commit(sv);
    }
    if !w.probe {
        w.grab(x11rb::CURRENT_TIME);
    }
    (w.log)(&format!("[keyterm-panel] open: {} rows, {}x{} at {},{}{}", w.m.s.len(), ww, wh, w.pos.0, w.pos.1, if w.grabbed { ", keyboard and pointer held" } else { "" }));
    let mut buf = Vec::new();
    let x_fd = w.x.fd();
    let mut open = true;
    while open {
        // Everything the connection already holds first (a reply's wait may have queued events).
        loop {
            match w.x.next_event() {
                Ok(Some(ev)) => {
                    if w.x.handle_selection(&ev) {
                        continue;
                    }
                    if !w.on_x(ev) {
                        open = false;
                        break;
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    (w.log)(&format!("[keyterm-panel] X connection lost: {e}"));
                    open = false;
                    break;
                }
            }
        }
        if !open {
            break;
        }
        let _ = w.x.flush();
        let idle_left = Duration::from_secs(IDLE_TIMEOUT_S).saturating_sub(w.touched.elapsed());
        if idle_left.is_zero() {
            (w.log)("[keyterm-panel] untouched for 15 minutes: closing");
            break;
        }
        // X, the pill's lines, the commits' wake, then the screen-reader bridge's sockets (none while no screen reader).
        let mut fds: Vec<libc::pollfd> = [x_fd, 0, w.wake].into_iter().chain(w.a11y.fds()).map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }).collect();
        let wait = if w.a11y.pending() { 0 } else { idle_left.as_millis().min(i32::MAX as u128) as i32 + 1 };
        // SAFETY: pollfds for descriptors this process owns, alive across the call.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, wait) };
        if !w.requests() {
            break;
        }
        if n <= 0 {
            continue;
        }
        if fds[2].revents != 0 {
            w.committed();
        }
        if fds[1].revents != 0 {
            match read_lines(&mut buf) {
                None => open = false,
                Some(lines) => {
                    for l in lines {
                        if !w.on_line(l.trim_end_matches('\r')) {
                            open = false;
                            break;
                        }
                    }
                }
            }
        }
    }
    w.finish();
    // The commits' answers that came while closing, for the log.
    w.committed();
    (w.log)("[keyterm-panel] closed");
    0
}
