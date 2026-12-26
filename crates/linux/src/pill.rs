//! The pill: a small always-on-top X11 window that never takes keyboard focus, so a paste
//! lands in the person's window (ported from the Python client's GTK3 `pill.py`). Top centre by
//! default, draggable, its place remembered (centre x, top y); a click dismisses a done or
//! failed message; a right click asks for the menu ([`crate::menu`]); a hover shows the
//! tooltip. Where it was dragged is dictation-core's `pill_spot` (its top-left corner, fitted to the
//! monitor it is on; item 184, 2026-12-03: one schema on every system); before that the seat kept
//! the centre x (`pill_cx`), which is read once and becomes a spot at the next drag. Window properties as GTK set them: type UTILITY, above, sticky, skip taskbar and
//! pager, no decorations, WM_HINTS input False.
//!
//! The views and their colours are the Python pill's: idle (since 2026-11-29 the display name, a
//! click renames it in place, then the style chip, a click opens the menu; before it a slim line
//! and the chip), rename (the name as a text field with a focus ring, and the keys under it),
//! recording (a blinking red dot, the display name and the engine, 16 level bars, the time, the
//! input's name, a red border; since
//! 2026-11-29 under them the polish styles (润色风格) as chips with the current one lit, the stop
//! line "双击左 Alt → 结构化 · 双击右 Alt → 原话" and the quick keys),
//! busy (an amber dot and 识别中 or 润色中（模板）, animated), done (a green check and the start
//! of the text), failed (a red cross and the reason, wrapped). Drawn into a pixel buffer
//! ([`crate::draw`]) and sent with PutImage; nothing runs while the view does not change.

use crate::draw::{rgb, Canvas, Fonts, Rgb};
use crate::x11::X;
use std::time::Instant;
use x11rb::connection::{Connection, RequestConnection};
use x11rb::properties::{WmHints, WmSizeHints, WmSizeHintsSpecification};
use x11rb::protocol::xproto::*;
use x11rb::protocol::Event;
use x11rb::wrapper::ConnectionExt as _;

const BG: Rgb = rgb(0x1f, 0x1f, 0x24);
const BORDER: Rgb = rgb(0x3a, 0x3a, 0x44);
const FG: Rgb = rgb(0xec, 0xec, 0xf2);
const DIM: Rgb = rgb(0x9d, 0x9d, 0xa8);
const CHIP: Rgb = rgb(0x34, 0x34, 0x3d);
const REC: Rgb = rgb(0xe5, 0x48, 0x4d);
const REC_DIM: Rgb = rgb(0x8a, 0x2c, 0x2f);
const BUSY: Rgb = rgb(0xf5, 0xa5, 0x24);
const OK: Rgb = rgb(0x30, 0xa4, 0x6c);

// Point sizes of the Python CSS at 96 dpi.
const PX_MAIN: f32 = 14.0; // 10.5pt
const PX_DIM: f32 = 12.7; // 9.5pt
const PX_CHIP: f32 = 12.0; // 9pt
const PX_LINE: f32 = 10.7; // 8pt
/// The display name: a step above the body text, the one thing on the strip that is a word
/// rather than a control (2026-11-29).
const PX_NAME: f32 = 15.0;
const PAD_L: f32 = 10.0;
const PAD_R: f32 = 12.0;
const PAD_V: f32 = 3.0;
const GAP: f32 = 8.0;
const BARS: usize = 16;
const CHIP_ON: Rgb = rgb(0x1f, 0x4e, 0x66);
const CHIP_ON_EDGE: Rgb = rgb(0x64, 0xd2, 0xff);
/// The display name (2026-11-29): its hover plate, the chip's hover, the rename field.
const NAME_HOT: Rgb = rgb(0x30, 0x30, 0x39);
const CHIP_HOT: Rgb = rgb(0x45, 0x45, 0x50);
const FIELD_BG: Rgb = rgb(0x13, 0x13, 0x17);
const FOCUS: Rgb = CHIP_ON_EDGE;
const SELECTION: Rgb = CHIP_ON;
/// The ✓ button: a green dark enough for the white check (4.2:1) and against the pill (3.3:1).
const SAVE_BG: Rgb = rgb(0x23, 0x7f, 0x52);
/// The name's plate reaches this far around the text, so the hover plate never moves it.
const NAME_INSET: f32 = 6.0;
const NAME_X: f32 = 4.0;
/// The widest the name is drawn in the idle strip and the recording header ("…" past it; the
/// whole name is in the tooltip and the rename field).
pub const NAME_MAX_IDLE: f32 = 240.0;
pub const NAME_MAX_HEADER: f32 = 150.0;
const FIELD_MIN_W: f32 = 180.0;
/// The rename view's 保存 and 取消 buttons: their words (an icon alone did not say it), the gap.
pub const SAVE_WORD: &str = "保存";
pub const CANCEL_WORD: &str = "取消";
const BTN_GAP: f32 = 4.0;
/// The recording view's lower half: chip height, gaps, the minimum width it grows to.
const CHIP_H: f32 = 20.0;
const CHIP_GAP: f32 = 6.0;
const ROW_GAP: f32 = 5.0;
const REC_MIN_W: f32 = 420.0;
/// The cancel control's square at the top row's right end (item 473), while a dictation records,
/// transcribes or is polished; its symbol is dictation-core's `actions::CANCEL_SYMBOL`.
const CANCEL_BOX: f32 = 22.0;
const PX_CANCEL: f32 = 18.0;

#[derive(Debug, Clone, PartialEq)]
pub enum View {
    /// Between dictations: the display name (a click renames it) and the next dictation's style.
    Idle { name: String, chip: String },
    /// The name as a text field: its text, the text before the caret, all selected or not; the
    /// keys line under it.
    /// `placeholder` shows, dimmed, in an empty field (what an empty name saves as).
    Rename { text: String, before: String, all: bool, placeholder: String, hint: String },
    Recording { levels: Vec<f32>, seconds: u32, name: String, engine: String, input: String, blink_dim: bool, chips: Vec<(String, bool)>, stop: String, hint: String },
    Busy { label: String },
    Done { text: String },
    Failed { text: String },
}

impl View {
    fn border(&self) -> Rgb {
        match self {
            View::Done { .. } => OK,
            View::Failed { .. } | View::Recording { .. } => REC,
            _ => BORDER,
        }
    }
}

/// The part of the idle strip under the pointer: what a click there does, and what the hover
/// shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hot {
    None,
    /// The display name: a click renames it.
    Name,
    /// The style chip: a click opens the menu.
    Chip,
    /// The key-terms mark at the strip's right end (item 572): a click opens the key-term panel
    /// beneath the pill, as a click anywhere else on the strip that is not the name or the chip.
    Terms,
}

/// What a left click on the pill is for, by where it lands (the Mac's `Press`, item 567): the
/// cancel control first (it sits in the header's corner, never over the name), then the name, then
/// the style chip (idle only), else the free area, where a drag moves the pill and a click (no
/// movement past [`DRAG_SLOP`]) opens the key-term panel on the idle strip and dismisses a done or
/// failed message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Press {
    Cancel,
    Rename,
    Chip,
    Free,
}

/// How far the pointer may move (|dx| + |dy|, pixels) between a press on the pill and its release
/// for the press to be a click, not a drag (the Linux pill's rule since the Python client).
pub const DRAG_SLOP: i32 = 3;

/// Whether a press at `start` has become a drag at `now`.
pub fn is_drag(start: (i32, i32), now: (i32, i32)) -> bool {
    (now.0 - start.0).abs() + (now.1 - start.1).abs() > DRAG_SLOP
}

pub enum PillEvent {
    Dismiss,
    /// A click on the cancel control: the resident's `cancel` action.
    Cancel,
    /// A click on the name in the idle strip: rename it.
    Rename { time: u32 },
    /// A click outside the pill while the rename field holds the pointer: save.
    ClickOutside,
    /// The rename view's ✓ (save) or ✕ (cancel) button.
    RenameButton { save: bool },
    /// A drag ended: the pill's top-left corner (the spot to keep).
    Moved { x: i32, top: i32 },
    /// `styles`: the click was on the style chip, so only the styles are listed.
    Menu { x: i16, y: i16, time: u32, styles: bool },
    /// A click on the idle strip's free area (item 572): the key-term panel opens beneath the pill,
    /// or closes when it is open.
    Panel { time: u32 },
}

pub struct Pill {
    pub win: Window,
    gc: Gcontext,
    w: u16,
    h: u16,
    anchor: Anchor,
    view: View,
    drag: Option<(i16, i16, i32, i32, bool)>,
    pos: (i32, i32),
    pub tooltip_text: String,
    /// The tooltip over the name ("点击改名").
    pub name_tip: String,
    /// The tooltip over the style chip.
    pub chip_tip: String,
    /// The tooltip over the key-terms mark (item 572).
    pub terms_tip: String,
    tooltip: Option<(Window, Gcontext)>,
    pub hover_since: Option<Instant>,
    hot: Hot,
    /// The rename field holds the keyboard and the pointer.
    grabbed: bool,
    /// On screen (in the tray, the window is unmapped between dictations).
    mapped: bool,
}

