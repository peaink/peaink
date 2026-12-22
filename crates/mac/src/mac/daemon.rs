//! The resident shell (`inkwire-mac` with no arguments, as launchd starts it): the port of
//! inkwire.swift's `main()`. Its threads, each with one job, so no job can stall another:
//!
//!   main        the app event loop (AppKit's work as it is added: the pill, hotkeys, menus).
//!   taps        the three event taps' own CFRunLoop (tap.rs). Nothing else runs there.
//!   watch       one kqueue (kq.rs): switch files, the Synergy log, synergy-core and
//!               BetterTouchTool exits, the minute tick
//!               (heartbeat, tap order, tap watchdog, footprint watchdog, backstops).
//!   notes       what the tap callbacks report (⌥⌥, F13), handed on without blocking them.
//!
//! Keeping our taps ahead of synergy-core's (inkwire.swift checkTapOrder): the check runs on the
//! watch thread, at most once per 2 s for event-driven callers, and asks the tap thread to
//! re-insert when synergy-core started after our taps; also 1.5 s after Synergy logs a server
//! start, and on the minute.
//!
//! Without the Accessibility grant (AXIsProcessTrusted, which never prompts) no tap is created,
//! as the Swift bridge: everything else keeps running.

use super::counters::{self, bump, log, Counter, Heartbeat};
use super::kq::{self, Kq};
use super::watch::{ProcWatch, Shared, SwitchFiles, SynergyLog};
use super::{proc, sys, tap};
use crate::modes::{self, Here as _, Mode};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

const SYNERGY: &str = "synergy-core";
const BTT: &str = "BetterTouchTool";
pub const HEARTBEAT_S: u64 = 60;
const TAP_ORDER_MIN_SPACING: Duration = Duration::from_secs(2);
const LOG_ROTATE_BYTES: u64 = 20 * 1024 * 1024;
const FOOTPRINT_STRIKES: u32 = 3;
const FOOTPRINT_RESTART_MIN_S: u64 = 6 * 3600;

pub fn version() -> Option<&'static str> {
    option_env!("DICTATION_MAC_VERSION").filter(|v| !v.is_empty())
}

/// `DICTATION_LOG_PATH`, else ~/Library/Logs/dictation.log: rotated only when stderr is that file.
fn log_path() -> String {
    dictation_core::env::var("DICTATION_LOG_PATH").unwrap_or_else(|_| crate::config::live_home("Library/Logs/dictation.log").display().to_string())
}

/// Resilience.swift rotateOwnLogIfLarge: a log over 20 MB is copied to `.1` and truncated in
/// place (launchd holds it open, so it is never renamed).
fn rotate_log_if_large() {
    use std::os::unix::fs::MetadataExt;
    let path = log_path();
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    let Ok(md) = std::fs::metadata(&path) else { return };
    if unsafe { libc::fstat(2, &mut st) } != 0 || st.st_ino != md.ino() || st.st_dev as u64 != md.dev() || md.len() <= LOG_ROTATE_BYTES {
        return;
    }
    let old = format!("{path}.1");
    let _ = std::fs::remove_file(&old);
    if let Err(e) = std::fs::copy(&path, &old) {
        return log(&format!("[log] rotation skipped: could not copy to {old}: {e}"));
    }
    unsafe {
        libc::ftruncate(2, 0);
        libc::lseek(2, 0, libc::SEEK_SET);
        libc::lseek(1, 0, libc::SEEK_SET);
    }
    log(&format!("[log] rotated: previous {} MB kept as {old}", md.len() / 1024 / 1024));
}

