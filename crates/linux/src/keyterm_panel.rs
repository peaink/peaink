//! The key-term panel under the Linux pill (item 572; the Mac's is item 567): every keyterm the
//! dictation uses, sortable, with add, change and remove in place, the count against the cap, and a
//! choice of the term to drop when the list is full. The rules (what is listed, the sort, what a change
//! writes, refusals, the full list) are dictation-core's `keyterm_panel` [`Session`], the same on every
//! system; this file is the window's layout and what each click or key does to the session, and
//! [`crate::keyterm_panel_window`] draws it on X11 with [`crate::draw`], as the pill is drawn.
//!
//! Platform-free and font-free (every place is a fixed number of pixels), so the layout and the
//! interaction are tested on any host; only the drawing measures text.
//!
//! THE WINDOW. A header line with the count ("12 of 300 names and terms · 1 email address") and a
//! close ×; the add row (a text field, the kind as four small choices, Auto guessing it, and Add); the
//! table (Key term, Kind, List, Uses; a click on a column's title sorts by it, again reverses it); the
//! status line (two lines at most); Cancel (while a full list waits for a drop) and Remove, which reads
//! "Drop and add “X”" while it waits. The contacts list, the built-in entries, drop-ins and overlays are
//! grey and read-only. A double click on an editable term (or Enter, F2) edits it in place, Enter saves
//! and Esc keeps it; a click on an editable kind opens its three choices under it.
//!
//! KEYS. The add field has the keyboard when the panel opens; ↑ ↓ (and Page Up, Page Down, Home, End
//! in the table) move the selection into the table, typing goes back to the field; Delete removes the
//! selected term; Esc ends an edit, closes the kind choices, cancels a pending drop, then closes the
//! panel. Super+V (the seat's toggle, which the panel's keyboard grab hides from the desktop) asks the
//! pill for a dictation, which closes the panel.

use crate::name_field::{Field, Key, Outcome};
use dictation_core::keyterm_panel::{self as kp, Saved, Session, SortBy};
use dictation_core::keyterms::{Kind, MAX_CHARS};

/// The panel's width at least (the pill's when wider) and its height, pixels.
pub const MIN_W: f32 = 480.0;
pub const H: f32 = 380.0;
/// The gap between the pill's bottom edge and the panel's top.
pub const GAP: f32 = 6.0;
/// A panel nobody touched for this long closes itself.
pub const IDLE_TIMEOUT_S: u64 = 900;
/// How long a close waits for a commit in flight.
pub const COMMIT_WAIT_S: u64 = 30;
/// The commit's source (the `Edited-By:` trailer), the Mac's.
pub const SOURCE: &str = "keyterm-panel";
/// One table row's height.
pub const ROW_H: f32 = 20.0;
/// A double click: the second press within this many milliseconds (X server time), on the same cell.
const DOUBLE_MS: u32 = 400;
const PAD: f32 = 12.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }
    pub fn has(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
}

/// Where everything is in a panel `w` pixels wide ([`H`] tall).
#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    pub w: f32,
    pub h: f32,
    pub header: Rect,
    pub close: Rect,
    pub field: Rect,
    pub kinds: [Rect; 4],
    pub add: Rect,
    /// The column titles' row.
    pub thead: Rect,
    /// Each column's x and width ([`kp::COLUMNS`]' order); its y is the title row's or a row's.
    pub cols: [(f32, f32); 4],
    /// Where rows are drawn.
    pub rows: Rect,
    /// The scroll bar's track, right of the rows.
    pub track: Rect,
    pub status: Rect,
    pub cancel: Rect,
    pub action: Rect,
}

impl Layout {
    pub fn new(w: f32) -> Layout {
        let w = w.max(MIN_W).round();
        let h = H;
        let kind_w = 50.0;
        let add_w = 56.0;
        let kinds_x = w - PAD - add_w - 8.0 - 4.0 * kind_w - 6.0;
        let mut kinds = [Rect::new(0.0, 0.0, 0.0, 0.0); 4];
        for (i, k) in kinds.iter_mut().enumerate() {
            *k = Rect::new(kinds_x + i as f32 * (kind_w + 2.0), 37.0, kind_w, 24.0);
        }
        let track_w = 8.0;
        let table_w = w - 2.0 * PAD - track_w - 2.0;
        // Kind, list and uses fixed; the term takes the rest.
        let fixed = [64.0, 72.0, 52.0];
        let term_w = table_w - fixed.iter().sum::<f32>();
        let mut cols = [(PAD, term_w), (0.0, 0.0), (0.0, 0.0), (0.0, 0.0)];
        let mut x = PAD + term_w;
        for (i, fw) in fixed.iter().enumerate() {
            cols[i + 1] = (x, *fw);
            x += fw;
        }
        let rows_y = 92.0;
        let rows_h = ((h - 74.0 - rows_y) / ROW_H).floor() * ROW_H;
        Layout {
            w,
            h,
            header: Rect::new(PAD, 8.0, w - 2.0 * PAD - 30.0, 22.0),
            close: Rect::new(w - PAD - 24.0, 7.0, 24.0, 24.0),
            field: Rect::new(PAD, 36.0, kinds_x - PAD - 8.0, 26.0),
            kinds,
            add: Rect::new(w - PAD - add_w, 37.0, add_w, 24.0),
            thead: Rect::new(PAD, 70.0, table_w, 20.0),
            cols,
            rows: Rect::new(PAD, rows_y, table_w, rows_h),
            track: Rect::new(w - PAD - track_w, rows_y, track_w, rows_h),
            status: Rect::new(PAD, h - 70.0, w - 2.0 * PAD, 30.0),
            cancel: Rect::new(PAD, h - 34.0, 80.0, 26.0),
            action: Rect::new(w - PAD - 220.0, h - 34.0, 220.0, 26.0),
        }
    }

    /// How many rows the table shows at once.
    pub fn visible_rows(&self) -> usize {
        (self.rows.h / ROW_H) as usize
    }