/// Where the pill goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anchor {
    /// Top centre of the primary monitor.
    Default,
    /// Where it was dragged: the top-left corner (dictation-core `pill_spot`).
    Spot(i32, i32),
    /// The older seats' centre x and top, turned into a spot with the first view's width.
    LegacyCentre(i32, i32),
}

fn snippet(text: &str, n: usize) -> String {
    let t: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.chars().count() <= n {
        t
    } else {
        t.chars().take(n).collect::<String>() + "…"
    }
}

/// The primary monitor (RandR), else the first, else the whole screen: (x, y, w, h).
pub fn monitor(x: &X) -> (i32, i32, i32, i32) {
    use x11rb::protocol::randr::ConnectionExt as _;
    if let Ok(Ok(r)) = x.conn.randr_get_monitors(x.root, true).map(|c| c.reply()) {
        if let Some(m) = r.monitors.iter().find(|m| m.primary).or(r.monitors.first()) {
            return (m.x as i32, m.y as i32, m.width as i32, m.height as i32);
        }
    }
    let s = &x.conn.setup().roots[x.screen];
    (0, 0, s.width_in_pixels as i32, s.height_in_pixels as i32)
}

/// The current desktop's work area (EWMH `_NET_WORKAREA`: the root window less every panel's strut), if the window
/// manager publishes one.
pub fn work_area(x: &X) -> Option<dictation_core::pill_spot::Rect> {
    let a = &x.atoms;
    let card = |prop: Atom, n: u32| x.conn.get_property(false, x.root, prop, AtomEnum::CARDINAL, 0, n).ok()?.reply().ok()?.value32().map(|v| v.collect::<Vec<u32>>());
    let desk = card(a._NET_CURRENT_DESKTOP, 1).and_then(|v| v.first().copied()).unwrap_or(0) as usize;
    let v = card(a._NET_WORKAREA, 4 * 64)?;
    let r = v.get(4 * desk..4 * desk + 4).or_else(|| v.get(0..4))?;
    (r[2] > 0 && r[3] > 0).then(|| dictation_core::pill_spot::Rect { x: r[0] as i32 as f64, y: r[1] as i32 as f64, w: r[2] as f64, h: r[3] as f64 })
}

/// Every monitor's work area, for `pill_spot::fit` and the default place: the monitor less the panels (before 6.13.7
/// the default place, 6 pixels from the monitor's top, was under Xfce's top panel; xfwm4 moved the window below the
/// panel while the pill went on reporting the place it had asked for, so the status's × was on the panel).
pub fn work_areas(x: &X) -> Vec<dictation_core::pill_spot::Rect> {
    dictation_core::pill_spot::work_areas(&monitors(x), work_area(x))
}

/// The primary monitor's work area: (x, y, w, h).
pub fn home_area(x: &X) -> (i32, i32, i32, i32) {
    let (mx, my, mw, mh) = monitor(x);
    let m = dictation_core::pill_spot::Rect { x: mx as f64, y: my as f64, w: mw as f64, h: mh as f64 };
    let a = dictation_core::pill_spot::work_areas(&[m], work_area(x))[0];
    (a.x as i32, a.y as i32, a.w as i32, a.h as i32)
}

/// Every monitor (RandR), else the whole screen.
pub fn monitors(x: &X) -> Vec<dictation_core::pill_spot::Rect> {
    use x11rb::protocol::randr::ConnectionExt as _;
    let r = |x0: i32, y0: i32, w: i32, h: i32| dictation_core::pill_spot::Rect { x: x0 as f64, y: y0 as f64, w: w as f64, h: h as f64 };
    if let Ok(Ok(m)) = x.conn.randr_get_monitors(x.root, true).map(|c| c.reply()) {
        if !m.monitors.is_empty() {
            return m.monitors.iter().map(|m| r(m.x as i32, m.y as i32, m.width as i32, m.height as i32)).collect();
        }
    }
    let (mx, my, mw, mh) = monitor(x);
    vec![r(mx, my, mw, mh)]
}

fn utf8_prop(x: &X, w: Window, prop: Atom, v: &str) {
    let _ = x.conn.change_property8(PropMode::REPLACE, w, prop, x.atoms.UTF8_STRING, v.as_bytes());
}

static WINDOW_NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// The pill window's WM_NAME and WM_CLASS instance: the seat's command name (config.toml `[seat]
/// name`), set once by the resident before the pill is made; default brand.toml's identity name.
pub fn set_window_name(name: &str) {
    let _ = WINDOW_NAME.set(name.to_string());
}

fn window_name() -> &'static str {
    WINDOW_NAME.get().map(String::as_str).unwrap_or(dictation_core::brand::identity::NAME)
}

impl Pill {
    /// `behind` (`[pill] placement = "behind"`, item 184): `_NET_WM_STATE_BELOW` instead of
    /// `_NET_WM_STATE_ABOVE` (EWMH: "below most windows … mainly meant for user preferences").
    pub fn new(x: &X, anchor: Anchor, behind: bool) -> Result<Pill, String> {
        let e = |e: x11rb::errors::ConnectionError| e.to_string();
        let (mx, my, mw, _) = home_area(x);
        let (cx, top) = match anchor {
            Anchor::Spot(l, t) => (l + 40, t),
            Anchor::LegacyCentre(c, t) => (c, t),
            Anchor::Default => (mx + mw / 2, my + 6),
        };
        let win = x.conn.generate_id().map_err(|e| e.to_string())?;
        // POINTER_MOTION: the idle strip's name and chip light up under the pointer (events only
        // while the pointer is over the pill; nothing while it is elsewhere).
        let aux = CreateWindowAux::new().background_pixel(BG).event_mask(EventMask::EXPOSURE | EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION | EventMask::ENTER_WINDOW | EventMask::LEAVE_WINDOW | EventMask::STRUCTURE_NOTIFY);
        x.conn.create_window(x11rb::COPY_DEPTH_FROM_PARENT, win, x.root, (cx - 40) as i16, top as i16, 80, 26, 0, WindowClass::INPUT_OUTPUT, x11rb::COPY_FROM_PARENT, &aux).map_err(e)?;
        let a = &x.atoms;
        utf8_prop(x, win, a._NET_WM_NAME, dictation_core::display_name::DEFAULT);
        let name = window_name();
        let _ = x.conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_NAME, AtomEnum::STRING, name.as_bytes());
        let _ = x.conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_CLASS, AtomEnum::STRING, format!("{name}\0{}\0", dictation_core::brand::identity::NAME).as_bytes());
        let _ = x.conn.change_property32(PropMode::REPLACE, win, a._NET_WM_WINDOW_TYPE, AtomEnum::ATOM, &[a._NET_WM_WINDOW_TYPE_UTILITY]);
        let _ = x.conn.change_property32(PropMode::REPLACE, win, a._NET_WM_STATE, AtomEnum::ATOM, &[if behind { a._NET_WM_STATE_BELOW } else { a._NET_WM_STATE_ABOVE }, a._NET_WM_STATE_STICKY, a._NET_WM_STATE_SKIP_TASKBAR, a._NET_WM_STATE_SKIP_PAGER]);
        let _ = x.conn.change_property32(PropMode::REPLACE, win, a._NET_WM_DESKTOP, AtomEnum::CARDINAL, &[0xffff_ffff]);
        // Motif hints: flags = decorations, decorations = none.
        let _ = x.conn.change_property32(PropMode::REPLACE, win, a._MOTIF_WM_HINTS, a._MOTIF_WM_HINTS, &[2, 0, 0, 0, 0]);
        let mut hints = WmHints::new();
        hints.input = Some(false);
        let _ = hints.set(&x.conn, win);
        let gc = x.conn.generate_id().map_err(|e| e.to_string())?;
        x.conn.create_gc(gc, win, &CreateGCAux::new()).map_err(e)?;
        Ok(Pill { win, gc, w: 80, h: 26, anchor, view: View::Idle { name: String::new(), chip: String::new() }, drag: None, pos: (cx - 40, top), tooltip_text: String::new(), name_tip: String::new(), chip_tip: String::new(), terms_tip: String::new(), tooltip: None, hover_since: None, hot: Hot::None, grabbed: false, mapped: false })
    }

    /// The window's title (what a window list or a screen reader names it): the display name.
    pub fn set_title(&self, x: &X, name: &str) {
        utf8_prop(x, self.win, x.atoms._NET_WM_NAME, name);
    }

    fn size_hints(&self, x: &X, px: i32, py: i32) {
        let mut h = WmSizeHints::new();
        h.position = Some((WmSizeHintsSpecification::UserSpecified, px, py));
        h.size = Some((WmSizeHintsSpecification::ProgramSpecified, self.w as i32, self.h as i32));
        h.min_size = Some((self.w as i32, self.h as i32));
        h.max_size = Some((self.w as i32, self.h as i32));
        let _ = h.set_normal_hints(&x.conn, self.win);
    }

    /// Lay out the view: (width, height).
    fn layout(&self, fonts: &mut Fonts) -> (f32, f32) {
        layout_view(&self.view, fonts)
    }
}

