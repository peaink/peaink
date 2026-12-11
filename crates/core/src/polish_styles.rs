//! Polish styles: the named group of polishers a dictation can end with, one model for every
//! shell so the Mac's pill, Inkwire for Windows' pill and the Linux pill show the same list, the
//! same active style, the same numbers and the same "what the stop key will do" line.
//!
//! THE NAME (decided 2026-11-29):
//! "Polish styles" in English, 润色风格 in Chinese, on all three systems. One entry is "a polish
//! style". `polish.toml` keeps calling them `[[template]]` (the file's schema is not renamed: the
//! Snippets app, the corpus and the speech endpoint read it), but no screen says "template".
//! "Raw" (原话) is a style too: it is how a dictation ends with no polish at all.
//!
//! THE LIST. polish.toml's templates in file order, numbered 1-9 (a tenth and later have no
//! number and are reached with next/previous), then Raw, numbered 0. Next and previous wrap.
//!
//! THE QUICK KEYS (`quick_key`): while a dictation records, and only then, the shell's dictation
//! modifier (Option on the Mac, Alt on Windows and Linux) held with a digit picks that style, and
//! with Right / Left (or Tab / Shift+Tab, where Tab is not the system's window switcher) moves to
//! the next / previous one. Each shell maps its own key codes to [`Key`] and [`Mods`], consumes
//! the key only when this returns `Some`, and passes every other key through untouched.
//!
//! Pure: no I/O, no clock, no allocation in `quick_key`; tested here.

pub const GROUP: &str = "Polish styles";
pub const GROUP_ZH: &str = "润色风格";
/// The Raw style's id: also what the speech endpoint takes for "no polish" (`POST /polish`).
pub const RAW_ID: &str = "raw";
pub const RAW_NAME: &str = "Raw";
pub const RAW_NAME_ZH: &str = "原话";
/// Raw's number; the templates take 1-9.
pub const RAW_DIGIT: u8 = 0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    En,
    Zh,
}

impl Lang {
    pub fn group(self) -> &'static str {
        match self {
            Lang::En => GROUP,
            Lang::Zh => GROUP_ZH,
        }
    }
    pub fn raw(self) -> &'static str {
        match self {
            Lang::En => RAW_NAME,
            Lang::Zh => RAW_NAME_ZH,
        }
    }
}

/// One polish style.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Style {
    pub id: String,
    pub name: String,
    pub note: Option<String>,
    /// The digit that picks it during a capture (1-9, Raw 0), or none past the ninth.
    pub digit: Option<u8>,
}

impl Style {
    pub fn is_raw(&self) -> bool {
        self.id == RAW_ID
    }
    /// "1 Structured", "0 Raw", or the bare name past the ninth.
    pub fn label(&self) -> String {
        match self.digit {
            Some(d) => format!("{d} {}", self.name),
            None => self.name.clone(),
        }
    }
}

/// The list and which style is current. Never empty: Raw is always there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Styles {
    list: Vec<Style>,
    current: usize,
}

impl Styles {
    /// `templates`: (id, name, note) in polish.toml's order (a template with Raw's id is skipped:
    /// polish.toml's lint refuses it). `selected`: the saved choice; `default`: the file's
    /// `default_template`; the first template when neither exists, Raw when there is none.
    pub fn new<I, S>(templates: I, selected: Option<&str>, default: Option<&str>, lang: Lang) -> Styles
    where
        I: IntoIterator<Item = (S, S, Option<S>)>,
        S: Into<String>,
    {
        let mut list: Vec<Style> = Vec::new();
        for (id, name, note) in templates {
            let id: String = id.into();
            if id == RAW_ID || id.is_empty() || list.iter().any(|s| s.id == id) {
                continue;
            }
            let digit = if list.len() < 9 { Some(list.len() as u8 + 1) } else { None };
            list.push(Style { id, name: name.into(), note: note.map(Into::into), digit });
        }
        list.push(Style { id: RAW_ID.into(), name: lang.raw().into(), note: None, digit: Some(RAW_DIGIT) });
        let find = |id: &str| list.iter().position(|s| s.id == id);
        let current = selected.and_then(find).or_else(|| default.and_then(find)).unwrap_or(0);
        Styles { list, current }
    }

