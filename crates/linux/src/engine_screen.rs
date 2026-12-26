//! The engine's screen on X11 as data (feature `local-asr`; stage 2, 2026-12-25): where every element of dictation-core's
//! `local_asr::screen::View` goes, what it is (its role, name, description and state), the focus order, and what a key
//! or a click does. Platform-free, so it is tested on any host; [`crate::engine_window`] only draws these nodes and
//! feeds it X's events.
//!
//! WHY AS DATA. The window is drawn without a toolkit (one pixel buffer, as the pill and the key-term panel). Every
//! label, role, state and the focus order live here, in [`Node`], apart from the drawing, and [`accessible`] hands the
//! same nodes to screen readers as an AT-SPI tree ([`crate::atspi`], item 912). The terminal does every step in plain
//! sentences too (`dictation local-engine help`).
//!
//! KEYS. Tab and Shift+Tab move the focus through the focusable nodes in reading order (the sizes count as one stop,
//! at the selected one, as a radio group does); Up and Down (and Left and Right) move between the sizes; Space presses
//! the focused button or picks the focused size; Return presses the default button (or the focused one); Escape
//! cancels a download, else closes.

use dictation_core::local_asr::screen::{Action, Tone, View};

/// A rectangle in window pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

/// What a node is, in AT-SPI's terms (`ATSPI_ROLE_*`), so the later bridge maps them one to one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Heading,
    Label,
    /// The sizes' group (AT-SPI `PANEL` with the group's name).
    Group,
    RadioButton,
    ProgressBar,
    /// A status line (AT-SPI `STATUS_BAR`/`NOTIFICATION`), with its tone.
    Status(Tone),
    PushButton,
}

/// What a press on the node does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    None,
    Size(usize),
    Act(Action),
}

/// One element of the screen: everything a screen reader needs and everything the drawing needs.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub role: Role,
    /// What a screen reader says first (a label's text, a button's label, a size's title).
    pub name: String,
    /// What it says after (a size's lines, the progress in words).
    pub description: String,
    pub rect: Rect,
    /// The text as drawn, already wrapped to the node's width.
    pub lines: Vec<String>,
    pub enabled: bool,
    pub checked: bool,
    /// Return presses it.
    pub default: bool,
    /// 0.0 to 1.0 for the progress bar.
    pub value: f32,
    /// The text's size in pixels.
    pub px: f32,
    pub target: Target,
}

impl Node {
    pub fn focusable(&self) -> bool {
        self.enabled && matches!(self.role, Role::RadioButton | Role::PushButton)
    }
}

/// Text sizes (pixels) and the screen's measures.
pub const WIDTH: f32 = 600.0;
pub const PAD: f32 = 20.0;
pub const HEADING_PX: f32 = 20.0;
pub const TEXT_PX: f32 = 14.0;
pub const SMALL_PX: f32 = 13.0;
pub const RADIO: f32 = 16.0;
pub const BUTTON_H: f32 = 30.0;

/// How the shell measures text: `wrap(text, px, max)` gives the lines; `width(text, px)`; `line(px)` the line height.
pub trait Measure {
    fn wrap(&mut self, text: &str, px: f32, max: f32) -> Vec<String>;
    fn width(&mut self, text: &str, px: f32) -> f32;
    fn line(&self, px: f32) -> f32;
}

/// The screen laid out.
#[derive(Debug, Clone, PartialEq)]
pub struct Lay {
    pub w: f32,
    pub h: f32,
    pub title: String,
    pub nodes: Vec<Node>,
}