    /// The `slot`th visible row's rectangle.
    pub fn row(&self, slot: usize) -> Rect {
        Rect::new(self.rows.x, self.rows.y + slot as f32 * ROW_H, self.rows.w, ROW_H)
    }

    /// A column's cell in the `slot`th visible row.
    pub fn cell(&self, slot: usize, col: usize) -> Rect {
        let (x, w) = self.cols[col];
        Rect::new(x, self.rows.y + slot as f32 * ROW_H, w, ROW_H)
    }

    /// The kind choices under (or, near the bottom, over) the kind cell of the `slot`th visible row.
    pub fn popup(&self, slot: usize) -> Rect {
        let c = self.cell(slot, 1);
        let h = kp::KINDS.len() as f32 * ROW_H + 4.0;
        let y = if c.bottom() + h <= self.rows.bottom() { c.bottom() } else { c.y - h };
        Rect::new(c.x, y, c.w + 16.0, h)
    }

    pub fn popup_item(&self, slot: usize, i: usize) -> Rect {
        let p = self.popup(slot);
        Rect::new(p.x + 2.0, p.y + 2.0 + i as f32 * ROW_H, p.w - 4.0, ROW_H)
    }
}

/// Where the panel goes for a pill at (`pill_x`, `pill_bottom`) `pill_w` wide: under it, left edges
/// lined up, inside `area` (the work area of the pill's monitor: x, y, w, h); over the pill when there
/// is no room under it (`pill_top` is its top edge). Returns the panel's top-left corner.
pub fn place(pill_x: i32, pill_top: i32, pill_bottom: i32, w: f32, area: (i32, i32, i32, i32)) -> (i32, i32) {
    let (ax, ay, aw, ah) = area;
    let (w, h) = (w as i32, H as i32);
    let x = pill_x.min(ax + aw - w).max(ax);
    let below = pill_bottom + GAP as i32;
    let y = if below + h <= ay + ah { below } else { (pill_top - GAP as i32 - h).max(ay) };
    (x, y)
}

/// The panel's width for a pill `pill_w` wide on a work area `area_w` wide.
pub fn width_for(pill_w: f32, area_w: f32) -> f32 {
    pill_w.max(MIN_W).min((area_w - 16.0).max(MIN_W))
}

/// What a point of the panel is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    Close,
    Field,
    /// One of the add row's kinds (index into Auto, Name, Term, Email).
    AddKind(usize),
    Add,
    /// A column's title.
    Title(usize),
    /// A cell: the view row and the column.
    Cell(usize, usize),
    /// One of the open kind choices.
    Choice(usize),
    Track,
    Cancel,
    Action,
    /// Inside the panel, on nothing that acts.
    Inside,
    Outside,
}

/// Where the keyboard goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Field,
    Table,
}

/// What the window does after an event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Act {
    Nothing,
    Redraw,
    /// Saved: redraw, and commit it on a thread (git may push).
    Commit(Saved),
    /// Ctrl+V: read the clipboard, then [`Model::paste`].
    Paste,
    /// Super+V: ask the pill for a dictation (which closes the panel).
    Toggle,
    Close,
}

/// The panel's state: the session, the add row, the selection, the scroll, an edit in a cell and the
/// open kind choices.
pub struct Model {
    pub s: Session,
    pub lay: Layout,
    pub add: Field,
    /// Index into Auto, Name, Term, Email.
    pub add_kind: usize,
    pub focus: Focus,
    /// The selected term (kept across sorts and saves).
    selected: Option<String>,
    /// The first row shown.
    pub top: usize,
    /// A term being edited in place: its view row and the field.
    pub edit: Option<(usize, Field)>,
    /// The view row whose kind choices are open.
    pub choices: Option<usize>,
    /// The last press on a cell (time, view row, column), for a double click.
    last_press: Option<(u32, usize, usize)>,
}

/// The labels of the add row's kinds.
pub fn add_kind_label(i: usize) -> &'static str {
    kp::ADD_KINDS.get(i).copied().unwrap_or("Auto")
}

/// The sort key's column index.
pub fn sort_col(by: SortBy) -> usize {
    kp::COLUMNS.iter().position(|(k, _)| SortBy::from_key(k) == Some(by)).unwrap_or(0)
}

impl Model {
    pub fn new(s: Session, width: f32) -> Model {
        Model { s, lay: Layout::new(width), add: Field::with_cap("", MAX_CHARS), add_kind: 0, focus: Focus::Field, selected: None, top: 0, edit: None, choices: None, last_press: None }
    }

    /// The selected view row, if its term is still listed.
    pub fn selected(&self) -> Option<usize> {
        self.selected.as_deref().and_then(|t| self.s.view_row(t))
    }

    fn select(&mut self, v: Option<usize>) {
        self.selected = v.and_then(|v| self.s.row(v)).map(|r| r.term.clone());
        if let Some(v) = v {
            self.reveal(v);
        }
    }

    /// Scrolls so view row `v` shows.
    pub fn reveal(&mut self, v: usize) {
        let n = self.lay.visible_rows().max(1);
        if v < self.top {
            self.top = v;
        } else if v >= self.top + n {
            self.top = v + 1 - n;
        }
        self.clamp_top();
    }

    fn clamp_top(&mut self) {
        let n = self.lay.visible_rows();
        self.top = self.top.min(self.s.len().saturating_sub(n));
    }

    pub fn scroll(&mut self, rows: i32) {
        self.top = (self.top as i64 + rows as i64).max(0) as usize;
        self.clamp_top();
    }

    /// The bottom button's label, and whether it acts on the selection.
    pub fn action(&self) -> (String, bool) {
        let on = self.selected().and_then(|v| self.s.row(v)).is_some_and(|r| r.editable());
        match &self.s.pending {
            Some((t, _)) => (format!("Drop and add \u{201C}{}\u{201D}", shorten(t, 22)), on),
            None => ("Remove".into(), on),
        }
    }

