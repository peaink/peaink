//! Double Metaphone: a word's two phonetic codes, the primary and the alternate, for the
//! keyterms' "sounds like" score (`keyterms.rs`).
//!
//! WHY OUR OWN (2026-12-08, nightly efficiency run 8). Until 6.11 the codes came from the
//! `rphonetic` crate, which also carries regex, regex-automata, regex-syntax, aho-corasick, nom,
//! a second syn and five smaller crates that Double Metaphone never uses. They were 19.6 of the
//! 88.3 CPU-seconds of a clean fast build of the Mac shell, on its critical path, and 11 of the
//! 50 crates of the Windows build. This file is written from the published algorithm: Lawrence
//! Philips, "The Double Metaphone Search Algorithm", C/C++ Users Journal, 2000-06, and the
//! reference implementation he published with it. It is not a translation of rphonetic's
//! source. Where the reference and rphonetic (which follows Apache commons-codec) disagree, this
//! file gives rphonetic's codes, so every keyterm score stays the same bit for bit; each such
//! place is marked "as rphonetic", and the equivalence test (rphonetic is a dev-dependency only)
//! compares both on every word of a dictionary.
//!
//! Input: ASCII. Letters are folded to upper case; digits and any other byte add nothing (the
//! caller sends only ASCII letters and digits, `keyterms::codes`). Codes are cut at `max`
//! characters each.

/// The code length Philips' algorithm defines (the keyterms ask for 12).
pub const ALGORITHM_LEN: usize = 4;

/// A Double Metaphone encoder whose codes are at most `max` characters long.
#[derive(Debug, Clone, Copy)]
pub struct DoubleMetaphone {
    max: usize,
}

impl DoubleMetaphone {
    /// `None` is the algorithm's own length, [`ALGORITHM_LEN`].
    pub fn new(max: Option<usize>) -> Self {
        DoubleMetaphone { max: max.unwrap_or(ALGORITHM_LEN) }
    }

    /// The (primary, alternate) codes of `word`.
    pub fn encode(&self, word: &str) -> (String, String) {
        encode(word.trim().as_bytes(), self.max)
    }
}

struct Word {
    /// The word in upper case.
    s: Vec<u8>,
    len: isize,
    slavo_germanic: bool,
}

impl Word {
    /// The byte at `i`, or 0 outside the word.
    fn at(&self, i: isize) -> u8 {
        if i >= 0 && i < self.len {
            self.s[i as usize]
        } else {
            0
        }
    }

    fn vowel(&self, i: isize) -> bool {
        matches!(self.at(i), b'A' | b'E' | b'I' | b'O' | b'U' | b'Y')
    }

    /// Whether one of `pats` (all of one length) starts at `i`, wholly inside the word.
    fn has(&self, i: isize, pats: &[&str]) -> bool {
        let n = pats[0].len() as isize;
        if i < 0 || i + n > self.len {
            return false;
        }
        let w = &self.s[i as usize..(i + n) as usize];
        pats.iter().any(|p| p.as_bytes() == w)
    }

    /// One byte at `i` is one of `set`.
    fn one_of(&self, i: isize, set: &[u8]) -> bool {
        let c = self.at(i);
        c != 0 && set.contains(&c)
    }

    /// An obviously Germanic word: it starts with "VAN ", "VON " or "SCH". As rphonetic, a pattern
    /// never reaches past the word's end (Philips' reference pads the word with spaces, so there
    /// the word "VAN" alone would match "VAN ").
    fn germanic(&self) -> bool {
        self.has(0, &["VAN ", "VON "]) || self.has(0, &["SCH"])
    }
}

struct Codes {
    primary: String,
    alternate: String,
    max: usize,
}

impl Codes {
    fn full(&self) -> bool {
        self.primary.len() >= self.max && self.alternate.len() >= self.max
    }
    fn push(s: &mut String, max: usize, add: &str) {
        let room = max.saturating_sub(s.len());
        s.push_str(&add[..add.len().min(room)]);
    }
    /// The same sound in both codes.
    fn both(&mut self, add: &str) {
        Self::push(&mut self.primary, self.max, add);
        Self::push(&mut self.alternate, self.max, add);
    }
    /// Different sounds: `main` in the primary, `alt` in the alternate (either may be empty).
    fn two(&mut self, main: &str, alt: &str) {
        Self::push(&mut self.primary, self.max, main);
        Self::push(&mut self.alternate, self.max, alt);
    }
}

