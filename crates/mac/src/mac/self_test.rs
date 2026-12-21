//! `dictation --self-test-dictation [--live]` (LiveSelfTest.swift): one real dictation, end to end,
//! run by the installed binary itself for a Mac reached only over ssh (a one-shot LaunchAgent
//! started over ssh by a live-validation harness, so this binary's own Accessibility grant
//! applies). The resident bridge is a second process; its firewall sees these posted keys as a
//! keyboard's.
//!
//! The gates: nothing is posted without `--live` (a dry run reports the preconditions); a locked
//! screen, a sleeping display, the screen saver, no Accessibility, no sign-in, gpt-dictate not
//! live, no resident bridge, the pointer on sway and recent input (600 s) are each a skip; keys go
//! only into the throwaway TextEdit document this opens, checked before every key-down; the
//! sentence is said into the BlackHole 2ch loopback (the deterministic audio path), made the
//! default INPUT for the one recording and put back by UID (never an output, volume or mute); the
//! input is switched only while the bridge's log shows no recording starting or running; real
//! input during the run aborts it; the clipboard is put back exactly.
//! One JSON line out (stdout, `--result FILE`, ~/.local/state/dictation/validate-live.jsonl).

use crate::modes::Here as _;
use super::pasteboard::{self, Capture, Saved};
use super::recorder;
use super::run::run_process;
use super::sys;
use objc2_application_services::AXUIElement;
use objc2_core_foundation::{CFBoolean, CFRetained, CFString};
use objc2_core_graphics::{CGEvent, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation, CGEventType};
use regex_lite::Regex;
use serde_json::{json, Map, Value};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const LOOPBACK: &str = "BlackHole 2ch";
const TEXTEDIT: &str = "com.apple.TextEdit";
const TAP_HOLD: Duration = Duration::from_millis(70);
const TAP_GAP_S: f64 = 0.14;

/// What SIGTERM (launchctl bootout) must undo: the default input and the clipboard.
static RESTORE_UID: Mutex<Option<String>> = Mutex::new(None);
struct SendSaved(Saved);
// SAFETY: the saved items are immutable NSString/NSData, read on one thread at a time (the mutex).
unsafe impl Send for SendSaved {}
static CLIPBOARD: Mutex<Option<SendSaved>> = Mutex::new(None);

fn state_dir() -> PathBuf {
    crate::config::get().local_state_dir()
}

fn input_state() -> PathBuf {
    state_dir().join("validate-live.input-restore")
}

fn bridge_log() -> PathBuf {
    crate::config::get().log_file()
}

// ── small readers ───────────────────────────────────────────────────────────

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGSessionCopyCurrentDictionary() -> *mut c_void;
    fn CGMainDisplayID() -> u32;
    fn CGDisplayIsAsleep(display: u32) -> u32;
}

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOServiceMatching(name: *const std::ffi::c_char) -> *mut c_void;
    fn IOServiceGetMatchingService(port: u32, matching: *mut c_void) -> u32;
    fn IORegistryEntryCreateCFProperty(entry: u32, key: *const c_void, alloc: *const c_void, options: u32) -> *mut c_void;
    fn IOObjectRelease(o: u32) -> i32;
}

fn cf_release(p: *mut c_void) {
    extern "C" {
        fn CFRelease(cf: *const c_void);
    }
    if !p.is_null() {
        // SAFETY: a +1 object from a Copy/Create call, released once.
        unsafe { CFRelease(p) };
    }
}

fn session_flag(d: *mut c_void, key: &str) -> Option<bool> {
    use objc2::runtime::AnyObject;
    // SAFETY: a CFDictionary is toll-free bridged to NSDictionary; its values here are CFBooleans (NSNumbers).
    unsafe {
        let dict = &*(d as *const AnyObject);
        let v: Option<objc2::rc::Retained<AnyObject>> = objc2::msg_send![dict, objectForKey: &*objc2_foundation::NSString::from_str(key)];
        v.map(|v| {
            let b: objc2::runtime::Bool = objc2::msg_send![&*v, boolValue];
            b.as_bool()
        })
    }
}

fn screen_locked() -> bool {
    // SAFETY: Copy rule; released below.
    let d = unsafe { CGSessionCopyCurrentDictionary() };
    if d.is_null() {
        return true;
    }
    let locked = session_flag(d, "CGSSessionScreenIsLocked") == Some(true) || session_flag(d, "kCGSSessionOnConsoleKey") == Some(false);
    cf_release(d);
    locked || front().1 == "com.apple.loginwindow"
}

fn hid_idle() -> f64 {
    use objc2::runtime::AnyObject;
    // SAFETY: IOKit's matching dictionary is consumed by the call; the property is +1 and released.
    unsafe {
        let s = IOServiceGetMatchingService(0, IOServiceMatching(c"IOHIDSystem".as_ptr()));
        if s == 0 {
            return -1.0;
        }
        let key = CFString::from_static_str("HIDIdleTime");
        let v = IORegistryEntryCreateCFProperty(s, &*key as *const CFString as *const c_void, std::ptr::null(), 0);
        IOObjectRelease(s);
        if v.is_null() {
            return -1.0;
        }
        let o = &*(v as *const AnyObject);
        let num: objc2::runtime::Bool = objc2::msg_send![o, respondsToSelector: objc2::sel!(unsignedLongLongValue)];
        let ns = if num.as_bool() {
            let n: u64 = objc2::msg_send![o, unsignedLongLongValue];
            n
        } else {
            let len: usize = objc2::msg_send![o, length];
            let bytes: *const u8 = objc2::msg_send![o, bytes];
            if len >= 8 && !bytes.is_null() {
                u64::from_ne_bytes(std::slice::from_raw_parts(bytes, 8).try_into().unwrap_or([0; 8]))
            } else {
                0
            }
        };
        cf_release(v);
        ns as f64 / 1e9
    }
}

fn front() -> (Option<i32>, String) {
    let app = objc2_app_kit::NSWorkspace::sharedWorkspace().frontmostApplication();
    (app.as_ref().map(|a| a.processIdentifier()), app.and_then(|a| a.bundleIdentifier()).map(|b| b.to_string()).unwrap_or_default())
}

fn ax_app(pid: i32) -> CFRetained<AXUIElement> {
    // SAFETY: an application element for a pid.
    unsafe { AXUIElement::new_application(pid) }
}

fn ax_el(el: &AXUIElement, name: &'static str) -> Option<CFRetained<AXUIElement>> {
    sys::ax_attr(el, name).and_then(|v| v.downcast::<AXUIElement>().ok())
}

fn ax_str(el: &AXUIElement, name: &'static str) -> Option<String> {
    sys::ax_attr(el, name).and_then(|v| v.downcast::<CFString>().ok()).map(|s| s.to_string())
}

