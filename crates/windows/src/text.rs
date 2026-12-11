//! Text as Windows wants it pasted: CRLF line breaks, and Ctrl+Shift+V in terminal windows.
//! Pure, so tested on any host.

/// Terminal windows paste with Ctrl+Shift+V (Ctrl+V is a control character there).
/// The same list as the PowerShell receiver this binary replaced (retired; git tag v5.6.0).
pub const TERMINAL_CLASSES: &[&str] = &[
    "CASCADIA_HOSTING_WINDOW_CLASS",
    "PuTTY",
    "mintty",
    "WezTerm Window",
    "org.wezfurlong.wezterm",
];

pub fn needs_ctrl_shift_v(window_class: &str) -> bool {
    TERMINAL_CLASSES.contains(&window_class)
}

/// Line breaks as Windows expects on the clipboard: every LF (or lone CR) becomes CRLF.
pub fn to_crlf(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str("\r\n");
            }
            '\n' => out.push_str("\r\n"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chords() {
        assert!(needs_ctrl_shift_v("CASCADIA_HOSTING_WINDOW_CLASS"));
        assert!(!needs_ctrl_shift_v("Notepad"));
    }

    #[test]
    fn crlf() {
        assert_eq!(to_crlf("a\nb"), "a\r\nb");
        assert_eq!(to_crlf("a\r\nb\rc"), "a\r\nb\r\nc");
        assert_eq!(to_crlf("中文"), "中文");
    }
}