/// What the watch thread keeps between events.
struct Watch {
    taps: Option<Arc<tap::TapThread>>,
    last_check: Cell<Option<Instant>>,
    coalesce_timer: u64,
    heartbeat: Heartbeat,
    strikes: Cell<u32>,
    switches: RefCell<Option<Shared<SwitchFiles>>>,
    /// The folders outside the settings folder that config.toml's `[files]` (or an environment
    /// override) points a customization at, each watched for those files; rebuilt when they change.
    elsewhere: RefCell<Vec<Elsewhere>>,
    /// The settings reload's debounce timer.
    settings_timer: u64,
    synergy: RefCell<Option<Shared<SynergyLog>>>,
    procs: RefCell<Option<Shared<ProcWatch>>>,
}

type W = Rc<Watch>;
/// One folder outside the settings folder: (folder, the file names watched there, their watch).
type Elsewhere = (String, Vec<String>, Shared<SwitchFiles>);

fn reinsert(w: &W, why: String) {
    let Some(t) = &w.taps else { return };
    tap::COUNTERS.reinserts.fetch_add(1, Ordering::Relaxed);
    t.run(move || {
        let ok = tap::insert_head_taps();
        log(&format!("[taporder] {why} -- re-inserting at head: {}", if ok { "firewall tap re-inserted at head" } else { "re-insert FAILED -- ⌥⌥ and F13 may not be seen while the pointer is on sway" }));
    });
}

fn check_tap_order(w: &W) {
    bump(Counter::TapOrder);
    w.last_check.set(Some(Instant::now()));
    let Some(inserted) = tap::head_taps_inserted_at() else { return };
    update_btt_ahead();
    let Some(s) = proc::newest(SYNERGY) else { return };
    let Some(started) = s.start_epoch() else { return };
    if started > inserted {
        reinsert(w, format!("synergy-core (pid {}, started {}) is newer than our tap (inserted {})", s.pid, started as i64, inserted as i64));
    }
}

/// Event-driven callers: at most one check per 2 s.
fn request_tap_order_check(w: &W, kq: &mut Kq) {
    let since = w.last_check.get().map(|t| t.elapsed()).unwrap_or(Duration::MAX);
    if since >= TAP_ORDER_MIN_SPACING {
        return check_tap_order(w);
    }
    if kq.has_timer(w.coalesce_timer) {
        return;
    }
    let w2 = w.clone();
    kq.timer(w.coalesce_timer, (TAP_ORDER_MIN_SPACING - since).as_millis() as u64 + 1, false, 50, move |_, _| check_tap_order(&w2));
}

/// BetterTouchTool's tap ahead of synergy-core's means BTT acts on remote keystrokes too: the sway
/// mirror stands down (updateBTTTapPosition). synergy-core's tap is as new as its process or its
/// last in-process server start, whichever is later.
fn update_btt_ahead() {
    let synergy = proc::newest(SYNERGY).and_then(|s| s.start_epoch());
    let btt = proc::newest("BetterTouchTool").and_then(|b| b.start_epoch());
    let ahead = match (synergy, btt) {
        (Some(s), Some(b)) => b > s.max(f64::from_bits(super::snippets_live::SYNERGY_SERVER_STARTED.load(Ordering::Relaxed))),
        _ => false,
    };
    let was = super::snippets_live::BTT_AHEAD.swap(ahead, Ordering::Relaxed);
    if ahead != was {
        log(if ahead { "[snippet] *** BetterTouchTool is NEWER than synergy-core's tap: BTT itself fires on sway keystrokes. Mirror stands down until synergy-core restarts. ***" } else { "[snippet] BetterTouchTool is behind synergy-core again -- mirror active" });
    }
}