/// Lays out `v` top to bottom: the heading, the paragraphs, the sizes with their lines, the progress, the notice, the
/// buttons right-aligned in the order given.
pub fn layout(v: &View, m: &mut dyn Measure) -> Lay {
    let inner = WIDTH - 2.0 * PAD;
    let mut nodes = vec![];
    let mut y = PAD;
    let text = |nodes: &mut Vec<Node>, role: Role, t: &str, px: f32, x: f32, y: f32, w: f32, m: &mut dyn Measure| -> f32 {
        let lines = m.wrap(t, px, w);
        let h = lines.len() as f32 * m.line(px);
        nodes.push(Node { role, name: t.to_string(), description: String::new(), rect: Rect { x, y, w, h }, lines, enabled: true, checked: false, default: false, value: 0.0, px, target: Target::None });
        h
    };
    y += text(&mut nodes, Role::Heading, &v.heading, HEADING_PX, PAD, y, inner, m) + 10.0;
    for p in &v.intro {
        y += text(&mut nodes, Role::Label, p, TEXT_PX, PAD, y, inner, m) + 6.0;
    }
    y += 8.0;
    y += text(&mut nodes, Role::Group, &v.options_label, TEXT_PX, PAD, y, inner, m) + 6.0;
    for (i, o) in v.options.iter().enumerate() {
        let title_h = m.line(TEXT_PX);
        let mut lines = vec![o.title.clone()];
        let mut h = title_h;
        let mut detail = vec![];
        for l in &o.lines {
            let w = m.wrap(l, SMALL_PX, inner - RADIO - 10.0);
            h += w.len() as f32 * m.line(SMALL_PX);
            detail.extend(w);
        }
        lines.extend(detail);
        nodes.push(Node { role: Role::RadioButton, name: o.title.clone(), description: o.lines.join(" "), rect: Rect { x: PAD, y, w: inner, h }, lines, enabled: o.enabled, checked: o.selected, default: false, value: 0.0, px: TEXT_PX, target: Target::Size(i) });
        y += h + 10.0;
    }
    if let Some(p) = &v.progress {
        nodes.push(Node { role: Role::ProgressBar, name: "Download progress".into(), description: p.words.clone(), rect: Rect { x: PAD, y, w: inner, h: 10.0 }, lines: vec![], enabled: true, checked: false, default: false, value: p.fraction as f32, px: SMALL_PX, target: Target::None });
        y += 16.0;
        y += text(&mut nodes, Role::Label, &p.words, SMALL_PX, PAD, y, inner, m) + 8.0;
    }
    if let Some(n) = &v.notice {
        y += text(&mut nodes, Role::Status(n.tone), &n.text, TEXT_PX, PAD, y, inner, m) + 8.0;
    }
    y += 8.0;
    let widths: Vec<f32> = v.buttons.iter().map(|b| (m.width(&b.label, TEXT_PX) + 28.0).max(90.0)).collect();
    let mut x = WIDTH - PAD - widths.iter().sum::<f32>() - 8.0 * (widths.len().saturating_sub(1)) as f32;
    for (b, w) in v.buttons.iter().zip(widths) {
        nodes.push(Node { role: Role::PushButton, name: b.label.clone(), description: String::new(), rect: Rect { x, y, w, h: BUTTON_H }, lines: vec![b.label.clone()], enabled: b.enabled, checked: false, default: b.default, value: 0.0, px: TEXT_PX, target: Target::Act(b.action) });
        x += w + 8.0;
    }
    y += BUTTON_H + PAD;
    Lay { w: WIDTH, h: y.ceil(), title: v.title.clone(), nodes }
}

/// What the window does after a key or a click.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    Nothing,
    /// The focus moved: draw again.
    Redraw,
    Select(usize),
    Press(Action),
}

/// X keysyms the screen answers.
pub mod keys {
    pub const TAB: u32 = 0xff09;
    pub const ISO_LEFT_TAB: u32 = 0xfe20;
    pub const RETURN: u32 = 0xff0d;
    pub const KP_ENTER: u32 = 0xff8d;
    pub const ESCAPE: u32 = 0xff1b;
    pub const SPACE: u32 = 0x20;
    pub const LEFT: u32 = 0xff51;
    pub const UP: u32 = 0xff52;
    pub const RIGHT: u32 = 0xff53;
    pub const DOWN: u32 = 0xff54;
}

/// The laid-out screen and its focus.
pub struct Screen {
    pub lay: Lay,
    /// The focused node's index.
    pub focus: Option<usize>,
    pub busy: bool,
}

impl Screen {
    /// A new layout; the focus stays on the node with the same target if it is still focusable, else goes to the
    /// default button, else the first focusable node.
    pub fn new(lay: Lay, busy: bool, keep: Option<Target>) -> Screen {
        let mut s = Screen { lay, focus: None, busy };
        let order = s.focus_order();
        s.focus = keep.and_then(|t| order.iter().copied().find(|&i| s.lay.nodes[i].target == t || (matches!(t, Target::Size(_)) && matches!(s.lay.nodes[i].target, Target::Size(_)))))
            .or_else(|| order.iter().copied().find(|&i| s.lay.nodes[i].default))
            .or_else(|| order.first().copied());
        s
    }

