//! The `hotkey` setting and the keyboard rules the low-level hook applies, pure, so tested on
//! any host.
//!
//! THE DICTATION KEY (2026-11-29
//! § 5). Not every keyboard has a Copilot key, so the setting names one or more keys, in the
//! default's priority order:
//!
//!   auto        the Copilot key AND a Right Ctrl double tap (the default: works on a 2024+ laptop
//!               and on any keyboard with a Right Ctrl, which the Copilot key replaced on many)
//!   copilot     Left Win + Left Shift + F23, as the Copilot key sends it
//!   rctrl       a Right Ctrl double tap (each tap at most 0.25 s, the second within 0.35 s)
//!   ralt        a Right Alt double tap (AltGr's injected Left Ctrl is seen through)
//!   menu        the Menu (Application) key, one press
//!   scrolllock  Scroll Lock, one press
//!   pause       Pause, one press
//!   ctrl+alt+d  a chord through RegisterHotKey (modifiers alt ctrl shift win, one key)
//!
//! Several may be joined with commas ("copilot,menu"). A single-press key is swallowed (the app
//! never sees it); a double-tapped modifier passes through (a lone Ctrl tap does nothing anywhere).
//!
//! THE QUICK KEYS DURING A CAPTURE: while a dictation records, Alt + 1-9 picks a polish style,
//! Alt + 0 picks Raw, Alt + → / ← moves to the next / previous one (dictation-core's `quick_key`;
//! never Alt+Tab, Windows' switcher). Those keys are swallowed, their key-ups and repeats too,
//! and the Alt release is masked so the app's menu bar does not open; every other key passes.

use dictation_core::double_tap::DoubleTap;
use dictation_core::polish_styles::{quick_key, Key as QKey, Mods, Quick};

pub const VK_PAUSE: u16 = 0x13;
pub const VK_LEFT: u16 = 0x25;
pub const VK_RIGHT: u16 = 0x27;
pub const VK_LWIN: u16 = 0x5B;
pub const VK_RWIN: u16 = 0x5C;
pub const VK_APPS: u16 = 0x5D;
pub const VK_F23: u16 = 0x86;
pub const VK_SCROLL: u16 = 0x91;
pub const VK_LSHIFT: u16 = 0xA0;
pub const VK_RSHIFT: u16 = 0xA1;
pub const VK_LCONTROL: u16 = 0xA2;
pub const VK_RCONTROL: u16 = 0xA3;
pub const VK_LMENU: u16 = 0xA4;
pub const VK_RMENU: u16 = 0xA5;
pub const VK_SHIFT: u16 = 0x10;
pub const VK_CONTROL: u16 = 0x11;
pub const VK_MENU: u16 = 0x12;

/// One dictation key the hook listens for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Copilot,
    /// A double tap of this modifier (VK_RCONTROL or VK_RMENU).
    DoubleTap(u16),
    /// One press of this key, swallowed (VK_APPS, VK_SCROLL, VK_PAUSE).
    Single(u16),
}