fn encode(raw: &[u8], max: usize) -> (String, String) {
    if raw.is_empty() {
        return (String::new(), String::new());
    }
    let s: Vec<u8> = raw.iter().map(|b| b.to_ascii_uppercase()).collect();
    let mut w = Word { len: s.len() as isize, slavo_germanic: false, s };
    w.slavo_germanic = w.s.contains(&b'W') || w.s.contains(&b'K') || w.s.windows(2).any(|p| p == b"CZ");
    let w = w;
    let last = w.len - 1;
    let mut out = Codes { primary: String::new(), alternate: String::new(), max };
    let mut i: isize = 0;

    // Letters silent at the start of a word.
    if w.has(0, &["GN", "KN", "PN", "WR", "PS"]) {
        i = 1;
    }

    while !out.full() && i <= last {
        let c = w.at(i);
        match c {
            b'A' | b'E' | b'I' | b'O' | b'U' | b'Y' => {
                // Only a vowel that starts the word is coded, always as A.
                if i == 0 {
                    out.both("A");
                }
                i += 1;
            }
            b'B' => {
                out.both("P");
                i += if w.at(i + 1) == b'B' { 2 } else { 1 };
            }
            b'C' => i = letter_c(&w, &mut out, i),
            b'D' => {
                if w.has(i, &["DG"]) {
                    if w.one_of(i + 2, b"IEY") {
                        out.both("J"); // edge
                        i += 3;
                    } else {
                        out.both("TK"); // edgar
                        i += 2;
                    }
                } else if w.has(i, &["DT", "DD"]) {
                    out.both("T");
                    i += 2;
                } else {
                    out.both("T");
                    i += 1;
                }
            }
            b'F' | b'K' | b'N' | b'Q' | b'V' => {
                out.both(match c {
                    b'F' | b'V' => "F",
                    b'K' | b'Q' => "K",
                    _ => "N",
                });
                i += if w.at(i + 1) == c { 2 } else { 1 };
            }
            b'G' => i = letter_g(&w, &mut out, i),
            b'H' => {
                // Kept only first or between vowels, and before a vowel.
                if (i == 0 || w.vowel(i - 1)) && w.vowel(i + 1) {
                    out.both("H");
                    i += 2;
                } else {
                    i += 1;
                }
            }
            b'J' => i = letter_j(&w, &mut out, i, last),
            b'L' => {
                if w.at(i + 1) == b'L' {
                    // Spanish: cabrillo, gallegos.
                    let spanish = (i == w.len - 3 && w.has(i - 1, &["ILLO", "ILLA", "ALLE"]))
                        || ((w.has(last - 1, &["AS", "OS"]) || w.one_of(last, b"AO")) && w.has(i - 1, &["ALLE"]));
                    if spanish {
                        out.two("L", "");
                        i += 2;
                        continue;
                    }
                    i += 2;
                } else {
                    i += 1;
                }
                out.both("L");
            }
            b'M' => {
                // dumb, thumb, but plumber too.
                let skip = (w.has(i - 1, &["UMB"]) && (i + 1 == last || w.has(i + 2, &["ER"]))) || w.at(i + 1) == b'M';
                i += if skip { 2 } else { 1 };
                out.both("M");
            }
            b'P' => {
                if w.at(i + 1) == b'H' {
                    out.both("F");
                    i += 2;
                } else {
                    // raspberry
                    i += if w.one_of(i + 1, b"PB") { 2 } else { 1 };
                    out.both("P");
                }
            }
            b'R' => {
                // French: rogier, but not hochmeier.
                if i == last && !w.slavo_germanic && w.has(i - 2, &["IE"]) && !w.has(i - 4, &["ME", "MA"]) {
                    out.two("", "R");
                } else {
                    out.both("R");
                }
                i += if w.at(i + 1) == b'R' { 2 } else { 1 };
            }
            b'S' => i = letter_s(&w, &mut out, i, last),
            b'T' => {
                if w.has(i, &["TION"]) || w.has(i, &["TIA", "TCH"]) {
                    out.both("X");
                    i += 3;
                } else if w.has(i, &["TH"]) || w.has(i, &["TTH"]) {
                    // TH before OM or AM, or Germanic
                    if w.has(i + 2, &["OM", "AM"]) || w.germanic() {
                        out.both("T");
                    } else {
                        out.two("0", "T");
                    }
                    i += 2;
                } else {
                    i += if w.one_of(i + 1, b"TD") { 2 } else { 1 };
                    out.both("T");
                }
            }
            b'W' => {
                if w.has(i, &["WR"]) {
                    out.both("R");
                    i += 2;
                } else if i == 0 && (w.vowel(1) || w.has(0, &["WH"])) {
                    // Wasserman matches Vasserman; Uomo matches Womo.
                    if w.vowel(1) {
                        out.two("A", "F");
                    } else {
                        out.both("A");
                    }
                    i += 1; // as rphonetic: nothing more is read from this W
                } else if (i == last && w.vowel(i - 1)) || w.has(i - 1, &["EWSKI", "EWSKY", "OWSKI", "OWSKY"]) || w.has(0, &["SCH"]) {
                    // Arnow matches Arnoff.
                    out.two("", "F");
                    i += 1;
                } else if w.has(i, &["WICZ", "WITZ"]) {
                    // Polish: filipowicz
                    out.two("TS", "FX");
                    i += 4;
                } else {
                    i += 1;
                }
            }
            b'X' => {
                if i == 0 {
                    // Xavier
                    out.both("S");
                    i += 1;
                } else {
                    // French: breaux
                    if !(i == last && (w.has(i - 3, &["IAU", "EAU"]) || w.has(i - 2, &["AU", "OU"]))) {
                        out.both("KS");
                    }
                    i += if w.one_of(i + 1, b"CX") { 2 } else { 1 };
                }
            }
            b'Z' => {
                if w.at(i + 1) == b'H' {
                    // Pinyin zh
                    out.both("J");
                    i += 2;
                } else {
                    if w.has(i + 1, &["ZO", "ZI", "ZA"]) || (w.slavo_germanic && i > 0 && w.at(i - 1) != b'T') {
                        out.two("S", "TS");
                    } else {
                        out.both("S");
                    }
                    i += if w.at(i + 1) == b'Z' { 2 } else { 1 };
                }
            }
            _ => i += 1,
        }
    }
    (out.primary, out.alternate)
}

