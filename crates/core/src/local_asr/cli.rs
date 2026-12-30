//! `dictation local-engine …`, the same verbs in every binary built with `local-asr` (the plan's rule: every engine
//! is also a command). The verbs that change anything drive the engine's screen ([`super::screen::Session`]) without
//! a window, so the command line and the window check, fetch, refuse and word everything the same way:
//!
//! ```text
//! dictation local-engine list [--json]                 each model: size and memory in words, when the memory is given back, on disk or not, which is preselected, can it run here
//! dictation local-engine status [--json]               the model in use, the helper (current, from another version, changed, missing), this computer
//! dictation local-engine download <model> [--json]     check this computer, then fetch the helper (when needed) and the model (progress on standard error; Ctrl-C keeps the part)
//! dictation local-engine use <model>                   dictation uses it (config.toml's [engine]); never done by any other verb
//! dictation local-engine stop-using                    dictation goes back to the engine it used before
//! dictation local-engine update-helper                 fetch the helper of this app's version
//! dictation local-engine remove <model>                end the helper and delete the model (and the helper when no model is left); says the room given back
//! dictation local-engine transcribe <model> [--idle-s N] [--piece-s N] <wav>...   through the engine the dictation uses (one JSON line per file)
//! ```
//!
//! `transcribe --idle-s N` (for a measuring harness): the helper's idle time is N seconds, and after the last
//! recording the command waits for the helper to leave on that timer, as it does after a dictation, printing
//! `{"event":"idle"}`, then `{"event":"helper-stopped"}`, then `{"event":"end"}` 3 s later, so the parent can read the
//! helper's idle memory and this process's memory with no helper. `--piece-s N` cuts recordings into pieces of at most
//! N seconds instead of [`super::pieces::MAX_S`]; 0 never cuts.
//!
//! Exit codes (sysexits.h): 0 ok, 64 usage, 65 a damaged download or a recording the engine refused, 66 the model is
//! not downloaded, 69 this computer cannot run it or the helper is missing, 74 a disk failure (a full disk), 75 the
//! network or a cancel (try again), 78 the choice could not be saved.

use super::catalog::{self, human_bytes, Model};
use super::download::{self, Failure, State};
use super::engine::{Config, LocalEngine};
use super::helper::Status;
use super::screen::{Action, Session, Tone};
use crate::transcriber::{self, Upload};
use serde_json::json;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub const USAGE: &str = "usage: dictation local-engine help
       dictation local-engine list [--json]
       dictation local-engine status [--json]
       dictation local-engine download <model> [--json]
       dictation local-engine use <model>
       dictation local-engine stop-using
       dictation local-engine update-helper
       dictation local-engine remove <model>
       dictation local-engine transcribe <model> [--idle-s N] [--piece-s N] <recording.wav>...";

/// What `local-engine help` adds under the usage: the steps in words, for anyone who uses the terminal rather than the
/// window (and for anyone who prefers a terminal; on Linux the window speaks to screen readers through AT-SPI).
pub const HELP: &str = "The speech engine on this computer, step by step (each command prints plain sentences):
  1. dictation local-engine list          the two sizes, their download size and memory, which one the window preselects, and whether this computer can run them
  2. dictation local-engine download qwen3-asr-0.6b    (or qwen3-asr-1.7b) checks this computer, then downloads; progress every 10 %; Ctrl-C cancels and keeps what was fetched, and the same command continues it
  3. dictation local-engine use qwen3-asr-0.6b         dictation uses it from the next dictation; nothing else ever switches the engine
  4. dictation local-engine stop-using                 dictation goes back to the engine it used before
  5. dictation local-engine remove qwen3-asr-0.6b      deletes it and says how much room came back
  dictation local-engine status          what is in use, the helper, this computer
  dictation local-engine update-helper   after an app update, when status says the helper is from another version
Every error (no room on the disk, the network, a damaged file, a processor that cannot run it) is printed as a sentence, and the exit code says which (see the codes below).
Exit codes: 0 done, 64 usage, 65 damaged download, 66 not downloaded, 69 this computer cannot run it, 74 disk, 75 network or cancelled (run the same command again), 78 the choice could not be saved.";

