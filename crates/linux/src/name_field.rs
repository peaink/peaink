//! The rename field of the idle strip (2026-11-29): a one-line text field drawn by the pill, with
//! the keys of a desktop text field and nothing else. Pure logic, so it is tested on any host;
//! the pill draws it ([`crate::pill::View::Rename`]) and the resident feeds it X key presses
//! while it holds the keyboard.
//!
//! It opens with the current name, all of it selected (typing replaces it); Enter saves, Esc
//! cancels, Backspace / Delete / ← → / Home / End / Ctrl+A / Ctrl+U edit, Ctrl+V pastes. Control
//! characters never enter it; the length cap and the refused characters are the core's ([`dictation_core::display_name`]), so
//! the field refuses the 33rd visible character instead of the save refusing the name. There is
//! no input method here: a Chinese name is typed in any app and pasted (the hint says so).

/// The text as visible characters (extended grapheme clusters, the core's count).
fn graphemes(s: &str) -> Vec<String> {
    use unicode_segmentation::UnicodeSegmentation;
    s.graphemes(true).map(str::to_string).collect()
}

/// What a key did to the field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The text or the caret changed: draw again.
    Changed,
    /// Nothing happened (a key the field does not use, or a refused character).
    Ignored,
    /// Enter: save this text (the core decides what an empty one means).
    Save(String),
    /// Esc: keep the old name.
    Cancel,
    /// Ctrl+V: the resident reads the clipboard and calls [`Field::insert`].
    Paste,
}

/// A key as the field sees it: an X keysym and the modifier state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Key {
    pub keysym: u32,
    pub ctrl: bool,
    pub alt: bool,
    pub sup: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    /// The text as grapheme clusters, so the caret and Backspace never split an emoji or a
    /// combining mark.
    text: Vec<String>,
    /// The caret, in clusters from the start.
    cursor: usize,
    /// Everything selected (the state it opens in, and Ctrl+A).
    all: bool,
    /// The most visible characters it holds: the core's name cap, or another field's (the key-term panel's
    /// cells take a keyterm's, item 572).
    cap: usize,
}

const XK_BACKSPACE: u32 = 0xff08;
const XK_TAB: u32 = 0xff09;
const XK_RETURN: u32 = 0xff0d;
const XK_ESCAPE: u32 = 0xff1b;
const XK_HOME: u32 = 0xff50;
const XK_LEFT: u32 = 0xff51;
const XK_RIGHT: u32 = 0xff53;
const XK_END: u32 = 0xff57;
const XK_KP_ENTER: u32 = 0xff8d;
const XK_DELETE: u32 = 0xffff;
const XK_KP_DELETE: u32 = 0xff9f;

impl Field {
    pub fn new(current: &str) -> Field {
        Field { all: true, ..Field::with_cap(current, dictation_core::display_name::MAX_NAME_CHARS) }
    }

    /// A field of at most `cap` visible characters, opening with `current` all selected (an empty one
    /// selects nothing).
    pub fn with_cap(current: &str, cap: usize) -> Field {
        let text = graphemes(current);
        Field { cursor: text.len(), all: !text.is_empty(), text, cap }
    }

    pub fn text(&self) -> String {
        self.text.concat()
    }

    /// The text before the caret (where the pill draws the caret), and whether all is selected.
    pub fn before_cursor(&self) -> String {
        self.text[..self.cursor].concat()
    }

    pub fn all_selected(&self) -> bool {
        self.all
    }

    /// Insert typed or pasted text at the caret (replacing a full selection); control characters
    /// and line breaks are dropped, and so is whatever would pass the core's length cap.
    pub fn insert(&mut self, s: &str) -> Outcome {
        let clean: String = s.chars().map(|c| if c == '\n' || c == '\t' { ' ' } else { c }).filter(|&c| !c.is_control() && !dictation_core::display_name::is_refused(c)).collect();
        if clean.is_empty() {
            return Outcome::Ignored;
        }
        let was_all = self.all;
        if self.all {
            self.text.clear();
            self.cursor = 0;
            self.all = false;
        }
        let mut changed = was_all;
        for g in graphemes(&clean) {
            if self.text.len() >= self.cap {
                break;
            }
            self.text.insert(self.cursor, g);
            self.cursor += 1;
            changed = true;
        }
        if changed { Outcome::Changed } else { Outcome::Ignored }
    }

    pub fn key(&mut self, k: Key) -> Outcome {
        match k.keysym {
            XK_RETURN | XK_KP_ENTER => return Outcome::Save(self.text()),
            XK_ESCAPE => return Outcome::Cancel,
            _ => {}
        }
        if k.ctrl && !k.alt {
            return match k.keysym | 0x20 {
                0x61 => {
                    self.all = !self.text.is_empty();
                    self.cursor = self.text.len();
                    Outcome::Changed
                }
                0x75 => {
                    self.text.clear();
                    self.cursor = 0;
                    self.all = false;
                    Outcome::Changed
                }
                0x76 => Outcome::Paste,
                _ => Outcome::Ignored,
            };
        }
        if k.alt || k.sup {
            return Outcome::Ignored;
        }
        match k.keysym {
            XK_BACKSPACE | XK_DELETE | XK_KP_DELETE if self.all => {
                self.text.clear();
                self.cursor = 0;
                self.all = false;
                Outcome::Changed
            }
            XK_BACKSPACE if self.cursor > 0 => {
                self.cursor -= 1;
                self.text.remove(self.cursor);
                Outcome::Changed
            }
            XK_DELETE | XK_KP_DELETE if self.cursor < self.text.len() => {
                self.text.remove(self.cursor);
                Outcome::Changed
            }
            XK_LEFT | XK_HOME if self.all => {
                self.all = false;
                self.cursor = 0;
                Outcome::Changed
            }
            XK_RIGHT | XK_END if self.all => {
                self.all = false;
                Outcome::Changed
            }
            XK_LEFT if self.cursor > 0 => {
                self.cursor -= 1;
                Outcome::Changed
            }
            XK_RIGHT if self.cursor < self.text.len() => {
                self.cursor += 1;
                Outcome::Changed
            }
            XK_HOME if self.cursor > 0 => {
                self.cursor = 0;
                Outcome::Changed
            }
            XK_END if self.cursor < self.text.len() => {
                self.cursor = self.text.len();
                Outcome::Changed
            }
            XK_TAB => Outcome::Ignored,
            s => match keysym_char(s) {
                Some(c) => self.insert(&c.to_string()),
                None => Outcome::Ignored,
            },
        }
    }
}