fn refresh_modes() {
    let (gpt, gsrc) = modes::GPT_DICTATE.read();
    let was = tap::GPT_LIVE.swap(gpt == Mode::Live, Ordering::Relaxed);
    if was != (gpt == Mode::Live) {
        log(&format!("[gpt-dictate] mode {} -> {} ({gsrc})", if was { "live" } else { "off" }, gpt.word()));
    }
    // The persistent pill follows the switch (GPTRecordingPill.swift rest()), only when the mode
    // changed and nothing is in flight. Busy is the polish count until the dictation engine lands.
    let busy = super::dictation::busy();
    if crate::pill_model::rests_on_refresh(was != (gpt == Mode::Live), busy) {
        sys::on_main(super::pill::rest);
    }
    // The idle style keys follow the switch (held only while ChatGPT dictation is live).
    sys::on_main(super::idle_keys::sync);
    super::voice::refresh_mode();
    let sway = modes::SNIPPETS_SWAY.read().0;
    let mac = modes::SNIPPETS_MAC.read().0;
    let sources = format!("{} | {}", modes::SNIPPETS_SWAY.read().1, modes::SNIPPETS_MAC.read().1);
    super::snippets_live::refresh_modes(sway, mac, &sources);
}

/// The footprint watchdog (Resilience.swift footprintWatchdogTick): never while a dictation records
/// or waits for its transcript, polish or delivery.
fn footprint_tick(w: &W) {
    let ceiling: u64 = dictation_core::env::var("DICTATION_FOOTPRINT_CEILING_KIB").ok().and_then(|v| v.parse().ok()).unwrap_or(64 * 1024);
    let Some((cur, _)) = counters::footprint(sys::getpid()) else { return };
    let kib = cur / 1024;
    if kib <= ceiling {
        return w.strikes.set(0);
    }
    w.strikes.set(w.strikes.get() + 1);
    log(&format!("[watchdog] *** footprint {kib} KiB above the {ceiling} KiB ceiling (strike {}/{FOOTPRINT_STRIKES}); the bridge rests at 13 MB fresh and 21-30 MB after deliveries. See the resource guards in daemon.rs ***", w.strikes.get()));
    if w.strikes.get() < FOOTPRINT_STRIKES {
        return;
    }
    let stamp = crate::config::get().state_dir.join("footprint-watchdog-last");
    if super::dictation::busy() {
        return log("[watchdog] restart deferred: a dictation or delivery is in progress");
    }
    if let Some(age) = std::fs::metadata(&stamp).ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()) {
        if age.as_secs() < FOOTPRINT_RESTART_MIN_S {
            return log(&format!("[watchdog] *** restart suppressed: the last watchdog restart was {} min ago (limit one per 6 h). Twice within that window means memory that is not being returned (a leak or a spike source): bisect recent inkwire/ commits, run tool/test-memory-budget.sh, and compare heartbeats around the jumps (hub § Resource guards) ***", age.as_secs() / 60));
        }
    }
    let _ = std::fs::write(&stamp, format!("{kib}\n"));
    log(&format!("[watchdog] *** restarting: footprint {kib} KiB for {FOOTPRINT_STRIKES} minutes. Exiting 75; launchd KeepAlive starts a fresh bridge ***"));
    std::process::exit(75);
}

fn minute_tick(w: &W, kq: &mut Kq) {
    log(&w.heartbeat.line());
    footprint_tick(w);
    super::app_bundle::bundle_tick();
    if let Some(t) = &w.taps {
        t.run(|| tap::health_tick(&log));
    }
    if let Some(p) = w.procs.borrow().as_ref() {
        ProcWatch::rescan(p, kq, false);
    }
    check_tap_order(w);
    if let Some(s) = w.synergy.borrow().as_ref() {
        SynergyLog::backstop(s, kq);
    }
    if let Some(s) = w.switches.borrow().as_ref() {
        SwitchFiles::backstop(s, kq);
    }
    // A file edited in place inside a drop-in or host folder raises no event on the settings folder's
    // watch (only adding, removing or renaming one does): the minute tick compares their sizes and times.
    if subfolder_changed() {
        reload_settings("a file in a drop-in or host folder changed");
    }
}