/// On Linux the window is drawn without a toolkit and speaks to screen readers through the app's own AT-SPI layer
/// (read by Orca on X11 and on GNOME on Wayland); the help says the terminal does the same steps.
#[cfg(target_os = "linux")]
pub const WINDOW_NOTE: &str = "The window (the pill menu's \"Speech on this computer…\") does the same steps, and works with a screen reader such as Orca.";
#[cfg(not(target_os = "linux"))]
pub const WINDOW_NOTE: &str = "The window (the pill menu's \"Speech on this computer…\") does the same steps.";

/// Set by the shell's Ctrl-C handler ([`super::sys::on_interrupt`] on Unix, the console handler on Windows): the
/// download in progress is cancelled at its next chunk, what was fetched kept. A second Ctrl-C ends the command.
pub static CANCEL: AtomicBool = AtomicBool::new(false);

/// What the verbs need from the shell: the screen's host, the helper's path and a Ctrl-C flag.
pub trait Host: super::screen::Host {
    /// The helper ([`super::choice::helper_path`]), if installed.
    fn helper(&self) -> Option<PathBuf>;
    /// Set by the shell's Ctrl-C handler, read while a download runs ([`CANCEL`] unless a test gives its own).
    fn cancel(&self) -> &AtomicBool {
        &CANCEL
    }
}

fn model_arg(host: &dyn Host, args: &[String], err: &mut dyn Write) -> Result<&'static Model, i32> {
    match args.first().map(String::as_str) {
        Some(id) => host.models().iter().find(|m| m.id == id).ok_or_else(|| {
            let _ = writeln!(err, "local-engine: no model {id:?}; choose one of: {}", host.models().iter().map(|m| m.id).collect::<Vec<_>>().join(", "));
            64
        }),
        None => {
            let _ = writeln!(err, "{USAGE}");
            Err(64)
        }
    }
}

fn state_word(s: State) -> String {
    match s {
        State::Missing => "not downloaded".into(),
        State::Partial { done, total } => format!("partly downloaded ({} of {})", human_bytes(done), human_bytes(total)),
        State::Ready => "downloaded".into(),
    }
}

fn helper_word(s: &Status) -> String {
    match s {
        Status::Missing => "not downloaded".into(),
        Status::Current => "downloaded, this app's version".into(),
        Status::Stale { from: Some(v) } => format!("from version {v} of the app: update it"),
        Status::Stale { from: None } => "from another version of the app: update it".into(),
        Status::Changed => "changed since it was downloaded: will not be used".into(),
    }
}

fn failure_code(f: Option<&Failure>) -> i32 {
    match f {
        None => 0,
        Some(Failure::Cancelled | Failure::Network(_) | Failure::Server(_)) => 75,
        Some(Failure::Damaged(_)) => 65,
        Some(Failure::DiskFull { .. } | Failure::Disk(_)) => 74,
    }
}

