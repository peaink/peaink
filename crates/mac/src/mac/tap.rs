//! The three event taps, the bridge's chain shape (inkwire.swift, SnippetRecognizer.swift):
//!
//!   firewall        HID point, head of chain, default tap: Left/Right ⌥⌥ and the mic button's
//!                   F13. Consumes nothing, except the polish styles' quick keys while a
//!                   dictation records (⌥ + digit, ⌥← →, ⌥Tab, ⌥⇧Tab; `style_key`).
//!   snippet         HID point, head of chain: the keystrokes the snippet recognizer matches.
//!   local-evidence  session point, tail: a key that reached it got past synergy-core.
//!
//! THE TAPS HAVE A THREAD OF THEIR OWN (unlike the Swift bridge, whose taps share the main thread
//! with AppKit, the recorder's callers and the hotkeys). The 2026-11-29 freeze (RecorderGate.swift's
//! header) was a CoreAudio call stuck on the main thread: every tap callback waited behind it and
//! macOS disabled the taps. Here the tap thread runs a CFRunLoop holding nothing but the three tap
//! sources, so nothing the rest of the shell does (AppKit, Accessibility reads, CoreAudio, a
//! blocked delivery) can delay a keystroke. Arming, re-inserting and the watchdog's re-enable run
//! on that thread too, through [`TapThread::run`].
//!
//! Every keystroke on the Mac crosses the HID callbacks, so they do no I/O and never block: field
//! reads, atomics, a thread-local state machine, and `try_send` on a bounded channel (allocated up
//! front) to whoever reads [`notes`]. Each returns the event it was given unretained, the
//! pass-through the system expects (`--probe-tap-retain` pins +0). A panic in a callback aborts
//! the process ([`AbortOnUnwind`]): the tap goes with it, the keyboard keeps working, and
//! launchd's KeepAlive starts a fresh shell.

use crate::option_tap::{self, DoubleTaps, Side};
use objc2_core_foundation::{CFMachPort, CFRetained, CFRunLoop, CFRunLoopSource};
use objc2_core_graphics::{CGEvent, CGEventField, CGEventFlags, CGEventTapLocation, CGEventTapPlacement, CGEventTapProxy, CGEventType};
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::OnceLock;
use std::time::Instant;

use super::sys;

/// Stamped into eventSourceUserData of every key this binary posts ("inkwire"), so our taps pass
/// them. The Swift bridge's own value, so either binary recognises the other's keys.
pub const DICTATION_EVENT_TAG: i64 = 0x0069_6e6b_7769_7265;

