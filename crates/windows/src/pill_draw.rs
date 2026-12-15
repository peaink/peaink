//! The pill's look, written once for every renderer: its views, the layout (sizes and the
//! click targets) and the drawing, against a small `Canvas` (text, rectangles, circles). The
//! resident draws it with GDI (pill.rs); the render tests draw the very same calls into a PNG
//! with a software rasterizer (tests/pill_render.rs), so the design rounds and the regression
//! screenshots are made on any host. Pure: builds and is tested everywhere.
//!
//! The views (2026-11-29, the display name; the polish styles before it):
//! - idle: a slim strip led by the display name (brand.toml's, unless renamed), then the polish style
//!   ("Polish style  Prompt ▾") and a hint column. Two click targets, each with a hover
//!   background: the name (rename it in place) and the style (the "Polish styles" menu). The hint
//!   column says what the pointer is over ("Click to rename"), else the idle keys; its width is
//!   the widest of its texts, so hovering never resizes the strip.
//! - editing: the name's target becomes a text field with an accent focus ring (the resident's
//!   EDIT control sits inside `Layout::edit`); the hint says Enter saves and Esc cancels.
//! - recording: the header leads with the name, the engine beside it in secondary text, the
//!   clock and the level bars on the right; under it the style chips, the stop line, the keys.
//! - a message: the name in secondary text, then "Transcribing…" or what went wrong.

/// 0xRRGGBB.
pub type Rgb = u32;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect { left, top, right, bottom }
    }
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }
    pub fn width(&self) -> i32 {
        self.right - self.left
    }
    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
    pub fn inset(&self, d: i32) -> Rect {
        Rect::new(self.left + d, self.top + d, self.right - d, self.bottom - d)
    }
}

/// A Segoe UI face: its size in logical pixels (96 dpi) and its weight (400, 600, 700).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct Font {
    pub size: i32,
    pub weight: u16,
}

const fn font(size: i32, weight: u16) -> Font {
    Font { size, weight }
}

/// What the pill is drawn with. Coordinates and sizes are device pixels; `dpi` turns logical
/// pixels into device pixels (`px`). Text is drawn with its cell's top at `y`, as GDI's TextOut.
pub trait Canvas {
    fn dpi(&self) -> i32;
    /// The text's advance width.
    fn text_width(&mut self, f: Font, s: &str) -> i32;
    /// The font's cell height (ascent + descent; GDI's tmHeight).
    fn line_height(&mut self, f: Font) -> i32;
    fn text(&mut self, f: Font, s: &str, x: i32, y: i32, color: Rgb);
    fn fill(&mut self, r: Rect, color: Rgb);
    /// A rounded rectangle, filled, with a one-pixel edge; `radius` as GDI's RoundRect takes it
    /// (the corner ellipse's width).
    fn round_rect(&mut self, r: Rect, radius: i32, fill: Rgb, edge: Rgb);
    /// A circle or ellipse: filled when `fill` is set, outlined `pen` pixels wide in `edge`.
    fn ellipse(&mut self, r: Rect, fill: Option<Rgb>, edge: Rgb, pen: i32);
    /// A straight stroke `pen` pixels wide with round ends.
    fn line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, color: Rgb, pen: i32);
}

/// Logical pixels (96 dpi) to the canvas's device pixels.
pub fn px(c: &dyn Canvas, v: i32) -> i32 {
    v * c.dpi() / 96
}

/// The colours of one appearance. Contrast (WCAG 2.1, against `bg`; checked by the tests): `fg`
/// and `dim` at least 4.5:1, the accent ring and the hover fill visible against `bg`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Theme {
    pub dark: bool,
    pub bg: Rgb,
    pub fg: Rgb,
    pub dim: Rgb,
    pub hover: Rgb,
    pub hover_edge: Rgb,
    pub divider: Rgb,
    /// The 1-px frame inside the window region (Windows 11 flyouts carry one).
    pub border: Rgb,
    pub chip: Rgb,
    pub chip_edge: Rgb,
    pub chip_on: Rgb,
    pub chip_on_edge: Rgb,
    pub chip_on_fg: Rgb,
    pub accent: Rgb,
    pub field: Rgb,
    pub selection: Rgb,
    pub selection_fg: Rgb,
    pub idle_dot: Rgb,
    pub rec: Rgb,
    pub amber: Rgb,
    pub meter_on: Rgb,
    pub meter_off: Rgb,
    pub error: Rgb,
}

