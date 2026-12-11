//! custom-spelling.toml: phrases a speech engine mishears and what to write instead.
//!
//! The one implementation both Inkwires run: Inkwire for Windows calls it directly, the
//! Mac's Swift bridge through `ffi` (decision 2026-11-26). It began as a port of the Mac's
//! `CustomSpelling.swift`, rule for rule; the Swift original is retired, and its
//! behaviour is kept as golden vectors it wrote (`conformance/`, 0 differing records is
//! the gate) plus the Mac's own test suite (inkwire/tool/test-custom-spelling.sh). Measured
//! 2026-11-26, before the port was exact: 1.1 % of realistic texts came out differently,
//! from six rules (punctuation-edged phrases, trimmed replacements, cleaned heard phrases,
//! duplicate phrases refused, ICU case folding, ICU whitespace).
//!
//! ```toml
//! schema = 1
//! [[term]]
//! replace = "ClickHouse"
//! heard = ["click house", "Klikhaws"]
//! origin = "macwhisper"   # optional
//! enabled = false         # optional: parked (default true)
//! note = "why"            # optional
//! ```
//!
//! Matching (the Mac's NSRegularExpression as it was, reproduced): case-insensitive, per
//! character; a heard phrase whose first (last) character is a word character and not
//! CJK needs a boundary on that side: a neighbour that is not a word character
//! ([\p{L}\p{N}_] in ICU terms), or a CJK one (`is_cjk`); a phrase edged by punctuation
//! or CJK needs none; spaces inside a phrase match any run of ICU whitespace; one
//! left-to-right pass, longest phrase first, a replacement never matched again.
//!
//! The CJK boundary is the one rule that is not the Swift original's (owner, 2026-11-30):
//! Chinese is written without spaces, so a Latin term the speech service writes between
//! ideographs (`在QBNK上`) had no boundary, ICU's `\b` matched it never, and its custom
//! spelling never applied. A Latin letter or digit beside the phrase still refuses it, so
//! `QBNK` is never matched inside `XQBNKY`.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

pub const SCHEMA: i64 = 1;

/// The Mac's CustomSpellingSource.defaultPreamble, byte for byte.
pub const DEFAULT_PREAMBLE: &str = "# custom-spelling.toml -- phrases a speech engine mishears, and what to write instead.\n# SSoT for the inkwire bridge's custom spelling table (CustomSpelling.swift),\n# applied to every ChatGPT dictation. Edit in Snippets.app (Custom spelling view) or by\n# hand; `dictation custom-spelling lint` checks it. Matching is case-insensitive, whole\n# words, one pass, longest phrase first. Spoke:\n# ../chatgpt-dictation-double-tap-left-option-transcribed-by-chatgpt-backend-api-transcribe/CLAUDE.md\n\nschema = 1\n";

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Term {
    pub replace: String,
    pub heard: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Deserialize)]
struct RawFile {
    schema: i64,
    term: Option<Vec<Term>>,
}

// ── characters (Swift's Unicode properties and ICU's classes) ──────────────────

/// Swift isCJKScalar: Ideographic, kana, hangul syllables, CJK punctuation, fullwidth.
pub fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x3040..=0x30FF | 0xAC00..=0xD7AF | 0x3000..=0x303F | 0xFF00..=0xFFEF
        | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x16FE4 | 0x17000..=0x18D08
        | 0x1B170..=0x1B2FF | 0x20000..=0x323AF)
}

/// Swift isWordScalar: Alphabetic, numeric or underscore (decides whether a phrase
/// edge needs a word boundary).
fn is_word_scalar(c: char) -> bool {
    c.is_alphabetic() || c.is_numeric() || c == '_'
}

/// The neighbour a boundary refuses: ICU's [\p{L}\p{N}_], except CJK (Han, kana, Hangul,
/// CJK punctuation, fullwidth forms), which bounds a Latin phrase as a space does.
fn is_word_neighbour(c: char) -> bool {
    (c.is_alphabetic() || c.is_numeric() || c == '_') && !is_cjk(c)
}

/// ICU `\s` as the Mac actually matches it: Unicode White_Space (vertical tab and
/// U+0085 included, measured by the differential test; ICU's own page lists a narrower
/// class), which is exactly Rust's `char::is_whitespace`.
fn is_icu_space(c: char) -> bool {
    c.is_whitespace()
}

