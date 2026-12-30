//! Joining the transcripts of overlapping chunks of one long recording, and planning the chunks
//! (moved from the Mac's `ChunkJoin.swift`, itself ported word for word from the prototype
//! `tool/chunk-join/join.ts`, measured on a 5 h 16 min interview: 16 seams, all high
//! confidence, 0 words duplicated or dropped). ChatGPT's transcribe takes at most 1,400 s of
//! audio a request, so a longer recording is cut into chunks of at most 1,200 s overlapping by
//! 30 s, each transcribed alone, and joined here: deterministic, no model, no timestamps.
//!
//! Per seam between chunk A and chunk B, with overlap o = A.end - B.start:
//!   1. A's tail and B's head covering the overlap (o * 1.5 + 10 s at each chunk's own word
//!      rate) are normalised to word lists: NFKD, marks and case removed, punctuation
//!      stripped, fillers dropped, one token per CJK character.
//!   2. Smith-Waterman local alignment (match +2, mismatch -1, gap -1).
//!   3. The splice is the matched word nearest the middle of the aligned stretch, preferring
//!      one inside a run of 3 matches: A is kept up to and including it, B from the word after.
//!   4. Low confidence (no match, longest run under 4, fewer than 6 matched, or the two word-rate
//!      estimates of the splice time disagreeing by more than o + 15 s) KEEPS BOTH halves: it may
//!      duplicate the overlap, never drops a word.
//!
//! The text is rebuilt from slices of the original strings; a space is put back at a seam only
//! between two non-CJK characters. Pinned by the Mac's `tool/test-chunk-join.sh`.

use crate::custom_spelling::is_cjk;
use serde::Serialize;
use unicode_normalization::char::is_combining_mark;
use unicode_normalization::UnicodeNormalization;

#[derive(Debug, Clone, PartialEq)]
pub struct Chunk {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

/// One seam's report, as the Swift encoded it (keys sorted, absent optionals left out).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Seam {
    pub coverage: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drift_s: Option<f64>,
    pub identity: f64,
    /// cut | high | medium | fallback
    pub label: &'static str,
    pub matched: usize,
    pub overlap_s: f64,
    pub run: usize,
    pub seam: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub splice_word: Option<String>,
}

const FILLERS: [&str; 10] = ["um", "uh", "umm", "uhm", "hmm", "mm", "mhm", "er", "erm", "ah"];

/// A token's normalised words: often one, none for punctuation or a filler, several for
/// "re-run" or "and/or".
pub fn normalize(raw: &str) -> Vec<String> {
    let folded: String = raw.nfkd().filter(|c| !is_combining_mark(*c)).collect();
    let s = folded.to_lowercase().replace(['\u{2019}', '\u{2018}'], "'");
    let mut out = Vec::new();
    for piece in s.split(|c: char| "-\u{2013}\u{2014}/\u{2026}+&".contains(c)) {
        let w: String = piece.chars().filter(|c| c.is_alphabetic() || c.is_numeric() || *c == '\'').collect();
        let w = w.trim_matches('\'');
        if !w.is_empty() && !FILLERS.contains(&w) {
            out.push(w.to_string());
        }
    }
    out
}

struct Token {
    start: usize,
    end: usize,
    norm: Vec<String>,
}

/// Whitespace separates tokens; every CJK character is a token of its own. Byte ranges.
fn tokens(text: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut it = text.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        if c.is_whitespace() {
            continue;
        }
        if is_cjk(c) {
            let end = i + c.len_utf8();
            out.push(Token { start: i, end, norm: normalize(&text[i..end]) });
            continue;
        }
        let mut end = i + c.len_utf8();
        while let Some(&(j, d)) = it.peek() {
            if d.is_whitespace() || is_cjk(d) {
                break;
            }
            end = j + d.len_utf8();
            it.next();
        }
        out.push(Token { start: i, end, norm: normalize(&text[i..end]) });
    }
    out
}

/// One aligned column: the words' indices (None: a gap) and whether they match.
#[derive(Debug, Clone, Copy)]
struct Col {
    i: Option<usize>,
    j: Option<usize>,
    m: bool,
}