fn ax_children(el: &AXUIElement, name: &'static str) -> Vec<CFRetained<AXUIElement>> {
    let Some(list) = sys::ax_attr(el, name).and_then(|v| v.downcast::<objc2_core_foundation::CFArray>().ok()) else { return Vec::new() };
    (0..list.count())
        .filter_map(|i| {
            // SAFETY: the array holds AXUIElements; retained for our own copy.
            let p = unsafe { list.value_at_index(i) } as *mut AXUIElement;
            std::ptr::NonNull::new(p).map(|p| unsafe { CFRetained::retain(p) })
        })
        .collect()
}

/// TextEdit shows a file name with or without its extension (Finder's setting).
fn title_matches(t: Option<&str>, title: &str) -> bool {
    t.is_some_and(|t| t == title || title.starts_with(&format!("{t}.")))
}

fn window(pid: i32, title: &str) -> Option<CFRetained<AXUIElement>> {
    ax_children(&ax_app(pid), "AXWindows").into_iter().find(|w| title_matches(ax_str(w, "AXTitle").as_deref(), title))
}

fn find_role(el: &AXUIElement, role: &str, depth: usize) -> Option<CFRetained<AXUIElement>> {
    for c in ax_children(el, "AXChildren") {
        if ax_str(&c, "AXRole").as_deref() == Some(role) {
            return Some(c);
        }
        if depth < 6 {
            if let Some(f) = find_role(&c, role, depth + 1) {
                return Some(f);
            }
        }
    }
    None
}

/// The guard every key-down passes. None = all clear.
fn refusal(pid: i32, title: &str) -> Option<&'static str> {
    if screen_locked() {
        return Some("the screen is locked");
    }
    if front().0 != Some(pid) {
        return Some("the throwaway is not the frontmost app");
    }
    let Some(w) = ax_el(&ax_app(pid), "AXFocusedWindow") else { return Some("no focused window") };
    if title_matches(ax_str(&w, "AXTitle").as_deref(), title) {
        None
    } else {
        Some("the focused window is not the throwaway document")
    }
}

/// The input-override form (a scratch copy under test, never the installed bridge): the
/// resident is a scratch copy started with `DICTATION_TEST_TAGGED_TRIGGERS=1`, which answers only
/// to keys carrying Inkwire's event tag (the live bridge ignores those), and with
/// `DICTATION_INPUT_DEVICE` naming the loopback, so the default input is never switched.
fn scratch_hook() -> bool {
    dictation_core::env::var("DICTATION_TEST_TAGGED_TRIGGERS").as_deref() == Ok("1")
}

/// Left Option twice (flagsChanged 58) or one F13 (105) at the HID point, as a keyboard sends
/// them: untagged, or tagged as Inkwire's own under the scratch hook. Some(why) when it stopped.
fn post(trigger: &str, pid: i32, title: &str) -> Option<String> {
    let Some(src) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) else { return Some("no event source".into()) };
    let tagged = scratch_hook();
    let ev = |ty: CGEventType, code: u16, down: bool, flags: u64| {
        if let Some(e) = CGEvent::new_keyboard_event(Some(&src), code, down) {
            CGEvent::set_type(Some(&e), ty);
            CGEvent::set_flags(Some(&e), CGEventFlags(flags));
            if tagged {
                CGEvent::set_integer_value_field(Some(&e), objc2_core_graphics::CGEventField::EventSourceUserData, super::tap::DICTATION_EVENT_TAG);
            }
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&e));
        }
    };
    let non_coalesced = 0x100u64;
    if trigger == "f13" {
        if let Some(why) = refusal(pid, title) {
            return Some(why.into());
        }
        let f = CGEventFlags::MaskSecondaryFn.0 | non_coalesced;
        ev(CGEventType::KeyDown, 105, true, f);
        std::thread::sleep(Duration::from_millis(40));
        ev(CGEventType::KeyUp, 105, false, f);
        return None;
    }
    let down = CGEventFlags::MaskAlternate.0 | 0x20 | non_coalesced;
    // The guard's Accessibility query can push the gap past the bridge's 0.35 s: a lone tap that
    // took too long is left to expire and the double tap starts over, at most 3 times.
    for _ in 0..3 {
        if let Some(why) = refusal(pid, title) {
            return Some(why.into());
        }
        ev(CGEventType::FlagsChanged, 58, true, down);
        std::thread::sleep(TAP_HOLD);
        ev(CGEventType::FlagsChanged, 58, false, non_coalesced);
        let up_at = Instant::now();
        if let Some(why) = refusal(pid, title) {
            return Some(why.into());
        }
        let spent = up_at.elapsed().as_secs_f64();
        if spent > 0.2 {
            std::thread::sleep(Duration::from_millis(800));
            continue;
        }
        std::thread::sleep(Duration::from_secs_f64((TAP_GAP_S - spent).max(0.0)));
        ev(CGEventType::FlagsChanged, 58, true, down);
        std::thread::sleep(TAP_HOLD);
        ev(CGEventType::FlagsChanged, 58, false, non_coalesced);
        return None;
    }
    Some("the window guard was too slow for a double tap three times".into())
}

// ── the bridge's log ────────────────────────────────────────────────────────

fn log_size() -> u64 {
    std::fs::metadata(bridge_log()).map(|m| m.len()).unwrap_or(0)
}

fn log_since(off: u64) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(bridge_log()) else { return String::new() };
    let size = log_size();
    let _ = f.seek(SeekFrom::Start(if size >= off { off } else { 0 }));
    let mut b = Vec::new();
    let _ = f.read_to_end(&mut b);
    String::from_utf8_lossy(&b).into_owned()
}

/// The log's bytes from `from` to `to` (the bridge's minutes before a dictation).
fn log_between(from: u64, to: u64) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(bridge_log()) else { return String::new() };
    let _ = f.seek(SeekFrom::Start(from));
    let mut b = Vec::new();
    let _ = f.take(to.saturating_sub(from)).read_to_end(&mut b);
    String::from_utf8_lossy(&b).into_owned()
}

/// Each heartbeat line's wakeups, cpu seconds and the counters that fired (the minute tick's own `taporder=1` and
/// `events=none` aside), in order; a heartbeat without wakeups (the first after a start) is left out.
fn heartbeat_minutes(text: &str) -> Vec<(i64, String, Vec<String>)> {
    text.lines()
        .filter(|l| l.contains(" heartbeat footprint="))
        .filter_map(|l| {
            let mut w = None;
            let mut cpu = String::new();
            let mut own = Vec::new();
            for tok in l.split_whitespace() {
                if let Some(v) = tok.strip_prefix("wakeups=") {
                    w = v.parse().ok();
                } else if let Some(v) = tok.strip_prefix("cpu=") {
                    cpu = v.trim_end_matches('s').to_string();
                } else if w.is_some() && tok != "taporder=1" && tok != "events=none" {
                    own.push(tok.to_string());
                }
            }
            w.map(|w| (w, cpu, own))
        })
        .collect()
}

