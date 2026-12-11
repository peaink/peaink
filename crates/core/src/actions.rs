//! The named dictation actions every trigger calls (item 473, the owner's decision of
//! 2026-12-11: "triggers call named actions, never fake key presses"): `toggle`, `start`, `stop`
//! and `cancel`, the same four words on every system. A key gesture (the Mac's ⌥⌥ and mic
//! button, Windows' dictation key, the Linux seat's Alt double tap), a control-socket verb, a
//! D-Bus method, the pill's ✕ and, with item 474, a device profile's button each name one of
//! them; none of them sends a key press to reach another.
//!
//! What an action does depends only on two facts the shell knows: whether a dictation records
//! (the microphone opening, recording or closing) and whether a new one may start now (each
//! system's own rule: the Linux seat waits until the last dictation is delivered, the Mac and
//! Windows leave it to the machine's [`crate::dictation::Settings::concurrent`]). [`Action::step`]
//! turns those into a [`Step`]; the shell carries it out with the [`crate::dictation::Finish`] its
//! trigger implies (the Mac's Left ⌥⌥ polishes, its Right ⌥⌥ types the words as spoken).
//! Pure, no I/O, so the table is a unit test.

/// The symbol every pill's cancel control shows, while a dictation records, transcribes or is
/// polished (item 473). The multiplication sign, which every pill's own font has (SF on the Mac,
/// Segoe UI on Windows, the Linux pill's Noto Sans CJK, GNOME's Cantarell), rather than U+2715 ✕,
/// a dingbat those fonts lack: on the Mac a symbol outside the UI font pulls a fallback font into
/// the resident (a ✎ glyph cost the Mac shell +240 KB).
pub const CANCEL_SYMBOL: &str = "\u{00D7}";

/// What the cancel control is called: its accessibility label and tooltip in English (each
/// shell's own language file may say it in another).
pub const CANCEL_LABEL: &str = "Cancel this dictation";

/// One of the named actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Start a dictation, or stop the one recording.
    Toggle,
    /// Start a dictation; refused ("busy") while one records or cannot start yet.
    Start,
    /// Stop the dictation recording; nothing when none is.
    Stop,
    /// Throw the dictation away: its recording, and any answer still to come.
    Cancel,
}

/// What the shell does for an action, given its present state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Start a dictation (the shell's own checks first: sign-in, the microphone).
    Begin,
    /// Stop the recording and transcribe it.
    End,
    /// Throw the dictation away.
    Cancel,
    /// Refused: something else is under way (a control socket answers "busy").
    Busy,
    /// Nothing to do in this state.
    Nothing,
}

impl Action {
    /// Every action, in the order the docs list them.
    pub const ALL: [Action; 4] = [Action::Toggle, Action::Start, Action::Stop, Action::Cancel];

    /// The action's name: the control socket's verb and a device profile's `action` value.
    pub fn name(self) -> &'static str {
        match self {
            Action::Toggle => "toggle",
            Action::Start => "start",
            Action::Stop => "stop",
            Action::Cancel => "cancel",
        }
    }

    /// The action a name stands for (exact, lower case), if any.
    pub fn parse(name: &str) -> Option<Action> {
        Action::ALL.into_iter().find(|a| a.name() == name)
    }

    /// What to do now: `recording` while the microphone opens, records or closes; `can_start`
    /// when the system would start a new dictation at this moment.
    pub fn step(self, recording: bool, can_start: bool) -> Step {
        match self {
            Action::Toggle if recording => Step::End,
            Action::Toggle if can_start => Step::Begin,
            Action::Toggle => Step::Nothing,
            Action::Start if !recording && can_start => Step::Begin,
            Action::Start => Step::Busy,
            Action::Stop if recording => Step::End,
            Action::Stop => Step::Nothing,
            Action::Cancel => Step::Cancel,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_name_parses_back_and_nothing_else_does() {
        for a in Action::ALL {
            assert_eq!(Action::parse(a.name()), Some(a));
        }
        for n in ["", "Toggle", "tap", "stop ", "quit", "status"] {
            assert_eq!(Action::parse(n), None, "{n:?}");
        }
    }

    #[test]
    fn the_table() {
        use Action::*;
        // (action, recording, can_start) -> step
        let rows = [
            (Toggle, false, true, Step::Begin),
            (Toggle, true, false, Step::End),
            (Toggle, true, true, Step::End),
            (Toggle, false, false, Step::Nothing),
            (Start, false, true, Step::Begin),
            (Start, true, true, Step::Busy),
            (Start, true, false, Step::Busy),
            (Start, false, false, Step::Busy),
            (Stop, true, false, Step::End),
            (Stop, true, true, Step::End),
            (Stop, false, true, Step::Nothing),
            (Stop, false, false, Step::Nothing),
            (Cancel, false, false, Step::Cancel),
            (Cancel, true, false, Step::Cancel),
            (Cancel, false, true, Step::Cancel),
        ];
        for (a, rec, can, want) in rows {
            assert_eq!(a.step(rec, can), want, "{a:?} recording={rec} can_start={can}");
        }
    }
}
