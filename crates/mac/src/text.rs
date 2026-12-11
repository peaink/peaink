//! Text rules of the delivery tiers, platform-free (inkwire.swift): smart punctuation folded to
//! ASCII the AppleScript fallback can type, and which fallback the TigerVNC branch takes when
//! the Windows typing daemon cannot take the text.

/// The table IS the specification (normalizeSmartPunctuation).
pub fn normalize_smart_punctuation(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\u{2014}' => out.push_str("--"),
            '\u{2013}' | '\u{2010}' | '\u{2011}' => out.push('-'),
            '\u{2018}' | '\u{2019}' => out.push('\''),
            '\u{201C}' | '\u{201D}' => out.push('"'),
            '\u{2026}' => out.push_str("..."),
            '\u{00B7}' => out.push('*'),
            '\u{00A0}' => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// What System Events `keystroke` types on a US layout (typeableCharacters).
pub fn is_fully_typeable(text: &str) -> bool {
    text.chars().all(|c| c.is_ascii_alphanumeric() || ")!@#$%^&*(-_=+[{]}\\|;:'\",<.>/?`~".contains(c) || c == ' ' || c == '\t' || c == '\n')
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VncFallback {
    Osascript,
    Pasteboard,
}

impl VncFallback {
    pub fn for_text(normalized: &str) -> VncFallback {
        if is_fully_typeable(normalized) { VncFallback::Osascript } else { VncFallback::Pasteboard }
    }
    pub fn word(self) -> &'static str {
        match self {
            VncFallback::Osascript => "osascript",
            VncFallback::Pasteboard => "pasteboard",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_and_decides() {
        assert_eq!(normalize_smart_punctuation("a\u{2014}b \u{201C}c\u{201D}\u{2026}"), "a--b \"c\"...");
        assert_eq!(VncFallback::for_text("ok, fine\n\tyes"), VncFallback::Osascript);
        assert_eq!(VncFallback::for_text("你好"), VncFallback::Pasteboard);
        assert_eq!(VncFallback::for_text("café"), VncFallback::Pasteboard);
    }
}
