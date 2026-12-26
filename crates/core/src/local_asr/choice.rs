//! Whether the person chose the local engine, and the engine that serves the choice, the same on every system.
//!
//! The setting is `config.toml`'s `[engine]` table: `speech = "local"` chooses it, `local_model` names the model
//! (default: [`super::catalog::DEFAULT`], 0.6B on every computer), and `local_idle_s` how long the helper stays loaded
//! after a dictation (default [`DEFAULT_IDLE_S`]). It is read only by builds with the
//! `local-asr` feature; a public build treats `[engine]` as an unknown key, as `config check` says.
//!
//! When the person chose the local engine and it cannot run (the model not downloaded, changed, or the helper
//! missing), [`resolve`] answers an error to show, never `None`: the dictation must fail with that message rather
//! than go to another engine the person did not choose.

use super::catalog::{self, Model};
use super::download;
use super::engine::{Config, LocalEngine, KEPT};
use crate::transcriber::{Error, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use toml::{Table, Value};

pub const TABLE: &str = "engine";
/// How long the helper stays loaded after the last dictation when `local_idle_s` is not set: 5 minutes (the plan's
/// choice, Handy's default). The screen says it in words ([`idle_words`]).
pub const DEFAULT_IDLE_S: u64 = 300;
pub const FIELDS: &[&str] = &["speech", "local_model", "local_idle_s"];
/// The running helper's process id and path, in the models folder (written by the engine, read by the screen).
pub const PID_FILE: &str = "helper.pid";
/// The helper's file name on this system.
pub const HELPER: &str = if cfg!(windows) { "dictation-local-asr.exe" } else { "dictation-local-asr" };

/// The person's choice, read from config.toml's system keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub model: &'static Model,
    pub idle_s: u64,
}

/// `Ok(None)`: another engine. `Ok(Some)`: the local engine with this model. `Err`: a value that cannot be used.
pub fn from_extra(extra: &Table) -> Result<Option<Choice>, String> {
    let Some(Value::Table(t)) = extra.get(TABLE) else { return Ok(None) };
    match t.get("speech") {
        Some(Value::String(s)) if s == "local" => {}
        Some(Value::String(_)) | None => return Ok(None),
        Some(other) => return Err(format!("engine.speech must be a string (found {})", other.type_str())),
    }
    let model = match t.get("local_model") {
        None => catalog::DEFAULT,
        Some(Value::String(id)) => catalog::find(id).ok_or_else(|| format!("engine.local_model: no model {id:?} (choose one of: {})", catalog::MODELS.iter().map(|m| m.id).collect::<Vec<_>>().join(", ")))?,
        Some(other) => return Err(format!("engine.local_model must be a string (found {})", other.type_str())),
    };
    let idle_s = match t.get("local_idle_s") {
        None => DEFAULT_IDLE_S,
        Some(Value::Integer(n)) if *n >= 0 => *n as u64,
        Some(other) => return Err(format!("engine.local_idle_s must be a whole number of seconds (found {other})")),
    };
    Ok(Some(Choice { model, idle_s }))
}

/// How long the helper stays loaded after a dictation, as config.toml sets it (`local_idle_s`, whichever engine is
/// chosen now, since the screen describes the local engine before it is chosen); the default when unset or wrong.
pub fn idle_s(extra: &Table) -> u64 {
    match extra.get(TABLE).and_then(|t| t.get("local_idle_s")) {
        Some(Value::Integer(n)) if *n >= 0 => *n as u64,
        _ => DEFAULT_IDLE_S,
    }
}

/// When the helper gives its memory back, in plain words: "5 minutes after your last dictation".
pub fn idle_words(idle_s: u64) -> String {
    match idle_s {
        0 => "as soon as each dictation is done".into(),
        1 => "1 second after your last dictation".into(),
        60 => "1 minute after your last dictation".into(),
        s if s % 60 == 0 => format!("{} minutes after your last dictation", s / 60),
        s => format!("{s} seconds after your last dictation"),
    }
}

/// Where the helper is: `forced` (the shell's `DICTATION_LOCAL_ASR_HELPER`), else beside the running binary, else in
/// the Mac bundle's `Contents/Helpers`, else the state folder's `local-asr/bin` (a helper downloaded on the person's
/// choice, only while it is the file that was checked: [`super::helper::usable`]). The first that exists; None when
/// none does.
pub fn helper_path(forced: Option<PathBuf>, exe: &Path, models: &Path) -> Option<PathBuf> {
    if let Some(f) = forced {
        return f.is_file().then_some(f);
    }
    let dir = exe.parent()?;
    let mut tries = vec![dir.join(HELPER)];
    if dir.file_name().is_some_and(|n| n == "MacOS") {
        tries.push(dir.parent()?.join("Helpers").join(HELPER));
    }
    tries.into_iter().find(|p| p.is_file()).or_else(|| super::helper::usable(models, super::helper::pin(exe).as_ref()))
}

static SHARED: Mutex<Option<(PathBuf, PathBuf, u64, Arc<LocalEngine>)>> = Mutex::new(None);