/// Runs one press of `action` on a session at `model` to its end, printing progress; the exit code.
fn drive(host: Arc<dyn Host>, model: Option<&'static Model>, action: Action, json: bool, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let mut s = Session::new(host.clone() as Arc<dyn super::screen::Host>, crate::brand::DISPLAY_NAME);
    if let Some(m) = model {
        if !s.select_id(m.id) || s.selected().id != m.id {
            let why = s.cannot_run().unwrap_or_else(|| format!("{} cannot be chosen on this computer.", m.label));
            let _ = writeln!(err, "{why}");
            return 69;
        }
    }
    // A computer or build that cannot run the engine may still stop using it or remove what is on disk.
    let ready = host.state(s.selected()) == State::Ready;
    if (action == Action::Download && !ready) || action == Action::UpdateHelper || (action == Action::UseIt && ready) {
        if let Some(why) = s.cannot_run() {
            let _ = writeln!(err, "{why}");
            return 69;
        }
    }
    if !s.can(action) {
        let m = s.selected();
        let why = match (action, host.state(m)) {
            (Action::Download, State::Ready) => {
                let _ = writeln!(out, "{}", if json { json!({"id": m.id, "state": "downloaded", "path": download::weights_path(&host.models_dir(), m)}).to_string() } else { format!("{} is already downloaded and verified.", m.label) });
                return 0;
            }
            (Action::UseIt, State::Ready) | (Action::UpdateHelper, _) => format!("local-engine: nothing to do for {} now", m.label),
            (Action::UseIt, _) => {
                let _ = writeln!(err, "{} is not downloaded yet. Download it first ({}).", m.label, m.describe());
                return 66;
            }
            (Action::Remove, State::Ready) => "It is used for dictation: run `local-engine stop-using` first.".into(),
            (Action::Remove, _) => {
                let _ = writeln!(out, "{} was not downloaded.", m.label);
                return 0;
            }
            (Action::StopUsing, _) => {
                let _ = writeln!(out, "Dictation does not use the engine on this computer.");
                return 0;
            }
            _ => format!("local-engine: {action:?} is not possible for {} now", m.label),
        };
        let _ = writeln!(err, "{why}");
        return 64;
    }
    s.press(action);
    let mut last: Option<u64> = None;
    while s.busy() {
        if host.cancel().load(Ordering::Relaxed) {
            s.press(Action::Cancel);
            host.cancel().store(false, Ordering::Relaxed);
        }
        if let Some(p) = s.view().progress {
            // Every percent as JSON; in words every 10 %, few enough lines for a screen reader to follow.
            let pct = (p.fraction * 100.0).floor() as u64;
            let step = if json { pct } else { pct / 10 * 10 };
            if Some(step) != last {
                last = Some(step);
                let line = if json { json!({"progress": {"fraction": p.fraction, "words": p.words}}).to_string() } else { p.words.clone() };
                let _ = writeln!(err, "{line}");
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        s.tick();
    }
    let code = failure_code(s.failure());
    let text = s.notice().map(|n| n.text.clone()).unwrap_or_default();
    let bad = s.notice().is_some_and(|n| n.tone == Tone::Error);
    let code = if code == 0 && bad { if matches!(action, Action::UseIt | Action::StopUsing) { 78 } else { 69 } } else { code };
    if code == 0 && json && action == Action::Download {
        let m = s.selected();
        let _ = writeln!(out, "{}", json!({"id": m.id, "state": "downloaded", "path": download::weights_path(&host.models_dir(), m)}));
    } else if code == 0 {
        let _ = writeln!(out, "{text}");
    } else {
        let _ = writeln!(err, "{text}");
    }
    code
}

pub fn run(host: Arc<dyn Host>, args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let json = args.iter().any(|a| a == "--json");
    let rest: Vec<String> = args.iter().filter(|a| *a != "--json").cloned().collect();
    let models = host.models_dir();
    match rest.first().map(String::as_str) {
        Some("help") => {
            let _ = writeln!(out, "{USAGE}\n\n{HELP}\n{WINDOW_NOTE}");
            0
        }
        Some("list") => {
            let gib = host.total_memory_gib();
            let back = super::choice::idle_words(host.idle_s());
            let facts = super::fit::Facts { cpu: host.cpu(), total_memory_gib: gib, free_bytes: None };
            for m in host.models().iter() {
                let state = host.state(m);
                let cannot: Vec<String> = super::fit::check(m, &facts, 0).iter().map(|p| p.message(m)).collect();
                if json {
                    let _ = writeln!(out, "{}", json!({"id": m.id, "label": m.label, "download_bytes": m.download_bytes(), "memory_peak_mib": m.memory_peak_mib, "describe": m.describe(), "idle_s": host.idle_s(), "state": state_word(state), "default": m.id == catalog::DEFAULT.id, "for_memory_from_gib": (m.warn_below_gib > 0).then_some(m.warn_below_gib), "warning": m.warning(gib), "cannot_run": cannot, "licence": m.licence}));
                } else {
                    let mark = if m.id == catalog::DEFAULT.id { " (preselected in the window)" } else { "" };
                    let more = if m.id == catalog::QWEN3_ASR_1_7B.id { " More accurate in our Mandarin tests, and slower." } else { "" };
                    let room = if m.warn_below_gib > 0 { format!(" For computers with {} GB of memory or more.", m.warn_below_gib) } else { String::new() };
                    let _ = writeln!(out, "{}{mark}:{more}{room} {} It gives that memory back {back}. {}.{}{}", m.label, m.describe(), state_word(state), m.warning(gib).map(|w| format!(" {w}")).unwrap_or_default(), cannot.iter().map(|c| format!(" {c}")).collect::<String>());
                }
            }
            if host.helper().is_none() && host.helper_pin().is_none() {
                let _ = writeln!(err, "local-engine: the helper ({}) is not installed with this app, and this build cannot download one", super::choice::HELPER);
            }
            0
        }
        Some("status") => {
            let st = host.helper_status();
            let in_use = host.in_use().map(|m| m.id);
            let cpu = match host.cpu() {
                super::fit::Cpu::Ok => "can run it".to_string(),
                c => super::fit::Problem::Cpu(c).message(&catalog::QWEN3_ASR_0_6B),
            };
            let helper = if host.helper_beside_app() { "installed with the app".to_string() } else { helper_word(&st) };
            if json {
                let _ = writeln!(out, "{}", json!({"in_use": in_use, "helper": helper, "helper_pin": host.helper_pin().map(|p| json!({"asset": p.asset, "bytes": p.bytes, "sha256": p.sha256, "url": super::helper::url(&p)})), "app_version": super::helper::APP_VERSION, "processor": cpu, "memory_gib": host.total_memory_gib(), "free_bytes": host.free_bytes(&models)}));
            } else {
                let _ = writeln!(out, "In use for dictation: {}", in_use.unwrap_or("no (another speech engine)"));
                let _ = writeln!(out, "Helper: {helper}");
                let _ = writeln!(out, "Processor: {cpu}");
                let free = host.free_bytes(&models).map(|f| format!("; free disk: {}", human_bytes(f))).unwrap_or_default();
                let _ = writeln!(out, "Memory: {} GB{free}", host.total_memory_gib());
            }
            0
        }
        Some("download") => match model_arg(&*host, &rest[1..], err) {
            Ok(m) => drive(host, Some(m), Action::Download, json, out, err),
            Err(rc) => rc,
        },
        Some("use") => match model_arg(&*host, &rest[1..], err) {
            Ok(m) => drive(host, Some(m), Action::UseIt, json, out, err),
            Err(rc) => rc,
        },
        Some("stop-using") => {
            let m = host.in_use().and_then(|u| host.models().iter().find(|x| x.id == u.id));
            drive(host, m, Action::StopUsing, json, out, err)
        }
        Some("update-helper") => {
            let m = host.models().iter().find(|m| host.state(m) == State::Ready);
            drive(host, m, Action::UpdateHelper, json, out, err)
        }
        Some("remove") => match model_arg(&*host, &rest[1..], err) {
            Ok(m) => drive(host, Some(m), Action::Remove, json, out, err),
            Err(rc) => rc,
        },
        Some("transcribe") => {
            let m = match model_arg(&*host, &rest[1..], err) {
                Ok(m) => m,
                Err(rc) => return rc,
            };
            let Flags { idle_s, piece_s, files } = match flags(&rest[2..]) {
                Ok(v) => v,
                Err(why) => {
                    let _ = writeln!(err, "local-engine: {why}\n{USAGE}");
                    return 64;
                }
            };
            if files.is_empty() {
                let _ = writeln!(err, "{USAGE}");
                return 64;
            }
            let weights = match download::check(&models, m) {
                Ok(p) => p,
                Err(u) => {
                    let _ = writeln!(err, "{}", u.message(m));
                    return 66;
                }
            };
            let Some(helper) = host.helper() else {
                let _ = writeln!(err, "local-engine: the helper ({}) is not installed with this app", super::choice::HELPER);
                return 69;
            };
            let mut cfg = Config::new(helper, weights);
            cfg.log_file = Some(models.join("helper.log"));
            if let Some(n) = idle_s {
                cfg.idle_exit = std::time::Duration::from_secs(n);
            }
            if let Some(n) = piece_s {
                cfg.piece_s = n;
            }
            let engine = LocalEngine::new(cfg, Box::new(|_| {}));
            let mut rc = 0;
            for f in &files {
                let p = PathBuf::from(f);
                let bytes = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                let levels = crate::audio::wav_file_levels(&p).ok();
                let t0 = std::time::Instant::now();
                match transcriber::transcribe(&engine, &Upload { file: &p, bytes, levels: levels.as_ref() }) {
                    Ok(text) => {
                        let _ = writeln!(out, "{}", json!({"file": f, "text": text, "wall_ms": t0.elapsed().as_millis() as u64, "helper": engine.last_stats()}));
                    }
                    Err(e) => {
                        let _ = writeln!(out, "{}", json!({"file": f, "error": e.message, "wall_ms": t0.elapsed().as_millis() as u64}));
                        rc = if e.kind == transcriber::ErrorKind::NothingHeard { rc } else { 65 };
                    }
                }
            }
            if let Some(n) = idle_s {
                // The helper leaves on its own idle timer, as after a dictation; the parent reads the memory meanwhile.
                let _ = writeln!(out, "{}", json!({"event": "idle", "idle_s": n, "helper_running": engine.running()}));
                let t0 = std::time::Instant::now();
                while engine.running() && t0.elapsed() < std::time::Duration::from_secs(n + 30) {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                let _ = writeln!(out, "{}", json!({"event": "helper-stopped", "after_ms": t0.elapsed().as_millis() as u64, "stopped": !engine.running()}));
                std::thread::sleep(std::time::Duration::from_secs(3));
                let _ = writeln!(out, "{}", json!({"event": "end"}));
            }
            rc
        }
        _ => {
            let _ = writeln!(err, "{USAGE}\n(`dictation local-engine help` explains each step.)");
            64
        }
    }
}

/// `transcribe`'s measuring flags (anywhere among the recordings) and the recordings without them.
#[derive(Debug, Default, PartialEq)]
struct Flags {
    idle_s: Option<u64>,
    piece_s: Option<u32>,
    files: Vec<String>,
}

fn flags(args: &[String]) -> Result<Flags, String> {
    let mut f = Flags::default();
    let mut it = args.iter();
    let number = |it: &mut std::slice::Iter<String>, flag: &str, from: u32| it.next().and_then(|v| v.parse::<u32>().ok()).filter(|n| (from..=3600).contains(n)).ok_or(format!("{flag} needs a whole number of seconds from {from} to 3600"));
    while let Some(a) = it.next() {
        match a.as_str() {
            "--idle-s" => f.idle_s = Some(number(&mut it, a, 1)?.into()),
            "--piece-s" => f.piece_s = Some(number(&mut it, a, 0)?).map(|n| if n == 0 { u32::MAX } else { n }),
            _ => f.files.push(a.clone()),
        }
    }
    Ok(f)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_asr::screen::tests::{host_t, T};

    #[test]
    fn transcribe_takes_an_idle_time_and_refuses_a_wrong_one() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let f = |idle_s, piece_s, files: &[&str]| Ok(Flags { idle_s, piece_s, files: v(files) });
        assert_eq!(flags(&v(&["a.wav", "b.wav"])), f(None, None, &["a.wav", "b.wav"]));
        assert_eq!(flags(&v(&["--idle-s", "20", "a.wav"])), f(Some(20), None, &["a.wav"]));
        assert_eq!(flags(&v(&["a.wav", "--idle-s", "5", "--piece-s", "20"])), f(Some(5), Some(20), &["a.wav"]));
        assert_eq!(flags(&v(&["--piece-s", "0", "a.wav"])), f(None, Some(u32::MAX), &["a.wav"]), "0 never cuts");
        for bad in [&["--idle-s"][..], &["--idle-s", "0", "a.wav"], &["--idle-s", "x", "a.wav"], &["--idle-s", "3601", "a.wav"], &["--piece-s"], &["--piece-s", "x"]] {
            assert!(flags(&v(bad)).is_err(), "{bad:?}");
        }
        let h = Arc::new(host_t("cli-idle"));
        let (rc, _, err) = run_s(&h, &["transcribe", "qwen3-asr-0.6b", "--idle-s", "0", "a.wav"]);
        assert_eq!(rc, 64);
        assert!(err.contains("--idle-s needs"), "{err}");
    }

    impl Host for T {
        fn helper(&self) -> Option<PathBuf> {
            None
        }
        fn cancel(&self) -> &AtomicBool {
            &self.cancel
        }
    }

    #[test]
    fn help_walks_through_every_step_and_names_the_exit_codes() {
        let h = Arc::new(host_t("cli-help"));
        let (rc, out, _) = run_s(&h, &["help"]);
        assert_eq!(rc, 0);
        for w in ["list", "download qwen3-asr-0.6b", "Ctrl-C cancels", "use qwen3-asr-0.6b", "stop-using", "remove qwen3-asr-0.6b", "75 network or cancelled"] {
            assert!(out.contains(w), "{w}: {out}");
        }
        #[cfg(target_os = "linux")]
        assert!(out.contains("works with a screen reader such as Orca") && !out.contains("cannot be read"));
    }

    #[test]
    fn ctrl_c_cancels_the_download_keeps_the_part_and_the_same_command_continues() {
        let t = host_t("cli-cancel");
        let (tx, rx) = std::sync::mpsc::channel();
        *t.server.hold.lock().unwrap() = Some(rx);
        let h = Arc::new(t);
        h.cancel.store(true, Ordering::Relaxed);
        let h2 = h.clone();
        let th = std::thread::spawn(move || run_s(&h2, &["download", "qwen3-asr-0.6b"]));
        std::thread::sleep(std::time::Duration::from_millis(150));
        tx.send(()).unwrap();
        let (rc, _, err) = th.join().unwrap();
        assert_eq!(rc, 75);
        assert!(err.contains("The download was cancelled. What was fetched is kept"), "{err}");
        let (rc, out, _) = run_s(&h, &["download", "qwen3-asr-0.6b"]);
        assert_eq!(rc, 0);
        assert!(out.starts_with("Qwen3-ASR 0.6B is downloaded and checked."));
    }

    fn run_s(h: &Arc<T>, args: &[&str]) -> (i32, String, String) {
        let (mut o, mut e) = (vec![], vec![]);
        let rc = run(h.clone(), &args.iter().map(|s| s.to_string()).collect::<Vec<_>>(), &mut o, &mut e);
        (rc, String::from_utf8(o).unwrap(), String::from_utf8(e).unwrap())
    }

    #[test]
    fn list_and_status_say_size_memory_state_and_the_preselected_size_in_words() {
        let h = Arc::new(host_t("cli-list"));
        let (rc, out, _) = run_s(&h, &["list"]);
        assert_eq!(rc, 0);
        assert!(out.lines().next().unwrap().starts_with("Qwen3-ASR 0.6B (preselected in the window): Download "), "{out}");
        assert!(out.lines().next().unwrap().contains("It gives that memory back 5 minutes after your last dictation."), "{out}");
        assert!(out.lines().nth(1).unwrap().starts_with("Qwen3-ASR 1.7B: More accurate in our Mandarin tests, and slower. For computers with 16 GB of memory or more. Download "), "{out}");
        assert!(!out.contains("recommended"), "{out}");
        assert!(out.lines().nth(1).unwrap().contains("This computer has 8 GB of memory."));
        let (_, out, _) = run_s(&h, &["list", "--json"]);
        let first: serde_json::Value = serde_json::from_str(out.lines().next().unwrap()).unwrap();
        assert_eq!((first["id"].as_str(), first["default"].as_bool(), first["idle_s"].as_u64()), (Some("qwen3-asr-0.6b"), Some(true), Some(300)));
        let second: serde_json::Value = serde_json::from_str(out.lines().nth(1).unwrap()).unwrap();
        assert_eq!((second["default"].as_bool(), second["for_memory_from_gib"].as_u64()), (Some(false), Some(16)));
        let (rc, out, _) = run_s(&h, &["status"]);
        assert_eq!(rc, 0);
        assert!(out.contains("In use for dictation: no") && out.contains("Helper: not downloaded"), "{out}");
    }

    #[test]
    fn download_use_stop_and_remove_through_the_same_rules_as_the_window() {
        let h = Arc::new(host_t("cli-flow"));
        let (rc, _, err) = run_s(&h, &["use", "qwen3-asr-0.6b"]);
        assert_eq!(rc, 66, "{err}");
        let (rc, out, err) = run_s(&h, &["download", "qwen3-asr-0.6b"]);
        assert_eq!(rc, 0, "{err}");
        assert!(out.starts_with("Qwen3-ASR 0.6B is downloaded and checked."), "{out}");
        assert!(err.contains("Downloading Qwen3-ASR 0.6B"), "{err}");
        assert_eq!(super::super::screen::Host::in_use(&*h), None, "download never chooses");
        let (rc, out, _) = run_s(&h, &["download", "qwen3-asr-0.6b"]);
        assert_eq!((rc, out.as_str()), (0, "Qwen3-ASR 0.6B is already downloaded and verified.\n"));
        let (rc, out, _) = run_s(&h, &["use", "qwen3-asr-0.6b"]);
        assert_eq!(rc, 0);
        assert!(out.starts_with("Dictation now uses Qwen3-ASR 0.6B"));
        let (rc, _, err) = run_s(&h, &["remove", "qwen3-asr-0.6b"]);
        assert_eq!(rc, 64);
        assert!(err.contains("stop-using"), "{err}");
        assert_eq!(run_s(&h, &["stop-using"]).0, 0);
        let (rc, out, _) = run_s(&h, &["remove", "qwen3-asr-0.6b"]);
        assert_eq!(rc, 0);
        assert!(out.contains("of disk space is free again, the engine's helper included."), "{out}");
        let (rc, out, _) = run_s(&h, &["remove", "qwen3-asr-0.6b"]);
        assert_eq!((rc, out.as_str()), (0, "Qwen3-ASR 0.6B was not downloaded.\n"));
    }

    #[test]
    fn each_failure_has_its_exit_code() {
        let t = host_t("cli-full");
        *t.free.lock().unwrap() = Some(10);
        let h = Arc::new(t);
        let (rc, _, err) = run_s(&h, &["download", "qwen3-asr-0.6b"]);
        assert_eq!(rc, 74);
        assert!(err.starts_with("Not enough room on the disk"), "{err}");
        let h = Arc::new(T { cpu: crate::local_asr::fit::Cpu::Lacks(vec!["AVX2"]), ..host_t("cli-cpu") });
        let (rc, _, err) = run_s(&h, &["download", "qwen3-asr-0.6b"]);
        assert_eq!(rc, 69);
        assert!(err.starts_with("This computer's processor cannot run it"), "{err}");
        let t = host_t("cli-net");
        *t.server.model.break_after.borrow_mut() = Some(5);
        let h = Arc::new(t);
        assert_eq!(run_s(&h, &["download", "qwen3-asr-0.6b"]).0, 75);
        let mut t = host_t("cli-bad");
        let url = t.list[0].url(&t.list[0].weights);
        t.server.model.files.insert(url, b"weights of a tiny stand-in for 0.6X".to_vec());
        assert_eq!(run_s(&Arc::new(t), &["download", "qwen3-asr-0.6b"]).0, 65);
    }

    #[test]
    fn remove_takes_exactly_the_size_named_even_one_this_computer_cannot_run() {
        let h = Arc::new(host_t("cli-remove-exact"));
        assert_eq!(run_s(&h, &["download", "qwen3-asr-0.6b"]).0, 0);
        assert_eq!(run_s(&h, &["download", "qwen3-asr-1.7b"]).0, 0);
        // The same files on a computer with too little memory for 1.7B: it can still be removed, and only it.
        let small = Arc::new(T { gib: 4, models: h.models.clone(), ..host_t("cli-remove-exact-2") });
        let (rc, _, err) = run_s(&small, &["download", "qwen3-asr-1.7b"]);
        assert_eq!(rc, 0, "already downloaded: nothing to fetch ({err})");
        let (rc, out, _) = run_s(&small, &["remove", "qwen3-asr-1.7b"]);
        assert_eq!(rc, 0);
        assert!(out.starts_with("Qwen3-ASR 1.7B is removed"), "{out}");
        assert_eq!(super::super::screen::Host::state(&*small, &small.list[0]), State::Ready, "0.6B untouched");
        assert_eq!(super::super::screen::Host::state(&*small, &small.list[1]), State::Missing);
    }

    #[test]
    fn usage_and_unknown_models_are_refused() {
        let h = Arc::new(host_t("cli-usage"));
        assert_eq!(run_s(&h, &[]).0, 64);
        assert_eq!(run_s(&h, &["download"]).0, 64);
        let (rc, _, err) = run_s(&h, &["download", "whisper"]);
        assert_eq!(rc, 64);
        assert!(err.contains("choose one of: qwen3-asr-0.6b, qwen3-asr-1.7b"));
        let (rc, _, err) = run_s(&h, &["transcribe", "qwen3-asr-0.6b", "a.wav"]);
        assert_eq!(rc, 66);
        assert!(err.starts_with("Qwen3-ASR 0.6B is not downloaded yet."), "{err}");
    }
}
