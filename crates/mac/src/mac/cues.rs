//! The short sounds (Cues.swift) and the one notification path (Notify.swift).
//!
//! Cues play through System Sound Services on a thread of their own (never the main thread: a
//! wedged coreaudiod must never be waited on there). The sound plays in systemsoundserverd; this
//! process holds no audio I/O. Unlike the Swift, there is no NSSound fallback: a sound that cannot
//! be registered is logged once and not played (NSSound plays inside the process, 3.6 MB and a
//! blocked main thread, Cues.swift's WHY).
//!
//! A scratch copy posts no banner: notifications are off whenever `DICTATION_NOTIFY=off` or the
//! process is a scratch copy (`DICTATION_TEST_TAGGED_TRIGGERS=1` or `DICTATION_CONFIG_DIR` set).
//! Cues are off only with `DICTATION_CUES=off` or volume 0; a test's dictation plays its cues
//! like anyone's, at the output's own level (owner, 2026-12-03).
//!
//! The owner's own level: `cues.toml` in the config folder (`volume`; cue_settings.rs), read at
//! start and whenever the file changes (the switch-file watcher, no poll). Below full volume a cue
//! plays a scaled copy of its sound, written once per sound and level under the state folder's
//! `cue-sounds/`; the system's levels are never touched.
//!
//! Every cue logs one line, `[cue] <name> played at N%` or `[cue] <name> not played (<why>)`.

use super::counters::log;
use crate::cue_settings::{self, CueSettings};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Mutex, OnceLock};

const SOUND_DIRS: [&str; 3] = ["~/Library/Sounds", "/Library/Sounds", "/System/Library/Sounds"];

#[link(name = "AudioToolbox", kind = "framework")]
extern "C" {
    fn AudioServicesCreateSystemSoundID(url: *const c_void, out: *mut u32) -> i32;
    fn AudioServicesPlaySystemSound(id: u32);
    fn AudioServicesSetProperty(prop: u32, spec_size: u32, spec: *const c_void, data_size: u32, data: *const c_void) -> i32;
}
/// kAudioServicesPropertyIsUISound ('isui').
const IS_UI_SOUND: u32 = 0x6973_7569;

/// Whether this process is a scratch copy (tests, validate-live): no banner.
pub fn scratch() -> bool {
    dictation_core::env::var("DICTATION_TEST_TAGGED_TRIGGERS").as_deref() == Ok("1") || dictation_core::env::var_os("DICTATION_CONFIG_DIR").is_some()
}

static SETTINGS: Mutex<CueSettings> = Mutex::new(CueSettings::DEFAULT);

pub fn settings_file() -> std::path::PathBuf {
    crate::config::get().config_dir.join("cues.toml")
}

/// Reads cues.toml again (at start and on a change in the config folder); logs only a change.
/// A missing file is the default; an invalid one keeps the settings in force.
pub fn reload() {
    let path = settings_file();
    let next = match std::fs::read_to_string(&path) {
        Err(_) => Ok(CueSettings::DEFAULT),
        Ok(text) => cue_settings::parse(&text),
    };
    let mut cur = SETTINGS.lock().unwrap_or_else(|e| e.into_inner());
    static LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    match next {
        Ok(s) if s != *cur || !LOGGED.swap(true, Ordering::Relaxed) => {
            *cur = s;
            log(&format!("[cue] settings: {} ({})", s.describe(), if path.exists() { path.display().to_string() } else { format!("default: no {}", path.display()) }));
        }
        Ok(_) => {}
        Err(e) => log(&format!("[cue] *** {} is invalid, keeping {}: {e}", path.display(), cur.describe())),
    }
}

/// The level a cue plays at now (whole percent), or why it does not play (cue_settings::decide).
fn level() -> Result<u8, String> {
    let env_off = dictation_core::env::var("DICTATION_CUES").as_deref() == Ok("off");
    cue_settings::decide(env_off, &SETTINGS.lock().unwrap_or_else(|e| e.into_inner()))
}

/// The file a cue plays at `pct` percent: the sound itself at 100, else its scaled copy (written
/// once, atomically). An error when the sound cannot be scaled: the cue is then not played, never
/// played louder than asked.
fn scaled(path: &str, pct: u8) -> Result<String, String> {
    if pct >= 100 {
        return Ok(path.to_string());
    }
    let src = std::path::Path::new(path);
    let stem = src.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = src.extension().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let dir = crate::config::get().state_dir.join("cue-sounds");
    let out = dir.join(format!("{stem}-{pct}.{ext}"));
    if out.exists() {
        return Ok(out.display().to_string());
    }
    let bytes = std::fs::read(src).map_err(|e| e.to_string())?;
    let data = cue_settings::scale_sound(&bytes, pct as f32 / 100.0)?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let tmp = dir.join(format!(".{stem}-{pct}.{ext}.{}", std::process::id()));
    std::fs::write(&tmp, data).and_then(|_| std::fs::rename(&tmp, &out)).map_err(|e| e.to_string())?;
    Ok(out.display().to_string())
}

fn url(name: &str) -> Option<String> {
    let home = dictation_core::env::var("HOME").unwrap_or_default();
    for dir in SOUND_DIRS {
        let dir = dir.replace('~', &home);
        for ext in ["aiff", "aif", "caf", "wav"] {
            let p = format!("{dir}/{name}.{ext}");
            if std::path::Path::new(&p).exists() {
                return Some(p);
            }
        }
    }
    None
}

/// One cue for the cue thread: a system sound name (or a file path), its key, and the level to play
/// it at (None: register only, the memory probe's way of loading the cue layer without a sound).
type Job = (String, String, Option<u8>);