fn smith_waterman(a: &[String], b: &[String]) -> Vec<Col> {
    let (n, m) = (a.len(), b.len());
    if n == 0 || m == 0 {
        return Vec::new();
    }
    let w = m + 1;
    let mut h = vec![0i32; (n + 1) * w];
    let mut bt = vec![0u8; (n + 1) * w];
    let (mut best, mut bi, mut bj) = (0i32, 0usize, 0usize);
    for i in 1..=n {
        for j in 1..=m {
            let d = h[(i - 1) * w + j - 1] + if a[i - 1] == b[j - 1] { 2 } else { -1 };
            let u = h[(i - 1) * w + j] - 1;
            let l = h[i * w + j - 1] - 1;
            let (mut v, mut k) = (0i32, 0u8);
            if d > v {
                v = d;
                k = 1;
            }
            if u > v {
                v = u;
                k = 2;
            }
            if l > v {
                v = l;
                k = 3;
            }
            h[i * w + j] = v;
            bt[i * w + j] = k;
            if v > best {
                best = v;
                bi = i;
                bj = j;
            }
        }
    }
    let mut cols = Vec::new();
    let (mut i, mut j) = (bi, bj);
    while i > 0 && j > 0 && h[i * w + j] > 0 {
        match bt[i * w + j] {
            1 => {
                cols.push(Col { i: Some(i - 1), j: Some(j - 1), m: a[i - 1] == b[j - 1] });
                i -= 1;
                j -= 1;
            }
            2 => {
                cols.push(Col { i: Some(i - 1), j: None, m: false });
                i -= 1;
            }
            3 => {
                cols.push(Col { i: None, j: Some(j - 1), m: false });
                j -= 1;
            }
            _ => i = 0,
        }
    }
    cols.reverse();
    cols
}

fn round_to(x: f64, scale: f64) -> f64 {
    (x * scale).round() / scale
}

/// Joins `chunks` (in start order) into one text, with a report per seam.
pub fn join(chunks: &[Chunk]) -> (String, Vec<Seam>) {
    let Some(first) = chunks.first() else { return (String::new(), Vec::new()) };
    let mut parts: Vec<String> = Vec::new();
    let mut current = first.text.clone();
    let mut cur = first.clone();
    let mut seams = Vec::new();
    for (k, b) in chunks.iter().enumerate().skip(1) {
        let o = cur.end - b.start;
        let (at, bt) = (tokens(&current), tokens(&b.text));
        let mut seam = Seam { coverage: 0.0, drift_s: None, identity: 0.0, label: "cut", matched: 0, overlap_s: round_to(o, 1000.0), run: 0, seam: k, splice_word: None };
        let mut keep_a = current.len();
        let mut from_b = 0usize;
        if o > 0.5 && !at.is_empty() && !bt.is_empty() {
            let rate_a = at.len() as f64 / (cur.end - cur.start).max(1.0);
            let rate_b = bt.len() as f64 / (b.end - b.start).max(1.0);
            let span = o * 1.5 + 10.0;
            let n_tail = at.len().min((rate_a * span).ceil() as usize);
            let n_head = bt.len().min((rate_b * span).ceil() as usize);
            let tail_off = at.len() - n_tail;
            let (mut fa, mut fa_tok, mut fb, mut fb_tok) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
            for (t, tok) in at.iter().enumerate().skip(tail_off) {
                for w in &tok.norm {
                    fa.push(w.clone());
                    fa_tok.push(t);
                }
            }
            for (t, tok) in bt.iter().enumerate().take(n_head) {
                for w in &tok.norm {
                    fb.push(w.clone());
                    fb_tok.push(t);
                }
            }
            let w_rate_a = fa.len() as f64 / (n_tail as f64 / rate_a.max(1e-9));
            let w_rate_b = fb.len() as f64 / (n_head as f64 / rate_b.max(1e-9));
            let expected = o * (w_rate_a + w_rate_b) / 2.0;
            let cols = smith_waterman(&fa, &fb);
            let matches: Vec<usize> = (0..cols.len()).filter(|&c| cols[c].m).collect();
            let (mut run, mut r) = (0usize, 0usize);
            for c in &cols {
                r = if c.m { r + 1 } else { 0 };
                run = run.max(r);
            }
            seam.run = run;
            seam.matched = matches.len();
            seam.identity = if cols.is_empty() { 0.0 } else { round_to(matches.len() as f64 / cols.len() as f64, 1000.0) };
            seam.coverage = if expected > 0.0 { round_to(matches.len() as f64 / expected, 1000.0) } else { 0.0 };
            let mut pick = None;
            if !matches.is_empty() {
                let mid = (cols.len() as f64 - 1.0) / 2.0;
                let in_run: Vec<usize> = matches.iter().copied().filter(|&p| p > 0 && p + 1 < cols.len() && cols[p - 1].m && cols[p + 1].m).collect();
                let pool = if in_run.is_empty() { &matches } else { &in_run };
                pick = pool.iter().copied().min_by(|x, y| (*x as f64 - mid).abs().partial_cmp(&(*y as f64 - mid).abs()).unwrap_or(std::cmp::Ordering::Equal));
            }
            let mut drift = f64::INFINITY;
            if let Some(p) = pick {
                let (si, sj) = (cols[p].i.unwrap_or(0), cols[p].j.unwrap_or(0));
                let t_a = o - (fa.len() as f64 - 1.0 - si as f64) / w_rate_a.max(1e-9);
                let t_b = (sj as f64 + 1.0) / w_rate_b.max(1e-9);
                drift = t_a - t_b;
                seam.drift_s = Some(round_to(drift, 10.0));
            }
            let low = pick.is_none() || run < 4 || matches.len() < 6 || drift.abs() > o + 15.0;
            if low {
                seam.label = "fallback";
            } else if let Some(p) = pick {
                let high = run >= 8 && seam.coverage >= 0.5 && seam.identity >= 0.6 && drift.abs() <= (o / 2.0).max(10.0);
                seam.label = if high { "high" } else { "medium" };
                let (ci, cj) = (cols[p].i.unwrap_or(0), cols[p].j.unwrap_or(0));
                keep_a = at[fa_tok[ci]].end;
                let next = fb_tok[cj] + 1;
                from_b = if next < bt.len() { bt[next].start } else { b.text.len() };
                seam.splice_word = Some(fa[ci].clone());
            }
        }
        parts.push(current[..keep_a].to_string());
        current = b.text[from_b..].to_string();
        cur = b.clone();
        seams.push(seam);
    }
    parts.push(current);
    (join_texts(&parts), seams)
}

