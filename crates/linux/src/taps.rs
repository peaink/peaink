//! evdev key events into the core's double tap ([`dictation_core::double_tap`], the Mac's
//! `OptionDoubleTaps` line for line): what the Python client's `taps.py` did on the first Linux seat,
//! with the rules themselves in the core and only the evdev side here.
//!
//! The mapping (`taps.py`'s semantics, checked below against a port of `taps.py` itself on
//! random sequences that include autorepeat, stray releases and other keys):
//! - the polished key is the core's Left side, the raw key its Right (the side that ENDS a
//!   double tap decides the dictation); in the `--learn` mode ([`Keys::Any`]) every key is a tap
//!   key, and a different key than the last one starts over;
//! - a press of a tap key while no tap key is down is `down(side, t, clean)`, `clean` when no
//!   other key is held; its release is `up(side, t)`;
//! - any other press (another key, or the second tap key while one is down) is held and is a
//!   `reset`; autorepeat of any key is a `reset` (a tap key held long enough to repeat is not a
//!   tap); a release of a held key only forgets it.
//!
//! A release missed while a keyboard was unplugged would leave a key held forever and block
//! every tap, so before a tap-key press with keys held the shell re-reads the keys really down
//! (EVIOCGKEY) and calls [`Taps::forget_released`].

use dictation_core::double_tap::{DoubleTaps, Side};

pub const PRESS: i32 = 1;
pub const RELEASE: i32 = 0;
pub const REPEAT: i32 = 2;

pub const KEY_LEFTALT: u16 = 56;
pub const KEY_RIGHTALT: u16 = 100;

/// Which keys are tap keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keys {
    /// The polished key (the core's Left) and the raw key (its Right).
    These { polished: u16, raw: u16 },
    /// Any key (`--learn`).
    Any,
}

#[derive(Debug, Clone, Default)]
pub struct Taps {
    taps: DoubleTaps,
    /// The tap key physically down, if one is.
    down: Option<u16>,
    /// In the `Any` mode, the key the core's state belongs to.
    any: Option<u16>,
    /// Other keys down (a few at most).
    held: Vec<u16>,
}

impl Taps {
    /// True while other keys are marked held (the shell then re-reads the real key state).
    pub fn has_held(&self) -> bool {
        !self.held.is_empty()
    }

    /// Keep only the held keys that are really down.
    pub fn forget_released(&mut self, really_down: impl Fn(u16) -> bool) {
        self.held.retain(|k| really_down(*k));
    }

    fn side(keys: Keys, code: u16) -> Option<Side> {
        match keys {
            Keys::These { polished, .. } if code == polished => Some(Side::Left),
            Keys::These { raw, .. } if code == raw => Some(Side::Right),
            Keys::These { .. } => None,
            Keys::Any => Some(Side::Left),
        }
    }

    /// One key event (`value`: 1 press, 0 release, 2 autorepeat; `t` in seconds, the event's
    /// own timestamp). Returns the key whose double tap this event completes.
    pub fn event(&mut self, keys: Keys, t: f64, code: u16, value: i32) -> Option<u16> {
        match value {
            PRESS => {
                if let (Some(side), None) = (Self::side(keys, code), self.down) {
                    if keys == Keys::Any && self.any != Some(code) {
                        self.taps.reset();
                        self.any = Some(code);
                    }
                    self.down = Some(code);
                    self.taps.down(side, t, self.held.is_empty());
                } else {
                    if !self.held.contains(&code) {
                        self.held.push(code);
                    }
                    self.taps.reset();
                }
                None
            }
            RELEASE => {
                if self.down == Some(code) {
                    self.down = None;
                    let side = Self::side(keys, code)?;
                    return self.taps.up(side, t).map(|_| code);
                }
                self.held.retain(|k| *k != code);
                None
            }
            REPEAT => {
                self.taps.reset();
                None
            }
            _ => None,
        }
    }
}

// ── The self-test (`--selftest`): the Python client's vectors ──────────────────────────────

const L: u16 = KEY_LEFTALT;
const R: u16 = KEY_RIGHTALT;
const A: u16 = 30;
const CTRL: u16 = 29;
const TAB: u16 = 15;
const ALTS: Keys = Keys::These { polished: L, raw: R };

