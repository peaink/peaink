//! snippets.toml (SnippetSource.swift / SnippetTable.swift): parse, every entry rule (steps,
//! keys, erase, match and quiet, Apple's native rules for `apple = true`), the [mac] policy, the
//! expandable table and a fire. The emitter, Apple's rules, the planner and the editor channel are
//! `src/snippet_source.rs`. Messages are the Swift's, word for word.
//!
//! The Swift counts a trigger's length in grapheme clusters; this counts them with
//! `snippet_source::grapheme_count` (combining marks, joiners, variation selectors, flags, CRLF).

use serde::Deserialize;

pub const SCHEMA_VERSION: i64 = 1;
pub const MAX_DELAY_S: f64 = 5.0;
pub const MAX_ERASE: usize = 64;

/// A key replayed on sway: wtype's keysym and tmux's name.
#[derive(Clone, Debug, PartialEq)]
pub struct SwayKey {
    pub wtype: &'static str,
    pub tmux: &'static str,
    pub shift: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Paste(String),
    Type(String),
    Delay(f64),
    Key(SwayKey),
}

/// The Swift's SWAY_KEY_BY_KEYCODE, keyed by the Mac keycode.
pub const SWAY_KEYS: &[(u16, &str, &str)] = &[
    (36, "Return", "Enter"), (76, "Return", "Enter"), (48, "Tab", "Tab"), (49, "space", "Space"),
    (51, "BackSpace", "BSpace"), (117, "Delete", "DC"), (53, "Escape", "Escape"),
    (123, "Left", "Left"), (124, "Right", "Right"), (125, "Down", "Down"), (126, "Up", "Up"),
    (115, "Home", "Home"), (119, "End", "End"),
    (122, "F1", "F1"), (120, "F2", "F2"), (99, "F3", "F3"), (118, "F4", "F4"),
    (96, "F5", "F5"), (97, "F6", "F6"), (98, "F7", "F7"), (100, "F8", "F8"),
    (101, "F9", "F9"), (109, "F10", "F10"), (103, "F11", "F11"), (111, "F12", "F12"),
];

fn tmux_shifted(base: &str) -> Option<&'static str> {
    Some(match base {
        "Tab" => "BTab",
        "Left" => "S-Left",
        "Right" => "S-Right",
        "Up" => "S-Up",
        "Down" => "S-Down",
        "Home" => "S-Home",
        "End" => "S-End",
        "Enter" => "S-Enter",
        _ => return None,
    })
}

pub fn parse_key(raw: &str) -> Option<SwayKey> {
    let (name, shift) = match raw.strip_prefix("Shift+") {
        Some(n) => (n, true),
        None => (raw, false),
    };
    let &(_, wtype, tmux) = SWAY_KEYS.iter().find(|k| k.1 == name)?;
    let tmux = if shift { tmux_shifted(tmux)? } else { tmux };
    Some(SwayKey { wtype, tmux, shift })
}

#[derive(Deserialize)]
struct RawFile {
    schema: i64,
    snippet: Option<Vec<RawSnippet>>,
    mac: Option<RawMac>,
}

#[derive(Deserialize)]
struct RawMac {
    apps: Option<Vec<String>>,
    skip_origins: Option<Vec<String>>,
    elsewhere: Option<String>,
}

/// The Mac expander's [mac] policy (SnippetSource.swift MacPolicy).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MacPolicy {
    pub apps: Vec<String>,
    pub skip_origins: Vec<String>,
    /// "non-apple": outside `apps`, deliver what Apple's Text Replacement does not carry.
    pub elsewhere_non_apple: bool,
    /// `elsewhere` as written (the editor round-trips it).
    pub elsewhere_raw: Option<String>,
}