impl Theme {
    pub const DARK: Theme = Theme {
        dark: true,
        bg: 0x1C1C1E,
        fg: 0xFFFFFF,
        dim: 0xA1A1AA,
        hover: 0x313136,
        hover_edge: 0x48484E,
        divider: 0x3A3A3F,
        border: 0x3F3F45,
        chip: 0x2C2C30,
        chip_edge: 0x48484E,
        chip_on: 0x1F4E66,
        chip_on_edge: 0x64D2FF,
        chip_on_fg: 0xFFFFFF,
        accent: 0x60CDFF,
        field: 0x101012,
        selection: 0x0063B1,
        selection_fg: 0xFFFFFF,
        idle_dot: 0x8E8E93,
        rec: 0xFF453A,
        amber: 0xFF9F0A,
        meter_on: 0x6EED87,
        meter_off: 0x5A5A60,
        error: 0xFF8A80,
    };
    pub const LIGHT: Theme = Theme {
        dark: false,
        bg: 0xF9F9FB,
        fg: 0x1A1A1A,
        dim: 0x5E5E66,
        hover: 0xE9E9ED,
        hover_edge: 0xD0D0D6,
        divider: 0xD8D8DE,
        border: 0xC6C6CE,
        chip: 0xECECF0,
        chip_edge: 0xD0D0D6,
        chip_on: 0xD6ECFA,
        chip_on_edge: 0x0067C0,
        chip_on_fg: 0x003E73,
        accent: 0x0067C0,
        field: 0xFFFFFF,
        selection: 0x0067C0,
        selection_fg: 0xFFFFFF,
        idle_dot: 0x8A8A90,
        rec: 0xD13438,
        amber: 0xB35C00,
        meter_on: 0x0F7B0F,
        meter_off: 0xA8A8B0,
        error: 0xC42B1C,
    };
    pub fn for_dark(dark: bool) -> Theme {
        if dark {
            Theme::DARK
        } else {
            Theme::LIGHT
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tone {
    Recording,
    Warning,
    Busy,
    Error,
}

/// The message view's background and text colour for its tone (at least 4.5:1, and the name's
/// softer colour too): a busy message takes the appearance's own colours, the alarms keep theirs.
fn tone_colors(t: Tone, th: &Theme) -> (Rgb, Rgb) {
    match t {
        Tone::Recording => (0xB42828, 0xFFFFFF),
        Tone::Warning => (0x854C00, 0xFFFFFF),
        Tone::Busy => (th.bg, th.fg),
        Tone::Error => (0x9E3A0E, 0xFFFFFF),
    }
}

/// What the pill shows.
#[derive(Clone, PartialEq, Debug)]
pub enum View {
    Hidden,
    /// Between dictations: the name, the polish style, and what picks the next one.
    Idle { name: String, style: String, hint: String },
    /// `left`: the seconds before the recording stops by itself, shown with the warning.
    Recording { name: String, engine: String, seconds: u32, warning: bool, left: u32, chips: Vec<(String, bool)>, stop: String, hint: String },
    Message { name: String, text: String, tone: Tone },
}

/// One entry of the pill's menu (a native popup menu on Windows): a section header (disabled),
/// a separator, or a command with its id.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum MenuItem {
    Header(String),
    Separator,
    Command { id: u32, label: String, checked: bool },
}

/// The part of the idle strip under the pointer.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Hit {
    #[default]
    None,
    Name,
    Style,
}

/// The pointer and the rename field, which change how the idle strip is drawn.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Ui {
    pub hover: Hit,
    /// The rename field is open.
    pub editing: bool,
    /// Why the typed name cannot be saved (shown in the hint column while editing).
    pub edit_error: Option<String>,
    /// The software renderer only: the field's text, drawn selected (on Windows the EDIT
    /// control draws itself inside `Layout::edit`).
    pub edit_preview: Option<String>,
    /// The pointer is on the cancel control.
    pub hover_cancel: bool,
}

/// The hint column's texts.
pub const HINT_RENAME: &str = dictation_core::display_name::RENAME_HINT;
pub const HINT_STYLE: &str = "Click to choose the polish style";
pub const HINT_EDITING: &str = "Enter saves · Esc cancels";

/// The widest a name is drawn before it is cut with "…" (logical pixels).
const NAME_MAX_IDLE: i32 = 220;
const NAME_MAX_REC: i32 = 260;
/// The name's inset in its target, idle and in the field alike.
const NAME_INSET: i32 = 12;
/// The rename field's least width (logical pixels), so a short name leaves room to type.
const FIELD_MIN: i32 = 150;

const F_NAME: Font = font(14, 600);
/// The rename field's font: the name's own, so the text does not jump when the field opens.
pub const FIELD_FONT: Font = F_NAME;
const F_LABEL: Font = font(12, 400);
const F_VALUE: Font = font(13, 600);
const F_HINT: Font = font(12, 400);
const F_HEAD: Font = font(15, 600);
const F_ENGINE: Font = font(12, 400);
const F_CHIP: Font = font(13, 600);
const F_STOP: Font = font(14, 600);
const F_CLOCK: Font = font(14, 400);
const F_MSG: Font = font(15, 600);
const F_MSG_NAME: Font = font(14, 600);
/// The cancel control's symbol (dictation-core's `actions::CANCEL_SYMBOL`, in Segoe UI).
const F_CANCEL: Font = font(18, 400);
/// The cancel control's square (logical pixels): a target big enough for a quick click.
const CANCEL_BOX: i32 = 24;