/// The recording view's style chips: (label, lit, x, y, width) for a pill `w` wide.
fn chip_places(chips: &[(String, bool)], w: f32, top: f32, fonts: &mut Fonts) -> Vec<(String, bool, f32, f32, f32)> {
    let widths: Vec<f32> = chips.iter().map(|(l, _)| fonts.width(l, PX_CHIP) + 16.0).collect();
    dictation_core::polish_styles::chip_rows(&widths, PAD_L, w - PAD_R, CHIP_GAP)
        .into_iter()
        .zip(chips.iter().zip(widths.iter()))
        .map(|((row, x), ((l, on), cw))| (l.clone(), *on, x, top + row as f32 * (CHIP_H + ROW_GAP), *cw))
        .collect()
}

/// The recording view's text lines under the chips, each laid out by measured width in a pill `w`
/// wide: the stop line, the quick keys and the input's name, the name on a line of its own since
/// 2026-11-29 (the Mac's owner: a name sharing a line was cut off; here it was cut to 14
/// characters in the top row). Each wraps (`wrap_lines`: at " · ", spaces, then characters, so
/// Chinese wraps too) and is cut with "…" only past three lines: (text, size, colour) per line.
fn lower_lines(stop: &str, hint: &str, input: &str, w: f32, fonts: &mut Fonts) -> Vec<(String, f32, Rgb)> {
    let room = w - PAD_L - PAD_R;
    let mut out = Vec::new();
    for (text, size, color) in [(stop, PX_DIM, FG), (hint, PX_LINE + 1.0, DIM), (input, PX_LINE + 1.0, DIM)] {
        if text.is_empty() {
            continue;
        }
        for l in dictation_core::polish_styles::wrap_lines(text, room, 3, |s| fonts.width(s, size)) {
            out.push((l, size, color));
        }
    }
    out
}

/// One lower line's advance, the same for each (the stop line's size, as before 2026-11-29).
fn line_step(fonts: &Fonts) -> f32 {
    fonts.height(PX_DIM).ceil() + 3.0
}

/// The top row's height, shared by every view.
fn row_h(fonts: &Fonts) -> f32 {
    (fonts.height(PX_NAME).ceil() + 2.0 * PAD_V + 4.0).max(26.0)
}

/// The idle strip's two click targets, as x ranges: the name's plate and the style chip.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Boxes {
    pub name: (f32, f32),
    pub chip: (f32, f32),
    /// The key-terms mark (item 572).
    pub terms: (f32, f32),
}

/// The key-terms mark's width: a small list sign after the chip, lit under the pointer.
const TERMS_W: f32 = 22.0;

fn chip_w(chip: &str, fonts: &mut Fonts) -> f32 {
    // The label, then a chevron that says the chip opens a list.
    fonts.width(chip, PX_CHIP) + 14.0 + 12.0
}

pub fn idle_boxes(name: &str, chip: &str, fonts: &mut Fonts) -> Boxes {
    let shown = fonts.ellipsize(name, PX_NAME, NAME_MAX_IDLE);
    let name_end = NAME_X + 2.0 * NAME_INSET + fonts.width(&shown, PX_NAME);
    let c0 = name_end + 4.0;
    let c1 = c0 + chip_w(chip, fonts);
    Boxes { name: (NAME_X, name_end), chip: (c0, c1), terms: (c1 + 2.0, c1 + 2.0 + TERMS_W) }
}

/// The rename view's parts, as x ranges: the field (as wide as its text, at least
/// [`FIELD_MIN_W`]), then the ✓ and ✕ buttons.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenameBoxes {
    pub field: (f32, f32),
    pub save: (f32, f32),
    pub cancel: (f32, f32),
}

pub fn rename_boxes(text: &str, placeholder: &str, fonts: &mut Fonts) -> RenameBoxes {
    let tw = fonts.width(text, PX_NAME).max(fonts.width(placeholder, PX_NAME));
    // Room for the text, the caret and the count ("8/32") at the field's right end.
    let field_end = NAME_X + (tw + 2.0 * NAME_INSET + 10.0 + count_w(fonts)).max(FIELD_MIN_W);
    let s0 = field_end + 6.0;
    let s1 = s0 + fonts.width(SAVE_WORD, PX_CHIP) + 18.0;
    let c0 = s1 + BTN_GAP;
    RenameBoxes { field: (NAME_X, field_end), save: (s0, s1), cancel: (c0, c0 + fonts.width(CANCEL_WORD, PX_CHIP) + 18.0) }
}

fn btn(fonts: &mut Fonts) -> f32 {
    row_h(fonts) - 6.0
}

fn count_w(fonts: &mut Fonts) -> f32 {
    fonts.width("32/32", PX_LINE)
}

/// The recording header's right-hand block (the level bars, then the time, flush right): its
/// width, the same at 0:01 and 10:00 so nothing moves while it counts.
fn meter_w(fonts: &mut Fonts) -> f32 {
    BARS as f32 * 5.0 + GAP + fonts.width("00:00", PX_MAIN)
}

/// The recording header's left-hand block (the dot, the name, the engine) for a name drawn at
/// most `room` wide: its width and the name as drawn.
fn header_left(name: &str, engine: &str, room: f32, fonts: &mut Fonts) -> (f32, String) {
    let shown = fonts.ellipsize(name, PX_NAME, room);
    let mut w = PAD_L + 14.0 + GAP + fonts.width(&shown, PX_NAME);
    if !engine.is_empty() {
        w += 6.0 + fonts.width(engine, PX_LINE + 1.0);
    }
    (w + GAP, shown)
}

/// The chip of the idle strip and the rename view: the style's name and a chevron.
fn draw_chip(cv: &mut Canvas, fonts: &mut Fonts, x: f32, mid: f32, chip: &str, hot: bool, dim: bool) {
    let cw = chip_w(chip, fonts);
    let ch = fonts.height(PX_CHIP) + 4.0;
    cv.round_rect(x, mid - ch / 2.0, cw, ch, (ch / 2.0).min(9.0), if hot { CHIP_HOT } else { CHIP });
    let c = if dim { DIM } else { FG };
    let end = fonts.draw(cv, x + 8.0, mid - fonts.height(PX_CHIP) / 2.0, chip, PX_CHIP, c);
    let (vx, vy) = (end + 5.0, mid - 1.0);
    cv.line(vx, vy - 1.5, vx + 3.0, vy + 1.5, 1.4, c);
    cv.line(vx + 3.0, vy + 1.5, vx + 6.0, vy - 1.5, 1.4, c);
}

/// The key-terms mark: three short lines with a dot before each (a list), on a plate when lit.
fn draw_terms_mark(cv: &mut Canvas, (x0, x1): (f32, f32), mid: f32, hot: bool) {
    if hot {
        cv.round_rect(x0, mid - 10.0, x1 - x0, 20.0, 6.0, CHIP_HOT);
    }
    let c = if hot { FG } else { DIM };
    let cx = (x0 + x1) / 2.0;
    for dy in [-4.0, 0.0, 4.0] {
        cv.circle(cx - 5.0, mid + dy, 1.1, c);
        cv.line(cx - 2.5, mid + dy, cx + 6.0, mid + dy, 1.3, c);
    }
}

/// Where the cancel control is in a `w` x `h` view (x, y, side), if the view has one: the right end of the top row of
/// a recording, transcribing or polishing pill.
pub fn cancel_box(view: &View, w: f32, fonts: &Fonts) -> Option<(f32, f32, f32)> {
    let mid = match view {
        View::Recording { .. } => row_h(fonts) / 2.0,
        View::Busy { .. } => row_h(fonts) / 2.0,
        _ => return None,
    };
    Some((w - PAD_R + 4.0 - CANCEL_BOX, mid - CANCEL_BOX / 2.0, CANCEL_BOX))
}

fn draw_cancel(cv: &mut Canvas, fonts: &mut Fonts, view: &View, w: f32) {
    let Some((x, y, side)) = cancel_box(view, w, fonts) else { return };
    let s = dictation_core::actions::CANCEL_SYMBOL;
    let tx = x + (side - fonts.width(s, PX_CANCEL)) / 2.0;
    fonts.draw(cv, tx, y + (side - fonts.height(PX_CANCEL)) / 2.0, s, PX_CANCEL, DIM);
}

/// The working dots after a busy label (resident.rs: `识别中·`, then two, then three, padded with spaces): the view is
/// measured as if all three showed, so the pill keeps its size, and its × its place, while they count. Measured with the
/// spaces, a dot and a space differing in width, the pill was resized every 360 ms while it transcribed, moving the ×
/// under a person's pointer by that difference. A label with no dots is measured as it is.
fn busy_measure(label: &str) -> String {
    let base = label.trim_end_matches([' ', '·']);
    if base.len() == label.len() {
        return label.to_string();
    }
    format!("{base}···")
}