    /// What is at (x, y) of the panel.
    pub fn hit(&self, x: f32, y: f32) -> Hit {
        let l = &self.lay;
        if x < 0.0 || y < 0.0 || x >= l.w || y >= l.h {
            return Hit::Outside;
        }
        if let Some(v) = self.choices {
            if let Some(slot) = v.checked_sub(self.top) {
                for i in 0..kp::KINDS.len() {
                    if l.popup_item(slot, i).has(x, y) {
                        return Hit::Choice(i);
                    }
                }
                if l.popup(slot).has(x, y) {
                    return Hit::Inside;
                }
            }
        }
        if l.close.has(x, y) {
            return Hit::Close;
        }
        if l.field.has(x, y) {
            return Hit::Field;
        }
        if let Some(i) = l.kinds.iter().position(|r| r.has(x, y)) {
            return Hit::AddKind(i);
        }
        if l.add.has(x, y) {
            return Hit::Add;
        }
        if l.thead.has(x, y) {
            return l.cols.iter().position(|(cx, cw)| x >= *cx && x < cx + cw).map(Hit::Title).unwrap_or(Hit::Inside);
        }
        if l.rows.has(x, y) {
            let slot = ((y - l.rows.y) / ROW_H) as usize;
            let v = self.top + slot;
            if v < self.s.len() {
                let col = l.cols.iter().position(|(cx, cw)| x >= *cx && x < cx + cw).unwrap_or(0);
                return Hit::Cell(v, col);
            }
            return Hit::Inside;
        }
        if l.track.has(x, y) {
            return Hit::Track;
        }
        if self.s.pending.is_some() && l.cancel.has(x, y) {
            return Hit::Cancel;
        }
        if l.action.has(x, y) {
            return Hit::Action;
        }
        Hit::Inside
    }

    /// A left press at (x, y) at X time `time`.
    pub fn press(&mut self, x: f32, y: f32, time: u32) -> Act {
        let h = self.hit(x, y);
        // Closing ends an edit in a cell, saved, where the window closes ([`Model::closing`]), so its commit is not lost.
        if matches!(h, Hit::Outside | Hit::Close) {
            return Act::Close;
        }
        // A press anywhere but in the cell being edited ends the edit, saved (as the Mac's table does).
        let mut out = Act::Redraw;
        if self.edit.as_ref().is_some_and(|(v, _)| h != Hit::Cell(*v, 0)) {
            out = self.end_edit(true);
        }
        if !matches!(h, Hit::Choice(_)) && self.choices.is_some() {
            self.choices = None;
            if !matches!(h, Hit::Cell(_, 1)) {
                return out.or(Act::Redraw);
            }
        }
        let then = self.last_press.take();
        let saved = match h {
            Hit::Outside | Hit::Close => return Act::Close,
            Hit::Field => {
                self.focus = Focus::Field;
                None
            }
            Hit::AddKind(i) => {
                // The next term's kind, and the only kind the table shows (Auto: all).
                self.add_kind = i;
                self.s.set_add_kind(i);
                self.top = 0;
                None
            }
            Hit::Add => self.add_from_field(),
            Hit::Title(c) => {
                let key = kp::COLUMNS[c].0;
                let by = SortBy::from_key(key).unwrap_or(SortBy::Term);
                // Again on the same column reverses it; a new column starts ascending, uses most first.
                let asc = if self.s.sort == by { !self.s.ascending } else { key != "uses" };
                self.s.set_sort(by, asc);
                None
            }
            Hit::Cell(v, col) => {
                self.focus = Focus::Table;
                let again = then.is_some_and(|(t, pv, pc)| pv == v && pc == col && time.wrapping_sub(t) <= DOUBLE_MS);
                self.select(Some(v));
                self.last_press = Some((time, v, col));
                if col == 0 && again && self.s.editable(v, "term") && self.edit.is_none() {
                    self.begin_edit(v);
                } else if col == 1 && self.s.editable(v, "kind") {
                    self.choices = Some(v);
                }
                None
            }
            Hit::Choice(i) => {
                let v = self.choices.take();
                v.and_then(|v| self.s.change_kind(v, kp::KINDS[i]))
            }
            Hit::Track => {
                // A page up or down, towards the press.
                let n = self.lay.visible_rows() as i32;
                let thumb = self.thumb();
                if y < thumb.0 { self.scroll(-n) } else if y >= thumb.0 + thumb.1 { self.scroll(n) }
                None
            }
            Hit::Cancel => {
                self.s.cancel_drop();
                None
            }
            Hit::Action => self.remove_selected(),
            Hit::Inside => None,
        };
        match saved {
            Some(sv) => Act::Commit(sv),
            None => out,
        }
    }

    /// The scroll bar's thumb: its top and height inside the track.
    pub fn thumb(&self) -> (f32, f32) {
        let t = &self.lay.track;
        let n = self.s.len().max(1) as f32;
        let shown = self.lay.visible_rows() as f32;
        if n <= shown {
            return (t.y, t.h);
        }
        let h = (t.h * shown / n).max(16.0);
        (t.y + (t.h - h) * self.top as f32 / (n - shown), h)
    }

    pub fn begin_edit(&mut self, v: usize) {
        if let Some(r) = self.s.row(v) {
            self.edit = Some((v, Field::with_cap(&r.term, MAX_CHARS)));
            self.focus = Focus::Table;
            self.reveal(v);
        }
    }

    /// Ends an edit in a cell: saved (the term changed in place) or kept as it was.
    pub fn end_edit(&mut self, save: bool) -> Act {
        let Some((v, f)) = self.edit.take() else { return Act::Nothing };
        if !save {
            return Act::Redraw;
        }
        let term = f.text();
        let keep = term.split_whitespace().collect::<Vec<_>>().join(" ");
        let saved = self.s.change_term(v, &term);
        if saved.is_some() {
            self.selected = Some(keep);
        }
        saved.map(Act::Commit).unwrap_or(Act::Redraw)
    }