impl Key {
    /// What the pill's stop line calls it.
    pub fn label(self) -> &'static str {
        match self {
            Key::Copilot => "Copilot",
            Key::DoubleTap(VK_RCONTROL) => "Right Ctrl ×2",
            Key::DoubleTap(_) => "Right Alt ×2",
            Key::Single(VK_APPS) => "Menu key",
            Key::Single(VK_SCROLL) => "Scroll Lock",
            Key::Single(_) => "Pause",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hotkey {
    /// Keys the low-level hook listens for, in the setting's order.
    Keys(Vec<Key>),
    /// A chord registered with RegisterHotKey: modifier bits (MOD_ALT 1, MOD_CONTROL 2,
    /// MOD_SHIFT 4, MOD_WIN 8) and a virtual-key code.
    Chord { mods: u32, vk: u32 },
}

impl Hotkey {
    pub fn keys(&self) -> &[Key] {
        match self {
            Hotkey::Keys(k) => k,
            Hotkey::Chord { .. } => &[],
        }
    }
    /// The stop key as the pill names it: "Copilot / Right Ctrl ×2", "Ctrl+Alt+D".
    pub fn label(&self) -> String {
        match self {
            Hotkey::Keys(k) => k.iter().map(|k| k.label()).collect::<Vec<_>>().join(" / "),
            Hotkey::Chord { mods, vk } => {
                let mut parts: Vec<String> = [(2, "Ctrl"), (1, "Alt"), (4, "Shift"), (8, "Win")].iter().filter(|(b, _)| mods & b != 0).map(|(_, n)| n.to_string()).collect();
                parts.push(match *vk {
                    0x20 => "Space".into(),
                    v @ 0x70..=0x87 => format!("F{}", v - 0x6F),
                    v => char::from_u32(v).map(|c| c.to_string()).unwrap_or_else(|| format!("{v:#x}")),
                });
                parts.join("+")
            }
        }
    }
}

pub fn parse_hotkey(s: &str) -> Result<Hotkey, String> {
    let s = s.trim().to_ascii_lowercase();
    let named = |p: &str| -> Option<Vec<Key>> {
        Some(match p {
            "auto" => vec![Key::Copilot, Key::DoubleTap(VK_RCONTROL)],
            "copilot" => vec![Key::Copilot],
            "rctrl" => vec![Key::DoubleTap(VK_RCONTROL)],
            "ralt" => vec![Key::DoubleTap(VK_RMENU)],
            "menu" => vec![Key::Single(VK_APPS)],
            "scrolllock" => vec![Key::Single(VK_SCROLL)],
            "pause" => vec![Key::Single(VK_PAUSE)],
            _ => return None,
        })
    };
    if s.split(',').all(|p| named(p.trim()).is_some()) {
        let mut keys = Vec::new();
        for k in s.split(',').flat_map(|p| named(p.trim()).unwrap_or_default()) {
            if !keys.contains(&k) {
                keys.push(k);
            }
        }
        return Ok(Hotkey::Keys(keys));
    }
    let mut mods = 0u32;
    let mut vk = None;
    for part in s.split('+').map(str::trim) {
        match part {
            "alt" => mods |= 1,
            "ctrl" | "control" => mods |= 2,
            "shift" => mods |= 4,
            "win" => mods |= 8,
            p if p.len() == 1 && p.chars().all(|c| c.is_ascii_alphanumeric()) => vk = Some(p.to_ascii_uppercase().as_bytes()[0] as u32),
            p if p.starts_with('f') && p[1..].parse::<u32>().map(|n| (1..=24).contains(&n)).unwrap_or(false) => vk = Some(0x70 + p[1..].parse::<u32>().unwrap() - 1),
            "space" => vk = Some(0x20),
            other => return Err(format!("hotkey: unknown part {other:?} (auto, copilot, rctrl, ralt, menu, scrolllock, pause, or a chord such as ctrl+alt+d)")),
        }
    }
    match (mods, vk) {
        (m, Some(v)) if m != 0 => Ok(Hotkey::Chord { mods: m, vk: v }),
        _ => Err(format!("hotkey {s:?}: use auto, copilot, rctrl, ralt, menu, scrolllock, pause (comma-joined), or modifiers plus one key, e.g. \"ctrl+alt+d\"")),
    }
}

/// Whether the hook looks at a key at all. Normally every key but our own injected ones
/// (`OUR_EXTRA` in dwExtraInfo: the paste, the menu-mask key); with the test hook's tagged
/// triggers (a scratch resident under validate-live, config.rs) ONLY those tagged keys, so it
/// answers to the harness, which tags every key it posts, and never to the person, while the
/// installed resident, which skips tagged keys, never answers to the harness.
pub fn hook_takes(tagged_key: bool, tagged_triggers: bool) -> bool {
    tagged_key == tagged_triggers
}

/// What the hook does with one key event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    /// Never reaches an app.
    Swallow,
    /// A dictation key fired; `swallow` says whether the event is eaten.
    Toggle { swallow: bool },
    /// A polish style's quick key, swallowed.
    Style(Quick),
    /// Pass it, after injecting the unassigned "menu mask" key (vk 0xE8): an Alt (or Win) release
    /// whose press only served a swallowed key, so Windows does not open the menu bar (Start).
    MaskThenPass,
}

/// The hook's state for everything but the Copilot sequence (keys.rs keeps that as before).
#[derive(Debug, Clone)]
pub struct Rules {
    keys: Vec<Key>,
    taps: [DoubleTap; 2],
    held: [bool; 2],
    alt: bool,
    ctrl: bool,
    win: bool,
    shift: bool,
    /// A key whose press was swallowed: its repeats and key-up are swallowed too.
    swallowed: Option<u16>,
    /// An Alt press that served a swallowed quick key: its release is masked.
    alt_served: bool,
}

impl Rules {
    pub fn new(hotkey: &Hotkey) -> Rules {
        Rules { keys: hotkey.keys().to_vec(), taps: [DoubleTap::default(); 2], held: [false; 2], alt: false, ctrl: false, win: false, shift: false, swallowed: None, alt_served: false }
    }

