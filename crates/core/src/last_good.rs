//! The last good set: whether a reload of a person's settings file replaces what is live, or keeps
//! it (2026-12-02). Every system's app asks this before it swaps a live set of hotkeys for the one
//! it just read, so a reload can never leave the person with nothing.
//!
//! WHY. On 2026-12-02 a Mac's settings pointed at a hotkeys file inside a temporary folder that was
//! then deleted. The file watcher saw the change, the reload read no file, merged nothing, and
//! registered "none": every global hotkey was dead for two hours until the app restarted. A parse
//! error was already kept (the old set stayed); a missing or emptied file was not.
//!
//! THE RULE. A reload keeps the live set when
//!   - the person's file was there at the last apply and is gone now (deleted, renamed away, or a
//!     folder it lived in removed), or
//!   - the new set has no entries while the live one has some (an emptied or truncated file, every
//!     entry disabled, or a save caught half-written).
//!
//! A start (nothing live yet) always applies what it read: there is nothing to keep, and the app
//! says so loudly when that is nothing. To turn every hotkey off on purpose, empty the file and
//! restart the app. A parse error never reaches this function: the caller keeps the live set and
//! reports the error itself.

/// What a load of the settings produced, as far as this rule cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Snapshot {
    /// Entries that would be live (enabled ones).
    pub entries: usize,
    /// Whether the person's own file was read (it existed).
    pub own_file: bool,
}

/// The verdict for one reload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Replace the live set with the new one.
    Apply,
    /// Keep the live set; the reason is the line to log, already naming what was kept.
    Keep(String),
}

/// Whether `next` replaces `live` (None: nothing applied yet, a start). `what` names the file in the
/// reason ("hotkeys.toml").
pub fn decide(live: Option<Snapshot>, next: Snapshot, what: &str) -> Verdict {
    let Some(live) = live else {
        return Verdict::Apply;
    };
    if live.own_file && !next.own_file {
        return Verdict::Keep(format!(
            "{what} is gone (deleted, moved, or its folder removed) -- keeping the {} live entr{}",
            live.entries,
            if live.entries == 1 { "y" } else { "ies" }
        ));
    }
    if next.entries == 0 && live.entries > 0 {
        return Verdict::Keep(format!(
            "{what} now yields no entries (emptied, half-written, or every entry disabled) -- keeping the {} live entr{}; restart the app to turn them all off",
            live.entries,
            if live.entries == 1 { "y" } else { "ies" }
        ));
    }
    Verdict::Apply
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn s(entries: usize, own_file: bool) -> Snapshot {
        Snapshot { entries, own_file }
    }

    #[test]
    fn a_start_applies_whatever_it_read_even_nothing() {
        assert_eq!(decide(None, s(0, false), "hotkeys.toml"), Verdict::Apply);
        assert_eq!(decide(None, s(35, true), "hotkeys.toml"), Verdict::Apply);
    }

    #[test]
    fn a_vanished_file_keeps_the_live_set() {
        // The 2026-12-02 incident: the file's folder was removed, the reload merged nothing.
        let v = decide(Some(s(35, true)), s(0, false), "hotkeys.toml");
        assert!(matches!(&v, Verdict::Keep(r) if r.contains("hotkeys.toml is gone") && r.contains("35 live entries")), "{v:?}");
        // Gone, even when built-in defaults still yield some entries: the person's set stays.
        assert!(matches!(decide(Some(s(35, true)), s(1, false), "hotkeys.toml"), Verdict::Keep(_)));
    }

    #[test]
    fn zero_entries_keeps_the_live_set() {
        let v = decide(Some(s(1, true)), s(0, true), "hotkeys.toml");
        assert!(matches!(&v, Verdict::Keep(r) if r.contains("no entries") && r.contains("1 live entry;")), "{v:?}");
    }

    #[test]
    fn ordinary_changes_apply() {
        assert_eq!(decide(Some(s(35, true)), s(25, true), "hotkeys.toml"), Verdict::Apply);
        assert_eq!(decide(Some(s(25, true)), s(26, true), "hotkeys.toml"), Verdict::Apply);
        // A first file appears where there was none (built-in only before).
        assert_eq!(decide(Some(s(0, false)), s(3, true), "hotkeys.toml"), Verdict::Apply);
        // Nothing live and still nothing: no change worth keeping.
        assert_eq!(decide(Some(s(0, false)), s(0, false), "hotkeys.toml"), Verdict::Apply);
        assert_eq!(decide(Some(s(0, true)), s(0, true), "hotkeys.toml"), Verdict::Apply);
    }
}