impl MacPolicy {
    /// `origin_class` is the origin with uuids dropped ("apple", "btt", "apple+btt", "toml").
    pub fn decide(&self, bundle: &str, origin_class: &str, apple: bool) -> Result<(), String> {
        if !self.apps.iter().any(|a| a == bundle) {
            if !self.elsewhere_non_apple {
                return Err("app not in [mac].apps".into());
            }
            if apple {
                return Err("apple = true: Apple's Text Replacement expands it in this app".into());
            }
        }
        let mut parts: Vec<&str> = origin_class.split('+').filter(|p| self.skip_origins.iter().any(|s| s == p)).collect();
        parts.sort();
        match parts.first() {
            Some(skipped) => Err(format!("origin {skipped} is in [mac].skip_origins")),
            None => Ok(()),
        }
    }
}

#[derive(Deserialize, Clone, Default)]
pub struct RawSnippet {
    pub trigger: String,
    pub text: Option<String>,
    pub step: Option<Vec<RawStep>>,
    pub apple: Option<bool>,
    pub expand: Option<bool>,
    pub r#match: Option<String>,
    pub quiet: Option<f64>,
    pub erase: Option<i64>,
    pub origin: Option<String>,
}

#[derive(Deserialize, Clone, Default)]
pub struct RawStep {
    pub paste: Option<String>,
    pub r#type: Option<String>,
    pub delay: Option<f64>,
    pub key: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub trigger: String,
    pub steps: Vec<Step>,
    pub expand: bool,
    pub erase: usize,
    /// `match = "word"` (completed by a boundary character) rather than immediate.
    pub word: bool,
    pub quiet: f64,
    pub apple: bool,
    pub origin: Option<String>,
    /// `erase` as written (None = the trigger's length).
    pub erase_opt: Option<i64>,
}

impl Entry {
    pub fn id(&self) -> String {
        snippet_id(&self.trigger)
    }

    /// The text of a one-paste entry (what Apple can carry); None for steps.
    pub fn plain_text(&self) -> Option<&str> {
        match self.steps.as_slice() {
            [Step::Paste(t)] => Some(t),
            _ => None,
        }
    }

    /// Every step as plain text (space, Return and Tab keys become their characters; delays
    /// dropped); None when a step is another key or shifted (SnippetEntry.flattenedText).
    pub fn flattened_text(&self) -> Option<String> {
        let mut out = String::new();
        for st in &self.steps {
            match st {
                Step::Paste(t) | Step::Type(t) => out.push_str(t),
                Step::Delay(_) => {}
                Step::Key(k) if !k.shift => match k.wtype {
                    "space" => out.push(' '),
                    "Return" => out.push('\n'),
                    "Tab" => out.push('\t'),
                    _ => return None,
                },
                Step::Key(_) => return None,
            }
        }
        Some(out)
    }

    /// The same entry, field by field (SnippetSource.swift entryBytes).
    pub fn same_as(&self, o: &Entry) -> bool {
        self.trigger == o.trigger && self.apple == o.apple && self.expand == o.expand && self.word == o.word && self.quiet == o.quiet && self.erase_opt == o.erase_opt && self.origin == o.origin && self.steps == o.steps
    }
}

impl SwayKey {
    /// As written in snippets.toml (`Shift+Tab`).
    pub fn display(&self) -> String {
        if self.shift {
            format!("Shift+{}", self.wtype)
        } else {
            self.wtype.to_string()
        }
    }
}

/// What one match delivers: erase `erase` characters, then replay `steps`.
#[derive(Clone, Debug)]
pub struct Fire {
    pub id: String,
    pub erase: usize,
    pub steps: Vec<Step>,
}

pub fn snippet_id(trigger: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(trigger.as_bytes()).iter().take(4).map(|b| format!("{b:02x}")).collect()
}

/// One entry's rules; Apple's native rules can fail more than one at once (each its own message).
pub fn validate(s: RawSnippet) -> Result<Entry, Vec<String>> {
    validate_one(s).map_err(|e| e.split('\u{1}').map(String::from).collect())
}

