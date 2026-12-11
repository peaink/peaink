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

impl Menu {
    /// Show `items` at the pointer (root coordinates); the chosen id, or None.
    pub fn run(x: &mut X, fonts: &mut Fonts, items: Vec<Item>, at: (i16, i16), time: u32) -> Option<u32> {
        let first = open_level(x, fonts, items, at.0 as i32 + 1, at.1 as i32 + 1, Some(at.0 as i32))?;
        let mut levels = vec![first];
        draw(x, fonts, &levels[0]);
        let mask = EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION;
        let _ = x.conn.grab_pointer(true, levels[0].win, mask, GrabMode::ASYNC, GrabMode::ASYNC, x11rb::NONE, x11rb::NONE, time);
        let _ = x.conn.grab_keyboard(true, levels[0].win, time, GrabMode::ASYNC, GrabMode::ASYNC);
        let _ = x.conn.flush();
        let opened = Instant::now();
        let mut chosen = None;
        let escape = escape_keycode(x);
        'outer: while let Ok(ev) = x.conn.wait_for_event() {
            if x.handle_selection(&ev) {
                continue;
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
                    let hover = row.map(|r| r.0).filter(|&i| levels[li].items[i].enabled());
                    if levels[li].hover != hover {
                        levels[li].hover = hover;
                        draw(x, fonts, &levels[li]);
                        // Close deeper levels, open this row's submenu.
                        while levels.len() > li + 1 {
                            close(x, levels.pop().unwrap());
                        }
                        if let (Some(i), Some((_, top))) = (hover, row) {
                            if let Item::Sub { items, .. } = &levels[li].items[i] {
                                let (lx, lw, ly) = (levels[li].x, levels[li].w, levels[li].y);
                                if let Some(sub) = open_level(x, fonts, items.clone(), lx + lw - 2, ly + top - 4, Some(lx + 2)) {
                                    draw(x, fonts, &sub);
                                    levels.push(sub);
                                }
                            }
                        }
                        let _ = x.conn.flush();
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
                Event::KeyPress(k) if Some(k.detail) == escape => break 'outer,
                Event::KeyPress(_) | Event::KeyRelease(_) => {}
                _ => x.pending.push_back(ev.clone()),
            }
        }
        let _ = x.conn.ungrab_pointer(CURRENT_TIME);
        let _ = x.conn.ungrab_keyboard(CURRENT_TIME);
        for l in levels {
            close(x, l);
        }
        let _ = x.conn.flush();
        chosen
    }
}

const CURRENT_TIME: u32 = x11rb::CURRENT_TIME;

fn escape_keycode(x: &X) -> Option<u8> {
    let s = x.conn.setup();
    let (min, max) = (s.min_keycode, s.max_keycode);
    let r = x.conn.get_keyboard_mapping(min, max - min + 1).ok()?.reply().ok()?;
    r.keysyms.chunks(r.keysyms_per_keycode as usize).position(|c| c.first() == Some(&0xff1b)).map(|i| min + i as u8)
}
