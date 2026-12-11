//! Secure Event Input, watched for the hotkeys: while an app holds it (a password field, a
//! terminal's Secure Keyboard Entry, a browser that kept it after a password fill), macOS ignores a
//! keyboard press of an Option-only or Option+Shift chord as a registered hotkey and types its
//! character instead (`Chord::dropped_under_secure_input`; measured 2026-12-03, Option+S typed ß).
//! Nothing reaches this process then, so the press itself cannot be reported; what is logged is the
//! condition: when it starts, who holds it and which registered chords it silences, and when it ends.
//! Every keyboard event tap is blind for the same time, so no snippet expands (item 175): a hold that
//! lasts gets a banner naming the holder, since only leaving its password field ends it.
//!
//! Read every 20 s on the main thread (a banner within 2 min of a hold's start, cleared within 20 s
//! of its end) (`IsSecureEventInputEnabled`, then the holder's pid from
//! the session dictionary and IOConsoleUsers; no file I/O), only while hotkeys are on.

use super::counters::log;
use super::sys;
use objc2_core_foundation::CFString;
use std::ffi::c_void;

const POLL_S: f64 = 20.0;
/// A test's shorter poll (seconds, 0.2 to 60).
const POLL_ENV: &str = "DICTATION_SECURE_INPUT_POLL_S";

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGSessionCopyCurrentDictionary() -> *mut c_void;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFDictionaryGetValue(d: *const c_void, key: *const c_void) -> *const c_void;
    fn CFNumberGetValue(n: *const c_void, ty: isize, out: *mut c_void) -> u8;
    fn CFArrayGetCount(a: *const c_void) -> isize;
    fn CFArrayGetValueAtIndex(a: *const c_void, i: isize) -> *const c_void;
    fn CFRelease(p: *const c_void);
}

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IORegistryGetRootEntry(port: u32) -> u32;
    fn IORegistryEntryCreateCFProperty(entry: u32, key: *const c_void, alloc: *const c_void, options: u32) -> *mut c_void;
    fn IOObjectRelease(o: u32) -> i32;
}

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    fn IsSecureEventInputEnabled() -> u8;
}

const K_CF_NUMBER_SINT32: isize = 3;
const PID_KEY: &str = "kCGSSessionSecureInputPID";

/// `d[PID_KEY]` as a pid, when it is one.
///
/// # Safety
/// `d` must be a live CFDictionary.
unsafe fn pid_in(d: *const c_void) -> Option<i32> {
    let key = CFString::from_static_str(PID_KEY);
    let v = CFDictionaryGetValue(d, (&*key as *const CFString).cast());
    let mut pid: i32 = 0;
    let ok = !v.is_null() && CFNumberGetValue(v, K_CF_NUMBER_SINT32, (&mut pid as *mut i32).cast()) != 0;
    (ok && pid > 0).then_some(pid)
}

/// Every pid this session's records name as holding Secure Event Input; empty when it is off.
/// The two records disagree at times (2026-12-03: the window server's session dictionary named
/// Orca while IOConsoleUsers, what `ioreg` and hotkey-health read, named Google Chrome, which had
/// just filled a password), so both are named. On/off itself is `IsSecureEventInputEnabled`.
pub fn holders() -> Vec<i32> {
    let (session, console) = holder_records();
    let mut out: Vec<i32> = session.into_iter().collect();
    for p in console {
        if !out.contains(&p) {
            out.push(p);
        }
    }
    if out.is_empty() && is_on() {
        out.push(0); // on, holder unnamed
    }
    out
}

/// The two records: the window server's session dictionary, and IOConsoleUsers. Measured on
/// 2026-12-04 (item 175): the session dictionary names the app in front, not the holder (a helper
/// started under launchd was named TextEdit, the front app, while IOConsoleUsers named the app in
/// front when the hold began), and on 2026-12-03 it named Orca while Chrome held it. So only
/// IOConsoleUsers can say whether the holder is the app in front (`feed_wanted`).
fn holder_records() -> (Option<i32>, Vec<i32>) {
    // SAFETY: Carbon's flag; a copied session dictionary and a copied IOConsoleUsers array, each
    // released once, their members read only while their owner lives.
    unsafe {
        if IsSecureEventInputEnabled() == 0 {
            return (None, Vec::new());
        }
        let mut session = None;
        let mut out = Vec::new();
        let d = CGSessionCopyCurrentDictionary();
        if !d.is_null() {
            session = pid_in(d);
            CFRelease(d);
        }
        let root = IORegistryGetRootEntry(0);
        let key = CFString::from_static_str("IOConsoleUsers");
        let users = IORegistryEntryCreateCFProperty(root, (&*key as *const CFString).cast(), std::ptr::null(), 0);
        IOObjectRelease(root);
        if !users.is_null() {
            for i in 0..CFArrayGetCount(users) {
                if let Some(p) = pid_in(CFArrayGetValueAtIndex(users, i)) {
                    if !out.contains(&p) {
                        out.push(p);
                    }
                }
            }
            CFRelease(users);
        }
        (session, out)
    }
}

