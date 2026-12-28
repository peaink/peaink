//! The snippet expander, live (SnippetRecognizer.swift's fire gates, SnippetTable.swift's loader,
//! MacSnippetDelivery.swift, SwaySnippetDelivery.swift's deliverSnippet): the table loaded from
//! snippets.toml while a mode is on, the matcher fed by the snippet tap ON THE TAPS' THREAD, and
//! each fire delivered on a worker thread, to sway (in-band Deletes through Synergy, then the
//! remote script) or to the Mac (BackSpaces, then pastes through a transient clipboard the keeper
//! restores), behind every gate of the Swift: modes, the [mac] policy, local evidence, BetterTouchTool
//! ahead of synergy-core, a stale fire, a key typed after the match, the frontmost app changing.
//!
//! The tap callback does only field reads, the layout lookup and the matcher; a fire is handed to
//! the worker through a channel. Characters and snippet text are never logged: a fire logs its id.

use super::counters::log;
use super::deliver::{HidPoster, Poster, KC_V};
use super::keeper::{Keeper, Save};
use super::pasteboard::{self, SAVE_CAP_BYTES};
use super::{cues, layout, tap};
use crate::recognizer::{self as rz, Event, Fire, Input, Matcher, Start, Table};
use objc2_core_graphics::CGEventFlags;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;

/// 0 off, 1 shadow, 2 live.
pub static SWAY_MODE: AtomicU8 = AtomicU8::new(0);
pub static MAC_MODE: AtomicU8 = AtomicU8::new(0);
/// Physical (untagged) keyDowns the matcher saw: Mac delivery aborts if it moved since the match.
pub static PHYSICAL_SEQ: AtomicU64 = AtomicU64::new(0);
pub static BTT_AHEAD: AtomicBool = AtomicBool::new(false);
/// Wall-clock time of synergy-core's last in-process "started server" (f64 bits).
pub static SYNERGY_SERVER_STARTED: AtomicU64 = AtomicU64::new(0);
/// Mac deliveries queued or running (the footprint watchdog waits for them).
pub static MAC_IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
/// While a delivery runs: what our own keys reset the matcher to (gen, ends at a word start).
static OWN_RESET: Mutex<Option<(u64, bool)>> = Mutex::new(None);
static OWN_GEN: AtomicU64 = AtomicU64::new(0);
static TABLE: RwLock<Option<Arc<Table>>> = RwLock::new(None);
/// Set whenever the table or the context changes: the tap thread resets its matcher.
static RESET_ASKED: AtomicBool = AtomicBool::new(false);

const STALE_FIRE_S: f64 = 0.25;
const MAC_PRE_PASTE_S: f64 = 0.1;
const MAC_PASTE_SETTLE_S: f64 = 0.12;
const MAC_RESTORE_S: f64 = 0.3;
const KC_DELETE: u16 = 51;
const ORCA: &str = "com.stablyai.orca";

fn mode_word(m: u8) -> &'static str {
    match m {
        1 => "shadow",
        2 => "live",
        _ => "off",
    }
}

fn table() -> Option<Arc<Table>> {
    TABLE.read().ok().and_then(|g| g.clone())
}

pub fn ask_reset() {
    RESET_ASKED.store(true, Ordering::Relaxed);
}

pub fn active() -> bool {
    SWAY_MODE.load(Ordering::Relaxed) != 0 || MAC_MODE.load(Ordering::Relaxed) != 0
}

// ── the loader ─────────────────────────────────────────────────────────────

static LAST_DIGEST: Mutex<(String, usize)> = Mutex::new((String::new(), 0));
static LOADER_STARTED: AtomicBool = AtomicBool::new(false);

/// Loads snippets.toml when it changed (or clears the table when both modes are off).
/// What the live table was built from (dictation-core last_good).
static LIVE: std::sync::Mutex<Option<dictation_core::last_good::Snapshot>> = std::sync::Mutex::new(None);

