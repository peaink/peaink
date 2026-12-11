//! The snippet expander's character matcher (SnippetRecognizer.swift's SnippetMatcher, the rules in
//! its header): a fixed ring of the last 48 characters, time injected, pinned by the bridge's
//! own vectors (`tool/fixtures/matcher/*`, `--probe-recognize`).
//!
//!   immediate  fires when the typed text ends with the trigger; `quiet` > 0 arms instead and
//!              another key cancels; the longest match wins.
//!   word       fires on a boundary (space . , ; : ! ?) when the trigger is a whole word: the
//!              start of the ring at a known word start, or a separator before it; a trigger that
//!              begins with a symbol marks its own start. At an UNKNOWN start a letter trigger
//!              is reported as fire-if-word-start (the Mac reads the field to decide).
//!   BackSpace  removes the last character (past the ring: the start becomes unknown).
//!   resets     Return, Tab, a click, a switch: word start; arrows, Escape, chords, autorepeat,
//!              an untranslatable key: unknown.
//! The ring is zeroed on every reset; nothing here logs a character.

use crate::snippets::{Entry, MacPolicy, Step};

pub const CAPACITY: usize = 48;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Input {
    Char(char),
    Backspace,
    /// `boundary`: what follows starts a word (true) or the position is unknown (false).
    Reset(bool),
}

pub const KC_BACKSPACE: u16 = 51;
const RESET_BOUNDARY: [u16; 3] = [36, 76, 48];
const RESET_UNKNOWN: [u16; 22] = [53, 117, 123, 124, 125, 126, 115, 119, 116, 121, 122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111];

/// Modifier masks as CGEventFlags carries them.
pub const SHIFT: u64 = 0x0002_0000;
pub const CAPS: u64 = 0x0001_0000;
pub const CONTROL: u64 = 0x0004_0000;
pub const OPTION: u64 = 0x0008_0000;
pub const COMMAND: u64 = 0x0010_0000;

/// One keyDown -> what it means to the matcher (matchInput): the chord and autorepeat rules,
/// once, for the tap and the probe.
pub fn match_input(keycode: u16, flags: u64, autorepeat: bool, translate: impl Fn(u16, bool, bool) -> Option<char>) -> Input {
    if autorepeat || flags & (COMMAND | CONTROL | OPTION) != 0 {
        return Input::Reset(false);
    }
    if keycode == KC_BACKSPACE {
        return Input::Backspace;
    }
    if RESET_BOUNDARY.contains(&keycode) {
        return Input::Reset(true);
    }
    if RESET_UNKNOWN.contains(&keycode) {
        return Input::Reset(false);
    }
    match translate(keycode, flags & SHIFT != 0, flags & CAPS != 0) {
        Some(c) => Input::Char(c),
        None => Input::Reset(false),
    }
}

pub fn is_word_fire_boundary(c: char) -> bool {
    matches!(c, ' ' | '.' | ',' | ';' | ':' | '!' | '?')
}

/// What may precede a word trigger: anything but a letter or digit.
pub fn is_word_separator(c: char) -> bool {
    !c.is_alphanumeric()
}

/// One expandable snippet as the matcher holds it.
#[derive(Clone, Debug)]
pub struct Snippet {
    pub id: String,
    pub trigger: Vec<char>,
    pub word: bool,
    pub quiet: f64,
    pub erase: usize,
    pub steps: Vec<Step>,
    pub origin_class: String,
    pub apple: bool,
}

/// What one fire delivers.
#[derive(Clone, Debug)]
pub struct Fire {
    pub id: String,
    pub erase: usize,
    pub steps: Vec<Step>,
}

impl Snippet {
    pub fn fire(&self, boundary: Option<char>) -> Fire {
        let mut f = Fire { id: self.id.clone(), erase: self.erase, steps: self.steps.clone() };
        if let Some(b) = boundary {
            f.erase = (f.erase + 1).min(crate::snippets::MAX_ERASE);
            f.steps.push(Step::Type(b.to_string()));
        }
        f
    }
}

impl Fire {
    /// Whether the delivered text ends at a word start (a separator, Return, Tab, space).
    pub fn ends_at_word_start(&self) -> bool {
        for st in self.steps.iter().rev() {
            match st {
                Step::Delay(_) => continue,
                Step::Paste(t) | Step::Type(t) => match t.chars().last() {
                    None => continue,
                    Some(c) => return is_word_separator(c),
                },
                Step::Key(k) => return !k.shift && matches!(k.wtype, "Return" | "Tab" | "space"),
            }
        }
        false
    }
}

/// The match table: every expandable snippet, indexed by its trigger's last character.
#[derive(Clone, Debug, Default)]
pub struct Table {
    pub snippets: Vec<Snippet>,
    pub immediate_by_last: std::collections::HashMap<char, Vec<usize>>,
    pub word_by_last: std::collections::HashMap<char, Vec<usize>>,
    pub digest: String,
    pub mac: MacPolicy,
}

