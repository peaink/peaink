//! The key-term panel's first keys (item 644, 2026-12-16): nothing typed right after the panel opens is lost, and
//! everything typed arrives in order.
//!
//! WHY. The panel is a helper process the pill starts on a click. The click went to the pill, so for a moment after
//! its window becomes key the helper's text input is not live yet: on a Mac with macOS 26.7.3 a key that reached the
//! panel's window about 0.6 s after it opened was handed to the field editor and never inserted, while one at about
//! 1.6 s was. People type as soon as the panel appears, so the panel holds what arrives before its text input is
//! proven live and replays it, in order, once it is.
//!
//! HOW. The first key that changes the field is the probe: a key that types text, or (item 668) an editing command
//! that will change the field, since a ⌘V pressed at once was handed to the field editor and lost just as a typed key
//! was. The probe is sent on, and the field editor's state (its text, the selection, any marked text an input method
//! is composing) is compared with the state before. A change means text input is live: the gate opens and every key
//! queued behind the probe is sent at once, in order. No change within `VERIFY_S` means the key was dropped (nothing
//! else edits the field meanwhile, and a keyboard layout inserts at once, an input method within tens of
//! milliseconds): the probe is sent again. Past `CAP_S` from the open the gate opens anyway and sends everything, so a
//! field that never changes on a key (a Delete in an empty field as the first key) delays nothing for longer than
//! that. A key that changes nothing that can be seen (Esc, Return, an arrow, ⌘C, ⌘A in an empty field) is never a
//! probe, since its landing could never be seen: with nothing queued it goes on at once, behind a queue it waits its
//! turn. Once open, the gate passes every key straight on.
//!
//! This file is the rule, platform-free and unit-tested; `mac/keyterm_panel.rs` feeds it the panel's key events and
//! the field editor's state and carries out its steps.

use std::collections::VecDeque;

/// How long a probe has to change the field before it counts as dropped (seconds).
pub const VERIFY_S: f64 = 0.3;
/// How often a probe's effect is looked for meanwhile (seconds).
pub const CHECK_S: f64 = 0.02;
/// From the panel's open, the longest the gate holds keys back (seconds).
pub const CAP_S: f64 = 3.0;

/// Whether a key will change the field (and so can show that the field takes what it is sent).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// It types text, or it is an editing command that will change the field (item 668: ⌘V with text on the
    /// clipboard, ⌘X with a selection, ⌘A with the text not all selected, ⌘Z or ⇧⌘Z with something to undo or redo).
    Changes,
    /// It changes nothing that can be seen (Esc, Return, an arrow, ⌘C, an editing command with nothing to act on).
    Other,
}

/// What the panel does next.
#[derive(Debug, PartialEq)]
pub enum Step<E> {
    /// Send this key on to the field, as it would have gone without the gate.
    Send(E),
    /// Snapshot the field editor's state, then send this key: the probe.
    Probe(E),
    /// Look again in this many seconds (`observe`).
    CheckIn(f64),
}

struct InFlight<E> {
    ev: E,
    sent: f64,
}

pub struct Gate<E> {
    open: bool,
    opened_at: f64,
    queue: VecDeque<(E, Kind)>,
    probe: Option<InFlight<E>>,
}

impl<E: Clone> Gate<E> {
    /// A gate for a panel whose window became key at `now` (seconds, any monotonic clock).
    pub fn new(now: f64) -> Self {
        Gate { open: false, opened_at: now, queue: VecDeque::new(), probe: None }
    }

    /// Whether the field has been proven live (or the cap has passed): every key goes straight on.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Whether a key arriving now would wait behind others (a probe in flight or keys queued).
    pub fn holding(&self) -> bool {
        !self.open && (self.probe.is_some() || !self.queue.is_empty())
    }

    /// A key arrived at the panel's window.
    pub fn key(&mut self, ev: E, kind: Kind, now: f64) -> Vec<Step<E>> {
        if self.open {
            return vec![Step::Send(ev)];
        }
        if self.queue.is_empty() && self.probe.is_none() && now - self.opened_at >= CAP_S {
            self.open = true;
            return vec![Step::Send(ev)];
        }
        self.queue.push_back((ev, kind));
        if self.probe.is_some() {
            return Vec::new();
        }
        self.advance(now)
    }

