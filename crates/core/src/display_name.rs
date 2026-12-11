//! The display name: what the app calls itself on every surface a person sees (the pill, the
//! idle strip, menus, notifications, the tray or menu-bar tooltip). A user setting, default
//! [`DEFAULT`] (brand.toml's display name), so a white label or a person's own name for it is one click away
//! (owner, 2026-11-29: "allowing white label or users rename it to whatever they like ... in-place
//! easily via gui point and click").
//!
//! It is **not** a code identifier: binaries, folders, bundle ids, log tags and switch files keep
//! their names (a separate rename of those is planned), so nothing here may be used to build a
//! path or match a process.
//!
//! Stored as one small UTF-8 text file, [`FILE_NAME`], in each system's existing config folder
//! (the Mac's `~/.config/dictation/`), read by the shell's existing config watcher: no poll of its
//! own and no restart. The file holds the name and a newline; a missing file, or one holding only
//! whitespace, is the default.
//!
//! The rules, identical on every system:
//! - surrounding whitespace is trimmed and the name is NFC-normalised, so a name typed on one
//!   system counts and compares the same on another;
//! - empty (after trimming, or nothing but invisible characters such as a zero-width space) resets to [`DEFAULT`]; saving the default removes the file, so a
//!   later change of the default reaches everyone who never renamed;
//! - at most [`MAX_NAME_CHARS`] visible characters, counted as extended grapheme clusters (UAX #29), so
//!   an emoji with modifiers, a flag or a CJK character is one;
//! - control characters are refused: C0, DEL, C1, the line and paragraph separators, and the
//!   bidirectional controls (an RLO in a name would let it display reversed on every surface).
//!   Joiners and variation selectors are kept: emoji need them.

use std::path::{Path, PathBuf};
use unicode_normalization::UnicodeNormalization;
use unicode_segmentation::UnicodeSegmentation;

/// The name every system shows until the person picks another: brand.toml's display name.
pub const DEFAULT: &str = crate::brand::DISPLAY_NAME;
/// The file in the config folder that holds the name.
pub const FILE_NAME: &str = "display-name";
/// The longest name, in visible characters (extended grapheme clusters).
pub const MAX_NAME_CHARS: usize = 32;
/// The hover hint on the name, the same words on every system.
pub const RENAME_HINT: &str = "Click to rename";
/// The menu item that starts renaming from the keyboard or an accessibility client.
pub const RENAME_MENU: &str = "Rename\u{2026}";

/// Why a name was refused. [`Invalid::text`] is the English every shell shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Invalid {
    /// More than [`MAX_NAME_CHARS`] visible characters.
    TooLong { chars: usize },
    /// A control character (its code point).
    Control { code_point: u32 },
}

impl Invalid {
    pub fn text(&self) -> String {
        match self {
            Invalid::TooLong { chars } => format!("{chars} characters; a name is at most {MAX_NAME_CHARS}"),
            Invalid::Control { code_point } => format!("contains a control character (U+{code_point:04X})"),
        }
    }
}

impl std::fmt::Display for Invalid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text())
    }
}

impl std::error::Error for Invalid {}

/// A control character a name may not hold.
pub fn is_refused(c: char) -> bool {
    let u = c as u32;
    u < 0x20 || (0x7F..=0x9F).contains(&u) || u == 0x2028 || u == 0x2029 || (0x202A..=0x202E).contains(&u) || (0x2066..=0x2069).contains(&u) || u == 0x200E || u == 0x200F || u == 0x061C
}

/// A character that draws nothing on its own (zero-width spaces and joiners, word joiners, the
/// soft hyphen, variation selectors, a stray BOM): a name made only of these and whitespace would
/// show as blank, so it counts as empty.
fn is_invisible(c: char) -> bool {
    let u = c as u32;
    c.is_whitespace() || matches!(u, 0x00AD | 0x034F | 0x180E | 0x200B..=0x200D | 0x2060..=0x2064 | 0xFE00..=0xFE0F | 0xFEFF | 0xE0100..=0xE01EF)
}

/// Visible characters in `s` (extended grapheme clusters).
pub fn chars(s: &str) -> usize {
    s.graphemes(true).count()
}

/// The name `input` stands for: trimmed, NFC, the default when empty; or why it is refused.
/// A byte-order mark at the start (a Windows editor's) is not part of the name.
pub fn parse(input: &str) -> Result<String, Invalid> {
    let trimmed = input.strip_prefix('\u{FEFF}').unwrap_or(input).trim();
    if trimmed.chars().all(is_invisible) {
        return Ok(DEFAULT.to_string());
    }
    if let Some(c) = trimmed.chars().find(|&c| is_refused(c)) {
        return Err(Invalid::Control { code_point: c as u32 });
    }
    let name: String = trimmed.nfc().collect();
    match chars(&name) {
        n if n > MAX_NAME_CHARS => Err(Invalid::TooLong { chars: n }),
        _ => Ok(name),
    }
}