impl Table {
    pub fn new(entries: &[Entry], mac: MacPolicy, digest: String) -> Table {
        let mut t = Table { digest, mac, ..Default::default() };
        for e in entries.iter().filter(|e| e.expand) {
            let chars: Vec<char> = e.trigger.chars().collect();
            let Some(&last) = chars.last() else { continue };
            let origin: String = e.origin.as_deref().unwrap_or("").split('+').map(|p| p.split(':').next().unwrap_or("")).collect::<Vec<_>>().join("+");
            t.snippets.push(Snippet {
                id: crate::snippets::snippet_id(&e.trigger),
                trigger: chars,
                word: e.word,
                quiet: e.quiet,
                erase: e.erase.min(crate::snippets::MAX_ERASE),
                steps: e.steps.clone(),
                origin_class: if origin.is_empty() { "toml".into() } else { origin },
                apple: e.apple,
            });
            let i = t.snippets.len() - 1;
            if e.word { t.word_by_last.entry(last).or_default().push(i) } else { t.immediate_by_last.entry(last).or_default().push(i) }
        }
        t
    }

    pub fn is_empty(&self) -> bool {
        self.snippets.is_empty()
    }

    pub fn find(&self, trigger: &str) -> Option<&Snippet> {
        self.snippets.iter().find(|s| s.trigger.iter().collect::<String>() == trigger)
    }