fn join(v: &[i64]) -> String {
    v.iter().map(|w| w.to_string()).collect::<Vec<_>>().join(",")
}

/// The 1-minute load average.
fn load1() -> Option<f64> {
    let mut l = [0f64; 3];
    // SAFETY: getloadavg writes at most 3 doubles into the array.
    (unsafe { libc::getloadavg(l.as_mut_ptr(), 3) } >= 1).then_some((l[0] * 100.0).round() / 100.0)
}

/// The wakeups verdict (6.13.9 failed a run on 8,10, one busy minute on a busy Mac, and one on 22,7 with the person
/// back at the keys, while its quiet minutes were the lowest of any release). `after`:
/// the log since the throwaway closed (the 1st heartbeat still counts the dictation, skipped); `inside`: real input
/// came after that 1st heartbeat. Both minutes single-digit: pass; one not: "more" (read the 4th) and two
/// single-digit minutes of three pass, since a leaked timer raises every minute; input inside: n/a; a fail names
/// what the bridge counted, its cpu, its minutes before (`before`) and the load. Returns (verdict, minutes, note).
fn wakeups_verdict(after: &str, inside: bool, before: &[i64], load: Option<f64>) -> (&'static str, Vec<i64>, Option<String>) {
    let read: Vec<_> = heartbeat_minutes(after).into_iter().skip(1).take(3).collect();
    let ws: Vec<i64> = read.iter().map(|m| m.0).collect();
    if ws.len() < 2 {
        return ("fail", ws, Some("wakeups: fewer than 3 heartbeats after the delivery (the bridge's minute tick did not come)".into()));
    }
    if inside {
        let n = format!("wakeups {} not read: real key or mouse input inside the minutes read (the person's keys and pointer wake the bridge's tap)", join(&ws));
        return ("n/a", ws, Some(n));
    }
    let quiet = ws.iter().filter(|w| **w < 10).count();
    match (ws.len(), quiet) {
        (2, 2) => return ("pass", ws, None),
        (2, 1) => return ("more", ws, None),
        (n, q) if n >= 3 && q >= 2 => {
            let n = format!("wakeups {}: one minute of 10 or more, the others single-digit (a passing disturbance, not a timer the dictation left running)", join(&ws));
            return ("pass", ws, Some(n));
        }
        _ => {}
    }
    let mut own: Vec<String> = read.iter().flat_map(|m| m.2.clone()).collect();
    own.sort();
    let cpus: Vec<&str> = read.iter().map(|m| m.1.as_str()).collect();
    let mut n = format!("wakeups {} (cpu {} s; single digits wanted in two of the minutes read): ", join(&ws), cpus.join(","));
    if own.is_empty() {
        n += "no event counted by the bridge in those minutes (the minute tick only) and no real input";
    } else {
        n += &format!("the bridge's own events in those minutes: {}", own.join(" "));
    }
    if !before.is_empty() {
        n += &format!("; its minutes before this dictation: {}", join(before));
        if own.is_empty() && before.iter().max().is_some_and(|m| *m >= 6) {
            n += " (already above its floor of 4: the Mac around it was busy, look at what else ran)";
        }
    }
    if let Some(l) = load {
        n += &format!("; load average {l}");
    }
    ("fail", ws, Some(n))
}

fn groups(pattern: &str, text: &str) -> Option<Vec<String>> {
    let c = Regex::new(pattern).ok()?.captures(text)?;
    Some((0..c.len()).map(|i| c.get(i).map(|m| m.as_str().to_string()).unwrap_or_default()).collect())
}

fn all(pattern: &str, text: &str) -> Vec<Vec<String>> {
    let Ok(re) = Regex::new(pattern) else { return Vec::new() };
    re.captures_iter(text).map(|c| (0..c.len()).map(|i| c.get(i).map(|m| m.as_str().to_string()).unwrap_or_default()).collect()).collect()
}

