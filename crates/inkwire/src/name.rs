//! Inkwire for Windows' display name (2026-11-29): what the pill, the idle strip, the menu and the
//! window title call the app, default brand.toml's display name. dictation-core's `display_name` owns the rules and
//! the file (`display-name` in the state folder, beside config.toml); this keeps it between
//! calls, read again only when the file's size or time changes (dictation-core's `kept`, as
//! polish.toml is), so a redraw costs one stat and nothing polls. Platform-free, so tested on
//! the Mac; the resident (resident.rs) drives it.
//!
//! A file that is refused (too long, a control character: written by hand or by another
//! system's older build) keeps the name in force, the last good one, and is logged once.

use crate::config::Config;
use dictation_core::display_name as dn;
use dictation_core::kept::{self, Kept};
use std::sync::Mutex;

/// The file's reading, refusals included, so a refused file is not parsed again on every redraw.
static KEPT: Mutex<Kept<Result<String, String>>> = Mutex::new(Kept::new());
/// The last name read, and the last refusal logged (so a refused file is logged once).
static LAST: Mutex<(Option<String>, Option<String>)> = Mutex::new((None, None));

/// The name in force now.
pub fn current(cfg: &Config) -> String {
    let path = dn::path_in(&cfg.settings_dir);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let read = kept::get(&KEPT, std::slice::from_ref(&path), || dn::load(&cfg.settings_dir).map_err(|e| e.to_string()));
    match read.as_ref() {
        Ok(n) => {
            last.0 = Some(n.clone());
            last.1 = None;
            n.clone()
        }
        Err(why) => {
            let why = why.clone();
            let keep = last.0.clone().unwrap_or_else(|| dn::DEFAULT.to_string());
            if last.1.as_deref() != Some(why.as_str()) {
                crate::logf!("[name] {} refused ({why}); keeping \"{keep}\"", path.display());
                last.1 = Some(why);
            }
            keep
        }
    }
}

/// Saves what the person typed (the rename field, the CLI): the name now in force, or why not.
pub fn save(cfg: &Config, typed: &str) -> Result<String, String> {
    match dn::save(&cfg.settings_dir, typed) {
        Ok(n) => {
            crate::logf!("[name] renamed to \"{n}\"");
            Ok(n)
        }
        Err(e) => {
            crate::logf!("[name] rename refused: {e}");
            Err(e.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_rename_refusal_keeps_the_last_good_name() {
        let d = std::env::temp_dir().join(format!("inkwire-name-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let mut c = Config::load_from(d.clone()).unwrap();
        c.state_dir = d.clone();
        c.settings_dir = d.clone();
        assert_eq!(current(&c), dictation_core::brand::DISPLAY_NAME);
        assert_eq!(save(&c, "  语音助手  ").unwrap(), "语音助手");
        assert_eq!(current(&c), "语音助手");
        assert!(save(&c, &"x".repeat(33)).is_err());
        assert_eq!(current(&c), "语音助手");
        // A hand-written file with a control character: the name in force stays.
        std::fs::write(dn::path_in(&d), "bad\u{7}name\n").unwrap();
        assert_eq!(current(&c), "语音助手");
        assert_eq!(save(&c, "").unwrap(), dictation_core::brand::DISPLAY_NAME);
        assert_eq!(current(&c), dictation_core::brand::DISPLAY_NAME);
        let _ = std::fs::remove_dir_all(&d);
    }
}