/// Any view's size (no X needed: the pill_shot example renders views to a file with it).
pub fn layout_view(view: &View, fonts: &mut Fonts) -> (f32, f32) {
    {
        let lh = fonts.height(PX_MAIN).ceil();
        let h = row_h(fonts);
        let w = match view {
            View::Idle { name, chip } => {
                let b = idle_boxes(name, chip, fonts);
                // The key-terms mark ends as far from the edge as the name's plate begins.
                b.terms.1 + NAME_X
            }
            View::Rename { text, placeholder, hint, .. } => {
                let b = rename_boxes(text, placeholder, fonts);
                let w = (b.cancel.1 + NAME_X).max(PAD_L + fonts.width(hint, PX_DIM) + PAD_R);
                return (w.ceil(), h + line_step(fonts) + 4.0);
            }
            View::Recording { name, engine, input, chips, stop, hint, .. } => {
                let top_w = header_left(name, engine, NAME_MAX_HEADER, fonts).0 + meter_w(fonts) + PAD_R + CANCEL_BOX + GAP;
                if chips.is_empty() && stop.is_empty() {
                    // The one-row view keeps the input in its top row, the whole name measured.
                    return (top_w + GAP + fonts.width(input, PX_DIM), h);
                }
                let w = top_w.max(REC_MIN_W).max(PAD_L + fonts.width(stop, PX_DIM) + PAD_R).max(PAD_L + fonts.width(hint, PX_LINE + 1.0) + PAD_R).ceil();
                let places = chip_places(chips, w, h, fonts);
                let below = places.iter().map(|p| p.3 + CHIP_H).fold(h, f32::max);
                let lines = lower_lines(stop, hint, input, w, fonts).len() as f32 * line_step(fonts);
                return (w, below + 6.0 + lines + 6.0);
            }
            View::Busy { label } => PAD_L + 14.0 + GAP + fonts.width(&busy_measure(label), PX_MAIN) + GAP + CANCEL_BOX + PAD_R,
            View::Done { text } => PAD_L + 14.0 + GAP + fonts.width(text, PX_MAIN) + PAD_R,
            View::Failed { text } => {
                let lines = fonts.wrap(text, PX_MAIN, 34.0 * PX_MAIN * 0.95);
                let wmax = lines.iter().map(|l| fonts.width(l, PX_MAIN)).fold(0.0, f32::max);
                return (PAD_L + 14.0 + GAP + wmax + PAD_R, (lines.len() as f32 * lh + 2.0 * PAD_V + 4.0).max(h));
            }
        };
        (w, h)
    }
}

impl Pill {

    /// Show a view: resize around the remembered centre, redraw.
    pub fn show(&mut self, x: &mut X, fonts: &mut Fonts, view: View) {
        if self.view == view && self.w > 80 {
            return;
        }
        if !matches!(view, View::Idle { .. }) {
            self.hot = Hot::None;
        }
        self.view = view;
        let (w, h) = self.layout(fonts);
        let (w, h) = (w.ceil() as u16, h.ceil() as u16);
        if (w, h) != (self.w, self.h) || self.drag.is_none() {
            self.w = w;
            self.h = h;
            self.place(x);
        }
        self.draw(x, fonts);
    }

    fn place(&mut self, x: &X) {
        if self.drag.is_some() {
            return;
        }
        let (w, h) = (self.w as i32, self.h as i32);
        if let Anchor::LegacyCentre(c, t) = self.anchor {
            self.anchor = Anchor::Spot(c - w / 2, t);
        }
        let (mx, my, mw, _) = home_area(x);
        let default = (mx + (mw - w).max(0) / 2, my + 6);
        let (px, py) = match self.anchor {
            Anchor::Spot(l, t) => dictation_core::pill_spot::fit(dictation_core::pill_spot::Spot { x: l as f64, top: t as f64 }, w as f64, h as f64, &work_areas(x), dictation_core::pill_spot::MIN_VISIBLE).map(|(a, b)| (a.round() as i32, b.round() as i32)).unwrap_or(default),
            _ => default,
        };
        self.size_hints(x, px, py);
        let _ = x.conn.configure_window(self.win, &ConfigureWindowAux::new().x(px).y(py).width(self.w as u32).height(self.h as u32));
        self.pos = (px, py);
    }

    pub fn map(&mut self, x: &mut X, fonts: &mut Fonts) {
        let _ = x.conn.map_window(self.win);
        self.mapped = true;
        self.place(x);
        self.draw(x, fonts);
    }

    /// Off the screen (`[pill] placement = "tray"` between dictations, item 184); [`Pill::map`] brings it back.
    pub fn unmap(&mut self, x: &mut X) {
        if self.mapped {
            self.hide_tooltip(x);
            self.hover_since = None;
            self.hot = Hot::None;
            let _ = x.conn.unmap_window(self.win);
            self.mapped = false;
        }
    }

    pub fn is_mapped(&self) -> bool {
        self.mapped
    }

    /// Where the pill is on the screen and its size: (x, y, w, h). The key-term panel hangs under it.
    pub fn frame(&self) -> (i32, i32, i32, i32) {
        (self.pos.0, self.pos.1, self.w as i32, self.h as i32)
    }

    pub fn draw(&self, x: &X, fonts: &mut Fonts) {
        let cv = render_view_hot(&self.view, self.hot, self.w as usize, self.h as usize, fonts);
        put(x, self.win, self.gc, &cv);
    }
}

/// A view drawn into a `w` x `h` canvas (no X needed).
pub fn render_view(view: &View, w: usize, h: usize, fonts: &mut Fonts) -> Canvas {
    render_view_hot(view, Hot::None, w, h, fonts)
}