fn letter_c(w: &Word, out: &mut Codes, i: isize) -> isize {
    // Germanic: bacher, macher, but not 'ach' before i or e.
    if i > 1 && !w.vowel(i - 2) && w.has(i - 1, &["ACH"]) && w.at(i + 2) != b'I' && (w.at(i + 2) != b'E' || w.has(i - 2, &["BACHER", "MACHER"])) {
        out.both("K");
        return i + 2;
    }
    if i == 0 && w.has(i, &["CAESAR"]) {
        out.both("S");
        return i + 2;
    }
    // Italian: chianti
    if w.has(i, &["CHIA"]) {
        out.both("K");
        return i + 2;
    }
    if w.has(i, &["CH"]) {
        // michael
        if i > 0 && w.has(i, &["CHAE"]) {
            out.two("K", "X");
            return i + 2;
        }
        // Greek roots: chemistry, chorus
        if i == 0 && (w.has(i + 1, &["HARAC", "HARIS"]) || w.has(i + 1, &["HOR", "HYM", "HIA", "HEM"])) && !w.has(0, &["CHORE"]) {
            out.both("K");
            return i + 2;
        }
        // Germanic, Greek or otherwise 'ch' for the 'kh' sound.
        let kh = w.germanic()
            || w.has(i - 2, &["ORCHES", "ARCHIT", "ORCHID"])
            || w.one_of(i + 2, b"TS")
            || ((w.one_of(i - 1, b"AOUE") || i == 0) && (w.one_of(i + 2, b"LRNMBHFVW ") || i + 2 == w.len));
        if kh {
            out.both("K");
        } else if i > 0 {
            if w.has(0, &["MC"]) {
                out.both("K"); // McHugh
            } else {
                out.two("X", "K");
            }
        } else {
            out.both("X");
        }
        return i + 2;
    }
    // czerny
    if w.has(i, &["CZ"]) && !w.has(i - 2, &["WICZ"]) {
        out.two("S", "X");
        return i + 2;
    }
    // focaccia
    if w.has(i + 1, &["CIA"]) {
        out.both("X");
        return i + 3;
    }
    // Double C, but not McClellan.
    if w.has(i, &["CC"]) && !(i == 1 && w.at(0) == b'M') {
        // bellocchio, but not bacchus
        if w.one_of(i + 2, b"IEH") && !w.has(i + 2, &["HU"]) {
            // accident, accede, succeed
            if (i == 1 && w.at(i - 1) == b'A') || w.has(i - 1, &["UCCEE", "UCCES"]) {
                out.both("KS");
            } else {
                out.both("X"); // bacci, bertucci
            }
            return i + 3;
        }
        out.both("K"); // Pierce's rule
        return i + 2;
    }
    if w.has(i, &["CK", "CG", "CQ"]) {
        out.both("K");
        return i + 2;
    }
    if w.has(i, &["CI", "CE", "CY"]) {
        // Italian against English
        if w.has(i, &["CIO", "CIE", "CIA"]) {
            out.two("S", "X");
        } else {
            out.both("S");
        }
        return i + 2;
    }
    out.both("K");
    // mac caffrey, mac gregor
    if w.has(i + 1, &[" C", " Q", " G"]) {
        i + 3
    } else if w.one_of(i + 1, b"CKQ") && !w.has(i + 1, &["CE", "CI"]) {
        i + 2
    } else {
        i + 1
    }
}

