//! Environment variables across the renames: every variable has one name per era, `DICTATION_X`
//! (brand.toml [identity] env_prefix, the neutral name, owner 2026-11-30), `VANSPEAK_X` (the
//! rename's first name) and `INKWIRE_X`; the newest name set wins. Code may name any form; a name
//! without one of the prefixes is read as it is, so every `std::env::var` in the binaries goes
//! through here and nothing else changes. The older names stay until the cleanup release (the
//! rename plan's PR 10).
//!
//! The same rule in the shell (`inkwire/tool/lib/env.sh`) and TypeScript
//! (`inkwire/tool/lib/env.ts`), so a test or a plist may set any name for any of them.

// SSoT-OK: this module is the one resolver every environment read in the binaries goes through.
use std::ffi::{OsStr, OsString};

/// The prefixes, newest first: the neutral one, then the older eras' (read as aliases).
pub const PREFIXES: [&str; 3] = [crate::brand::identity::ENV_PREFIX, "VANSPEAK_", "INKWIRE_"];
pub const NEW_PREFIX: &str = PREFIXES[0];

/// The names of `name`, newest first: `["DICTATION_X", "VANSPEAK_X", "INKWIRE_X"]` for any form,
/// `[name]` for a name with none of the prefixes.
pub fn names(name: &str) -> Vec<String> {
    match PREFIXES.iter().find_map(|p| name.strip_prefix(p)) {
        Some(rest) => PREFIXES.iter().map(|p| format!("{p}{rest}")).collect(),
        None => vec![name.to_string()],
    }
}

/// Resolves `name` with `lookup` (the environment, or a test's table): the newest name that is
/// set. Returns the name that answered and its value.
pub fn resolve_with(name: &str, lookup: impl Fn(&str) -> Option<OsString>) -> Option<(String, OsString)> {
    // No list is built: one name at a time, newest first (most reads stop at the first).
    let Some(rest) = PREFIXES.iter().find_map(|p| name.strip_prefix(p)) else {
        return lookup(name).map(|v| (name.to_string(), v));
    };
    PREFIXES.iter().find_map(|p| {
        let n = format!("{p}{rest}");
        lookup(&n).map(|v| (n, v))
    })
}

/// Where the one line about an old name goes: the shell's log, set once at start
/// ([`on_old_name`]). A process that sets none (a one-off CLI run) stays quiet.
static OLD_NAME_SINK: std::sync::OnceLock<fn(&str)> = std::sync::OnceLock::new();
/// The first old name read, until it is said; then None with `said` set.
static OLD_NAME: std::sync::Mutex<(Option<String>, bool)> = std::sync::Mutex::new((None, false));

/// Sets the function that logs the first older name (`VANSPEAK_X` or `INKWIRE_X`) this process
/// reads: one line per process, naming the variable to use instead (the aliases go at the cleanup
/// release). An old name read before this is called is said now.
pub fn on_old_name(sink: fn(&str)) {
    let _ = OLD_NAME_SINK.set(sink);
    let mut g = OLD_NAME.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(old) = g.0.take() {
        g.1 = true;
        drop(g);
        sink(&old_name_line(&old, &names(&old)[0]));
    }
}

/// The line logged when `old` answered for `new`.
pub fn old_name_line(old: &str, new: &str) -> String {
    format!("[env] {old} is read as an alias of {new}: name it {new} (the older names go at the rename's cleanup release; said once per process)")
}

fn note_old_name(answered: &str) {
    if answered.starts_with(NEW_PREFIX) || !PREFIXES.iter().any(|p| answered.starts_with(p)) {
        return;
    }
    let mut g = OLD_NAME.lock().unwrap_or_else(|e| e.into_inner());
    if g.1 || g.0.is_some() {
        return;
    }
    match OLD_NAME_SINK.get() {
        Some(sink) => {
            g.1 = true;
            drop(g);
            sink(&old_name_line(answered, &names(answered)[0]));
        }
        None => g.0 = Some(answered.to_string()),
    }
}

/// `std::env::var_os` with the alias.
pub fn var_os<K: AsRef<OsStr>>(name: K) -> Option<OsString> {
    let Some(name) = name.as_ref().to_str() else { return std::env::var_os(name) };
    let (answered, v) = resolve_with(name, |k| std::env::var_os(k))?;
    note_old_name(&answered);
    Some(v)
}