/// A view drawn with the part under the pointer lit (the idle strip's name or chip).
pub fn render_view_hot(view: &View, hot: Hot, w: usize, h: usize, fonts: &mut Fonts) -> Canvas {
    {
        let mut cv = Canvas::new(w, h, BG);
        cv.frame(0, 0, w as i32, h as i32, view.border());
        let lh = fonts.height(PX_MAIN);
        // The top row's middle: the whole pill for one-row views, the first row for recording.
        let mid = match view {
            View::Recording { chips, stop, .. } if !(chips.is_empty() && stop.is_empty()) => row_h(fonts) / 2.0,
            View::Rename { .. } => row_h(fonts) / 2.0,
            _ => h as f32 / 2.0,
        };
        let text_y = |size: f32, fonts: &Fonts| mid - fonts.height(size) / 2.0;
        let mut pen = PAD_L;
        let icon = |cv: &mut Canvas, pen: f32, c: Rgb| cv.circle(pen + 6.0, mid, 5.0, c);
        match view {
            View::Idle { name, chip } => {
                let b = idle_boxes(name, chip, fonts);
                let plate_h = 2.0 * mid - 8.0;
                if hot == Hot::Name {
                    cv.round_rect(b.name.0, mid - plate_h / 2.0, b.name.1 - b.name.0, plate_h, 6.0, NAME_HOT);
                }
                let shown = fonts.ellipsize(name, PX_NAME, NAME_MAX_IDLE);
                fonts.draw(&mut cv, b.name.0 + NAME_INSET, text_y(PX_NAME, fonts), &shown, PX_NAME, FG);
                draw_chip(&mut cv, fonts, b.chip.0, mid, chip, hot == Hot::Chip, false);
                draw_terms_mark(&mut cv, b.terms, mid, hot == Hot::Terms);
            }
            View::Rename { text, before, all, placeholder, hint } => {
                let b = rename_boxes(text, placeholder, fonts);
                let fh = 2.0 * mid - 6.0;
                let (fx, fy, fw) = (b.field.0, mid - fh / 2.0, b.field.1 - b.field.0);
                // The focus ring (2 px), then the field.
                cv.round_rect(fx - 1.0, fy - 1.0, fw + 2.0, fh + 2.0, 7.0, FOCUS);
                cv.round_rect(fx + 1.0, fy + 1.0, fw - 2.0, fh - 2.0, 5.0, FIELD_BG);
                let tx = fx + NAME_INSET;
                let ty = text_y(PX_NAME, fonts);
                let lh = fonts.height(PX_NAME);
                if text.is_empty() {
                    fonts.draw(&mut cv, tx + 3.0, ty, placeholder, PX_NAME, DIM);
                } else {
                    if *all {
                        let tw = fonts.width(text, PX_NAME);
                        cv.round_rect(tx - 2.0, mid - lh / 2.0 + 1.0, tw + 4.0, lh - 2.0, 3.0, SELECTION);
                    }
                    fonts.draw(&mut cv, tx, ty, text, PX_NAME, FG);
                }
                if !*all || text.is_empty() {
                    // A 2 px caret in the focus colour: a 1 px text-coloured one was lost between letters.
                    let cx = tx + fonts.width(before, PX_NAME) + 1.0;
                    let ch = lh - 4.0;
                    cv.round_rect(cx - 1.0, mid - ch / 2.0, 2.0, ch, 1.0, FOCUS);
                }
                // How much of the cap is used, so the 32 is never a surprise.
                let n = dictation_core::display_name::chars(text);
                let count = format!("{n}/{}", dictation_core::display_name::MAX_NAME_CHARS);
                let cw = fonts.width(&count, PX_LINE);
                fonts.draw(&mut cv, fx + fw - NAME_INSET - cw, text_y(PX_LINE, fonts), &count, PX_LINE, DIM);
                // 保存 and 取消: the mouse's Enter and Esc, in words.
                // As tall as the field with its ring, so the row lines up.
                let bs = btn(fonts) + 2.0;
                let by = mid - bs / 2.0;
                for ((x0, x1), word, bg) in [(b.save, SAVE_WORD, SAVE_BG), (b.cancel, CANCEL_WORD, CHIP)] {
                    cv.round_rect(x0, by, x1 - x0, bs, 6.0, bg);
                    fonts.draw(&mut cv, x0 + 9.0, mid - fonts.height(PX_CHIP) / 2.0, word, PX_CHIP, FG);
                }
                fonts.draw(&mut cv, PAD_L, 2.0 * mid + 2.0, hint, PX_DIM, DIM);
            }
            View::Recording { levels, seconds, name, engine, input, blink_dim, chips, stop, hint } => {
                icon(&mut cv, pen, if *blink_dim { REC_DIM } else { REC });
                pen += 14.0 + GAP;
                // The name takes whatever the meter leaves (the engine after it, dimmer).
                // (The one-row view keeps the meter after the name, its input after the time.)
                let one_row = chips.is_empty() && stop.is_empty();
                let meter_x = if one_row { header_left(name, engine, NAME_MAX_HEADER, fonts).0 } else { w as f32 - PAD_R - meter_w(fonts) - CANCEL_BOX - GAP };
                let engine_w = if engine.is_empty() { 0.0 } else { 6.0 + fonts.width(engine, PX_LINE + 1.0) };
                let room = if one_row { NAME_MAX_HEADER } else { (meter_x - GAP - engine_w - pen).max(40.0) };
                let (_, shown) = header_left(name, engine, room, fonts);
                let after = fonts.draw(&mut cv, pen, text_y(PX_NAME, fonts), &shown, PX_NAME, FG);
                if !engine.is_empty() {
                    fonts.draw(&mut cv, after + 6.0, text_y(PX_LINE + 1.0, fonts) + 0.5, engine, PX_LINE + 1.0, DIM);
                }
                pen = meter_x;
                let bh = 2.0 * mid - 2.0 * PAD_V - 6.0;
                for (i, lv) in levels.iter().rev().take(BARS).rev().enumerate() {
                    let step = (lv * 8.0).floor().clamp(0.0, 7.0) + 1.0; // the Python ▁..█ steps
                    let bar = bh * step / 8.0;
                    cv.rect((pen + i as f32 * 5.0) as i32, (mid + bh / 2.0 - bar) as i32, 3, bar.ceil() as i32, FG);
                }
                pen += BARS as f32 * 5.0 + GAP;
                pen = fonts.draw(&mut cv, pen, text_y(PX_MAIN, fonts), &clock(*seconds), PX_MAIN, FG) + GAP;
                if one_row {
                    fonts.draw(&mut cv, pen, text_y(PX_DIM, fonts), input, PX_DIM, DIM);
                }
                let top = 2.0 * mid;
                let places = chip_places(chips, w as f32, top, fonts);
                let mut y = top;
                for (label, on, cx, cy, cw) in places {
                    if on {
                        cv.round_rect(cx - 1.0, cy - 1.0, cw + 2.0, CHIP_H + 2.0, 7.0, CHIP_ON_EDGE);
                    }
                    cv.round_rect(cx, cy, cw, CHIP_H, 6.0, if on { CHIP_ON } else { CHIP });
                    fonts.draw(&mut cv, cx + 8.0, cy + (CHIP_H - fonts.height(PX_CHIP)) / 2.0, &label, PX_CHIP, if on { FG } else { DIM });
                    y = y.max(cy + CHIP_H);
                }
                y += 6.0;
                for (line, size, color) in lower_lines(stop, hint, input, w as f32, fonts) {
                    fonts.draw(&mut cv, PAD_L, y, &line, size, color);
                    y += line_step(fonts);
                }
                draw_cancel(&mut cv, fonts, view, w as f32);
            }
            View::Busy { label } => {
                icon(&mut cv, pen, BUSY);
                fonts.draw(&mut cv, pen + 14.0 + GAP, text_y(PX_MAIN, fonts), label, PX_MAIN, FG);
                draw_cancel(&mut cv, fonts, view, w as f32);
            }
            View::Done { text } => {
                cv.line(pen + 1.0, mid, pen + 5.0, mid + 4.0, 2.2, OK);
                cv.line(pen + 5.0, mid + 4.0, pen + 12.0, mid - 4.5, 2.2, OK);
                fonts.draw(&mut cv, pen + 14.0 + GAP, text_y(PX_MAIN, fonts), text, PX_MAIN, FG);
            }
            View::Failed { text } => {
                cv.line(pen + 1.5, mid - 5.0, pen + 11.5, mid + 5.0, 2.2, REC);
                cv.line(pen + 11.5, mid - 5.0, pen + 1.5, mid + 5.0, 2.2, REC);
                let lines = fonts.wrap(text, PX_MAIN, 34.0 * PX_MAIN * 0.95);
                let top = mid - lines.len() as f32 * lh / 2.0;
                for (i, l) in lines.iter().enumerate() {
                    fonts.draw(&mut cv, pen + 14.0 + GAP, top + i as f32 * lh, l, PX_MAIN, FG);
                }
            }
        }
        cv
    }
}

impl Pill {

    /// Handle an event for the pill's window; what the resident should do about it.
    pub fn handle(&mut self, x: &mut X, fonts: &mut Fonts, ev: &Event) -> Option<PillEvent> {
        match ev {
            Event::Expose(e) if e.window == self.win && e.count == 0 => self.draw(x, fonts),
            Event::Expose(e) if self.tooltip.is_some_and(|(w, _)| w == e.window) => self.draw_tooltip(x, fonts),
            // The rename field holds the pointer: a press outside the pill saves, inside it does
            // nothing (no drag, no menu while a name is being typed).
            Event::ButtonPress(b) if self.grabbed => {
                let (rx, ry) = (b.root_x as i32, b.root_y as i32);
                let inside = rx >= self.pos.0 && rx < self.pos.0 + self.w as i32 && ry >= self.pos.1 && ry < self.pos.1 + self.h as i32;
                if !inside {
                    return Some(PillEvent::ClickOutside);
                }
                if let View::Rename { text, placeholder, .. } = &self.view {
                    let r = rename_boxes(&text.clone(), &placeholder.clone(), fonts);
                    let ex = (rx - self.pos.0) as f32;
                    if b.detail == 1 && ex >= r.save.0 && ex < r.save.1 {
                        return Some(PillEvent::RenameButton { save: true });
                    }
                    if b.detail == 1 && ex >= r.cancel.0 && ex < r.cancel.1 {
                        return Some(PillEvent::RenameButton { save: false });
                    }
                }
            }
            Event::ButtonRelease(_) | Event::MotionNotify(_) if self.grabbed => {}
            Event::ButtonPress(b) if b.event == self.win => {
                self.hide_tooltip(x);
                self.hover_since = None;
                // The cancel control acts on the press; no drag starts from it.
                if b.detail == 1 && self.cancel_at(fonts, b.event_x, b.event_y) {
                    return Some(PillEvent::Cancel);
                }
                if b.detail == 1 {
                    self.drag = Some((b.root_x, b.root_y, self.pos.0, self.pos.1, false));
                } else if b.detail == 3 {
                    return Some(PillEvent::Menu { x: b.root_x, y: b.root_y, time: b.time, styles: false });
                }
            }
            Event::MotionNotify(m) if m.event == self.win && self.drag.is_none() => self.set_hot(x, fonts, m.event_x),
            Event::MotionNotify(m) if m.event == self.win => {
                if let Some((x0, y0, wx, wy, moved)) = self.drag {
                    let (dx, dy) = ((m.root_x - x0) as i32, (m.root_y - y0) as i32);
                    if moved || is_drag((0, 0), (dx, dy)) {
                        self.drag = Some((x0, y0, wx, wy, true));
                        self.pos = (wx + dx, wy + dy);
                        let _ = x.conn.configure_window(self.win, &ConfigureWindowAux::new().x(self.pos.0).y(self.pos.1));
                    }
                }
            }
            Event::ButtonRelease(b) if b.event == self.win && b.detail == 1 => {
                // Only the release of a press that began on the pill is a click: the release of
                // the press that saved or cancelled a rename (taken while the field held the
                // pointer) must not open the menu under it.
                let drag = self.drag.take()?;
                let moved = drag.4;
                if moved {
                    self.anchor = Anchor::Spot(self.pos.0, self.pos.1);
                    self.size_hints(x, self.pos.0, self.pos.1);
                    return Some(PillEvent::Moved { x: self.pos.0, top: self.pos.1 });
                }
                // A click (no drag) on the idle strip's name renames it, on the style chip it opens
                // the style list, anywhere else (the key-terms mark at the right end) it opens the
                // key-term panel beneath the pill (item 572; until then the menu, which the right
                // button still opens).
                // On the recording pill a click on the free area opens the panel too (item 644: to look up or add a
                // term mid-sentence); the × is taken on the press, before this.
                if matches!(self.view, View::Recording { .. }) && self.press_at(fonts, b.event_x, b.event_y) == Press::Free {
                    self.hot = Hot::None;
                    self.hover_since = None;
                    return Some(PillEvent::Panel { time: b.time });
                }
                if let View::Idle { name, chip } = &self.view {
                    let press = self.press_at(fonts, b.event_x, b.event_y);
                    if press == Press::Rename {
                        return Some(PillEvent::Rename { time: b.time });
                    }
                    let chip_x = idle_boxes(&name.clone(), &chip.clone(), fonts).chip.0;
                    // The hover plate goes while a menu or the panel is open (it would say "click" under it).
                    self.hot = Hot::None;
                    self.hover_since = None;
                    self.draw(x, fonts);
                    if press == Press::Chip {
                        // The style list hangs under the chip, never over it.
                        return Some(PillEvent::Menu { x: (self.pos.0 + chip_x as i32 - 1) as i16, y: (self.pos.1 + self.h as i32 + 2) as i16, time: b.time, styles: true });
                    }
                    return Some(PillEvent::Panel { time: b.time });
                }
                return Some(PillEvent::Dismiss);
            }
            Event::ConfigureNotify(c) if c.window == self.win && self.drag.is_none() => {
                if let Some(p) = screen_place(x, self.win, c) {
                    self.pos = p;
                }
            }
            Event::EnterNotify(e) if e.event == self.win => self.hover_since = Some(Instant::now()),
            Event::LeaveNotify(e) if e.event == self.win => {
                self.hover_since = None;
                self.hide_tooltip(x);
                if self.hot != Hot::None {
                    self.hot = Hot::None;
                    self.draw(x, fonts);
                }
            }
            _ => {}
        }
        None
    }

