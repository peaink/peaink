//! The pill's right-click menu: override-redirect windows drawn like the pill, with submenus
//! (the Python client's GTK menu: items, separators, radio items, cascading submenus, a grayed
//! item when it cannot be used). The pointer and keyboard are grabbed while it is open, as GTK
//! does, so a click elsewhere or Escape closes it; the focused window never changes, so a
//! paste after the menu lands where the person was typing.
//!
//! [`Menu::run`] is modal: it runs its own little event loop on the shared connection (selection
//! requests are still served, other events kept for the main loop) and returns the chosen
//! item's id, or None.

use crate::draw::{rgb, Canvas, Fonts, Rgb};
use crate::x11::X;
use std::time::{Duration, Instant};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::*;
use x11rb::protocol::Event;
use x11rb::wrapper::ConnectionExt as _;

const BG: Rgb = rgb(0x2a, 0x2a, 0x31);
const BORDER: Rgb = rgb(0x4a, 0x4a, 0x55);
const FG: Rgb = rgb(0xec, 0xec, 0xf2);
const GRAY: Rgb = rgb(0x74, 0x74, 0x80);
const HOVER: Rgb = rgb(0x3d, 0x5a, 0x9e);
const SEP: Rgb = rgb(0x44, 0x44, 0x4e);
const PX: f32 = 13.3; // 10pt
const ROW: i32 = 26;
const SEP_H: i32 = 9;
const PAD_X: f32 = 26.0;

#[derive(Debug, Clone)]
pub enum Item {
    Action { label: String, id: u32, enabled: bool, radio: Option<bool> },
    Sub { label: String, enabled: bool, items: Vec<Item> },
    Separator,
}

impl Item {
    pub fn action(label: impl Into<String>, id: u32, enabled: bool) -> Item {
        Item::Action { label: label.into(), id, enabled, radio: None }
    }
    pub fn radio(label: impl Into<String>, id: u32, on: bool) -> Item {
        Item::Action { label: label.into(), id, enabled: true, radio: Some(on) }
    }
    fn height(&self) -> i32 {
        if matches!(self, Item::Separator) { SEP_H } else { ROW }
    }
    fn enabled(&self) -> bool {
        match self {
            Item::Action { enabled, .. } | Item::Sub { enabled, .. } => *enabled,
            Item::Separator => false,
        }
    }
}

struct Level {
    win: Window,
    gc: Gcontext,
    items: Vec<Item>,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    hover: Option<usize>,
}

pub struct Menu;

fn measure(fonts: &mut Fonts, items: &[Item]) -> (i32, i32) {
    let w = items
        .iter()
        .map(|i| match i {
            Item::Action { label, .. } | Item::Sub { label, .. } => fonts.width(label, PX) + PAD_X * 2.0,
            Item::Separator => 0.0,
        })
        .fold(120.0, f32::max)
        .ceil() as i32;
    (w, items.iter().map(Item::height).sum::<i32>() + 8)
}

fn open_level(x: &X, fonts: &mut Fonts, items: Vec<Item>, ax: i32, ay: i32, left_of: Option<i32>) -> Option<Level> {
    let (w, h) = measure(fonts, &items);
    let (mx, my, mw, mh) = crate::pill::monitor(x);
    let mut px = ax;
    if px + w > mx + mw {
        px = left_of.map(|l| l - w).unwrap_or(mx + mw - w);
    }
    let py = ay.min(my + mh - h).max(my);
    let win = x.conn.generate_id().ok()?;
    let gc = x.conn.generate_id().ok()?;
    let aux = CreateWindowAux::new().override_redirect(1).background_pixel(BG).event_mask(EventMask::EXPOSURE | EventMask::POINTER_MOTION | EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::LEAVE_WINDOW);
    x.conn.create_window(x11rb::COPY_DEPTH_FROM_PARENT, win, x.root, px as i16, py as i16, w as u16, h as u16, 0, WindowClass::INPUT_OUTPUT, x11rb::COPY_FROM_PARENT, &aux).ok()?;
    let _ = x.conn.change_property32(PropMode::REPLACE, win, x.atoms._NET_WM_WINDOW_TYPE, AtomEnum::ATOM, &[x.atoms._NET_WM_WINDOW_TYPE_POPUP_MENU]);
    x.conn.create_gc(gc, win, &CreateGCAux::new()).ok()?;
    let _ = x.conn.map_window(win);
    let _ = x.conn.configure_window(win, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE));
    Some(Level { win, gc, items, x: px, y: py, w, h, hover: None })
}

