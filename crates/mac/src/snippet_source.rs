//! The platform-free half of `dictation snippets` (SnippetSource.swift's emitter and warnings,
//! AppleTextReplacements.swift's native rules and three-way planner, SnippetEditorIO.swift's
//! channel): what System Settings refuses in an `apple = true` entry, the canonical TOML of an
//! entry and of the whole file, the plan between snippets.toml, Apple's rows and the recorded
//! base, and the Snippets editor's JSON (export shape, check, render, the BetterTouchTool
//! release on a rename). Messages are the Swift's, word for word. The I/O (Apple's database, its
//! writers, the base file, the CLI) is `src/mac/snippets_cli.rs`.

use crate::snippets::{self, parse_key, snippet_id, Entry, RawSnippet, RawStep, Step};
use serde::{Deserialize, Serialize, Serializer};
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub const PHRASE_MAX_UTF16: usize = 2000;
pub const SHORTCUT_MIN_CHARACTERS: usize = 2;

// ── Unicode properties (range tables checked against the regex crate's: unicode_props.rs) ──

use crate::unicode_props::{is_emoji, is_grapheme_extend, is_ideographic, is_spacing_mark};

/// Swift's `String.count` (extended grapheme clusters) for the text snippets hold: a mark,
/// joiner, variation selector or emoji modifier joins the character before it, a character after
/// a joiner joins it too, CR LF is one, and so is a pair of regional indicators (a flag).
pub fn grapheme_count(s: &str) -> usize {
    let (mut n, mut prev) = (0usize, None::<char>);
    let mut ri_run = 0usize;
    for c in s.chars() {
        let ri = ('\u{1F1E6}'..='\u{1F1FF}').contains(&c);
        let joins = is_grapheme_extend(c) || is_spacing_mark(c) || c == '\u{200D}' || ('\u{1F3FB}'..='\u{1F3FF}').contains(&c) || prev == Some('\u{200D}') || (c == '\n' && prev == Some('\r')) || (ri && ri_run % 2 == 1);
        ri_run = if ri { ri_run + 1 } else { 0 };
        if !joins || prev.is_none() {
            n += 1;
        }
        prev = Some(c);
    }
    n
}