    pub fn list(&self) -> &[Style] {
        &self.list
    }
    pub fn current(&self) -> &Style {
        &self.list[self.current]
    }
    pub fn index(&self) -> usize {
        self.current
    }
    pub fn is_raw(&self) -> bool {
        self.current().is_raw()
    }
    /// The polished stop's template id, or None when the current style is Raw.
    pub fn polished_template(&self) -> Option<&str> {
        let s = self.current();
        (!s.is_raw()).then_some(s.id.as_str())
    }
    pub fn next(&mut self) {
        self.current = (self.current + 1) % self.list.len();
    }
    pub fn prev(&mut self) {
        self.current = (self.current + self.list.len() - 1) % self.list.len();
    }
    /// Picks the style numbered `digit`; false when no style has that number.
    pub fn pick(&mut self, digit: u8) -> bool {
        match self.list.iter().position(|s| s.digit == Some(digit)) {
            Some(i) => {
                self.current = i;
                true
            }
            None => false,
        }
    }
    pub fn select(&mut self, id: &str) -> bool {
        match self.list.iter().position(|s| s.id == id) {
            Some(i) => {
                self.current = i;
                true
            }
            None => false,
        }
    }
    /// Applies a quick key; true when the current style changed.
    pub fn apply(&mut self, q: Quick) -> bool {
        let before = self.current;
        match q {
            Quick::Next => self.next(),
            Quick::Prev => self.prev(),
            Quick::Pick(d) => {
                self.pick(d);
            }
        }
        self.current != before
    }
}

/// What a quick key asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quick {
    Next,
    Prev,
    Pick(u8),
}

/// A key as the quick keys see it, mapped from each system's own codes (physical keys: the top
/// row's digits whatever the layout prints on them).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Digit(u8),
    Left,
    Right,
    Tab,
    Other,
}

/// Modifiers held with the key. `alt` is Option on the Mac.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Mods {
    pub alt: bool,
    pub shift: bool,
    pub ctrl: bool,
    /// Command on the Mac, Win/Super elsewhere.
    pub meta: bool,
}

/// The quick key a key press during a capture asks for, or None (pass the key through). The
/// dictation modifier alone (no Control, no Command/Win) with a digit picks, with Right/Left
/// moves; with Tab (`tab_cycles`: the Mac only, where ⌥Tab is free, unlike Alt+Tab elsewhere)
/// moves forward, Shift+Tab back. A digit with Shift held is not a pick (Shift+digit types a
/// symbol on most layouts; a capture never takes what typing might mean).
pub fn quick_key(mods: Mods, key: Key, tab_cycles: bool) -> Option<Quick> {
    if !mods.alt || mods.ctrl || mods.meta {
        return None;
    }
    match key {
        Key::Digit(d) if d <= 9 && !mods.shift => Some(Quick::Pick(d)),
        Key::Right if !mods.shift => Some(Quick::Next),
        Key::Left if !mods.shift => Some(Quick::Prev),
        Key::Tab if tab_cycles => Some(if mods.shift { Quick::Prev } else { Quick::Next }),
        _ => None,
    }
}

/// One stop key and the style it ends with: "Left ⌥⌥ → Prompt (terra fast)".
pub fn stop_part(key: &str, style: &str, model: Option<&str>) -> String {
    match model {
        Some(m) if !m.is_empty() => format!("{key} → {style} ({m})"),
        _ => format!("{key} → {style}"),
    }
}

/// The line under the styles while a dictation records: exactly what each stop does. The
/// polished stop ends with the current style (and its model, unless that style is Raw); the
/// raw stop, where the system has one, always ends with Raw.
pub fn stop_line(styles: &Styles, polished_key: &str, raw_key: Option<&str>, model: Option<&str>) -> String {
    let cur = styles.current();
    let mut parts = vec![stop_part(polished_key, &cur.name, if cur.is_raw() { None } else { model })];
    if let Some(k) = raw_key {
        let raw = styles.list().last().map(|s| s.name.as_str()).unwrap_or(RAW_NAME);
        parts.push(stop_part(k, raw, None));
    }
    parts.join(" · ")
}

/// The quick keys, as the pill's hint says them, for a modifier spelled `m` ("⌥", "Alt+").
pub fn keys_hint(m: &str, tab_cycles: bool, lang: Lang) -> String {
    let move_keys = if tab_cycles { format!("{m}Tab / {m}← →") } else { format!("{m}← →") };
    match lang {
        Lang::En => format!("{m}1–9 pick · {m}0 Raw · {move_keys} next/previous"),
        Lang::Zh => format!("{m}1–9 选择 · {m}0 原话 · {move_keys} 切换"),
    }
}

/// Chips in rows: (row, x) for each width, left to right from `left`, a new row when the next
/// chip would pass `right`; a chip wider than the row gets one of its own. Any unit (points,
/// pixels); the pills of all three systems lay out their style chips with it.
pub fn chip_rows(widths: &[f32], left: f32, right: f32, gap: f32) -> Vec<(usize, f32)> {
    let mut out = Vec::with_capacity(widths.len());
    let (mut row, mut x) = (0usize, left);
    for &w in widths {
        if x > left && x + w > right {
            row += 1;
            x = left;
        }
        out.push((row, x));
        x += w + gap;
    }
    out
}