    /// What a left press at (ex, ey) of the pill (window coordinates) is for ([`Press`]).
    pub fn press_at(&self, fonts: &mut Fonts, ex: i16, ey: i16) -> Press {
        press_at(&self.view, self.w as f32, fonts, ex, ey)
    }

    /// Whether a point of the pill (window coordinates) is on the cancel control.
    fn cancel_at(&self, fonts: &mut Fonts, ex: i16, ey: i16) -> bool {
        self.press_at(fonts, ex, ey) == Press::Cancel
    }

    /// The cancel control's centre on the screen, while it shows (the control socket's status
    /// reports it, so a test can click it as a person would). From where the X server has the
    /// window, not from the place the pill asked for: a window manager may put it elsewhere (xfwm4
    /// keeps a managed window off a panel), and before 6.13.7 the status could put the × on the panel.
    /// None until the window has the view's size: between a view's request and the window
    /// manager's answer the window is still the last view's, at the last view's place (the
    /// transcribing × was once reported at the recording window's corner).
    pub fn cancel_point(&self, x: &X, fonts: &Fonts) -> Option<(i32, i32)> {
        if !self.mapped {
            return None;
        }
        let (cx, cy, side) = cancel_box(&self.view, self.w as f32, fonts)?;
        let g = x.conn.get_geometry(self.win).ok()?.reply().ok()?;
        if (g.width, g.height) != (self.w, self.h) {
            return None;
        }
        let t = x.conn.translate_coordinates(self.win, x.root, 0, 0).ok()?.reply().ok()?;
        Some((t.dst_x as i32 + (cx + side / 2.0) as i32, t.dst_y as i32 + (cy + side / 2.0) as i32))
    }

    fn hot_at(&self, fonts: &mut Fonts, name: String, chip: String, ex: i16) -> Hot {
        hot_at(&name, &chip, fonts, ex)
    }

    /// The pointer moved over the idle strip: light what is under it, and start the hover again
    /// when it moved to another part (each part has its own tooltip).
    fn set_hot(&mut self, x: &X, fonts: &mut Fonts, ex: i16) {
        let View::Idle { name, chip } = &self.view else { return };
        let hot = self.hot_at(fonts, name.clone(), chip.clone(), ex);
        if hot != self.hot {
            self.hot = hot;
            self.hide_tooltip(x);
            self.hover_since = Some(Instant::now());
            self.draw(x, fonts);
        }
    }

    /// The part of the idle strip under the pointer.
    pub fn hot(&self) -> Hot {
        self.hot
    }

    /// The rename field takes the keyboard and the pointer (the pill is never focused, so a
    /// grab is the only way keys reach it); false when another client holds them (a menu or a
    /// drag elsewhere), and then nothing is grabbed.
    pub fn grab(&mut self, x: &X, time: u32) -> bool {
        self.hide_tooltip(x);
        self.hover_since = None;
        let kb = x.conn.grab_keyboard(true, self.win, time, GrabMode::ASYNC, GrabMode::ASYNC).ok().and_then(|c| c.reply().ok()).map(|r| r.status == GrabStatus::SUCCESS).unwrap_or(false);
        if !kb {
            return false;
        }
        // Presses only: motion anywhere on the screen would wake the resident for nothing.
        let mask = EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE;
        let ptr = x.conn.grab_pointer(true, self.win, mask, GrabMode::ASYNC, GrabMode::ASYNC, x11rb::NONE, x11rb::NONE, time).ok().and_then(|c| c.reply().ok()).map(|r| r.status == GrabStatus::SUCCESS).unwrap_or(false);
        if !ptr {
            let _ = x.conn.ungrab_keyboard(x11rb::CURRENT_TIME);
            let _ = x.conn.flush();
            return false;
        }
        self.grabbed = true;
        true
    }

    pub fn ungrab(&mut self, x: &X) {
        if self.grabbed {
            let _ = x.conn.ungrab_pointer(x11rb::CURRENT_TIME);
            let _ = x.conn.ungrab_keyboard(x11rb::CURRENT_TIME);
            let _ = x.conn.flush();
            self.grabbed = false;
        }
    }

    pub fn owns(&self, w: Window) -> bool {
        w == self.win || self.tooltip.is_some_and(|(t, _)| t == w)
    }

    /// The tooltip below the pill (after a hover of 0.6 s; the resident's timer calls this).
    pub fn show_tooltip(&mut self, x: &mut X, fonts: &mut Fonts) {
        self.hover_since = None;
        let text = self.tip().to_string();
        if self.tooltip.is_some() || text.is_empty() || self.grabbed {
            return;
        }
        let lines: Vec<String> = text.lines().map(str::to_string).collect();
        let lh = fonts.height(PX_DIM).ceil();
        let w = lines.iter().map(|l| fonts.width(l, PX_DIM)).fold(0.0, f32::max).ceil() as u16 + 16;
        let h = (lines.len() as f32 * lh) as u16 + 10;
        let (mx, my, mw, mh) = monitor(x);
        let px = (self.pos.0 + self.w as i32 / 2 - w as i32 / 2).clamp(mx, mx + mw - w as i32);
        let mut py = self.pos.1 + self.h as i32 + 4;
        if py + h as i32 > my + mh {
            py = self.pos.1 - h as i32 - 4;
        }
        let Ok(win) = x.conn.generate_id() else { return };
        let Ok(gc) = x.conn.generate_id() else { return };
        let aux = CreateWindowAux::new().override_redirect(1).background_pixel(BG).event_mask(EventMask::EXPOSURE);
        if x.conn.create_window(x11rb::COPY_DEPTH_FROM_PARENT, win, x.root, px as i16, py as i16, w, h, 0, WindowClass::INPUT_OUTPUT, x11rb::COPY_FROM_PARENT, &aux).is_err() {
            return;
        }
        let _ = x.conn.change_property32(PropMode::REPLACE, win, x.atoms._NET_WM_WINDOW_TYPE, AtomEnum::ATOM, &[x.atoms._NET_WM_WINDOW_TYPE_TOOLTIP]);
        let _ = x.conn.create_gc(gc, win, &CreateGCAux::new());
        let _ = x.conn.map_window(win);
        self.tooltip = Some((win, gc));
        self.draw_tooltip(x, fonts);
    }

    /// The tooltip for the part under the pointer: the name's short hint, else the long one.
    fn tip(&self) -> &str {
        match self.hot {
            Hot::Name if !self.name_tip.is_empty() => &self.name_tip,
            Hot::Chip if !self.chip_tip.is_empty() => &self.chip_tip,
            Hot::Terms if !self.terms_tip.is_empty() => &self.terms_tip,
            _ => &self.tooltip_text,
        }
    }

    fn draw_tooltip(&self, x: &X, fonts: &mut Fonts) {
        let Some((win, gc)) = self.tooltip else { return };
        let Ok(Ok(g)) = x.conn.get_geometry(win).map(|c| c.reply()) else { return };
        let mut cv = Canvas::new(g.width as usize, g.height as usize, BG);
        cv.frame(0, 0, g.width as i32, g.height as i32, BORDER);
        let lh = fonts.height(PX_DIM).ceil();
        for (i, l) in self.tip().lines().enumerate() {
            fonts.draw(&mut cv, 8.0, 5.0 + i as f32 * lh, l, PX_DIM, FG);
        }
        put(x, win, gc, &cv);
    }