/// Whether any app holds Secure Event Input now (any thread).
pub fn is_on() -> bool {
    // SAFETY: Carbon's read-only flag.
    unsafe { IsSecureEventInputEnabled() != 0 }
}

/// "Google Chrome (pid 40335)", or the bare pid when no app has it.
pub fn describe(pid: i32) -> String {
    if pid == 0 {
        return "an app macOS does not name".into();
    }
    match objc2_app_kit::NSRunningApplication::runningApplicationWithProcessIdentifier(pid).and_then(|a| a.localizedName()) {
        Some(name) => format!("{name} (pid {pid})"),
        None => format!("pid {pid}"),
    }
}

/// A hold seen this long gets a banner (seen up to one poll late, so within 2 min of its start) (the taps' blindness is the person's problem only if it lasts);
/// it is repeated while the hold lasts. A test sets a shorter wait.
const BANNER_AFTER_S: f64 = 100.0;
const BANNER_REPEAT_S: f64 = 1800.0;
const BANNER_ENV: &str = "DICTATION_SECURE_INPUT_BANNER_S";
const BANNER_GROUP: &str = "dictation-secure-input";

struct Hold {
    pids: Vec<i32>,
    since: f64,
    banner_at: Option<f64>,
}

thread_local! {
    static HELD: std::cell::RefCell<Option<Hold>> = const { std::cell::RefCell::new(None) };
    static ARMED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Holders whose hold is the system doing its job (a locked screen, an authentication sheet, the
/// password manager open): the key feed is never armed for them (item 175, owner 2026-12-03).
const SYSTEM_HOLDERS: [&str; 4] = ["loginwindow", "SecurityAgent", "coreautha", "1Password"];

/// Whether the key feed's forwarder should run (item 175): an app holds Secure Input, none of the
/// holders is one of `SYSTEM_HOLDERS`, and no holder is the app in front (its own password field
/// is where the person types: never forwarded). `names` as "Google Chrome (pid 40335)".
pub fn feed_wanted(pids: &[i32], names: &[String], console: &[i32], front_pid: Option<i32>) -> Result<(), &'static str> {
    if pids.is_empty() {
        return Err("Secure Input is off");
    }
    if names.iter().any(|n| SYSTEM_HOLDERS.iter().any(|s| n == s || n.starts_with(&format!("{s} ")))) {
        return Err("a system holder (lock screen, authentication or the password manager)");
    }
    if front_pid.is_some_and(|f| console.contains(&f)) {
        return Err("the holder is in front (its own password field)");
    }
    Ok(())
}

/// The settings folder's optional forwarder switch: `hooks/secure-input armed|disarmed`.
fn hook_path() -> std::path::PathBuf {
    crate::config::get().config_dir.join("hooks").join("secure-input")
}

/// Re-decides the key feed (main thread): on every poll and every app switch. Every decision uses
/// IOConsoleUsers for "is the holder in front" (the session dictionary names the app in front, which
/// flapped the feed on 2026-12-04 each time the person switched apps), both records for "is a system app
/// holding"; the log names both records.
fn rearm() {
    let pids = holders();
    let names: Vec<String> = pids.iter().map(|&p| describe(p)).collect();
    let console = holder_records().1;
    let console_names: Vec<String> = console.iter().map(|&p| describe(p)).collect();
    let front = objc2_app_kit::NSWorkspace::sharedWorkspace().frontmostApplication().map(|a| a.processIdentifier());
    // A system holder named by either record disarms (the session dictionary names loginwindow at the lock screen
    // and 1Password when it is in front, both places where secrets are typed); the front check uses IOConsoleUsers.
    let want = if pids.is_empty() {
        Err("Secure Input is off")
    } else if console.is_empty() {
        Err("IOConsoleUsers names no holder")
    } else {
        feed_wanted(&pids, &names, &console, front)
    };
    if want.is_ok() == ARMED.with(std::cell::Cell::get) {
        return;
    }
    ARMED.with(|a| a.set(want.is_ok()));
    let state = if want.is_ok() { "armed" } else { "disarmed" };
    match want {
        Ok(()) => log(&format!("[snippet] key feed armed: Secure Input held by {} (IOConsoleUsers: {})", names.join(" and "), console_names.join(", "))),
        Err(why) => {
            let (fed, refused) = super::key_feed::counts();
            log(&format!("[snippet] key feed disarmed ({why}; IOConsoleUsers: {}): {fed} keys fed, {refused} refused while armed", if console_names.is_empty() { "none".into() } else { console_names.join(", ") }));
        }
    }
    set_forwarder(state);
}

/// The forwarder's switch, one call at a time and in order: the newest state is always the last
/// one run (separate threads could run an earlier "disarmed" after a later "armed").
fn set_forwarder(state: &'static str) {
    use std::sync::mpsc::{channel, Sender};
    use std::sync::{Mutex, OnceLock};
    static TX: OnceLock<Mutex<Sender<&'static str>>> = OnceLock::new();
    let tx = TX.get_or_init(|| {
        let (tx, rx) = channel::<&'static str>();
        let _ = std::thread::Builder::new().name("inkwire-secure-input-hook".into()).spawn(move || {
            while let Ok(mut state) = rx.recv() {
                while let Ok(newer) = rx.try_recv() {
                    state = newer; // only the newest of a burst matters
                }
                let hook = hook_path();
                use std::os::unix::fs::PermissionsExt;
                if !std::fs::metadata(&hook).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0) {
                    continue;
                }
                let shown = hook.display().to_string();
                let r = super::run::run_process(&shown, &[state], None, std::time::Duration::from_secs(5), None);
                if !r.ok() {
                    log(&format!("[snippet] key feed: {shown} {state} failed: {}", r.stderr_text()));
                }
            }
        });
        Mutex::new(tx)
    });
    if let Ok(t) = tx.lock() {
        let _ = t.send(state);
    }
}