    /// Add from the field (Return or Add): saved and the field emptied, or a full list waits for a drop
    /// (the least used editable term selected), or the refusal in the status line.
    pub fn add_from_field(&mut self) -> Option<Saved> {
        let term = self.add.text();
        if term.trim().is_empty() {
            return None;
        }
        let keep = term.split_whitespace().collect::<Vec<_>>().join(" ");
        let saved = self.s.add(&term, kp::add_kind(self.add_kind));
        if saved.is_some() {
            self.add = Field::with_cap("", MAX_CHARS);
            self.selected = Some(keep);
            if let Some(v) = self.selected() {
                self.reveal(v);
            }
        } else if self.s.pending.is_some() {
            // Drop mode: the least used editable term is selected, ready to drop.
            let first = (0..self.s.len()).find(|v| self.s.row(*v).is_some_and(|r| r.editable() && r.kind != Kind::Email));
            self.top = 0;
            self.select(first);
        }
        saved
    }

    /// Remove the selected term, or (a full list waiting) drop it and add the pending one.
    pub fn remove_selected(&mut self) -> Option<Saved> {
        let v = self.selected()?;
        if !self.s.row(v).is_some_and(|r| r.editable()) {
            // The session words why (the list is read-only).
            return if self.s.pending.is_some() { self.s.drop_and_add(v) } else { self.s.remove(v) };
        }
        let next = self.s.row(v + 1).map(|r| r.term.clone());
        let saved = if let Some((t, _)) = self.s.pending.clone() {
            let r = self.s.drop_and_add(v);
            if r.is_some() {
                self.add = Field::with_cap("", MAX_CHARS);
                self.selected = Some(t);
            }
            r
        } else {
            let r = self.s.remove(v);
            if r.is_some() {
                self.selected = next;
            }
            r
        };
        if let Some(v) = self.selected() {
            self.reveal(v);
        }
        self.clamp_top();
        saved
    }

    /// Esc: an edit ends unsaved, then the kind choices close, then a pending drop is cancelled, then the
    /// panel closes.
    pub fn escape(&mut self) -> Act {
        if self.edit.is_some() {
            return self.end_edit(false);
        }
        if self.choices.take().is_some() {
            return Act::Redraw;
        }
        if self.s.pending.is_some() {
            self.s.cancel_drop();
            return Act::Redraw;
        }
        Act::Close
    }

    /// A key press (an X keysym and the modifiers).
    /// A key: what it does, and the table narrowed to what the add field holds after it (item 644).
    pub fn key(&mut self, k: Key) -> Act {
        let a = self.key_inner(k);
        if self.sync_query() { a.or(Act::Redraw) } else { a }
    }

    /// The add field's text as the session's query (live search, item 644): the table shows the terms it
    /// matches from the top. True when it changed.
    fn sync_query(&mut self) -> bool {
        if self.edit.is_some() {
            return false;
        }
        let t = self.add.text();
        if t == self.s.query {
            return false;
        }
        self.s.set_query(&t);
        self.top = 0;
        true
    }

    fn key_inner(&mut self, k: Key) -> Act {
        const ESC: u32 = 0xff1b;
        const RET: u32 = 0xff0d;
        const KP_RET: u32 = 0xff8d;
        const UP: u32 = 0xff52;
        const DOWN: u32 = 0xff54;
        const PG_UP: u32 = 0xff55;
        const PG_DOWN: u32 = 0xff56;
        const HOME: u32 = 0xff50;
        const END: u32 = 0xff57;
        const DEL: u32 = 0xffff;
        const BACKSPACE: u32 = 0xff08;
        const F2: u32 = 0xffbf;
        const TAB: u32 = 0xff09;
        if k.sup && (k.keysym | 0x20) == 0x76 {
            return Act::Toggle;
        }
        if k.keysym == ESC {
            return self.escape();
        }
        if let Some((_, f)) = self.edit.as_mut() {
            return match f.key(k) {
                Outcome::Save(_) => self.end_edit(true),
                Outcome::Cancel => self.end_edit(false),
                Outcome::Paste => Act::Paste,
                Outcome::Changed => Act::Redraw,
                Outcome::Ignored => Act::Nothing,
            };
        }
        if k.keysym == TAB {
            self.focus = if self.focus == Focus::Field { Focus::Table } else { Focus::Field };
            if self.focus == Focus::Table && self.selected().is_none() && !self.s.is_empty() {
                self.select(Some(self.top));
            }
            return Act::Redraw;
        }
        let n = self.lay.visible_rows().max(1);
        let len = self.s.len();
        let moved = |cur: Option<usize>, by: i64| -> Option<usize> {
            if len == 0 {
                return None;
            }
            Some(match cur {
                Some(c) => (c as i64 + by).clamp(0, len as i64 - 1) as usize,
                None => 0,
            })
        };
        match (self.focus, k.keysym) {
            (_, UP) | (_, DOWN) => {
                self.focus = Focus::Table;
                let v = moved(self.selected(), if k.keysym == UP { -1 } else { 1 });
                self.select(v);
                Act::Redraw
            }
            (Focus::Table, PG_UP) | (Focus::Table, PG_DOWN) => {
                let v = moved(self.selected(), if k.keysym == PG_UP { -(n as i64) } else { n as i64 });
                self.select(v);
                Act::Redraw
            }
            (Focus::Table, HOME) => {
                let v = moved(Some(0), 0);
                self.select(v);
                Act::Redraw
            }
            (Focus::Table, END) => {
                let v = moved(Some(len.saturating_sub(1)), 0);
                self.select(v);
                Act::Redraw
            }
            (Focus::Table, DEL) | (Focus::Table, BACKSPACE) => match self.remove_selected() {
                Some(sv) => Act::Commit(sv),
                None => Act::Redraw,
            },
            (Focus::Table, RET) | (Focus::Table, KP_RET) | (Focus::Table, F2) => {
                if self.s.pending.is_some() {
                    return self.remove_selected().map(Act::Commit).unwrap_or(Act::Redraw);
                }
                if let Some(v) = self.selected().filter(|v| self.s.editable(*v, "term")) {
                    self.begin_edit(v);
                }
                Act::Redraw
            }
            (Focus::Field, RET) | (Focus::Field, KP_RET) => self.add_from_field().map(Act::Commit).unwrap_or(Act::Redraw),
            (focus, _) => {
                // Typing in the table goes to the add field (the field gets the keyboard back).
                let was = focus;
                self.focus = Focus::Field;
                match self.add.key(k) {
                    Outcome::Changed => Act::Redraw,
                    Outcome::Paste => Act::Paste,
                    Outcome::Save(_) | Outcome::Cancel => Act::Redraw,
                    Outcome::Ignored => {
                        self.focus = was;
                        Act::Nothing
                    }
                }
            }
        }
    }