/// The sizes and times of every file in the settings folder's drop-in and host folders, as one hash.
fn subfolder_stamp() -> u64 {
    use std::hash::{Hash, Hasher};
    let dir = crate::config::get().config_dir.clone();
    let me = crate::config::computer();
    let mut folders: Vec<std::path::PathBuf> = dictation_core::layers::Kind::ALL.iter().map(|k| dir.join(dictation_core::layers::dropin_name(k.file()))).collect();
    folders.push(dir.join(dictation_core::layers::HOSTS_DIR));
    folders.push(dir.join(dictation_core::layers::HOSTS_DIR).join(format!("{me}.d")));
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for f in folders {
        let Ok(rd) = std::fs::read_dir(&f) else { continue };
        for e in rd.flatten() {
            if let Ok(m) = e.metadata() {
                (e.file_name(), m.len(), m.modified().ok()).hash(&mut h);
            }
        }
    }
    h.finish()
}

static SUBFOLDERS: std::sync::Mutex<Option<u64>> = std::sync::Mutex::new(None);

/// Whether [`subfolder_stamp`] differs from the last minute's (never at the first look).
fn subfolder_changed() -> bool {
    let now = subfolder_stamp();
    let mut last = SUBFOLDERS.lock().unwrap_or_else(|e| e.into_inner());
    let changed = last.is_some_and(|l| l != now);
    *last = Some(now);
    changed
}

/// The installed bridge's paths, before and after the rename, and the app bundle's main executable
/// (any `<x>.app`, so a renamed bundle still counts).
const INSTALLED: [(&str, &str); 3] = [("inkwire", "/Library/Application Support/Inkwire/inkwire"), ("dictation", "/Library/Application Support/dictation/dictation"), ("dictation", ".app/Contents/MacOS/dictation")];

/// Another installed bridge that launchd started (parent pid 1) before this one, when this
/// process is an installed bridge too: two would each hold a keyboard tap, so every snippet and
/// dictation would arrive twice. Only the later one yields (start time, then pid), so two
/// started together never both exit and flap. A scratch copy (validate-live, a probe) is never
/// installed, so it is never refused, and a pill's menu helper is the bridge's child, so it
/// never counts. A process of this same executable never counts either: launchd runs one instance of
/// a label, so it is the app's setup window, not a second resident. Nor does a bridge without a tap
/// (`DICTATION_NO_TAP=1`, a footprint measurement or tool/test-app-handover.sh's scratch bundle): it
/// cannot double a key.
fn other_installed_bridge() -> Option<(i32, String)> {
    if dictation_core::env::var("DICTATION_NO_TAP").as_deref() == Ok("1") {
        return None;
    }
    let me = sys::getpid();
    let own = super::proc::executable_path(me)?;
    if !INSTALLED.iter().any(|(_, p)| own.ends_with(p)) {
        return None;
    }
    let mine = INSTALLED.iter().flat_map(|(name, _)| super::proc::processes(name)).find(|e| e.pid == me).and_then(|e| e.start);
    let earlier = |e: &super::proc::Entry| match (e.start, mine) {
        (Some(theirs), Some(ours)) => (theirs, e.pid) < (ours, me),
        _ => e.pid < me,
    };
    INSTALLED.iter().find_map(|(name, suffix)| {
        super::proc::processes(name).into_iter().filter(|e| e.pid != me && super::proc::parent_pid(e.pid) == Some(1) && earlier(e)).find_map(|e| super::proc::executable_path(e.pid).filter(|p| p.ends_with(suffix) && *p != own).map(|p| (e.pid, p)))
    })
}

/// Hands the tap callbacks' notes on: ⌥⌥ and the mic button to the dictation engine (main thread).
fn notes_thread(rx: std::sync::mpsc::Receiver<tap::Note>) {
    std::thread::Builder::new()
        .name("inkwire-notes".into())
        .spawn(move || {
            for n in rx {
                match n {
                    tap::Note::OptionDoubleTap(_) | tap::Note::MicButton | tap::Note::Style(_) => sys::on_main(move || super::dictation::on_note(n)),
                    tap::Note::F13Down => log("[input] F13 down (DJI mic button via Karabiner)"),
                    tap::Note::Disabled(which, ty) => log(&format!("[firewall] {which} tap disabled by system ({ty}) -- re-enabling")),
                    tap::Note::LocalEvidence => log("[snippet] keys are reaching the Mac although the Synergy log says remote -- mirror disarmed until the next crossing (log lag or synergy-core down)"),
                }
            }
        })
        .expect("notes thread");
}