fn sender() -> &'static SyncSender<Job> {
    static TX: OnceLock<SyncSender<Job>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = sync_channel::<Job>(16);
        let _ = std::thread::Builder::new().name("inkwire-cues".into()).spawn(move || {
            let mut ids: HashMap<String, u32> = HashMap::new();
            let mut failed: HashSet<String> = HashSet::new();
            for (name, key, level) in rx {
                let sound = level.is_some();
                let key = format!("{key}@{}", level.unwrap_or(100));
                let played = || log(&format!("[cue] {name} played at {}%", level.unwrap_or(100)));
                if let Some(id) = ids.get(&key) {
                    if sound {
                        // SAFETY: an id this thread registered.
                        unsafe { AudioServicesPlaySystemSound(*id) };
                        played();
                    }
                    continue;
                }
                let found = if name.starts_with('/') { Some(name.clone()) } else { url(&name) };
                let found = match found.map(|p| scaled(&p, level.unwrap_or(100))) {
                    Some(Ok(p)) => Some(p),
                    Some(Err(e)) => {
                        if failed.insert(key) {
                            log(&format!("[cue] '{name}' cannot be played at {}% ({e}) -- not played", level.unwrap_or(100)));
                        }
                        continue;
                    }
                    None => None,
                };
                let Some(path) = found else {
                    if failed.insert(key) {
                        log(&format!("[cue] '{name}' cannot be played by System Sound Services -- no such system sound"));
                    }
                    continue;
                };
                let Some(u) = objc2_foundation::NSURL::from_file_path(&path) else { continue };
                let mut id = 0u32;
                // SAFETY: an NSURL is a CFURL (toll-free bridged); `id` is written on success.
                let st = unsafe { AudioServicesCreateSystemSoundID(objc2::rc::Retained::as_ptr(&u) as *const c_void, &mut id) };
                if st != 0 {
                    if failed.insert(key) {
                        log(&format!("[cue] '{name}' cannot be registered (status {st})"));
                    }
                    continue;
                }
                let always: u32 = 0;
                // SAFETY: the documented property, its specifier the sound id, its value a UInt32.
                unsafe {
                    AudioServicesSetProperty(IS_UI_SOUND, 4, &id as *const u32 as *const c_void, 4, &always as *const u32 as *const c_void);
                    if sound {
                        AudioServicesPlaySystemSound(id);
                    }
                }
                if sound {
                    played();
                }
                ids.insert(key, id);
            }
        });
        tx
    })
}

/// Plays the system sound `name` (registered under `key`), at once and off this thread, at the
/// level cues.toml sets now; nothing with DICTATION_CUES=off or at level 0. One log line either way.
pub fn play(name: &str, key: Option<&str>) {
    match level() {
        Ok(pct) => {
            let _ = sender().try_send((name.to_string(), key.unwrap_or(name).to_string(), Some(pct)));
        }
        Err(why) => log(&format!("[cue] {name} not played ({why})")),
    }
}

/// The cue layer as the memory probe uses it: the file is registered with System Sound Services on
/// the cue thread exactly as a cue is, and never played (the probe measures registration alone).
/// Returns what the caller's thread pays: the hand-off.
pub fn register_only(path: &str, key: &str) {
    let _ = sender().try_send((path.to_string(), key.to_string(), None));
}

/// Voice-send's "this would send" cue: three notes, so it cannot be mistaken for a system sound.
pub fn voice_send() {
    if let Err(why) = level() {
        return log(&format!("[cue] voice-send not played ({why})"));
    }
    for (i, (name, delay)) in [("Tink", 0.0), ("Tink", 0.14), ("Glass", 0.30)].into_iter().enumerate() {
        let key = format!("voice-send-{i}");
        super::sys::add_timer_on_main(delay, move || play(name, Some(&key)));
    }
}

// ── notify ─────────────────────────────────────────────────────────────────

fn notify_tool() -> String {
    format!("{}/.claude/tools/notify", dictation_core::env::var("HOME").unwrap_or_default())
}

fn run_notify(args: Vec<String>, what: String) {
    if scratch() || dictation_core::env::var("DICTATION_NOTIFY").as_deref() == Ok("off") {
        log(&format!("[notify] scratch copy: not posted: {what}"));
        return;
    }
    let _ = std::thread::Builder::new().name("inkwire-notify".into()).spawn(move || {
        let tool = notify_tool();
        if !std::path::Path::new(&tool).exists() {
            return log(&format!("[notify] {tool} missing -- not posted: {what}"));
        }
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        let r = super::run::run_process(&tool, &a, None, std::time::Duration::from_secs(15), None);
        if !r.ok() {
            log(&format!("[notify] failed ({what}): {}", r.stderr_text()));
        }
    });
}

/// Removes `group`'s banner, if one is shown (`notify --clear`).
pub fn clear_notification(group: &str) {
    run_notify(vec!["--clear".into(), group.to_string()], format!("clear {group}"));
}

/// A banner through ~/.claude/tools/notify (never osascript); one group per feature. Its title
/// leads with the display name ("<name> · ChatGPT dictation"), so a banner says whose it is
/// under any name the person gave the app.
pub fn notify(title: &str, message: &str, group: &str, execute: Option<&str>) {
    let title = format!("{} \u{b7} {title}", super::name::current());
    let title = title.as_str();
    let mut args = vec![title.to_string(), message.to_string(), "--group".into(), group.to_string()];
    if let Some(e) = execute {
        args.extend(["--execute".to_string(), e.to_string()]);
    }
    run_notify(args, title.to_string());
}