    fn tap_slot(&self, vk: u16) -> Option<usize> {
        let i = match vk {
            VK_RCONTROL => 0,
            VK_RMENU => 1,
            _ => return None,
        };
        self.keys.contains(&Key::DoubleTap(vk)).then_some(i)
    }

    fn reset_taps(&mut self) {
        for t in &mut self.taps {
            t.reset();
        }
    }

    /// Forget half-seen keys (after the lock screen or a wake, when key-ups were never seen).
    pub fn forget(&mut self) {
        *self = Rules { keys: std::mem::take(&mut self.keys), ..Rules::new(&Hotkey::Keys(vec![])) };
    }

    /// One key event. `t` in seconds on any monotonic scale; `fake_ctrl`: the Left Ctrl AltGr
    /// injects (scan code bit 0x200); `capture`: a dictation is recording.
    pub fn event(&mut self, vk: u16, down: bool, t: f64, fake_ctrl: bool, capture: bool) -> Verdict {
        // Modifier state first (Ctrl counts AltGr's fake Left Ctrl, so AltGr+digit, which types a
        // character on international layouts, is never a pick).
        match vk {
            VK_LMENU | VK_RMENU | VK_MENU => {
                let was = self.alt;
                self.alt = down;
                if !down && was && std::mem::take(&mut self.alt_served) {
                    self.tap_side(vk, down, t);
                    return Verdict::MaskThenPass;
                }
            }
            VK_LCONTROL | VK_RCONTROL | VK_CONTROL => self.ctrl = down,
            VK_LWIN | VK_RWIN => self.win = down,
            VK_LSHIFT | VK_RSHIFT | VK_SHIFT => self.shift = down,
            _ => {}
        }
        if let Some(s) = self.swallowed {
            if s == vk {
                if !down {
                    self.swallowed = None;
                }
                return Verdict::Swallow;
            }
        }
        if vk == VK_LCONTROL && fake_ctrl {
            return Verdict::Pass; // part of AltGr: neither a tap nor a reset of the Right Alt tap
        }
        if let Some(v) = self.tap_side(vk, down, t) {
            return v;
        }
        if matches!(vk, VK_LMENU | VK_RMENU | VK_LCONTROL | VK_RCONTROL | VK_LWIN | VK_RWIN | VK_LSHIFT | VK_RSHIFT | VK_MENU | VK_CONTROL | VK_SHIFT) {
            if down {
                self.reset_taps();
            }
            return Verdict::Pass;
        }
        if down {
            self.reset_taps();
        }
        if !down {
            return Verdict::Pass;
        }
        if let Some(Key::Single(k)) = self.keys.iter().copied().find(|k| *k == Key::Single(vk)) {
            self.swallowed = Some(k);
            return Verdict::Toggle { swallow: true };
        }
        if capture {
            let key = match vk {
                0x30..=0x39 => QKey::Digit((vk - 0x30) as u8),
                VK_LEFT => QKey::Left,
                VK_RIGHT => QKey::Right,
                _ => QKey::Other,
            };
            if let Some(q) = quick_key(Mods { alt: self.alt, shift: self.shift, ctrl: self.ctrl, meta: self.win }, key, false) {
                self.swallowed = Some(vk);
                self.alt_served = true;
                return Verdict::Style(q);
            }
        }
        Verdict::Pass
    }

