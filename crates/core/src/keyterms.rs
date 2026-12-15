//! Keyterms: contextual biasing for a black-box speech recogniser.
//!
//! A person's keyterms (names, email addresses, product terms; at most [`MAX_KEYTERMS`] across
//! the common list and their own; email addresses have their own cap) are what a transcript should be pulled toward when something
//! spoken sounds like one of them. The industry calls the feature contextual biasing; done
//! after transcription, as here, contextual spelling correction (decision 2026-11-28,
//! decisions-workstation; ChatGPT's transcribe endpoint ignores every hint, measured). This
//! is separate from custom spelling ([`crate::custom_spelling`]), the deterministic table of
//! exact heard phrases, which is never capped and never sent to a model.
//!
//! Two uses, one matcher:
//! - [`Keyterms::candidates`]: which keyterms were probably spoken (recall first). The polish
//!   model gets these (or the whole list; a measured evaluation decides the cap).
//! - [`Keyterms::correct`]: the raw path (no model). Replaces only a clear single winner above
//!   a threshold, and only where the transcript itself marks a name or term: a capital letter
//!   mid-sentence, a compound split into exact pieces ("Click House"), or a spoken email
//!   address. A lowercase common word ("inquiry", "broadly", "restate") is never replaced
//!   here; deciding those needs the sentence's meaning, which is the model's job.
//!
//! Limits: phonetic codes exist only for Latin letters; other scripts match by spelling, and a
//! Chinese or Japanese run (no spaces) is one word, so a keyterm in those scripts is found only
//! as a whole word. The polish model, which gets the full list, covers them.
//!
//! Matching: words are folded (NFD, marks dropped, lowercase, letters and digits only) and a
//! window of the transcript's adjacent words is compared with the keyterm by normalized
//! Levenshtein on the letters and on their Double Metaphone codes (Lawrence Philips;
//! `double_metaphone.rs`, the `rphonetic` crate's codes until 6.11). Email addresses match
//! segment by segment, with "dot"/"at" (spoken or written) aligned exactly. RECOVER (arXiv 2603.16411) and VoiceInk's phonetic matcher use
//! the same ingredients; the weights here are set by the gate, not by hand.

use crate::double_metaphone::DoubleMetaphone;
use serde::{Deserialize, Serialize};
use strsim::normalized_levenshtein;
use unicode_normalization::UnicodeNormalization;

/// The cap on names and terms per person, common list included: 100 (operator, 2026-11-28), raised
/// to 300 (owner, 2026-12-12) after the keyterms gate measured lists of 100 to 500: list size alone
/// left polish recall and latency flat and the raw path at 0 false alarms; sound-alike twins, which
/// lint names, cause the false alarms.
pub const MAX_KEYTERMS: usize = 300;
/// Email addresses have their own, larger cap (operator, 2026-11-28: "email will have its own
/// custom list ... as many as possible"). They are matched by structure (every dot and at must
/// line up), so a long list stays precise, and the polish model gets only the ones found.
pub const MAX_EMAIL_KEYTERMS: usize = 1000;
/// Longest keyterm, in words (AssemblyAI and Speechmatics cap phrases at 6 words).
pub const MAX_WORDS: usize = 6;
/// Longest keyterm, in characters.
pub const MAX_CHARS: usize = 80;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Name,
    Email,
    Term,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Keyterm {
    pub term: String,
    #[serde(default = "default_kind")]
    pub kind: Kind,
}

fn default_kind() -> Kind {
    Kind::Term
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    schema: u32,
    #[serde(default)]
    keyterm: Vec<Keyterm>,
}

/// Parses one `keyterms.toml`; every problem is reported, not just the first.
pub fn parse(text: &str) -> Result<Vec<Keyterm>, Vec<String>> {
    let f: File = toml::from_str(text).map_err(|e| vec![format!("not a keyterms file: {}", e.message())])?;
    let mut errors = Vec::new();
    if f.schema != 1 {
        errors.push(format!("schema {} is not supported (1)", f.schema));
    }
    for (i, k) in f.keyterm.iter().enumerate() {
        let at = format!("keyterm {} ({:?})", i + 1, k.term);
        let t = k.term.trim();
        if t.is_empty() {
            errors.push(format!("keyterm {}: empty term", i + 1));
            continue;
        }
        if t != k.term {
            errors.push(format!("{at}: leading or trailing spaces"));
        }
        if t.chars().count() > MAX_CHARS {
            errors.push(format!("{at}: longer than {MAX_CHARS} characters"));
        }
        if t.split_whitespace().count() > MAX_WORDS {
            errors.push(format!("{at}: more than {MAX_WORDS} words"));
        }
        if k.kind == Kind::Email && !is_email(t) {
            errors.push(format!("{at}: kind email, but not an address like name@example.com"));
        }
        if k.kind != Kind::Email && t.contains('@') {
            errors.push(format!("{at}: contains @; set kind = \"email\""));
        }
    }
    if errors.is_empty() { Ok(f.keyterm) } else { Err(errors) }
}

