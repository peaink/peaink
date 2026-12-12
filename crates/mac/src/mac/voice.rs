//! Voice-send on the Mac (VoiceSend.swift's plan and takeover, OrcaLanding.swift): the plan for one
//! dictation (log, cue, the scrubbed text and Return in live mode, never twice for one row), and
//! the Mac takeover delivery: wait for a quiet clipboard (a main-run-loop timer, 50 ms), paste with
//! a tagged Cmd+V, then Return only if the same app and window are still in front, in Orca only
//! once the text shows on a terminal. A missed send beats a duplicate: nothing is ever retried.
//!
//! Threads: the plan, the timer and the paste run on the main thread (fast: the pasteboard and
//! NSWorkspace); the Accessibility focus reads, Orca's CLI and the wait before Return run on a
//! worker, so a hung app or CLI never holds the main thread.

use crate::modes::Here as _;
use super::counters::log;
use super::deliver::{self, Focus, HidPoster, Poster, SystemFocus, KC_RETURN};
use super::{cues, pasteboard, run, sys};
use crate::voice_send::{self as vs, Mode, Verdict};
use objc2_application_services::AXUIElement;
use objc2_core_foundation::{CFRetained, CFRunLoopTimer};
use objc2_core_graphics::CGEventFlags;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

static MODE: AtomicU8 = AtomicU8::new(1);

pub fn mode() -> Mode {
    match MODE.load(Ordering::Relaxed) {
        0 => Mode::Off,
        2 => Mode::Live,
        _ => Mode::Shadow,
    }
}

/// Re-reads the voice-send switch (env DICTATION_VOICE_SEND, then the file; absent: shadow).
pub fn refresh_mode() {
    let (m, src) = crate::modes::VOICE_SEND.read();
    let new = match m {
        crate::modes::Mode::Off => Mode::Off,
        crate::modes::Mode::Shadow => Mode::Shadow,
        crate::modes::Mode::Live => Mode::Live,
    };
    let old = mode();
    if new != old {
        let w = |m: Mode| match m {
            Mode::Off => "off",
            Mode::Shadow => "shadow",
            Mode::Live => "live",
        };
        log(&format!("[voice-send] mode {} -> {} ({src})", w(old), w(new)));
    }
    MODE.store(new as u8, Ordering::Relaxed);
}

pub struct Plan {
    /// The transcript, or (live, matched, pure courtesy) the scrubbed text, possibly empty.
    pub text: String,
    pub send_return: bool,
}

thread_local! {
    /// Rows that already got a live send (newest 64): a row is never sent twice.
    static SENT: RefCell<VecDeque<String>> = const { RefCell::new(VecDeque::new()) };
    static TAKEOVERS: RefCell<HashMap<String, Takeover>> = RefCell::new(HashMap::new());
}

/// Once per dictation about to be delivered, before its route runs (main thread). Logs every
/// mic-started dictation, plays the cue on a match, and in live mode returns the scrubbed text
/// plus Return (none on the VNC route: the typing daemon cannot press Enter).
pub fn plan(row: &str, route: &str, text: &str, mic: bool) -> Plan {
    let keep = Plan { text: text.to_string(), send_return: false };
    let len = text.chars().count();
    match vs::verdict(mode(), mic, text) {
        Verdict::None(reason) => {
            if mic {
                log(&format!("[voice-send] mic dictation id={row} route={route} len={len}: no send ({reason})"));
            }
            keep
        }
        Verdict::WouldSend(m) => {
            if SENT.with(|s| s.borrow().contains(&row.to_string())) {
                log(&format!("[voice-send] id={row} already sent once -- delivering without Return (a send is never repeated)"));
                return keep;
            }
            let scrub = match &m.scrubbed {
                Some(s) => format!("scrub \"{}\" -> {} chars", m.removed, s.chars().count()),
                None => "text kept whole (closing clause carries content)".into(),
            };
            cues::voice_send();
            if mode() != Mode::Live {
                log(&format!("[voice-send] SHADOW would send Return id={row} route={route} len={len} phrase=\"{}\"; would {scrub}", m.phrase));
                return keep;
            }
            let can_return = route != "vnc";
            SENT.with(|s| {
                let mut s = s.borrow_mut();
                s.push_back(row.to_string());
                while s.len() > 64 {
                    s.pop_front();
                }
            });
            log(&format!(
                "[voice-send] LIVE send id={row} route={route} len={len} phrase=\"{}\"; {scrub}; return={}",
                m.phrase,
                if can_return { "yes" } else { "no (the VNC typing daemon cannot press Enter)" }
            ));
            Plan { text: m.scrubbed.unwrap_or_else(|| text.to_string()), send_return: can_return }
        }
    }
}