/// A pill's text line laid out by measured width: `text` broken into lines no wider than `max`
/// as `width` measures them (any unit, the shell's own font), at " · " first, then at spaces, and
/// a word wider than a whole line by characters. At most `max_lines`; text left over after the
/// last is the only thing cut, and that line ends in "…" (the last resort, for screens too small).
/// The pills of all three systems wrap their hint and input lines with it (2026-11-29).
pub fn wrap_lines(text: &str, max: f32, max_lines: usize, mut width: impl FnMut(&str) -> f32) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    for (i, seg) in text.split(" · ").enumerate() {
        // The whole segment on this line, else on a line of its own, else word by word.
        let sep = if i == 0 || cur.is_empty() { "" } else { " · " };
        if width(&format!("{cur}{sep}{seg}")) <= max {
            cur = format!("{cur}{sep}{seg}");
            continue;
        }
        if !cur.is_empty() && width(seg) <= max {
            lines.push(std::mem::replace(&mut cur, seg.to_string()));
            continue;
        }
        let mut first = !cur.is_empty();
        for word in seg.split(' ') {
            let sep = if first { " · " } else if cur.is_empty() { "" } else { " " };
            first = false;
            if width(&format!("{cur}{sep}{word}")) <= max {
                cur = format!("{cur}{sep}{word}");
                continue;
            }
            if width(word) <= max {
                lines.push(std::mem::replace(&mut cur, word.to_string()));
                continue;
            }
            // A word wider than a line (or CJK, which has no spaces): by characters, from here.
            cur.push_str(sep);
            for c in word.chars() {
                cur.push(c);
                if width(&cur) > max && cur.chars().count() > 1 {
                    cur.pop();
                    let done = cur.trim_end().to_string();
                    lines.push(done);
                    cur = c.to_string();
                }
            }
        }
    }
    if !cur.is_empty() || lines.is_empty() {
        lines.push(cur);
    }
    let keep = max_lines.max(1);
    if lines.len() > keep {
        lines.truncate(keep);
        let last = lines.last_mut().expect("at least one line");
        while !last.is_empty() && width(&format!("{last}…")) > max {
            last.pop();
        }
        let kept = last.trim_end().len();
        last.truncate(kept);
        last.push('…');
    }
    lines
}

#[cfg(test)]
mod tests {
    /// One unit per character: what the wrap tests measure with.
    fn chars(s: &str) -> f32 {
        s.chars().count() as f32
    }

    #[test]
    fn wrap_fits_on_one_line_untouched() {
        assert_eq!(super::wrap_lines("BlackHole 2ch", 40.0, 3, chars), ["BlackHole 2ch"]);
        assert_eq!(super::wrap_lines("", 40.0, 3, chars), [""]);
    }

    #[test]
    fn wrap_breaks_at_the_dot_then_spaces_then_characters() {
        let hint = "⌥1–9 pick · ⌥0 Raw · ⌥Tab / ⌥← → next/previous";
        assert_eq!(super::wrap_lines(hint, 25.0, 3, chars), ["⌥1–9 pick · ⌥0 Raw", "⌥Tab / ⌥← → next/previous"]);
        let name = "Alice's AirPods Pro (2nd generation)";
        assert_eq!(super::wrap_lines(name, 20.0, 3, chars), ["Alice's AirPods Pro", "(2nd generation)"]);
        assert_eq!(super::wrap_lines("abcdefghij", 4.0, 5, chars), ["abcd", "efgh", "ij"]);
        assert_eq!(super::wrap_lines("给 AI 的指令很长很长", 6.0, 5, chars), ["给 AI 的", "指令很长很长"]);
        for l in super::wrap_lines(name, 20.0, 3, chars) {
            assert!(chars(&l) <= 20.0, "{l}");
        }
    }

    #[test]
    fn wrap_truncates_only_past_the_last_line() {
        let w = super::wrap_lines("one two three four five six", 9.0, 2, chars);
        assert_eq!(w, ["one two", "three…"]);
        assert!(w.iter().all(|l| chars(l) <= 9.0));
        assert_eq!(super::wrap_lines("abcdefghij", 4.0, 1, chars), ["abc…"]);
    }

    #[test]
    fn chips_flow_into_rows() {
        let f = super::chip_rows(&[50.0, 50.0, 50.0], 10.0, 120.0, 5.0);
        assert_eq!(f, vec![(0, 10.0), (0, 65.0), (1, 10.0)]);
        assert_eq!(super::chip_rows(&[300.0, 10.0], 0.0, 100.0, 4.0), vec![(0, 0.0), (1, 0.0)]);
    }

    use super::*;

    fn six(selected: Option<&str>) -> Styles {
        let t = [("structured", "Structured"), ("clean", "Clean"), ("message", "Message"), ("email", "Email"), ("bullets", "Bullets"), ("prompt", "Prompt")];
        Styles::new(t.iter().map(|(i, n)| (*i, *n, None)), selected, Some("structured"), Lang::En)
    }

