//! The display name on the Mac (dictation-core's `display_name`, default brand.toml's display name): what the pill,
//! its menus, the rename field and the notifications call the app. A user setting in the config
//! folder's `display-name` file, read at start and again whenever the switch-file watcher sees the
//! folder change (the same kqueue that reloads cues.toml: no poll, no timer), so an edit from the
//! pill, from `dictation display-name set` or from a text editor shows at once, without a restart.
//!
//! Never a code identifier: the binary, its folders, the log's tags and the switch files keep
//! their names.

use super::counters::log;
use dictation_core::display_name as dn;
use std::sync::Mutex;

static NAME: Mutex<Option<String>> = Mutex::new(None);

fn dir() -> std::path::PathBuf {
    crate::config::get().config_dir.clone()
}

/// The file the watcher should arm.
pub fn file() -> std::path::PathBuf {
    dn::path_in(&dir())
}

/// The name in force (read once on first use, then kept current by `reload`).
pub fn current() -> String {
    let mut g = NAME.lock().unwrap_or_else(|e| e.into_inner());
    g.get_or_insert_with(|| dn::load(&dir()).unwrap_or_else(|_| dn::DEFAULT.to_string())).clone()
}

/// Reads the file again; returns true when the name changed. An invalid file keeps the name in
/// force and logs why (as cues.toml does).
pub fn reload() -> bool {
    let next = match dn::load(&dir()) {
        Ok(n) => n,
        Err(e) => {
            log(&format!("[name] {e}; keeping \"{}\"", current()));
            return false;
        }
    };
    let mut g = NAME.lock().unwrap_or_else(|e| e.into_inner());
    if g.as_deref() == Some(next.as_str()) {
        return false;
    }
    let first = g.is_none();
    *g = Some(next.clone());
    drop(g);
    if !first {
        log(&format!("[name] display name now \"{next}\""));
    }
    !first
}

/// Saves what the person typed (the pill's rename field). Empty resets to the default.
pub fn save(input: &str) -> Result<String, String> {
    let name = dn::save(&dir(), input).map_err(|e| e.to_string())?;
    log(&format!("[name] renamed to \"{name}\" from the pill"));
    *NAME.lock().unwrap_or_else(|e| e.into_inner()) = Some(name.clone());
    Ok(name)
}

/// `dictation display-name [get | set NAME | reset | check NAME]`.
pub fn cli(args: &[String]) -> i32 {
    let out = dn::cli(args, &dir());
    use std::io::Write;
    let _ = std::io::stdout().write_all(&out.stdout);
    let _ = std::io::stderr().write_all(&out.stderr);
    out.code
}
