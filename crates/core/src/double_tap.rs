//! The double tap that starts and stops a dictation on the Mac (Left or Right Option, held at
//! most 0.25 s each, the second pressed within 0.35 s of the first release, nothing else in
//! between), as one pure state machine for every shell that has such a key: the Mac today
//! (`OptionDoubleTap` and `OptionDoubleTaps` in `Sources/inkwire/ChatGPTDictation.swift`, the
//! reference), and Inkwire for Linux (XFCE today, GNOME next), where Alt is read from evdev
//! (`crates/linux/src/taps.rs`) or a portal. The XFCE seat's Python `taps.py` copied the same
//! rules until the Rust build replaced it (2026-11-29).
//!
//! Ported line for line from the Swift, so the three agree by construction and by test:
//! the 14 vectors of `tool/test-gpt-dictate.sh` § "left ⌥⌥ state machine" are the unit tests
//! below, and `tool/double-tap-parity.ts` runs random sequences through this module
//! (`examples/double_tap_probe.rs`, the Mac probe's line format) and through the Mac's own
//! `--probe-option-double-tap`. The side that ENDS a double tap decides what the
//! dictation becomes (the operator's choice, 2026-11-21): Left polished, Right raw.
//!
//! The caller owns the clock (seconds on any monotonic scale) and says whether another
//! modifier was held when the key went down (`clean`); any other key or modifier is a
//! `reset`. No allocation, no I/O: a key hook may call it on every event.

/// The Mac's numbers (`GPT_TAP_MAX_HOLD_S`, `GPT_TAP_MAX_GAP_S`), which `taps.py` copies.
pub const MAX_HOLD_S: f64 = 0.25;
pub const MAX_GAP_S: f64 = 0.35;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

/// One key's double tap.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DoubleTap {
    pub max_hold: f64,
    pub max_gap: f64,
    down_at: Option<f64>,
    first_up_at: Option<f64>,
}

impl Default for DoubleTap {
    fn default() -> Self {
        DoubleTap { max_hold: MAX_HOLD_S, max_gap: MAX_GAP_S, down_at: None, first_up_at: None }
    }
}

impl DoubleTap {
    /// The key went down. `clean`: no other modifier is held.
    pub fn down(&mut self, t: f64, clean: bool) {
        if !clean {
            self.reset();
            return;
        }
        if let Some(up) = self.first_up_at {
            if t - up > self.max_gap {
                self.first_up_at = None;
            }
        }
        self.down_at = Some(t);
    }

    /// The key went up. True when this release completes a double tap.
    pub fn up(&mut self, t: f64) -> bool {
        let Some(d) = self.down_at.take() else {
            self.reset();
            return false;
        };
        if t - d > self.max_hold {
            self.reset();
            return false;
        }
        if self.first_up_at.is_some() {
            self.reset();
            return true;
        }
        self.first_up_at = Some(t);
        false
    }

    /// Any other key or modifier: whatever was in progress is not a double tap.
    pub fn reset(&mut self) {
        self.down_at = None;
        self.first_up_at = None;
    }
}

/// Both sides. A tap of one side, any other modifier or any key cancels a double tap in
/// progress on the other.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct DoubleTaps {
    pub left: DoubleTap,
    pub right: DoubleTap,
}

impl DoubleTaps {
    pub fn down(&mut self, side: Side, t: f64, clean: bool) {
        match side {
            Side::Left => {
                self.right.reset();
                self.left.down(t, clean)
            }
            Side::Right => {
                self.left.reset();
                self.right.down(t, clean)
            }
        }
    }

    /// The side whose double tap this release completes, if any.
    pub fn up(&mut self, side: Side, t: f64) -> Option<Side> {
        let fired = match side {
            Side::Left => self.left.up(t),
            Side::Right => self.right.up(t),
        };
        fired.then_some(side)
    }

    pub fn reset(&mut self) {
        self.left.reset();
        self.right.reset();
    }
}