/// Texts put one after the other: trimmed, empty ones left out, a space only between two characters that are not CJK.
pub fn join_texts(parts: &[String]) -> String {
    let mut text = String::new();
    for p in parts {
        let piece = p.trim();
        if piece.is_empty() {
            continue;
        }
        if let (Some(last), Some(first)) = (text.chars().last(), piece.chars().next()) {
            if !is_cjk(last) && !is_cjk(first) {
                text.push(' ');
            }
        }
        text.push_str(piece);
    }
    text
}

/// The chunk plan for `duration` seconds: equal chunks of at most `max_len` s including an
/// `overlap`, so no stub last chunk; a recording that fits one request (`single`) is one chunk.
pub fn plan(duration: f64, single: f64, max_len: f64, overlap: f64) -> Vec<(f64, f64)> {
    if duration <= single {
        return vec![(0.0, duration)];
    }
    let n = ((duration - overlap) / (max_len - overlap)).ceil() as usize;
    let len = (duration + (n as f64 - 1.0) * overlap) / n as f64;
    let step = len - overlap;
    (0..n).map(|k| (k as f64 * step, duration.min(k as f64 * step + len))).collect()
}

/// The Mac's numbers: one request up to 1,380 s; chunks of at most 1,200 s, 30 s overlap.
pub fn plan_default(duration: f64) -> Vec<(f64, f64)> {
    plan(duration, 1380.0, 1200.0, 30.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(s: f64, e: f64, t: &str) -> Chunk {
        Chunk { start: s, end: e, text: t.into() }
    }

    #[test]
    fn splices_an_overlap_once() {
        let pre = "We started the migration on Monday and moved every table to the new cluster before lunch.";
        let a = "Then we checked the replication lag, which stayed under two seconds the whole afternoon, and the dashboards looked calm, so we kept going with the rest of the plan.";
        let b = "then we checked the replication lag which stayed under 2 seconds the whole afternoon and the dashboards looked calm so we kept going with the rest of the plan";
        let post = "On Tuesday we switched the readers over and retired the old machines for good.";
        let (t, s) = join(&[c(0.0, 18.0, &format!("{pre} {a}")), c(7.0, 25.0, &format!("{b}. {post}"))]);
        assert_eq!(t.matches("replication lag").count(), 1);
        assert_eq!(s[0].label, "high");
        assert!(t.starts_with("We started") && t.ends_with("for good."));
        assert_eq!(t.split_whitespace().count(), [pre, a, post].iter().map(|x| x.split_whitespace().count()).sum::<usize>());
    }

    #[test]
    fn no_overlap_and_fallback() {
        let (t, s) = join(&[c(0.0, 50.0, "First part ends here."), c(50.0, 100.0, "Second part starts here.")]);
        assert_eq!(t, "First part ends here. Second part starts here.");
        assert_eq!(s[0].label, "cut");
        let (_, s) = join(&[c(0.0, 60.0, "Alpha bravo charlie delta echo foxtrot golf hotel."), c(40.0, 100.0, "Completely different words appear here, nothing in common at all.")]);
        assert_eq!(s[0].label, "fallback");
    }

    #[test]
    fn plans() {
        assert_eq!(plan_default(600.0), vec![(0.0, 600.0)]);
        let p = plan_default(1500.0);
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].0, 0.0);
        assert!((p[1].1 - 1500.0).abs() < 1e-9 && (p[0].1 - p[1].0 - 30.0).abs() < 1e-9);
    }

    #[test]
    fn normalizes() {
        assert_eq!(normalize("Re-run"), vec!["re", "run"]);
        assert_eq!(normalize("Café,"), vec!["cafe"]);
        assert!(normalize("um").is_empty());
    }
}