/// Whether a message view is a dictation still at work (its cancel control shows).
pub fn cancellable(v: &View) -> bool {
    matches!(v, View::Recording { .. } | View::Message { tone: Tone::Busy, .. })
}

/// The cancel control: its symbol centred in its square, the hover plate behind it.
fn cancel_control(c: &mut dyn Canvas, r: Rect, hover: bool, fg: Rgb, plate: Rgb, edge: Rgb) {
    if hover {
        c.round_rect(r, px(c, 8), plate, edge);
    }
    let s = dictation_core::actions::CANCEL_SYMBOL;
    let x = r.left + (r.width() - c.text_width(F_CANCEL, s)) / 2;
    let y = mid_y(c, F_CANCEL, r.top, r.bottom);
    c.text(F_CANCEL, s, x, y, fg);
}

pub const BARS: usize = 24;

/// The view's geometry: its size, the click targets and the parts' places.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Layout {
    pub w: i32,
    pub h: i32,
    /// The idle strip's name target (and the rename field's frame while editing).
    pub name: Rect,
    /// Where the resident's EDIT control goes while editing (inside `name`).
    pub edit: Rect,
    /// The idle strip's style target.
    pub style: Rect,
    /// The hint column's left edge.
    pub hint_x: i32,
    /// The name as drawn (cut to fit).
    pub name_text: String,
    pub chips: Vec<(String, bool, Rect)>,
    pub stop_y: i32,
    pub hint_y: i32,
    /// The corner ellipse's width for the window region.
    pub corner: i32,
    /// The cancel control (item 473), while a dictation records or is transcribed or polished;
    /// empty otherwise.
    pub cancel: Rect,
}

impl Layout {
    /// A click on the cancel control: it cancels the dictation.
    pub fn cancel_hit(&self, x: i32, y: i32) -> bool {
        self.cancel.width() > 0 && self.cancel.contains(x, y)
    }

    pub fn hit(&self, x: i32, y: i32) -> Hit {
        if self.name.contains(x, y) {
            Hit::Name
        } else if self.style.contains(x, y) {
            Hit::Style
        } else {
            Hit::None
        }
    }
}

/// What a left press on the pill is for, by where it lands (item 571, the Mac's `Press`): the
/// cancel control first (while a dictation works), then the idle strip's name and its style, else
/// the free area, where a drag moves the pill and a click opens or closes the key-term panel.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Press {
    Cancel,
    Rename,
    /// The polish style: its menu.
    Style,
    Free,
}

/// The pill's one hit test for a left press at (x, y) on view `v` laid out as `l`.
pub fn press_at(v: &View, l: &Layout, x: i32, y: i32) -> Press {
    let idle = matches!(v, View::Idle { .. });
    if !idle && l.cancel_hit(x, y) {
        return Press::Cancel;
    }
    match (idle, l.hit(x, y)) {
        (true, Hit::Name) => Press::Rename,
        (true, Hit::Style) => Press::Style,
        _ => Press::Free,
    }
}

/// Whether a click on the free area may open the key-term panel on this view: the idle strip and a
/// failed dictation's message (the Mac's Idle, Done and Failed; Windows shows the strip when one is
/// done), never while a dictation records, is transcribed or polished (its delivery must never land
/// in the panel).
pub fn panel_allowed(v: &View) -> bool {
    // Recording too (item 644): to look up or add a term mid-sentence; the end of the speech (the
    // transcribing message) closes it, and the delivery waits until its window is gone.
    matches!(v, View::Idle { .. } | View::Recording { .. } | View::Message { tone: Tone::Error, .. })
}

/// `s` cut with "…" to fit `max` device pixels (whole characters; never mid-character).
pub fn fit(c: &mut dyn Canvas, f: Font, s: &str, max: i32) -> String {
    if c.text_width(f, s) <= max {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let t: String = chars[..mid].iter().collect::<String>() + "…";
        if c.text_width(f, &t) <= max {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    chars[..lo].iter().collect::<String>().trim_end().to_string() + "…"
}

/// The longest tail of `s` that fits `max` device pixels (what a scrolled text field shows).
pub fn tail_fit(c: &mut dyn Canvas, f: Font, s: &str, max: i32) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut start = 0;
    while start < chars.len() && c.text_width(f, &chars[start..].iter().collect::<String>()) > max {
        start += 1;
    }
    chars[start..].iter().collect()
}

/// The drop-down chevron's width (logical pixels).
const CHEVRON_W: i32 = 8;

/// A drop-down chevron (Windows 11's shape: two strokes), left edge `x`, centred on `cy`.
fn chevron(c: &mut dyn Canvas, x: i32, cy: i32, color: Rgb) {
    let (w, h, pen) = (px(c, CHEVRON_W), px(c, 4), px(c, 1).max(1) + px(c, 1) / 2);
    let top = cy - h / 2;
    c.line(x, top, x + w / 2, top + h, color, pen);
    c.line(x + w / 2, top + h, x + w, top, color, pen);
}

/// The idle strip's hint column texts for `hint` (the idle keys), widest decides its width.
fn hint_texts<'a>(hint: &'a str, ui: &'a Ui) -> [&'a str; 4] {
    [hint, HINT_RENAME, HINT_STYLE, ui.edit_error.as_deref().unwrap_or(HINT_EDITING)]
}