pub fn reload(reason: &str) {
    if !active() {
        if TABLE.write().map(|mut g| g.take().is_some()).unwrap_or(false) {
            log("[snippet] loader stopped; table cleared");
        }
        LOADER_STARTED.store(false, Ordering::Relaxed);
        *LIVE.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if let Ok(mut d) = LAST_DIGEST.lock() {
            *d = (String::new(), 0);
        }
        RESET_ASKED.store(true, Ordering::Relaxed);
        return;
    }
    let path = crate::config::get().snippets_file();
    if !LOADER_STARTED.swap(true, Ordering::Relaxed) {
        // The Swift's line: validate-live and --self-test-dictation read the data folder from it.
        log(&format!("[snippet] loader started ({})", path.display()));
    }
    let m = match dictation_core::layers::load(&crate::config::resolved(dictation_core::layers::Kind::Snippets)) {
        Ok(m) => m,
        Err(p) => {
            let n = LAST_DIGEST.lock().map(|d| d.1).unwrap_or(0);
            return log(&format!("[snippet] *** {p} ({reason}) -- keeping the last table ({n} snippets) ***"));
        }
    };
    let digest = crate::polish::sha256_hex(m.text.as_bytes());
    let mut last = LAST_DIGEST.lock().unwrap_or_else(|e| e.into_inner());
    if last.0 == digest {
        return;
    }
    for w in &m.warnings {
        log(&format!("[snippet] {w}"));
    }
    match crate::snippets::parse_document(&m.text) {
        Err(e) => log(&format!("[snippet] *** {} is invalid ({reason}) -- keeping the last table ({} snippets): {} ***", m.sources.join(" + "), last.1, e.first().cloned().unwrap_or_default())),
        Ok((entries, mac)) => {
            let t = Table::new(&entries, mac, digest.clone());
            // The last good set (dictation-core last_good): a vanished own file (a cloud drive not mounted,
            // a deleted file) or a table emptied by a half-written save keeps the live table.
            let next = dictation_core::last_good::Snapshot { entries: t.snippets.len(), own_file: dictation_core::layers::own_file_exists(&crate::config::resolved(dictation_core::layers::Kind::Snippets)) };
            let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
            if let dictation_core::last_good::Verdict::Keep(why) = dictation_core::last_good::decide(*live, next, &path.display().to_string()) {
                return log(&format!("[snippet] *** {why} ({reason}) ***"));
            }
            *live = Some(next);
            if last.1 > 0 && t.snippets.len() * 2 < last.1 {
                log(&format!("[snippet] *** snippet count dropped from {} to {} -- check `dictation snippets lint` ***", last.1, t.snippets.len()));
            }
            *last = (digest, t.snippets.len());
            log(&format!("[snippet] table loaded ({reason}): {}", t.summary()));
            if let Ok(mut g) = TABLE.write() {
                *g = Some(Arc::new(t));
            }
            RESET_ASKED.store(true, Ordering::Relaxed);
        }
    }
}

/// Re-reads both mode files; logs a change, resets the matcher on one, starts or stops the table.
pub fn refresh_modes(sway: crate::modes::Mode, mac: crate::modes::Mode, sources: &str) {
    let w = |m: crate::modes::Mode| match m {
        crate::modes::Mode::Off => 0u8,
        crate::modes::Mode::Shadow => 1,
        crate::modes::Mode::Live => 2,
    };
    let (s, m) = (w(sway), w(mac));
    static SOURCES: Mutex<String> = Mutex::new(String::new());
    let mut src = SOURCES.lock().unwrap_or_else(|e| e.into_inner());
    let changed = s != SWAY_MODE.load(Ordering::Relaxed) || m != MAC_MODE.load(Ordering::Relaxed);
    if changed || *src != sources {
        log(&format!("[snippet] modes sway={} mac={} ({sources})", mode_word(s), mode_word(m)));
    }
    *src = sources.to_string();
    SWAY_MODE.store(s, Ordering::Relaxed);
    MAC_MODE.store(m, Ordering::Relaxed);
    if changed {
        RESET_ASKED.store(true, Ordering::Relaxed);
        reload(if active() { "start" } else { "stop" });
    }
}

// ── the taps' thread ───────────────────────────────────────────────────────

thread_local! {
    static MATCHER: RefCell<Matcher> = RefCell::new(Matcher::default());
    static QUIET: RefCell<Option<objc2_core_foundation::CFRetained<objc2_core_foundation::CFRunLoopTimer>>> = const { RefCell::new(None) };
}