fn letter_g(w: &Word, out: &mut Codes, i: isize) -> isize {
    if w.at(i + 1) == b'H' {
        if i > 0 && !w.vowel(i - 1) {
            out.both("K");
            return i + 2;
        }
        // ghislane, ghiradelli
        if i == 0 {
            out.both(if w.at(i + 2) == b'I' { "J" } else { "K" });
            return i + 2;
        }
        // Parker's rule: hugh, bough, broughton
        if (i > 1 && w.one_of(i - 2, b"BHD")) || (i > 2 && w.one_of(i - 3, b"BHD")) || (i > 3 && w.one_of(i - 4, b"BH")) {
            return i + 2;
        }
        // laugh, McLaughlin, cough, gough, rough, tough
        if i > 2 && w.at(i - 1) == b'U' && w.one_of(i - 3, b"CGLRT") {
            out.both("F");
        } else if i > 0 && w.at(i - 1) != b'I' {
            out.both("K");
        }
        return i + 2;
    }
    if w.at(i + 1) == b'N' {
        if i == 1 && w.vowel(0) && !w.slavo_germanic {
            out.two("KN", "N");
        } else if !w.has(i + 2, &["EY"]) && w.at(i + 1) != b'Y' && !w.slavo_germanic {
            out.two("N", "KN"); // not cagney
        } else {
            out.both("KN");
        }
        return i + 2;
    }
    // tagliaro
    if w.has(i + 1, &["LI"]) && !w.slavo_germanic {
        out.two("KL", "L");
        return i + 2;
    }
    // -ges-, -gep-, -gel-, -gie- at the start
    if i == 0 && (w.at(i + 1) == b'Y' || w.has(i + 1, &["ES", "EP", "EB", "EL", "EY", "IB", "IL", "IN", "IE", "EI", "ER"])) {
        out.two("K", "J");
        return i + 2;
    }
    // -ger-, -gy-
    if (w.has(i + 1, &["ER"]) || w.at(i + 1) == b'Y') && !w.has(0, &["DANGER", "RANGER", "MANGER"]) && !w.one_of(i - 1, b"EI") && !w.has(i - 1, &["RGY", "OGY"]) {
        out.two("K", "J");
        return i + 2;
    }
    // Italian: biaggi
    if w.one_of(i + 1, b"EIY") || w.has(i - 1, &["AGGI", "OGGI"]) {
        if w.germanic() || w.has(i + 1, &["ET"]) {
            out.both("K"); // obviously Germanic
        } else if w.has(i + 1, &["IER"]) {
            out.both("J"); // always soft before a French ending (as rphonetic: any "IER", not only a final one)
        } else {
            out.two("J", "K");
        }
        return i + 2;
    }
    out.both("K");
    if w.at(i + 1) == b'G' {
        i + 2
    } else {
        i + 1
    }
}