/// The character an X keysym types, for the keysyms a keyboard layout gives without an input
/// method: Latin-1 (keysym = code point), Unicode keysyms (0x0100_0000 + code point), the
/// keypad's digits and signs. None for function and modifier keys.
pub fn keysym_char(s: u32) -> Option<char> {
    match s {
        0x20..=0x7e | 0xa0..=0xff => char::from_u32(s),
        0x0100_0100..=0x0110_ffff => char::from_u32(s - 0x0100_0000),
        0xffb0..=0xffb9 => char::from_u32(s - 0xffb0 + 0x30),
        0xff80 => Some(' '),
        0xffaa => Some('*'),
        0xffab => Some('+'),
        0xffad => Some('-'),
        0xffae => Some('.'),
        0xffaf => Some('/'),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(keysym: u32) -> Key {
        Key { keysym, ctrl: false, alt: false, sup: false }
    }
    fn ctrl(c: char) -> Key {
        Key { keysym: c as u32, ctrl: true, alt: false, sup: false }
    }

    #[test]
    fn opens_selected_and_typing_replaces() {
        let mut f = Field::new(dictation_core::brand::DISPLAY_NAME);
        assert!(f.all_selected());
        assert_eq!(f.key(k('Z' as u32)), Outcome::Changed);
        assert_eq!(f.text(), "Z");
        f.key(k('h' as u32));
        assert_eq!(f.key(k(XK_RETURN)), Outcome::Save("Zh".into()));
    }

    #[test]
    fn edit_keys() {
        let mut f = Field::new("abc");
        f.key(k(XK_END));
        assert!(!f.all_selected());
        f.key(k(XK_LEFT));
        f.key(k(XK_BACKSPACE));
        assert_eq!(f.text(), "ac");
        assert_eq!(f.before_cursor(), "a");
        f.key(k(XK_DELETE));
        assert_eq!(f.text(), "a");
        f.key(k(XK_HOME));
        f.key(k('x' as u32));
        assert_eq!(f.text(), "xa");
        assert_eq!(f.key(ctrl('a')), Outcome::Changed);
        assert!(f.all_selected());
        f.key(k(XK_BACKSPACE));
        assert_eq!(f.text(), "");
        assert_eq!(f.key(k(XK_ESCAPE)), Outcome::Cancel);
        assert_eq!(f.key(ctrl('v')), Outcome::Paste);
        assert_eq!(f.key(ctrl('V')), Outcome::Paste, "with Caps Lock or Shift");
    }

    #[test]
    fn emoji_and_cjk_are_one_step_each() {
        let mut f = Field::new("");
        f.insert("小明👨‍👩‍👧");
        assert_eq!(f.text(), "小明👨‍👩‍👧");
        f.key(k(XK_BACKSPACE));
        assert_eq!(f.text(), "小明", "the family emoji goes whole");
        f.key(k(XK_LEFT));
        assert_eq!(f.before_cursor(), "小");
    }

    #[test]
    fn control_characters_never_enter_and_the_cap_holds() {
        let mut f = Field::new("");
        f.insert("a\u{7}b\u{1b}[31mc\r\n");
        assert_eq!(f.text(), "ab[31mc ");
        let mut f = Field::new("");
        f.insert(&"字".repeat(40));
        assert_eq!(f.text().chars().count(), dictation_core::display_name::MAX_NAME_CHARS);
        assert_eq!(f.key(k('x' as u32)), Outcome::Ignored, "the 33rd is refused");
    }

    #[test]
    fn modifier_chords_type_nothing() {
        let mut f = Field::new("abc");
        f.key(k(XK_END));
        assert_eq!(f.key(Key { keysym: 'x' as u32, ctrl: false, alt: true, sup: false }), Outcome::Ignored);
        assert_eq!(f.key(Key { keysym: 'v' as u32, ctrl: false, alt: false, sup: true }), Outcome::Ignored);
        assert_eq!(f.key(k(0xffe9)), Outcome::Ignored, "Alt_L alone");
        assert_eq!(f.text(), "abc");
    }

    #[test]
    fn keysyms() {
        assert_eq!(keysym_char(0x41), Some('A'));
        assert_eq!(keysym_char(0xe9), Some('é'));
        assert_eq!(keysym_char(0x0100_4e2d), Some('中'));
        assert_eq!(keysym_char(0xffb7), Some('7'));
        assert_eq!(keysym_char(0xffe1), None);
    }
}