/// Simple case folding, one character to one (ICU's case-insensitive literal match:
/// "straße" does not match "STRASSE" on the Mac either). Lowercasing gives the same
/// equality except for the characters CaseFolding.txt folds differently, listed here
/// (found by the differential test: ICU matched "ſ" to "s", lowercasing did not).
fn fold(c: char) -> char {
    match c {
        '\u{017F}' => 's',
        '\u{0345}' | '\u{1FBE}' => '\u{03B9}',
        '\u{03C2}' => '\u{03C3}',
        '\u{03D0}' => '\u{03B2}',
        '\u{03D1}' => '\u{03B8}',
        '\u{03D5}' => '\u{03C6}',
        '\u{03D6}' => '\u{03C0}',
        '\u{03F0}' => '\u{03BA}',
        '\u{03F1}' => '\u{03C1}',
        '\u{03F5}' => '\u{03B5}',
        '\u{1E9B}' => '\u{1E61}',
        '\u{1C80}' => '\u{0432}',
        '\u{1C81}' => '\u{0434}',
        '\u{1C82}' => '\u{043E}',
        '\u{1C83}' => '\u{0441}',
        '\u{1C84}' | '\u{1C85}' => '\u{0442}',
        '\u{1C86}' => '\u{044A}',
        '\u{1C87}' => '\u{0463}',
        '\u{1C88}' => '\u{A64B}',
        _ => {
            let mut l = c.to_lowercase();
            match (l.next(), l.next()) {
                (Some(x), None) => x,
                _ => c,
            }
        }
    }
}

// ── the file's rules ──────────────────────────────────────────────────────────

/// Swift spellingCleanHeard: trimmed, trailing sentence punctuation removed, trimmed again.
pub fn clean_heard(s: &str) -> String {
    let mut t = s.trim().to_string();
    while let Some(last) = t.chars().last() {
        if ".,!?;:。，！？；：".contains(last) {
            t.pop();
        } else {
            break;
        }
    }
    t.trim().to_string()
}