    /// The field editor's state, looked at after a `CheckIn`: `changed` since the probe was sent.
    pub fn observe(&mut self, changed: bool, now: f64) -> Vec<Step<E>> {
        let Some(p) = self.probe.as_ref() else { return Vec::new() };
        if changed {
            self.probe = None;
            return self.open_and_flush();
        }
        if now - p.sent < VERIFY_S {
            return vec![Step::CheckIn(CHECK_S)];
        }
        // Dropped: past the cap, sent once more with everything behind it; else probed again.
        let ev = p.ev.clone();
        if now - self.opened_at >= CAP_S {
            self.probe = None;
            let mut out = vec![Step::Send(ev)];
            out.extend(self.open_and_flush());
            return out;
        }
        self.probe = Some(InFlight { ev: ev.clone(), sent: now });
        vec![Step::Probe(ev), Step::CheckIn(CHECK_S)]
    }

    /// From the head of the queue: keys that change nothing go on; the first that changes the field becomes the probe.
    fn advance(&mut self, now: f64) -> Vec<Step<E>> {
        let mut out = Vec::new();
        while let Some((ev, kind)) = self.queue.pop_front() {
            match kind {
                Kind::Other => out.push(Step::Send(ev)),
                Kind::Changes => {
                    self.probe = Some(InFlight { ev: ev.clone(), sent: now });
                    out.push(Step::Probe(ev));
                    out.push(Step::CheckIn(CHECK_S));
                    break;
                }
            }
        }
        out
    }

    fn open_and_flush(&mut self) -> Vec<Step<E>> {
        self.open = true;
        self.queue.drain(..).map(|(e, _)| Step::Send(e)).collect()
    }
}