/// The lists one person uses together (common, own, contacts, in that order): the union with
/// duplicates dropped, plus warnings. A duplicate (same letters, ignoring case, spaces and
/// punctuation: "Acme Labs" and "AcmeLabs") keeps its first listing and only warns, so a contact
/// record repeating a curated term never switches keyterms off. Over a cap is an error.
pub fn union(lists: &[(String, Vec<Keyterm>)]) -> Result<(Vec<Keyterm>, Vec<String>), Vec<String>> {
    let mut all: Vec<Keyterm> = Vec::new();
    let mut warnings = Vec::new();
    let mut seen: Vec<(String, String, String)> = Vec::new();
    for (name, list) in lists {
        for k in list {
            let key = fold(&k.term);
            if let Some((_, first_term, first)) = seen.iter().find(|(s, _, _)| *s == key) {
                warnings.push(format!("{:?} in {name} repeats {first_term:?} from {first}: the first is kept", k.term));
            } else {
                seen.push((key, k.term.clone(), name.clone()));
                all.push(k.clone());
            }
        }
    }
    let mut errors = Vec::new();
    let emails = all.iter().filter(|k| k.kind == Kind::Email).count();
    let words = all.len() - emails;
    if words > MAX_KEYTERMS {
        errors.push(format!("{words} names and terms, more than the cap of {MAX_KEYTERMS} (common and own together): remove some"));
    }
    if emails > MAX_EMAIL_KEYTERMS {
        errors.push(format!("{emails} email addresses, more than the cap of {MAX_EMAIL_KEYTERMS}"));
    }
    if errors.is_empty() { Ok((all, warnings)) } else { Err(errors) }
}

/// The file's leading comments (everything before the `schema` line), kept verbatim by
/// [`render`] so a save from any surface never loses the header a person wrote.
pub fn header_of(text: &str) -> String {
    match text.lines().position(|l| l.trim_start().starts_with("schema")) {
        Some(i) => text.lines().take(i).map(|l| format!("{l}\n")).collect(),
        None => String::new(),
    }
}

/// The canonical file: the header, `schema = 1`, then one table per keyterm, in the given order.
pub fn render(header: &str, list: &[Keyterm]) -> String {
    let mut out = header.to_string();
    out.push_str("schema = 1\n");
    for k in list {
        let kind = match k.kind { Kind::Name => "name", Kind::Email => "email", Kind::Term => "term" };
        out.push_str(&format!("\n[[keyterm]]\nterm = {}\nkind = \"{kind}\"\n", serde_json::to_string(&k.term).unwrap_or_default()));
    }
    out
}

/// A kind for a new keyterm when none is given: an address is an email, two or more
/// capitalized words a name, anything else a term.
pub fn guess_kind(term: &str) -> Kind {
    if term.contains('@') {
        Kind::Email
    } else if term.split_whitespace().filter(|w| w.chars().next().is_some_and(char::is_uppercase)).count() >= 2 {
        Kind::Name
    } else {
        Kind::Term
    }
}

/// Whether two terms are the same keyterm (case, spaces and punctuation ignored).
pub fn same_term(a: &str, b: &str) -> bool {
    fold(a) == fold(b)
}

fn is_email(s: &str) -> bool {
    let mut parts = s.split('@');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(l), Some(d), None) => !l.is_empty() && d.contains('.') && !d.starts_with('.') && !d.ends_with('.') && !s.contains(char::is_whitespace),
        _ => false,
    }
}