    /// The focus order: reading order, the sizes one stop (the checked one, else the first enabled).
    pub fn focus_order(&self) -> Vec<usize> {
        let n = &self.lay.nodes;
        let radios: Vec<usize> = (0..n.len()).filter(|&i| n[i].role == Role::RadioButton && n[i].enabled).collect();
        let radio_stop = radios.iter().copied().find(|&i| n[i].checked).or(radios.first().copied());
        (0..n.len()).filter(|&i| n[i].focusable() && (n[i].role != Role::RadioButton || Some(i) == radio_stop)).collect()
    }

    pub fn focused(&self) -> Option<&Node> {
        self.focus.map(|i| &self.lay.nodes[i])
    }

    /// A key (its keysym and whether Shift is held).
    pub fn key(&mut self, keysym: u32, shift: bool) -> Act {
        use keys::*;
        match keysym {
            TAB | ISO_LEFT_TAB => {
                let order = self.focus_order();
                if order.is_empty() {
                    return Act::Nothing;
                }
                let at = self.focus.and_then(|f| order.iter().position(|&i| i == f));
                let back = shift || keysym == ISO_LEFT_TAB;
                let next = match at {
                    None => 0,
                    Some(p) if back => (p + order.len() - 1) % order.len(),
                    Some(p) => (p + 1) % order.len(),
                };
                self.focus = Some(order[next]);
                Act::Redraw
            }
            UP | DOWN | LEFT | RIGHT => {
                let Some(f) = self.focus.filter(|&f| self.lay.nodes[f].role == Role::RadioButton) else { return Act::Nothing };
                let radios: Vec<usize> = (0..self.lay.nodes.len()).filter(|&i| self.lay.nodes[i].role == Role::RadioButton && self.lay.nodes[i].enabled).collect();
                let p = radios.iter().position(|&i| i == f).unwrap_or(0);
                let q = if matches!(keysym, UP | LEFT) { (p + radios.len() - 1) % radios.len() } else { (p + 1) % radios.len() };
                self.focus = Some(radios[q]);
                match self.lay.nodes[radios[q]].target {
                    Target::Size(i) => Act::Select(i),
                    _ => Act::Redraw,
                }
            }
            SPACE => self.focused().map(|n| target_act(n.target)).unwrap_or(Act::Nothing),
            RETURN | KP_ENTER => {
                if let Some(d) = self.lay.nodes.iter().find(|n| n.default && n.enabled) {
                    return target_act(d.target);
                }
                match self.focused().map(|n| (n.role, n.target)) {
                    Some((Role::PushButton, t)) => target_act(t),
                    _ => Act::Nothing,
                }
            }
            ESCAPE => Act::Press(if self.busy { Action::Cancel } else { Action::Close }),
            _ => Act::Nothing,
        }
    }

    /// A left click at window pixels.
    pub fn click(&mut self, x: f32, y: f32) -> Act {
        let Some(i) = self.lay.nodes.iter().position(|n| n.rect.contains(x, y) && n.focusable()) else { return Act::Nothing };
        self.focus = Some(i);
        target_act(self.lay.nodes[i].target)
    }
}

fn target_act(t: Target) -> Act {
    match t {
        Target::None => Act::Nothing,
        Target::Size(i) => Act::Select(i),
        Target::Act(a) => Act::Press(a),
    }
}

/// The colours of the light and dark appearances (contrast of text on background: 15:1 and 14:1; the secondary text
/// 7:1 and 6:1; every status colour at least 4.5:1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub bg: u32,
    pub text: u32,
    pub secondary: u32,
    pub disabled: u32,
    pub accent: u32,
    pub button: u32,
    pub button_border: u32,
    pub focus: u32,
    pub track: u32,
    pub error: u32,
    pub warning: u32,
    pub good: u32,
}

pub const LIGHT: Palette = Palette { bg: 0xFAFAFA, text: 0x1A1A1A, secondary: 0x4A4A4A, disabled: 0x8A8A8A, accent: 0x1A5FB4, button: 0xEDEDED, button_border: 0xB0B0B0, focus: 0x1A5FB4, track: 0xD8D8D8, error: 0xB3261E, warning: 0x8A5A00, good: 0x1E6B32 };
pub const DARK: Palette = Palette { bg: 0x242424, text: 0xF2F2F2, secondary: 0xC4C4C4, disabled: 0x8C8C8C, accent: 0x78AEED, button: 0x363636, button_border: 0x5A5A5A, focus: 0x78AEED, track: 0x4A4A4A, error: 0xFF8A80, warning: 0xF5C26B, good: 0x8FD19E };

