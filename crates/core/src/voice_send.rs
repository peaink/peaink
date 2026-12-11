//! Voice-send's rules (VoiceSend.swift): a mic-started dictation whose LAST sentence is a
//! thank-you, outside quotations, is followed by Return; a closing clause that is pure courtesy is
//! scrubbed, one that carries content is kept whole. Pinned by `tool/test-voice-send.sh` through
//! `--probe-voice-send-match`. The specification is the Swift header (and the voice-send spoke);
//! this is a port, character offsets and all.
//!
//! One difference of representation, not of rule: Swift walks grapheme clusters, this walks
//! Unicode scalars. Every rule here looks at one character at a time (an ending, a separator, a
//! quote, an emoji) and both copies are cut at the same offsets, so the results agree except
//! inside a multi-scalar grapheme at the very end of a text (an emoji sequence), which counts as
//! trailing noise here scalar by scalar.

use crate::unicode_props::is_word;

const SENTENCE_END: [char; 7] = ['.', '!', '?', '。', '！', '？', '\n'];
const CLAUSE_SEP: [char; 7] = [',', ';', ':', '，', '；', '：', '、'];
const QUOTE_PAIRS: [(char, char); 7] = [('"', '"'), ('“', '”'), ('‘', '’'), ('「', '」'), ('『', '』'), ('«', '»'), ('„', '“')];
const COURTESY_BEFORE: &[&str] = &[
    "please", "and", "so", "ok", "okay", "oh", "also", "again", "many", "a", "big", "very", "yes", "yeah", "alright", "all", "right", "great", "perfect", "cool", "good", "nice", "awesome", "anyway",
    "anyways", "well", "as", "always", "in", "advance", "好的", "好", "嗯", "那", "那就", "先", "非常", "真的", "太",
];
const COURTESY_TAIL_MAX_WORDS: usize = 4;
const COURTESY_TAIL_MAX_CJK: usize = 4;