/// Folded form: NFD, combining marks dropped, a few letters spelled out, lowercase,
/// letters and digits only.
pub fn fold(s: &str) -> String {
    let mut out = String::new();
    for c in s.nfd() {
        if ('\u{300}'..='\u{36f}').contains(&c) {
            continue;
        }
        match c {
            'ø' | 'Ø' => out.push('o'),
            'ł' | 'Ł' => out.push('l'),
            'ß' => out.push_str("ss"),
            'æ' | 'Æ' => out.push_str("ae"),
            'œ' | 'Œ' => out.push_str("oe"),
            'þ' | 'Þ' => out.push_str("th"),
            'ð' | 'Ð' | 'đ' | 'Đ' => out.push('d'),
            'ı' => out.push('i'),
            c if c.is_alphanumeric() => out.extend(c.to_lowercase()),
            _ => {}
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sym {
    Word,
    Dot,
    At,
}

#[derive(Debug, Clone)]
struct Tok {
    sym: Sym,
    norm: String,
    start: usize,
    end: usize,
    /// First character is uppercase and the word does not start a sentence.
    proper: bool,
    /// Joined to the previous token by whitespace (or a hyphen) only.
    adjacent: bool,
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '\'' || c == '\u{2019}'
}

/// Words, plus "." and "@" written inside an address (between two word characters).
fn tokenize(text: &str) -> Vec<Tok> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut toks: Vec<Tok> = Vec::new();
    let mut i = 0;
    let mut sentence_start = true;
    let mut gap_clean = true;
    while i < chars.len() {
        let (b, c) = chars[i];
        if is_word_char(c) {
            let mut j = i;
            while j < chars.len() && is_word_char(chars[j].1) {
                j += 1;
            }
            let end = if j < chars.len() { chars[j].0 } else { text.len() };
            let word = &text[b..end];
            let norm = fold(word);
            if !norm.is_empty() {
                let upper = word.chars().next().is_some_and(char::is_uppercase);
                toks.push(Tok { sym: Sym::Word, norm, start: b, end, proper: upper && !sentence_start, adjacent: gap_clean && !toks.is_empty() });
                sentence_start = false;
                gap_clean = true;
            }
            i = j;
            continue;
        }
        let prev_word = i > 0 && is_word_char(chars[i - 1].1);
        let next_word = i + 1 < chars.len() && is_word_char(chars[i + 1].1);
        if (c == '.' || c == '@') && prev_word && next_word {
            toks.push(Tok { sym: if c == '.' { Sym::Dot } else { Sym::At }, norm: String::new(), start: b, end: b + c.len_utf8(), proper: false, adjacent: true });
            gap_clean = true;
        } else if c.is_whitespace() || c == '-' {
            // stays adjacent
        } else {
            gap_clean = false;
            if matches!(c, '.' | '!' | '?' | ':' | ';' | '\n') || c == '。' || c == '！' || c == '？' {
                sentence_start = true;
            }
        }
        i += 1;
    }
    toks
}

/// One compiled keyterm: its folded letters and phonetic codes, or its email segments.
#[derive(Debug, Clone)]
struct Compiled {
    key: Keyterm,
    letters: String,
    codes: (String, String),
    words: usize,
    /// For an email: segments between the symbols, and the symbols in order.
    email: Option<(Vec<String>, Vec<Sym>)>,
    /// Other keyterms in the list that sound like this one (see [`TWIN`]).
    twins: Vec<String>,
}

/// Two keyterms whose own similarity reaches this are twins: the raw path never chooses
/// between them (VoiceInk: "Reject close competitors rather than allowing vocabulary order to
/// choose a spelling"); both stay candidates for the polish model. Measured 2026-11-28: with
/// "Siobhan Wynne" beside "Siobhan Nguyen", a heard "Siobhan Wyn" went to the wrong one at
/// every threshold.
pub const TWIN: f64 = 0.70;

#[derive(Debug, Clone, Serialize)]
pub struct Candidate {
    pub term: String,
    pub kind: Kind,
    /// The transcript's words that sounded like it, as written there.
    pub heard: String,
    pub start: usize,
    pub end: usize,
    pub score: f64,
    /// The best score another keyterm reached over an overlapping span (0 if none).
    pub runner_up: f64,
    /// For an address, how alike the part before the @ sounds (its own floor, `email_local`,
    /// gates the raw path); for a name or term, the score itself.
    pub local: f64,
    /// Why the raw path may replace it: "capitalized", "split", "email" or "" (none).
    pub signal: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Thresholds {
    /// Lowest score that makes a keyterm a candidate (the polish model sees it).
    pub candidate: f64,
    /// Lowest score the raw path replaces at.
    pub replace: f64,
    /// How far ahead of any other keyterm over the same words a replacement must be.
    pub margin: f64,
    /// Lowest local-part similarity at which the raw path writes an address: an exact domain
    /// is half the score, so without this floor any half-alike name at gmail.com reached
    /// `replace` ("Olivia at Gmail dot com" became an unrelated contact's Gmail address; keyterms-eval domains set).
    #[serde(default = "default_email_local")]
    pub email_local: f64,
}

fn default_email_local() -> f64 {
    Thresholds::default().email_local
}

impl Default for Thresholds {
    fn default() -> Self {
        Thresholds { candidate: 0.72, replace: 0.75, margin: 0.10, email_local: 0.72 }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Correction {
    pub text: String,
    pub replaced: Vec<Candidate>,
}

pub struct Keyterms {
    terms: Vec<Compiled>,
    dm: DoubleMetaphone,
}

/// Double Metaphone codes, for ASCII letters only: rphonetic 4.0.2, which gave them until 6.11,
/// panicked on other scripts ("end byte index 8 is not a char boundary", found 2026-11-28 on a
/// Persian phrase), and the rules are for Latin-script names anyway. Anything else gets no codes
/// and is scored by spelling alone (see score_letters).
fn codes(dm: &DoubleMetaphone, letters: &str) -> (String, String) {
    if letters.is_empty() || !letters.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return (String::new(), String::new());
    }
    dm.encode(letters)
}

fn code_sim(a: &(String, String), b: &(String, String)) -> f64 {
    let mut best: f64 = 0.0;
    for x in [&a.0, &a.1] {
        for y in [&b.0, &b.1] {
            if !x.is_empty() && !y.is_empty() {
                best = best.max(normalized_levenshtein(x, y));
            }
        }
    }
    best
}

/// What one `candidates` call reuses across keyterms (2026-11-29): each heard window's Double
/// Metaphone codes, computed once instead of once per keyterm, and one Levenshtein row. Both
/// are pure, so every score is the same as before, bit for bit (`the_memo_changes_no_score`).
/// Measured on a 249-character dictation against the 58-keyterm list: 59,234 allocations and
/// 2.6 ms before (examples/upload_cost.rs --chain).
#[derive(Default)]
struct Memo {
    codes: std::collections::HashMap<String, (String, String)>,
    row: Vec<usize>,
}

impl Memo {
    fn codes(&mut self, dm: &DoubleMetaphone, letters: &str) -> &(String, String) {
        if !self.codes.contains_key(letters) {
            let c = codes(dm, letters);
            self.codes.insert(letters.to_string(), c);
        }
        &self.codes[letters]
    }

    /// strsim 0.11's `normalized_levenshtein`, the same arithmetic over chars, without its
    /// allocation per call.
    fn normalized_levenshtein(&mut self, a: &str, b: &str) -> f64 {
        if a.is_empty() && b.is_empty() {
            return 1.0;
        }
        let b_len = b.chars().count();
        self.row.clear();
        self.row.extend(1..b_len + 1);
        let mut result = b_len;
        let mut a_len = 0;
        for (i, ac) in a.chars().enumerate() {
            a_len = i + 1;
            result = i + 1;
            let mut distance_b = i;
            for (j, bc) in b.chars().enumerate() {
                let cost = usize::from(ac != bc);
                let distance_a = distance_b + cost;
                distance_b = self.row[j];
                result = (result + 1).min(distance_a.min(distance_b + 1));
                self.row[j] = result;
            }
        }
        1.0 - (result as f64) / (a_len.max(b_len) as f64)
    }
}

/// How alike two folded strings sound: spelling and Double Metaphone codes for Latin script,
/// spelling alone otherwise.
fn sound(dm: &DoubleMetaphone, memo: &mut Memo, a: &str, b: &str) -> f64 {
    let lev = memo.normalized_levenshtein(a, b);
    let ca = memo.codes(dm, a).clone();
    let cb = memo.codes(dm, b);
    if ca.0.is_empty() || cb.0.is_empty() { lev } else { 0.5 * lev + 0.5 * code_sim(&ca, cb) }
}

/// How alike two keyterms sound, measured as [`Keyterms::compile`] measures two listed ones for
/// [`TWIN`]: an address against an address by both halves, never an address against a name or term.
/// The key-term panel's live search uses it to show a sound-alike before a twin is added (item 644).
pub struct Likeness {
    dm: DoubleMetaphone,
    memo: Memo,
}

impl Default for Likeness {
    fn default() -> Self {
        Likeness { dm: DoubleMetaphone::new(Some(12)), memo: Memo::default() }
    }
}

impl Likeness {
    /// 0 (nothing alike) to 1 (the same letters); [`TWIN`] and above sound alike.
    pub fn score(&mut self, a: &str, b: &str) -> f64 {
        let (ea, eb) = (is_email(a), is_email(b));
        if ea != eb {
            return 0.0;
        }
        if ea {
            let (la, da) = a.split_once('@').unwrap_or((a, ""));
            let (lb, db) = b.split_once('@').unwrap_or((b, ""));
            let local = sound(&self.dm, &mut self.memo, &fold(la), &fold(lb));
            return local.min(sound(&self.dm, &mut self.memo, &fold(da), &fold(db)));
        }
        let (fa, fb) = (fold(a), fold(b));
        if fa.is_empty() || fb.is_empty() {
            return 0.0;
        }
        sound(&self.dm, &mut self.memo, &fa, &fb)
    }
}

impl Keyterms {
    pub fn compile(list: &[Keyterm]) -> Self {
        let dm = DoubleMetaphone::new(Some(12));
        let terms = list
            .iter()
            .map(|k| {
                let email = (k.kind == Kind::Email).then(|| {
                    let toks = tokenize(&k.term);
                    let mut segs = vec![String::new()];
                    let mut syms = Vec::new();
                    for t in toks {
                        match t.sym {
                            Sym::Word => segs.last_mut().unwrap().push_str(&t.norm),
                            s => {
                                syms.push(s);
                                segs.push(String::new());
                            }
                        }
                    }
                    (segs, syms)
                });
                let letters = fold(&k.term);
                Compiled { twins: Vec::new(), codes: codes(&dm, &letters), words: k.term.split(|c: char| c.is_whitespace() || c == '-').filter(|w| !w.is_empty()).count().max(1), letters, key: k.clone(), email }
            })
            .collect();
        let mut k = Keyterms { terms, dm };
        let n = k.terms.len();
        // Each address's two halves folded once, and each folded string's codes computed once
        // (Memo), instead of once per pair: the pairs are n², and the Mac's list may hold
        // 1,000 addresses.
        let halves: Vec<Option<(String, String)>> = k
            .terms
            .iter()
            .map(|t| t.email.as_ref().map(|_| {
                let (l, d) = t.key.term.split_once('@').unwrap_or((&t.key.term, ""));
                (fold(l), fold(d))
            }))
            .collect();
        let mut memo = Memo::default();
        for i in 0..n {
            for j in (i + 1)..n {
                let (a, b) = (&k.terms[i], &k.terms[j]);
                if a.letters.is_empty() || b.letters.is_empty() || (a.email.is_some() != b.email.is_some()) {
                    continue;
                }
                let s = match (&halves[i], &halves[j]) {
                    // Addresses are twins only when the part before the @ sounds alike AND the
                    // domains do: ann@example.com and bob@example.com share a domain, not a sound.
                    (Some((la, da)), Some((lb, db))) => k.sound_memo(&mut memo, la, lb).min(k.sound_memo(&mut memo, da, db)),
                    _ => k.sound_memo(&mut memo, &a.letters, &b.letters),
                };
                if s >= TWIN {
                    let (ta, tb) = (a.key.term.clone(), b.key.term.clone());
                    k.terms[i].twins.push(tb);
                    k.terms[j].twins.push(ta);
                }
            }
        }
        k
    }

    /// How alike two folded strings sound: spelling and Double Metaphone codes for Latin script,
    /// spelling alone otherwise.
    fn sound_memo(&self, memo: &mut Memo, a: &str, b: &str) -> f64 {
        sound(&self.dm, memo, a, b)
    }

    /// Pairs of keyterms that sound alike: the raw path leaves both alone.
    pub fn twins(&self) -> Vec<(String, String)> {
        let mut v = Vec::new();
        for c in &self.terms {
            for t in &c.twins {
                if c.key.term < *t {
                    v.push((c.key.term.clone(), t.clone()));
                }
            }
        }
        v
    }

    pub fn len(&self) -> usize {
        self.terms.len()
    }

    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    pub fn terms(&self) -> impl Iterator<Item = &Keyterm> {
        self.terms.iter().map(|c| &c.key)
    }

    fn score_letters(&self, c: &Compiled, heard: &str, memo: &mut Memo) -> f64 {
        if heard.is_empty() || c.letters.is_empty() {
            return 0.0;
        }
        let (h, t) = (heard.chars().count() as f64, c.letters.chars().count() as f64);
        if (h - t).abs() / t > 0.4 {
            return 0.0;
        }
        let lev = memo.normalized_levenshtein(heard, &c.letters);
        let hc = memo.codes(&self.dm, heard);
        if hc.0.is_empty() || c.codes.0.is_empty() {
            return lev; // not Latin script: spelling only
        }
        0.5 * lev + 0.5 * code_sim(hc, &c.codes)
    }

    /// Best window of `toks` for one name/term keyterm.
    fn best_word_window(&self, c: &Compiled, toks: &[Tok], text: &str, memo: &mut Memo) -> Option<Candidate> {
        let mut best: Option<Candidate> = None;
        for i in 0..toks.len() {
            let mut heard = String::new();
            let mut proper = false;
            for n in 1..=(c.words + 1).min(MAX_WORDS + 1) {
                let j = i + n - 1;
                if j >= toks.len() || toks[j].sym != Sym::Word || (n > 1 && !toks[j].adjacent) {
                    break;
                }
                heard.push_str(&toks[j].norm);
                proper |= toks[j].proper;
                let score = self.score_letters(c, &heard, memo);
                if score <= 0.0 || best.as_ref().is_some_and(|b| b.score >= score) {
                    continue;
                }
                let (start, end) = (toks[i].start, toks[j].end);
                // A split into the exact pieces is evidence only where the keyterm itself has a
                // separator there ("semantic release"), or a piece is capitalized ("Click House");
                // "ink wire" is two ordinary words as often as it is Inkwire (measured, c10).
                let signal = if n > 1 && heard == c.letters && (c.words > 1 || proper) {
                    "split"
                } else if proper {
                    "capitalized"
                } else {
                    ""
                };
                best = Some(Candidate { term: c.key.term.clone(), kind: c.key.kind, heard: text[start..end].to_string(), start, end, score, runner_up: 0.0, local: score, signal });
            }
        }
        best
    }

    /// Best email-shaped window: the same symbols in order, spoken ("dot", "at") or written.
    /// Each segment between two symbols is 1 to 3 adjacent words; the last one takes the word
    /// count that matches best, so "proton dot me before noon" ends at "me".
    /// The score weighs the two halves equally: the part before the @ (who) and the domain
    /// (where). A plain mean over segments let a shared "gmail.com" make up two thirds of every
    /// Gmail address's score, so a spoken "sam at gmail dot com" scored two contacts' Gmail addresses 0.90
    /// and 0.82 and neither won by the margin (found 2026-11-28).
    fn best_email_window(&self, c: &Compiled, toks: &[Tok], text: &str, memo: &mut Memo) -> Option<Candidate> {
        let (segs, syms) = c.email.as_ref()?;
        let sym_of = |t: &Tok| match t.sym {
            Sym::Word if t.norm == "dot" || t.norm == "period" => Some(Sym::Dot),
            Sym::Word if t.norm == "at" => Some(Sym::At),
            Sym::Word => None,
            s => Some(s),
        };
        let mut sim = |h: &str, t: &str| {
            if h == t {
                return 1.0;
            }
            let lev = memo.normalized_levenshtein(h, t);
            let hc = memo.codes(&self.dm, h).clone();
            let tc = memo.codes(&self.dm, t);
            if hc.0.is_empty() || tc.0.is_empty() { lev } else { 0.5 * lev + 0.5 * code_sim(&hc, tc) }
        };
        let at = syms.iter().position(|s| *s == Sym::At).unwrap_or(syms.len());
        let mut best: Option<Candidate> = None;
        'start: for i in 0..toks.len() {
            if toks[i].sym != Sym::Word || sym_of(&toks[i]).is_some() {
                continue;
            }
            let mut k = i;
            let (mut who, mut nwho, mut dom, mut ndom) = (0.0, 0usize, 0.0, 0usize);
            for (si, want) in segs.iter().enumerate() {
                let last = si == syms.len();
                let mut seg = String::new();
                let mut best_seg: Option<(f64, usize)> = None;
                let mut j = k;
                while j < toks.len() && sym_of(&toks[j]).is_none() && j - k < 3 && (j == k || toks[j].adjacent) {
                    seg.push_str(&toks[j].norm);
                    j += 1;
                    let s = sim(&seg, want);
                    if last {
                        if best_seg.is_none_or(|(b, _)| s > b) {
                            best_seg = Some((s, j));
                        }
                    } else {
                        best_seg = Some((s, j));
                    }
                }
                let Some((s, end)) = best_seg else { continue 'start };
                if si <= at { who += s; nwho += 1 } else { dom += s; ndom += 1 }
                k = end;
                if !last {
                    if k >= toks.len() || sym_of(&toks[k]) != Some(syms[si]) {
                        continue 'start;
                    }
                    k += 1;
                }
            }
            let score = if ndom == 0 { who / nwho as f64 } else { 0.5 * (who / nwho as f64) + 0.5 * (dom / ndom as f64) };
            let (start, end) = (toks[i].start, toks[k - 1].end);
            if best.as_ref().is_none_or(|b| score > b.score) {
                best = Some(Candidate { term: c.key.term.clone(), kind: Kind::Email, heard: text[start..end].to_string(), start, end, score, runner_up: 0.0, local: who / nwho as f64, signal: "email" });
            }
        }
        best
    }

    /// Every keyterm that was probably spoken, best first, each with its strongest rival.
    pub fn candidates(&self, text: &str, th: Thresholds) -> Vec<Candidate> {
        let toks = tokenize(text);
        let mut memo = Memo::default();
        let mut all: Vec<Candidate> = self
            .terms
            .iter()
            .filter_map(|c| if c.email.is_some() { self.best_email_window(c, &toks, text, &mut memo) } else { self.best_word_window(c, &toks, text, &mut memo) })
            .filter(|c| c.score >= th.candidate)
            .collect();
        let snapshot = all.clone();
        for c in all.iter_mut() {
            // A rival lying wholly inside this span covers less of what was said ("Nora Quinn"
            // inside "nora quinn at example dot com"), so it is not a rival; the reverse still is.
            let inside = |o: &Candidate| c.start <= o.start && o.end <= c.end && (o.start, o.end) != (c.start, c.end);
            c.runner_up = snapshot.iter().filter(|o| o.term != c.term && o.start < c.end && c.start < o.end && !inside(o)).map(|o| o.score).fold(0.0, f64::max);
        }
        all.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.start.cmp(&b.start)));
        all
    }

    /// The raw path: replace each clear winner that the transcript marks as a name or term.
    /// What the polish request lists beside `text` (the Mac's Keyterms.swift, every shell's since 2026-12-08):
    /// with `candidates_only` (DICTATION_KEYTERMS_POLISH=candidates) only what the matcher found in it; else every
    /// name and term of `list`, plus the addresses that look spoken in it.
    pub fn for_polish(&self, list: &[Keyterm], text: &str, candidates_only: bool) -> Vec<String> {
        let cands = self.candidates(text, Thresholds::default());
        let mut seen = std::collections::HashSet::new();
        let found: Vec<String> = cands.iter().map(|c| c.term.clone()).filter(|t| seen.insert(t.clone())).collect();
        if candidates_only {
            return found;
        }
        let words: Vec<String> = list.iter().filter(|k| k.kind != Kind::Email).map(|k| k.term.clone()).collect();
        let mails: Vec<String> = cands.iter().filter(|c| c.kind == Kind::Email && c.score >= c.runner_up - 0.10).map(|c| c.term.clone()).collect();
        let mut out = words.clone();
        out.extend(mails.into_iter().filter(|m| !words.contains(m)));
        out
    }

    pub fn correct(&self, text: &str, th: Thresholds) -> Correction {
        let mut chosen: Vec<Candidate> = Vec::new();
        for c in self.candidates(text, th) {
            let exact = c.heard == c.term;
            let twinned = self.terms.iter().any(|t| t.key.term == c.term && !t.twins.is_empty());
            let clear = c.score >= th.replace && c.score - c.runner_up >= th.margin && !c.signal.is_empty() && !twinned && (c.kind != Kind::Email || c.local >= th.email_local);
            if exact || !clear || chosen.iter().any(|o| o.start < c.end && c.start < o.end) {
                continue;
            }
            chosen.push(c);
        }
        chosen.sort_by_key(|c| c.start);
        let mut out = String::with_capacity(text.len());
        let mut at = 0;
        for c in &chosen {
            out.push_str(&text[at..c.start]);
            out.push_str(&c.term);
            at = c.end;
        }
        out.push_str(&text[at..]);
        Correction { text: out, replaced: chosen }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kt(list: &[(&str, Kind)]) -> Keyterms {
        Keyterms::compile(&list.iter().map(|(t, k)| Keyterm { term: t.to_string(), kind: *k }).collect::<Vec<_>>())
    }

    #[test]
    fn parse_reports_every_problem() {
        let e = parse("schema = 1\n[[keyterm]]\nterm = \"\"\n[[keyterm]]\nterm = \"a@example.com\"\n[[keyterm]]\nterm = \"x\"\nkind = \"email\"\n").unwrap_err();
        assert_eq!(e.len(), 3, "{e:?}");
        assert!(parse("schema = 1\n[[keyterm]]\nterm = \"Inkwire\"\n[[keyterm]]\nterm = \"a.b@example.org\"\nkind = \"email\"\n").is_ok());
        assert!(parse("schema = 1\n[[keyterm]]\nterm = \"x\"\nsounds = 1\n").is_err(), "unknown keys are refused");
    }

    #[test]
    fn the_cap_counts_common_and_own_together() {
        let many = |n: usize, p: &str| (p.to_string(), (0..n).map(|i| Keyterm { term: format!("{p}{i}"), kind: Kind::Term }).collect::<Vec<_>>());
        assert!(union(&[many(160, "common"), many(140, "own")]).is_ok());
        let e = union(&[many(160, "common"), many(141, "own")]).unwrap_err();
        assert!(e[0].contains("301 names and terms, more than the cap of 300"), "{e:?}");
        let mails = ("email".to_string(), (0..300).map(|i| Keyterm { term: format!("p{i}@example.com"), kind: Kind::Email }).collect::<Vec<_>>());
        assert!(union(&[many(300, "own"), mails]).is_ok(), "emails have their own cap");
        let (list, warn) = union(&[("own".into(), vec![Keyterm { term: "Acme Labs".into(), kind: Kind::Term }]), ("contacts".into(), vec![Keyterm { term: "AcmeLabs".into(), kind: Kind::Name }])]).unwrap();
        assert_eq!((list.len(), list[0].term.as_str()), (1, "Acme Labs"));
        assert!(warn[0].contains("the first is kept"), "{warn:?}");
    }

    #[test]
    fn fold_drops_marks_and_punctuation() {
        assert_eq!(fold("Szymański"), "szymanski");
        assert_eq!(fold("O'Sullivan"), "osullivan");
        assert_eq!(fold("Øvrebø"), "ovrebo");
    }

    #[test]
    fn split_compound_and_capitalized_name_are_replaced() {
        let k = kt(&[("ClickHouse", Kind::Term), ("Tailscale", Kind::Term), ("Robin Fixture", Kind::Name)]);
        let c = k.correct("Store it in Click House and reach it over tail scale, then ask Robyn Fixture.", Thresholds::default());
        assert_eq!(c.text, "Store it in ClickHouse and reach it over tail scale, then ask Robin Fixture.", "lowercase 'tail scale' is left for the model");
    }

    #[test]
    fn lowercase_common_words_are_left_alone() {
        let k = kt(&[("Inkwire", Kind::Term), ("Brotli", Kind::Term), ("Restate", Kind::Term)]);
        let t = "I made an inquiry, it was broadly fine. Let me restate my point.";
        assert_eq!(k.correct(t, Thresholds::default()).text, t);
        // ...but they are candidates, so the polish model can decide from the meaning.
        let names: Vec<String> = k.candidates(t, Thresholds::default()).into_iter().map(|c| c.term).collect();
        assert!(names.contains(&"Brotli".to_string()) && names.contains(&"Inkwire".to_string()), "{names:?}");
    }

    #[test]
    fn spoken_and_written_emails() {
        let k = kt(&[("robin.f@example.org", Kind::Email)]);
        assert_eq!(k.correct("Her email is Robyn dot F at Example dot org.", Thresholds::default()).text, "Her email is robin.f@example.org.");
        assert_eq!(k.correct("Her email is Robyn.F@Example.org.", Thresholds::default()).text, "Her email is robin.f@example.org.");
        let none = "We met at the cafe and had a dot of cream.";
        assert_eq!(k.correct(none, Thresholds::default()).text, none);
    }

    #[test]
    fn a_closed_compound_split_in_lowercase_is_left_alone() {
        let k = kt(&[("Inkwire", Kind::Term), ("semantic-release", Kind::Term)]);
        let t = "The ink wire on the printer snapped.";
        assert_eq!(k.correct(t, Thresholds::default()).text, t);
        assert_eq!(k.correct("We ship with semantic release.", Thresholds::default()).text, "We ship with semantic-release.");
        let e = kt(&[("rhys.llewellyn@example.net", Kind::Email)]);
        assert_eq!(e.correct("Send it to Reese dot Llewellyn at Example dot net before noon.", Thresholds::default()).text, "Send it to rhys.llewellyn@example.net before noon.");
    }

    #[test]
    fn twins_are_never_chosen_between_on_the_raw_path() {
        let k = kt(&[("Siobhan Nguyen", Kind::Name), ("Siobhan Wynne", Kind::Name)]);
        assert_eq!(k.twins(), vec![("Siobhan Nguyen".to_string(), "Siobhan Wynne".to_string())]);
        let t = "Tell Siobhan Wyn the build is ready.";
        assert_eq!(k.correct(t, Thresholds::default()).text, t);
        assert_eq!(k.candidates(t, Thresholds::default()).len(), 2, "both go to the model");
    }

    #[test]
    fn other_scripts_never_panic_and_match_by_spelling() {
        let k = kt(&[("~/.claude.", Kind::Term), ("沈阳", Kind::Term), ("Inkwire", Kind::Term)]);
        for t in ["We talked about ایک چه کتاب today.", "我们明天去沈阳开会，Inkwire 很好用。", "Ελληνικά και Русский текст", "emoji 🎉 and ﬁ ligature"] {
            let _ = k.candidates(t, Thresholds::default());
            let _ = k.correct(t, Thresholds::default());
        }
        // A Chinese run has no spaces, so it is one word here: a Chinese keyterm is matched only
        // as a whole word. Chinese keyterms reach the polish model through the full list.
        assert!(k.candidates("去 沈阳 开会", Thresholds::default()).iter().any(|c| c.term == "沈阳"));
    }

    #[test]
    fn a_shared_domain_does_not_drown_the_local_part() {
        let k = kt(&[("aselin@example.com", Kind::Email), ("noraquinn@example.com", Kind::Email), ("petelong1218@example.com", Kind::Email), ("Nora Quinn", Kind::Name)]);
        let th = Thresholds::default();
        // "selina" sounds as close to aselin as "Jordan" does to "Jordyn": the raw
        // path cannot tell them apart, so it leaves both, and the polish model (shown aselin@ as
        // the span's only address) decides from context.
        let c = k.candidates("send it to selina@example.com please", th);
        assert_eq!(c[0].term, "aselin@example.com");
        assert!(c[0].score - c[0].runner_up >= th.margin && c[0].local < th.email_local);
        assert_eq!(k.correct("send it to selina@example.com please", th).text, "send it to selina@example.com please");
        assert_eq!(k.correct("send it to a selin at example dot com", th).text, "send it to aselin@example.com");
        assert_eq!(k.correct("write to nora quinn at example dot com", th).text, "write to noraquinn@example.com");
        assert_eq!(k.correct("my address is bob@example.com", th).text, "my address is bob@example.com");
    }

    #[test]
    fn the_memo_changes_no_score() {
        // Its Levenshtein against strsim's, bit for bit, on every pair of a mixed word list
        // (empty, equal, Unicode, CJK, long), its row reused across calls of every length.
        let words = ["", "a", "kitten", "sitting", "inkwire", "inkwiire", "clickhouse", "click", "robin", "robyn", "沈阳", "沈阳市", "çava", "cava", "ﬁx", "semanticrelease", "semanticrelase", "zzzzzzzzzzzzzzzzzzzzzzzzzzzz"];
        let mut m = Memo::default();
        for a in words {
            for b in words {
                assert_eq!(m.normalized_levenshtein(a, b).to_bits(), normalized_levenshtein(a, b).to_bits(), "{a:?} {b:?}");
            }
        }
        let dm = DoubleMetaphone::new(Some(12));
        for w in words {
            assert_eq!(m.codes(&dm, w), &codes(&dm, w));
            assert_eq!(m.codes(&dm, w), &codes(&dm, w), "a second look-up is the cached one");
        }
    }

    #[test]
    fn email_twins_need_alike_local_parts_and_domains() {
        let k = kt(&[("ann@example.com", Kind::Email), ("bob@example.com", Kind::Email), ("rowan@example.org", Kind::Email), ("rowans@example.org", Kind::Email)]);
        assert_eq!(k.twins(), vec![("rowan@example.org".to_string(), "rowans@example.org".to_string())]);
    }

    #[test]
    fn render_keeps_the_header_and_round_trips() {
        let text = "# my list\n# second line\nschema = 1\n[[keyterm]]\nterm = \"Inkwire\"\n";
        let list = vec![Keyterm { term: "Inkwire".into(), kind: Kind::Term }, Keyterm { term: "Robin Fixture".into(), kind: guess_kind("Robin Fixture") }];
        let out = render(&header_of(text), &list);
        assert!(out.starts_with("# my list\n# second line\nschema = 1\n"), "{out}");
        assert_eq!(parse(&out).unwrap(), list);
        assert_eq!(guess_kind("a@example.net"), Kind::Email);
        assert_eq!(guess_kind("ClickHouse"), Kind::Term);
        assert!(same_term("Acme Labs", "acmelabs"));
    }

    #[test]
    fn sentence_initial_capital_is_not_a_signal() {
        let k = kt(&[("Karabiner", Kind::Term)]);
        let t = "Carabiner turns the button into a key.";
        assert_eq!(k.correct(t, Thresholds::default()).text, t);
        assert_eq!(k.correct("I set up Carabiner today.", Thresholds::default()).text, "I set up Karabiner today.");
    }
}