    pub fn summary(&self) -> String {
        let word = self.snippets.iter().filter(|s| s.word).count();
        let mut skip = self.mac.skip_origins.clone();
        skip.sort();
        format!("summary snippets={} word={word} immediate={} mac_apps={} mac_skip={} source=sha256:{}", self.snippets.len(), self.snippets.len() - word, self.mac.apps.len(), skip.join(","), self.digest.chars().take(12).collect::<String>())
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    None,
    Fire { index: usize, start: f64, boundary: Option<char> },
    Arm { index: usize, deadline: f64, start: f64 },
    FireIfWordStart { index: usize, start: f64, boundary: char },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Result {
    pub cancelled: Option<usize>,
    pub event: Event,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Start {
    Word,
    Unknown,
    MidWord,
}

pub struct Matcher {
    chars: [char; CAPACITY],
    times: [f64; CAPACITY],
    count: usize,
    start: Start,
    pub pending: Option<(usize, f64, f64)>,
}

impl Default for Matcher {
    fn default() -> Self {
        Matcher { chars: [' '; CAPACITY], times: [0.0; CAPACITY], count: 0, start: Start::Word, pending: None }
    }
}

impl Matcher {
    /// Clears and zeroes: characters typed never linger after a reset.
    pub fn reset(&mut self, boundary: bool) {
        self.reset_to(if boundary { Start::Word } else { Start::Unknown });
    }

    pub fn reset_to(&mut self, s: Start) {
        for i in 0..self.count {
            self.chars[i] = ' ';
            self.times[i] = 0.0;
        }
        self.count = 0;
        self.start = s;
        self.pending = None;
    }

    fn suffix_matches(&self, t: &[char]) -> bool {
        let n = t.len();
        n <= self.count && self.chars[self.count - n..self.count] == *t
    }

    pub fn observe(&mut self, input: Input, t: f64, table: &Table) -> Result {
        let mut r = Result { cancelled: self.pending.take().map(|p| p.0), event: Event::None };
        match input {
            Input::Reset(b) => {
                self.reset(b);
                r
            }
            Input::Backspace => {
                if self.count > 0 {
                    self.count -= 1;
                    self.chars[self.count] = ' ';
                    self.times[self.count] = 0.0;
                } else {
                    self.start = Start::Unknown;
                }
                r
            }
            Input::Char(c) => {
                if is_word_fire_boundary(c) && self.count > 0 {
                    if let Some(cands) = table.word_by_last.get(&self.chars[self.count - 1]) {
                        let (mut best, mut best_len, mut unsure, mut unsure_len) = (None, 0, None, 0);
                        for &idx in cands {
                            let trig = &table.snippets[idx].trigger;
                            let n = trig.len();
                            if n <= best_len || !self.suffix_matches(trig) {
                                continue;
                            }
                            if !is_word_separator(trig[0]) && n == self.count && self.start == Start::Unknown && n > unsure_len {
                                unsure = Some(idx);
                                unsure_len = n;
                            }
                            let whole = is_word_separator(trig[0]) || if n == self.count { self.start == Start::Word } else { is_word_separator(self.chars[self.count - n - 1]) };
                            if whole {
                                best = Some(idx);
                                best_len = n;
                            }
                        }
                        if let Some(index) = best {
                            let start = self.times[self.count - best_len];
                            self.reset(true);
                            r.event = Event::Fire { index, start, boundary: Some(c) };
                            return r;
                        }
                        if let Some(index) = unsure {
                            let start = self.times[self.count - unsure_len];
                            self.reset(true);
                            r.event = Event::FireIfWordStart { index, start, boundary: c };
                            return r;
                        }
                    }
                }
                if self.count == CAPACITY {
                    let dropped = self.chars[0];
                    self.chars.copy_within(1..CAPACITY, 0);
                    self.times.copy_within(1..CAPACITY, 0);
                    self.count -= 1;
                    self.start = if is_word_separator(dropped) { Start::Word } else { Start::MidWord };
                }
                self.chars[self.count] = c;
                self.times[self.count] = t;
                self.count += 1;
                let Some(cands) = table.immediate_by_last.get(&c) else { return r };
                let (mut best, mut best_len) = (None, 0);
                for &idx in cands {
                    let trig = &table.snippets[idx].trigger;
                    if trig.len() > best_len && self.suffix_matches(trig) {
                        best = Some(idx);
                        best_len = trig.len();
                    }
                }
                let Some(index) = best else { return r };
                let start = self.times[self.count - best_len];
                let quiet = table.snippets[index].quiet;
                if quiet <= 0.0 {
                    self.reset(false);
                    r.event = Event::Fire { index, start, boundary: None };
                } else {
                    self.pending = Some((index, t + quiet, start));
                    r.event = Event::Arm { index, deadline: t + quiet, start };
                }
                r
            }
        }
    }

    /// The quiet period elapsed with no key: the snippet and its start (5 ms of slack).
    pub fn tick(&mut self, now: f64) -> Option<(usize, f64)> {
        let (index, deadline, start) = self.pending?;
        if now < deadline - 0.005 {
            return None;
        }
        self.reset(false);
        Some((index, start))
    }
}

/// Mac delivery's actions (macActions): adjacent text merged into one paste, a `type` step's lines
/// split by a real Return, keys by their Mac keycode.
#[derive(Clone, Debug, PartialEq)]
pub enum MacAction {
    Paste(String),
    Key(u16, bool),
    Delay(f64),
}

pub fn mac_actions(steps: &[Step]) -> Option<Vec<MacAction>> {
    let mut out: Vec<MacAction> = Vec::new();
    fn add(out: &mut Vec<MacAction>, t: &str) {
        if t.is_empty() {
            return;
        }
        if let Some(MacAction::Paste(prev)) = out.last_mut() {
            prev.push_str(t);
        } else {
            out.push(MacAction::Paste(t.into()));
        }
    }
    for s in steps {
        match s {
            Step::Paste(t) => add(&mut out, t),
            Step::Type(t) => {
                let lines: Vec<&str> = t.split('\n').collect();
                for (i, l) in lines.iter().enumerate() {
                    add(&mut out, l);
                    if i + 1 < lines.len() {
                        out.push(MacAction::Key(36, false));
                    }
                }
            }
            Step::Delay(d) => out.push(MacAction::Delay(*d)),
            Step::Key(k) => {
                let kc = crate::snippets::SWAY_KEYS.iter().filter(|x| x.1 == k.wtype).map(|x| x.0).min()?;
                out.push(MacAction::Key(kc, k.shift));
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_trigger_that_starts_with_a_symbol_marks_its_own_start() {
        // trigger_prefix = "$" (dictation-core trigger_prefix): every trigger starts with a symbol.
        let (e, mac) = crate::snippets::parse_document("schema = 1\n[[snippet]]\ntrigger = '$sell'\nmatch = 'word'\ntext = 'x'\n[[snippet]]\ntrigger = 'sell'\nmatch = 'word'\ntext = 'y'\n").unwrap();
        let t = Table::new(&e, mac, String::new());
        let typed = |start: Start, text: &str| {
            let mut m = Matcher::default();
            m.reset_to(start);
            let mut last = Event::None;
            for c in text.chars() {
                last = m.observe(Input::Char(c), 0.0, &t).event;
            }
            last
        };
        let fired = |ev: Event| match ev {
            Event::Fire { index, boundary, .. } => Some((t.snippets[index].trigger.iter().collect::<String>(), boundary)),
            _ => None,
        };
        assert_eq!(fired(typed(Start::Word, "$sell ")), Some(("$sell".into(), Some(' '))), "at a word start");
        assert_eq!(fired(typed(Start::Unknown, "$sell.")), Some(("$sell".into(), Some('.'))), "at an unknown start: fires, never fire-if-word-start");
        assert_eq!(fired(typed(Start::MidWord, "$sell ")), Some(("$sell".into(), Some(' '))), "mid-word");
        assert_eq!(fired(typed(Start::Word, "the price $sell,")), Some(("$sell".into(), Some(','))), "after a space");
        assert_eq!(fired(typed(Start::Word, "x$sell ")), Some(("$sell".into(), Some(' '))), "right after a letter: the $ is its own start");
        assert_eq!(fired(typed(Start::Word, "resell ")), None, "a letter trigger inside a word does not fire");
        assert_eq!(typed(Start::Word, "$sel "), Event::None, "a shorter text does not fire");
    }

    #[test]
    fn quiet_then_fire() {
        let (e, mac) = crate::snippets::parse_document("schema = 1\n[[snippet]]\ntrigger = 'git'\nquiet = 0.6\ntext = 'x'\n").unwrap();
        let t = Table::new(&e, mac, String::new());
        let mut m = Matcher::default();
        let mut last = Event::None;
        for c in "git".chars() {
            last = m.observe(Input::Char(c), 0.0, &t).event;
        }
        assert!(matches!(last, Event::Arm { .. }));
        assert_eq!(m.tick(0.7), Some((0, 0.0)));
    }
}
