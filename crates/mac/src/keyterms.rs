//! Contextual biasing on this Mac (Keyterms.swift): the person's keyterm files, parsed and kept until a
//! file changes (dictation-core `kept`), compiled while in use (`kept::compiled`, let go when idle), what the polish request lists for a text,
//! the raw path's clear-winner correction, the "add keyterm" suggestions, and the hit ledger.

use dictation_core::keyterms::{Keyterm, Keyterms, Kind, Thresholds};
use std::sync::{Arc, Mutex};

static KEPT: Mutex<dictation_core::kept::Kept<Vec<Keyterm>>> = Mutex::new(dictation_core::kept::Kept::new());
/// The compiled matcher, only while a dictation uses it and COMPILED_IDLE after (memory first, 2026-12-02: kept for
/// the bridge's life it held about 450 KB for 90 keyterms); the parsed list above stays until a file changes.
static COMPILED: dictation_core::kept::Compiled<Vec<Keyterm>, Keyterms> = dictation_core::idle_drop::IdleDrop::new(dictation_core::kept::COMPILED_IDLE);

/// The list: the built-in keyterms, then this Mac's three files (common, own, contacts), or the
/// files' errors. A settings reload calls this alone.
pub fn list_kept() -> Result<Arc<Vec<Keyterm>>, Vec<String>> {
    let r = crate::config::resolved(dictation_core::layers::Kind::Keyterms);
    let say = |l: &str| crate::config::report(&format!("[keyterms] *** {l} ***"));
    let (v, e) = dictation_core::layers::kept_load(&KEPT, &r, &crate::config::get().config_dir, &say, || dictation_core::layers::keyterms(&r).map(|(l, _)| l));
    match (v, e) {
        (Some(v), Some(e)) => {
            say(&format!("{} -- keeping the last good list", e.join("; ")));
            Ok(v)
        }
        (Some(v), None) => Ok(v),
        (None, e) => Err(e.unwrap_or_default()),
    }
}

/// The list and its compiled matcher.
type Compiled = (Arc<Vec<Keyterm>>, Arc<Keyterms>);

/// The list and its compiled matcher (the matcher is let go when idle).
pub fn compiled() -> Result<Compiled, Vec<String>> {
    let l = list_kept()?;
    let k = dictation_core::kept::compiled(&COMPILED, &l, |l| Keyterms::compile(l));
    Ok((l, k))
}

/// What the polish request lists for `text` (dictation-core `Keyterms::for_polish`; DICTATION_KEYTERMS_POLISH=candidates
/// lists only what the matcher found).
pub fn for_polish(text: &str) -> Vec<String> {
    let Ok((list, k)) = compiled() else { return Vec::new() };
    k.for_polish(&list, text, dictation_core::env::var("DICTATION_KEYTERMS_POLISH").as_deref() == Ok("candidates"))
}

/// The raw path (no model): clear winners only. Logs the keyterms written and the scores, never
/// the text.
pub fn corrected(text: &str, id: &str, log: &dyn Fn(&str)) -> String {
    if text.is_empty() {
        return text.into();
    }
    match compiled() {
        Err(e) => {
            log(&format!("[keyterms] id={id}: not applied: {}", e.iter().take(2).cloned().collect::<Vec<_>>().join("; ")));
            text.into()
        }
        Ok(kept) => {
            let c = kept.1.correct(text, Thresholds::default());
            if !c.replaced.is_empty() {
                let what: Vec<String> = c.replaced.iter().map(|h| format!("{} ({:.2}, {})", h.term, h.score, h.signal)).collect();
                log(&format!("[keyterms] id={id}: {} replacement(s): {}", c.replaced.len(), what.join(", ")));
            }
            c.text
        }
    }
}

/// Letters and digits only, lowercased, diacritics removed: two spellings of one keyterm compare equal.
pub fn fold(s: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    s.nfkd().filter(|c| !unicode_normalization::char::is_combining_mark(*c)).flat_map(char::to_lowercase).filter(|c| c.is_alphanumeric()).collect()
}

/// Every keyterm with its kind and file, in merge order (for stats).
pub fn list() -> Vec<(String, String, String)> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    // The layers as the app reads them (a host overlay's [keyterms] table, never its other tables);
    // a broken layer lists nothing, as the app then keeps its last good list.
    let lists = dictation_core::layers::keyterm_lists(&crate::config::resolved(dictation_core::layers::Kind::Keyterms), false).map(|(l, _)| l).unwrap_or_default();
    for (origin, l) in lists {
        let file = std::path::Path::new(&origin).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(origin.clone());
        for k in l {
            if seen.insert(fold(&k.term)) {
                let kind = match k.kind { Kind::Name => "name", Kind::Email => "email", Kind::Term => "term" };
                out.push((k.term, kind.to_string(), file.clone()));
            }
        }
    }
    out
}