pub fn run() -> i32 {
    rotate_log_if_large();
    dictation_core::env::on_old_name(log);
    log("=== inkwire starting ===");
    if let Some(v) = version() {
        log(&format!("version={v}"));
    }
    log(&format!("pid={} host={} shell=rust", sys::getpid(), sys::host_name()));
    if super::app_bundle::is_agent() {
        super::app_bundle::note_start();
        // Registered while the install it replaces still runs (the handover, app_bundle::hand_over): wait for that
        // one to exit before taking the keys, instead of the guard's exit 75 below.
        super::app_bundle::standby();
    }
    if let Some((pid, path)) = other_installed_bridge() {
        // The switch boots the old LaunchAgent out first; this guards a mistake.
        log(&format!("[run] another installed bridge is running (pid {pid}, {path}): exiting 75; launchd starts this one again later"));
        return 75;
    }
    if super::app_bundle::is_agent() {
        log(&super::app_bundle::permissions_line());
    }
    // Off the main thread (codesign in a child process): a signature that does not hold costs the microphone (item 805).
    super::signature::check_at_start();
    let cfg = crate::config::get();
    // The app's own files out of the settings folder (2026-12-02), after the rename's migration above.
    let moved = dictation_core::folders::move_state(&cfg.config_dir, &cfg.state_dir, &crate::config::STATE_FILES, true, false);
    if !moved.moved.is_empty() {
        log(&format!("[settings] moved the app's own files out of the settings folder into {}: {}", cfg.state_dir.display(), moved.moved.join(", ")));
    }
    for r in &moved.refused {
        log(&format!("[settings] *** not moved: {r} ***"));
    }
    log(&format!("[settings] folder {} ({:?}){}", cfg.config_dir.display(), cfg.config_source, if cfg.config_dir.is_dir() { "" } else { " -- not there yet: built-in defaults until it appears (the watch tries again every minute)" }));
    if let Some(p) = &cfg.config_problem {
        log(&format!("[settings] *** {p} ***"));
    }
    for w in dictation_core::folders::sync_warnings(&cfg.config_dir, &crate::config::computer()) {
        log(&format!("[settings] {w}"));
    }
    if dictation_core::env::var("DICTATION_TEST_TAGGED_TRIGGERS").as_deref() == Ok("1") {
        tap::TAGGED_TRIGGERS.store(true, Ordering::Relaxed);
        log("[firewall] test hook: only keys tagged as inkwire's start or stop a dictation (a scratch copy under validate-live)");
    }
    super::cues::reload();
    super::name::reload();
    log(&format!("[name] display name \"{}\" ({})", super::name::current(), super::name::file().display()));
    refresh_modes();
    let (vs, vsrc) = modes::VOICE_SEND.read();
    log(&format!("[voice-send] mode {} ({vsrc})", vs.word()));
    let (g, gsrc) = modes::GPT_DICTATE.read();
    log(&format!("[gpt-dictate] mode {} ({gsrc}); ⌥⌥ {}", g.word(), if g == Mode::Live { "toggles a ChatGPT dictation (left ends polished, right raw)" } else { "does nothing" }));
    notes_thread(tap::notes());
    // The keyboard layout the snippet matcher translates keycodes with, kept current (on the main
    // thread: its run loop delivers the input-source notification).
    super::layout::start_observing(|| {
        super::snippets_live::ask_reset();
        let l = super::layout::current();
        log(&format!("[snippet] input source now {}{}", l.source, if l.ime { " (input method: Mac expander paused)" } else { "" }));
    });
    // The source at the start, too: with an input method selected the expander matches nothing, which
    // otherwise reads like a broken key path (2026-12-04, item 175).
    let l = super::layout::current();
    log(&format!("[snippet] input source at start {}{}", l.source, if l.ime { " (input method: Mac expander paused)" } else { "" }));
    super::orca_speech::start_in_daemon();
    // Device profiles (item 474): the HID manager on the main run loop, only while a profile is on.
    sys::on_main(super::devices::sync);
    sys::on_main(|| {
        super::pill::on_reprocess(super::dictation::reprocess);
        super::pill::on_cancel(super::dictation::cancel);
        sys::on_will_sleep(|| super::voice::cancel_all("the Mac is going to sleep"));
        // `[pill] placement = "tray"`: the menu-bar item from the start, with or without the pill.
        super::pill::placement_changed();
    });
    let taps = if dictation_core::env::var("DICTATION_NO_TAP").as_deref() == Ok("1") {
        log("[firewall] DICTATION_NO_TAP=1: no event tap (a footprint measurement)");
        None
    } else if !sys::ax_trusted() || !sys::preflight().0 {
        let (listen, post) = sys::preflight();
        log(&format!("[firewall] not creating a tap: accessibility={} listen-event={listen} post-event={post} (nothing was requested). Grant Accessibility in System Settings > Privacy & Security > Accessibility, then restart this binary.", sys::ax_trusted()));
        None
    } else {
        match tap::TapThread::start(cfg.tap_max_hold_s, cfg.tap_max_gap_s) {
            Ok(t) => {
                log("[firewall] armed at HID point, head of chain (listen and pass: left-Option double tap, F13), on the taps' own thread");
                Some(Arc::new(t))
            }
            Err(e) => {
                // The Swift's words when macOS refuses the tap: deploy.sh's start-up verdict reads them.
                let what = if e.contains("CGEventTapCreate returned nil") { "CGEvent.tapCreate returned nil".to_string() } else { e };
                log(&format!("[firewall] {what} -- Accessibility permission required."));
                None
            }
        }
    };
    super::key_feed::start(taps.clone());
    std::thread::Builder::new().name("inkwire-watch".into()).spawn(move || watch_main(taps)).expect("watch thread");
    log(&format!("heartbeat timer scheduled ({HEARTBEAT_S}s interval, also the minute backstop)"));
    log(&format!("[taporder] watchdog armed (interval {HEARTBEAT_S}s)"));
    super::app::park_main_thread()
}