    /// The panel closes, for whatever reason (a press outside, ×, Esc, the pill's `close`, the idle timeout): an edit
    /// in a cell ends saved, as the Mac's does; the save to commit, if any.
    pub fn closing(&mut self) -> Option<Saved> {
        match self.end_edit(true) {
            Act::Commit(sv) => Some(sv),
            _ => None,
        }
    }

    /// Pasted text into the field that has the keyboard.
    pub fn paste(&mut self, text: &str) -> Act {
        let f = match self.edit.as_mut() {
            Some((_, f)) => f,
            None => &mut self.add,
        };
        let a = match f.insert(text) {
            Outcome::Changed => Act::Redraw,
            _ => Act::Nothing,
        };
        if self.sync_query() { a.or(Act::Redraw) } else { a }
    }
}

impl Act {
    /// `self` unless it is Nothing or Redraw, then `other`.
    fn or(self, other: Act) -> Act {
        match self {
            Act::Nothing | Act::Redraw => other,
            a => a,
        }
    }
}

/// Text cut to `n` characters with "…".
/// A field as screen readers get it: its text, the caret and the selection, in characters.
pub fn field_text(f: &Field) -> crate::atspi::Text {
    let n = f.text().chars().count();
    let caret = f.before_cursor().chars().count();
    crate::atspi::Text { content: f.text(), caret, selection: f.all_selected().then_some((0, n)).filter(|_| n > 0), editable: true }
}

/// The panel as screen readers get it (item 912): the count, the add field (a text entry: its text, caret and
/// selection) with its kinds and Add, the terms as a list whose rows read "term, kind, list, uses" (the visible ones,
/// the selection marked), the status line and the buttons. The keyboard's place is the focus: the field, else the
/// selected row (or the term being edited in place). `origin` is the panel's top-left corner on the screen.
pub fn accessible(m: &Model, origin: (i32, i32)) -> crate::atspi::Tree {
    use crate::atspi::{role, state, Obj, Tree};
    let l = &m.lay;
    let r = |x: &Rect| Some((x.x as i32, x.y as i32, x.w.ceil() as i32, x.h.ceil() as i32));
    let mut t = Tree::new("panel", role::WINDOW, "Key terms", (origin.0, origin.1, l.w as i32, l.h as i32));
    t.origin = origin;
    let mut head = Obj::new("count", role::LABEL, m.s.header());
    head.rect = r(&l.header);
    t.push(0, head);
    let mut f = Obj::new("field", role::ENTRY, "Add or search a key term");
    f.rect = r(&l.field);
    f.text = Some(field_text(&m.add));
    f.set(state::EDITABLE, true).set(state::FOCUSABLE, true).set(state::SINGLE_LINE, true);
    let fi = t.push(0, f);
    for (i, k) in l.kinds.iter().enumerate() {
        let mut o = Obj::new(format!("kind:{i}"), role::RADIO_BUTTON, add_kind_label(i));
        o.rect = r(k);
        o.set(state::CHECKABLE, true).set(state::CHECKED, m.add_kind == i);
        o.actions = vec!["click"];
        t.push(0, o);
    }
    let mut add = Obj::new("add", role::PUSH_BUTTON, "Add");
    add.rect = r(&l.add);
    add.actions = vec!["click"];
    t.push(0, add);
    let mut list = Obj::new("terms", role::LIST, "Key terms");
    list.rect = r(&l.rows);
    let li = t.push(0, list);
    let sel = m.selected();
    let mut focus = (m.focus == Focus::Field).then_some(fi);
    for slot in 0..l.visible_rows() {
        let v = m.top + slot;
        let Some(row) = m.s.row(v) else { break };
        let cells: Vec<String> = kp::COLUMNS.iter().map(|(k, _)| m.s.cell(v, k)).collect();
        let mut o = Obj::new(format!("row:{}", row.term), role::LIST_ITEM, cells.join(", "));
        o.rect = r(&l.row(slot));
        o.set(state::SELECTABLE, true).set(state::SELECTED, sel == Some(v)).set(state::FOCUSABLE, true).set(state::READ_ONLY, !row.editable());
        if let Some((ev, ef)) = &m.edit {
            if *ev == v {
                o.role = role::ENTRY;
                o.name = row.term.clone();
                o.text = Some(field_text(ef));
                o.set(state::EDITABLE, true);
            }
        }
        let oi = t.push(li, o);
        if m.focus == Focus::Table && sel == Some(v) {
            focus = Some(oi);
        }
    }
    let (status, bad) = &m.s.status;
    if !status.is_empty() {
        let mut st = Obj::new("status", role::STATUS_BAR, status.clone());
        st.rect = r(&l.status);
        st.attributes.push(("tone", if *bad { "error".into() } else { "info".into() }));
        t.push(0, st);
    }
    if m.s.pending.is_some() {
        let mut c = Obj::new("cancel", role::PUSH_BUTTON, "Cancel");
        c.rect = r(&l.cancel);
        c.actions = vec!["click"];
        t.push(0, c);
    }
    let (label, on) = m.action();
    let mut a = Obj::new("action", role::PUSH_BUTTON, label);
    a.rect = r(&l.action);
    a.actions = vec!["click"];
    a.set(state::SENSITIVE, on).set(state::ENABLED, on);
    t.push(0, a);
    let mut close = Obj::new("close", role::PUSH_BUTTON, "Close");
    close.rect = r(&l.close);
    close.actions = vec!["click"];
    t.push(0, close);
    t.focus = focus;
    t
}

pub fn shorten(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { format!("{}…", s.chars().take(n.saturating_sub(1)).collect::<String>()) }
}