fn draw(x: &X, fonts: &mut Fonts, l: &Level) {
    let mut cv = Canvas::new(l.w as usize, l.h as usize, BG);
    cv.frame(0, 0, l.w, l.h, BORDER);
    let mut y = 4;
    for (i, it) in l.items.iter().enumerate() {
        let ih = it.height();
        match it {
            Item::Separator => cv.rect(8, y + SEP_H / 2, l.w - 16, 1, SEP),
            Item::Action { label, enabled, .. } | Item::Sub { label, enabled, .. } => {
                let enabled = *enabled;
                if l.hover == Some(i) && enabled {
                    cv.rect(2, y, l.w - 4, ih, HOVER);
                }
                let c = if enabled { FG } else { GRAY };
                let ty = y as f32 + (ih as f32 - fonts.height(PX)) / 2.0;
                fonts.draw(&mut cv, PAD_X, ty, label, PX, c);
                if let Item::Action { radio: Some(on), .. } = it {
                    let cy = y as f32 + ih as f32 / 2.0;
                    if *on {
                        cv.circle(13.0, cy, 4.0, c);
                    } else {
                        cv.circle(13.0, cy, 4.5, c);
                        cv.circle(13.0, cy, 3.3, if l.hover == Some(i) { HOVER } else { BG });
                    }
                }
                if let Item::Sub { .. } = it {
                    let cy = y as f32 + ih as f32 / 2.0;
                    cv.line(l.w as f32 - 15.0, cy - 4.0, l.w as f32 - 11.0, cy, 1.6, c);
                    cv.line(l.w as f32 - 11.0, cy, l.w as f32 - 15.0, cy + 4.0, 1.6, c);
                }
            }
        }
        y += ih;
    }
    crate::pill::put(x, l.win, l.gc, &cv);
}

fn row_at(l: &Level, y: i32) -> Option<(usize, i32)> {
    let mut top = 4;
    for (i, it) in l.items.iter().enumerate() {
        if y >= top && y < top + it.height() {
            return Some((i, top));
        }
        top += it.height();
    }
    None
}

fn close(x: &X, l: Level) {
    let _ = x.conn.free_gc(l.gc);
    let _ = x.conn.destroy_window(l.win);
}