// ── the Mac takeover ───────────────────────────────────────────────────────

const QUIET_S: f64 = 0.35;
const WAIT_MAX_S: f64 = 2.5;

fn return_delay() -> f64 {
    dictation_core::env::var("DICTATION_TAKEOVER_RETURN_DELAY_S").ok().and_then(|v| v.parse().ok()).unwrap_or(0.4)
}

fn orca_wait_max() -> f64 {
    dictation_core::env::var("DICTATION_ORCA_SEND_WAIT_MAX_S").ok().and_then(|v| v.parse().ok()).unwrap_or(3.0)
}

/// Where the dictation started: the app and (through Accessibility) its focused window.
pub struct At {
    pub pid: Option<i32>,
    pub window: Option<CFRetained<AXUIElement>>,
}
// SAFETY: an AXUIElement is an immutable reference to another app's UI object; the AX API may be
// called on it from any thread.
unsafe impl Send for At {}

impl At {
    pub fn now() -> At {
        let s = deliver::start_of(&SystemFocus);
        At { pid: s.pid, window: s.window }
    }
}

struct Takeover {
    timer: Option<CFRetained<CFRunLoopTimer>>,
    began: Instant,
    last_count: isize,
    quiet_since: Instant,
    text: String,
    send_return: bool,
    at: Option<At>,
}

/// Starts the takeover for `row` (main thread); one in flight per row.
pub fn schedule_takeover(text: &str, row: &str, send_return: bool, at: At) {
    if TAKEOVERS.with(|t| t.borrow().contains_key(row)) {
        log(&format!("[voice-send] takeover id={row}: already in flight -- duplicate ignored"));
        return;
    }
    log(&format!("[voice-send] takeover id={row}: waiting for a quiet clipboard"));
    let pb = pasteboard::open(None);
    let now = Instant::now();
    let id = row.to_string();
    let timer = sys::add_timer_tolerance(0.05, 0.05, 0.01, move || tick(&id));
    let t = Takeover { timer, began: now, last_count: pasteboard::change_count(&pb), quiet_since: now, text: text.to_string(), send_return, at: Some(at) };
    TAKEOVERS.with(|m| m.borrow_mut().insert(row.to_string(), t));
    count();
}

/// Stops a takeover without delivering (sleep, the budget probe). Nothing pasted, no Return.
pub fn cancel(row: &str, reason: &str) {
    let t = TAKEOVERS.with(|m| m.borrow_mut().remove(row));
    count();
    if let Some(t) = t {
        if let Some(timer) = t.timer {
            timer.invalidate();
        }
        log(&format!("[voice-send] takeover id={row}: CANCELLED ({reason}) -- nothing pasted, no Return"));
    }
}

/// Every takeover in flight (the Mac is going to sleep).
pub fn cancel_all(reason: &str) {
    let rows: Vec<String> = TAKEOVERS.with(|m| m.borrow().keys().cloned().collect());
    for r in rows {
        cancel(&r, reason);
    }
}

/// Takeovers in flight (read by the footprint watchdog on the watch thread).
static IN_FLIGHT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub fn in_flight() -> usize {
    IN_FLIGHT.load(Ordering::Relaxed)
}

fn count() {
    IN_FLIGHT.store(TAKEOVERS.with(|m| m.borrow().len()), Ordering::Relaxed);
}