/// (t, code, value)
type Ev = (f64, u16, i32);
/// One test vector: (name, events, expected double taps as (ms, key)).
type Vector = (&'static str, Vec<Ev>, Vec<(i64, u16)>);

fn taps(specs: &[(u16, f64, f64)]) -> Vec<Ev> {
    let mut evs: Vec<Ev> = specs.iter().flat_map(|&(k, p, r)| [(p, k, PRESS), (r, k, RELEASE)]).collect();
    evs.sort_by(|a, b| a.0.total_cmp(&b.0));
    evs
}

/// Run events through a fresh detector; (time in ms, key) of each double tap.
pub fn run(events: &[Ev], keys: Keys) -> Vec<(i64, u16)> {
    let mut s = Taps::default();
    events.iter().filter_map(|&(t, code, value)| s.event(keys, t, code, value).map(|k| ((t * 1000.0).round() as i64, k))).collect()
}

/// (name, events, expected double taps as (ms, key)): `taps.py`'s `VECTORS`.
pub fn vectors() -> Vec<Vector> {
    let mut between = taps(&[(L, 0.00, 0.08), (L, 0.25, 0.30)]);
    between.extend([(0.12, A, PRESS), (0.15, A, RELEASE)]);
    between.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut modifier = vec![(0.0, CTRL, PRESS)];
    modifier.extend(taps(&[(L, 0.10, 0.15), (L, 0.25, 0.30)]));
    modifier.push((0.40, CTRL, RELEASE));
    vec![
        ("two quick clean taps fire", taps(&[(L, 0.00, 0.08), (L, 0.20, 0.28)]), vec![(280, L)]),
        ("a long hold does not fire", taps(&[(L, 0.00, 0.40), (L, 0.50, 0.58)]), vec![]),
        ("second hold too long does not fire", taps(&[(L, 0.00, 0.08), (L, 0.20, 0.50)]), vec![]),
        ("a long gap does not fire", taps(&[(L, 0.00, 0.08), (L, 0.50, 0.58)]), vec![]),
        ("gap just under the limit (0.34 s) fires", taps(&[(L, 0.00, 0.10), (L, 0.44, 0.50)]), vec![(500, L)]),
        ("gap just over the limit (0.36 s) does not fire", taps(&[(L, 0.00, 0.10), (L, 0.46, 0.50)]), vec![]),
        ("holds just under the limit (0.24 s) fire", taps(&[(L, 0.00, 0.24), (L, 0.30, 0.54)]), vec![(540, L)]),
        ("a hold just over the limit (0.26 s) does not fire", taps(&[(L, 0.00, 0.10), (L, 0.20, 0.46)]), vec![]),
        ("a key between cancels", between, vec![]),
        ("another modifier held cancels", modifier, vec![]),
        ("a key pressed during a tap cancels", vec![(0.00, L, PRESS), (0.05, A, PRESS), (0.08, L, RELEASE), (0.10, A, RELEASE), (0.20, L, PRESS), (0.25, L, RELEASE)], vec![]),
        ("a third tap does not fire again", taps(&[(L, 0.00, 0.05), (L, 0.15, 0.20), (L, 0.30, 0.35)]), vec![(200, L)]),
        ("four taps are two double taps", taps(&[(L, 0.00, 0.05), (L, 0.15, 0.20), (L, 0.30, 0.35), (L, 0.45, 0.50)]), vec![(200, L), (500, L)]),
        ("one tap of each side is not a double tap", taps(&[(L, 0.00, 0.05), (R, 0.15, 0.20)]), vec![]),
        ("a right double tap fires right", taps(&[(R, 0.00, 0.05), (R, 0.15, 0.20)]), vec![(200, R)]),
        ("left, then a right double tap fires right only", taps(&[(L, 0.00, 0.05), (R, 0.15, 0.20), (R, 0.30, 0.35)]), vec![(350, R)]),
        ("a stale first tap is forgotten, the next pair fires", taps(&[(L, 0.00, 0.05), (L, 1.00, 1.05), (L, 1.20, 1.25)]), vec![(1250, L)]),
        ("autorepeat of a held Alt never fires", vec![(0.0, L, PRESS), (0.5, L, REPEAT), (0.53, L, REPEAT), (0.6, L, RELEASE), (0.7, L, PRESS), (0.75, L, RELEASE)], vec![]),
        ("Alt used as a modifier (Alt+Tab) never fires", vec![(0.0, L, PRESS), (0.05, TAB, PRESS), (0.08, TAB, RELEASE), (0.10, L, RELEASE), (0.20, L, PRESS), (0.25, L, RELEASE)], vec![]),
        ("both Alts down together do not fire", vec![(0.0, L, PRESS), (0.02, R, PRESS), (0.05, R, RELEASE), (0.06, L, RELEASE), (0.15, L, PRESS), (0.2, L, RELEASE)], vec![]),
    ]
}

/// Every vector plus the learn mode; one line per check, and whether all passed.
pub fn selftest() -> (bool, Vec<String>) {
    let mut ok = true;
    let mut lines = Vec::new();
    for (name, evs, want) in vectors() {
        let got = run(&evs, ALTS);
        let good = got == want;
        ok &= good;
        lines.push(if good { format!("ok   {name}") } else { format!("FAIL {name}: got {got:?}, want {want:?}") });
    }
    let got = run(&taps(&[(A, 0.0, 0.05), (A, 0.15, 0.2)]), Keys::Any);
    let good = got == vec![(200, A)];
    ok &= good;
    lines.push(format!("{} learn mode: any key double tap fires ({got:?})", if good { "ok  " } else { "FAIL" }));
    (ok, lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The retired Python client's `taps.py` `step` (`taps.py`, before the
    /// Rust port), rule for rule: the reference the mapping above is held to (the core's
    /// rules are held to the Mac's by `tool/double-tap-parity.ts`).
    mod python {
        use super::super::{PRESS, RELEASE, REPEAT};
        const TAP_MAX_HOLD: f64 = 0.25;
        const DOUBLE_GAP: f64 = 0.35;

        #[derive(Clone, Default)]
        pub struct State {
            down_key: Option<u16>,
            down_t: f64,
            down_clean: bool,
            pending_key: Option<u16>,
            pending_release_t: f64,
            held: Vec<u16>,
        }

        /// `tap_keys`: None for any key.
        pub fn step(s: &State, t: f64, code: u16, value: i32, tap_keys: Option<&[u16]>) -> (State, Option<u16>) {
            let is_tap_key = tap_keys.is_none_or(|k| k.contains(&code));
            let mut n = s.clone();
            match value {
                REPEAT => {
                    if Some(code) == s.down_key {
                        n.down_clean = false;
                    } else {
                        n.pending_key = None;
                        if s.down_key.is_some() {
                            n.down_clean = false;
                        }
                    }
                    (n, None)
                }
                PRESS => {
                    if is_tap_key && s.down_key.is_none() {
                        let mut pending = s.pending_key;
                        if pending.is_some_and(|p| p != code || t - s.pending_release_t > DOUBLE_GAP) {
                            pending = None;
                        }
                        let clean = s.held.is_empty();
                        if !clean {
                            pending = None;
                        }
                        n.down_key = Some(code);
                        n.down_t = t;
                        n.down_clean = clean;
                        n.pending_key = pending;
                        return (n, None);
                    }
                    if !n.held.contains(&code) {
                        n.held.push(code);
                    }
                    n.pending_key = None;
                    n.down_clean = false;
                    (n, None)
                }
                RELEASE => {
                    if Some(code) == s.down_key {
                        let is_tap = s.down_clean && (t - s.down_t) <= TAP_MAX_HOLD;
                        n.down_key = None;
                        n.down_t = 0.0;
                        n.down_clean = false;
                        if !is_tap {
                            n.pending_key = None;
                            return (n, None);
                        }
                        if s.pending_key == Some(code) {
                            n.pending_key = None;
                            n.pending_release_t = 0.0;
                            return (n, Some(code));
                        }
                        n.pending_key = Some(code);
                        n.pending_release_t = t;
                        return (n, None);
                    }
                    n.held.retain(|k| *k != code);
                    (n, None)
                }
                _ => (n, None),
            }
        }
    }

    fn python_run(evs: &[Ev], tap_keys: Option<&[u16]>) -> Vec<(i64, u16)> {
        let mut s = python::State::default();
        let mut out = Vec::new();
        for &(t, code, value) in evs {
            let (n, f) = python::step(&s, t, code, value, tap_keys);
            s = n;
            if let Some(k) = f {
                out.push(((t * 1000.0).round() as i64, k));
            }
        }
        out
    }

    #[test]
    fn every_vector_of_the_python_client_passes() {
        let (ok, lines) = selftest();
        assert!(ok, "{}", lines.join("\n"));
        assert_eq!(lines.len(), 21);
        for (name, evs, want) in vectors() {
            assert_eq!(python_run(&evs, Some(&[L, R])), want, "the reference itself: {name}");
        }
    }

    /// A small linear congruential generator, so a failure replays from its seed.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            self.0 >> 33
        }
        fn pick<T: Copy>(&mut self, xs: &[T]) -> T {
            xs[(self.next() % xs.len() as u64) as usize]
        }
    }

    /// Random keyboards: the two Alts, another key and Ctrl, presses held for and spaced by
    /// times either side of both limits, autorepeat, and releases of keys never pressed.
    fn sequence(r: &mut Lcg) -> Vec<Ev> {
        const TIMES: [f64; 11] = [0.001, 0.05, 0.15, 0.24, 0.249, 0.251, 0.3, 0.349, 0.351, 0.5, 2.0];
        let mut t = 0.0;
        let mut evs = Vec::new();
        let mut down: Vec<u16> = Vec::new();
        for _ in 0..(4 + r.next() % 14) {
            t += r.pick(&TIMES);
            let code = r.pick(&[L, L, L, R, R, A, CTRL]);
            match r.next() % 10 {
                // Most steps are a whole tap: a press, its hold, its release.
                0..=5 if !down.contains(&code) => {
                    evs.push((t, code, PRESS));
                    t += r.pick(&TIMES);
                    evs.push((t, code, RELEASE));
                }
                6 => evs.push((t, code, REPEAT)),
                7 => evs.push((t, code, RELEASE)),
                _ if down.contains(&code) => {
                    down.retain(|k| *k != code);
                    evs.push((t, code, RELEASE));
                }
                _ => {
                    down.push(code);
                    evs.push((t, code, PRESS));
                }
            }
        }
        evs
    }

    #[test]
    fn the_mapping_onto_the_core_agrees_with_taps_py_on_random_sequences() {
        let mut r = Lcg(7);
        let mut fired = 0;
        for i in 0..20_000 {
            let evs = sequence(&mut r);
            let want = python_run(&evs, Some(&[L, R]));
            assert_eq!(run(&evs, ALTS), want, "sequence {i}: {evs:?}");
            assert_eq!(run(&evs, Keys::Any), python_run(&evs, None), "learn mode, sequence {i}: {evs:?}");
            fired += want.len();
        }
        assert!(fired > 1000, "too few double taps to mean anything: {fired}");
    }

    #[test]
    fn a_missed_release_is_forgotten_once_the_real_state_is_read() {
        // A's release was lost: A stays marked held and would block every tap.
        let mut s = Taps::default();
        s.event(ALTS, 0.0, A, PRESS);
        assert!(s.has_held());
        let mut stale = s.clone();
        s.forget_released(|_| false);
        let fire = |s: &mut Taps| taps(&[(L, 1.0, 1.05), (L, 1.15, 1.2)]).into_iter().find_map(|(t, c, v)| s.event(ALTS, t, c, v));
        assert_eq!(fire(&mut s), Some(L));
        // Without the re-read, the same taps do not fire.
        assert_eq!(fire(&mut stale), None);
    }

    #[test]
    fn learned_keys_map_polished_to_left_and_raw_to_right() {
        let keys = Keys::These { polished: 97, raw: 54 };
        assert_eq!(run(&taps(&[(97, 0.0, 0.05), (97, 0.15, 0.2)]), keys), vec![(200, 97)]);
        assert_eq!(run(&taps(&[(54, 0.0, 0.05), (54, 0.15, 0.2)]), keys), vec![(200, 54)]);
        assert_eq!(run(&taps(&[(L, 0.0, 0.05), (L, 0.15, 0.2)]), keys), vec![]);
    }
}