/// Whether `name` (already parsed) is the default.
pub fn is_default(name: &str) -> bool {
    name == DEFAULT
}

/// The file's path in `config_dir`.
pub fn path_in(config_dir: &Path) -> PathBuf {
    config_dir.join(FILE_NAME)
}

/// Reads the name from `config_dir`. A missing file is the default; an unreadable or invalid
/// one is an error, so the shell can keep the name in force and log why (as cues.toml does).
pub fn load(config_dir: &Path) -> Result<String, LoadError> {
    match std::fs::read(path_in(config_dir)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(DEFAULT.to_string()),
        Err(e) => Err(LoadError::Io(e.to_string())),
        Ok(bytes) => {
            let text = String::from_utf8(bytes).map_err(|_| LoadError::NotUtf8)?;
            parse(&text).map_err(LoadError::Invalid)
        }
    }
}

/// Why the file could not be read or written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadError {
    Io(String),
    NotUtf8,
    Invalid(Invalid),
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoadError::Io(e) => write!(f, "{FILE_NAME}: {e}"),
            LoadError::NotUtf8 => write!(f, "{FILE_NAME}: not UTF-8"),
            LoadError::Invalid(e) => write!(f, "{FILE_NAME}: {e}"),
        }
    }
}

impl std::error::Error for LoadError {}

/// The file's bytes for a parsed name.
pub fn render(name: &str) -> String {
    format!("{name}\n")
}

/// Validates `input` and saves it in `config_dir`, returning the name saved. The write is a
/// temporary file renamed over the old one, so a watcher never reads half a name; the default
/// removes the file. Nothing is written when `input` is refused.
pub fn save(config_dir: &Path, input: &str) -> Result<String, LoadError> {
    let name = parse(input).map_err(LoadError::Invalid)?;
    let path = path_in(config_dir);
    if is_default(&name) {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(LoadError::Io(e.to_string())),
            _ => Ok(name),
        };
    }
    std::fs::create_dir_all(config_dir).map_err(|e| LoadError::Io(e.to_string()))?;
    let tmp = config_dir.join(format!(".{FILE_NAME}.{}.tmp", std::process::id()));
    let written = std::fs::write(&tmp, render(&name)).and_then(|_| std::fs::rename(&tmp, &path));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(LoadError::Io(e.to_string()));
    }
    Ok(name)
}