/// The names the settings watch takes in the settings folder: config.toml, every customization's
/// default file, each one's `.local.toml` and drop-in folder, and the host overlays' folder.
fn settings_names() -> Vec<String> {
    use dictation_core::layers::{dropin_name, local_name, Kind, CONFIG_FILE, CONFIG_LOCAL_FILE, HOSTS_DIR};
    let mut v = vec![CONFIG_FILE.to_string(), CONFIG_LOCAL_FILE.to_string(), HOSTS_DIR.to_string()];
    for k in Kind::ALL {
        // The file, its local overlay and its drop-in folder (a folder's entry changes are its events).
        v.extend([k.file().to_string(), local_name(k.file()), dropin_name(k.file())]);
    }
    v.extend(["keyterms-common.toml".to_string(), "keyterms-contacts.toml".to_string()]);
    v
}

/// The customizations' files outside the settings folder, grouped by folder (a maintainer's Mac: the checkout's
/// snippets folder and hotkeys folder, through config.toml's `[files]`).
fn elsewhere_dirs() -> Vec<(String, Vec<String>)> {
    let own = crate::config::get().config_dir.clone();
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    for k in dictation_core::layers::Kind::ALL {
        for f in crate::config::resolved(k).files {
            let (Some(dir), Some(name)) = (f.parent(), f.file_name()) else { continue };
            if dir.starts_with(&own) {
                // The settings folder and its drop-in and host folders: the one watch on the folder
                // (their entries) and the minute tick (an edit in place) cover them.
                continue;
            }
            let (dir, name) = (dir.display().to_string(), name.to_string_lossy().into_owned());
            match out.iter_mut().find(|(d, _)| *d == dir) {
                Some((_, names)) if !names.contains(&name) => names.push(name),
                Some(_) => {}
                None => out.push((dir, vec![name])),
            }
        }
    }
    out
}