fn context_active(t: &Table) -> bool {
    if t.is_empty() {
        return false;
    }
    if tap::POINTER_REMOTE.load(Ordering::Relaxed) {
        SWAY_MODE.load(Ordering::Relaxed) != 0
    } else {
        MAC_MODE.load(Ordering::Relaxed) != 0 && !layout::ime_active()
    }
}

/// Reset the matcher (the tap was disabled, a click, our own keys, a local key under remote).
pub fn reset_on_tap_thread(to: Start) {
    MATCHER.with(|m| m.borrow_mut().reset_to(to));
}

/// The snippet tap's work for one event (taps' thread). `kind`: 0 keyDown, 1 a mouse down.
pub fn on_tap_event(kind: u8, keycode: u16, flags: u64, autorepeat: bool, ours: bool) {
    let Ok(g) = TABLE.read() else { return };
    let Some(t) = g.as_ref() else { return };
    if RESET_ASKED.swap(false, Ordering::Relaxed) {
        MATCHER.with(|m| m.borrow_mut().reset(true));
    }
    if !context_active(t) {
        return;
    }
    if ours {
        if kind == 0 {
            let to = OWN_RESET.lock().ok().and_then(|g| g.map(|(_, b)| if b { Start::Word } else { Start::MidWord })).unwrap_or(Start::Unknown);
            MATCHER.with(|m| m.borrow_mut().reset_to(to));
        }
        return;
    }
    let now = tap::now();
    let input = if kind == 0 {
        PHYSICAL_SEQ.fetch_add(1, Ordering::Relaxed);
        rz::match_input(keycode, flags, autorepeat, layout::translate)
    } else {
        Input::Reset(true)
    };
    let r = MATCHER.with(|m| m.borrow_mut().observe(input, now, t));
    match r.event {
        Event::None => {}
        Event::Fire { index, start, boundary } => fire(t, index, start, boundary, false),
        Event::FireIfWordStart { index, start, boundary } => fire(t, index, start, Some(boundary), true),
        Event::Arm { deadline, .. } => arm_quiet(deadline - now),
    }
}

fn arm_quiet(after: f64) {
    QUIET.with(|q| {
        let mut q = q.borrow_mut();
        if q.is_none() {
            *q = super::sys::add_timer_tolerance(1e9, 0.0, 0.0, || {
                let fired = MATCHER.with(|m| m.borrow_mut().tick(tap::now()));
                if let Some((index, start)) = fired {
                    if let Some(t) = table() {
                        fire(&t, index, start, None, false);
                    }
                } else if let Some((_, deadline, _)) = MATCHER.with(|m| m.borrow().pending) {
                    arm_quiet(deadline - tap::now() + 0.002);
                }
            });
        }
        if let Some(t) = q.as_ref() {
            t.set_next_fire_date(objc2_core_foundation::CFAbsoluteTimeGetCurrent() + after.max(0.0));
        }
    });
}

struct Job {
    fire: Fire,
    trigger: String,
    origin_class: String,
    apple: bool,
    start: f64,
    fired_at: f64,
    remote: bool,
    verify: bool,
    boundary: Option<char>,
    key_seq: u64,
}

fn worker() -> &'static Mutex<Sender<Job>> {
    static W: OnceLock<Mutex<Sender<Job>>> = OnceLock::new();
    W.get_or_init(|| {
        let (tx, rx) = channel::<Job>();
        let _ = std::thread::Builder::new().name("inkwire-snippets".into()).spawn(move || {
            for j in rx {
                if j.remote {
                    sway_fire(j);
                } else {
                    mac_fire(j);
                }
            }
        });
        Mutex::new(tx)
    })
}

/// A match (taps' thread): handed to the worker at once.
fn fire(t: &Table, index: usize, start: f64, boundary: Option<char>, verify: bool) {
    let Some(s) = t.snippets.get(index) else { return };
    let remote = tap::POINTER_REMOTE.load(Ordering::Relaxed);
    if remote && verify {
        return; // sway cannot read the text before the trigger: an unsure word start stays unfired
    }
    let job = Job {
        fire: s.fire(boundary),
        trigger: s.trigger.iter().collect(),
        origin_class: s.origin_class.clone(),
        apple: s.apple,
        start,
        fired_at: tap::now(),
        remote,
        verify,
        boundary,
        key_seq: PHYSICAL_SEQ.load(Ordering::Relaxed),
    };
    if let Ok(w) = worker().lock() {
        let _ = w.send(job);
    }
}