    #[test]
    fn list_numbers_and_raw_last() {
        let s = six(None);
        let labels: Vec<String> = s.list().iter().map(Style::label).collect();
        assert_eq!(labels, ["1 Structured", "2 Clean", "3 Message", "4 Email", "5 Bullets", "6 Prompt", "0 Raw"]);
        assert_eq!(s.current().id, "structured");
        assert_eq!(s.polished_template(), Some("structured"));
    }

    #[test]
    fn saved_choice_default_and_missing() {
        assert_eq!(six(Some("prompt")).current().id, "prompt");
        assert_eq!(six(Some("raw")).current().id, "raw");
        assert!(six(Some("raw")).is_raw());
        assert_eq!(six(Some("gone")).current().id, "structured");
        let none = Styles::new(Vec::<(&str, &str, Option<&str>)>::new(), None, None, Lang::Zh);
        assert_eq!(none.list().len(), 1);
        assert_eq!(none.current().name, "原话");
        assert_eq!(none.polished_template(), None);
    }

    #[test]
    fn next_prev_wrap_and_pick() {
        let mut s = six(Some("prompt"));
        s.next();
        assert_eq!(s.current().id, "raw");
        s.next();
        assert_eq!(s.current().id, "structured");
        s.prev();
        assert_eq!(s.current().id, "raw");
        assert!(s.pick(4));
        assert_eq!(s.current().id, "email");
        assert!(s.pick(0));
        assert!(s.is_raw());
        assert!(!s.pick(8));
        assert!(s.is_raw());
        assert!(!s.apply(Quick::Pick(0)));
        assert!(s.apply(Quick::Next));
        assert!(s.select("clean"));
        assert!(!s.select("nope"));
    }

    #[test]
    fn tenth_template_has_no_digit_and_raw_id_is_skipped() {
        let t: Vec<(String, String, Option<String>)> = (1..=11).map(|i| (format!("t{i}"), format!("T{i}"), None)).chain([("raw".to_string(), "Mine".to_string(), None)]).collect();
        let s = Styles::new(t, None, None, Lang::En);
        assert_eq!(s.list().len(), 12);
        assert_eq!(s.list()[8].digit, Some(9));
        assert_eq!(s.list()[9].digit, None);
        assert_eq!(s.list()[9].label(), "T10");
        assert_eq!(s.list().last().map(|x| x.name.as_str()), Some("Raw"));
    }

    #[test]
    fn quick_keys() {
        let alt = Mods { alt: true, ..Default::default() };
        assert_eq!(quick_key(alt, Key::Digit(3), false), Some(Quick::Pick(3)));
        assert_eq!(quick_key(alt, Key::Digit(0), true), Some(Quick::Pick(0)));
        assert_eq!(quick_key(alt, Key::Right, false), Some(Quick::Next));
        assert_eq!(quick_key(alt, Key::Left, false), Some(Quick::Prev));
        assert_eq!(quick_key(alt, Key::Tab, true), Some(Quick::Next));
        assert_eq!(quick_key(Mods { shift: true, ..alt }, Key::Tab, true), Some(Quick::Prev));
        // Alt+Tab is the window switcher on Windows and Linux: never taken there.
        assert_eq!(quick_key(alt, Key::Tab, false), None);
        assert_eq!(quick_key(Mods { shift: true, ..alt }, Key::Digit(2), false), None);
        assert_eq!(quick_key(Mods { ctrl: true, ..alt }, Key::Digit(2), false), None);
        assert_eq!(quick_key(Mods { meta: true, ..alt }, Key::Right, true), None);
        assert_eq!(quick_key(Mods::default(), Key::Digit(2), true), None);
        assert_eq!(quick_key(alt, Key::Other, true), None);
    }

    #[test]
    fn stop_lines() {
        let s = six(Some("prompt"));
        assert_eq!(stop_line(&s, "Left ⌥⌥", Some("Right ⌥⌥"), Some("terra fast")), "Left ⌥⌥ → Prompt (terra fast) · Right ⌥⌥ → Raw");
        let r = six(Some("raw"));
        assert_eq!(stop_line(&r, "Left ⌥⌥", Some("Right ⌥⌥"), Some("terra fast")), "Left ⌥⌥ → Raw · Right ⌥⌥ → Raw");
        assert_eq!(stop_line(&s, "Copilot", None, None), "Copilot → Prompt");
        assert_eq!(keys_hint("⌥", true, Lang::En), "⌥1–9 pick · ⌥0 Raw · ⌥Tab / ⌥← → next/previous");
        assert_eq!(keys_hint("Alt+", false, Lang::Zh), "Alt+1–9 选择 · Alt+0 原话 · Alt+← → 切换");
    }
}