/// The engine for the person's choice, or why it cannot run, or None for another engine. One engine per process
/// while the helper, model and idle time stay the same (so at most one helper); a changed choice stops the old one.
/// `config` reads config.toml's system keys again at every call, so a change applies to the next dictation.
pub fn resolve(extra: &Table, models: &Path, helper: Option<PathBuf>, log_file: Option<PathBuf>, log: fn(&str)) -> Option<Result<Arc<LocalEngine>, Error>> {
    let fail = |m: String| Some(Err(Error::new(ErrorKind::Provider, m)));
    let choice = match from_extra(extra) {
        Ok(None) => return None,
        Ok(Some(c)) => c,
        Err(why) => return fail(format!("The local speech engine's setting is wrong: {why}. {KEPT}")),
    };
    let weights = match download::check(models, choice.model) {
        Ok(p) => p,
        Err(u) => return fail(format!("{} {KEPT}", u.message(choice.model))),
    };
    let Some(helper) = helper else {
        return fail(format!("The local speech engine's helper ({HELPER}) is not installed with this app. {KEPT}"));
    };
    let mut g = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((h, m, idle, e)) = g.as_ref() {
        if *h == helper && *m == weights && *idle == choice.idle_s {
            return Some(Ok(e.clone()));
        }
        e.stop();
    }
    let mut cfg = Config::new(helper.clone(), weights.clone());
    cfg.idle_exit = std::time::Duration::from_secs(choice.idle_s);
    cfg.log_file = log_file;
    cfg.pid_file = Some(models.join(PID_FILE));
    let engine = Arc::new(LocalEngine::new(cfg, Box::new(move |s| log(s))));
    *g = Some((helper, weights, choice.idle_s, engine.clone()));
    Some(Ok(engine))
}

/// Stops the shared engine's helper, if any (before a model is removed, or the choice changes).
pub fn stop_shared() {
    if let Some((_, _, _, e)) = SHARED.lock().unwrap_or_else(|e| e.into_inner()).take() {
        e.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extra(s: &str) -> Table {
        s.parse::<Table>().unwrap()
    }

    #[test]
    fn the_setting_chooses_and_names_the_model() {
        assert_eq!(from_extra(&Table::new()), Ok(None));
        assert_eq!(from_extra(&extra("[engine]\nspeech = \"chatgpt\"")), Ok(None));
        let c = from_extra(&extra("[engine]\nspeech = \"local\"")).unwrap().unwrap();
        assert_eq!((c.model.id, c.idle_s), ("qwen3-asr-0.6b", 300));
        assert_eq!(c.model.id, catalog::DEFAULT.id, "0.6B on every computer, whatever its memory");
        let c = from_extra(&extra("[engine]\nspeech = \"local\"\nlocal_model = \"qwen3-asr-0.6b\"\nlocal_idle_s = 30")).unwrap().unwrap();
        assert_eq!((c.model.id, c.idle_s), ("qwen3-asr-0.6b", 30));
        assert!(from_extra(&extra("[engine]\nspeech = \"local\"\nlocal_model = \"big\"")).unwrap_err().contains("no model \"big\""));
        assert!(from_extra(&extra("[engine]\nspeech = 1")).unwrap_err().contains("must be a string"));
    }

    #[test]
    fn the_idle_time_in_words() {
        assert_eq!(idle_s(&Table::new()), 300);
        assert_eq!(idle_s(&extra("[engine]\nlocal_idle_s = 60")), 60, "read before the engine is chosen");
        assert_eq!(idle_s(&extra("[engine]\nlocal_idle_s = -4")), 300);
        assert_eq!(idle_words(300), "5 minutes after your last dictation");
        assert_eq!(idle_words(60), "1 minute after your last dictation");
        assert_eq!(idle_words(90), "90 seconds after your last dictation");
        assert_eq!(idle_words(0), "as soon as each dictation is done");
    }

    #[test]
    fn a_choice_that_cannot_run_is_an_error_never_another_engine() {
        let dir = std::env::temp_dir().join(format!("dictation-local-choice-{}", std::process::id()));
        let local = extra("[engine]\nspeech = \"local\"");
        assert!(resolve(&Table::new(), &dir, None, None, |_| {}).is_none(), "not chosen: the shell's own engine");
        let e = resolve(&local, &dir, None, None, |_| {}).unwrap().err().unwrap();
        assert!(e.message.starts_with("Qwen3-ASR 0.6B is not downloaded yet."), "{}", e.message);
        assert!(e.message.ends_with(KEPT));
        let e = resolve(&extra("[engine]\nspeech = \"local\"\nlocal_idle_s = -1"), &dir, None, None, |_| {}).unwrap().err().unwrap();
        assert!(e.message.starts_with("The local speech engine's setting is wrong: engine.local_idle_s"), "{}", e.message);
    }

    #[test]
    fn the_helper_is_found_beside_the_binary_in_the_bundle_or_downloaded() {
        let d = std::env::temp_dir().join(format!("dictation-local-helper-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let macos = d.join("A.app/Contents/MacOS");
        let helpers = d.join("A.app/Contents/Helpers");
        let models = d.join("state/local-asr");
        std::fs::create_dir_all(&macos).unwrap();
        std::fs::create_dir_all(&helpers).unwrap();
        std::fs::create_dir_all(models.join("bin")).unwrap();
        let exe = macos.join("dictation");
        assert_eq!(helper_path(None, &exe, &models), None);
        std::fs::write(models.join("bin").join(HELPER), b"").unwrap();
        assert_eq!(helper_path(None, &exe, &models), None, "a downloaded helper with no stamp was never checked");
        const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        super::super::download::check_file(&models.join("bin").join(HELPER), &super::super::catalog::File { name: HELPER, bytes: 0, sha256: EMPTY }).unwrap();
        assert_eq!(helper_path(None, &exe, &models), Some(models.join("bin").join(HELPER)));
        std::fs::write(helpers.join(HELPER), b"").unwrap();
        assert_eq!(helper_path(None, &exe, &models), Some(helpers.join(HELPER)));
        std::fs::write(macos.join(HELPER), b"").unwrap();
        assert_eq!(helper_path(None, &exe, &models), Some(macos.join(HELPER)));
        assert_eq!(helper_path(Some(d.join("nope")), &exe, &models), None, "a forced path that is missing is missing");
    }
}