fn wait_log(off: u64, pattern: &str, seconds: f64) -> Option<Vec<String>> {
    let until = Instant::now() + Duration::from_secs_f64(seconds);
    while Instant::now() < until {
        if let Some(g) = groups(pattern, &log_since(off)) {
            return Some(g);
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    None
}

/// The bridge's log shows no recording starting or running: its last `recording id=` line, if
/// any, is followed by a stop.
fn bridge_idle() -> bool {
    let size = log_size();
    let text = log_since(size.saturating_sub(2_000_000));
    let Some(start) = text.rfind("[gpt-dictate] recording id=gpt-") else { return true };
    [" stopped after ", "recorder stop timed out"].iter().filter_map(|s| text.rfind(s)).any(|p| p > start)
}

fn restore_input() {
    let uid = RESTORE_UID.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(uid) = uid {
        if recorder::set_default_input(&uid) {
            let _ = std::fs::remove_file(input_state());
        }
    }
}

fn restore_clipboard() {
    if let Some(c) = CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner()).take() {
        c.0.restore(&pasteboard::open(None));
    }
}

fn clip_hash() -> String {
    crate::polish::sha256_hex(pasteboard::hashes(&pasteboard::open(None)).as_bytes())
}

// ── pick: a keyterm and up to three spellings a voice can say ───────────────

/// The `[[header]]` tables of a TOML file as key -> its quoted strings (a reader for two flat files).
fn tables(path: &Path, header: &str) -> Vec<std::collections::HashMap<String, Vec<String>>> {
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    let mut out = Vec::new();
    let mut cur: Option<std::collections::HashMap<String, Vec<String>>> = None;
    for raw in text.split('\n') {
        let line = raw.trim_matches([' ', '\t']);
        if line.starts_with('[') {
            if let Some(c) = cur.take() {
                out.push(c);
            }
            cur = (line == format!("[[{header}]]")).then(Default::default);
            continue;
        }
        let (Some(c), false, Some(eq)) = (cur.as_mut(), line.starts_with('#'), line.find('=')) else { continue };
        let (mut strings, mut in_q, mut s, mut esc) = (Vec::new(), false, String::new(), false);
        for ch in line[eq + 1..].chars() {
            if in_q {
                if esc {
                    s.push(ch);
                    esc = false;
                } else if ch == '\\' {
                    esc = true;
                } else if ch == '"' {
                    strings.push(std::mem::take(&mut s));
                    in_q = false;
                } else {
                    s.push(ch);
                }
            } else if ch == '"' {
                in_q = true;
            } else if ch == '#' {
                break;
            }
        }
        c.insert(line[..eq].trim_matches([' ', '\t']).to_string(), strings);
    }
    if let Some(c) = cur {
        out.push(c);
    }
    out
}

fn sayable(s: &str, max: usize) -> bool {
    let n = crate::snippet_source::grapheme_count(s);
    n >= 3 && n <= max && s.chars().any(char::is_alphabetic) && s.chars().all(|c| c.is_ascii_alphanumeric() || c == ' ' || c == '-')
}

// ── the verb ────────────────────────────────────────────────────────────────

pub fn run(args: &[String]) -> i32 {
    let opt = |f: &str| args.iter().position(|x| x == f).and_then(|i| args.get(i + 1)).cloned();
    let version = super::daemon::version().unwrap_or("unknown");
    if args.iter().any(|x| x == "--supported") {
        println!("{{\"supported\":true,\"version\":\"{version}\",\"empty_clipboard\":true}}");
        return 0;
    }
    let (live, force, wait_heartbeats) = (args.iter().any(|x| x == "--live"), args.iter().any(|x| x == "--force"), !args.iter().any(|x| x == "--no-heartbeat-wait"));
    // --empty-clipboard (2026-12-01): the dictation starts from an emptied clipboard, the person's saved
    // byte for byte first and put back after the checks (and on SIGTERM), so clipboard_restored covers the empty case.
    let empty_clip = args.iter().any(|x| x == "--empty-clipboard");
    let trigger = opt("--trigger").unwrap_or_else(|| "option".into());
    let idle_min: f64 = opt("--idle-min").and_then(|v| v.parse().ok()).unwrap_or(600.0);
    let result_path = opt("--result");
    let device = opt("--device").unwrap_or_else(sys::host_name);
    if trigger != "option" && trigger != "f13" {
        eprintln!("--trigger takes option or f13");
        return 64;
    }
    if let Some(r) = &result_path {
        let _ = std::fs::write(format!("{r}.started"), crate::spelling_tools::stamp_now());
    }
    let base = json!({"device": device, "version": version, "harness": "validate-live", "runner": "dictation --self-test-dictation",
        "trigger": format!("{}{}", if trigger == "option" { "left-option-double-tap" } else { "f13-mic-button" }, if empty_clip { "+empty-clipboard" } else { "" }), "run": 1, "forced": force});
    // Every line carries screen_saver (2026-12-01): this verb only refuses a running screen saver, so its own
    // record is not-checked with what it read; remote-self-test.sh's preflight replaces it with its own state.
    let saver_seen = json!({"reason": "the bridge's self-test does not neutralise the screen saver (remote-self-test.sh's preflight does, and records it over this)",
        "before": {"locked": screen_locked(), "running": !super::proc::processes("ScreenSaverEngine").is_empty()}});
    let emit = |obj: Value, code: i32| -> i32 {
        let mut o: Map<String, Value> = base.as_object().cloned().unwrap_or_default();
        let dry = obj["result"] == "dry-run";
        if let Value::Object(m) = obj {
            o.extend(m);
        }
        o.entry("screen_saver").or_insert_with(|| json!("not-checked"));
        o.entry("screen_saver_detail").or_insert_with(|| saver_seen.clone());
        o.insert("time".into(), Value::String(crate::spelling_tools::stamp_now()));
        let line = serde_json::to_string(&Value::Object(o)).unwrap_or_else(|_| "{}".into());
        println!("{line}");
        if let Some(r) = &result_path {
            let _ = std::fs::write(r, format!("{line}\n"));
        }
        if !dry {
            // Dry runs stay out of the results log.
            let results = state_dir().join("validate-live.jsonl");
            let _ = std::fs::create_dir_all(state_dir());
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(results) {
                let _ = std::io::Write::write_all(&mut f, format!("{line}\n").as_bytes());
            }
        }
        code
    };
    let skip = |why: String| emit(json!({"result": format!("skipped: {why}")}), 10);
    // SIGTERM (launchctl bootout, a killed run): the input and the clipboard back first.
    // SAFETY: SIGTERM blocked for every thread (set before any is started here), taken by sigwait.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        let set2 = set;
        std::thread::spawn(move || {
            let mut sig = 0;
            libc::sigwait(&set2, &mut sig);
            if bridge_idle() {
                restore_input(); // else the state file keeps it for the next run
            }
            restore_clipboard();
            std::process::exit(143);
        });
    }
    // 1. preconditions, cheapest first; every one a skip, never a failure.
    let mut skips: Vec<String> = Vec::new();
    if screen_locked() {
        skips.push("screen locked".into());
    }
    // SAFETY: plain reads of the main display's state.
    if unsafe { CGDisplayIsAsleep(CGMainDisplayID()) } != 0 {
        skips.push("the display is asleep (a posted key would wake it)".into());
    }
    if !super::proc::processes("ScreenSaverEngine").is_empty() {
        skips.push("the screen saver is on".into());
    }
    if !sys::ax_trusted() || !sys::preflight().1 {
        skips.push(format!("{} has no Accessibility on this Mac (its person grants it; never from here)", dictation_core::brand::identity::NAME));
    }
    if super::gpt::proxy().ready() != Ok(true) && !super::gpt::summary().present {
        skips.push(format!("{} is not signed in to ChatGPT on this Mac", dictation_core::brand::identity::NAME));
    }
    if crate::modes::GPT_DICTATE.read().0 != crate::modes::Mode::Live {
        skips.push("gpt-dictate is not live".into());
    }
    let resident = |name: &str| super::proc::processes(name).iter().any(|p| p.pid != sys::getpid());
    // The installed bridge is `inkwire` until rename PR 6; a scratch copy is the Cargo build,
    // `dictation-mac` since PR 5 (`inkwire-mac` before).
    if !resident("inkwire") && !(scratch_hook() && (resident("dictation-mac") || resident("inkwire-mac"))) {
        skips.push("the resident bridge is not running".into());
    }
    // The input-override form: the resident records from the loopback by itself.
    let input_override = recorder::override_name();
    if let Some(name) = input_override.as_deref().filter(|n| *n != LOOPBACK) {
        skips.push(format!("the input override names {name:?}, not the {LOOPBACK} loopback"));
    }
    if crate::pointer::is_remote(&crate::pointer::log_path()) {
        skips.push("the Synergy pointer is on sway: the bridge would type there".into());
    }
    if let Some(left) = std::fs::read_to_string(input_state()).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
        if !bridge_idle() {
            skips.push("the bridge is recording; the input a past run left on the loopback is put back once it is idle".into());
        } else if live {
            *RESTORE_UID.lock().unwrap_or_else(|e| e.into_inner()) = Some(left);
            restore_input();
        }
    }
    let idle = hid_idle();
    if !force && idle < idle_min {
        skips.push(format!("user active (idle {}s < {}s)", idle as i64, idle_min as i64));
    }
    let loopback = recorder::inputs().iter().any(|(n, _)| n.as_deref() == Some(LOOPBACK));
    let overridden = loopback && input_override.is_some();
    let audio_path = if overridden { format!("override:{LOOPBACK}") } else if loopback { format!("loopback:{LOOPBACK}") } else { "none".into() };
    if !live {
        let plan = if trigger == "option" { "flagsChanged 58 x4 (0x80120 down, 0x100 up), hold 70 ms, gap 140 ms, cghidEventTap" } else { "keyDown/keyUp 105 (fn), cghidEventTap" };
        return emit(json!({"result": "dry-run", "would_skip": skips, "audio_path": audio_path, "idle_s": idle as i64, "plan": plan}), 0);
    }
    if let Some(first) = skips.first() {
        return skip(first.clone());
    }
    live_run(&trigger, loopback, overridden, &audio_path, wait_heartbeats, empty_clip, &emit, &skip)
}