fn tick(row: &str) {
    let pb = pasteboard::open(None);
    let ready = TAKEOVERS.with(|m| {
        let mut m = m.borrow_mut();
        let t = m.get_mut(row)?;
        let now = Instant::now();
        let c = pasteboard::change_count(&pb);
        if c != t.last_count {
            t.last_count = c;
            t.quiet_since = now;
        }
        let waited = now.duration_since(t.began).as_secs_f64();
        if now.duration_since(t.quiet_since).as_secs_f64() < QUIET_S && waited < WAIT_MAX_S {
            return None;
        }
        let t = m.remove(row)?;
        if let Some(timer) = &t.timer {
            timer.invalidate();
        }
        Some(t)
    });
    count();
    if let Some(t) = ready {
        paste(row, t);
    }
}

/// Dictation pastes one at a time: each one's keeper saves the clipboard the one before put back.
static PASTE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The front read on the main thread; the paste, the Return decision and the person's clipboard
/// put back on a worker (the keeper's save is a pipe round trip, up to 5 s for a big image).
fn paste(row: &str, t: Takeover) {
    let ws = objc2_app_kit::NSWorkspace::sharedWorkspace();
    let front = ws.frontmostApplication();
    let front_now = front.as_ref().map(|a| a.processIdentifier());
    let bundle = front.as_ref().and_then(|a| a.bundleIdentifier()).map(|b| b.to_string());
    let at = t.at.unwrap_or(At { pid: None, window: None });
    let same_app = at.pid.is_some() && front_now == at.pid;
    let row = row.to_string();
    let (text, send_return) = (t.text, t.send_return);
    let _ = std::thread::Builder::new().name("inkwire-takeover".into()).spawn(move || {
        // The whole At moves here (its Send), not its fields one by one.
        let at = at;
        let _one = PASTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let len = text.chars().count();
        let mut held = None;
        if !text.is_empty() {
            let pb = pasteboard::open(None);
            let p = deliver::paste_dictation(&text, &pb, super::snippets_live::keeper(), pasteboard::SAVE_CAP_BYTES, &mut HidPoster);
            if !p.posted {
                return log(&format!("[voice-send] takeover id={row}: could not post Cmd+V -- {}, nothing sent", p.keep()));
            }
            log(&format!("[voice-send] takeover id={row}: clipboard {}", p.saved));
            held = Some((p, Instant::now()));
        }
        log(&format!("[voice-send] takeover id={row}: pasted {len} chars"));
        let keep = send_return && return_step(&row, &text, &at, front_now, bundle.as_deref(), same_app);
        if let Some((p, pasted_at)) = held {
            std::thread::sleep(deliver::DICTATION_RESTORE_AFTER.saturating_sub(pasted_at.elapsed()));
            log(&format!("[voice-send] takeover id={row}: {}", if keep { p.keep() } else { p.put_back() }));
        }
    });
}

/// Return only if the same app and window are still in front, in Orca once the text shows on a
/// terminal. True when the text should stay on the clipboard (Orca never showed it: the notice
/// tells the person to paste it themselves).
fn return_step(row: &str, text: &str, at: &At, front_now: Option<i32>, bundle: Option<&str>, same_app: bool) -> bool {
    if !same_app {
        log(&format!("[voice-send] takeover id={row}: Return NOT sent -- the frontmost app changed since the dictation started"));
        return false;
    }
    let since_ms = sys::epoch_ms() - 250.0;
    let same_window = |a: &Option<CFRetained<AXUIElement>>, b: &Option<CFRetained<AXUIElement>>| Some(**a.as_ref()? == **b.as_ref()?);
    if same_window(&at.window, &SystemFocus.window(front_now)) == Some(false) {
        log(&format!("[voice-send] takeover id={row}: Return NOT sent -- a different window of the same app has focus now"));
        return false;
    }
    let press = |how: String| {
        let pid_now = SystemFocus.front_pid();
        if pid_now != at.pid || same_window(&at.window, &SystemFocus.window(pid_now)) == Some(false) {
            return log(&format!("[voice-send] takeover id={row}: Return NOT sent -- focus moved during the paste"));
        }
        let ok = HidPoster.press(KC_RETURN, CGEventFlags(0));
        log(&format!("[voice-send] takeover id={row}: Return {} ({how})", if ok { "sent" } else { "could not be posted" }));
    };
    if !text.is_empty() && bundle == Some("com.stablyai.orca") && dictation_core::env::var("DICTATION_ORCA_SEND_WAIT").as_deref() != Ok("0") {
        if let Some(probe) = landing_probe(text) {
            let max = orca_wait_max();
            match wait_for_orca_text(&probe, since_ms, max) {
                OrcaWait::Seen(term, after) => press(format!("after the text showed in {term}, +{after:.2}s")),
                OrcaWait::Unavailable => press("Orca CLI unavailable, sent without checking the screen".into()),
                OrcaWait::NotSeen(after) => {
                    log(&format!("[voice-send] takeover id={row}: Return NOT sent -- the text never showed on an Orca terminal in {after:.1}s"));
                    cues::notify(
                        "Voice-send did not send",
                        &format!("The dictation did not appear in Orca within {} s. Check the terminal; the text is still on the clipboard.", max as i64),
                        "inkwire-paste",
                        None,
                    );
                    return true;
                }
            }
            return false;
        }
    }
    let delay = if text.is_empty() { 0.05 } else { return_delay() };
    std::thread::sleep(Duration::from_secs_f64(delay));
    press(format!("after the fixed {delay}s delay"));
    false
}