/// What the callbacks tell the shell. Never text.
#[derive(Debug, Clone, Copy)]
pub enum Note {
    OptionDoubleTap(Side),
    MicButton,
    F13Down,
    Disabled(&'static str, u32),
    /// Keys reach the Mac although the Synergy log says remote (once per crossing).
    LocalEvidence,
    /// A polish-style quick key during a recording (⌥ + digit, ⌥← →, ⌥Tab, ⌥⇧Tab): consumed.
    Style(dictation_core::polish_styles::Quick),
}

pub struct Counters {
    pub events: AtomicU64,
    pub disabled_timeout: AtomicU64,
    pub disabled_user: AtomicU64,
    pub notes_dropped: AtomicU64,
    pub reinserts: AtomicU64,
}

pub static COUNTERS: Counters = Counters {
    events: AtomicU64::new(0),
    disabled_timeout: AtomicU64::new(0),
    disabled_user: AtomicU64::new(0),
    notes_dropped: AtomicU64::new(0),
    reinserts: AtomicU64::new(0),
};

/// gpt-dictate live (the switch file), else ⌥⌥ and F13 do nothing (the Swift default).
pub static GPT_LIVE: AtomicBool = AtomicBool::new(false);
/// A ChatGPT dictation is recording (the engine sets it after every input): only then are the
/// polish styles' quick keys taken from the keyboard; at any other time every key passes.
pub static CAPTURE: AtomicBool = AtomicBool::new(false);
/// The key code whose key-down a quick key consumed (-1: none), so its auto-repeats and its
/// key-up are consumed too, even after the recording stops, and no app sees half a keystroke.
static SWALLOWED: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(-1);
/// The Synergy pointer is on sway, as last read (local evidence matters only then).
pub static POINTER_REMOTE: AtomicBool = AtomicBool::new(false);
/// A scratch copy's test hook (`DICTATION_TEST_TAGGED_TRIGGERS=1`, never set by deploy): ⌥⌥ and F13
/// carrying [`DICTATION_EVENT_TAG`] count, and untagged ones do not. The live bridge skips tagged
/// keys, so validate-live can drive a scratch copy while the live bridge ignores every key it posts.
pub static TAGGED_TRIGGERS: AtomicBool = AtomicBool::new(false);
/// f64 bits, seconds on [`now`]'s clock: the last local key.
pub static LAST_LOCAL_KEY_AT: AtomicU64 = AtomicU64::new(0);
/// f64 bits, Unix seconds the head taps were last inserted (0: not armed).
static INSERTED_AT: AtomicU64 = AtomicU64::new(0);

/// Seconds since the first call, from the monotonic clock (cheap: mach_absolute_time).
pub fn now() -> f64 {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    ORIGIN.get_or_init(Instant::now).elapsed().as_secs_f64() + 1.0
}

static NOTES: OnceLock<SyncSender<Note>> = OnceLock::new();

/// The receiving end; the bounded queue is allocated here, once.
pub fn notes() -> Receiver<Note> {
    let (tx, rx) = sync_channel(256);
    let _ = NOTES.set(tx);
    rx
}

fn note(n: Note) {
    match NOTES.get() {
        Some(tx) if tx.try_send(n).is_ok() => {}
        _ => {
            COUNTERS.notes_dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

thread_local! {
    static OPTION_TAPS: Cell<DoubleTaps> = Cell::new(option_tap::option_double_taps(0.25, 0.35));
    static TAPS: RefCell<Taps> = RefCell::new(Taps::default());
}

/// Thresholds from the configuration; on the thread whose callbacks will use them.
pub fn configure(max_hold: f64, max_gap: f64) {
    OPTION_TAPS.with(|c| c.set(option_tap::option_double_taps(max_hold, max_gap)));
}

/// Held for the length of a callback: a panic unwinding through it aborts instead of unwinding
/// into Core Graphics.
struct AbortOnUnwind;
impl Drop for AbortOnUnwind {
    fn drop(&mut self) {
        if std::thread::panicking() {
            std::process::abort();
        }
    }
}

/// The tap callback type objc2-core-graphics takes (CGEventTapCallBack without the Option).
pub type Cb = unsafe extern "C-unwind" fn(CGEventTapProxy, CGEventType, NonNull<CGEvent>, *mut c_void) -> *mut CGEvent;

fn int(ev: &CGEvent, f: CGEventField) -> i64 {
    CGEvent::integer_value_field(Some(ev), f)
}

fn disabled(ty: CGEventType, which: &'static str) -> bool {
    if ty != CGEventType::TapDisabledByTimeout && ty != CGEventType::TapDisabledByUserInput {
        return false;
    }
    let c = if ty == CGEventType::TapDisabledByTimeout { &COUNTERS.disabled_timeout } else { &COUNTERS.disabled_user };
    c.fetch_add(1, Ordering::Relaxed);
    TAPS.with(|t| {
        if let Ok(t) = t.try_borrow() {
            if let Some(port) = t.port(which) {
                CGEvent::tap_enable(port, true);
            }
        }
    });
    note(Note::Disabled(which, ty.0));
    true
}

/// Is this key one the shell posted (or, for a scratch copy under test, one validate-live posted)?
fn ours(ev: &CGEvent) -> bool {
    int(ev, CGEventField::EventSourceUserData) == DICTATION_EVENT_TAG
}

/// Does ⌥⌥ / F13 logic see this key? Untagged keys normally; tagged ones under the test hook.
fn trigger_key(ev: &CGEvent) -> bool {
    ours(ev) == TAGGED_TRIGGERS.load(Ordering::Relaxed)
}

fn reset_taps() {
    OPTION_TAPS.with(|c| {
        let mut d = c.get();
        d.reset();
        c.set(d)
    });
}

/// ⌥⌥ and the mic button (ChatGPTDictation.swift gptDictateObserveKey).
fn observe_gpt(ty: CGEventType, ev: &CGEvent) {
    if !GPT_LIVE.load(Ordering::Relaxed) || !trigger_key(ev) {
        return;
    }
    if ty == CGEventType::KeyDown {
        reset_taps();
        if option_tap::mic_button_toggles(int(ev, CGEventField::KeyboardEventKeycode), int(ev, CGEventField::KeyboardEventAutorepeat) != 0) {
            note(Note::MicButton);
        }
        return;
    }
    if ty != CGEventType::FlagsChanged {
        return;
    }
    let side = match int(ev, CGEventField::KeyboardEventKeycode) {
        option_tap::LEFT_OPTION_KEYCODE => Side::Left,
        option_tap::RIGHT_OPTION_KEYCODE => Side::Right,
        _ => return reset_taps(),
    };
    let t = now();
    let flags = CGEvent::flags(Some(ev));
    let raw = flags.0;
    let (mine, theirs) = match side {
        Side::Left => (option_tap::DEVICE_LEFT_ALT_MASK, option_tap::DEVICE_RIGHT_ALT_MASK),
        Side::Right => (option_tap::DEVICE_RIGHT_ALT_MASK, option_tap::DEVICE_LEFT_ALT_MASK),
    };
    OPTION_TAPS.with(|c| {
        let mut d = c.get();
        if raw & mine != 0 {
            let others = CGEventFlags::MaskCommand | CGEventFlags::MaskControl | CGEventFlags::MaskShift | CGEventFlags::MaskSecondaryFn;
            d.down(side, t, !flags.intersects(others) && raw & theirs == 0);
        } else if let Some(fired) = d.up(side, t) {
            note(Note::OptionDoubleTap(fired));
        }
        c.set(d)
    });
}

pub extern "C-unwind" fn firewall_cb(_p: CGEventTapProxy, ty: CGEventType, event: NonNull<CGEvent>, _i: *mut c_void) -> *mut CGEvent {
    let _guard = AbortOnUnwind;
    if disabled(ty, "firewall") {
        return event.as_ptr();
    }
    let ev = unsafe { event.as_ref() };
    COUNTERS.events.fetch_add(1, Ordering::Relaxed);
    observe_gpt(ty, ev);
    if ty == CGEventType::KeyDown && int(ev, CGEventField::KeyboardEventKeycode) == option_tap::F13_KEYCODE && trigger_key(ev) && int(ev, CGEventField::KeyboardEventAutorepeat) == 0 {
        note(Note::F13Down);
    }
    if style_key(ty, ev) {
        // Consumed: no app (and not synergy-core behind us) sees the key.
        return std::ptr::null_mut();
    }
    event.as_ptr()
}

/// The quick key this key-down asks for, if a recording is on and it is one (the rule is
/// dictation-core's `quick_key`). No side effects: the snippet tap asks too, to leave such keys out.
fn capture_quick(ev: &CGEvent) -> Option<dictation_core::polish_styles::Quick> {
    use dictation_core::polish_styles::{quick_key, Mods};
    if !CAPTURE.load(Ordering::Relaxed) || !GPT_LIVE.load(Ordering::Relaxed) || !trigger_key(ev) {
        return None;
    }
    let f = CGEvent::flags(Some(ev));
    let mods = Mods { alt: f.contains(CGEventFlags::MaskAlternate), shift: f.contains(CGEventFlags::MaskShift), ctrl: f.contains(CGEventFlags::MaskControl), meta: f.contains(CGEventFlags::MaskCommand) };
    quick_key(mods, option_tap::style_key(int(ev, CGEventField::KeyboardEventKeycode)), true)
}

/// A polish style's quick key during a recording: true when this event is consumed (its
/// auto-repeats and key-up with it). Atomics and a `try_send` only, like the rest of the callback.
fn style_key(ty: CGEventType, ev: &CGEvent) -> bool {
    if ty != CGEventType::KeyDown && ty != CGEventType::KeyUp {
        return false;
    }
    let code = int(ev, CGEventField::KeyboardEventKeycode);
    let repeat = int(ev, CGEventField::KeyboardEventAutorepeat) != 0;
    if SWALLOWED.load(Ordering::Relaxed) == code {
        // Its key-up and auto-repeats follow it. A fresh key-down of the same key means the key-up
        // was never seen (a disabled tap): forget it and judge this press on its own.
        if ty == CGEventType::KeyUp {
            SWALLOWED.store(-1, Ordering::Relaxed);
            return true;
        }
        if repeat {
            return true;
        }
        SWALLOWED.store(-1, Ordering::Relaxed);
    }
    if ty != CGEventType::KeyDown {
        return false;
    }
    let Some(q) = capture_quick(ev) else { return false };
    SWALLOWED.store(code, Ordering::Relaxed);
    if !repeat {
        note(Note::Style(q));
    }
    true
}

pub extern "C-unwind" fn snippet_cb(_p: CGEventTapProxy, ty: CGEventType, event: NonNull<CGEvent>, _i: *mut c_void) -> *mut CGEvent {
    let _guard = AbortOnUnwind;
    if disabled(ty, "snippet") {
        // Keys delivered while we were disabled were never seen.
        super::snippets_live::reset_on_tap_thread(crate::recognizer::Start::Word);
        return event.as_ptr();
    }
    if !super::snippets_live::active() {
        return event.as_ptr();
    }
    let ev = unsafe { event.as_ref() };
    if ty == CGEventType::KeyDown && capture_quick(ev).is_some() {
        // The firewall consumes it: no app sees it, so the matcher must not either.
        return event.as_ptr();
    }
    let kind = if ty == CGEventType::KeyDown { 0 } else { 1 };
    let (kc, autorepeat) = if kind == 0 { (int(ev, CGEventField::KeyboardEventKeycode) as u16, int(ev, CGEventField::KeyboardEventAutorepeat) != 0) } else { (0, false) };
    super::snippets_live::on_tap_event(kind, kc, CGEvent::flags(Some(ev)).0, autorepeat, ours(ev));
    event.as_ptr()
}

pub extern "C-unwind" fn local_evidence_cb(_p: CGEventTapProxy, ty: CGEventType, event: NonNull<CGEvent>, _i: *mut c_void) -> *mut CGEvent {
    let _guard = AbortOnUnwind;
    if disabled(ty, "local-evidence") {
        return event.as_ptr();
    }
    let ev = unsafe { event.as_ref() };
    if ty == CGEventType::KeyDown && super::snippets_live::SWAY_MODE.load(Ordering::Relaxed) != 0 && POINTER_REMOTE.load(Ordering::Relaxed) && !ours(ev) {
        LAST_LOCAL_KEY_AT.store(now().to_bits(), Ordering::Relaxed);
        super::snippets_live::reset_on_tap_thread(crate::recognizer::Start::Word);
        if !LOCAL_EVIDENCE_LOGGED.swap(true, Ordering::Relaxed) {
            note(Note::LocalEvidence);
        }
    }
    event.as_ptr()
}

/// The local-evidence line is logged once per crossing to sway.
pub static LOCAL_EVIDENCE_LOGGED: AtomicBool = AtomicBool::new(false);

// ── Installing, and re-inserting at the head of the chain ───────────────────

type Armed = (CFRetained<CFMachPort>, CFRetained<CFRunLoopSource>);

#[derive(Default)]
struct Taps {
    firewall: Option<Armed>,
    snippet: Option<Armed>,
    local: Option<Armed>,
}

impl Taps {
    fn port(&self, which: &str) -> Option<&CFMachPort> {
        match which {
            "firewall" => self.firewall.as_ref(),
            "snippet" => self.snippet.as_ref(),
            _ => self.local.as_ref(),
        }
        .map(|(p, _)| &**p)
    }
}

pub fn unix_now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

const KEY_MASK: u64 = (1 << CGEventType::KeyDown.0) | (1 << CGEventType::KeyUp.0) | (1 << CGEventType::FlagsChanged.0);
const SNIPPET_MASK: u64 = (1 << CGEventType::KeyDown.0) | (1 << CGEventType::LeftMouseDown.0) | (1 << CGEventType::RightMouseDown.0) | (1 << CGEventType::OtherMouseDown.0);

fn arm(at: CGEventTapLocation, place: CGEventTapPlacement, mask: u64, cb: Cb) -> Option<Armed> {
    let port = sys::tap_create(at, place, mask, Some(cb))?;
    let src = CFMachPort::new_run_loop_source(None, Some(&port), 0)?;
    CFRunLoop::current()?.add_source(Some(&src), sys::common_modes());
    CGEvent::tap_enable(&port, true);
    Some((port, src))
}

fn disarm(t: Option<Armed>) {
    if let Some((port, src)) = t {
        if let Some(rl) = CFRunLoop::current() {
            rl.remove_source(Some(&src), sys::common_modes());
        }
        CGEvent::tap_enable(&port, false);
        port.invalidate();
    }
}

/// Creates (or re-creates, which head-insert puts back at the front) the two HID taps. On the
/// tap thread. False when macOS refuses the tap (no Accessibility grant).
pub fn insert_head_taps() -> bool {
    TAPS.with(|t| {
        let mut t = t.borrow_mut();
        disarm(t.snippet.take());
        disarm(t.firewall.take());
        t.firewall = arm(CGEventTapLocation::HIDEventTap, CGEventTapPlacement::HeadInsertEventTap, KEY_MASK, firewall_cb);
        t.snippet = arm(CGEventTapLocation::HIDEventTap, CGEventTapPlacement::HeadInsertEventTap, SNIPPET_MASK, snippet_cb);
        let ok = t.firewall.is_some() && t.snippet.is_some();
        INSERTED_AT.store(if t.firewall.is_some() { unix_now() } else { 0.0 }.to_bits(), Ordering::Relaxed);
        ok
    })
}

/// The session-point tail tap; it never needs re-inserting (nothing filters behind synergy).
pub fn insert_local_evidence_tap() -> bool {
    TAPS.with(|t| {
        let mut t = t.borrow_mut();
        disarm(t.local.take());
        t.local = arm(CGEventTapLocation::SessionEventTap, CGEventTapPlacement::TailAppendEventTap, 1 << CGEventType::KeyDown.0, local_evidence_cb);
        t.local.is_some()
    })
}

/// Unix seconds the head taps were inserted, if armed. Any thread.
pub fn head_taps_inserted_at() -> Option<f64> {
    let t = f64::from_bits(INSERTED_AT.load(Ordering::Relaxed));
    (t > 0.0).then_some(t)
}

/// The tap watchdog (RecorderGate.swift tapHealthTick, on the minute tick): any armed tap that
/// `CGEventTapIsEnabled` reports off is re-enabled, with one log line. On the taps' thread.
pub fn health_tick(log: &dyn Fn(&str)) {
    TAPS.with(|t| {
        let t = t.borrow();
        for name in ["firewall", "snippet", "local-evidence"] {
            let Some(port) = t.port(name) else { continue };
            if !port.is_valid() || CGEvent::tap_is_enabled(port) {
                continue;
            }
            CGEvent::tap_enable(port, true);
            log(&format!(
                "[watchdog] the {name} tap was disabled with no callback event (a blocked main thread is the known cause); re-enabled: {}",
                if CGEvent::tap_is_enabled(port) { "yes" } else { "NO" }
            ));
        }
    })
}

/// `--probe-tap-watchdog`'s seam: put `port` in one of the three slots (None empties it).
pub fn set_slot_for_probe(which: &str, port: Option<CFRetained<CFMachPort>>) {
    TAPS.with(|t| {
        let mut t = t.borrow_mut();
        let slot = match which {
            "firewall" => &mut t.firewall,
            "snippet" => &mut t.snippet,
            _ => &mut t.local,
        };
        *slot = port.and_then(|p| CFMachPort::new_run_loop_source(None, Some(&p), 0).map(|s| (p, s)));
    })
}

// ── The taps' own thread ─────────────────────────────────────────────────────

/// The run loop of the taps' thread. CFRunLoopPerformBlock and CFRunLoopWakeUp may be called from
/// any thread (Apple's CFRunLoop reference), which is all this handle does with it.
struct LoopRef(CFRetained<CFRunLoop>);
unsafe impl Send for LoopRef {}
unsafe impl Sync for LoopRef {}

pub struct TapThread {
    rl: LoopRef,
}

impl TapThread {
    /// Starts the thread, arms the taps there and waits for the answer. Err: macOS refused a tap.
    pub fn start(max_hold: f64, max_gap: f64) -> Result<TapThread, String> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("inkwire-taps".into())
            .spawn(move || {
                configure(max_hold, max_gap);
                let Some(rl) = CFRunLoop::current() else {
                    let _ = tx.send(Err("no run loop".to_string()));
                    return;
                };
                if !insert_head_taps() || !insert_local_evidence_tap() {
                    let _ = tx.send(Err("CGEventTapCreate returned nil".to_string()));
                    return;
                }
                let _ = tx.send(Ok(LoopRef(rl)));
                CFRunLoop::run();
            })
            .map_err(|e| e.to_string())?;
        let rl = rx.recv().map_err(|e| e.to_string())??;
        Ok(TapThread { rl })
    }

    /// Runs `f` on the taps' thread, soon.
    pub fn run(&self, f: impl Fn() + Send + 'static) {
        sys::perform_on(&self.rl.0, f);
    }
}