    /// A Right Ctrl / Right Alt event when that key is a double-tap dictation key.
    fn tap_side(&mut self, vk: u16, down: bool, t: f64) -> Option<Verdict> {
        let i = self.tap_slot(vk)?;
        if down {
            if self.held[i] {
                return Some(Verdict::Pass); // auto-repeat
            }
            self.held[i] = true;
            let others = match vk {
                VK_RCONTROL => self.alt || self.win || self.shift,
                _ => self.win || self.shift || (self.ctrl && vk != VK_RMENU),
            };
            self.taps[i].down(t, !others);
            Some(Verdict::Pass)
        } else {
            self.held[i] = false;
            Some(if self.taps[i].up(t) { Verdict::Toggle { swallow: false } } else { Verdict::Pass })
        }
    }
}

/// The idle style keys (2026-11-29, the Mac's owner: the numbered styles worked only while a
/// recording was on): Ctrl+Alt+1-9 and Ctrl+Alt+0 pick the next dictation's style between
/// dictations, through RegisterHotKey (ids `IDLE_KEY_ID` + digit). Ctrl+Alt is AltGr on many
/// European layouts, where AltGr+digit types characters (German AltGr+7 is "{", AltGr+2 "²"):
/// taking those chords would break typing. So `altgr` lists what each installed layout types for
/// Ctrl+Alt+digit (ToUnicodeEx with Ctrl and Alt held, the resident asks), and if any layout types
/// anything there, the idle keys stay off and the pill says "click" only. A digit the dictation
/// chord itself uses is left to it. Returns the digits to register, or why none.
pub const IDLE_KEY_ID: i32 = 10;

pub fn idle_key_plan(dictation: &Hotkey, altgr: &[(u8, char)]) -> Result<Vec<u8>, String> {
    if let Some((d, c)) = altgr.first() {
        return Err(format!("Ctrl+Alt+{d} types {c:?} on an installed keyboard layout (AltGr): the idle style keys stay off, click the pill instead"));
    }
    let taken = |d: u8| matches!(dictation, Hotkey::Chord { mods, vk } if *mods & 0xF == 3 && *vk == (b'0' + d) as u32);
    Ok((0..=9).filter(|d| !taken(*d)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tagged_triggers_take_only_tagged_keys_and_the_live_resident_only_untagged() {
        assert!(hook_takes(false, false), "a person's key, live resident");
        assert!(!hook_takes(true, false), "a harness (or own) key, live resident: skipped, as in 6.3.0");
        assert!(hook_takes(true, true), "a harness key, scratch resident");
        assert!(!hook_takes(false, true), "a person's key, scratch resident: never a dictation");
    }

    #[test]
    fn hotkeys() {
        assert_eq!(parse_hotkey("Copilot"), Ok(Hotkey::Keys(vec![Key::Copilot])));
        assert_eq!(parse_hotkey("auto"), Ok(Hotkey::Keys(vec![Key::Copilot, Key::DoubleTap(VK_RCONTROL)])));
        assert_eq!(parse_hotkey("copilot, menu,copilot"), Ok(Hotkey::Keys(vec![Key::Copilot, Key::Single(VK_APPS)])));
        assert_eq!(parse_hotkey("ctrl+alt+d"), Ok(Hotkey::Chord { mods: 3, vk: 'D' as u32 }));
        assert_eq!(parse_hotkey("win+shift+f23"), Ok(Hotkey::Chord { mods: 12, vk: 0x86 }));
        assert!(parse_hotkey("d").is_err());
        assert!(parse_hotkey("ctrl+banana").is_err());
        assert!(parse_hotkey("copilot,banana").is_err());
        assert_eq!(parse_hotkey("auto").unwrap().label(), "Copilot / Right Ctrl ×2");
        assert_eq!(parse_hotkey("ctrl+alt+d").unwrap().label(), "Ctrl+Alt+D");
        assert_eq!(parse_hotkey("scrolllock,pause").unwrap().label(), "Scroll Lock / Pause");
    }

    fn rules(s: &str) -> Rules {
        Rules::new(&parse_hotkey(s).unwrap())
    }

    #[test]
    fn right_ctrl_double_tap_fires_and_passes() {
        let mut r = rules("auto");
        assert_eq!(r.event(VK_RCONTROL, true, 0.0, false, false), Verdict::Pass);
        assert_eq!(r.event(VK_RCONTROL, false, 0.08, false, false), Verdict::Pass);
        assert_eq!(r.event(VK_RCONTROL, true, 0.2, false, false), Verdict::Pass);
        assert_eq!(r.event(VK_RCONTROL, true, 0.21, false, false), Verdict::Pass); // repeat
        assert_eq!(r.event(VK_RCONTROL, false, 0.28, false, false), Verdict::Toggle { swallow: false });
        // Ctrl+C typed twice is not a double tap: C resets it.
        for t in [1.0, 2.0] {
            r.event(VK_RCONTROL, true, t, false, false);
            r.event(0x43, true, t + 0.02, false, false);
            r.event(0x43, false, t + 0.04, false, false);
            assert_eq!(r.event(VK_RCONTROL, false, t + 0.06, false, false), Verdict::Pass);
        }
        // Not configured: no Right Alt double tap.
        r.event(VK_RMENU, true, 3.0, false, false);
        r.event(VK_RMENU, false, 3.05, false, false);
        r.event(VK_RMENU, true, 3.1, false, false);
        assert_eq!(r.event(VK_RMENU, false, 3.15, false, false), Verdict::Pass);
    }

    #[test]
    fn right_alt_double_tap_sees_through_altgr() {
        let mut r = rules("ralt");
        let mut last = Verdict::Pass;
        for t in [0.0, 0.2] {
            r.event(VK_LCONTROL, true, t, true, false);
            r.event(VK_RMENU, true, t, false, false);
            r.event(VK_LCONTROL, false, t + 0.05, true, false);
            last = r.event(VK_RMENU, false, t + 0.05, false, false);
        }
        assert_eq!(last, Verdict::Toggle { swallow: false });
    }

    #[test]
    fn single_keys_are_swallowed_with_their_key_up() {
        let mut r = rules("menu,scrolllock");
        assert_eq!(r.event(VK_APPS, true, 0.0, false, false), Verdict::Toggle { swallow: true });
        assert_eq!(r.event(VK_APPS, true, 0.5, false, false), Verdict::Swallow);
        assert_eq!(r.event(VK_APPS, false, 0.6, false, false), Verdict::Swallow);
        assert_eq!(r.event(VK_SCROLL, true, 1.0, false, false), Verdict::Toggle { swallow: true });
        assert_eq!(r.event(VK_PAUSE, true, 2.0, false, false), Verdict::Pass);
    }

    #[test]
    fn quick_keys_only_while_capturing_and_alt_release_masked() {
        let mut r = rules("auto");
        // Not recording: Alt+2 passes.
        r.event(VK_LMENU, true, 0.0, false, false);
        assert_eq!(r.event(0x32, true, 0.1, false, false), Verdict::Pass);
        r.event(0x32, false, 0.15, false, false);
        assert_eq!(r.event(VK_LMENU, false, 0.2, false, false), Verdict::Pass);
        // Recording: Alt+2 picks, its key-up is swallowed, the Alt release is masked.
        r.event(VK_LMENU, true, 1.0, false, true);
        assert_eq!(r.event(0x32, true, 1.1, false, true), Verdict::Style(Quick::Pick(2)));
        assert_eq!(r.event(0x32, true, 1.2, false, true), Verdict::Swallow);
        assert_eq!(r.event(0x32, false, 1.25, false, true), Verdict::Swallow);
        assert_eq!(r.event(VK_RIGHT, true, 1.3, false, true), Verdict::Style(Quick::Next));
        assert_eq!(r.event(VK_RIGHT, false, 1.35, false, true), Verdict::Swallow);
        assert_eq!(r.event(VK_LMENU, false, 1.4, false, true), Verdict::MaskThenPass);
        // AltGr+2 (fake Left Ctrl + Right Alt) types '@' on German: never a pick.
        r.event(VK_LCONTROL, true, 2.0, true, true);
        r.event(VK_RMENU, true, 2.0, false, true);
        assert_eq!(r.event(0x32, true, 2.1, false, true), Verdict::Pass);
        // Plain 2, and Shift+Alt+2, pass.
        let mut r = rules("auto");
        assert_eq!(r.event(0x32, true, 3.0, false, true), Verdict::Pass);
        r.event(VK_LMENU, true, 3.1, false, true);
        r.event(VK_LSHIFT, true, 3.1, false, true);
        assert_eq!(r.event(0x32, true, 3.2, false, true), Verdict::Pass);
    }

    #[test]
    fn idle_keys_only_where_ctrl_alt_types_nothing() {
        use super::*;
        let auto = parse_hotkey("auto").unwrap();
        assert_eq!(idle_key_plan(&auto, &[]).unwrap(), (0..=9).collect::<Vec<u8>>());
        // German: AltGr+7 is "{", AltGr+2 "²": never take Ctrl+Alt+digit there.
        let e = idle_key_plan(&auto, &[(2, '²'), (7, '{')]).unwrap_err();
        assert!(e.contains("Ctrl+Alt+2") && e.contains("click"), "{e}");
        // The dictation chord keeps its own digit.
        let chord = parse_hotkey("ctrl+alt+1").unwrap();
        assert_eq!(idle_key_plan(&chord, &[]).unwrap(), vec![0, 2, 3, 4, 5, 6, 7, 8, 9]);
        let shifted = parse_hotkey("ctrl+alt+shift+1").unwrap();
        assert_eq!(idle_key_plan(&shifted, &[]).unwrap().len(), 10);
    }
}
