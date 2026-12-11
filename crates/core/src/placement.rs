//! Where the pill lives: one setting, `[pill] placement` in the settings folder's `config.toml`,
//! the same key and values on every system (item 184, the owner's decision of 2026-12-03).
//!
//! - `"front"` (the default): the pill floats above every window, as it always has.
//! - `"behind"`: the pill stays under the windows, so it never covers anyone's work; it shows
//!   where nothing covers it (the desktop, an empty part of the screen).
//! - `"tray"`: the app lives in the system's own place for background apps (the menu bar on a
//!   Mac, the notification area on Windows, the panel's tray on Linux). Its icon says what the
//!   app is doing and its menu is the pill's menu; a small pill still appears while a dictation
//!   records and goes when the dictation is done ([`idle_pill`]).
//!
//! A system that cannot do the chosen placement right now falls back to `"front"` and says why,
//! in the words of [`why`], so every system words it the same way ([`resolve`]). What a system
//! can do is the shell's to say ([`Caps`]): some of it is a fact of the system (GNOME on Wayland
//! lets no app put its own window behind others), some of it is found at run time (a Linux panel
//! without a tray).
//!
//! The setting is the person's, so it lives in the settings folder (which may be shared between
//! computers: the same choice everywhere). Where the pill was dragged is the computer's, and lives
//! in its state folder (`crate::pill_spot`).

use toml::{Table, Value};

/// The table in `config.toml`.
pub const TABLE: &str = "pill";
/// Its fields, for each system's `layers::Known`.
pub const FIELDS: &[&str] = &["placement"];
/// The key, in `[pill]`.
pub const KEY: &str = "placement";

/// Where the pill lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Placement {
    #[default]
    Front,
    Behind,
    Tray,
}

impl Placement {
    pub const ALL: [Placement; 3] = [Placement::Front, Placement::Behind, Placement::Tray];

    /// The value in `config.toml`.
    pub fn name(self) -> &'static str {
        match self {
            Placement::Front => "front",
            Placement::Behind => "behind",
            Placement::Tray => "tray",
        }
    }

    /// A value from `config.toml`: exactly one of the names (any case, spaces trimmed).
    pub fn parse(s: &str) -> Result<Placement, String> {
        let t = s.trim().to_ascii_lowercase();
        Placement::ALL.into_iter().find(|p| p.name() == t).ok_or_else(|| format!("pill.placement must be one of \"front\", \"behind\", \"tray\" (found \"{s}\")"))
    }
}

/// `[pill] placement` from config.toml's system keys (`layers::FolderConfig::extra`): `Ok(None)`
/// when it is not set, an error (the caller places it at its line, and front applies) when the
/// value is not one of the names. Windows' older `pill = true|false` (a scalar, whether the pill
/// shows at all) says nothing about the placement.
pub fn from_extra(extra: &Table) -> Result<Option<Placement>, String> {
    match extra.get(TABLE) {
        Some(Value::Table(t)) => match t.get(KEY) {
            None => Ok(None),
            Some(Value::String(s)) => Placement::parse(s).map(Some),
            Some(other) => Err(format!("pill.placement must be a string: \"front\", \"behind\" or \"tray\" (found {})", other.type_str())),
        },
        _ => Ok(None),
    }
}

/// What this system can do now: `Ok(())`, or why not (a sentence of [`why`]). Front always works.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caps {
    pub behind: Result<(), String>,
    pub tray: Result<(), String>,
}

impl Caps {
    /// A shell that has only the floating pill.
    pub fn front_only(why_not: &str) -> Caps {
        Caps { behind: Err(why_not.to_string()), tray: Err(why_not.to_string()) }
    }
}

/// The placement asked for, the one in effect, and why they differ.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    pub requested: Placement,
    pub effective: Placement,
    pub why: Option<String>,
}

impl Resolved {
    /// The resident's log line at its start and at a reload.
    pub fn line(&self) -> String {
        match &self.why {
            None => format!("[pill] placement {}", self.effective.name()),
            Some(w) => format!("[pill] placement {} asked for, {} in effect: {w}", self.requested.name(), self.effective.name()),
        }
    }
}