/// The opening line the pill sends the panel: the pill's place and size and the click's X time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spec {
    pub x: i32,
    pub top: i32,
    pub w: i32,
    pub h: i32,
    pub time: u32,
}

impl Spec {
    pub fn line(&self) -> String {
        format!("{{\"x\": {}, \"top\": {}, \"w\": {}, \"h\": {}, \"time\": {}}}", self.x, self.top, self.w, self.h, self.time)
    }
    pub fn parse(line: &str) -> Option<Spec> {
        let v: serde_json::Value = serde_json::from_str(line).ok()?;
        let n = |k: &str| v[k].as_i64();
        Some(Spec { x: n("x")? as i32, top: n("top")? as i32, w: n("w").unwrap_or(MIN_W as i64) as i32, h: n("h").unwrap_or(26) as i32, time: n("time").unwrap_or(0) as u32 })
    }
    /// `frame X TOP W H`: the pill moved or changed size.
    pub fn frame_line(&self) -> String {
        format!("frame {} {} {} {}", self.x, self.top, self.w, self.h)
    }
    pub fn parse_frame(rest: &str, time: u32) -> Option<Spec> {
        let n: Vec<i32> = rest.split(' ').filter_map(|x| x.parse().ok()).collect();
        match n.as_slice() {
            [x, top, w, h] => Some(Spec { x: *x, top: *top, w: *w, h: *h, time }),
            _ => None,
        }
    }
}