fn arm_own_reset(f: &Fire) -> u64 {
    let gen = OWN_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    if let Ok(mut g) = OWN_RESET.lock() {
        *g = Some((gen, f.ends_at_word_start()));
    }
    gen
}

fn clear_own_reset(gen: u64) {
    if let Ok(mut g) = OWN_RESET.lock() {
        if g.is_some_and(|(x, _)| x == gen) {
            *g = None;
        }
    }
}

fn post_erase(n: usize) -> bool {
    for _ in 0..n.min(crate::snippets::MAX_ERASE) {
        if !HidPoster.press(KC_DELETE, CGEventFlags(0)) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    true
}

// ── sway ───────────────────────────────────────────────────────────────────

fn notify_failure(id: &str, reason: &str) {
    static LAST: Mutex<f64> = Mutex::new(0.0);
    let now = tap::unix_now();
    let mut l = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if now - *l <= 60.0 {
        return;
    }
    *l = now;
    let safe: String = reason.chars().filter(|c| c.is_alphanumeric() || " :=-_.".contains(*c)).take(120).collect();
    cues::notify("Snippet not delivered", &format!("{id} (sway): {safe}"), concat!(dictation_core::identity_name!(), "-snippet"), None);
}

fn sway_fire(j: Job) {
    let mode = SWAY_MODE.load(Ordering::Relaxed);
    let f = &j.fire;
    if mode == 0 {
        return;
    }
    if tap::LAST_LOCAL_KEY_AT.load(Ordering::Relaxed) != 0 && f64::from_bits(tap::LAST_LOCAL_KEY_AT.load(Ordering::Relaxed)) >= j.start - 0.001 {
        return log(&format!("[snippet] {} vetoed: its keys reached the Mac (pointer is local)", f.id));
    }
    if BTT_AHEAD.load(Ordering::Relaxed) {
        return log(&format!("[snippet] {} matched but BetterTouchTool is ahead of synergy-core -- standing down (BTT acts on it)", f.id));
    }
    if mode == 1 {
        return log(&format!("[snippet] shadow would-fire {} erase={} steps={}", f.id, f.erase, f.steps.len()));
    }
    let gen = arm_own_reset(f);
    let waited = tap::now() - j.fired_at;
    if waited > STALE_FIRE_S {
        clear_own_reset(gen);
        log(&format!("[snippet] {} dropped: waited {} ms behind another sway delivery -- an erase now would hit newer keystrokes", f.id, (waited * 1000.0) as i64));
        return notify_failure(&f.id, "delivery queue busy");
    }
    if crate::config::sway_host().is_none() {
        clear_own_reset(gen);
        return log(&format!("[snippet] {} vetoed: no sway host configured (config.toml [delivery] sway_host)", f.id));
    }
    if super::proc::newest("synergy-core").is_none() {
        clear_own_reset(gen);
        return log(&format!("[snippet] {} vetoed: synergy-core is not running", f.id));
    }
    log(&format!("[snippet] fire {} erase={} steps={}", f.id, f.erase, f.steps.len()));
    // The shared sway thread, so a snippet and a dictation never interleave there.
    let f = f.clone();
    let (tx, rx) = channel::<()>();
    if let Ok(q) = super::route::sway_queue().lock() {
        let _ = q.send(Box::new(move || {
            if !crate::pointer::is_remote(&crate::pointer::log_path()) {
                log(&format!("[snippet] {} vetoed: fresh read says the pointer is on the Mac", f.id));
            } else {
                if !post_erase(f.erase) {
                    log(&format!("[snippet] {} in-band erase could not create events; inserting without erase", f.id));
                }
                let (script, payloads) = crate::sway::build(&f.steps, &crate::sway::Options::default());
                let r = match crate::config::sway_host() {
                    Some(h) => crate::sway::run_remote(&h, &script, &payloads, Duration::from_secs(20)),
                    None => crate::sway::RemoteResult::not_configured(),
                };
                log(&format!("[snippet] {} delivery {} erase=inbandx{} {}", f.id, if r.ok() { "OK" } else { "FAILED" }, f.erase, r.summary()));
                if !r.ok() {
                    notify_failure(&f.id, &r.summary());
                }
            }
            let _ = tx.send(());
        }));
    }
    let _ = rx.recv_timeout(Duration::from_secs(30));
    clear_own_reset(gen);
}

// ── the Mac ────────────────────────────────────────────────────────────────

#[derive(PartialEq)]
enum Before {
    WordStart,
    MidWord,
    Unreadable,
}

fn before_text(b: &Before) -> &'static str {
    match b {
        Before::WordStart => "word start",
        Before::MidWord => "a letter before it",
        Before::Unreadable => "nothing readable",
    }
}