/// `std::env::var` with the alias (NotPresent when neither name is set, NotUnicode when the one
/// that answered is not UTF-8).
pub fn var<K: AsRef<OsStr>>(name: K) -> Result<String, std::env::VarError> {
    match var_os(name) {
        None => Err(std::env::VarError::NotPresent),
        Some(v) => v.into_string().map_err(std::env::VarError::NotUnicode),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn table(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let m: HashMap<String, OsString> = pairs.iter().map(|(k, v)| (k.to_string(), OsString::from(v))).collect();
        move |k| m.get(k).cloned()
    }

    #[test]
    fn names_list_every_era_newest_first() {
        let all = |r: &str| vec![format!("DICTATION_{r}"), format!("VANSPEAK_{r}"), format!("INKWIRE_{r}")];
        assert_eq!(NEW_PREFIX, "DICTATION_");
        for n in ["INKWIRE_PROFILE", "VANSPEAK_PROFILE", "DICTATION_PROFILE"] {
            assert_eq!(names(n), all("PROFILE"));
        }
        assert_eq!(names("HOME"), vec!["HOME".to_string()]);
        assert_eq!(names("EXAMPLE_VOICE_LAUNCHER"), vec!["EXAMPLE_VOICE_LAUNCHER".to_string()]);
    }

    #[test]
    fn any_one_name_alone_answers_for_every_form() {
        for set in ["INKWIRE_X", "VANSPEAK_X", "DICTATION_X"] {
            let t = table(&[(set, "v")]);
            for asked in ["INKWIRE_X", "VANSPEAK_X", "DICTATION_X"] {
                assert_eq!(resolve_with(asked, &t), Some((set.into(), "v".into())), "{set} set, {asked} asked");
            }
        }
    }

    #[test]
    fn the_newest_name_set_wins() {
        let t = table(&[("INKWIRE_X", "old"), ("VANSPEAK_X", "mid"), ("DICTATION_X", "new")]);
        assert_eq!(resolve_with("INKWIRE_X", &t).map(|r| r.1), Some("new".into()));
        let t = table(&[("INKWIRE_X", "old"), ("VANSPEAK_X", "mid")]);
        assert_eq!(resolve_with("DICTATION_X", &t).map(|r| r.1), Some("mid".into()));
        // Set but empty is set, as std::env reads it: the newer name still wins.
        let t = table(&[("INKWIRE_X", "old"), ("DICTATION_X", "")]);
        assert_eq!(resolve_with("INKWIRE_X", &t).map(|r| r.1), Some("".into()));
    }

    #[test]
    fn neither_and_unprefixed_names() {
        let t = table(&[("HOME", "/h"), ("INKWIRE_Y", "y")]);
        assert_eq!(resolve_with("DICTATION_X", &t), None);
        assert_eq!(resolve_with("HOME", &t), Some(("HOME".into(), "/h".into())));
        // An unprefixed name never borrows a prefixed one.
        assert_eq!(resolve_with("Y", &t), None);
    }

    #[test]
    fn the_old_name_line_names_the_new_variable() {
        let l = old_name_line("VANSPEAK_PROFILE", "DICTATION_PROFILE");
        assert!(l.starts_with("[env] VANSPEAK_PROFILE is read as an alias of DICTATION_PROFILE: name it DICTATION_PROFILE"));
    }

    #[test]
    fn the_process_environment_goes_through_the_alias() {
        // A name no other test uses, so setting it cannot race another test's read.
        std::env::set_var("VANSPEAK_CORE_ENV_ALIAS_TEST", "1");
        assert_eq!(var("INKWIRE_CORE_ENV_ALIAS_TEST").as_deref(), Ok("1"));
        assert_eq!(var_os("DICTATION_CORE_ENV_ALIAS_TEST"), Some("1".into()));
        std::env::remove_var("VANSPEAK_CORE_ENV_ALIAS_TEST");
        assert_eq!(var("INKWIRE_CORE_ENV_ALIAS_TEST"), Err(std::env::VarError::NotPresent));
    }
}