/// The hint column's text now.
fn hint_now<'a>(hint: &'a str, ui: &'a Ui) -> &'a str {
    if ui.editing {
        ui.edit_error.as_deref().unwrap_or(HINT_EDITING)
    } else {
        match ui.hover {
            Hit::Name => HINT_RENAME,
            Hit::Style => HINT_STYLE,
            Hit::None => hint,
        }
    }
}

const STYLE_LABEL: &str = "Polish style";

pub fn layout(c: &mut dyn Canvas, v: &View, ui: &Ui) -> Layout {
    let p = |c: &dyn Canvas, v: i32| px(c, v);
    match v {
        View::Idle { name, style, hint } => {
            let h = p(c, 36);
            let (top, bottom) = (p(c, 4), h - p(c, 4));
            let name_text = { let max = p(c, NAME_MAX_IDLE); fit(c, F_NAME, name, max) };
            // The name target: the name with padding either side (only what renames is inside).
            let inner = c.text_width(F_NAME, &name_text);
            let name_w = if ui.editing { (inner + p(c, 40)).max(p(c, FIELD_MIN)) } else { p(c, NAME_INSET) + inner + p(c, 12) };
            let name_r = Rect::new(p(c, 5), top, p(c, 5) + name_w, bottom);
            // The field's text starts where the name was drawn (12 in), so nothing jumps.
            let edit = Rect::new(name_r.left + p(c, NAME_INSET), name_r.top + p(c, 4), name_r.right - p(c, 10), name_r.bottom - p(c, 4));
            let sx = name_r.right + p(c, 9);
            let style_w = p(c, 10) + c.text_width(F_LABEL, STYLE_LABEL) + p(c, 6) + c.text_width(F_VALUE, style) + p(c, 8) + p(c, CHEVRON_W) + p(c, 10);
            let style_r = Rect::new(sx, top, sx + style_w, bottom);
            let hint_x = style_r.right + p(c, 10);
            let hint_w = hint_texts(hint, ui).iter().filter(|t| !t.is_empty()).map(|t| c.text_width(F_HINT, t)).max().unwrap_or(0);
            let w = if hint_w > 0 { hint_x + hint_w + p(c, 14) } else { style_r.right + p(c, 4) };
            Layout { w, h, name: name_r, edit, style: style_r, hint_x, name_text, corner: p(c, 14), ..Default::default() }
        }
        View::Recording { name, chips, .. } => {
            let w = p(c, 560);
            let (margin, gap, pad, ch) = (p(c, 14), p(c, 6), p(c, 8), p(c, 22));
            let widths: Vec<f32> = chips.iter().map(|(l, _)| (c.text_width(F_CHIP, l) + 2 * pad) as f32).collect();
            let places = dictation_core::polish_styles::chip_rows(&widths, margin as f32, (w - margin) as f32, gap as f32);
            let top = p(c, 44);
            let mut rows = 1;
            let rects = chips
                .iter()
                .zip(widths.iter().zip(places))
                .map(|((l, on), (cw, (row, x)))| {
                    rows = rows.max(row + 1);
                    let y = top + row as i32 * (ch + p(c, 6));
                    (l.clone(), *on, Rect::new(x as i32, y, x as i32 + *cw as i32, y + ch))
                })
                .collect();
            let stop_y = top + rows as i32 * (ch + p(c, 6)) + p(c, 4);
            let hint_y = stop_y + p(c, 22);
            let name_text = { let max = p(c, NAME_MAX_REC); fit(c, F_HEAD, name, max) };
            // The header's right end (6..38), before the meter.
            let (b, mid) = (p(c, CANCEL_BOX), p(c, 22));
            let cancel = Rect::new(w - p(c, 8) - b, mid - b / 2, w - p(c, 8), mid + b / 2);
            Layout { w, h: hint_y + p(c, 28), chips: rects, stop_y, hint_y, name_text, corner: p(c, 16), cancel, ..Default::default() }
        }
        View::Message { name, text, .. } => {
            let name_text = { let max = p(c, 160); fit(c, F_MSG_NAME, name, max) };
            let wn = c.text_width(F_MSG_NAME, &name_text) + p(c, 14);
            let room = if cancellable(v) { p(c, CANCEL_BOX + 8) } else { 0 };
            let w = (wn + c.text_width(F_MSG, text) + p(c, 48) + room).max(p(c, 200)).min(p(c, 720) + room);
            let (h, b) = (p(c, 40), p(c, CANCEL_BOX));
            let cancel = if room > 0 { Rect::new(w - p(c, 8) - b, (h - b) / 2, w - p(c, 8), (h + b) / 2) } else { Rect::default() };
            Layout { w, h, name_text, corner: p(c, 14), cancel, ..Default::default() }
        }
        View::Hidden => Layout { w: 10, h: 10, ..Default::default() },
    }
}