/// The character before the trigger in the focused field (Accessibility): a word start or not.
fn text_before_trigger(pid: Option<i32>, trigger: &str, boundary: char) -> Before {
    let Some(pid) = pid else { return Before::Unreadable };
    let Some((text, caret)) = super::sys::focused_text_and_caret(pid) else { return Before::Unreadable };
    let units: Vec<u16> = text.encode_utf16().collect();
    if caret > units.len() {
        return Before::Unreadable;
    }
    let before = String::from_utf16_lossy(&units[..caret]);
    let with_b = format!("{trigger}{boundary}");
    let typed = if before.ends_with(&with_b) {
        with_b
    } else if before.ends_with(trigger) {
        trigger.to_string()
    } else {
        return Before::Unreadable;
    };
    match before[..before.len() - typed.len()].chars().last() {
        None => Before::WordStart,
        Some(c) if rz::is_word_separator(c) => Before::WordStart,
        Some(_) => Before::MidWord,
    }
}

fn mac_fire(j: Job) {
    let mode = MAC_MODE.load(Ordering::Relaxed);
    if mode == 0 || layout::ime_active() {
        return;
    }
    let f = &j.fire;
    let app = objc2_app_kit::NSWorkspace::sharedWorkspace().frontmostApplication();
    let front = app.as_ref().and_then(|a| a.bundleIdentifier()).map(|b| b.to_string()).unwrap_or_else(|| "?".into());
    let pid = app.as_ref().map(|a| a.processIdentifier());
    let Some(t) = table() else { return };
    let decision = t.mac.decide(&front, &j.origin_class, j.apple);
    let what = format!("{} match={} origin={} erase={} steps={} front={front}", f.id, if t.find(&j.trigger).is_some_and(|s| s.word) { "word" } else { "immediate" }, j.origin_class, f.erase, f.steps.len());
    if mode != 2 || decision.is_err() {
        let verdict = match &decision {
            Ok(()) => "would deliver".to_string(),
            Err(why) => format!("stand-down ({why})"),
        };
        let tag = if mode == 1 { "mac shadow would-fire" } else { "mac stand-down" };
        return log(&format!("[snippet] {tag} {what} -> {verdict}"));
    }
    MAC_IN_FLIGHT.fetch_add(1, Ordering::SeqCst);
    let gen = arm_own_reset(f);
    let done = |line: String| {
        MAC_IN_FLIGHT.fetch_sub(1, Ordering::SeqCst);
        clear_own_reset(gen);
        log(&line);
    };
    let mut fired_at = j.fired_at;
    if j.verify {
        let b = j.boundary.unwrap_or(' ');
        let mut before = text_before_trigger(pid, &j.trigger, b);
        if before == Before::Unreadable {
            std::thread::sleep(Duration::from_millis(50));
            before = text_before_trigger(pid, &j.trigger, b);
        }
        if before != Before::WordStart {
            return done(format!("[snippet] mac stand-down {what} -> start unknown (after a held key, arrow or chord) and the field says {}", before_text(&before)));
        }
        fired_at = tap::now();
    }
    if j.apple && front == ORCA {
        if let Some(p) = pid {
            if !super::sys::focus_is_xterm(p) {
                return done(format!("[snippet] mac stand-down {what} -> focus is not an xterm terminal: Apple's Text Replacement expands it there"));
            }
        }
    }
    let started = tap::now();
    let (ok, reason) = deliver_mac(f, pid, j.key_seq, fired_at);
    let ms = ((tap::now() - started) * 1000.0) as i64;
    done(format!("[snippet] mac {} {what} {reason} {ms} ms", if ok { "fire" } else { "NOT delivered" }));
    if !ok {
        cues::notify("Snippet not delivered", &format!("{}: {}", f.id, reason.chars().take(100).collect::<String>()), concat!(dictation_core::identity_name!(), "-snippet"), None);
    }
}