/// The placement in effect for `requested` (None: the default) on a system that can do `caps`.
pub fn resolve(requested: Option<Placement>, caps: &Caps) -> Resolved {
    let requested = requested.unwrap_or_default();
    let can = match requested {
        Placement::Front => Ok(()),
        Placement::Behind => caps.behind.clone(),
        Placement::Tray => caps.tray.clone(),
    };
    match can {
        Ok(()) => Resolved { requested, effective: requested, why: None },
        Err(w) => Resolved { requested, effective: Placement::Front, why: Some(w) },
    }
}

/// Whether the pill stays on screen between dictations: never in the tray (the icon is the app
/// there; the pill shows only while a dictation runs), else as the system's own setting says.
pub fn idle_pill(effective: Placement, idle_setting: bool) -> bool {
    effective != Placement::Tray && idle_setting
}

/// The reasons, worded once for every system.
pub mod why {
    /// GNOME on Wayland: only the Shell places windows; the extension will draw the pill (item 184 E).
    pub const GNOME_BEHIND: &str = "GNOME on Wayland lets no app put its own window behind others (only the GNOME Shell extension could, which is planned)";
    /// A Linux panel with no tray.
    pub const NO_TRAY_HOST: &str = "this desktop shows no tray icons (no StatusNotifierWatcher on the session bus; on GNOME the app's extension is the tray)";
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extra(s: &str) -> Table {
        s.parse::<Table>().unwrap()
    }

    #[test]
    fn the_names_parse_exactly_and_nothing_else() {
        for p in Placement::ALL {
            assert_eq!(Placement::parse(p.name()), Ok(p));
        }
        assert_eq!(Placement::parse(" Tray "), Ok(Placement::Tray));
        assert!(Placement::parse("dock").unwrap_err().contains("\"front\", \"behind\", \"tray\""), "no Dock (owner, 2026-12-03)");
        assert!(Placement::parse("").is_err());
    }

    #[test]
    fn the_setting_is_read_from_the_pill_table() {
        assert_eq!(from_extra(&extra("")), Ok(None));
        assert_eq!(from_extra(&extra("[pill]")), Ok(None));
        assert_eq!(from_extra(&extra("[pill]\nplacement = \"behind\"")), Ok(Some(Placement::Behind)));
        assert_eq!(from_extra(&extra("pill = true")), Ok(None), "Windows' older pill = true|false says nothing about placement");
        assert!(from_extra(&extra("[pill]\nplacement = 3")).unwrap_err().contains("integer"));
        assert!(from_extra(&extra("[pill]\nplacement = \"menu bar\"")).is_err());
    }

    #[test]
    fn a_placement_the_system_cannot_do_falls_back_to_front_with_its_reason() {
        let caps = Caps { behind: Err(why::GNOME_BEHIND.into()), tray: Ok(()) };
        let r = resolve(Some(Placement::Behind), &caps);
        assert_eq!((r.requested, r.effective), (Placement::Behind, Placement::Front));
        assert_eq!(r.line(), format!("[pill] placement behind asked for, front in effect: {}", why::GNOME_BEHIND));
        let r = resolve(Some(Placement::Tray), &caps);
        assert_eq!(r.line(), "[pill] placement tray");
        assert_eq!((r.effective, r.why), (Placement::Tray, None));
        let r = resolve(None, &Caps::front_only("there is no desktop"));
        assert_eq!((r.requested, r.effective, r.why), (Placement::Front, Placement::Front, None), "the default is front, which every system can do");
        let r = resolve(Some(Placement::Tray), &Caps { behind: Ok(()), tray: Err(why::NO_TRAY_HOST.into()) });
        assert_eq!(r.why.as_deref(), Some(why::NO_TRAY_HOST));
        assert_eq!(r.line(), format!("[pill] placement tray asked for, front in effect: {}", why::NO_TRAY_HOST));
    }

    #[test]
    fn in_the_tray_the_pill_shows_only_while_a_dictation_runs() {
        assert!(!idle_pill(Placement::Tray, true));
        assert!(idle_pill(Placement::Front, true));
        assert!(idle_pill(Placement::Behind, true));
        assert!(!idle_pill(Placement::Front, false), "the system's own setting still hides it");
    }
}