/// Records every keyterm the delivered text holds, written exactly as listed.
pub fn record_hits(delivered: &str) {
    if delivered.is_empty() {
        return;
    }
    let keys: Vec<String> = list().into_iter().map(|(t, ..)| t).filter(|t| delivered.contains(t.as_str())).collect();
    crate::spelling_tools::record_hits(&keys, &crate::config::get().keyterm_hits_file(), None);
}

/// `dictation keyterms stats [--json]`.
pub fn stats(json: bool) -> i32 {
    let l = crate::spelling_tools::load_ledger(&crate::config::get().keyterm_hits_file(), None);
    let rows = list().into_iter().map(|(t, kind, file)| {
        let e = l.hits.get(&t).cloned().unwrap_or_default();
        (t, e.count, e.last, format!("{kind} · {file}"))
    }).collect();
    crate::spelling_tools::print_stats(rows, &l.since, "keyterms", json);
    0
}

/// The pill's "Add keyterm" offers (Keyterms.swift keytermSuggestions): addresses, then runs of up
/// to three capitalized words not at a sentence's start, that no keyterm list holds yet; at most 8.
pub fn suggestions(text: &str) -> Vec<String> {
    let have: std::collections::HashSet<String> = list().into_iter().map(|(t, ..)| fold(&t)).collect();
    let mut out: Vec<String> = Vec::new();
    let mut offer = |s: &str| {
        let t = s.trim_matches(|c: char| ".,;:!?\"'()[] ".contains(c));
        if t.chars().count() < 2 || have.contains(&fold(t)) || out.iter().any(|o| fold(o) == fold(t)) {
            return;
        }
        out.push(t.to_string());
    };
    for e in emails(text) {
        offer(&e);
    }
    const COMMON: [&str; 19] = ["I", "I'm", "I'll", "I've", "OK", "Okay", "The", "A", "An", "And", "But", "So", "Yes", "No", "Hi", "Hello", "Thanks", "Thank", "Please"];
    for sentence in text.split(|c: char| ".!?\n。！？".contains(c)) {
        let words: Vec<&str> = sentence.split(' ').filter(|w| !w.is_empty()).collect();
        let capital = |w: &str| w.chars().next().is_some_and(char::is_uppercase) && !COMMON.contains(&w.trim_matches(|c: char| c.is_ascii_punctuation()));
        let mut i = 1;
        while i < words.len() {
            let mut j = i;
            while j < words.len() && j - i < 3 && capital(words[j]) {
                j += 1;
            }
            if j > i {
                offer(&words[i..j].join(" "));
                i = j;
            } else {
                i += 1;
            }
        }
    }
    out.truncate(8);
    out
}

/// `[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)+`, leftmost matches, without a regex crate.
fn emails(text: &str) -> Vec<String> {
    let b = text.as_bytes();
    let local = |c: u8| c.is_ascii_alphanumeric() || b"._%+-".contains(&c);
    let label = |c: u8| c.is_ascii_alphanumeric() || c == b'-';
    let mut out = Vec::new();
    let mut from = 0;
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'@' {
            i += 1;
            continue;
        }
        let mut s = i;
        while s > from && local(b[s - 1]) {
            s -= 1;
        }
        let mut e = i + 1;
        while e < b.len() && label(b[e]) {
            e += 1;
        }
        let mut dots = 0;
        if s < i && e > i + 1 {
            loop {
                if e + 1 < b.len() && b[e] == b'.' && label(b[e + 1]) {
                    e += 1;
                    while e < b.len() && label(b[e]) {
                        e += 1;
                    }
                    dots += 1;
                } else {
                    break;
                }
            }
        }
        if s < i && dots > 0 {
            out.push(text[s..e].to_string());
            from = e;
            i = e;
        } else {
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod suggestion_tests {
    #[test]
    fn emails_and_names() {
        assert_eq!(super::emails("write to ada.l@example.org, or bob@x"), vec!["ada.l@example.org"]);
        assert_eq!(super::emails("a@b.c then x.y@sub-1.example.net."), vec!["a@b.c", "x.y@sub-1.example.net"]);
    }
}