fn validate_one(s: RawSnippet) -> Result<Entry, String> {
    use crate::hotkeys::swift_double as sd;
    let s_text_missing = s.text.is_none();
    let apple_text = s.text.clone();
    if s.trigger.is_empty() {
        return Err("empty trigger".into());
    }
    if s.trigger.contains(['\n', '\r', '\t', '\u{0B}', '\u{0C}', '\u{85}', '\u{2028}', '\u{2029}']) {
        return Err("trigger contains a newline or tab".into());
    }
    let steps = match (s.text, s.step) {
        (Some(t), None) if t.is_empty() => return Err("empty text".into()),
        (Some(t), None) => vec![Step::Paste(t)],
        (None, Some(list)) => {
            let mut steps = Vec::new();
            for (j, st) in list.into_iter().enumerate() {
                let n = [st.paste.is_some(), st.r#type.is_some(), st.delay.is_some(), st.key.is_some()].iter().filter(|b| **b).count();
                if n != 1 {
                    return Err(format!("step #{} must have exactly one of paste/type/delay/key", j + 1));
                }
                if let Some(t) = st.paste {
                    steps.push(Step::Paste(t));
                }
                if let Some(t) = st.r#type {
                    steps.push(Step::Type(t));
                }
                if let Some(d) = st.delay {
                    if !(d > 0.0 && d <= MAX_DELAY_S) {
                        return Err(format!("step #{} delay {} outside (0, {}]", j + 1, sd(d), sd(MAX_DELAY_S)));
                    }
                    steps.push(Step::Delay(d));
                }
                if let Some(k) = st.key {
                    steps.push(Step::Key(parse_key(&k).ok_or(format!("step #{} unknown key \"{k}\"", j + 1))?));
                }
            }
            if !steps.iter().any(|s| matches!(s, Step::Paste(_) | Step::Type(_))) {
                return Err("steps carry no text".into());
            }
            steps
        }
        (Some(_), Some(_)) => return Err("has both text and steps".into()),
        (None, None) => return Err("has neither text nor steps".into()),
    };
    let apple = s.apple.unwrap_or(false);
    let m = s.r#match.unwrap_or_else(|| if apple { "word" } else { "immediate" }.into());
    if m != "word" && m != "immediate" {
        return Err(format!("match = \"{m}\" (word|immediate)"));
    }
    let quiet = s.quiet.unwrap_or(0.0);
    if !(0.0..=MAX_DELAY_S).contains(&quiet) {
        return Err(format!("quiet {} outside [0, {}]", sd(quiet), sd(MAX_DELAY_S)));
    }
    if quiet > 0.0 && m == "word" {
        return Err("quiet applies to immediate triggers only".into());
    }
    let erase = match s.erase {
        Some(e) if !(0..=MAX_ERASE as i64).contains(&e) => return Err(format!("erase {e} outside [0, {MAX_ERASE}]")),
        Some(e) => e as usize,
        None => crate::snippet_source::grapheme_count(&s.trigger),
    };
    if apple {
        if s_text_missing {
            return Err("apple = true needs plain `text`, not steps".into());
        }
        let native = crate::snippet_source::apple_violations(&s.trigger, apple_text.as_deref().unwrap_or(""));
        if !native.is_empty() {
            return Err(native.join("\u{1}"));
        }
    }
    Ok(Entry { trigger: s.trigger, steps, expand: s.expand.unwrap_or(true), erase: erase.min(MAX_ERASE), word: m == "word", quiet, apple, origin: s.origin, erase_opt: s.erase })
}

pub fn parse(toml_text: &str) -> Result<Vec<Entry>, Vec<String>> {
    parse_document(toml_text).map(|(e, _)| e)
}

/// The entries and the [mac] policy.
pub fn parse_document(toml_text: &str) -> Result<(Vec<Entry>, MacPolicy), Vec<String>> {
    parse_full(toml_text)
}