/// The state as the window shows it, one JSON object (the probe's answer; the Mac's fields).
pub fn dump(m: &Model, frame: (i32, i32, i32, i32), commits: usize) -> serde_json::Value {
    let s = &m.s;
    let rows: Vec<serde_json::Value> = (0..s.len()).map(|v| serde_json::json!([s.cell(v, "term"), s.cell(v, "kind"), s.cell(v, "source"), s.cell(v, "uses")])).collect();
    let (button, enabled) = m.action();
    serde_json::json!({
        "header": s.header(), "status": s.status.0, "error": s.status.1,
        "rows": rows, "table_rows": s.len(), "shown": m.lay.visible_rows().min(s.len()), "top": m.top,
        "selected": m.selected().map(|v| s.cell(v, "term")),
        "button": button, "button_enabled": enabled, "cancel_shown": s.pending.is_some(), "pending": s.pending.as_ref().map(|p| p.0.clone()),
        "sort": [kp::COLUMNS[sort_col(s.sort)].0, if s.ascending { "asc" } else { "desc" }],
        "matches": (0..m.s.len()).map(|v| m.s.match_at(v).map(|x| format!("{x:?}"))).collect::<Vec<_>>(),
        "field": m.add.text(), "add_kind": add_kind_label(m.add_kind), "focus": if m.focus == Focus::Field { "field" } else { "table" },
        "editing": m.edit.as_ref().map(|(v, f)| serde_json::json!([s.cell(*v, "term"), f.text()])), "choices": m.choices.map(|v| s.cell(v, "term")),
        "frame": [frame.0, frame.1, frame.2, frame.3], "commits_in_flight": commits,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dictation_core::layers::{resolve, FolderConfig, Kind as LKind};
    use std::path::{Path, PathBuf};

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("kt-linux-panel-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn entries(terms: &[(&str, &str)]) -> String {
        let mut s = String::from("schema = 1\n");
        for (t, k) in terms {
            s.push_str(&format!("[[keyterm]]\nterm = {t:?}\nkind = {k:?}\n"));
        }
        s
    }

    fn model(d: &Path) -> Model {
        let mut cfg = FolderConfig::default();
        cfg.builtin.insert(LKind::Keyterms, false);
        let r = resolve(LKind::Keyterms, d, d, &cfg, &|_| None);
        Model::new(Session::new(r, Box::new(|_| 0)), 480.0)
    }

    fn setup(tag: &str) -> PathBuf {
        let d = scratch(tag);
        std::fs::write(d.join("keyterms-common.toml"), entries(&[("Inkwire", "term"), ("ClickHouse", "term")])).unwrap();
        std::fs::write(d.join("keyterms.toml"), entries(&[("Tailscale", "term")])).unwrap();
        std::fs::write(d.join("keyterms-contacts.toml"), entries(&[("Jane Doe", "name")])).unwrap();
        d
    }

    fn typed(m: &mut Model, s: &str) {
        for c in s.chars() {
            m.key(Key { keysym: c as u32, ctrl: false, alt: false, sup: false });
        }
    }

    fn key(m: &mut Model, keysym: u32) -> Act {
        m.key(Key { keysym, ctrl: false, alt: false, sup: false })
    }

    fn centre(r: Rect) -> (f32, f32) {
        (r.x + r.w / 2.0, r.y + r.h / 2.0)
    }

    fn terms(m: &Model) -> Vec<String> {
        (0..m.s.len()).map(|v| m.s.cell(v, "term")).collect()
    }

    #[test]
    fn the_layout_fits_and_nothing_overlaps() {
        for w in [480.0, 640.0, 1200.0] {
            let l = Layout::new(w);
            assert!(l.field.right() < l.kinds[0].x && l.kinds[3].right() < l.add.x && l.add.right() <= l.w - PAD, "{l:?}");
            assert!(l.thead.bottom() <= l.rows.y && l.rows.bottom() <= l.status.y && l.status.bottom() <= l.action.y, "{l:?}");
            assert!((l.cols[3].0 + l.cols[3].1 - l.rows.right()).abs() < 0.5, "the columns fill the table");
            assert!(l.rows.right() < l.track.x && l.track.right() <= l.w);
            assert!(l.cancel.right() < l.action.x);
            assert!(l.visible_rows() >= 10, "{}", l.visible_rows());
            assert!(l.popup(0).bottom() <= l.rows.bottom() && l.popup(l.visible_rows() - 1).y >= l.rows.y, "the kind choices stay in the table");
        }
    }

    #[test]
    fn the_panel_hangs_under_the_pill_inside_the_work_area() {
        let area = (0, 30, 1280, 770);
        assert_eq!(place(400, 36, 62, 480.0, area), (400, 68), "under the pill, left edges lined up");
        assert_eq!(place(1000, 36, 62, 480.0, area), (800, 68), "kept on the screen at the right");
        assert_eq!(place(-50, 36, 62, 480.0, area), (0, 68));
        assert_eq!(place(400, 700, 726, 480.0, area), (400, 700 - 6 - H as i32), "over a pill near the bottom");
        assert_eq!(width_for(300.0, 1280.0), MIN_W);
        assert_eq!(width_for(700.0, 1280.0), 700.0);
    }

    #[test]
    fn the_spec_and_the_frame_lines_round_trip() {
        let s = Spec { x: 10, top: 20, w: 300, h: 26, time: 77 };
        assert_eq!(Spec::parse(&s.line()), Some(s));
        assert_eq!(Spec::parse_frame(s.frame_line().trim_start_matches("frame "), 77), Some(s));
        assert_eq!(Spec::parse("{}"), None);
    }

    #[test]
    fn every_list_with_add_change_kind_remove_and_the_read_only_contacts() {
        let d = setup("edits");
        let mut m = model(&d);
        assert_eq!(terms(&m), ["ClickHouse", "Inkwire", "Jane Doe", "Tailscale"]);
        assert_eq!(m.s.header(), "4 of 300 names and terms");
        // Typing goes to the add field; Return adds, the field empties and the term is selected.
        typed(&mut m, "Brotli");
        assert!(matches!(key(&mut m, 0xff0d), Act::Commit(ref sv) if sv.subject == "chore(keyterms): add Brotli"));
        assert_eq!(m.add.text(), "");
        assert_eq!(m.selected().map(|v| m.s.cell(v, "term")).as_deref(), Some("Brotli"));
        assert!(std::fs::read_to_string(d.join("keyterms.toml")).unwrap().contains("Brotli"));
        // A double click on Tailscale's term edits it; Return saves it in place.
        let v = m.s.view_row("Tailscale").unwrap();
        let (x, y) = centre(m.lay.cell(v - m.top, 0));
        m.press(x, y, 1000);
        assert!(m.edit.is_none(), "one click selects");
        m.press(x, y, 1200);
        assert!(m.edit.is_some(), "a double click edits");
        key(&mut m, 0xff57);
        for _ in 0.."scale".len() {
            key(&mut m, 0xff08);
        }
        typed(&mut m, "net");
        assert!(matches!(key(&mut m, 0xff0d), Act::Commit(ref sv) if sv.subject == "chore(keyterms): change Tailscale to Tailnet"));
        assert!(terms(&m).contains(&"Tailnet".to_string()) && !terms(&m).contains(&"Tailscale".to_string()));
        // A click on its kind opens the choices; "name" changes it.
        let v = m.s.view_row("Tailnet").unwrap();
        let (x, y) = centre(m.lay.cell(v - m.top, 1));
        m.press(x, y, 5000);
        assert_eq!(m.choices, Some(v));
        let slot = v - m.top;
        let (x, y) = centre(m.lay.popup_item(slot, kp::KINDS.iter().position(|k| *k == Kind::Name).unwrap()));
        assert!(matches!(m.press(x, y, 6000), Act::Commit(_)));
        assert_eq!(m.s.cell(m.s.view_row("Tailnet").unwrap(), "kind"), "name");
        // A contact is read-only: no edit, no choices, and Remove says why.
        let v = m.s.view_row("Jane Doe").unwrap();
        let (x, y) = centre(m.lay.cell(v - m.top, 0));
        m.press(x, y, 9000);
        m.press(x, y, 9100);
        assert!(m.edit.is_none());
        assert!(!m.action().1, "Remove is off for a contact");
        assert!(m.remove_selected().is_none() && m.s.status.1 && m.s.status.0.contains("contacts"));
        // Delete removes the selected term (from the common list).
        let v = m.s.view_row("ClickHouse").unwrap();
        let (x, y) = centre(m.lay.cell(v - m.top, 0));
        m.press(x, y, 20000);
        assert!(matches!(key(&mut m, 0xffff), Act::Commit(ref sv) if sv.subject == "chore(keyterms): remove ClickHouse"));
        assert!(!std::fs::read_to_string(d.join("keyterms-common.toml")).unwrap().contains("ClickHouse"));
        // A duplicate is refused, the field kept.
        m.focus = Focus::Field;
        typed(&mut m, "inkwire");
        assert_eq!(key(&mut m, 0xff0d), Act::Redraw);
        assert!(m.s.status.0.contains("listed already") && m.s.status.1);
        assert_eq!(m.add.text(), "inkwire");
        // Esc closes.
        assert_eq!(key(&mut m, 0xff1b), Act::Close);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn sorting_by_a_title_and_again_reverses() {
        let d = setup("sort");
        let mut m = model(&d);
        let (x, y) = centre(Rect::new(m.lay.cols[2].0, m.lay.thead.y, m.lay.cols[2].1, m.lay.thead.h));
        m.press(x, y, 1);
        assert_eq!((m.s.sort, m.s.ascending), (SortBy::Source, true));
        assert_eq!(m.s.cell(0, "source"), "common");
        m.press(x, y, 1000);
        assert_eq!((m.s.sort, m.s.ascending), (SortBy::Source, false));
        let (x, y) = centre(Rect::new(m.lay.cols[3].0, m.lay.thead.y, m.lay.cols[3].1, m.lay.thead.h));
        m.press(x, y, 2000);
        assert_eq!((m.s.sort, m.s.ascending), (SortBy::Uses, false), "uses: most first");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_full_list_asks_which_term_to_drop() {
        let d = setup("full");
        let mut own = String::from("schema = 1\n");
        for i in 0..(dictation_core::keyterms::MAX_KEYTERMS - 3) {
            own.push_str(&format!("[[keyterm]]\nterm = \"Filler{i:03}\"\nkind = \"term\"\n"));
        }
        std::fs::write(d.join("keyterms.toml"), own).unwrap();
        let mut m = model(&d);
        assert!(m.s.header().starts_with("300 of 300"));
        typed(&mut m, "Zstd");
        assert_eq!(key(&mut m, 0xff0d), Act::Redraw);
        assert_eq!(m.s.pending.as_ref().map(|p| p.0.as_str()), Some("Zstd"));
        assert!(m.action().0.starts_with("Drop and add") && m.action().1, "the least used editable term is selected");
        let first = m.selected().map(|v| m.s.cell(v, "term")).unwrap();
        // Cancel leaves the lists as they were.
        assert_eq!(m.hit(centre(m.lay.cancel).0, centre(m.lay.cancel).1), Hit::Cancel);
        m.press(centre(m.lay.cancel).0, centre(m.lay.cancel).1, 1);
        assert!(m.s.pending.is_none() && !terms(&m).contains(&"Zstd".to_string()));
        assert_eq!(m.hit(centre(m.lay.cancel).0, centre(m.lay.cancel).1), Hit::Inside, "Cancel shows only while a drop waits");
        // Again, then Drop and add: one save.
        m.focus = Focus::Field;
        assert_eq!(key(&mut m, 0xff0d), Act::Redraw);
        let (x, y) = centre(m.lay.action);
        assert!(matches!(m.press(x, y, 5000), Act::Commit(ref sv) if sv.subject == format!("chore(keyterms): add Zstd; remove {first}")));
        assert!(terms(&m).contains(&"Zstd".to_string()) && !terms(&m).contains(&first));
        assert!(m.s.header().starts_with("300 of 300") && m.s.pending.is_none());
        assert_eq!(m.add.text(), "", "the field empties once it is added");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn esc_unwinds_one_step_at_a_time_and_a_press_outside_closes() {
        let d = setup("esc");
        let mut m = model(&d);
        let v = m.s.view_row("Tailscale").unwrap();
        m.begin_edit(v);
        typed(&mut m, "X");
        assert_eq!(key(&mut m, 0xff1b), Act::Redraw);
        assert!(m.edit.is_none() && terms(&m).contains(&"Tailscale".to_string()), "Esc keeps the term as it was");
        m.choices = Some(v);
        assert_eq!(key(&mut m, 0xff1b), Act::Redraw);
        assert!(m.choices.is_none());
        assert_eq!(key(&mut m, 0xff1b), Act::Close);
        assert_eq!(m.press(-1.0, 10.0, 1), Act::Close);
        assert_eq!(m.press(m.lay.w + 1.0, 10.0, 1), Act::Close);
        assert_eq!(m.hit(centre(m.lay.close).0, centre(m.lay.close).1), Hit::Close);
        assert_eq!(m.key(Key { keysym: 'v' as u32, ctrl: false, alt: false, sup: true }), Act::Toggle, "Super+V asks for a dictation");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_press_elsewhere_saves_an_edit_in_a_cell() {
        let d = setup("press-saves");
        let mut m = model(&d);
        let v = m.s.view_row("Tailscale").unwrap();
        m.begin_edit(v);
        key(&mut m, 0xff57);
        typed(&mut m, "2");
        let (x, y) = centre(m.lay.field);
        assert!(matches!(m.press(x, y, 1), Act::Commit(ref sv) if sv.subject == "chore(keyterms): change Tailscale to Tailscale2"));
        assert_eq!(m.focus, Focus::Field);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A press outside (or on ×) while a term is edited closes the panel and the edit is saved then, committed.
    #[test]
    fn closing_saves_an_edit_in_a_cell() {
        let d = setup("closing");
        let mut m = model(&d);
        let v = m.s.view_row("Tailscale").unwrap();
        m.begin_edit(v);
        key(&mut m, 0xff57);
        typed(&mut m, "3");
        assert_eq!(m.press(-5.0, 5.0, 1), Act::Close);
        assert!(m.closing().is_some_and(|sv| sv.subject == "chore(keyterms): change Tailscale to Tailscale3"));
        assert!(m.closing().is_none(), "once");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn scrolling_keeps_the_selection_in_view() {
        let d = setup("scroll");
        let mut own = String::from("schema = 1\n");
        for i in 0..40 {
            own.push_str(&format!("[[keyterm]]\nterm = \"Term{i:02}\"\nkind = \"term\"\n"));
        }
        std::fs::write(d.join("keyterms.toml"), own).unwrap();
        let mut m = model(&d);
        let n = m.lay.visible_rows();
        key(&mut m, 0xff54);
        assert_eq!(m.selected(), Some(0));
        key(&mut m, 0xff57);
        assert_eq!(m.selected(), Some(m.s.len() - 1));
        assert_eq!(m.top, m.s.len() - n, "the last row shows");
        m.scroll(-100);
        assert_eq!(m.top, 0);
        m.scroll(1000);
        assert_eq!(m.top, m.s.len() - n);
        let (t, h) = m.thumb();
        assert!((t + h - m.lay.track.bottom()).abs() < 0.5, "the thumb at the bottom");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_click_on_a_kind_filters_the_list_and_sets_the_next_terms_kind() {
        // Name, Term or Email shows only that kind, Auto all; the search still applies.
        let d = setup("kindfilter");
        let mut m = model(&d);
        let (x, y) = centre(m.lay.kinds[1]);
        m.press(x, y, 1000);
        assert_eq!((m.add_kind, terms(&m)), (1, vec!["Jane Doe".to_string()]));
        assert_eq!(m.s.status.0, "1 of 4 shown: names");
        let (x, y) = centre(m.lay.kinds[2]);
        m.press(x, y, 2000);
        typed(&mut m, "c");
        assert_eq!(terms(&m), vec!["ClickHouse", "Tailscale"], "terms with a c; Jane Doe is a name");
        let (x, y) = centre(m.lay.kinds[0]);
        m.press(x, y, 3000);
        assert_eq!(terms(&m), vec!["ClickHouse", "Tailscale"]);
        key(&mut m, 0xff08);
        assert_eq!(terms(&m).len(), 4, "Auto and an empty field: every term");
        let _ = std::fs::remove_dir_all(&d);
    }
}