/// The Mac's `--probe-option-double-tap`, line for line: one event per line (`down <t>`,
/// `down <t> dirty` for another modifier held, `up <t>`, `rdown`, `rup`, `key <t>`); returns
/// `fire <t>` for a left double tap and `fire-right <t>` for a right one, `<t>` as written.
pub fn probe(input: &str) -> Vec<String> {
    let mut d = DoubleTaps::default();
    let mut out = Vec::new();
    for line in input.lines() {
        let f: Vec<&str> = line.split(' ').filter(|s| !s.is_empty()).collect();
        if f.len() < 2 {
            continue;
        }
        let Ok(t) = f[1].parse::<f64>() else { continue };
        let clean = !(f.len() > 2 && f[2] == "dirty");
        match f[0] {
            "down" => d.down(Side::Left, t, clean),
            "rdown" => d.down(Side::Right, t, clean),
            "up" | "rup" => {
                let side = if f[0] == "up" { Side::Left } else { Side::Right };
                if let Some(s) = d.up(side, t) {
                    out.push(format!("{} {}", if s == Side::Left { "fire" } else { "fire-right" }, f[1]));
                }
            }
            "key" => d.reset(),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn taps(v: &str) -> String {
        probe(&v.replace("\\n", "\n")).join(" ")
    }

    /// `tool/test-gpt-dictate.sh` § "left ⌥⌥ state machine", every vector, same words.
    #[test]
    fn the_macs_vectors() {
        let cases: [(&str, &str, &str); 14] = [
            ("down 0\\nup 0.1\\ndown 0.3\\nup 0.4", "fire 0.4", "two quick clean taps fire on the second release"),
            ("down 0\\nup 0.1\\ndown 0.3\\nup 0.7", "", "a second press held 0.4 s is not a tap"),
            ("down 0\\nup 0.4\\ndown 0.5\\nup 0.6", "", "a first press held 0.4 s is not a tap"),
            ("down 0\\nup 0.1\\ndown 0.6\\nup 0.7", "", "a 0.5 s gap between taps is too long"),
            ("down 0\\nup 0.1\\nkey 0.2\\ndown 0.3\\nup 0.4", "", "a key typed between the taps cancels it"),
            ("down 0 dirty\\nup 0.1\\ndown 0.3\\nup 0.4", "", "a first tap with another modifier held does not count"),
            ("down 0\\nup 0.1\\ndown 0.3 dirty\\nup 0.4", "", "a second tap with another modifier held does not count"),
            ("down 0\\nup 0.1\\ndown 0.3\\nup 0.4\\ndown 0.6\\nup 0.7", "fire 0.4", "a third tap does not fire again"),
            ("down 0\\nup 0.1\\ndown 0.3\\nup 0.4\\ndown 0.6\\nup 0.7\\ndown 0.9\\nup 1.0", "fire 0.4 fire 1.0", "four taps are two double taps"),
            ("down 0\\nup 0.1\\ndown 5\\nup 5.1\\ndown 5.3\\nup 5.4", "fire 5.4", "a stale first tap is forgotten; the next pair fires"),
            ("up 0.1\\ndown 0.3\\nup 0.4", "", "a release with no press seen does not count"),
            ("rdown 0\\nrup 0.1\\nrdown 0.3\\nrup 0.4", "fire-right 0.4", "Right Option double tap fires on its own side (raw)"),
            ("down 0\\nup 0.1\\nrdown 0.3\\nrup 0.4", "", "one tap of each Option is not a double tap"),
            ("rdown 0\\nrup 0.1\\ndown 0.3\\nup 0.4\\ndown 0.6\\nup 0.7", "fire 0.7", "a right tap then a left double tap fires left"),
        ];
        for (input, want, why) in cases {
            assert_eq!(taps(input), want, "{why}");
        }
    }

    #[test]
    fn the_limits_are_inclusive_as_on_the_mac() {
        // Swift: `t - d <= maxHold` keeps a tap (0.25 s exactly is one; dyadic times, so no
        // rounding decides it); `t - up > maxGap` forgets the first one.
        assert_eq!(taps("down 0\\nup 0.25\\ndown 0.5\\nup 0.75"), "fire 0.75");
        assert_eq!(taps("down 0\\nup 0.125\\ndown 0.5\\nup 0.625"), "", "gap 0.375 s is past 0.35");
        // Just past each limit (dyadic, so exact): 0.3515625 s gap, 0.2539062 s hold.
        assert_eq!(taps("down 0\\nup 0.125\\ndown 0.4765625\\nup 0.5"), "", "a gap 1.6 ms over the limit");
        assert_eq!(taps("down 0\\nup 0.125\\ndown 0.4609375\\nup 0.5"), "fire 0.5", "a gap 14 ms under the limit");
        assert_eq!(taps("down 0\\nup 0.25390625\\ndown 0.375\\nup 0.5"), "", "a first hold 3.9 ms over the limit");
    }

    #[test]
    fn a_held_key_or_an_unknown_line_changes_nothing() {
        let mut d = DoubleTaps::default();
        d.down(Side::Left, 0.0, true);
        assert_eq!(d.up(Side::Left, 0.1), None);
        let before = d;
        assert!(probe("bogus\nnote 1\ndown x").is_empty());
        assert_eq!(d, before);
        d.down(Side::Left, 0.3, true);
        assert_eq!(d.up(Side::Left, 0.4), Some(Side::Left));
    }
}