pub(super) fn keeper() -> &'static Keeper {
    static K: OnceLock<Keeper> = OnceLock::new();
    K.get_or_init(|| Keeper::new(None))
}

/// BackSpaces, then each action (pastes through the keeper's transient clipboard), stopping the
/// moment the frontmost app changes or a key is typed; the clipboard restored after.
fn deliver_mac(f: &Fire, front_pid: Option<i32>, key_seq: u64, fired_at: f64) -> (bool, String) {
    let waited = tap::now() - fired_at;
    if waited > STALE_FIRE_S {
        return (false, format!("dropped: waited {} ms -- an erase now would hit newer keystrokes", (waited * 1000.0) as i64));
    }
    let unsafe_now = || -> Option<&'static str> {
        let pid = objc2_app_kit::NSWorkspace::sharedWorkspace().frontmostApplication().map(|a| a.processIdentifier());
        if pid != front_pid {
            return Some("the frontmost app changed");
        }
        if PHYSICAL_SEQ.load(Ordering::Relaxed) != key_seq {
            return Some("a key was typed after the match");
        }
        None
    };
    let Some(actions) = rz::mac_actions(&f.steps) else { return (false, "a step key has no Mac keycode".into()) };
    let mut hold = match keeper().save(SAVE_CAP_BYTES) {
        Save::Held(h) => h,
        Save::OverCap(sizes) => return (false, format!("the clipboard is over {} MB -- not delivered rather than lose it [{sizes}]", SAVE_CAP_BYTES >> 20)),
        Save::Failed(why) => return (false, format!("{why} -- not delivered rather than lose the clipboard")),
    };
    if let Some(why) = unsafe_now() {
        return (false, format!("vetoed before the erase: {why}"));
    }
    if !post_erase(f.erase) {
        return (false, "could not create BackSpace events".into());
    }
    std::thread::sleep(Duration::from_secs_f64(MAC_PRE_PASTE_S));
    let pb = pasteboard::open(None);
    let (mut ours, mut pastes, mut failure) = (-1isize, 0, None::<String>);
    for a in actions {
        if let Some(why) = unsafe_now() {
            failure = Some(format!("stopped mid-delivery: {why}"));
            break;
        }
        match a {
            rz::MacAction::Paste(t) => {
                ours = match keeper().write(&mut hold, &t, &pb, SAVE_CAP_BYTES) {
                    Ok(cc) => cc,
                    Err(why) => {
                        failure = Some(format!("stopped mid-delivery: {why}"));
                        break;
                    }
                };
                if !HidPoster.press(KC_V, CGEventFlags::MaskCommand) {
                    failure = Some("could not post Cmd+V".into());
                    break;
                }
                pastes += 1;
                std::thread::sleep(Duration::from_secs_f64(MAC_PASTE_SETTLE_S));
            }
            rz::MacAction::Key(kc, shift) => {
                if !HidPoster.press(kc, if shift { CGEventFlags::MaskShift } else { CGEventFlags(0) }) {
                    failure = Some(format!("could not post key {kc}"));
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            rz::MacAction::Delay(d) => std::thread::sleep(Duration::from_secs_f64(d)),
        }
    }
    if ours != -1 {
        std::thread::sleep(Duration::from_secs_f64(MAC_RESTORE_S));
        if let Some(why) = hold.restore(ours) {
            log(&format!("[snippet] {} clipboard not restored: {why}", f.id));
        }
    }
    match failure {
        Some(w) => (false, w),
        None => (true, format!("pastes={pastes} erase={}", f.erase)),
    }
}