/// The clipboard's state for the line: format names only, never content (pasteboard::state).
fn clip_state() -> Value {
    let (state, formats, items) = pasteboard::state(&pasteboard::open(None));
    json!({"state": state, "formats": formats, "items": items})
}

#[allow(clippy::too_many_arguments)]
fn live_run(trigger: &str, loopback: bool, overridden: bool, audio_path: &str, wait_heartbeats: bool, empty_clip: bool, emit: &dyn Fn(Value, i32) -> i32, skip: &dyn Fn(String) -> i32) -> i32 {
    let pause = |s: f64| std::thread::sleep(Duration::from_secs_f64(s));
    // 2. the sentence: marker words, one keyterm, up to three heard phrases (0600, never printed).
    let log_text = log_since(0);
    let data_dir = all(r"\[snippet\] loader started \((.*)/snippets\.toml\)", &log_text).last().map(|g| PathBuf::from(&g[1])).unwrap_or_else(|| crate::config::get().snippets_file().parent().map(Path::to_path_buf).unwrap_or_default());
    let keyterms: Vec<String> = tables(&data_dir.join("keyterms-common.toml"), "keyterm").into_iter().filter(|t| t.get("kind").and_then(|k| k.first()).map(String::as_str).unwrap_or("term") == "term").filter_map(|t| t.get("term").and_then(|v| v.first()).cloned()).filter(|t| sayable(t, 24)).collect();
    let mut seen = std::collections::HashSet::new();
    let spellings: Vec<(String, String)> = tables(&data_dir.join("custom-spelling.toml"), "term")
        .into_iter()
        .flat_map(|t| {
            let Some(r) = t.get("replace").and_then(|v| v.first()).cloned().filter(|r| sayable(r, 30)) else { return Vec::new() };
            t.get("heard").cloned().unwrap_or_default().into_iter().filter(|h| sayable(h, 30) && h.contains(' ') && *h == h.to_lowercase() && !r.to_lowercase().contains(&h.to_lowercase())).map(|h| (h, r.clone())).collect()
        })
        .filter(|(_, r)| seen.insert(r.to_lowercase()))
        .collect();
    let chosen: Vec<(String, String)> = if spellings.len() <= 3 { spellings.clone() } else { vec![spellings[0].clone(), spellings[spellings.len() / 3].clone(), spellings[2 * spellings.len() / 3].clone()] };
    let (Some(keyterm), false) = (keyterms.first().cloned(), chosen.is_empty()) else {
        return skip(format!("no sayable keyterm or custom spelling in {}/{}", keyterms.len(), spellings.len()));
    };
    let work = std::env::temp_dir().join(format!("inkwire-self-test-{}", &crate::polish::sha256_hex(&sys::random_bytes(8))[..8]));
    {
        use std::os::unix::fs::DirBuilderExt;
        let _ = std::fs::DirBuilder::new().mode(0o700).create(&work);
    }
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(work.clone());
    let phrases: Vec<&str> = chosen.iter().map(|c| c.0.as_str()).collect();
    let tail = if phrases.len() == 1 { format!("{} is a phrase", phrases[0]) } else { format!("{} and {} are phrases", phrases[..phrases.len() - 1].join(", "), phrases[phrases.len() - 1]) };
    let sentence = format!("This is the Inkwire live validation check. Today I am working with {keyterm}. Next, {tail} I say often. The validation check ends here.\n");
    let sentence_path = work.join("sentence.txt");
    {
        use std::os::unix::fs::OpenOptionsExt;
        if let Ok(mut f) = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&sentence_path) {
            let _ = std::io::Write::write_all(&mut f, sentence.as_bytes());
        }
    }
    // 3. the throwaway document, focused.
    let running = || objc2_app_kit::NSRunningApplication::runningApplicationsWithBundleIdentifier(&objc2_foundation::NSString::from_str(TEXTEDIT));
    let was_running = running().count() > 0;
    let title = format!("inkwire-validate-live-{}.txt", super::tap::unix_now() as i64);
    let doc = work.join(&title);
    let _ = std::fs::write(&doc, b"");
    let _ = run_process("/usr/bin/open", &["-a", "TextEdit", &doc.display().to_string()], None, Duration::from_secs(15), None);
    let mut pid = 0;
    for _ in 0..60 {
        if let Some(app) = running().firstObject() {
            if window(app.processIdentifier(), &title).is_some() {
                pid = app.processIdentifier();
                break;
            }
        }
        pause(0.25);
    }
    let Some(win) = (pid != 0).then(|| window(pid, &title)).flatten() else {
        return emit(json!({"result": "fail", "notes": ["the throwaway TextEdit window did not open"]}), 1);
    };
    // SAFETY: AX writes on that app's own element and window.
    unsafe {
        let _ = ax_app(pid).set_attribute_value(&CFString::from_static_str("AXFrontmost"), CFBoolean::new(true));
        let _ = win.perform_action(&CFString::from_static_str("AXRaise"));
    }
    for _ in 0..20 {
        if refusal(pid, &title).is_none() {
            break;
        }
        pause(0.1);
    }
    pause(1.0); // let the new window settle before its first key
    let mut notes: Vec<String> = Vec::new();
    let mut checks: std::collections::BTreeMap<&str, &str> = [("started", "fail"), ("delivered", "fail"), ("text_in_window", "fail"), ("keyterm", "fail"), ("custom_spelling", "fail"), ("snippet", "n/a"), ("clipboard_restored", "fail"), ("opus_upload", "fail"), ("gfx", "fail"), ("wakeups", "fail"), ("audio", "fail")].into_iter().collect();
    let mut h0 = clip_hash();
    let hp = h0.clone();
    let person = clip_state();
    let mut run_start = person.clone();
    let saved = if let Capture::Saved(s) = Saved::capture(&pasteboard::open(None), usize::MAX) {
        *CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner()) = Some(SendSaved(s));
        true
    } else {
        false
    };
    let mut emptied = false;
    if empty_clip {
        checks.insert("clipboard_original_back", "fail");
        if !saved {
            notes.push("the person's clipboard could not be saved, so it was never emptied".into());
        } else {
            pasteboard::open(None).clearContents();
            run_start = clip_state();
            if run_start["state"] == "empty" {
                emptied = true;
                h0 = clip_hash();
            } else {
                notes.push("the clipboard did not read empty after clearing it; the person's copy was put back first".into());
                if let Some(c) = CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                    c.0.restore(&pasteboard::open(None));
                }
                run_start = person.clone();
            }
        }
    }
    let mut last_input = Instant::now();
    let mut aborted = false;
    let check_real_input = |when: &str, last: Instant, aborted: &mut bool, notes: &mut Vec<String>| {
        if !*aborted && hid_idle() < last.elapsed().as_secs_f64() - 2.0 {
            *aborted = true;
            notes.push(format!("real key or mouse input {when}"));
        }
    };
    let close_window = || {
        if let Some(w) = window(pid, &title) {
            if let Some(ta) = find_role(&w, "AXTextArea", 0) {
                // SAFETY: an AX value write on that document's own text area.
                let _ = unsafe { ta.set_attribute_value(&CFString::from_static_str("AXValue"), &CFString::from_str("")) };
            }
            if let Some(c) = ax_el(&w, "AXCloseButton") {
                // SAFETY: AXPress on that window's close button.
                let _ = unsafe { c.perform_action(&CFString::from_static_str("AXPress")) };
            }
            for _ in 0..20 {
                if window(pid, &title).is_none() {
                    break;
                }
                pause(0.1);
            }
        }
        if !was_running {
            if let Some(a) = objc2_app_kit::NSRunningApplication::runningApplicationWithProcessIdentifier(pid) {
                a.terminate();
            }
        }
    };
    // 4. the loopback becomes the default input for this one recording: only while the bridge is
    // idle, and 1.5 s before the tap. Not in the input-override form: the resident already records
    // from the loopback, and the default input is never touched.
    if loopback && !overridden {
        if let Some(cur) = recorder::default_input_uid() {
            if !bridge_idle() {
                close_window();
                restore_clipboard();
                return skip("the bridge is recording or starting a recording; the input is not switched under it".into());
            }
            *RESTORE_UID.lock().unwrap_or_else(|e| e.into_inner()) = Some(cur.clone());
            let _ = std::fs::create_dir_all(state_dir());
            let _ = std::fs::write(input_state(), format!("{cur}\n"));
            if recorder::set_default_input(LOOPBACK) {
                pause(1.5);
            } else {
                notes.push("could not select the loopback input".into());
                restore_input();
            }
        }
    }
    let off = log_size();
    let mut id = String::new();
    let mut start_posted = false;
    if let Some(why) = post(trigger, pid, &title) {
        notes.push(format!("start not posted: {why}"));
    } else if let Some(g) = wait_log(off, r"\[gpt-dictate\] recording id=(gpt-[0-9a-f]+)", 5.0) {
        start_posted = true;
        checks.insert("started", "pass");
        id = g[1].clone();
    } else {
        start_posted = true;
        notes.push("the bridge logged no recording within 5 s of the start".into());
    }
    last_input = Instant::now().max(last_input);
    if checks["started"] == "pass" {
        pause(0.6);
        if loopback {
            let _ = run_process("/usr/bin/say", &["-a", LOOPBACK, "-f", &sentence_path.display().to_string()], None, Duration::from_secs(90), None);
        } else {
            pause(3.0);
        }
        pause(1.0);
        check_real_input("during the recording", last_input, &mut aborted, &mut notes);
        if let Some(why) = post(trigger, pid, &title) {
            notes.push(format!("end not posted ({why}): the recording is still running; stop it with Left ⌥⌥"));
        } else if let Some(g) = wait_log(off, &format!(r"id={id} (delivered via (\w+)|: .*nothing delivered)|{id}\.wav is silent"), 90.0) {
            if g[0].contains("delivered via pasteboard") {
                checks.insert("delivered", "pass");
                // The bridge pastes once the clipboard is quiet: its Cmd+V is HID input too.
                if wait_log(off, &format!("takeover id={id}: pasted"), 5.0).is_none() {
                    notes.push("no paste line from the bridge within 5 s of the delivery".into());
                }
                // Since item 525 the bridge puts the person's clipboard back about 0.4 s after its paste;
                // the check below waits for that line (a bridge before it logs no "clipboard saved").
                if log_since(off).contains(&format!("takeover id={id}: clipboard saved"))
                    && wait_log(off, &format!("takeover id={id}: (clipboard (restored|not restored|left)|text left)"), 6.0).is_none()
                {
                    notes.push("no clipboard put-back line from the bridge within 6 s of the paste".into());
                }
                pause(0.3);
            } else if g[0].contains("delivered via") {
                notes.push("delivered via another route, not the Mac".into());
            } else {
                notes.push("the bridge delivered nothing".into());
            }
        } else {
            notes.push("no delivery within 90 s of the end".into());
        }
        last_input = Instant::now();
    }
    // The person's input back, once no recording of this run can be starting or running.
    if RESTORE_UID.lock().map(|g| g.is_some()).unwrap_or(false) {
        let mut hung = false;
        if start_posted && checks["started"] != "pass" {
            match wait_log(off, r"\[gpt-dictate\] recording id=(gpt-[0-9a-f]+)|recorder start timed out|\[gpt-dictate\] (AVAudioRecorder|id=gpt-[0-9a-f]+: the default input changed|microphone|no sign-in)|heartbeat footprint=", 150.0) {
                None => {
                    notes.push("the bridge stopped responding: no answer to the start tap and no heartbeat within 150 s".into());
                    hung = true;
                }
                Some(a) if a[0].contains("recording id=") && a.len() > 1 && !a[1].is_empty() => {
                    id = a[1].clone();
                    notes.push("the recording started late; stopped with the end tap, nothing checked".into());
                    if let Some(why) = post(trigger, pid, &title) {
                        notes.push(format!("late end not posted: {why}"));
                    }
                    last_input = Instant::now();
                }
                Some(_) => {}
            }
        }
        if hung {
            restore_input(); // nothing can start on a hung bridge; the person needs the input
        } else if !id.is_empty() && wait_log(off, &format!("id={id} stopped after|recorder stop timed out after .*id={id}"), 150.0).is_none() {
            notes.push(format!("id={id} has not stopped: the input stays on the loopback until the next run finds the bridge idle"));
            *RESTORE_UID.lock().unwrap_or_else(|e| e.into_inner()) = None;
        } else if !bridge_idle() {
            notes.push("another recording is running: the input stays on the loopback until the next run finds the bridge idle".into());
            *RESTORE_UID.lock().unwrap_or_else(|e| e.into_inner()) = None;
        } else {
            restore_input();
        }
    }
    // 5. the checks.
    pause(1.5);
    let text = window(pid, &title).and_then(|w| find_role(&w, "AXTextArea", 0)).and_then(|t| ax_str(&t, "AXValue")).unwrap_or_default();
    if text.to_lowercase().contains("validation") {
        checks.insert("text_in_window", "pass");
    }
    if text.contains(&keyterm) {
        checks.insert("keyterm", "pass");
    }
    let hits = chosen.iter().filter(|c| text.contains(&c.1)).count();
    let mine: String = if id.is_empty() { String::new() } else { log_since(off).split('\n').filter(|l| l.contains(&id)).collect::<Vec<_>>().join("\n") };
    if hits >= 1 && mine.contains("[custom-spelling]") {
        checks.insert("custom_spelling", "pass");
    }
    let h1 = clip_hash();
    let after = clip_state();
    if h1 == h0 {
        checks.insert("clipboard_restored", "pass");
    } else {
        notes.push(format!("the clipboard differs from the one the dictation started from ({} before, {} after)", run_start["state"], after["state"]));
    }
    if h1 == hp {
        *CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if emptied {
            checks.insert("clipboard_original_back", "pass"); // the person's clipboard was empty already
        }
    } else {
        restore_clipboard();
        if clip_hash() == hp {
            if emptied {
                checks.insert("clipboard_original_back", "pass");
            } else {
                notes.push("the self-test put the person's clipboard back".into());
            }
        } else {
            notes.push("the person's clipboard could not be put back exactly".into());
        }
    }
    let opus_bytes: i64 = groups(r"Ogg Opus ([0-9]+) bytes to upload", &mine).and_then(|g| g[1].parse().ok()).unwrap_or(0);
    if opus_bytes > 0 {
        checks.insert("opus_upload", "pass");
    }
    let meter = groups(r"speech ([0-9]+)% of [0-9]+ ticks, loudest (-?[0-9.]+) dB", &mine);
    let speech: i64 = meter.as_ref().and_then(|g| g[1].parse().ok()).unwrap_or(0);
    if speech > 0 && checks["delivered"] == "pass" {
        checks.insert("audio", "pass");
    } else if speech == 0 {
        checks.insert("audio", "unverified");
        notes.push(if loopback { "audio path unverified: the loopback carried no speech" } else { "audio path unverified: nothing was played (no loopback input here; speakers are never used)" }.into());
    }
    check_real_input("after the delivery", last_input, &mut aborted, &mut notes);
    close_window();
    // gfx and peak over this dictation; wakeups on the 2nd and 3rd heartbeats after the close.
    let since = log_since(off);
    let num = |v: &[String]| v.get(1).and_then(|x| x.parse::<f64>().ok());
    let fps: Vec<f64> = all(r"fp=([0-9.]+)MB", &mine).iter().filter_map(|g| num(g)).chain(all(r"heartbeat footprint=([0-9]+)KiB", &since).iter().filter_map(|g| num(g)).map(|k| k / 1024.0)).collect();
    let gfxs: Vec<f64> = all(r"gfx=([0-9.]+)MB", &mine).iter().filter_map(|g| num(g)).chain(all(r"heartbeat .*gfx=([0-9]+)KiB", &since).iter().filter_map(|g| num(g)).map(|k| k / 1024.0)).collect();
    let max = |v: &[f64]| v.iter().cloned().fold(None, |m: Option<f64>, x| Some(m.map_or(x, |m| m.max(x))));
    if max(&gfxs).is_some_and(|g| g <= 8.0) {
        checks.insert("gfx", "pass");
    }
    let mut wakes: Vec<i64> = Vec::new();
    // The bridge's own minutes before this dictation (the person idle): the fail note's comparison.
    let before: Vec<i64> = { let w = heartbeat_minutes(&log_between(off.saturating_sub(65_536), off)).into_iter().map(|m| m.0).collect::<Vec<_>>(); w[w.len().saturating_sub(5)..].to_vec() };
    if checks["delivered"] == "pass" && wait_heartbeats {
        // The 1st heartbeat still counts the dictation (skipped); its arrival opens the minutes read, and real input
        // after it lands inside them (wakeups_verdict). One minute single-digit, one not: one more is read.
        let hb_off = log_size();
        let mut hb1: Option<Instant> = None;
        let mut want = 3;
        let verdict = loop {
            let until = Instant::now() + Duration::from_secs(if want == 3 { 260 } else { 80 });
            loop {
                let n = all("heartbeat footprint=", &log_since(hb_off)).len();
                if n >= 1 && hb1.is_none() {
                    hb1 = Some(Instant::now());
                }
                if n >= want || Instant::now() >= until {
                    break;
                }
                pause(1.0);
            }
            let inside = hb1.is_some_and(|t| hid_idle() >= 0.0 && hid_idle() < t.elapsed().as_secs_f64());
            let v = wakeups_verdict(&log_since(hb_off), inside, &before, load1());
            if v.0 == "more" && want == 3 {
                want = 4;
                continue;
            }
            break v;
        };
        let after = log_since(hb_off);
        wakes = verdict.1;
        if after.contains("=== inkwire starting ===") {
            checks.insert("wakeups", "n/a");
            notes.push("the bridge restarted during the run: no wakeups reading".into());
        } else {
            checks.insert("wakeups", if verdict.0 == "more" { "fail" } else { verdict.0 });
            if let Some(n) = verdict.2 {
                notes.push(n);
            } else if verdict.0 == "more" {
                notes.push(format!("wakeups {}: the 4th heartbeat did not come", join(&wakes)));
            }
        }
    } else if !wait_heartbeats {
        checks.insert("wakeups", "n/a");
    }
    let failed: Vec<&str> = checks.iter().filter(|(_, v)| **v == "fail").map(|(k, _)| *k).collect();
    let depends_on_audio = ["delivered", "text_in_window", "keyterm", "custom_spelling", "wakeups"];
    let mut result = if failed.is_empty() {
        "pass".to_string()
    } else if checks["audio"] == "unverified" && failed.iter().all(|f| depends_on_audio.contains(f)) {
        "audio-unverified".into()
    } else {
        "fail".into()
    };
    let mut code = if result == "fail" { 1 } else { 0 };
    if aborted {
        result = format!("aborted: real key or mouse input during the run ({result} so far)");
        code = 10;
    }
    let ms = meter.as_ref();
    emit(
        json!({"result": result, "id": id, "audio_path": audio_path, "checks": checks, "custom_spelling_hits": format!("{hits} of {}", chosen.len()),
            "opus_bytes": opus_bytes, "peak_mb": max(&fps), "max_gfx_mb": max(&gfxs), "wakeups_after": wakes, "wakeups_before": before,
            "meter": {"speech_pct": ms.and_then(|g| g[1].parse::<i64>().ok()), "loudest_db": ms.and_then(|g| g[2].parse::<f64>().ok())},
            "clipboard": {"person": person, "run_start": run_start, "after": after, "emptied_for_run": emptied},
            "notes": notes}),
        code,
    )
}

