//! The firewall's pure decisions, pinned by the Swift bridge's own vectors: Left/Right ⌥⌥
//! (dictation-core's `double_tap`, the port of ChatGPTDictation.swift `OptionDoubleTap(s)`) and the
//! F13 trigger (`micButtonToggles`). No clock and no I/O, so the tap callback can call them.

pub const LEFT_OPTION_KEYCODE: i64 = 58;
pub const RIGHT_OPTION_KEYCODE: i64 = 61;
/// F13: one press toggles a dictation, as Left ⌥⌥ does. It is the test and harness trigger (validate-live's
/// `f13` run, the self-test's `--trigger f13`, the tap's probes) and works for any key mapped to F13. The DJI
/// receiver no longer arrives this way: the app reads it through its device profile (`mac/devices.rs`,
/// examples/devices.toml), since 2026-12-11.
pub const F13_KEYCODE: i64 = 105;
/// NX_DEVICELALTKEYMASK / NX_DEVICERALTKEYMASK: which physical Option is down.
pub const DEVICE_LEFT_ALT_MASK: u64 = 0x20;
pub const DEVICE_RIGHT_ALT_MASK: u64 = 0x40;

/// The polish styles' quick keys as the Mac's virtual key codes name them (Events.h,
/// kVK_ANSI_1 ... kVK_ANSI_0, kVK_Tab, kVK_LeftArrow, kVK_RightArrow): physical positions, so
/// the top row's digits whatever the layout prints on them.
pub fn style_key(key_code: i64) -> dictation_core::polish_styles::Key {
    use dictation_core::polish_styles::Key;
    match key_code {
        18 => Key::Digit(1),
        19 => Key::Digit(2),
        20 => Key::Digit(3),
        21 => Key::Digit(4),
        23 => Key::Digit(5),
        22 => Key::Digit(6),
        26 => Key::Digit(7),
        28 => Key::Digit(8),
        25 => Key::Digit(9),
        29 => Key::Digit(0),
        48 => Key::Tab,
        123 => Key::Left,
        124 => Key::Right,
        _ => Key::Other,
    }
}

/// F13 toggles a dictation; key repeats never do.
pub fn mic_button_toggles(key_code: i64, autorepeat: bool) -> bool {
    key_code == F13_KEYCODE && !autorepeat
}

pub use dictation_core::double_tap::{DoubleTap, DoubleTaps, Side};

/// Both Options with this Mac's thresholds (`DICTATION_GPT_TAP_MAX_HOLD_S`, `..._MAX_GAP_S`).
pub fn option_double_taps(max_hold: f64, max_gap: f64) -> DoubleTaps {
    let mut one = DoubleTap::default();
    one.max_hold = max_hold;
    one.max_gap = max_gap;
    DoubleTaps { left: one, right: one }
}

/// `--probe-option-double-tap`: one event per line, `down <t> [dirty]`, `up <t>`, `rdown`,
/// `rup`, `key <t>`; prints `fire <t>` (left) or `fire-right <t>`. The Swift probe's grammar.
pub fn probe_option_double_tap(input: &str, max_hold: f64, max_gap: f64) -> Vec<String> {
    let mut d = option_double_taps(max_hold, max_gap);
    let mut out = Vec::new();
    for line in input.split('\n').filter(|l| !l.is_empty()) {
        let f: Vec<&str> = line.split(' ').filter(|w| !w.is_empty()).collect();
        if f.len() < 2 {
            continue;
        }
        let Ok(t) = f[1].parse::<f64>() else { continue };
        let dirty = f.len() > 2 && f[2] == "dirty";
        match f[0] {
            "down" => d.down(Side::Left, t, !dirty),
            "rdown" => d.down(Side::Right, t, !dirty),
            "up" | "rup" => {
                let side = if f[0] == "up" { Side::Left } else { Side::Right };
                if let Some(s) = d.up(side, t) {
                    out.push(format!("{}{}", if s == Side::Left { "fire " } else { "fire-right " }, f[1]));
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
    #[test]
    fn style_keys() {
        use dictation_core::polish_styles::Key;
        assert_eq!(super::style_key(18), Key::Digit(1));
        assert_eq!(super::style_key(29), Key::Digit(0));
        assert_eq!(super::style_key(23), Key::Digit(5));
        assert_eq!(super::style_key(48), Key::Tab);
        assert_eq!(super::style_key(124), Key::Right);
        assert_eq!(super::style_key(0), Key::Other);
    }

    use super::*;

    fn taps(s: &str) -> String {
        probe_option_double_tap(s, 0.25, 0.35).join(" ")
    }

    /// The vectors of inkwire/tool/test-gpt-dictate.sh, verbatim.
    #[test]
    fn swift_vectors() {
        assert_eq!(taps("down 0\nup 0.1\ndown 0.3\nup 0.4\n"), "fire 0.4");
        assert_eq!(taps("down 0\nup 0.1\ndown 0.3\nup 0.7\n"), "");
        assert_eq!(taps("down 0\nup 0.4\ndown 0.5\nup 0.6\n"), "");
        assert_eq!(taps("down 0\nup 0.1\ndown 0.6\nup 0.7\n"), "");
        assert_eq!(taps("down 0\nup 0.1\nkey 0.2\ndown 0.3\nup 0.4\n"), "");
        assert_eq!(taps("down 0 dirty\nup 0.1\ndown 0.3\nup 0.4\n"), "");
        assert_eq!(taps("down 0\nup 0.1\ndown 0.3 dirty\nup 0.4\n"), "");
        assert_eq!(taps("down 0\nup 0.1\ndown 0.3\nup 0.4\ndown 0.6\nup 0.7\n"), "fire 0.4");
        assert_eq!(taps("down 0\nup 0.1\ndown 0.3\nup 0.4\ndown 0.6\nup 0.7\ndown 0.9\nup 1.0\n"), "fire 0.4 fire 1.0");
        assert_eq!(taps("down 0\nup 0.1\ndown 5\nup 5.1\ndown 5.3\nup 5.4\n"), "fire 5.4");
        assert_eq!(taps("up 0.1\ndown 0.3\nup 0.4\n"), "");
        assert_eq!(taps("rdown 0\nrup 0.1\nrdown 0.3\nrup 0.4\n"), "fire-right 0.4");
        assert_eq!(taps("down 0\nup 0.1\nrdown 0.3\nrup 0.4\n"), "");
        assert_eq!(taps("rdown 0\nrup 0.1\ndown 0.3\nup 0.4\ndown 0.6\nup 0.7\n"), "fire 0.7");
    }

    #[test]
    fn mic_button() {
        assert!(mic_button_toggles(105, false));
        assert!(!mic_button_toggles(105, true));
        assert!(!mic_button_toggles(58, false));
    }
}