    pub fn hide_tooltip(&mut self, x: &X) {
        if let Some((w, gc)) = self.tooltip.take() {
            let _ = x.conn.free_gc(gc);
            let _ = x.conn.destroy_window(w);
        }
    }
}

/// The part of the idle strip at x `ex` (window coordinates).
fn hot_at(name: &str, chip: &str, fonts: &mut Fonts, ex: i16) -> Hot {
    let b = idle_boxes(name, chip, fonts);
    let ex = ex as f32;
    if ex >= b.name.0 && ex < b.name.1 {
        Hot::Name
    } else if ex >= b.chip.0 && ex < b.chip.1 {
        Hot::Chip
    } else if ex >= b.terms.0 && ex < b.terms.1 {
        Hot::Terms
    } else {
        Hot::None
    }
}

/// The pill's one hit test for a left press ([`Press`]): no X needed, so it is tested on any host.
pub fn press_at(view: &View, w: f32, fonts: &mut Fonts, ex: i16, ey: i16) -> Press {
    if let Some((cx, cy, side)) = cancel_box(view, w, fonts) {
        let (x, y) = (ex as f32, ey as f32);
        if x >= cx - 2.0 && x < cx + side + 2.0 && y >= cy - 2.0 && y < cy + side + 2.0 {
            return Press::Cancel;
        }
    }
    if let View::Idle { name, chip } = view {
        match hot_at(name, chip, fonts, ex) {
            Hot::Name => return Press::Rename,
            Hot::Chip => return Press::Chip,
            _ => {}
        }
    }
    Press::Free
}

/// Where a ConfigureNotify puts the pill on the screen. A window manager's synthetic one (ICCCM 4.1.5) carries root
/// coordinates; the X server's own carries the place in the parent, which under a reparenting window manager (xfwm4) is
/// its frame, so (0, 0). The pill took either for its place on the screen before 6.13.7; the server's is now read
/// through the server.
fn screen_place(x: &X, win: Window, c: &x11rb::protocol::xproto::ConfigureNotifyEvent) -> Option<(i32, i32)> {
    if is_synthetic(c.response_type) {
        return Some((c.x as i32, c.y as i32));
    }
    let t = x.conn.translate_coordinates(win, x.root, 0, 0).ok()?.reply().ok()?;
    Some((t.dst_x as i32, t.dst_y as i32))
}

/// An event's SendEvent bit (the high bit of its code): sent by a client (a window manager), not by the server.
fn is_synthetic(response_type: u8) -> bool {
    response_type & 0x80 != 0
}

/// The pill's number in the resident's screen-reader bridge (its menu is [`crate::menu::A11Y_WIN`]).
pub const A11Y_WIN: u32 = 1;
/// The rename field's name, for screen readers.
pub const FIELD_WORD: &str = "名称";
/// What a screen reader hears for the recording pill's state, after the name.
pub const RECORDING_WORD: &str = "正在录音";
/// The key-terms mark's name, for screen readers.
pub const TERMS_WORD: &str = "关键词";

/// The words a screen reader gets for the pill's tooltips (the resident's, in the seat's language).
#[derive(Debug, Clone, Default)]
pub struct Tips {
    pub name: String,
    pub chip: String,
    pub terms: String,
}

/// The pill as screen readers get it (item 912), for a view drawn `w` x `h` at `origin` on the screen, titled `title`
/// (the display name). Idle: the name (a click renames it), the style chip (it opens the styles) and the key-terms
/// mark, as buttons. Rename: the field as an editable entry with its text, caret and selection (focused: it holds the
/// keyboard, so the pill is the active window to a screen reader while it is open), then Save and Cancel. Recording, transcribing: the state and the lines as labels, and the cancel
/// control. Done and failed: the message as a label. Nothing takes the focus but the rename field, and the X focus never
/// moves: the person's own window keeps it. A done message holds the dictation's start, and is read only when
/// the person moves to it (the resident announces "done" without it).
pub fn accessible(view: &View, w: f32, h: f32, origin: (i32, i32), title: &str, tips: &Tips, fonts: &mut Fonts) -> crate::atspi::Tree {
    use crate::atspi::{role, state, Obj, Text, Tree};
    let mut t = Tree::new("pill", role::WINDOW, title, (origin.0, origin.1, w as i32, h as i32));
    t.origin = origin;
    let row = row_h(fonts) as i32;
    let span = |a: f32, b: f32| Some((a as i32, 0, (b - a).ceil() as i32, row));
    let button = |key: &str, name: &str, desc: &str, rect| {
        let mut o = Obj::new(key, role::PUSH_BUTTON, name);
        o.description = desc.to_string();
        o.actions = vec!["click"];
        o.rect = rect;
        o
    };
    let label = |key: &str, name: &str| {
        let mut o = Obj::new(key, role::LABEL, name);
        o.rect = Some((0, 0, w as i32, h as i32));
        o
    };
    match view {
        View::Idle { name, chip } => {
            let b = idle_boxes(name, chip, fonts);
            t.push(0, button("name", name, &tips.name, span(b.name.0, b.name.1)));
            let mut c = button("chip", chip, &tips.chip, span(b.chip.0, b.chip.1));
            c.set(state::HAS_POPUP, true);
            t.push(0, c);
            t.push(0, button("terms", TERMS_WORD, &tips.terms, span(b.terms.0, b.terms.1)));
        }
        View::Rename { text, before, all, placeholder, hint } => {
            let b = rename_boxes(text, placeholder, fonts);
            let mut f = Obj::new("field", role::ENTRY, FIELD_WORD);
            f.description = placeholder.clone();
            let n = text.chars().count();
            f.text = Some(Text { content: text.clone(), caret: before.chars().count(), selection: (*all && n > 0).then_some((0, n)), editable: true });
            f.set(state::EDITABLE, true).set(state::FOCUSABLE, true).set(state::SINGLE_LINE, true);
            f.rect = span(b.field.0, b.field.1);
            let fi = t.push(0, f);
            t.push(0, button("save", SAVE_WORD, "", span(b.save.0, b.save.1)));
            t.push(0, button("cancel", CANCEL_WORD, "", span(b.cancel.0, b.cancel.1)));
            if !hint.is_empty() {
                t.push(0, label("hint", hint));
            }
            t.focus = Some(fi);
            // The field holds the keyboard (an X grab, not the focus): to a screen reader the pill is the active
            // window while it is open, or Orca would not follow the field (it ignores focus in inactive windows).
            t.active = true;
        }
        View::Recording { name, engine, input, chips, stop, hint, .. } => {
            let mut st = label("state", &format!("{name} {RECORDING_WORD}"));
            st.description = engine.clone();
            t.push(0, st);
            if !input.is_empty() {
                t.push(0, label("input", input));
            }
            let styles: Vec<String> = chips.iter().map(|(c, on)| if *on { format!("{c} ✓") } else { c.clone() }).collect();
            if !styles.is_empty() {
                t.push(0, label("styles", &styles.join("  ")));
            }
            for (k, l) in [("stop", stop), ("hint", hint)] {
                if !l.is_empty() {
                    t.push(0, label(k, l));
                }
            }
        }
        View::Busy { label: l } => {
            t.push(0, label("state", l.trim_end_matches([' ', '·'])));
        }
        View::Done { text } => {
            t.push(0, label("done", text));
        }
        View::Failed { text } => {
            let mut o = label("failed", text);
            o.role = role::STATUS_BAR;
            t.push(0, o);
        }
    }
    if let Some((x, y, side)) = cancel_box(view, w, fonts) {
        t.push(0, button("cancel-dictation", CANCEL_WORD, "", Some((x as i32, y as i32, side as i32, side as i32))));
    }
    t
}

impl Pill {
    /// This pill now, as screen readers get it ([`accessible`]).
    pub fn accessible(&self, fonts: &mut Fonts, title: &str) -> crate::atspi::Tree {
        let tips = Tips { name: self.name_tip.clone(), chip: self.chip_tip.clone(), terms: self.terms_tip.clone() };
        accessible(&self.view, f32::from(self.w), f32::from(self.h), self.pos, title, &tips, fonts)
    }

    /// The view shown now.
    pub fn view(&self) -> &View {
        &self.view
    }
}

pub fn clock(seconds: u32) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// Send a canvas to a window, in strips that fit the request size.
pub fn put(x: &X, win: Window, gc: Gcontext, cv: &Canvas) {
    let bytes = cv.bytes();
    let depth = x.conn.setup().roots[x.screen].root_depth;
    let row = cv.w * 4;
    let max_rows = ((x.conn.maximum_request_bytes() - 64) / row.max(1)).max(1);
    let mut y = 0;
    while y < cv.h {
        let n = max_rows.min(cv.h - y);
        let _ = x.conn.put_image(ImageFormat::Z_PIXMAP, win, gc, cv.w as u16, n as u16, 0, y as i16, 0, depth, &bytes[y * row..(y + n) * row]);
        y += n;
    }
    let _ = x.conn.flush();
}

/// The Python pill's short text for the done view.
pub fn done_text(text: &str) -> String {
    format!("已输入：{}", snippet(text, 22))
}