#[cfg(test)]
mod tests {

    #[test]
    fn wakeups_verdict_reads_persistence_input_and_names_the_source() {
        let hb = |ws: &[&str]| ws.iter().enumerate().map(|(i, w)| format!("2026-12-12 18:{:02}:27  heartbeat footprint=13248KiB peak=14288KiB gfx=0KiB media=0KiB cpu=0.0{:02}s wakeups={w} taporder=1\n", i + 1, i + 1)).collect::<String>();
        let v = |ws: &[&str], inside: bool, before: &[i64]| super::wakeups_verdict(&hb(ws), inside, before, Some(2.5));
        assert_eq!(v(&["91", "5", "8"], false, &[4, 4]), ("pass", vec![5, 8], None));
        assert_eq!(v(&["92", "8", "10"], false, &[7, 6, 7]).0, "more");
        let (r, w, n) = v(&["92", "8", "10", "7"], false, &[7, 6, 7]);
        assert_eq!((r, w), ("pass", vec![8, 10, 7]));
        assert!(n.unwrap().contains("passing disturbance"));
        let (r, _, n) = v(&["92", "8", "10", "11"], false, &[7, 6, 7]);
        let n = n.unwrap();
        assert_eq!(r, "fail");
        assert!(n.contains("no event counted") && n.contains("before this dictation: 7,6,7") && n.contains("the Mac around it was busy") && n.contains("load average 2.5"), "{n}");
        let (r, _, n) = v(&["91", "22", "7"], true, &[4]);
        assert_eq!(r, "n/a");
        assert!(n.unwrap().contains("real key or mouse input inside the minutes read"));
        let (r, w, n) = v(&["300", "34", "34"], false, &[4, 4]);
        assert_eq!((r, w.clone()), ("fail", vec![34, 34]));
        assert!(!n.unwrap().contains("was busy"));
        assert_eq!(v(&["92", "13", "10"], false, &[]).0, "fail");
        let (r, _, n) = v(&["92", "12 switch=3", "11 switch=2 settings=1"], false, &[4]);
        assert_eq!(r, "fail");
        assert!(n.unwrap().contains("own events in those minutes: settings=1 switch=2 switch=3"));
        assert_eq!(v(&["92", "4"], false, &[]).0, "fail");
        // The first heartbeat after a start has no wakeups: never counted as a minute.
        let fresh = "2026-12-12 18:00:27  heartbeat footprint=1KiB peak=1KiB taporder=1\n";
        assert_eq!(super::heartbeat_minutes(fresh).len(), 0);
    }
    /// Every log pattern in this file (each raw-string or plain literal given to `groups`, `all`
    /// or `wait_log`, `{id}` filled in) compiles under regex-lite and finds exactly what the full
    /// regex crate finds (the engine until 2026-11-30) in a log holding every line they look for.
    /// A pattern regex-lite refused would make `groups` and `all` answer nothing, silently.
    #[test]
    fn log_patterns_match_as_under_the_regex_crate() {
        let src = include_str!("self_test.rs");
        let src = &src[..src.find("#[cfg(test)]\nmod tests").unwrap()];
        let mut pats = Vec::new();
        for call in ["groups(", "all(", "wait_log(off, "] {
            for (i, _) in src.match_indices(call) {
                let rest = src[i + call.len()..].trim_start_matches("&format!(");
                let (raw, rest) = match rest.strip_prefix("r\"") {
                    Some(r) => (true, r),
                    None => match rest.strip_prefix('"') {
                        Some(r) => (false, r),
                        None => continue, // `fn groups(pattern: …)` itself
                    },
                };
                let body = &rest[..rest.find('"').unwrap()];
                assert!(raw || !body.contains('\\'), "plain literal with escapes: {body}");
                pats.push(body.replace("{id}", "gpt-1a2b"));
            }
        }
        assert!(pats.len() >= 14, "found the patterns ({})", pats.len());
        let log = "\
[snippet] loader started (/tmp/scratch/config/snippets.toml)
[gpt-dictate] recording id=gpt-1a2b via Left ⌥⌥ fp=12.3MB gfx=0.0MB
[gpt-dictate] id=gpt-1a2b delivered via pasteboard fp=15.1MB gfx=0.2MB
[gpt-dictate] id=gpt-1a2b: 识别完成, nothing delivered
gpt-1a2b.wav is silent
[voice-send] takeover id=gpt-1a2b: pasted
[voice-send] takeover id=gpt-1a2b: clipboard restored by the keeper
[gpt-dictate] id=gpt-1a2b stopped after 3.2 s
[gpt] recorder stop timed out after 5 s, id=gpt-1a2b
[gpt] recorder start timed out
[gpt-dictate] AVAudioRecorder could not start
[gpt-dictate] id=gpt-9f: the default input changed
[upload] Ogg Opus 159331 bytes to upload
[gpt-dictate] speech 93% of 200 ticks, loudest -12.5 dB
[run] heartbeat footprint=12345KiB cpu=0.010s wakeups=5 gfx=16KiB
[run] heartbeat footprint=12400KiB cpu=0.020s wakeups=12 gfx=0KiB
";
        for p in &pats {
            let lite = regex_lite::Regex::new(p).unwrap_or_else(|e| panic!("regex-lite refuses {p}: {e}"));
            let full = regex::Regex::new(p).unwrap();
            let a: Vec<Vec<_>> = lite.captures_iter(log).map(|c| (0..c.len()).map(|i| c.get(i).map(|m| (m.start(), m.end()))).collect()).collect();
            let b: Vec<Vec<_>> = full.captures_iter(log).map(|c| (0..c.len()).map(|i| c.get(i).map(|m| (m.start(), m.end()))).collect()).collect();
            assert!(!b.is_empty(), "the test log holds a line for {p}");
            assert_eq!(a, b, "{p}");
        }
    }
}