/// Whether a key event's characters type text: at least one character, none a control character or one of the
/// function-key range AppKit gives arrows, F-keys and the like (U+F700 to U+F8FF).
pub fn types_text(chars: &str, command_or_control: bool) -> bool {
    !command_or_control && !chars.is_empty() && chars.chars().all(|c| !c.is_control() && !('\u{F700}'..='\u{F8FF}').contains(&c))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sends(steps: &[Step<char>]) -> String {
        steps
            .iter()
            .filter_map(|s| match s {
                Step::Send(c) | Step::Probe(c) => Some(*c),
                Step::CheckIn(_) => None,
            })
            .collect()
    }

    #[test]
    fn a_live_field_opens_the_gate_on_the_first_key_and_then_passes_keys_straight_on() {
        let mut g = Gate::new(0.0);
        assert_eq!(g.key('a', Kind::Changes, 0.1), vec![Step::Probe('a'), Step::CheckIn(CHECK_S)]);
        // Typed while the probe is looked at: held, in order.
        assert!(g.key('b', Kind::Changes, 0.105).is_empty());
        assert_eq!(sends(&g.observe(true, 0.12)), "b");
        assert!(g.is_open());
        assert_eq!(g.key('c', Kind::Changes, 0.2), vec![Step::Send('c')]);
    }

    #[test]
    fn a_dropped_first_key_is_sent_again_and_everything_typed_meanwhile_follows_in_order() {
        let mut g = Gate::new(0.0);
        let mut typed = sends(&g.key('h', Kind::Changes, 0.05));
        for (i, c) in "ello".chars().enumerate() {
            assert!(g.key(c, Kind::Changes, 0.06 + i as f64 * 0.01).is_empty(), "held while the probe is unproven");
        }
        // Not inserted: looked at until VERIFY_S, then probed again.
        assert_eq!(g.observe(false, 0.2), vec![Step::CheckIn(CHECK_S)]);
        let again = g.observe(false, 0.36);
        assert_eq!(again, vec![Step::Probe('h'), Step::CheckIn(CHECK_S)]);
        // The text input is live now: the probe's second send changed the field.
        typed.push_str(&sends(&g.observe(true, 0.38)));
        assert_eq!(typed, "hello");
        assert!(g.is_open());
    }

    #[test]
    fn past_the_cap_everything_goes_even_when_nothing_ever_changes() {
        let mut g = Gate::new(0.0);
        g.key('x', Kind::Changes, 0.0);
        g.key('y', Kind::Changes, 0.01);
        let mut t = 0.0;
        let mut out = Vec::new();
        while !g.is_open() {
            t += VERIFY_S;
            out = g.observe(false, t);
            assert!(t < CAP_S + 2.0 * VERIFY_S, "the gate opens by the cap");
        }
        assert_eq!(sends(&out), "xy");
    }

    #[test]
    fn keys_that_type_no_text_never_probe_and_keep_their_place() {
        let mut g = Gate::new(0.0);
        // Esc with nothing queued: on at once, the gate still closed.
        assert_eq!(g.key('\u{1b}', Kind::Other, 0.0), vec![Step::Send('\u{1b}')]);
        assert!(!g.is_open());
        g.key('a', Kind::Changes, 0.1);
        // Return behind the unproven probe waits its turn.
        assert!(g.key('\r', Kind::Other, 0.11).is_empty());
        assert_eq!(sends(&g.observe(true, 0.13)), "\r");
    }

    #[test]
    fn a_first_key_after_the_cap_goes_straight_on() {
        let mut g = Gate::new(0.0);
        assert_eq!(g.key('a', Kind::Changes, CAP_S + 0.1), vec![Step::Send('a')]);
        assert!(g.is_open());
    }

    #[test]
    fn holding_says_whether_a_key_would_wait() {
        let mut g = Gate::new(0.0);
        assert!(!g.holding());
        g.key('a', Kind::Changes, 0.0);
        assert!(g.holding());
        g.observe(true, 0.02);
        assert!(!g.holding());
    }

    #[test]
    fn a_paste_pressed_first_is_the_probe_and_typing_after_it_waits_for_it() {
        // Item 668: ⌘V (here 'V') at once, then "zor" typed before the field is live: the paste is sent again until
        // it lands, and the keys follow it, in order.
        let mut g = Gate::new(0.0);
        assert_eq!(g.key('V', Kind::Changes, 0.0), vec![Step::Probe('V'), Step::CheckIn(CHECK_S)]);
        for (i, c) in "zor".chars().enumerate() {
            assert!(g.key(c, Kind::Changes, 0.01 + i as f64 * 0.01).is_empty(), "held behind the unproven paste");
        }
        assert_eq!(g.observe(false, 0.31), vec![Step::Probe('V'), Step::CheckIn(CHECK_S)]);
        assert_eq!(sends(&g.observe(true, 0.33)), "zor");
        assert!(g.is_open());
    }

    #[test]
    fn typing_then_a_paste_at_once_keep_their_order() {
        let mut g = Gate::new(0.0);
        let mut out = sends(&g.key('B', Kind::Changes, 0.0));
        assert!(g.key('V', Kind::Changes, 0.01).is_empty(), "the paste waits behind the typed probe");
        assert!(g.key('!', Kind::Changes, 0.02).is_empty());
        out.push_str(&sends(&g.observe(true, 0.04)));
        assert_eq!(out, "BV!");
    }

    #[test]
    fn an_editing_command_with_nothing_to_act_on_goes_at_once_and_probes_nothing() {
        // ⌘C, or ⌘A in an empty field: nothing to see, so never a probe; the next typed key is.
        let mut g = Gate::new(0.0);
        assert_eq!(g.key('C', Kind::Other, 0.0), vec![Step::Send('C')]);
        assert!(!g.holding());
        assert_eq!(g.key('a', Kind::Changes, 0.01), vec![Step::Probe('a'), Step::CheckIn(CHECK_S)]);
    }

    #[test]
    fn what_types_text() {
        assert!(types_text("q", false));
        assert!(types_text("深", false));
        assert!(types_text(" ", false));
        assert!(!types_text("q", true), "a ⌘ or ⌃ shortcut");
        assert!(!types_text("", false), "a dead key");
        assert!(!types_text("\u{1b}", false), "Esc");
        assert!(!types_text("\r", false), "Return");
        assert!(!types_text("\u{7f}", false), "Delete");
        assert!(!types_text("\u{F702}", false), "an arrow");
    }
}