/// The input's name as the recording view shows it: whitespace folded, never shortened (it gets a
/// line of its own and wraps; until 2026-11-29 it was cut to 14 characters).
pub fn input_text(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(input: &str) -> View {
        let chips = ["1 结构化", "2 简洁", "3 聊天消息", "4 邮件", "5 要点", "6 给 AI 的指令", "0 原话"].iter().enumerate().map(|(i, l)| (l.to_string(), i == 0)).collect();
        View::Recording { levels: vec![0.3; 16], seconds: 12, name: dictation_core::brand::DISPLAY_NAME.into(), engine: "语音服务".into(), input: input_text(input), blink_dim: false, chips, stop: "双击左Alt → 结构化 · 双击右Alt → 原话".into(), hint: "Alt+1–9 选择 · Alt+0 原话 · Alt+← → 切换".into() }
    }

    /// The input's name has a line of its own under the quick keys, whole; a name too long for
    /// the pill wraps and the pill grows, never wider (2026-11-29).
    #[test]
    fn input_name_on_its_own_line_whole_and_wrapped() {
        let mut fonts = crate::draw::Fonts::load();
        let step = line_step(&fonts);
        let short = layout_view(&rec("BlackHole 2ch"), &mut fonts);
        for name in ["MacBook Pro Microphone", "Alice's AirPods Pro (2nd generation)", "USB 麦克风"] {
            assert_eq!(input_text(name), name, "never shortened");
            assert_eq!(layout_view(&rec(name), &mut fonts), short, "{name}: one line, same pill");
        }
        let (w, _) = short;
        let lines = lower_lines("s", "h", "BlackHole 2ch", w, &mut fonts);
        assert_eq!(lines.last().map(|l| l.0.as_str()), Some("BlackHole 2ch"), "the last line is the input alone");
        // Twice as wide as the room at this font (90 characters measure about 353 px here).
        let long = "Alice's AirPods Pro (2nd generation) through the Bluetooth hands-free audio gateway profile 2, aggregated with the studio interface";
        let (w2, h2) = layout_view(&rec(long), &mut fonts);
        assert_eq!(w2, w, "a long name wraps, the pill does not widen");
        assert!(h2 > short.1 && ((h2 - short.1) / step).fract() == 0.0, "grows by whole lines: {h2} vs {}", short.1);
        let lines = lower_lines("", "", long, w, &mut fonts);
        assert!(lines.len() >= 2 && lines.iter().all(|(l, size, _)| fonts.width(l, *size) <= w - PAD_L - PAD_R), "{lines:?}");
        assert_eq!(lines.iter().map(|(l, ..)| l.as_str()).collect::<Vec<_>>().join(" "), long, "nothing cut");
        // The one-row view keeps the input in its top row, measured whole.
        let one = View::Recording { levels: vec![0.3; 16], seconds: 1, name: dictation_core::brand::DISPLAY_NAME.into(), engine: String::new(), input: long.into(), blink_dim: false, chips: vec![], stop: String::new(), hint: String::new() };
        assert!(layout_view(&one, &mut fonts).0 > fonts.width(long, PX_DIM));
    }

    /// The cancel control (item 473) shows on the recording and busy pills, inside the pill, right of the meter; and
    /// never on the idle, done or failed ones.
    #[test]
    fn a_busy_pill_keeps_its_size_while_its_dots_count() {
        let mut fonts = Fonts::load();
        let sizes: Vec<(f32, f32)> = ["识别中·  ", "识别中·· ", "识别中···"].iter().map(|l| layout_view(&View::Busy { label: l.to_string() }, &mut fonts)).collect();
        assert!(sizes.iter().all(|s| *s == sizes[0]), "{sizes:?}");
        let w = sizes[0].0;
        let points: Vec<_> = ["识别中·  ", "识别中···"].iter().map(|l| cancel_box(&View::Busy { label: l.to_string() }, w, &fonts)).collect();
        assert_eq!(points[0], points[1]);
        // A label with no dots is measured as written.
        assert_eq!(busy_measure("转写中…"), "转写中…");
    }

    /// The one hit test (item 572): on the idle strip the name renames, the chip opens the style list, the
    /// key-terms mark and the strip's gaps are free (the key-term panel); on a recording or busy pill the × cancels
    /// and the rest is free (a drag); a done or failed pill is all free (a click dismisses it).
    #[test]
    fn a_press_goes_where_it_lands() {
        let mut fonts = Fonts::load();
        let idle = View::Idle { name: dictation_core::brand::DISPLAY_NAME.into(), chip: "结构化".into() };
        let (w, h) = layout_view(&idle, &mut fonts);
        let b = idle_boxes(dictation_core::brand::DISPLAY_NAME, "结构化", &mut fonts);
        let mid = (h / 2.0) as i16;
        let at = |x: f32| x.round() as i16;
        assert_eq!(press_at(&idle, w, &mut fonts, at((b.name.0 + b.name.1) / 2.0), mid), Press::Rename);
        assert_eq!(press_at(&idle, w, &mut fonts, at((b.chip.0 + b.chip.1) / 2.0), mid), Press::Chip);
        assert_eq!(press_at(&idle, w, &mut fonts, at((b.terms.0 + b.terms.1) / 2.0), mid), Press::Free);
        assert_eq!(press_at(&idle, w, &mut fonts, at(w - 1.0), mid), Press::Free, "the strip's right edge");
        assert!(b.chip.1 <= b.terms.0 && b.terms.1 <= w, "the mark after the chip, inside the strip: {b:?} {w}");
        let r = rec("BlackHole 2ch");
        let (rw, _) = layout_view(&r, &mut fonts);
        let (cx, cy, side) = cancel_box(&r, rw, &fonts).unwrap();
        assert_eq!(press_at(&r, rw, &mut fonts, at(cx + side / 2.0), at(cy + side / 2.0)), Press::Cancel);
        assert_eq!(press_at(&r, rw, &mut fonts, 20, 10), Press::Free);
        for v in [View::Done { text: "t".into() }, View::Failed { text: "f".into() }] {
            assert_eq!(press_at(&v, 300.0, &mut fonts, 150, 10), Press::Free, "{v:?}");
        }
    }

    #[test]
    fn a_press_is_a_drag_only_past_the_slop() {
        assert!(!is_drag((10, 10), (10, 10)));
        assert!(!is_drag((10, 10), (12, 11)), "3 pixels in all is still a click");
        assert!(is_drag((10, 10), (12, 12)));
        assert!(is_drag((10, 10), (10, 6)));
    }

    #[test]
    fn only_a_window_managers_configure_notify_carries_the_screen_place() {
        assert!(is_synthetic(22 | 0x80));
        assert!(!is_synthetic(22));
    }

    #[test]
    fn the_cancel_control_shows_while_a_dictation_works() {
        let mut fonts = crate::draw::Fonts::load();
        for v in [rec("BlackHole 2ch"), View::Busy { label: "转写中…".into() }] {
            let (w, h) = layout_view(&v, &mut fonts);
            let (x, y, side) = cancel_box(&v, w, &mut fonts).expect("a cancel control");
            assert!(x > 0.0 && x + side <= w && y >= 0.0 && y + side <= h, "inside {w}x{h}: {x},{y} {side}");
            if let View::Recording { .. } = v {
                // The meter ends at w - PAD_R - CANCEL_BOX - GAP (render_view_hot's meter_x + meter_w).
                assert!(x >= w - PAD_R - CANCEL_BOX - GAP, "right of the meter");
            }
        }
        for v in [View::Idle { name: "N".into(), chip: "c".into() }, View::Done { text: "t".into() }, View::Failed { text: "f".into() }] {
            assert!(cancel_box(&v, 300.0, &mut fonts).is_none(), "{v:?}");
        }
    }

    /// The idle strip leads with the name, then the chip; the name's plate and the chip never
    /// overlap, and a long name is cut, never widening the strip past its cap (2026-11-29).
    #[test]
    fn idle_strip_name_then_chip() {
        let mut fonts = crate::draw::Fonts::load();
        let b = idle_boxes(dictation_core::brand::DISPLAY_NAME, "结构化", &mut fonts);
        assert!(b.name.0 < b.name.1 && b.name.1 < b.chip.0 && b.chip.0 < b.chip.1, "{b:?}");
        let short = layout_view(&View::Idle { name: dictation_core::brand::DISPLAY_NAME.into(), chip: "结构化".into() }, &mut fonts).0;
        let long = layout_view(&View::Idle { name: "語".repeat(32), chip: "结构化".into() }, &mut fonts).0;
        assert!(long > short && long <= short + NAME_MAX_IDLE, "{short} {long}");
        let rename = layout_view(&View::Rename { text: dictation_core::brand::DISPLAY_NAME.into(), before: dictation_core::brand::DISPLAY_NAME.into(), all: true, placeholder: dictation_core::brand::DISPLAY_NAME.into(), hint: "回车 保存 · Esc 取消".into() }, &mut fonts);
        assert!(rename.1 > row_h(&mut fonts), "the keys line is under the field");
    }
}