/// The thank-you forms, in the Swift's order: `\bthank(s| you| u| ya| yous?)?\b`, `\bthx\b` and
/// `谢谢|多谢|感谢|谢啦|谢了|唔该`. Matched by hand since 2026-11-30 (they were three `regex::Regex`, which
/// linked the regex crate and all its Unicode tables into the binary for these and four property
/// lookups); `tests::forms_match_the_regex_crate` holds them to the regex crate's answers.
enum Form {
    /// A stem between word boundaries, then the first of these endings (tried in this order, as
    /// the regex's leftmost-first alternation and greedy `?` try them) followed by a boundary.
    Word(&'static str, &'static [&'static str]),
    /// The first of these literals.
    Literal(&'static [&'static str]),
}

const FORMS: [Form; 3] = [Form::Word("thank", &["s", " you", " u", " ya", " yous", " you", ""]), Form::Word("thx", &[""]), Form::Literal(&["谢谢", "多谢", "感谢", "谢啦", "谢了", "唔该"])];

/// The regex crate's Unicode `\b` at byte `i` of `s`: a word character on one side only.
fn boundary(s: &str, i: usize) -> bool {
    s[..i].chars().next_back().is_some_and(is_word) != s[i..].chars().next().is_some_and(is_word)
}

/// The end of `form`'s match starting at byte `p`, if one starts there.
fn match_at(form: &Form, s: &str, p: usize) -> Option<usize> {
    let rest = &s[p..];
    match form {
        Form::Word(stem, endings) => {
            if !rest.starts_with(stem) || !boundary(s, p) {
                return None;
            }
            let q = p + stem.len();
            endings.iter().find_map(|e| (s[q..].starts_with(e) && boundary(s, q + e.len())).then_some(q + e.len()))
        }
        Form::Literal(words) => words.iter().find_map(|w| rest.starts_with(w).then_some(p + w.len())),
    }
}

/// Every match of `form` in `s` as byte ranges, leftmost first and non-overlapping (`find_iter`).
/// A match can only start where the stem or a literal's first byte does, so the scan jumps
/// from one such place to the next (memchr, as the regex crate's prefilters did) instead of
/// trying every character.
fn find_iter(form: &Form, s: &str) -> Vec<(usize, usize)> {
    let next = |p: usize| match form {
        Form::Word(stem, _) => memchr::memmem::find(&s.as_bytes()[p..], stem.as_bytes()),
        // the literals' first bytes (UTF-8 lead bytes, so always character boundaries): 谢 E8,
        // 多 and 唔 E5, 感 E6 (tests::literal_lead_bytes)
        Form::Literal(_) => memchr::memchr3(0xE5, 0xE6, 0xE8, &s.as_bytes()[p..]),
    }
    .map(|i| p + i);
    let (mut out, mut p) = (Vec::new(), 0);
    while let Some(q) = next(p) {
        match match_at(form, s, q) {
            Some(e) => {
                out.push((q, e));
                p = e;
            }
            None => p = q + s[q..].chars().next().map_or(1, char::len_utf8),
        }
    }
    out
}

/// `^thanks to\b`: the end of "thanks to" when `rest` starts with it as whole words.
/// "thanks to <cause>" is not gratitude unless it is thanks to a person or group: the Swift's
/// negative lookahead, checked by hand after this in `causal_thanks_to`.
fn thanks_to(rest: &str) -> Option<usize> {
    const T: &str = "thanks to";
    (rest.starts_with(T) && boundary(rest, T.len())).then_some(T.len())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    /// The thank-you form that matched, lowercased.
    pub phrase: String,
    /// The text to deliver with the closing courtesy removed (plus one trailing space when not
    /// empty), or None when the closing clause carries content and the text is kept whole.
    pub scrubbed: Option<String>,
    /// What scrubbing removes (for the log), or "" when kept.
    pub removed: String,
}

fn masked(text: &str) -> (Vec<char>, Vec<char>) {
    let orig: Vec<char> = text.chars().collect();
    let mut m = Vec::with_capacity(orig.len());
    let mut closer: Option<char> = None;
    for &c in &orig {
        if let Some(close) = closer {
            m.push('x');
            if c == close {
                closer = None;
            }
            continue;
        }
        if let Some(&(_, close)) = QUOTE_PAIRS.iter().find(|(o, _)| *o == c) {
            closer = Some(close);
            m.push('x');
            continue;
        }
        let mut low = c.to_lowercase();
        m.push(match (low.next(), low.next()) {
            (Some(l), None) => l,
            _ => c,
        });
    }
    (orig, m)
}

/// Emoji with the default emoji presentation, and the joiners and selectors of a sequence.
fn is_emoji(c: char) -> bool {
    let v = c as u32;
    matches!(v, 0x1F300..=0x1F64F | 0x1F680..=0x1F6FF | 0x1F900..=0x1F9FF | 0x1FA70..=0x1FAFF | 0x1F1E6..=0x1F1FF | 0xFE0F | 0x200D | 0x20E3 | 0xE0020..=0xE007F)
        || matches!(v, 0x231A | 0x231B | 0x23E9..=0x23EC | 0x23F0 | 0x23F3 | 0x25FD | 0x25FE | 0x2614 | 0x2615 | 0x2648..=0x2653 | 0x267F | 0x2693 | 0x26A1 | 0x26AA | 0x26AB | 0x26BD | 0x26BE | 0x26C4 | 0x26C5 | 0x26CE | 0x26D4 | 0x26EA | 0x26F2 | 0x26F3 | 0x26F5 | 0x26FA | 0x26FD | 0x2705 | 0x270A | 0x270B | 0x2728 | 0x274C | 0x274E | 0x2753..=0x2755 | 0x2757 | 0x2795..=0x2797 | 0x27B0 | 0x27BF | 0x2B1B | 0x2B1C | 0x2B50 | 0x2B55)
}

fn trailing_noise(c: char) -> bool {
    c.is_whitespace() || SENTENCE_END.contains(&c) || is_emoji(c)
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x3400..=0x9FFF | 0x3000..=0x303F)
}