/// The y that centres font `f`'s cell in the band `top..bottom`.
fn mid_y(c: &mut dyn Canvas, f: Font, top: i32, bottom: i32) -> i32 {
    top + (bottom - top - c.line_height(f)) / 2
}

/// The top for font `small` whose baseline meets that of `big` drawn with its top at `y_big`
/// (Segoe UI's ascent is 2210 of its 2724-unit cell, about 0.81), so mixed sizes on one line
/// share a baseline instead of each being centred.
fn on_baseline(c: &mut dyn Canvas, small: Font, big: Font, y_big: i32) -> i32 {
    y_big + (c.line_height(big) - c.line_height(small)) * 81 / 100
}

/// Draws `v` in `rc` (the window's client area, origin 0, 0). `levels`: the recording meter's
/// readings, newest last.
pub fn paint(c: &mut dyn Canvas, rc: Rect, v: &View, ui: &Ui, th: &Theme, levels: &[f32; BARS]) {
    let l = layout(c, v, ui);
    let p = |c: &dyn Canvas, v: i32| px(c, v);
    match v {
        View::Idle { style, hint, .. } => {
            c.fill(rc, th.bg);
            c.round_rect(rc, l.corner, th.bg, th.border);
            // The name target: hover fill, or the field with its focus ring while editing.
            let r = l.name;
            if ui.editing {
                // The focus ring, red while the typed name cannot be saved.
                let ring = if ui.edit_error.is_some() { th.error } else { th.accent };
                c.round_rect(r, p(c, 8), ring, ring);
                c.round_rect(r.inset(p(c, 2)), p(c, 6), th.field, th.field);
            } else if ui.hover == Hit::Name {
                c.round_rect(r, p(c, 8), th.hover, th.hover_edge);
            }
            if ui.editing {
                if let Some(t) = &ui.edit_preview {
                    let y = mid_y(c, F_NAME, l.edit.top, l.edit.bottom);
                    // An EDIT control scrolls to the caret: the tail that fits shows.
                    let room = l.edit.width();
                    let t = &tail_fit(c, F_NAME, t, room);
                    let tw = c.text_width(F_NAME, t);
                    // As opened: the name selected; once typed into (a refusal), plain text.
                    let (x, one, lh) = (l.edit.left, p(c, 1), c.line_height(F_NAME));
                    if ui.edit_error.is_none() {
                        c.fill(Rect::new(x - one, y, x + tw + one, y + lh), th.selection);
                        c.text(F_NAME, t, x, y, th.selection_fg);
                    } else {
                        c.text(F_NAME, t, x, y, th.fg);
                    }
                }
            } else {
                let y = mid_y(c, F_NAME, 0, l.h);
                c.text(F_NAME, &l.name_text, r.left + p(c, NAME_INSET), y, th.fg);
            }
            // The divider between the two targets.
            let dx = l.name.right + p(c, 4);
            c.fill(Rect::new(dx, p(c, 11), dx + p(c, 1).max(1), l.h - p(c, 11)), th.divider);
            // The style target: "Polish style  Prompt ▾".
            let s = l.style;
            if ui.hover == Hit::Style && !ui.editing {
                c.round_rect(s, p(c, 8), th.hover, th.hover_edge);
            }
            let mut x = s.left + p(c, 10);
            // One baseline for the whole strip: the name's, centred.
            let yn = mid_y(c, F_NAME, 0, l.h);
            let yl = on_baseline(c, F_LABEL, F_NAME, yn);
            let yv = on_baseline(c, F_VALUE, F_NAME, yn);
            c.text(F_LABEL, STYLE_LABEL, x, yl, th.dim);
            x += c.text_width(F_LABEL, STYLE_LABEL) + p(c, 6);
            c.text(F_VALUE, style, x, yv, th.fg);
            x += c.text_width(F_VALUE, style) + p(c, 8);
            chevron(c, x, (s.top + s.bottom) / 2, th.dim);
            // The hint column.
            let t = hint_now(hint, ui);
            if !t.is_empty() {
                let color = if ui.editing && ui.edit_error.is_some() { th.error } else { th.dim };
                let yn = mid_y(c, F_NAME, 0, l.h);
                let y = on_baseline(c, F_HINT, F_NAME, yn);
                c.text(F_HINT, t, l.hint_x, y, color);
            }
        }
        View::Recording { name, engine, seconds, warning, left, stop, hint, .. } => {
            c.fill(rc, th.bg);
            c.round_rect(rc, l.corner, th.bg, th.border);
            let live = if *warning { th.amber } else { th.rec };
            let (head_top, head_bottom) = (p(c, 6), p(c, 38));
            let cy = (head_top + head_bottom) / 2;
            // Right to left: the cancel control, the meter, the clock, its live dot; the name and engine get the rest.
            cancel_control(c, l.cancel, ui.hover_cancel, th.dim, th.hover, th.hover_edge);
            let (bw, bg) = (p(c, 3), p(c, 2));
            let right = l.cancel.left - p(c, 8);
            let meter_left = right - BARS as i32 * (bw + bg) + bg;
            for (i, lv) in levels.iter().enumerate() {
                let bx = meter_left + i as i32 * (bw + bg);
                let h = ((lv.sqrt().min(1.0)) * p(c, 20) as f32).max(p(c, 2) as f32) as i32;
                let col = if *lv > 0.02 { th.meter_on } else { th.meter_off };
                c.fill(Rect::new(bx, cy - h / 2, bx + bw, cy + h / 2 + 1), col);
            }
            let clock = if *warning { format!("Recording {}:{:02} · {}:{:02} left", seconds / 60, seconds % 60, left / 60, left % 60) } else { format!("Recording {}:{:02}", seconds / 60, seconds % 60) };
            let cw = c.text_width(F_CLOCK, &clock);
            let yh = mid_y(c, F_HEAD, head_top, head_bottom);
            let yc = on_baseline(c, F_CLOCK, F_HEAD, yh);
            let cx = meter_left - p(c, 12) - cw;
            c.text(F_CLOCK, &clock, cx, yc, if *warning { th.amber } else { th.fg });
            let dot_left = cx - p(c, 16);
            c.ellipse(Rect::new(dot_left, cy - p(c, 5), cx - p(c, 6), cy + p(c, 5)), Some(live), live, 1);
            let x = p(c, 14);
            let ew = if engine.is_empty() { 0 } else { c.text_width(F_ENGINE, engine) + p(c, 8) };
            let room = (dot_left - p(c, 16) - x - ew).min(p(c, NAME_MAX_REC));
            let name_text = fit(c, F_HEAD, name, room);
            c.text(F_HEAD, &name_text, x, yh, th.fg);
            if !engine.is_empty() {
                let ex = x + c.text_width(F_HEAD, &name_text) + p(c, 8);
                let ye = on_baseline(c, F_ENGINE, F_HEAD, yh);
                c.text(F_ENGINE, engine, ex, ye, th.dim);
            }
            // A hairline under the header.
            c.fill(Rect::new(p(c, 14), p(c, 40), l.w - p(c, 14), p(c, 40) + 1), th.divider);
            for (label, on, r) in &l.chips {
                // Labels, not buttons (keys pick them): only the lit one has an edge.
                c.round_rect(*r, p(c, 8), if *on { th.chip_on } else { th.chip }, if *on { th.chip_on_edge } else { th.chip });
                let y = mid_y(c, F_CHIP, r.top, r.bottom);
                c.text(F_CHIP, label, r.left + p(c, 8), y, if *on { th.chip_on_fg } else { th.dim });
            }
            c.text(F_STOP, stop, p(c, 14), l.stop_y, th.fg);
            c.text(F_HINT, hint, p(c, 14), l.hint_y, th.dim);
        }
        View::Message { text, tone, .. } => {
            let (bg, fg) = tone_colors(*tone, th);
            let edge = if *tone == Tone::Busy { th.border } else { blend(fg, bg, 0.25) };
            c.fill(rc, bg);
            c.round_rect(rc, l.corner, bg, edge);
            let wn = c.text_width(F_MSG_NAME, &l.name_text);
            let gap = p(c, 14);
            // The text is centred in what the cancel control leaves.
            let room = if l.cancel.width() > 0 { l.w - l.cancel.left } else { 0 };
            let max_t = l.w - room - p(c, 48) - wn - gap;
            let t = fit(c, F_MSG, text, max_t);
            let wt = c.text_width(F_MSG, &t);
            let x0 = (l.w - room - (wn + gap + wt)) / 2;
            if l.cancel.width() > 0 {
                cancel_control(c, l.cancel, ui.hover_cancel, blend(fg, bg, 0.8), th.hover, th.hover_edge);
            }
            let soft = blend(fg, bg, 0.8);
            let yt = mid_y(c, F_MSG, 0, l.h);
            let yn = on_baseline(c, F_MSG_NAME, F_MSG, yt);
            c.text(F_MSG_NAME, &l.name_text, x0, yn, soft);
            let sx = x0 + wn + gap / 2;
            c.fill(Rect::new(sx, p(c, 12), sx + 1, l.h - p(c, 12)), blend(fg, bg, 0.35));
            c.text(F_MSG, &t, x0 + wn + gap, yt, fg);
        }
        View::Hidden => {}
    }
}