/// The menu as screen readers get it (item 912): a popup menu of items (radio items with their state, a submenu as a
/// menu that is expanded while open, its items inside it, separators), the item under the keyboard or the pointer
/// focused. Rectangles are relative to the first level's corner, `origin` on the screen.
pub fn accessible(levels: &[(Vec<Item>, i32, i32, i32, i32, Option<usize>)]) -> crate::atspi::Tree {
    use crate::atspi::{role, state, Obj, Tree};
    let Some(first) = levels.first() else { return Tree::default() };
    let origin = (first.1, first.2);
    let mut t = Tree::new("menu", role::POPUP_MENU, "", (origin.0, origin.1, first.3, first.4));
    t.origin = origin;
    fn add(t: &mut Tree, levels: &[(Vec<Item>, i32, i32, i32, i32, Option<usize>)], li: usize, parent: usize, prefix: &str, origin: (i32, i32)) {
        let (items, lx, ly, lw, _, hover) = &levels[li];
        let mut top = 4;
        for (i, it) in items.iter().enumerate() {
            let h = it.height();
            let rect = Some((lx - origin.0, ly - origin.1 + top, *lw, h));
            top += h;
            let (key, mut o) = match it {
                Item::Separator => (format!("{prefix}sep:{i}"), Obj::new(format!("{prefix}sep:{i}"), role::SEPARATOR, "")),
                Item::Action { label, radio, enabled, .. } => {
                    let mut o = Obj::new(format!("{prefix}{label}"), if radio.is_some() { role::RADIO_MENU_ITEM } else { role::MENU_ITEM }, label.clone());
                    if let Some(on) = radio {
                        o.set(state::CHECKABLE, true).set(state::CHECKED, *on);
                    }
                    o.set(state::ENABLED, *enabled).set(state::SENSITIVE, *enabled).set(state::SELECTABLE, *enabled).set(state::FOCUSABLE, *enabled);
                    o.actions = vec!["click"];
                    (o.key.clone(), o)
                }
                Item::Sub { label, enabled, .. } => {
                    let mut o = Obj::new(format!("{prefix}{label}"), role::MENU, label.clone());
                    o.set(state::ENABLED, *enabled).set(state::SENSITIVE, *enabled).set(state::SELECTABLE, *enabled).set(state::FOCUSABLE, *enabled).set(state::HAS_POPUP, true).set(state::EXPANDABLE, true);
                    o.actions = vec!["click"];
                    (o.key.clone(), o)
                }
            };
            o.rect = rect;
            let open_sub = matches!(it, Item::Sub { .. }) && *hover == Some(i) && levels.len() > li + 1;
            o.set(state::EXPANDED, open_sub).set(state::SELECTED, *hover == Some(i));
            let idx = t.push(parent, o);
            if *hover == Some(i) && levels.len() == li + 1 {
                t.focus = Some(idx);
            }
            if open_sub {
                add(t, levels, li + 1, idx, &format!("{key}/"), origin);
                if levels[li + 1].5.is_none() {
                    t.focus = Some(idx);
                }
            }
        }
    }
    add(&mut t, levels, 0, 0, "", origin);
    t
}

/// The menu's number in the resident's screen-reader bridge (the pill is 1).
pub const A11Y_WIN: u32 = 2;

fn tree_of(levels: &[Level]) -> crate::atspi::Tree {
    accessible(&levels.iter().map(|l| (l.items.clone(), l.x, l.y, l.w, l.h, l.hover)).collect::<Vec<_>>())
}

/// The next enabled row from `from` in direction `d` (wrapping), for the arrow keys.
fn step(items: &[Item], from: Option<usize>, d: i32) -> Option<usize> {
    let n = items.len() as i32;
    let mut i = from.map(|f| f as i32).unwrap_or(if d > 0 { -1 } else { n });
    for _ in 0..n {
        i = (i + d).rem_euclid(n);
        if items[i as usize].enabled() {
            return Some(i as usize);
        }
    }
    None
}