/// Swift's `debugDescription` of a String: quoted, with \0 \t \n \r \" \' \\ and other
/// non-printing characters escaped.
pub fn swift_debug(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '\0' => out.push_str("\\0"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '"' => out.push_str("\\\""),
            '\'' => out.push_str("\\'"),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 || (0x7F..=0x9F).contains(&(c as u32)) || c == '\u{2028}' || c == '\u{2029}' => out.push_str(&format!("\\u{{{:X}}}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

// ── Apple's own entry rules (AppleTextReplacementRules) ─────────────────────

fn is_cjk_punctuation(c: char) -> bool {
    matches!(c as u32, 0x3000..=0x303F | 0xFE10..=0xFE1F | 0xFE30..=0xFE4F | 0xFE50..=0xFE6F | 0xFF00..=0xFFEF | 0x30FB)
}

fn is_emoji_scalar(c: char) -> bool {
    c == '\u{200D}' || c == '\u{FE0F}' || (!c.is_ascii() && is_emoji(c))
}

/// Every rule the entry breaks, in Apple's order; empty = the native pane would accept it.
pub fn apple_violations(shortcut: &str, phrase: &str) -> Vec<String> {
    let pre = "apple = true:";
    let mut out = Vec::new();
    if phrase.chars().all(char::is_whitespace) {
        out.push(format!("{pre} Apple needs a phrase with at least one visible character"));
    }
    if phrase.contains('\0') {
        out.push(format!("{pre} the text holds a NUL character"));
    }
    let len = phrase.encode_utf16().count();
    if len > PHRASE_MAX_UTF16 {
        out.push(format!("{pre} Apple's Text Replacement holds at most {PHRASE_MAX_UTF16} characters, this text has {len}: shorten it, or set apple = false (terminals and sway still expand it)"));
    }
    if shortcut == phrase {
        out.push(format!("{pre} Apple refuses a shortcut that equals its phrase"));
    }
    if shortcut.chars().any(char::is_whitespace) {
        out.push(format!("{pre} Apple shortcuts cannot contain spaces"));
    }
    if grapheme_count(shortcut) < SHORTCUT_MIN_CHARACTERS {
        out.push(format!("{pre} Apple shortcuts need at least {SHORTCUT_MIN_CHARACTERS} characters"));
    }
    if shortcut.chars().any(is_ideographic) {
        out.push(format!("{pre} Apple shortcuts cannot contain Chinese characters"));
    }
    if shortcut.chars().any(is_cjk_punctuation) {
        out.push(format!("{pre} Apple shortcuts cannot contain Chinese or Japanese punctuation"));
    }
    if shortcut.chars().any(is_emoji_scalar) {
        out.push(format!("{pre} Apple shortcuts cannot contain emoji"));
    }
    out
}

/// SnippetSource.warnings: a text that looks like a shortcut.
pub fn warnings(e: &Entry) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(t) = e.plain_text() {
        let (tc, gc) = (grapheme_count(t), grapheme_count(&e.trigger));
        if tc < gc && tc <= 8 && t.chars().all(|c| c.is_ascii() && !c.is_whitespace()) {
            out.push(format!("text ({tc} chars) is shorter than its trigger ({gc}) and looks like a shortcut: trigger and text swapped?"));
        }
    }
    out
}

/// A trigger no single key types (a combining or non-BMP character) can never fire.
pub fn never_fires(trigger: &str) -> bool {
    trigger.chars().any(|c| c.len_utf16() > 1 || is_grapheme_extend(c))
}

// ── The emitter (SnippetEmitter) ────────────────────────────────────────────

use crate::polish::{number as toml_number, toml_string};

pub fn block(e: &Entry) -> String {
    let mut l = vec!["[[snippet]]".to_string(), format!("trigger = {}", toml_string(&e.trigger))];
    if e.apple {
        l.push("apple = true".into());
    }
    if !e.expand {
        l.push("expand = false".into());
    }
    if e.word != e.apple {
        l.push(format!("match = \"{}\"", if e.word { "word" } else { "immediate" }));
    }
    if e.quiet > 0.0 {
        l.push(format!("quiet = {}", toml_number(e.quiet)));
    }
    if let Some(er) = e.erase_opt {
        l.push(format!("erase = {er}"));
    }
    if let Some(o) = &e.origin {
        l.push(format!("origin = {}", toml_string(o)));
    }
    if let Some(t) = e.plain_text() {
        l.push(format!("text = {}", toml_string(t)));
    } else {
        for st in &e.steps {
            l.push("[[snippet.step]]".into());
            l.push(match st {
                Step::Paste(t) => format!("paste = {}", toml_string(t)),
                Step::Type(t) => format!("type = {}", toml_string(t)),
                Step::Delay(d) => format!("delay = {}", toml_number(*d)),
                Step::Key(k) => format!("key = \"{}\"", k.display()),
            });
        }
    }
    l.join("\n")
}

/// `existing` (or a new file) with `entries` appended, proven to parse back to exactly the old
/// entries and the new ones.
pub fn appending(entries: &[Entry], existing: Option<&str>) -> Result<String, Vec<String>> {
    let mut doc = existing.map(String::from).unwrap_or_else(|| format!("schema = {}\n", snippets::SCHEMA_VERSION));
    if !doc.ends_with('\n') {
        doc.push('\n');
    }
    let before = snippets::parse(&doc)?;
    for e in entries {
        doc.push('\n');
        doc.push_str(&block(e));
        doc.push('\n');
    }
    match snippets::parse(&doc) {
        Ok(after) => {
            let want: Vec<&Entry> = before.iter().chain(entries).collect();
            if after.len() != want.len() || !after.iter().zip(&want).all(|(a, b)| a.same_as(b)) {
                let bad = after.iter().skip(before.len()).zip(entries).find(|(a, b)| !a.same_as(b)).map(|(_, b)| b.id()).unwrap_or_else(|| "count".into());
                return Err(vec![format!("emitter round-trip mismatch (first: {bad}) -- refusing to write")]);
            }
            Ok(doc)
        }
        Err(e) => Err(std::iter::once("emitter produced unparseable TOML -- refusing to write".to_string()).chain(e).collect()),
    }
}

// ── The three-way plan (ApplePlanner) ───────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppleRow {
    pub shortcut: String,
    pub phrase: String,
    #[serde(rename = "needsSaveToCloud")]
    pub needs_save_to_cloud: bool,
    #[serde(rename = "hasCloudRecord")]
    pub has_cloud_record: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    InSync,
    PushAdd,
    PushModify,
    PushRemove,
    AppleOnly,
    AppleEdited,
    AppleDeleted,
    Conflict,
    AppleDuplicate,
    ForgetBase,
}

impl Kind {
    pub fn raw(self) -> &'static str {
        match self {
            Kind::InSync => "inSync",
            Kind::PushAdd => "pushAdd",
            Kind::PushModify => "pushModify",
            Kind::PushRemove => "pushRemove",
            Kind::AppleOnly => "appleOnly",
            Kind::AppleEdited => "appleEdited",
            Kind::AppleDeleted => "appleDeleted",
            Kind::Conflict => "conflict",
            Kind::AppleDuplicate => "appleDuplicate",
            Kind::ForgetBase => "forgetBase",
        }
    }
    pub fn is_push(self) -> bool {
        matches!(self, Kind::PushAdd | Kind::PushModify | Kind::PushRemove)
    }
    pub fn is_drift(self) -> bool {
        matches!(self, Kind::AppleOnly | Kind::AppleEdited | Kind::AppleDeleted | Kind::Conflict | Kind::AppleDuplicate)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlanItem {
    pub kind: Kind,
    pub shortcut: String,
    pub toml_text: Option<String>,
    pub apple_text: Option<String>,
}

impl PlanItem {
    pub fn id(&self) -> String {
        snippet_id(&self.shortcut)
    }
}

pub fn text_digest(t: &str) -> String {
    crate::polish::sha256_hex(t.as_bytes())
}

/// Pure. Only `apple = true` entries take part; one switched to `apple = false` after being
/// applied is pushed out of Apple by the base rule.
pub fn plan(toml: &[Entry], apple: &[AppleRow], base: &BTreeMap<String, String>) -> Vec<PlanItem> {
    let mut toml_apple: HashMap<&str, &str> = HashMap::new();
    for e in toml.iter().filter(|e| e.apple) {
        if let Some(t) = e.plain_text() {
            toml_apple.insert(&e.trigger, t);
        }
    }
    let mut apple_by: HashMap<&str, Vec<&AppleRow>> = HashMap::new();
    for r in apple {
        apple_by.entry(&r.shortcut).or_default().push(r);
    }
    let keys: BTreeSet<&str> = toml_apple.keys().copied().chain(apple_by.keys().copied()).chain(base.keys().map(String::as_str)).collect();
    let mut items = Vec::new();
    for k in keys {
        let rows = apple_by.get(k).cloned().unwrap_or_default();
        let t = toml_apple.get(k).map(|s| s.to_string());
        if rows.len() > 1 {
            items.push(PlanItem { kind: Kind::AppleDuplicate, shortcut: k.into(), toml_text: t, apple_text: None });
            continue;
        }
        let a = rows.first().map(|r| r.phrase.clone());
        let b = base.get(k);
        let (ht, ha) = (t.as_deref().map(text_digest), a.as_deref().map(text_digest));
        let kind = match (&t, &a) {
            (Some(_), Some(_)) if ht == ha => Kind::InSync,
            (Some(_), Some(_)) if b == ha.as_ref() => Kind::PushModify,
            (Some(_), Some(_)) if b == ht.as_ref() => Kind::AppleEdited,
            (Some(_), Some(_)) => Kind::Conflict,
            (Some(_), None) if b.is_none() => Kind::PushAdd,
            (Some(_), None) if b == ht.as_ref() => Kind::AppleDeleted,
            (Some(_), None) => Kind::Conflict,
            (None, Some(_)) if b.is_none() => Kind::AppleOnly,
            (None, Some(_)) if b == ha.as_ref() => Kind::PushRemove,
            (None, Some(_)) => Kind::Conflict,
            (None, None) => Kind::ForgetBase,
        };
        items.push(PlanItem { kind, shortcut: k.into(), toml_text: t, apple_text: a });
    }
    items
}

/// One plan line: kind (padded to 14), id, shortcut, each side's length and digest prefix.
pub fn describe(i: &PlanItem) -> String {
    let len = |s: &Option<String>| s.as_deref().map(|t| format!("{}c/{}", grapheme_count(t), &text_digest(t)[..6])).unwrap_or_else(|| "-".into());
    format!("{:<14} {} {}  toml={} apple={}", i.kind.raw(), i.id(), i.shortcut, len(&i.toml_text), len(&i.apple_text))
}

/// `plan`'s summary: "kind=count" pairs, sorted as strings.
pub fn summary(plan: &[PlanItem]) -> String {
    let mut by: BTreeMap<&str, usize> = BTreeMap::new();
    for i in plan {
        *by.entry(i.kind.raw()).or_default() += 1;
    }
    let mut parts: Vec<String> = by.into_iter().map(|(k, n)| format!("{k}={n}")).collect();
    parts.sort();
    parts.join(" ")
}

// ── Whole floats as JSON integers (Foundation's JSONEncoder prints 2.0 as 2) ─

pub fn json_f64<S: Serializer>(v: &f64, s: S) -> Result<S::Ok, S::Error> {
    if v.is_finite() && *v == v.trunc() && v.abs() < 1e15 {
        s.serialize_i64(*v as i64)
    } else {
        s.serialize_f64(*v)
    }
}

pub fn json_opt_f64<S: Serializer>(v: &Option<f64>, s: S) -> Result<S::Ok, S::Error> {
    match v {
        Some(x) => json_f64(x, s),
        None => s.serialize_none(),
    }
}

// ── The Snippets editor's channel (SnippetEditorIO) ─────────────────────────

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct EditorStep {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paste: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "type")]
    pub type_: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", serialize_with = "json_opt_f64")]
    pub delay: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EditorEntry {
    pub trigger: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<Vec<EditorStep>>,
    pub apple: bool,
    pub expand: bool,
    #[serde(rename = "match")]
    pub match_: String,
    #[serde(serialize_with = "json_f64")]
    pub quiet: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub erase: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EditorMac {
    pub apps: Vec<String>,
    pub skip_origins: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elsewhere: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditorDrift {
    pub kind: String,
    pub trigger: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apple_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toml_text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditorLimits {
    pub apple_text_max_utf16: usize,
    pub apple_trigger_min: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageStats {
    pub d7: u64,
    pub d30: u64,
    pub all: u64,
    #[serde(default, skip_serializing_if = "Option::is_none", serialize_with = "json_opt_f64")]
    pub last: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditorDocument {
    pub schema: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect_digest: Option<String>,
    /// The file's own `trigger_prefix` (dictation-core `trigger_prefix`): every trigger must start
    /// with it. `export` fills it; a write that leaves it out keeps the file's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_prefix: Option<String>,
    /// The file's own `trigger_prefix_exempt`: a trigger containing any of these needs no prefix.
    /// `export` fills it; a write that leaves it out keeps the file's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_prefix_exempt: Option<Vec<String>>,
    pub mac: EditorMac,
    pub entries: Vec<EditorEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drift: Option<Vec<EditorDrift>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drift_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<EditorLimits>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<BTreeMap<String, UsageStats>>,
    #[serde(default, skip_serializing_if = "Option::is_none", serialize_with = "json_opt_f64")]
    pub usage_since: Option<f64>,
}

impl EditorEntry {
    pub fn from_entry(e: &Entry) -> EditorEntry {
        let (text, steps) = match e.plain_text() {
            Some(t) => (Some(t.to_string()), None),
            None => (
                None,
                Some(
                    e.steps
                        .iter()
                        .map(|st| match st {
                            Step::Paste(t) => EditorStep { paste: Some(t.clone()), ..Default::default() },
                            Step::Type(t) => EditorStep { type_: Some(t.clone()), ..Default::default() },
                            Step::Delay(d) => EditorStep { delay: Some(*d), ..Default::default() },
                            Step::Key(k) => EditorStep { key: Some(k.display()), ..Default::default() },
                        })
                        .collect(),
                ),
            ),
        };
        EditorEntry { trigger: e.trigger.clone(), text, steps, apple: e.apple, expand: e.expand, match_: if e.word { "word" } else { "immediate" }.into(), quiet: e.quiet, erase: e.erase_opt, origin: e.origin.clone() }
    }

    fn origin_or_none(&self) -> Option<String> {
        self.origin.clone().filter(|o| !o.is_empty())
    }

    /// The entry as the file would hold it (SnippetSource.validate runs on this).
    pub fn raw(&self) -> RawSnippet {
        RawSnippet {
            trigger: self.trigger.clone(),
            text: self.text.clone(),
            step: self.steps.as_ref().map(|l| l.iter().map(|s| RawStep { paste: s.paste.clone(), r#type: s.type_.clone(), delay: s.delay, key: s.key.clone() }).collect()),
            apple: Some(self.apple),
            expand: Some(self.expand),
            r#match: Some(self.match_.clone()),
            quiet: Some(self.quiet),
            erase: self.erase,
            origin: self.origin_or_none(),
        }
    }

    /// The entry to render (toSnippetEntry): its steps as given; the file's rules run on the render.
    pub fn to_entry(&self) -> Result<Entry, String> {
        let steps = match (&self.text, &self.steps) {
            (Some(t), None) => vec![Step::Paste(t.clone())],
            (None, Some(list)) => {
                let mut out = Vec::new();
                for (j, st) in list.iter().enumerate() {
                    let n = [st.paste.is_some(), st.type_.is_some(), st.delay.is_some(), st.key.is_some()].iter().filter(|b| **b).count();
                    if n != 1 {
                        return Err(format!("step #{} must have exactly one of paste/type/delay/key", j + 1));
                    }
                    if let Some(t) = &st.paste {
                        out.push(Step::Paste(t.clone()));
                    }
                    if let Some(t) = &st.type_ {
                        out.push(Step::Type(t.clone()));
                    }
                    if let Some(d) = st.delay {
                        out.push(Step::Delay(d));
                    }
                    if let Some(k) = &st.key {
                        out.push(Step::Key(parse_key(k).ok_or(format!("step #{} unknown key \"{k}\"", j + 1))?));
                    }
                }
                out
            }
            _ => return Err("needs exactly one of text or steps".into()),
        };
        if self.match_ != "word" && self.match_ != "immediate" {
            return Err(format!("match = \"{}\" (word|immediate)", self.match_));
        }
        Ok(Entry {
            erase: self.erase.map(|e| e.max(0) as usize).unwrap_or_else(|| grapheme_count(&self.trigger)),
            trigger: self.trigger.clone(),
            steps,
            expand: self.expand,
            word: self.match_ == "word",
            quiet: self.quiet,
            apple: self.apple,
            origin: self.origin_or_none(),
            erase_opt: self.erase,
        })
    }
}

impl EditorMac {
    pub fn from_policy(m: &snippets::MacPolicy) -> EditorMac {
        EditorMac { apps: m.apps.clone(), skip_origins: m.skip_origins.clone(), elsewhere: m.elsewhere_raw.clone() }
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct EntryIssues {
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckResult {
    pub entries: Vec<EntryIssues>,
    pub errors: Vec<String>,
    pub ok: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct WriteResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changed: Option<bool>,
    pub conflict: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    pub errors: Vec<String>,
    pub ok: bool,
}

/// Bundle ids and origin classes: ASCII letters, digits, `.`, `-`, `_`.
pub fn is_plain_token(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

fn mac_errors(mac: &EditorMac) -> Vec<String> {
    let mut out = Vec::new();
    for s in mac.apps.iter().chain(&mac.skip_origins) {
        if !is_plain_token(s) {
            out.push(format!("[mac] value {} is not a bundle id / origin class", swift_debug(s)));
        }
    }
    if let Some(e) = &mac.elsewhere {
        if e != "none" && e != "non-apple" {
            out.push(format!("[mac] elsewhere {} is not one of none, non-apple", swift_debug(e)));
        }
    }
    out
}

/// Every entry's errors and warnings, live (exit 0 ok, 1 errors). `rule`: the effective
/// `trigger_prefix` and `trigger_prefix_exempt` (the document's, else the settings folder's other
/// layers'), which every trigger must meet.
pub fn check(doc: &EditorDocument, rule: Option<&dictation_core::trigger_prefix::Rule>) -> (i32, CheckResult) {
    let general = mac_errors(&doc.mac);
    let mut first: HashMap<&str, usize> = HashMap::new();
    let entries: Vec<EntryIssues> = doc
        .entries
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let mut r = EntryIssues::default();
            match first.get(e.trigger.as_str()) {
                Some(prev) if !e.trigger.is_empty() => r.errors.push(format!("duplicate trigger (also snippet #{})", prev + 1)),
                _ => {
                    first.insert(&e.trigger, i);
                }
            }
            if let Some(why) = rule.and_then(|r| r.violation(&e.trigger)) {
                r.errors.push(why);
            }
            if e.text.is_none() == e.steps.is_none() {
                r.errors.push(if e.text.is_none() { "has neither text nor steps" } else { "has both text and steps" }.into());
                return r;
            }
            match snippets::validate(e.raw()) {
                Ok(entry) => r.warnings = warnings(&entry),
                Err(why) => r.errors.extend(why),
            }
            r
        })
        .collect();
    let ok = general.is_empty() && entries.iter().all(|e| e.errors.is_empty());
    (if ok { 0 } else { 1 }, CheckResult { entries, errors: general, ok })
}

const KNOWN_APPS: [(&str, &str); 3] = [("com.mitchellh.ghostty", "Ghostty"), ("com.apple.Terminal", "Terminal"), ("com.stablyai.orca", "Orca IDE (xterm.js terminals)")];

pub fn header(mac: &EditorMac) -> String {
    let mut h = format!(
        "schema = {}\n\n# Where the Mac expander types (live). Apple's Text Replacement works in Cocoa\n# text views (Notes, TextEdit, Mail) and web fields, not in terminals\n# (operator-observed 2026-10-29): in the apps listed here the bridge expands\n# every snippet; with elsewhere = \"non-apple\", in all other apps it expands\n# only the snippets Apple does not carry (apple = false).\n[mac]\napps = [\n",
        snippets::SCHEMA_VERSION
    );
    for a in &mac.apps {
        let item = format!("\"{a}\",");
        match KNOWN_APPS.iter().find(|k| k.0 == a) {
            Some((_, name)) => {
                let width = (grapheme_count(&item) + 1).max(27);
                h.push_str(&format!("  {item}{}# {name}\n", " ".repeat(width - grapheme_count(&item))));
            }
            None => h.push_str(&format!("  {item}\n")),
        }
    }
    h.push_str(&format!(
        "]\n# Origins another engine still expands (e.g. \"btt\" while BetterTouchTool's\n# key sequences are on): the bridge stands down for them everywhere.\nskip_origins = [{}]\n",
        mac.skip_origins.iter().map(|s| format!("\"{s}\"")).collect::<Vec<_>>().join(", ")
    ));
    if let Some(e) = &mac.elsewhere {
        h.push_str(&format!("elsewhere = \"{e}\"\n"));
    }
    h
}

/// The whole file for `doc`, proven to parse back to exactly its entries and [mac] lists.
pub fn render(doc: &EditorDocument) -> Result<String, Vec<String>> {
    if doc.schema != snippets::SCHEMA_VERSION {
        return Err(vec![format!("schema {}, this binary writes {}", doc.schema, snippets::SCHEMA_VERSION)]);
    }
    let mut errors = mac_errors(&doc.mac);
    let mut entries = Vec::new();
    for (i, e) in doc.entries.iter().enumerate() {
        match e.to_entry() {
            Ok(x) => entries.push(x),
            Err(m) => errors.push(format!("snippet #{} (id {}): {m}", i + 1, snippet_id(&e.trigger))),
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    let mut toml = header(&doc.mac);
    // Top-level, so before [mac]: after the schema line.
    let mut lines = String::new();
    if let Some(p) = &doc.trigger_prefix {
        lines.push_str(&format!("{} = {}\n", dictation_core::trigger_prefix::KEY, toml::Value::String(p.clone())));
    }
    if let Some(x) = &doc.trigger_prefix_exempt {
        let list: Vec<String> = x.iter().map(|e| toml::Value::String(e.clone()).to_string()).collect();
        lines.push_str(&format!("{} = [{}]\n", dictation_core::trigger_prefix::EXEMPT_KEY, list.join(", ")));
    }
    let at = toml.find('\n').map_or(toml.len(), |i| i + 1);
    toml.insert_str(at, &lines);
    for e in &entries {
        toml.push('\n');
        toml.push_str(&block(e));
        toml.push('\n');
    }
    if dictation_core::trigger_prefix::of(&toml).ok().flatten() != doc.trigger_prefix {
        return Err(vec![format!("{} did not round-trip -- refusing to write", dictation_core::trigger_prefix::KEY)]);
    }
    if dictation_core::trigger_prefix::exempt_of(&toml) != Ok(doc.trigger_prefix_exempt.clone()) {
        return Err(vec![format!("{} did not round-trip -- refusing to write", dictation_core::trigger_prefix::EXEMPT_KEY)]);
    }
    let (back, mac) = snippets::parse_full(&toml)?;
    if mac.apps != doc.mac.apps || mac.skip_origins != doc.mac.skip_origins || mac.elsewhere_raw != doc.mac.elsewhere {
        return Err(vec!["[mac] did not round-trip -- refusing to write".into()]);
    }
    if back.len() != entries.len() || !back.iter().zip(&entries).all(|(a, b)| a.same_as(b)) {
        let bad = back.iter().zip(&entries).find(|(a, b)| !a.same_as(b)).map(|(_, b)| b.id()).unwrap_or_else(|| "count".into());
        return Err(vec![format!("round-trip mismatch (first: {bad}) -- refusing to write")]);
    }
    Ok(toml)
}

/// A BetterTouchTool snippet whose trigger was renamed in the editor is released to the bridge:
/// its `btt:` origin becomes `was-btt:` (BTT still knows the old trigger only).
pub fn release_renamed_btt(entries: &[EditorEntry], previous: &[Entry]) -> Vec<EditorEntry> {
    let mut old: HashMap<&str, &str> = HashMap::new();
    for e in previous {
        if let Some(o) = &e.origin {
            old.insert(o, &e.trigger);
        }
    }
    entries
        .iter()
        .map(|e| {
            let mut r = e.clone();
            if let Some(o) = &e.origin {
                if old.get(o.as_str()).is_some_and(|was| *was != e.trigger) {
                    r.origin = Some(o.split('+').map(|p| if p.starts_with("btt:") { format!("was-{p}") } else { p.to_string() }).collect::<Vec<_>>().join("+"));
                }
            }
            r
        })
        .collect()
}

/// Usage per trigger from (unix seconds, logged id) events, as of `now` (SnippetUsage.stats).
pub fn usage_stats(entries: &[Entry], events: &[(f64, String)], now: f64) -> BTreeMap<String, UsageStats> {
    let mut by_id: HashMap<String, &str> = HashMap::new();
    for e in entries {
        by_id.insert(e.id(), &e.trigger);
    }
    for e in entries {
        // origin "btt:0000AAAA" or "apple+btt:0000AAAA": the pre-migration name.
        if let Some(i) = e.origin.as_deref().and_then(|o| o.find("btt:").map(|i| &o[i + 4..])) {
            let u: String = i.chars().take(8).collect::<String>().to_lowercase();
            if u.chars().count() == 8 {
                by_id.entry(u).or_insert(&e.trigger);
            }
        }
    }
    let mut out: BTreeMap<String, UsageStats> = BTreeMap::new();
    for (t, id) in events {
        let Some(trig) = by_id.get(id) else { continue };
        let s = out.entry(trig.to_string()).or_default();
        let age = now - t;
        s.all += 1;
        if age <= 7.0 * 86_400.0 {
            s.d7 += 1;
        }
        if age <= 30.0 * 86_400.0 {
            s.d30 += 1;
        }
        s.last = Some(s.last.map_or(*t, |l| l.max(*t)));
    }
    out
}

pub const USAGE_KINDS: [&str; 5] = ["mac fire ", "mac stand-down ", "mac shadow would-fire ", "fire ", "shadow would-fire "];

/// The logged id of a counted use in one log line's text after `  [snippet] `.
pub fn usage_id(rest: &str) -> Option<String> {
    let kind = USAGE_KINDS.iter().find(|k| rest.starts_with(**k))?;
    let id: String = rest[kind.len()..].chars().take_while(|c| *c != ' ').collect();
    (id.chars().count() == 8).then(|| id.to_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apple_rules() {
        assert!(apple_violations("$ok", &"x".repeat(2000)).is_empty());
        assert_eq!(apple_violations("$ok", &"x".repeat(2001)).len(), 1);
        assert_eq!(apple_violations("$ok", &format!("{}🙂", "x".repeat(1999))).len(), 1);
        assert!(!apple_violations("q", "quick").is_empty());
        assert!(!apple_violations("$中", "zhong").is_empty());
        assert!(!apple_violations("$a。", "stop").is_empty());
        assert!(!apple_violations("$a！", "bang").is_empty());
        assert!(!apple_violations("$🙂", "smile").is_empty());
        assert!(apple_violations("$ok", "中文 🙂\nline two").is_empty());
        assert!(!apple_violations("$ok", "   ").is_empty());
    }

    #[test]
    fn graphemes() {
        assert_eq!(grapheme_count("abc"), 3);
        assert_eq!(grapheme_count("e\u{301}"), 1);
        assert_eq!(grapheme_count("👩\u{200D}💻"), 1);
        assert_eq!(grapheme_count("🇨🇦🇺🇸"), 2);
        assert_eq!(grapheme_count("\r\n"), 1);
    }

    #[test]
    fn debug_strings() {
        assert_eq!(swift_debug("a\"b\n"), "\"a\\\"b\\n\"");
        assert_eq!(swift_debug("`x`"), "\"`x`\"");
    }
}