/// The entries, the [mac] policy as written.
pub fn parse_full(toml_text: &str) -> Result<(Vec<Entry>, MacPolicy), Vec<String>> {
    let raw: RawFile = toml::from_str(toml_text).map_err(|e| vec![format!("TOML: {}", e.to_string().trim_end())])?;
    if raw.schema != SCHEMA_VERSION {
        return Err(vec![format!("schema = {}, this binary reads {SCHEMA_VERSION}", raw.schema)]);
    }
    let mut out: Vec<Entry> = Vec::new();
    let mut errors = Vec::new();
    let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for (i, s) in raw.snippet.unwrap_or_default().into_iter().enumerate() {
        let at = format!("snippet #{} (id {})", i + 1, snippet_id(&s.trigger));
        if let Some(prev) = seen.get(&s.trigger).filter(|_| !s.trigger.is_empty()) {
            errors.push(format!("{at}: duplicate trigger (also snippet #{prev})"));
            continue;
        }
        seen.insert(s.trigger.clone(), i + 1);
        match validate(s) {
            Ok(e) => out.push(e),
            Err(why) => errors.extend(why.into_iter().map(|w| format!("{at}: {w}"))),
        }
    }
    let mut mac = MacPolicy::default();
    if let Some(m) = raw.mac {
        mac.apps = m.apps.unwrap_or_default();
        mac.skip_origins = m.skip_origins.unwrap_or_default();
        mac.elsewhere_raw = m.elsewhere.clone();
        match m.elsewhere.as_deref() {
            None | Some("none") => {}
            Some("non-apple") => mac.elsewhere_non_apple = true,
            Some(e) => errors.push(format!("[mac] elsewhere = {e:?}: must be one of none, non-apple")),
        }
    }
    if errors.is_empty() {
        Ok((out, mac))
    } else {
        Err(errors)
    }
}

/// The expandable entry for `trigger`, fired; `boundary` makes it a word trigger completed by
/// that character (erase + 1, the character typed again after the text).
pub fn fire(entries: &[Entry], trigger: &str, boundary: Option<char>) -> Option<Fire> {
    let e = entries.iter().find(|e| e.expand && e.trigger == trigger)?;
    let mut f = Fire { id: snippet_id(&e.trigger), erase: e.erase, steps: e.steps.clone() };
    if let Some(b) = boundary {
        f.erase = (f.erase + 1).min(MAX_ERASE);
        f.steps.push(Step::Type(b.to_string()));
    }
    Some(f)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../../../tool/fixtures/snippets-synthetic.toml");

    #[test]
    fn the_synthetic_fixture() {
        let e = parse(FIXTURE).expect("fixture parses");
        assert_eq!(e.len(), 11);
        let c = fire(&e, "tqc", None).unwrap();
        assert_eq!(c.erase, 3);
        assert_eq!(c.steps.len(), 6);
        assert_eq!(c.steps[2], Step::Key(SwayKey { wtype: "Return", tmux: "S-Enter", shift: true }));
        assert_eq!(fire(&e, "tqd", None).unwrap().erase, 0);
        assert_eq!(fire(&e, "#t", Some(' ')).unwrap().erase, 4);
        assert!(fire(&e, "nope", None).is_none());
        assert_eq!(snippet_id("tqa").len(), 8);
    }

    #[test]
    fn rules() {
        assert!(parse("schema = 2\n").is_err());
        assert!(parse("schema = 1\n[[snippet]]\ntrigger = 'a'\n").is_err());
        assert!(parse("schema = 1\n[[snippet]]\ntrigger = 'a'\ntext = 'x'\n[[snippet]]\ntrigger = 'a'\ntext = 'y'\n").is_err());
        assert!(parse("schema = 1\n[[snippet]]\ntrigger = 'a'\n[[snippet.step]]\nkey = 'Shift+F1'\n[[snippet.step]]\npaste = 'x'\n").is_err());
        assert!(parse("schema = 1\n[[snippet]]\ntrigger = 'a'\nquiet = 0.3\nmatch = 'word'\ntext = 'x'\n").is_err());
    }
}