/// Watches every folder of [`elsewhere_dirs`] (one SwitchFiles each), replacing the old set when it
/// differs; unchanged folders keep their watch.
fn arm_elsewhere(w: &W, kq: &mut Kq) {
    let want = elsewhere_dirs();
    let same = { let cur = w.elsewhere.borrow(); cur.len() == want.len() && cur.iter().zip(&want).all(|(a, b)| a.0 == b.0 && a.1 == b.1) };
    if same {
        return;
    }
    for (_, _, sw) in w.elsewhere.borrow_mut().drain(..) {
        SwitchFiles::stop(&sw, kq);
    }
    for (dir, names) in want {
        let paths: Vec<String> = names.iter().map(|n| format!("{dir}/{n}")).collect();
        let ws = w.clone();
        let sw = SwitchFiles::start(kq, &paths, move |kq| settings_changed(&ws, kq));
        w.elsewhere.borrow_mut().push((dir, names, sw));
    }
}

/// A settings file changed: reload every customization after 250 ms of quiet (an editor's save is
/// several events; a burst of writes is one reload). Each reload skips an unchanged merged document
/// by its hash and keeps the last good value on a broken one.
fn settings_changed(w: &W, kq: &mut Kq) {
    let id = w.settings_timer;
    kq.cancel_timer(id);
    let ws = w.clone();
    kq.timer(id, SETTINGS_QUIET_MS, false, 20, move |kq, _| {
        bump(Counter::Settings);
        reload_settings("settings changed");
        arm_elsewhere(&ws, kq);
    });
}

/// The quiet time before a settings reload: with SwitchFiles's own 100 ms coalescing, 250 ms of quiet in all
/// (the research's figure: rename-saves and bursts settle), and a reload well under 400 ms after a save.
const SETTINGS_QUIET_MS: u64 = 150;

/// Rescans every customization: the snippet table and the hotkeys are swapped when their merged
/// document changed; custom spelling, keyterms and polish are rebuilt now (their stamps changed), so a
/// problem is logged at the save, not at the next dictation.
pub fn reload_settings(reason: &str) {
    super::snippets_live::reload(reason);
    super::hotkeys::reload(reason);
    // Device profiles (item 474): a profile turned on or off opens or closes its device; a remap applies at once.
    sys::on_main(super::devices::sync);
    let _ = crate::spelling_tools::refresh(&log);
    let _ = crate::keyterms::list_kept();
    let _ = super::polish_call::current();
    // `[pill] placement` (item 184): the pill and the menu-bar item follow a change at once.
    sys::on_main(super::pill::placement_changed);
    log(&format!("[settings] reloaded ({reason})"));
}

/// A switch file, cues.toml or the display name changed (or may have, before the watch was armed).
fn switches_changed() {
    refresh_modes();
    super::cues::reload();
    // The display name: the pill, its menus and the notifications read it from here.
    if super::name::reload() {
        super::sys::on_main(super::pill::name_changed);
    }
}