/// `a` over `b` at opacity `t`.
pub fn blend(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let ch = |s: u32| -> u32 {
        let (x, y) = (((a >> s) & 0xFF) as f32, ((b >> s) & 0xFF) as f32);
        ((x * t + y * (1.0 - t)).round() as u32) << s
    };
    ch(16) | ch(8) | ch(0)
}

/// WCAG 2.1 contrast ratio of two colours.
pub fn contrast(a: Rgb, b: Rgb) -> f32 {
    fn lum(c: Rgb) -> f32 {
        let f = |v: u32| {
            let s = v as f32 / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * f((c >> 16) & 0xFF) + 0.7152 * f((c >> 8) & 0xFF) + 0.0722 * f(c & 0xFF)
    }
    let (x, y) = (lum(a), lum(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every character 7 logical pixels wide at size 13 (scaled by size), cells 1.33 em.
    struct Mono(i32);
    impl Canvas for Mono {
        fn dpi(&self) -> i32 {
            self.0
        }
        fn text_width(&mut self, f: Font, s: &str) -> i32 {
            s.chars().count() as i32 * f.size * 7 / 13 * self.0 / 96
        }
        fn line_height(&mut self, f: Font) -> i32 {
            f.size * 4 / 3 * self.0 / 96
        }
        fn text(&mut self, _: Font, _: &str, _: i32, _: i32, _: Rgb) {}
        fn fill(&mut self, _: Rect, _: Rgb) {}
        fn round_rect(&mut self, _: Rect, _: i32, _: Rgb, _: Rgb) {}
        fn ellipse(&mut self, _: Rect, _: Option<Rgb>, _: Rgb, _: i32) {}
        fn line(&mut self, _: i32, _: i32, _: i32, _: i32, _: Rgb, _: i32) {}
    }

    fn idle(name: &str) -> View {
        View::Idle { name: name.into(), style: "Prompt".into(), hint: "Ctrl+Alt+1–9 or click: next dictation's style".into() }
    }

    #[test]
    fn the_cancel_control_shows_while_a_dictation_works_and_takes_its_clicks() {
        let mut c = Mono(144);
        let rec = View::Recording { name: "N".into(), engine: "ChatGPT".into(), seconds: 3, warning: false, left: 0, chips: vec![("1 Prompt".into(), true)], stop: "stop".into(), hint: "keys".into() };
        let busy = View::Message { name: "N".into(), text: "Transcribing…".into(), tone: Tone::Busy };
        let failed = View::Message { name: "N".into(), text: "Nothing heard".into(), tone: Tone::Error };
        for v in [&rec, &busy] {
            let l = layout(&mut c, v, &Ui::default());
            assert!(cancellable(v) && l.cancel.width() >= px(&c, CANCEL_BOX), "{v:?}");
            assert!(l.cancel.right <= l.w && l.cancel.top >= 0 && l.cancel.bottom <= l.h, "inside the pill: {:?} in {}x{}", l.cancel, l.w, l.h);
            let (cx, cy) = ((l.cancel.left + l.cancel.right) / 2, (l.cancel.top + l.cancel.bottom) / 2);
            assert!(l.cancel_hit(cx, cy));
            assert!(!l.cancel_hit(p_left(&l), cy), "the pill's left side is not the control");
        }
        for v in [&failed, &idle("N")] {
            let l = layout(&mut c, v, &Ui::default());
            assert!(!cancellable(v) && l.cancel.width() == 0 && !l.cancel_hit(l.w - 10, l.h / 2), "{v:?}");
        }
    }

    fn p_left(l: &Layout) -> i32 {
        l.w / 10
    }

    /// Item 571: the one hit test sends each press where it belongs on every view, and the panel
    /// opens only from the idle strip or a failed dictation's message.
    #[test]
    fn a_press_goes_to_the_cancel_control_the_name_the_style_or_the_free_area() {
        let mut c = Mono(144);
        let v = idle(dictation_core::brand::DISPLAY_NAME);
        let l = layout(&mut c, &v, &Ui::default());
        assert_eq!(press_at(&v, &l, l.name.left + 2, l.h / 2), Press::Rename);
        assert_eq!(press_at(&v, &l, l.style.left + 2, l.h / 2), Press::Style);
        assert_eq!(press_at(&v, &l, l.hint_x + 2, l.h / 2), Press::Free);
        assert_eq!(press_at(&v, &l, l.w - 2, 1), Press::Free);
        let rec = View::Recording { name: "N".into(), engine: "ChatGPT".into(), seconds: 3, warning: false, left: 0, chips: vec![("1 Prompt".into(), true)], stop: "stop".into(), hint: "keys".into() };
        let busy = View::Message { name: "N".into(), text: "Transcribing…".into(), tone: Tone::Busy };
        let failed = View::Message { name: "N".into(), text: "Nothing heard".into(), tone: Tone::Error };
        for w in [&rec, &busy] {
            let l = layout(&mut c, w, &Ui::default());
            let (cx, cy) = ((l.cancel.left + l.cancel.right) / 2, (l.cancel.top + l.cancel.bottom) / 2);
            assert_eq!(press_at(w, &l, cx, cy), Press::Cancel, "{w:?}");
            assert_eq!(press_at(w, &l, p_left(&l), l.h / 2), Press::Free, "{w:?}");
        }
        let lf = layout(&mut c, &failed, &Ui::default());
        assert_eq!(press_at(&failed, &lf, lf.w / 2, lf.h / 2), Press::Free);
        // Recording opens the panel too (item 644); the transcribing message (busy) never does.
        assert!(panel_allowed(&v) && panel_allowed(&rec) && panel_allowed(&failed) && !panel_allowed(&busy) && !panel_allowed(&View::Hidden));
    }

    #[test]
    fn hover_never_resizes_the_strip() {
        let mut c = Mono(96);
        let v = idle(dictation_core::brand::DISPLAY_NAME);
        let base = layout(&mut c, &v, &Ui::default());
        for hover in [Hit::Name, Hit::Style] {
            assert_eq!(layout(&mut c, &v, &Ui { hover, ..Default::default() }).w, base.w);
        }
        assert_eq!(layout(&mut c, &v, &Ui { editing: true, edit_error: Some("32 characters at most".into()), ..Default::default() }).hint_x - base.hint_x, layout(&mut c, &v, &Ui { editing: true, ..Default::default() }).hint_x - base.hint_x);
    }

    #[test]
    fn targets_do_not_overlap_and_hit_test() {
        let mut c = Mono(144);
        let l = layout(&mut c, &idle(dictation_core::brand::DISPLAY_NAME), &Ui::default());
        assert!(l.name.right < l.style.left && l.style.right <= l.hint_x);
        assert_eq!(l.hit(l.name.left + 2, l.h / 2), Hit::Name);
        assert_eq!(l.hit(l.style.left + 2, l.h / 2), Hit::Style);
        assert_eq!(l.hit(l.hint_x + 2, l.h / 2), Hit::None);
    }

    #[test]
    fn long_names_are_cut_and_the_field_has_room() {
        let mut c = Mono(96);
        let long = "W".repeat(32);
        let l = layout(&mut c, &idle(&long), &Ui::default());
        assert!(l.name_text.ends_with('…') && c.text_width(F_NAME, &l.name_text) <= NAME_MAX_IDLE);
        let short = layout(&mut c, &idle("Vi"), &Ui { editing: true, ..Default::default() });
        assert!(short.name.width() >= FIELD_MIN && short.edit.width() > 100);
        assert_eq!(fit(&mut c, F_NAME, "短い名前", 1000), "短い名前");
    }

    #[test]
    fn hint_column_says_what_the_pointer_is_over() {
        let ui = |hover| Ui { hover, ..Default::default() };
        assert_eq!(hint_now("keys", &ui(Hit::Name)), HINT_RENAME);
        assert_eq!(hint_now("keys", &ui(Hit::Style)), HINT_STYLE);
        assert_eq!(hint_now("keys", &ui(Hit::None)), "keys");
        assert_eq!(hint_now("keys", &Ui { editing: true, hover: Hit::Style, ..Default::default() }), HINT_EDITING);
    }

    #[test]
    fn colours_meet_wcag_aa() {
        for th in [Theme::DARK, Theme::LIGHT] {
            for (what, fg, bg) in [("fg", th.fg, th.bg), ("dim", th.dim, th.bg), ("dim on hover", th.dim, th.hover), ("fg on hover", th.fg, th.hover), ("chip", th.dim, th.chip), ("chip on", th.chip_on_fg, th.chip_on), ("field", th.fg, th.field), ("selection", th.selection_fg, th.selection), ("error", th.error, th.bg)] {
                assert!(contrast(fg, bg) >= 4.5, "{} {what}: {:.2}", if th.dark { "dark" } else { "light" }, contrast(fg, bg));
            }
            // Non-text: the focus ring and the recording dot at least 3:1 (WCAG 1.4.11).
            assert!(contrast(th.accent, th.bg) >= 3.0, "ring {:.2}", contrast(th.accent, th.bg));
            assert!(contrast(th.rec, th.bg) >= 3.0);
        }
        for t in [Tone::Recording, Tone::Warning, Tone::Busy, Tone::Error] {
            for th in [Theme::DARK, Theme::LIGHT] {
                let (bg, fg) = tone_colors(t, &th);
                assert!(contrast(fg, bg) >= 4.5 && contrast(blend(fg, bg, 0.8), bg) >= 4.5, "{t:?}: {:.2}", contrast(blend(fg, bg, 0.8), bg));
            }
        }
    }
}