/// Unicode punctuation (general category P), as Swift's Character.isPunctuation: the ASCII ones and
/// the punctuation blocks a dictation can hold.
fn is_punct(c: char) -> bool {
    if c.is_ascii() {
        return "!\"#%&'()*,-./:;?@[\\]_{}".contains(c);
    }
    matches!(c as u32, 0xA1 | 0xA7 | 0xAB | 0xB6 | 0xB7 | 0xBB | 0xBF | 0x2010..=0x2027 | 0x2030..=0x205E | 0x3001..=0x3003 | 0x3008..=0x3011 | 0x3014..=0x301F | 0x30FB | 0xFF01..=0xFF03 | 0xFF05..=0xFF0A | 0xFF0C..=0xFF0F | 0xFF1A | 0xFF1B | 0xFF1F | 0xFF20 | 0xFF3B..=0xFF3D | 0xFF3F | 0xFF5B | 0xFF5D | 0xFF5F..=0xFF65)
}

fn words(chars: &[char]) -> Vec<String> {
    let s: String = chars.iter().collect();
    s.split(|c: char| c.is_whitespace() || CLAUSE_SEP.contains(&c) || is_punct(c)).filter(|w| !w.is_empty()).map(String::from).collect()
}

fn courtesy_before(chars: &[char]) -> bool {
    words(chars).iter().all(|w| COURTESY_BEFORE.contains(&w.as_str()))
}

fn courtesy_tail(chars: &[char]) -> bool {
    let w = words(chars);
    let cjk = w.concat().chars().filter(|c| is_cjk(*c)).count();
    if cjk > 0 {
        return cjk <= COURTESY_TAIL_MAX_CJK && w.iter().filter(|x| !x.chars().any(is_cjk)).count() <= 1;
    }
    w.len() <= COURTESY_TAIL_MAX_WORDS
}

/// "thanks to …" where … is not a person or group: causal, not gratitude.
fn causal_thanks_to(rest: &str) -> bool {
    let Some(end) = thanks_to(rest) else { return false };
    let after = &rest[end..];
    let person = ["you", "all", "everyone", "everybody", "both", "y'all", "the team"].iter().any(|p| {
        after.strip_prefix(' ').and_then(|a| a.strip_prefix(p)).is_some_and(|tail| tail.chars().next().is_none_or(|c| !(c.is_alphanumeric() || c == '_')))
    });
    !person
}