// ── Orca landing (OrcaLanding.swift) ───────────────────────────────────────

const ORCA_CLI: &str = "/Applications/Orca.app/Contents/Resources/bin/orca";
const PROBE_CHARS: usize = 24;

/// Letters and digits only, lowercased: wraps, edges and re-rendered punctuation never break a match.
pub fn landing_key(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// The dictation's first 24 squashed characters, or None when too short to tell apart.
pub fn landing_probe(text: &str) -> Option<String> {
    let k = landing_key(text);
    (k.chars().count() >= 8).then(|| k.chars().take(PROBE_CHARS).collect())
}

/// Whether a screen shows the text (or Claude Code's "[Pasted text #N …]" placeholder for it).
pub fn screen_shows(lines: &[String], probe: &str) -> bool {
    let screen = lines.join("\n");
    landing_key(&screen).contains(probe) || screen.contains("[Pasted text #")
}

enum OrcaWait {
    Seen(String, f64),
    NotSeen(f64),
    Unavailable,
}

fn orca_json(args: &[&str]) -> Option<serde_json::Value> {
    let r = run::run_process(ORCA_CLI, args, None, Duration::from_secs(5), None);
    if !r.ok() {
        return None;
    }
    serde_json::from_slice(&r.stdout).ok()
}

fn wait_for_orca_text(probe: &str, since_ms: f64, timeout: f64) -> OrcaWait {
    let start = Instant::now();
    let mut listed = false;
    while start.elapsed().as_secs_f64() < timeout {
        match orca_json(&["terminal", "list", "--json"]) {
            Some(v) => {
                listed = true;
                for t in v["result"]["terminals"].as_array().into_iter().flatten() {
                    let Some(h) = t["handle"].as_str() else { continue };
                    if t["lastOutputAt"].as_f64().unwrap_or(0.0) < since_ms {
                        continue;
                    }
                    let lines: Vec<String> = orca_json(&["terminal", "read", "--terminal", h, "--screen", "--json"])
                        .and_then(|o| o["result"]["terminal"]["tail"].as_array().map(|a| a.iter().filter_map(|l| l.as_str().map(String::from)).collect()))
                        .unwrap_or_default();
                    if screen_shows(&lines, probe) {
                        let title: String = t["title"].as_str().unwrap_or("?").chars().take(40).collect();
                        let name = format!("{} \"{title}\"", h.chars().take(13).collect::<String>());
                        return OrcaWait::Seen(name, start.elapsed().as_secs_f64());
                    }
                }
            }
            None if !listed => return OrcaWait::Unavailable,
            None => {}
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    OrcaWait::NotSeen(start.elapsed().as_secs_f64())
}

#[cfg(test)]
mod tests {
    #[test]
    fn landing() {
        assert_eq!(super::landing_probe("Hello, World! 123").as_deref(), Some("helloworld123"));
        assert!(super::landing_probe("hi").is_none());
        assert!(super::screen_shows(&["> hello wor".into(), "ld 123".into()], "helloworld123"));
    }
}