fn watch_main(taps: Option<Arc<tap::TapThread>>) {
    let mut kq = match Kq::new() {
        Ok(k) => k,
        Err(e) => {
            log(&format!("[watch] kqueue failed: {e}; exiting 70"));
            std::process::exit(70);
        }
    };
    let w: W = Rc::new(Watch { taps, last_check: Cell::new(None), coalesce_timer: kq::timer_id(), heartbeat: Heartbeat::default(), strikes: Cell::new(0), switches: RefCell::new(None), elsewhere: RefCell::new(Vec::new()), settings_timer: kq::timer_id(), synergy: RefCell::new(None), procs: RefCell::new(None) });
    let mut paths: Vec<String> = modes::ALL.iter().map(|s| s.path()).collect();
    paths.push(super::cues::settings_file().display().to_string());
    paths.push(super::name::file().display().to_string());
    // The settings folder's customizations and config.toml ride the same watch (one per folder): an
    // edit, a pull or an editor's save-by-rename reloads them, debounced (settings_changed).
    let settings_watch = dictation_core::env::var("DICTATION_SETTINGS_WATCH").as_deref() != Ok("off");
    if settings_watch {
        paths.extend(settings_names().into_iter().map(|n| crate::config::get().config_dir.join(n).display().to_string()));
    } else {
        log("[settings] live reload off (DICTATION_SETTINGS_WATCH=off): customizations are read at start only");
    }
    // The test hook that widens the window below (test-display-name.sh): this thread waits before arming.
    if let Some(ms) = dictation_core::env::var("DICTATION_TEST_WATCH_ARM_DELAY_MS").ok().and_then(|v| v.parse::<u64>().ok()) {
        std::thread::sleep(std::time::Duration::from_millis(ms.min(10_000)));
    }
    let ws = w.clone();
    *w.switches.borrow_mut() = Some(SwitchFiles::start(&mut kq, &paths, move |kq| {
        switches_changed();
        if settings_watch {
            settings_changed(&ws, kq);
        }
    }));
    // run() read these files on the main thread before this thread existed; a write in between (a rename
    // from the pill or `dictation display-name set` right after a start) raised no event, because nothing was
    // watching yet, and stayed unseen until the next change (test-display-name.sh failed on it under a loaded
    // gate, 2026-11-29). Read them once more now that they are watched; unchanged files log nothing.
    switches_changed();
    super::hotkeys::start_in_daemon();
    if settings_watch {
        arm_elsewhere(&w, &mut kq);
    }
    let w2 = w.clone();
    *w.synergy.borrow_mut() = Some(SynergyLog::start(
        &mut kq,
        crate::pointer::log_path(),
        |remote| {
            tap::POINTER_REMOTE.store(remote, Ordering::Relaxed);
            // A crossing: the matcher starts fresh, and local evidence may be logged again.
            tap::LOCAL_EVIDENCE_LOGGED.store(false, Ordering::Relaxed);
            super::snippets_live::ask_reset();
            log(&format!("[pointer] synergy pointer now {}", if remote { "REMOTE (sway)" } else { "local (Mac)" }));
        },
        move |kq| {
            super::snippets_live::SYNERGY_SERVER_STARTED.store(tap::unix_now().to_bits(), Ordering::Relaxed);
            // Let synergy-core finish creating its tap, then get back in front.
            let w3 = w2.clone();
            kq.timer(kq::timer_id(), 1500, false, 100, move |kq, _| {
                reinsert(&w3, "synergy logged a server start".into());
                request_tap_order_check(&w3, kq);
            });
        },
    ));
    let w4 = w.clone();
    let procs = ProcWatch::start(&mut kq, vec![SYNERGY.into(), BTT.into()], move |kq, _, event| {
        bump(Counter::Proc);
        log(&format!("[proc] {event}"));
        request_tap_order_check(&w4, kq);
    });
    *w.procs.borrow_mut() = Some(procs);
    check_tap_order(&w);
    // The app's agent sees an upgrade replace its bundle as it happens (the minute tick is the backstop).
    super::app_bundle::watch_bundle(&mut kq);
    let w5 = w.clone();
    kq.timer(kq::timer_id(), HEARTBEAT_S * 1000, true, 5000, move |kq, _| minute_tick(&w5, kq));
    kq.run();
}