/// The closing-thanks analysis of one transcript, or None when its final sentence (outside
/// quotations) holds no thank-you.
pub fn find(text: &str) -> Option<Match> {
    let (orig, m) = masked(text);
    let mut s_end = m.len();
    while s_end > 0 && trailing_noise(m[s_end - 1]) {
        s_end -= 1;
    }
    if s_end == 0 {
        return None;
    }
    let mut s_start = s_end;
    while s_start > 0 && !SENTENCE_END.contains(&m[s_start - 1]) {
        s_start -= 1;
    }
    let sentence: String = m[s_start..s_end].iter().collect();
    let char_at = |byte: usize| sentence[..byte].chars().count();
    let mut hit: Option<(String, usize, usize)> = None;
    for form in &FORMS {
        for (start, end) in find_iter(form, &sentence) {
            let phrase = sentence[start..end].to_string();
            if phrase == "thanks" && causal_thanks_to(&sentence[start..]) {
                continue;
            }
            let (from, to) = (s_start + char_at(start), s_start + char_at(end));
            if hit.as_ref().is_none_or(|h| from > h.1) {
                hit = Some((phrase, from, to));
            }
        }
    }
    let (phrase, from, to) = hit?;
    let mut c_start = from;
    while c_start > s_start && !CLAUSE_SEP.contains(&m[c_start - 1]) {
        c_start -= 1;
    }
    if !courtesy_before(&m[c_start..from]) || !courtesy_tail(&m[to..s_end]) {
        return Some(Match { phrase, scrubbed: None, removed: String::new() });
    }
    let mut kept: Vec<char>;
    if c_start == s_start {
        kept = orig[..s_start].to_vec();
        while kept.last().is_some_and(|c| c.is_whitespace()) {
            kept.pop();
        }
    } else {
        kept = orig[..c_start].to_vec();
        while kept.last().is_some_and(|c| c.is_whitespace() || CLAUSE_SEP.contains(c)) {
            kept.pop();
        }
        if let Some(&stop) = orig[s_end..].iter().find(|c| SENTENCE_END.contains(c) && **c != '\n') {
            kept.push(stop);
        }
    }
    let removed: String = orig[kept.len().min(orig.len())..].iter().collect::<String>().trim().to_string();
    if !kept.is_empty() {
        kept.push(' ');
    }
    Some(Match { phrase, scrubbed: Some(kept.into_iter().collect()), removed })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Off,
    Shadow,
    Live,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    None(&'static str),
    WouldSend(Match),
}

/// What to do with one delivered dictation. Pure; the caller acts.
pub fn verdict(mode: Mode, mic_triggered: bool, text: &str) -> Verdict {
    if mode == Mode::Off {
        return Verdict::None("mode off");
    }
    if !mic_triggered {
        return Verdict::None("not started with the mic button");
    }
    match find(text) {
        Some(m) => Verdict::WouldSend(m),
        None => Verdict::None("no closing thank-you"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hand matchers give the regex crate's answers (the patterns the shell used until
    /// 2026-11-30) on 40,000 texts built from the pieces that move a word boundary: the forms,
    /// their endings run together, CJK on either side, marks, digits, underscores, punctuation.
    #[test]
    fn literal_lead_bytes() {
        let Form::Literal(words) = &FORMS[2] else { panic!("the third form is the literals") };
        assert!(words.iter().all(|w| [0xE5, 0xE6, 0xE8].contains(&w.as_bytes()[0])), "find_iter's memchr3 must list every literal's first byte");
    }

    #[test]
    fn forms_match_the_regex_crate() {
        let res: Vec<regex::Regex> = [r"\bthank(s| you| u| ya| yous?)?\b", r"\bthx\b", r"谢谢|多谢|感谢|谢啦|谢了|唔该"].iter().map(|p| regex::Regex::new(p).unwrap()).collect();
        let to = regex::Regex::new(r"^thanks to\b").unwrap();
        let pieces = ["thank", "thanks", "thank you", "thank yous", "thank u", "thank ya", "thx", "thanks to", " to", "you", "yous", "u", "ya", "s", " ", "  ", "谢谢", "多谢", "感谢", "谢啦", "谢了", "唔该", "谢", "了", "唔", "该", "说", "a", "_", "1", "é", "\u{301}", "\u{200D}", "!", ".", "，", "'", "-", "x", "ok", "\n", "😀", "²"];
        let mut seed: u64 = 0x5EED_2026_1130;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 33) as usize) % n
        };
        let mut texts: Vec<String> = pieces.iter().map(|p| p.to_string()).collect();
        for _ in 0..40_000 {
            let k = 1 + next(7);
            texts.push((0..k).map(|_| pieces[next(pieces.len())]).collect());
        }
        let mut hits = 0;
        for t in &texts {
            for (form, re) in FORMS.iter().zip(&res) {
                let want: Vec<(usize, usize)> = re.find_iter(t).map(|m| (m.start(), m.end())).collect();
                assert_eq!(find_iter(form, t), want, "{t:?} against {}", re.as_str());
                hits += want.len();
            }
            assert_eq!(thanks_to(t), to.find(t).map(|m| m.end()), "{t:?} against ^thanks to\\b");
        }
        assert!(hits > 10_000, "the corpus exercises the matchers ({hits} matches)");
    }

    fn scrub(t: &str) -> Option<String> {
        find(t).and_then(|m| m.scrubbed)
    }

    #[test]
    fn closing_thanks() {
        assert_eq!(scrub("Please rerun the tests and push. Thank you.").as_deref(), Some("Please rerun the tests and push. "));
        assert_eq!(scrub("Checked it, it works, thanks.").as_deref(), Some("Checked it, it works. "));
        assert_eq!(scrub("收到，多谢！").as_deref(), Some("收到！ "));
        assert!(find("It works now thanks to the new driver.").is_none());
        assert_eq!(find("It only worked thanks to you.").map(|m| m.scrubbed), Some(None));
        assert!(find("The sign on the door said \"Thank you.\"").is_none());
        assert_eq!(scrub("Thank you.").as_deref(), Some(""));
    }
}