/// `dictation display-name [get | set NAME | reset | check NAME]`, the same on every system:
/// `get` (the default verb) prints the name in force, `set` saves one, `reset` restores the
/// default, `check` validates without saving. Exit codes: 0 ok, 2 refused or unreadable, 64 usage.
pub fn cli(args: &[String], config_dir: &Path) -> crate::cli::Output {
    let out = |code: i32, stdout: String, stderr: String| crate::cli::Output { code, stdout: stdout.into_bytes(), stderr: stderr.into_bytes() };
    let usage = || out(64, String::new(), "usage: dictation display-name [get | set NAME | reset | check NAME]\n".into());
    let verb = args.first().map(String::as_str).unwrap_or("get");
    let rest = args.get(1..).unwrap_or(&[]);
    match (verb, rest.len()) {
        ("get", 0) => match load(config_dir) {
            Ok(name) => out(0, render(&name), String::new()),
            Err(e) => out(2, String::new(), format!("{e}\n")),
        },
        ("reset", 0) => match save(config_dir, "") {
            Ok(name) => out(0, render(&name), String::new()),
            Err(e) => out(2, String::new(), format!("{e}\n")),
        },
        ("set", 1) => match save(config_dir, &rest[0]) {
            Ok(name) => out(0, render(&name), String::new()),
            Err(e) => out(2, String::new(), format!("{e}\n")),
        },
        ("check", 1) => match parse(&rest[0]) {
            Ok(name) => out(0, render(&name), String::new()),
            Err(e) => out(2, String::new(), format!("{e}\n")),
        },
        _ => usage(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("inkwire-display-name-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn empty_and_whitespace_are_the_default() {
        for s in ["", " ", "\n", " \t \u{3000} \n", "\u{FEFF}", "\u{FEFF}  \n", "\u{200B}", " \u{200D}\u{FE0F} "] {
            assert_eq!(parse(s).unwrap(), DEFAULT, "{s:?}");
        }
    }

    #[test]
    fn trimmed_and_kept() {
        assert_eq!(parse("  My Dictation \n").unwrap(), "My Dictation");
        assert_eq!(parse("\u{FEFF}Speak\r\n").unwrap(), "Speak");
        assert_eq!(parse("声笔").unwrap(), "声笔");
        assert_eq!(parse("Talk 🎙️").unwrap(), "Talk 🎙️");
    }

    #[test]
    fn counts_visible_characters() {
        assert_eq!(chars("Lumen Ink"), 9);
        assert_eq!(chars("👩🏽‍💻"), 1, "a ZWJ sequence with a skin tone is one");
        assert_eq!(chars("🇨🇦🇭🇰"), 2, "two flags");
        assert_eq!(chars("e\u{301}"), 1, "a combining mark joins its base");
        assert_eq!(chars("語音輸入"), 4);
    }

    #[test]
    fn thirty_two_and_no_more() {
        let ok = "a".repeat(MAX_NAME_CHARS);
        assert_eq!(parse(&ok).unwrap(), ok);
        assert_eq!(parse(&"a".repeat(33)), Err(Invalid::TooLong { chars: 33 }));
        let cjk = "語".repeat(32);
        assert_eq!(parse(&cjk).unwrap(), cjk);
        assert_eq!(parse(&"語".repeat(33)), Err(Invalid::TooLong { chars: 33 }));
        let emoji = "👩🏽‍💻".repeat(32);
        assert_eq!(parse(&emoji).unwrap(), emoji, "32 emoji of many code points each");
        assert!(parse(&"🇨🇦".repeat(33)).is_err());
        let outer = format!("  {}  ", "a".repeat(32));
        assert!(parse(&outer).is_ok(), "trimmed whitespace does not count");
    }

    #[test]
    fn control_characters_are_refused() {
        for (s, cp) in [("a\nb", 0x0A), ("a\tb", 0x09), ("a\u{0}b", 0), ("x\u{7F}", 0x7F), ("x\u{85}y", 0x85), ("x\u{2028}y", 0x2028), ("\u{202E}kaeps", 0x202E), ("a\u{2066}b", 0x2066), ("a\u{200F}", 0x200F)] {
            assert_eq!(parse(s), Err(Invalid::Control { code_point: cp }), "{s:?}");
        }
        assert_eq!(Invalid::Control { code_point: 0x0A }.text(), "contains a control character (U+000A)");
        assert_eq!(Invalid::TooLong { chars: 40 }.text(), "40 characters; a name is at most 32");
    }

    #[test]
    fn normalised_to_nfc() {
        assert_eq!(parse("Cafe\u{301}").unwrap(), "Caf\u{E9}");
    }

    #[test]
    fn save_load_reset() {
        let d = dir("roundtrip");
        assert_eq!(load(&d).unwrap(), DEFAULT, "no file");
        assert_eq!(save(&d, "  声笔 Pro ").unwrap(), "声笔 Pro");
        assert_eq!(std::fs::read_to_string(path_in(&d)).unwrap(), "声笔 Pro\n");
        assert_eq!(load(&d).unwrap(), "声笔 Pro");
        assert!(save(&d, "bad\nname").is_err());
        assert_eq!(load(&d).unwrap(), "声笔 Pro", "a refused name writes nothing");
        assert_eq!(save(&d, "   ").unwrap(), DEFAULT);
        assert!(!path_in(&d).exists(), "the default removes the file");
        assert_eq!(save(&d, DEFAULT).unwrap(), DEFAULT, "saving the default with no file is fine");
        let leftovers: Vec<_> = std::fs::read_dir(&d).unwrap().filter_map(|e| e.ok()).collect();
        assert!(leftovers.is_empty(), "no temporary file left behind");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn invalid_file_is_an_error_not_the_default() {
        let d = dir("invalid");
        std::fs::write(path_in(&d), "x".repeat(40)).unwrap();
        assert_eq!(load(&d), Err(LoadError::Invalid(Invalid::TooLong { chars: 40 })));
        std::fs::write(path_in(&d), [0xFF, 0xFE, 0x41]).unwrap();
        assert_eq!(load(&d), Err(LoadError::NotUtf8));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn cli_verbs() {
        let d = dir("cli");
        let run = |a: &[&str]| cli(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>(), &d);
        let o = run(&[]);
        assert_eq!((o.code, String::from_utf8(o.stdout).unwrap()), (0, format!("{DEFAULT}\n")));
        assert_eq!(run(&["set", "Dictate"]).code, 0);
        assert_eq!(run(&["get"]).stdout, b"Dictate\n");
        let o = run(&["check", "a\u{7}"]);
        assert_eq!((o.code, String::from_utf8(o.stderr).unwrap()), (2, "contains a control character (U+0007)\n".into()));
        assert_eq!(run(&["get"]).stdout, b"Dictate\n", "check saves nothing");
        assert_eq!(run(&["reset"]).stdout, format!("{DEFAULT}\n").into_bytes());
        assert_eq!(run(&["set"]).code, 64);
        assert_eq!(run(&["rename", "x"]).code, 64);
        let _ = std::fs::remove_dir_all(&d);
    }
}