fn letter_j(w: &Word, out: &mut Codes, i: isize, last: isize) -> isize {
    // Spanish: jose, san jacinto
    if w.has(i, &["JOSE"]) || w.has(0, &["SAN "]) {
        if (i == 0 && (w.at(i + 4) == b' ' || w.len == 4)) || w.has(0, &["SAN "]) { // as rphonetic: "JOSE" alone too
            out.both("H");
        } else {
            out.two("J", "H");
        }
        return i + 1;
    }
    if i == 0 {
        out.two("J", "A"); // Yankelovich, Jankelowicz
    } else if w.vowel(i - 1) && !w.slavo_germanic && matches!(w.at(i + 1), b'A' | b'O') {
        out.two("J", "H"); // Spanish: bajador
    } else if i == last {
        out.two("J", " "); // as rphonetic: a space in the alternate, where the reference adds nothing
    } else if !w.one_of(i + 1, b"LTKSNMBZ") && !w.one_of(i - 1, b"SKL") {
        out.both("J");
    }
    if w.at(i + 1) == b'J' {
        i + 2
    } else {
        i + 1
    }
}

fn letter_s(w: &Word, out: &mut Codes, i: isize, last: isize) -> isize {
    // island, isle, carlisle, carlysle
    if w.has(i - 1, &["ISL", "YSL"]) {
        return i + 1;
    }
    // sugar
    if i == 0 && w.has(i, &["SUGAR"]) {
        out.two("X", "S");
        return i + 1;
    }
    if w.has(i, &["SH"]) {
        // Germanic
        out.both(if w.has(i + 1, &["HEIM", "HOEK", "HOLM", "HOLZ"]) { "S" } else { "X" });
        return i + 2;
    }
    // Italian and Armenian
    if w.has(i, &["SIO", "SIA"]) || w.has(i, &["SIAN"]) {
        if w.slavo_germanic {
            out.both("S");
        } else {
            out.two("S", "X");
        }
        return i + 3;
    }
    // smith matches schmidt, snider schneider; Slavic -sz-.
    if (i == 0 && w.one_of(i + 1, b"MNLW")) || w.at(i + 1) == b'Z' {
        out.two("S", "X");
        return if w.at(i + 1) == b'Z' { i + 2 } else { i + 1 };
    }
    if w.has(i, &["SC"]) {
        // Schlesinger's rule
        if w.at(i + 2) == b'H' {
            // Dutch: school, schooner; schermerhorn, schenker
            if w.has(i + 3, &["OO", "ER", "EN", "UY", "ED", "EM"]) {
                if w.has(i + 3, &["ER", "EN"]) {
                    out.two("X", "SK");
                } else {
                    out.both("SK");
                }
            } else if i == 0 && !w.vowel(3) && w.at(3) != b'W' {
                out.two("X", "S");
            } else {
                out.both("X");
            }
            return i + 3;
        }
        out.both(if w.one_of(i + 2, b"IEY") { "S" } else { "SK" });
        return i + 3;
    }
    // French: resnais, artois
    if i == last && w.has(i - 2, &["AI", "OI"]) {
        out.two("", "S");
    } else {
        out.both("S");
    }
    if w.one_of(i + 1, b"SZ") {
        i + 2
    } else {
        i + 1
    }
}

#[cfg(test)]
mod tests {
    use super::DoubleMetaphone;

    fn dm(w: &str) -> (String, String) {
        DoubleMetaphone::new(Some(12)).encode(w)
    }

    #[test]
    fn known_codes_from_the_algorithm() {
        // A few of the cases the algorithm's description names.
        assert_eq!(dm("Smith"), ("SM0".into(), "XMT".into()));
        assert_eq!(dm("Schmidt"), ("XMT".into(), "SMT".into()));
        assert_eq!(dm("Xavier"), ("SF".into(), "SFR".into()));
        assert_eq!(dm("knight").0, "NT");
        assert_eq!(dm("Wasserman"), ("ASRMN".into(), "FSRMN".into()));
        assert_eq!(dm(""), (String::new(), String::new()));
    }