/// Starts the watch (main thread): logs at once if it is already on, then on every change, and
/// shows a banner naming the holder once the hold has lasted `BANNER_AFTER_S` (item 175: while it
/// lasts no keyboard tap sees a key, so no snippet expands). `dropped` lists the registered
/// chords it silences, as "id=chord".
pub fn watch(dropped: fn() -> Vec<String>) {
    let banner_after = dictation_core::env::var_os(BANNER_ENV)
        .and_then(|v| v.to_str()?.parse::<f64>().ok())
        .filter(|s| (0.0..=3600.0).contains(s))
        .unwrap_or(BANNER_AFTER_S);
    let check = move || {
        let now = super::tap::now();
        let pids = holders();
        let names: Vec<String> = pids.iter().map(|&p| describe(p)).collect();
        let named = names.join(" and ");
        let mut held = HELD.with(|h| h.borrow_mut().take());
        match held.as_mut() {
            None if !pids.is_empty() => {
                log(&crate::hotkeys::secure_input_on_line(&named, &dropped()));
                held = Some(Hold { pids: pids.clone(), since: now, banner_at: None });
            }
            Some(h) if pids.is_empty() => {
                let old = h.pids.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(", ");
                log(&format!("[hotkey] Secure Event Input is off again (pid {old} held it {:.0} s): every chord reaches its hotkey, and the keyboard taps see keys again", now - h.since));
                if h.banner_at.is_some() {
                    super::cues::clear_notification(BANNER_GROUP);
                }
                held = None;
            }
            Some(h) if h.pids != pids => {
                // Logged only when IOConsoleUsers changes: the session dictionary follows the app in front, which
                // wrote this line every 20 s as the person switched apps (2026-12-04).
                let console = |v: &[i32]| v.iter().copied().filter(|p| holder_records().1.contains(p)).collect::<Vec<_>>();
                if console(&h.pids) != console(&pids) {
                    log(&format!("[hotkey] Secure Event Input still on, now held by {named}"));
                }
                h.pids = pids.clone();
            }
            _ => {}
        }
        if let Some(h) = held.as_mut() {
            let due = match h.banner_at {
                None => now - h.since >= banner_after,
                Some(at) => now - at >= BANNER_REPEAT_S,
            };
            // A locked screen holds it (loginwindow): nobody is typing, and nothing to do.
            let locked = names.iter().all(|n| n.starts_with("loginwindow "));
            if due && !locked {
                let (title, body) = crate::hotkeys::secure_input_banner(&names, &dropped(), now - h.since);
                super::cues::notify(&title, &body, BANNER_GROUP, None);
                log(&format!("[hotkey] Secure Input banner shown: held by {named} for {:.0} s", now - h.since));
                h.banner_at = Some(now);
            }
        }
        HELD.with(|c| *c.borrow_mut() = held);
        rearm();
    };
    check();
    sys::on_app_activated(|_| rearm());
    let poll = dictation_core::env::var_os(POLL_ENV)
        .and_then(|v| v.to_str()?.parse::<f64>().ok())
        .filter(|s| (0.2..=60.0).contains(s))
        .unwrap_or(POLL_S);
    std::mem::forget(sys::add_timer_tolerance(poll, poll, poll / 6.0, check));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_feed_is_wanted_only_for_another_app_s_hold() {
        let n = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(feed_wanted(&[], &[], &[], Some(1)).is_err());
        assert!(feed_wanted(&[40335], &n(&["Google Chrome (pid 40335)"]), &[40335], Some(39196)).is_ok());
        assert!(feed_wanted(&[40335], &n(&["Google Chrome (pid 40335)"]), &[40335], Some(40335)).is_err(), "its own password field in front");
        // 2026-12-03/04: the session dictionary names the front app (Orca) while IOConsoleUsers names Chrome.
        assert!(feed_wanted(&[39196, 40335], &n(&["Orca (pid 39196)", "Google Chrome (pid 40335)"]), &[40335], Some(39196)).is_ok(), "front named only by the session dictionary");
        for sys in ["loginwindow (pid 185)", "SecurityAgent (pid 9)", "coreautha (pid 8)", "1Password (pid 7)"] {
            assert!(feed_wanted(&[7], &n(&[sys]), &[7], Some(1)).is_err(), "{sys}");
        }
        assert!(feed_wanted(&[1, 2], &n(&["Orca (pid 1)", "coreautha (pid 2)"]), &[1], Some(3)).is_err(), "any system holder disarms");
    }
}