impl Menu {
    /// Show `items` at the pointer (root coordinates); the chosen id, or None. Escape closes it. `a11y`, when given,
    /// shows it to screen readers and takes their presses; while a screen reader is on, the keyboard also works it
    /// as a desktop menu does (Up and Down, Right or Return into a submenu, Left out of it, Return or Space to
    /// choose). Without one the menu answers Escape alone, as before item 912.
    ///
    /// The pick comes with the X server time of the last key or button event the menu saw (the pick's own), for
    /// whatever the pick opens to tell the window manager when the person asked for it.
    pub fn run(x: &mut X, fonts: &mut Fonts, items: Vec<Item>, at: (i16, i16), time: u32, mut a11y: Option<&mut crate::atspi::Bridge>) -> Option<(u32, u32)> {
        let first = open_level(x, fonts, items, at.0 as i32 + 1, at.1 as i32 + 1, Some(at.0 as i32))?;
        let mut levels = vec![first];
        draw(x, fonts, &levels[0]);
        let mask = EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION;
        let _ = x.conn.grab_pointer(true, levels[0].win, mask, GrabMode::ASYNC, GrabMode::ASYNC, x11rb::NONE, x11rb::NONE, time);
        let _ = x.conn.grab_keyboard(true, levels[0].win, time, GrabMode::ASYNC, GrabMode::ASYNC);
        let _ = x.conn.flush();
        let opened = Instant::now();
        let mut chosen = None;
        let mut last = time;
        if let Some(b) = a11y.as_deref_mut() {
            b.set(A11Y_WIN, tree_of(&levels), false);
        }
        // Hover `row` of level `li` (None: nothing), closing deeper levels; open its submenu when `open`.
        fn hover(x: &X, fonts: &mut Fonts, levels: &mut Vec<Level>, li: usize, row: Option<usize>, open: bool) {
            levels[li].hover = row;
            draw(x, fonts, &levels[li]);
            while levels.len() > li + 1 {
                close(x, levels.pop().unwrap());
            }
            if let (Some(i), true) = (row, open) {
                if let Item::Sub { items, .. } = &levels[li].items[i] {
                    let top: i32 = 4 + levels[li].items[..i].iter().map(Item::height).sum::<i32>();
                    let (lx, lw, ly) = (levels[li].x, levels[li].w, levels[li].y);
                    if let Some(sub) = open_level(x, fonts, items.clone(), lx + lw - 2, ly + top - 4, Some(lx + 2)) {
                        draw(x, fonts, &sub);
                        levels.push(sub);
                    }
                }
            }
            let _ = x.conn.flush();
        }
        // Press `row` of level `li`: an action is chosen, a submenu opens with its first row under the keyboard.
        fn press(x: &X, fonts: &mut Fonts, levels: &mut Vec<Level>, li: usize, row: usize) -> Option<u32> {
            match &levels[li].items[row] {
                Item::Action { id, enabled: true, .. } => Some(*id),
                Item::Sub { enabled: true, .. } => {
                    hover(x, fonts, levels, li, Some(row), true);
                    if levels.len() > li + 1 {
                        let first = step(&levels[li + 1].items, None, 1);
                        hover(x, fonts, levels, li + 1, first, false);
                    }
                    None
                }
                _ => None,
            }
        }
        let fd = x.fd();
        'outer: loop {
            let ev = match x.conn.poll_for_event() {
                Ok(Some(ev)) => ev,
                Ok(None) => {
                    let _ = x.conn.flush();
                    let extra: Vec<i32> = a11y.as_deref().map(|b| b.fds()).unwrap_or_default();
                    let pending = a11y.as_deref().is_some_and(|b| b.pending());
                    let mut fds: Vec<libc::pollfd> = std::iter::once(fd).chain(extra).map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }).collect();
                    // SAFETY: pollfds on sockets this process owns, alive across the call.
                    unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, if pending { 0 } else { -1 }) };
                    if let Some(b) = a11y.as_deref_mut() {
                        for r in b.pump() {
                            let key = match &r {
                                crate::atspi::Request::Act { key, .. } | crate::atspi::Request::Focus { key, .. } => key.clone(),
                                _ => continue,
                            };
                            let t = tree_of(&levels);
                            let Some(oi) = t.find(&key) else { continue };
                            // The object's level is its depth below the window; its row is its place among its siblings.
                            let mut li = 0;
                            let mut p = t.objs[oi].parent;
                            while let Some(pp) = p.filter(|&pp| pp != 0) {
                                li += 1;
                                p = t.objs[pp].parent;
                            }
                            let parent = t.objs[oi].parent.unwrap_or(0);
                            let Some(row) = t.objs[parent].children.iter().position(|&c| c == oi) else { continue };
                            if li >= levels.len() {
                                continue;
                            }
                            if matches!(r, crate::atspi::Request::Act { .. }) {
                                if let Some(id) = press(x, fonts, &mut levels, li, row) {
                                    chosen = Some(id);
                                    break 'outer;
                                }
                            } else {
                                hover(x, fonts, &mut levels, li, Some(row), false);
                            }
                        }
                        b.set(A11Y_WIN, tree_of(&levels), false);
                    }
                    continue;
                }
                Err(_) => break,
            };
            if x.handle_selection(&ev) {
                continue;
            }
            match &ev {
                Event::KeyPress(k) => last = k.time,
                Event::ButtonPress(b) | Event::ButtonRelease(b) => last = b.time,
                _ => {}
            }
            match &ev {
                Event::Expose(e) => {
                    if let Some(l) = levels.iter().find(|l| l.win == e.window) {
                        draw(x, fonts, l);
                    } else {
                        x.pending.push_back(ev.clone());
                    }
                }
                Event::MotionNotify(m) => {
                    let (rx, ry) = (m.root_x as i32, m.root_y as i32);
                    // The deepest level under the pointer.
                    let Some(li) = (0..levels.len()).rev().find(|&i| { let l = &levels[i]; rx >= l.x && rx < l.x + l.w && ry >= l.y && ry < l.y + l.h }) else { continue };
                    let row = row_at(&levels[li], ry - levels[li].y);
                    let h = row.map(|r| r.0).filter(|&i| levels[li].items[i].enabled());
                    if levels[li].hover != h {
                        hover(x, fonts, &mut levels, li, h, true);
                    }
                }
                Event::ButtonPress(b) => {
                    let (rx, ry) = (b.root_x as i32, b.root_y as i32);
                    if !levels.iter().any(|l| rx >= l.x && rx < l.x + l.w && ry >= l.y && ry < l.y + l.h) {
                        break 'outer; // a click outside closes the menu
                    }
                }
                Event::ButtonRelease(b) => {
                    if opened.elapsed() < Duration::from_millis(250) {
                        continue; // the release of the click that opened the menu
                    }
                    let (rx, ry) = (b.root_x as i32, b.root_y as i32);
                    if let Some(l) = levels.iter().rev().find(|l| rx >= l.x && rx < l.x + l.w && ry >= l.y && ry < l.y + l.h) {
                        if let Some((i, _)) = row_at(l, ry - l.y) {
                            if let Item::Action { id, enabled: true, .. } = &l.items[i] {
                                chosen = Some(*id);
                                break 'outer;
                            }
                        }
                    }
                }
                Event::KeyPress(k) => {
                    let keysym = x.keysym(k.detail, u16::from(k.state));
                    // The deepest level with a row under the keyboard, else the deepest level.
                    let li = (0..levels.len()).rev().find(|&i| levels[i].hover.is_some()).unwrap_or(levels.len() - 1);
                    match keysym {
                        0xff1b => break 'outer, // Escape
                        // The other keys only while a screen reader is on, so nothing changes for anyone else
                        // (item 912): the menu answered Escape alone before.
                        _ if !a11y.as_deref().is_some_and(crate::atspi::Bridge::live) => {}
                        0xff52 | 0xff54 => {
                            // Up, Down
                            let d = if keysym == 0xff52 { -1 } else { 1 };
                            let r = step(&levels[li].items, levels[li].hover, d);
                            hover(x, fonts, &mut levels, li, r, false);
                        }
                        0xff53 => {
                            // Right: into a submenu
                            if let Some(r) = levels[li].hover {
                                if matches!(levels[li].items[r], Item::Sub { .. }) {
                                    let _ = press(x, fonts, &mut levels, li, r);
                                }
                            }
                        }
                        0xff51 if li > 0 => {
                            // Left: out of a submenu, its item under the keyboard again
                            let r = levels[li - 1].hover;
                            hover(x, fonts, &mut levels, li - 1, r, false);
                        }
                        0xff0d | 0xff8d | 0x20 => {
                            // Return, keypad Enter, Space
                            if let Some(r) = levels[li].hover {
                                if let Some(id) = press(x, fonts, &mut levels, li, r) {
                                    chosen = Some(id);
                                    break 'outer;
                                }
                            }
                        }
                        _ => {}
                    }
                }
                Event::KeyRelease(_) => {}
                _ => x.pending.push_back(ev.clone()),
            }
            if let Some(b) = a11y.as_deref_mut() {
                b.set(A11Y_WIN, tree_of(&levels), false);
            }
        }
        if let Some(b) = a11y.as_deref_mut() {
            b.remove(A11Y_WIN);
        }
        let _ = x.conn.ungrab_pointer(CURRENT_TIME);
        let _ = x.conn.ungrab_keyboard(CURRENT_TIME);
        for l in levels {
            close(x, l);
        }
        let _ = x.conn.flush();
        chosen.map(|id| (id, last))
    }
}

const CURRENT_TIME: u32 = x11rb::CURRENT_TIME;