/// Swift spellingKey: lowercased, whitespace runs collapsed to one space, trimmed.
pub fn key(s: &str) -> String {
    s.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Problems by term index (as a string, the JSON channel's key), in the Mac's words.
pub fn problems(terms: &[Term]) -> BTreeMap<String, Vec<String>> {
    let mut out = BTreeMap::new();
    let mut owner: HashMap<String, usize> = HashMap::new();
    for (i, t) in terms.iter().enumerate() {
        let mut p = Vec::new();
        if t.replace.trim().is_empty() {
            p.push("replace is empty".to_string());
        }
        let heard: Vec<String> = t.heard.iter().map(|h| clean_heard(h)).filter(|h| !h.is_empty()).collect();
        if heard.is_empty() {
            p.push("no heard phrase".to_string());
        }
        for h in heard {
            let k = key(&h);
            match owner.get(&k) {
                Some(&j) if j != i => p.push(format!("\"{h}\" is already heard by term {} ({})", j + 1, terms[j].replace)),
                Some(_) => {}
                None => {
                    owner.insert(k, i);
                }
            }
        }
        if !p.is_empty() {
            out.insert(i.to_string(), p);
        }
    }
    out
}

/// Parse and validate a whole file; errors are the Mac's messages.
pub fn parse_terms(text: &str) -> Result<Vec<Term>, Vec<String>> {
    let raw: RawFile = toml::from_str(text).map_err(|e| vec![format!("TOML: {}", e.message())])?;
    if raw.schema != SCHEMA {
        return Err(vec![format!("schema {} is not {SCHEMA}", raw.schema)]);
    }
    let terms = raw.term.unwrap_or_default();
    let p = problems(&terms);
    if !p.is_empty() {
        let mut keyed: Vec<(usize, Vec<String>)> = p.into_iter().map(|(k, v)| (k.parse().unwrap_or(0), v)).collect();
        keyed.sort_by_key(|(k, _)| *k);
        return Err(keyed.into_iter().flat_map(|(k, v)| v.into_iter().map(move |m| format!("term {}: {m}", k + 1))).collect());
    }
    Ok(terms)
}

// ── the matcher ───────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct Piece {
    /// The cleaned phrase's words (whitespace between them matches any run).
    words: Vec<Vec<char>>,
    left: bool,
    right: bool,
    len: usize,
}

#[derive(Debug, Clone, Default)]
pub struct CustomSpelling {
    pieces: Vec<Piece>,
    by_key: HashMap<String, String>,
    terms: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Hit {
    pub heard: String,
    pub replace: String,
}

impl CustomSpelling {
    /// Parse, validate and compile a file (a file the Mac refuses is refused here too).
    pub fn parse(text: &str) -> Result<Self, String> {
        parse_terms(text).map(|t| Self::compile(&t)).map_err(|e| e.join("; "))
    }

    /// The Mac's SpellingMatcher(terms:): first heard phrase of a key wins, longest first.
    pub fn compile(terms: &[Term]) -> Self {
        let mut by_key = HashMap::new();
        let mut pieces = Vec::new();
        let mut count = 0;
        for t in terms.iter().filter(|t| t.enabled.unwrap_or(true)) {
            let replace = t.replace.trim().to_string();
            if replace.is_empty() {
                continue;
            }
            count += 1;
            for h in &t.heard {
                let clean = clean_heard(h);
                let k = key(&clean);
                if k.is_empty() || by_key.contains_key(&k) {
                    continue;
                }
                let first = clean.chars().next().unwrap();
                let last = clean.chars().last().unwrap();
                pieces.push(Piece {
                    words: clean.split_whitespace().map(|w| w.chars().collect()).collect(),
                    left: is_word_scalar(first) && !is_cjk(first),
                    right: is_word_scalar(last) && !is_cjk(last),
                    len: k.chars().count(),
                });
                by_key.insert(k, replace.clone());
            }
        }
        // Stable, like the Mac's: equal lengths keep the file's order.
        pieces.sort_by_key(|p| std::cmp::Reverse(p.len));
        CustomSpelling { pieces, by_key, terms: count }
    }

    pub fn len(&self) -> usize {
        self.terms
    }

    pub fn phrases(&self) -> usize {
        self.pieces.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pieces.is_empty()
    }

    /// Every target spelling once, sorted (the Mac's polish prompt lists them).
    pub fn spellings(&self) -> Vec<String> {
        let mut v: Vec<String> = self.by_key.values().cloned().collect();
        v.sort();
        v.dedup();
        v
    }

    fn match_at(text: &[char], start: usize, p: &Piece) -> Option<usize> {
        if p.left && start > 0 && is_word_neighbour(text[start - 1]) {
            return None;
        }
        let mut k = start;
        for (wi, w) in p.words.iter().enumerate() {
            if wi > 0 {
                if k >= text.len() || !is_icu_space(text[k]) {
                    return None;
                }
                while k < text.len() && is_icu_space(text[k]) {
                    k += 1;
                }
            }
            for &c in w {
                if k >= text.len() || fold(text[k]) != fold(c) {
                    return None;
                }
                k += 1;
            }
        }
        if p.right && k < text.len() && is_word_neighbour(text[k]) {
            return None;
        }
        Some(k - start)
    }

    /// The text with the custom spelling applied, and what was replaced.
    pub fn apply_hits(&self, text: &str) -> (String, Vec<Hit>) {
        if self.pieces.is_empty() {
            return (text.to_string(), Vec::new());
        }
        let chars: Vec<char> = text.chars().collect();
        let mut out = String::with_capacity(text.len());
        let mut hits = Vec::new();
        let mut i = 0;
        'outer: while i < chars.len() {
            for p in &self.pieces {
                if let Some(n) = Self::match_at(&chars, i, p) {
                    let found: String = chars[i..i + n].iter().collect();
                    // Like the Mac: the replacement is looked up by the found text's key.
                    match self.by_key.get(&key(&found)) {
                        Some(r) => {
                            out.push_str(r);
                            hits.push(Hit { heard: found, replace: r.clone() });
                        }
                        None => out.push_str(&found),
                    }
                    i += n;
                    continue 'outer;
                }
            }
            out.push(chars[i]);
            i += 1;
        }
        (out, hits)
    }

    pub fn apply(&self, text: &str) -> (String, usize) {
        let (out, hits) = self.apply_hits(text);
        (out, hits.len())
    }
}

// ── the canonical file (the Mac's render, byte for byte) ──────────────────────

fn escape_basic(s: &str, multiline: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str(if multiline { "\n" } else { "\\n" }),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 || c as u32 == 0x7F => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// HotkeyEditorIO.q: a basic string, or tomlString's multi-line forms for text with a
/// line break.
pub fn q(s: &str) -> String {
    let has_lf = s.contains('\n');
    let has_cr = s.contains('\r');
    if !has_lf && !has_cr {
        return format!("\"{}\"", escape_basic(s, false));
    }
    let has_control = s.chars().any(|c| ((c as u32) < 0x20 && c != '\n' && c != '\t' && c != '\r') || c as u32 == 0x7F);
    if !has_control && !has_cr && !s.contains("'''") && !s.ends_with('\'') {
        return format!("'''\n{s}'''");
    }
    format!("\"\"\"\n{}\"\"\"", escape_basic(s, true))
}

fn block(t: &Term) -> String {
    let mut s = format!("[[term]]\nreplace = {}\n", q(&t.replace));
    s += &format!("heard = [{}]\n", t.heard.iter().map(|h| q(h)).collect::<Vec<_>>().join(", "));
    if let Some(o) = t.origin.as_deref().filter(|o| !o.is_empty()) {
        s += &format!("origin = {}\n", q(o));
    }
    if t.enabled == Some(false) {
        s += "enabled = false\n";
    }
    if let Some(n) = t.note.as_deref().filter(|n| !n.is_empty()) {
        s += &format!("note = {}\n", q(n));
    }
    s
}

/// Everything before the first [[term]], ending in exactly one newline.
pub fn preamble(text: &str) -> String {
    let mut head = if let Some(i) = text.find("\n[[term]]") {
        text[..i].to_string()
    } else if text.starts_with("[[term]]") {
        String::new()
    } else {
        text.to_string()
    };
    if head.trim().is_empty() {
        head = DEFAULT_PREAMBLE.to_string();
    }
    head.truncate(head.trim_end().len());
    head + "\n"
}

pub fn render(terms: &[Term], preamble: &str) -> String {
    let mut s = preamble.to_string();
    if !s.ends_with('\n') {
        s.push('\n');
    }
    for t in terms {
        s.push('\n');
        s += &block(t);
    }
    s
}

/// The term as the page sends it (empty optionals and enabled = true dropped).
pub fn canonical(t: &Term) -> Term {
    Term {
        replace: t.replace.clone(),
        heard: t.heard.clone(),
        origin: t.origin.clone().filter(|o| !o.is_empty()),
        enabled: if t.enabled.unwrap_or(true) { None } else { Some(false) },
        note: t.note.clone().filter(|n| !n.is_empty()),
    }
}

// ── the Custom spelling view's JSON channel (Snippets.app) ─────────────────────────

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Document {
    pub schema: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect_digest: Option<String>,
    pub terms: Vec<Term>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct WriteResult {
    pub ok: bool,
    pub changed: bool,
    pub conflict: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckResult {
    pub ok: bool,
    pub errors: BTreeMap<String, Vec<String>>,
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// An absent file exports as an empty custom spelling with no digest.
pub fn export(path: &std::path::Path) -> Result<Document, Vec<String>> {
    let data = std::fs::read(path).ok();
    let text = data.as_deref().map(|d| String::from_utf8_lossy(d).into_owned()).unwrap_or_else(|| DEFAULT_PREAMBLE.to_string());
    let terms = parse_terms(&text)?;
    Ok(Document { schema: SCHEMA, file: Some(path.display().to_string()), digest: data.as_deref().map(sha256_hex), expect_digest: None, terms })
}

pub fn check(doc: &Document) -> CheckResult {
    let p = problems(&doc.terms);
    CheckResult { ok: p.is_empty(), errors: p }
}

/// Refuses a file changed since it was exported, an invalid document, and a render
/// that does not decode back to exactly the terms sent; writes atomically.
pub fn write(doc: &Document, path: &std::path::Path) -> WriteResult {
    let data = std::fs::read(path).ok();
    let current = data.as_deref().map(sha256_hex);
    if doc.expect_digest != current {
        return WriteResult { conflict: true, digest: current, errors: vec!["the file changed since the page loaded it (reload to see the change)".into()], ..Default::default() };
    }
    let terms: Vec<Term> = doc.terms.iter().map(canonical).collect();
    let p = problems(&terms);
    if !p.is_empty() {
        return WriteResult { digest: current, errors: p.into_values().flatten().collect(), ..Default::default() };
    }
    let old = data.as_deref().map(|d| String::from_utf8_lossy(d).into_owned()).unwrap_or_default();
    let rendered = render(&terms, &preamble(&old));
    match parse_terms(&rendered) {
        Ok(back) if back.iter().map(canonical).collect::<Vec<_>>() == terms => {}
        _ => return WriteResult { digest: current, errors: vec!["the rendered file does not decode back to the terms sent".into()], ..Default::default() },
    }
    if data.as_deref() == Some(rendered.as_bytes()) {
        return WriteResult { ok: true, digest: current, ..Default::default() };
    }
    let tmp = path.with_extension("toml.tmp");
    if let Err(e) = std::fs::write(&tmp, rendered.as_bytes()).and_then(|_| std::fs::rename(&tmp, path)) {
        let _ = std::fs::remove_file(&tmp);
        return WriteResult { digest: current, errors: vec![format!("write failed: {e}")], ..Default::default() };
    }
    WriteResult { ok: true, changed: true, digest: Some(sha256_hex(rendered.as_bytes())), ..Default::default() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dict(s: &str) -> CustomSpelling {
        CustomSpelling::parse(s).unwrap()
    }

    const BASIC: &str = r#"
schema = 1
[[term]]
replace = "ClickHouse"
heard = ["click house", "Klikhaws."]
[[term]]
replace = "Claude"
heard = ["clot"]
[[term]]
replace = "parked"
heard = ["never"]
enabled = false
[[term]]
replace = "加拿大"
heard = ["家拿大"]
"#;

    #[test]
    fn whole_words_case_insensitive_any_whitespace() {
        let d = dict(BASIC);
        assert_eq!(d.apply("Use Click   House now").0, "Use ClickHouse now");
        assert_eq!(d.apply("KLIKHAWS.").0, "ClickHouse.");
        assert_eq!(d.apply("clothes stay").0, "clothes stay");
        assert_eq!(d.apply("ask clot, please").0, "ask Claude, please");
        assert_eq!(d.apply("never").0, "never");
        assert_eq!(d.apply("我在家拿大上学").0, "我在加拿大上学");
    }

    #[test]
    fn the_four_rules_the_mac_and_windows_disagreed_on() {
        let d = dict("schema = 1\n[[term]]\nreplace = \"J\"\nheard = [\".andjson\", 'click \"house\"', \"~/proj\"]\n[[term]]\nreplace = \"  P  \"\nheard = [\"padme\"]\n[[term]]\nreplace = \"S\"\nheard = [\"foo .\"]\n");
        // 1. a punctuation edge needs no word boundary
        assert_eq!(d.apply("x.andjson y").0, "xJ y");
        assert_eq!(d.apply("see click \"house\"now").0, "see Jnow");
        assert_eq!(d.apply("a~/proj/x").0, "aJ/x");
        // 2. a replacement is trimmed
        assert_eq!(d.apply("a padme b").0, "a P b");
        // 3. a heard phrase is cleaned to "foo"
        assert_eq!(d.apply("foo . bar").0, "S . bar");
        // 4. a phrase heard by two terms refuses the file
        let e = CustomSpelling::parse("schema = 1\n[[term]]\nreplace = \"A\"\nheard = [\"x y\"]\n[[term]]\nreplace = \"B\"\nheard = [\"X  Y\"]\n").unwrap_err();
        assert!(e.contains("\"X  Y\" is already heard by term 1 (A)"), "{e}");
    }

    #[test]
    fn a_latin_phrase_between_cjk_characters_matches() {
        let d = dict("schema = 1\n[[term]]\nreplace = \"QBNK\"\nheard = [\"KBNK\", \"Q B N K\"]\n[[term]]\nreplace = \"V8\"\nheard = [\"v 8\"]\n");
        // between ideographs, as the speech service writes Chinese
        assert_eq!(d.apply("然后在KBNK上看看").0, "然后在QBNK上看看");
        assert_eq!(d.apply("然后在Q B N K上看看").0, "然后在QBNK上看看");
        // at the start and end of a CJK sentence
        assert_eq!(d.apply("KBNK的说明").0, "QBNK的说明");
        assert_eq!(d.apply("我用的是kbnk").0, "我用的是QBNK");
        // beside fullwidth and CJK punctuation, kana and hangul
        assert_eq!(d.apply("（KBNK）、「KBNK」。").0, "（QBNK）、「QBNK」。");
        assert_eq!(d.apply("これはKBNKです").0, "これはQBNKです");
        assert_eq!(d.apply("나는KBNK을").0, "나는QBNK을");
        // a fullwidth letter is a fullwidth form: a boundary too
        assert_eq!(d.apply("ＸKBNKＹ").0, "ＸQBNKＹ");
        // never inside a longer Latin word
        assert_eq!(d.apply("在XKBNKY上").0, "在XKBNKY上");
        assert_eq!(d.apply("在XKBNK上").0, "在XKBNK上");
        assert_eq!(d.apply("在KBNKY上").0, "在KBNKY上");
        // digits: a phrase ending in a digit is bounded by CJK, a digit beside a phrase still refuses it
        assert_eq!(d.apply("在v 8上运行").0, "在V8上运行");
        assert_eq!(d.apply("在KBNK2上").0, "在KBNK2上");
        assert_eq!(d.apply("在2KBNK上").0, "在2KBNK上");
        assert_eq!(d.apply("2024年KBNK和v 8").0, "2024年QBNK和V8");
    }

    #[test]
    fn latin_boundaries_are_unchanged() {
        let d = dict(BASIC);
        assert_eq!(d.apply("clothes stay").0, "clothes stay");
        assert_eq!(d.apply("xclot").0, "xclot");
        assert_eq!(d.apply("clot_").0, "clot_");
        assert_eq!(d.apply("clot9").0, "clot9");
        assert_eq!(d.apply("éclot").0, "éclot");
        assert_eq!(d.apply("(clot)").0, "(Claude)");
        assert_eq!(d.apply("clot").0, "Claude");
        // a CJK phrase needed no boundary before and needs none now
        assert_eq!(d.apply("x家拿大y").0, "x加拿大y");
    }

    #[test]
    fn case_folding_is_icus_not_lowercasing() {
        let d = dict("schema = 1\n[[term]]\nreplace = \"X\"\nheard = [\"codes\", \"σοφία\"]\n");
        // matched by folding, then (like the Mac) not replaced: the found text's key differs
        assert_eq!(d.apply("Codeſ"), ("Codeſ".to_string(), 0));
        assert_eq!(d.apply("CODES σοφία").0, "X X");
    }

    #[test]
    fn any_unicode_whitespace_joins_words() {
        let d = dict("schema = 1\n[[term]]\nreplace = \"K\"\nheard = [\"kill me\"]\n");
        for sep in ["\u{0B}", "\u{85}", "\u{A0}", "\u{3000}", "\u{2028}", "\t\n "] {
            assert_eq!(d.apply(&format!("kill{sep}me")).0, "K", "{sep:?}");
        }
    }

    #[test]
    fn longest_first_and_no_cascade() {
        let d = dict("schema = 1\n[[term]]\nreplace = \"A B\"\nheard = [\"a\"]\n[[term]]\nreplace = \"X\"\nheard = [\"a b\"]\n");
        assert_eq!(d.apply("a b").0, "X");
        assert_eq!(d.apply("a"), ("A B".to_string(), 1));
    }

    #[test]
    fn validation_messages_are_the_macs() {
        assert_eq!(parse_terms("schema = 2").unwrap_err(), vec!["schema 2 is not 1"]);
        assert_eq!(parse_terms("schema = 1\n[[term]]\nreplace = \" \"\nheard = [\"x\"]").unwrap_err(), vec!["term 1: replace is empty"]);
        assert_eq!(parse_terms("schema = 1\n[[term]]\nreplace = \"A\"\nheard = []").unwrap_err(), vec!["term 1: no heard phrase"]);
        assert!(parse_terms("schema = 1").unwrap().is_empty());
    }

    #[test]
    fn render_round_trips_and_quotes_like_the_mac() {
        assert_eq!(q("a\"b\\c\td"), "\"a\\\"b\\\\c\\td\"");
        assert_eq!(q("two\nlines"), "'''\ntwo\nlines'''");
        assert_eq!(q("ends'\nx'"), "\"\"\"\nends'\nx'\"\"\"");
        let terms = vec![
            Term { replace: "X".into(), heard: vec!["x".into()], origin: Some("macwhisper".into()), enabled: Some(false), note: Some("n".into()) },
            Term { replace: "Y".into(), heard: vec!["y".into(), "why".into()], origin: None, enabled: None, note: None },
        ];
        let text = render(&terms, &preamble("# head\nschema = 1\n\n\n"));
        assert_eq!(text, "# head\nschema = 1\n\n[[term]]\nreplace = \"X\"\nheard = [\"x\"]\norigin = \"macwhisper\"\nenabled = false\nnote = \"n\"\n\n[[term]]\nreplace = \"Y\"\nheard = [\"y\", \"why\"]\n");
        assert_eq!(parse_terms(&text).unwrap(), terms);
        assert_eq!(preamble(""), DEFAULT_PREAMBLE);
    }
}