impl Palette {
    pub fn tone(&self, t: Tone) -> u32 {
        match t {
            Tone::Error => self.error,
            Tone::Warning => self.warning,
            Tone::Good => self.good,
            Tone::Info => self.text,
        }
    }
}

/// The WCAG contrast ratio of two sRGB colours.
pub fn contrast(a: u32, b: u32) -> f32 {
    let lum = |c: u32| {
        let ch = |s: u32| {
            let v = ((c >> s) & 0xff) as f32 / 255.0;
            if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * ch(16) + 0.7152 * ch(8) + 0.0722 * ch(0)
    };
    let (x, y) = (lum(a), lum(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// The screen as screen readers get it (item 912): one AT-SPI object per node, in reading order, with the sizes inside
/// the group the "Size" label names. `origin` is the window's top-left corner on the screen; `active` whether the
/// window has the keyboard.
pub fn accessible(sc: &Screen, origin: (i32, i32), active: bool) -> crate::atspi::Tree {
    use crate::atspi::{role, state, Obj, Tree};
    let lay = &sc.lay;
    let mut t = Tree::new("window", role::FRAME, &lay.title, (origin.0, origin.1, lay.w as i32, lay.h as i32));
    t.origin = origin;
    t.active = active;
    let r = |n: &Node| Some((n.rect.x as i32, n.rect.y as i32, n.rect.w.ceil() as i32, n.rect.h.ceil() as i32));
    let mut group: Option<usize> = None;
    let mut labels = 0;
    for (i, n) in lay.nodes.iter().enumerate() {
        let (key, a11y_role) = match n.role {
            Role::Heading => ("heading".to_string(), role::HEADING),
            Role::Label => {
                labels += 1;
                (format!("label:{labels}"), role::LABEL)
            }
            Role::Group => ("group".into(), role::PANEL),
            Role::RadioButton => (format!("size:{}", match n.target { Target::Size(k) => k, _ => i }), role::RADIO_BUTTON),
            Role::ProgressBar => ("progress".into(), role::PROGRESS_BAR),
            Role::Status(_) => ("notice".into(), role::STATUS_BAR),
            Role::PushButton => (format!("button:{:?}", match n.target { Target::Act(a) => a, _ => Action::Close }), role::PUSH_BUTTON),
        };
        let mut o = Obj::new(key, a11y_role, n.name.clone());
        o.description = n.description.clone();
        o.rect = r(n);
        o.set(state::ENABLED, n.enabled).set(state::SENSITIVE, n.enabled);
        match n.role {
            Role::Heading => o.attributes.push(("level", "1".into())),
            Role::RadioButton => {
                o.set(state::CHECKABLE, true).set(state::CHECKED, n.checked).set(state::FOCUSABLE, n.focusable());
                o.actions = vec!["click"];
            }
            Role::PushButton => {
                o.set(state::FOCUSABLE, n.focusable()).set(state::IS_DEFAULT, n.default);
                o.actions = vec!["click"];
            }
            Role::ProgressBar => {
                o.value = Some((0.0, 1.0, f64::from(n.value)));
                o.value_text = n.description.clone();
            }
            Role::Status(tone) => o.attributes.push(("tone", format!("{tone:?}").to_lowercase())),
            _ => {}
        }
        let parent = if n.role == Role::RadioButton { group.unwrap_or(0) } else { 0 };
        let idx = t.push(parent, o);
        if n.role == Role::Group {
            // The group's name is its label's text; its rectangle grows to hold the sizes below.
            group = Some(idx);
        }
        if n.role == Role::RadioButton {
            if let Some(g) = group {
                let (gx, gy, gw, gh) = t.objs[g].rect.unwrap_or_default();
                let (_, y, _, h) = t.objs[idx].rect.unwrap_or_default();
                t.objs[g].rect = Some((gx, gy, gw, (y + h - gy).max(gh)));
            }
        }
        if sc.focus == Some(i) {
            t.focus = Some(idx);
        }
    }
    t
}

/// The node a screen reader's object key names (the keys [`accessible`] gives), for its actions.
pub fn node_for(sc: &Screen, key: &str) -> Option<usize> {
    let tree = accessible(sc, (0, 0), false);
    let i = tree.find(key)?;
    // The tree holds the window first, then one object per node in order.
    (i >= 1).then(|| i - 1).filter(|&n| n < sc.lay.nodes.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dictation_core::local_asr::screen::demo;

    /// Text as 7 px a character, no wrapping smarter than splitting at the width.
    struct Fake;
    impl Measure for Fake {
        fn wrap(&mut self, t: &str, _px: f32, max: f32) -> Vec<String> {
            let per = (max / 7.0) as usize;
            t.chars().collect::<Vec<_>>().chunks(per.max(1)).map(|c| c.iter().collect()).collect()
        }
        fn width(&mut self, t: &str, _px: f32) -> f32 {
            t.chars().count() as f32 * 7.0
        }
        fn line(&self, px: f32) -> f32 {
            px * 1.3
        }
    }

    fn screen(name: &str) -> Screen {
        let s = demo::session(name, "App").unwrap();
        Screen::new(layout(&s.view(), &mut Fake), s.busy(), None)
    }

    #[test]
    fn every_element_has_a_role_a_name_and_a_place() {
        let sc = screen("choose");
        let roles: Vec<Role> = sc.lay.nodes.iter().map(|n| n.role).collect();
        assert_eq!(roles[0], Role::Heading);
        assert_eq!(roles.iter().filter(|r| **r == Role::RadioButton).count(), 2);
        assert!(roles.contains(&Role::Group) && roles.contains(&Role::PushButton));
        for n in &sc.lay.nodes {
            assert!(!n.name.is_empty(), "{n:?}");
            assert!(n.rect.y + n.rect.h <= sc.lay.h, "{n:?} inside the window");
        }
        let radio = sc.lay.nodes.iter().find(|n| n.role == Role::RadioButton).unwrap();
        assert!(radio.description.contains("Download") && radio.description.contains("memory"), "a size's lines are its description: {}", radio.description);
    }

    #[test]
    fn a_screen_reader_gets_every_node_with_its_role_state_and_the_sizes_in_their_group() {
        use crate::atspi::{role, state};
        let sc = screen("downloading");
        let t = accessible(&sc, (100, 40), true);
        assert_eq!(t.objs[0].role, role::FRAME);
        assert_eq!(t.objs.len(), sc.lay.nodes.len() + 1, "one object per node, and the window");
        let g = t.find("group").unwrap();
        assert_eq!(t.objs[g].children.len(), 2, "both sizes sit in the Size group");
        for &c in &t.objs[g].children {
            assert_eq!(t.objs[c].role, role::RADIO_BUTTON);
            assert!(t.objs[c].has(state::CHECKABLE) && t.objs[c].actions == ["click"]);
        }
        let p = t.find("progress").unwrap();
        assert!(t.objs[p].value.is_some_and(|(_, max, cur)| max == 1.0 && cur > 0.0 && cur < 1.0));
        assert!(t.objs[p].value_text.contains('%'), "the bar's value in words: {}", t.objs[p].value_text);
        let f = t.focus.unwrap();
        assert_eq!(t.objs[f].role, role::PUSH_BUTTON, "the focus is the screen's own: Cancel while downloading");
        assert_eq!(node_for(&sc, &t.objs[f].key), sc.focus);
        let choose = accessible(&screen("choose"), (0, 0), false);
        let d = choose.find("button:Download").unwrap();
        assert!(choose.objs[d].has(state::IS_DEFAULT) && choose.objs[d].has(state::FOCUSABLE));
    }

    #[test]
    fn tab_walks_the_focus_order_and_the_sizes_are_one_stop() {
        let mut sc = screen("choose");
        let order = sc.focus_order();
        let roles: Vec<Role> = order.iter().map(|&i| sc.lay.nodes[i].role).collect();
        assert_eq!(roles, vec![Role::RadioButton, Role::PushButton, Role::PushButton], "one radio stop, then Download and Close");
        assert_eq!(sc.focused().unwrap().target, Target::Act(Action::Download), "the default button has the focus first");
        let start = sc.focus;
        for _ in 0..order.len() {
            assert_eq!(sc.key(keys::TAB, false), Act::Redraw);
        }
        assert_eq!(sc.focus, start, "Tab wraps around");
        sc.key(keys::TAB, true);
        sc.key(keys::ISO_LEFT_TAB, false);
        assert_ne!(sc.focus, start);
    }

    #[test]
    fn arrows_pick_a_size_and_space_and_return_press() {
        let mut sc = screen("choose");
        let radio = sc.focus_order()[0];
        sc.focus = Some(radio);
        // The sizes are one tab stop, the chosen one (here the larger: the demo computer has room for it); the arrows
        // move between them and wrap.
        let Target::Size(chosen) = sc.lay.nodes[radio].target else { panic!("the first tab stop is a size") };
        assert!(sc.lay.nodes[radio].checked);
        assert_eq!(sc.key(keys::DOWN, false), Act::Select((chosen + 1) % 2));
        assert_eq!(sc.key(keys::UP, false), Act::Select(chosen));
        assert_eq!(sc.key(keys::SPACE, false), Act::Select(chosen));
        assert_eq!(sc.key(keys::RETURN, false), Act::Press(Action::Download), "Return presses the default button wherever the focus is");
        assert_eq!(sc.key(keys::ESCAPE, false), Act::Press(Action::Close));
        let mut busy = screen("downloading");
        assert_eq!(busy.key(keys::ESCAPE, false), Act::Press(Action::Cancel), "Escape cancels a download");
        assert_eq!(busy.focused().unwrap().name, "Cancel download");
    }

    #[test]
    fn a_click_presses_what_it_lands_on_and_disabled_controls_take_nothing() {
        let mut sc = screen("in-use");
        let remove = sc.lay.nodes.iter().find(|n| n.target == Target::Act(Action::Remove)).unwrap().clone();
        assert!(!remove.enabled);
        assert_eq!(sc.click(remove.rect.x + 2.0, remove.rect.y + 2.0), Act::Nothing);
        assert!(!sc.focus_order().iter().any(|&i| sc.lay.nodes[i].target == Target::Act(Action::Remove)), "a disabled button is no tab stop");
        let stop = sc.lay.nodes.iter().find(|n| n.target == Target::Act(Action::StopUsing)).unwrap().clone();
        assert_eq!(sc.click(stop.rect.x + 2.0, stop.rect.y + 2.0), Act::Press(Action::StopUsing));
    }

    #[test]
    fn the_progress_bar_carries_its_words_and_value() {
        let sc = screen("downloading");
        let bar = sc.lay.nodes.iter().find(|n| n.role == Role::ProgressBar).unwrap();
        assert!(bar.value > 0.3 && bar.value < 0.4, "{}", bar.value);
        assert!(bar.description.starts_with("Downloading Qwen3-ASR 0.6B: 312 MB of "), "{}", bar.description);
    }

    #[test]
    fn a_cannot_run_screen_offers_only_close_and_its_reason_is_a_status() {
        let sc = screen("cannot-run-processor");
        let status = sc.lay.nodes.iter().find(|n| matches!(n.role, Role::Status(Tone::Error))).unwrap();
        assert!(status.name.starts_with("This computer's processor cannot run it"));
        let order = sc.focus_order();
        assert_eq!(order.len(), 1);
        assert_eq!(sc.lay.nodes[order[0]].target, Target::Act(Action::Close));
    }

    #[test]
    fn every_colour_pair_meets_the_contrast_floor_in_both_appearances() {
        for p in [LIGHT, DARK] {
            assert!(contrast(p.text, p.bg) >= 12.0);
            assert!(contrast(p.secondary, p.bg) >= 6.0);
            assert!(contrast(p.text, p.button) >= 10.0);
            for t in [Tone::Error, Tone::Warning, Tone::Good, Tone::Info] {
                assert!(contrast(p.tone(t), p.bg) >= 4.5, "{t:?} {:.2}", contrast(p.tone(t), p.bg));
            }
            assert!(contrast(p.focus, p.bg) >= 3.0, "the focus ring");
        }
    }

    #[test]
    fn every_demonstration_screen_lays_out() {
        for n in demo::NAMES {
            let sc = screen(n);
            assert!(sc.lay.h > 100.0 && sc.lay.h < 1200.0, "{n}: {}", sc.lay.h);
            assert!(sc.focus.is_some(), "{n}: something has the focus");
        }
    }
}