    #[test]
    fn codes_are_cut_at_the_length() {
        let (p, a) = DoubleMetaphone::new(Some(4)).encode("Supercalifragilistic");
        assert_eq!((p.len(), a.len()), (4, 4));
        assert_eq!(DoubleMetaphone::new(None).encode("Supercalifragilistic").0.len(), 4);
    }

    #[test]
    fn digits_and_other_bytes_add_nothing() {
        assert_eq!(dm("R2D2"), dm("RD"));
        assert_eq!(dm("caf\u{e9}"), dm("caf"));
    }

    /// The same codes as rphonetic 4.0.2 (the crate this replaced) on every word of the system
    /// dictionary and its proper names, at the keyterms' length of 12 and at 4. Runs where
    /// /usr/share/dict exists (macOS: 235,976 words and 1,308 names); elsewhere on a built-in list.
    /// Breaking any one rule fails it (checked: the final J's alternate, 40+ words).
    #[test]
    fn the_same_codes_as_rphonetic() {
        let words = ["/usr/share/dict/words", "/usr/share/dict/propernames"].iter().filter_map(|p| std::fs::read_to_string(p).ok()).collect::<Vec<_>>().join("\n");
        let dictionary = !words.is_empty();
        let builtin = "Smith Schmidt Xavier knight Wasserman Arnow Arnoff jose Jose sanjose van von san vanderbilt Caesar chianti Michael chemistry chorus orchestra architect McHugh czerny focaccia bellocchio bacchus accident succeed bacci edge edgar ghislane hugh bough broughton laugh McLaughlin cagney tagliaro gerald danger biaggi rogier hochmeier island sugar schooner schenker resnais artois breaux filipowicz wicz witz bajador cabrillo gallegos dumb thumb raspberry";
        let rp = rphonetic::DoubleMetaphone::new(Some(12));
        let rp4 = rphonetic::DoubleMetaphone::new(Some(4));
        let (ours, ours4) = (DoubleMetaphone::new(Some(12)), DoubleMetaphone::new(Some(4)));
        let mut seen = 0usize;
        let mut wrong = Vec::new();
        for w in words.split_whitespace().chain(builtin.split_whitespace()) {
            if !w.bytes().all(|b| b.is_ascii_alphanumeric()) {
                continue;
            }
            for (r, o, len) in [(&rp, &ours, 12), (&rp4, &ours4, 4)] {
                let e = r.double_metaphone(w);
                let want = (e.primary(), e.alternate());
                let got = o.encode(w);
                if got != want && wrong.len() < 40 {
                    wrong.push(format!("{w} (max {len}): rphonetic {want:?}, ours {got:?}"));
                }
            }
            seen += 1;
        }
        assert!(wrong.is_empty(), "{} words differ:\n{}", wrong.len(), wrong.join("\n"));
        // The time each takes over the same words (cargo test -- --nocapture prints it).
        let list: Vec<&str> = words.split_whitespace().filter(|w| w.bytes().all(|b| b.is_ascii_alphanumeric())).collect();
        let t = std::time::Instant::now();
        let a: usize = list.iter().map(|w| rp.double_metaphone(w).primary().len()).sum();
        let theirs = t.elapsed();
        let t = std::time::Instant::now();
        let b: usize = list.iter().map(|w| ours.encode(w).0.len()).sum();
        let mine = t.elapsed();
        assert_eq!(a, b);
        eprintln!("double_metaphone: {seen} words identical; {} words encoded in {theirs:?} by rphonetic, {mine:?} by ours", list.len());
        // Without a dictionary (the scratch Linux machine and most containers have none) every built-in word must
        // have been compared; it was `> 60` over a list of exactly 60, so a clean Linux clone failed (2026-12-09).
        let floor = if dictionary { 200_000 } else { builtin.split_whitespace().count() };
        assert!(seen >= floor, "only {seen} words compared, {floor} expected");
    }
}
