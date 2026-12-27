//! The trackpad's three-finger click on the Mac (the owner's request of 2026-12-26; the gesture is
//! dictation-core's `trackpad`, the switch is the `trackpad-three-finger-click` device profile).
//!
//! - **Nothing while the profile is off.** No framework call, thread, tap or notification: `sync`
//!   returns at once. In a test run (`DICTATION_TEST_NO_LIVE_DIRS`) the real trackpad is never read
//!   and no mouse tap is made, so a scratch copy cannot hold a maintainer's clicks.
//! - **Finger counts come from MultitouchSupport**, a private framework: macOS has no public way to
//!   count fingers system-wide (`NSEvent.touches(matching:in:)` "is only valid for gesture events"
//!   delivered to a window). AppKit links it already, so `dlopen` maps nothing new; every symbol is
//!   looked up with `dlsym`, and a macOS without one logs that and leaves the gesture off. Each
//!   trackpad (`MTDeviceCreateList`: the built-in one and external ones) calls back with every touch
//!   frame while a finger touches it and never while none does; the callback reads fields into a
//!   stack array and feeds `Clicks`, allocating nothing. The physical press is read from the touches'
//!   pressure (their sum crosses `Tuning::press_sum` as the trackpad clicks, and falls back at the
//!   release), which is what tells a press from three finger drag: that feature makes its own left
//!   mouse down from fingers that only touch. The framework's button-state callback was tried first and
//!   reported nothing for this Force Touch trackpad's clicks (the owner's recordings, 2026-12-26).
//! - **The mouse tap is on only while armed** (two or more fingers on a trackpad, or a click held):
//!   an active tap at the HID point for left mouse down, up and dragged and pressure, on a thread of
//!   its own, switched with `CGEventTapEnable` from the touch callback. One-finger use, an external
//!   mouse and typing never reach it. A down that may be the gesture is kept from the app under the
//!   pointer (so a click neither lands there nor clears the selection the hotkey copies); a down that
//!   turns out not to be is posted again as it came, tagged so the tap lets it pass, and the drag goes
//!   on. The app already holds filtering taps (Accessibility with PostEvent), so nothing new is asked.
//! - **Trackpads that come and go.** An IOKit notification for `AppleMultitouchDevice` arriving or
//!   leaving, and every wake from sleep, read the device list again a moment later (macOS 27 replaces
//!   the built-in device after a deep sleep). No polling: with no trackpad only the notification port
//!   waits.
//!
//! The action runs on the main thread: a dictation action through `dictation::act`, or the profile's
//! `hotkey` through `hotkeys::trigger`, the path of Option-S's own trigger notification.

use super::counters::log;
use dictation_core::devices::{self, Profile};
use dictation_core::trackpad::{Clicks, Contact, Down, Tuning, Up};
use std::cell::RefCell;
use std::ffi::{c_char, c_void, CStr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

type Ref = *mut c_void;

// ── MultitouchSupport, looked up at run time ────────────────────────────────

/// One contact as MultitouchSupport reports it (96 bytes; the layout MiddleClick and
/// OpenMultitouchSupport use, and Vorssaint's byte offsets: position at 32/36, pressure at 52).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct MtTouch {
    pub frame: i32,
    pub timestamp: f64,
    pub identifier: i32,
    /// 0 not tracking, 1 start in range, 2 hover, 3 make touch, 4 touching, 5 break touch, 6 linger, 7 out of range.
    pub state: i32,
    pub finger_id: i32,
    pub hand_id: i32,
    /// Position 0..1 from the trackpad's lower left, and velocity.
    pub nx: f32,
    pub ny: f32,
    pub nvx: f32,
    pub nvy: f32,
    pub total: f32,
    pub pressure: f32,
    pub angle: f32,
    pub major_axis: f32,
    pub minor_axis: f32,
    pub ax: f32,
    pub ay: f32,
    pub avx: f32,
    pub avy: f32,
    pub unknown14: i32,
    pub unknown15: i32,
    pub density: f32,
}

const _: () = assert!(std::mem::size_of::<MtTouch>() == 96);

type FrameCb = extern "C" fn(dev: Ref, touches: *const MtTouch, n: i32, ts: f64, frame: i32) -> i32;

/// The framework's functions this module calls.
pub struct Mt {
    create_list: unsafe extern "C" fn() -> Ref,
    start: unsafe extern "C" fn(Ref, i32) -> i32,
    stop: unsafe extern "C" fn(Ref) -> i32,
    register: unsafe extern "C" fn(Ref, FrameCb),
    unregister: unsafe extern "C" fn(Ref, FrameCb),
    surface: unsafe extern "C" fn(Ref, *mut i32, *mut i32) -> i32,
    builtin: unsafe extern "C" fn(Ref) -> bool,
}

unsafe impl Send for Mt {}
unsafe impl Sync for Mt {}

const MT_PATH: &CStr = c"/System/Library/PrivateFrameworks/MultitouchSupport.framework/MultitouchSupport";

/// The framework, or why it cannot be used (looked up once).
pub fn mt() -> Result<&'static Mt, &'static str> {
    static MT: OnceLock<Result<Mt, String>> = OnceLock::new();
    MT.get_or_init(|| unsafe {
        let h = libc::dlopen(MT_PATH.as_ptr(), libc::RTLD_LAZY);
        if h.is_null() {
            return Err(format!("{} cannot be loaded", MT_PATH.to_string_lossy()));
        }
        let sym = |name: &CStr| -> Result<*mut c_void, String> {
            let p = libc::dlsym(h, name.as_ptr());
            if p.is_null() {
                Err(format!("MultitouchSupport has no {}", name.to_string_lossy()))
            } else {
                Ok(p)
            }
        };
        Ok(Mt {
            create_list: std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> Ref>(sym(c"MTDeviceCreateList")?),
            start: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Ref, i32) -> i32>(sym(c"MTDeviceStart")?),
            stop: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Ref) -> i32>(sym(c"MTDeviceStop")?),
            register: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Ref, FrameCb)>(sym(c"MTRegisterContactFrameCallback")?),
            unregister: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Ref, FrameCb)>(sym(c"MTUnregisterContactFrameCallback")?),
            surface: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Ref, *mut i32, *mut i32) -> i32>(sym(c"MTDeviceGetSensorSurfaceDimensions")?),
            builtin: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Ref) -> bool>(sym(c"MTDeviceIsBuiltIn")?),
        })
    })
    .as_ref()
    .map_err(String::as_str)
}

// ── CoreFoundation, CoreGraphics and IOKit ──────────────────────────────────

type TapCb = extern "C-unwind" fn(proxy: Ref, ty: u32, event: Ref, user: Ref) -> Ref;
type IoCb = extern "C" fn(refcon: Ref, iter: u32);

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFRunLoopCommonModes: Ref;
    fn CFArrayGetCount(a: *const c_void) -> isize;
    fn CFArrayGetValueAtIndex(a: *const c_void, i: isize) -> *const c_void;
    fn CFRelease(p: *const c_void);
    fn CFRetain(p: *const c_void) -> *const c_void;
    fn CFRunLoopGetCurrent() -> Ref;
    fn CFRunLoopGetMain() -> Ref;
    fn CFRunLoopRun();
    fn CFRunLoopStop(rl: Ref);
    fn CFRunLoopAddSource(rl: Ref, src: Ref, mode: Ref);
    fn CFRunLoopPerformBlock(rl: Ref, mode: Ref, block: &block2::Block<dyn Fn()>);
    fn CFRunLoopWakeUp(rl: Ref);
    fn CFMachPortCreateRunLoopSource(alloc: Ref, port: Ref, order: isize) -> Ref;
    fn CFMachPortInvalidate(port: Ref);
    fn CFPreferencesCopyAppValue(key: Ref, app: Ref) -> Ref;
    fn CFBooleanGetValue(b: Ref) -> u8;
    fn CFGetTypeID(v: *const c_void) -> usize;
    fn CFBooleanGetTypeID() -> usize;
    fn CFNumberGetTypeID() -> usize;
    fn CFNumberGetValue(n: *const c_void, ty: isize, out: *mut c_void) -> u8;
    fn CFStringCreateWithCString(alloc: Ref, s: *const c_char, enc: u32) -> Ref;
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventTapCreate(at: u32, place: u32, options: u32, mask: u64, cb: TapCb, user: Ref) -> Ref;
    fn CGEventTapEnable(port: Ref, enable: bool);
    fn CGEventTapIsEnabled(port: Ref) -> bool;
    fn CGEventCreateCopy(e: Ref) -> Ref;
    fn CGEventPost(at: u32, e: Ref);
    fn CGEventGetIntegerValueField(e: Ref, field: u32) -> i64;
    fn CGEventSetIntegerValueField(e: Ref, field: u32, v: i64);
    fn CGEventGetDoubleValueField(e: Ref, field: u32) -> f64;
}

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IONotificationPortCreate(main_port: u32) -> Ref;
    fn IONotificationPortGetRunLoopSource(p: Ref) -> Ref;
    fn IOServiceMatching(name: *const c_char) -> Ref;
    fn IOServiceAddMatchingNotification(p: Ref, ty: *const c_char, matching: Ref, cb: IoCb, refcon: Ref, iter: *mut u32) -> i32;
    fn IOIteratorNext(iter: u32) -> u32;
    fn IOObjectRelease(o: u32) -> i32;
}

const HID_TAP: u32 = 0; // kCGHIDEventTap
const HEAD: u32 = 0; // kCGHeadInsertEventTap
const DEFAULT_TAP: u32 = 0; // kCGEventTapOptionDefault
const LISTEN_ONLY: u32 = 1; // kCGEventTapOptionListenOnly
const LEFT_DOWN: u32 = 1;
const LEFT_UP: u32 = 2;
const LEFT_DRAGGED: u32 = 6;
/// NSEventTypePressure: a Force Touch trackpad's pressure stages, sent after the down.
const PRESSURE: u32 = 34;
const TAP_DISABLED_TIMEOUT: u32 = 0xFFFF_FFFE;
const TAP_DISABLED_USER: u32 = 0xFFFF_FFFF;
const FIELD_USER_DATA: u32 = 42; // kCGEventSourceUserData
const FIELD_PRESSURE: u32 = 2; // kCGMouseEventPressure
const FIELD_SUBTYPE: u32 = 7; // kCGMouseEventSubtype

fn mask() -> u64 {
    [LEFT_DOWN, LEFT_UP, LEFT_DRAGGED, PRESSURE].iter().fold(0, |m, t| m | 1u64 << t)
}

// ── The state the callbacks share ───────────────────────────────────────────

/// A CoreFoundation pointer handed between threads (the callbacks only pass it to thread-safe calls).
#[derive(Clone, Copy)]
struct Ptr(Ref);
unsafe impl Send for Ptr {}
unsafe impl Sync for Ptr {}

/// What the touch callbacks, the tap thread and the main thread share, behind one lock that each
/// holds for a few field updates (never across a call into another framework but CGEventTapEnable).
struct Inner {
    clicks: Clicks,
    /// Each trackpad's surface in millimetres, by its device pointer (filled at each scan).
    pads: Vec<(usize, f32, f32)>,
    /// The left mouse down kept from the app (a retained copy), to be given back or dropped.
    held: Option<Ptr>,
    /// The gesture gave `held` back on a touch frame: the tap's thread posts it, before any later mouse event.
    give_back_pending: bool,
    /// The mouse tap while one exists.
    tap: Option<Ptr>,
}

static SHARED: Mutex<Option<Inner>> = Mutex::new(None);
static RECORD: AtomicBool = AtomicBool::new(false);
/// `DICTATION_TRACKPAD_LISTEN_ONLY=1` (a measurement of the resident while the trackpad is in use, never set by
/// an install): the tap only listens, nothing is held, posted again or run, and a gesture is only logged.
static LISTEN: AtomicBool = AtomicBool::new(false);

fn epoch() -> &'static Instant {
    static E: OnceLock<Instant> = OnceLock::new();
    E.get_or_init(Instant::now)
}

fn now_ms() -> u64 {
    epoch().elapsed().as_millis() as u64
}

fn with<R>(f: impl FnOnce(&mut Inner) -> R) -> Option<R> {
    let mut g = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    g.as_mut().map(f)
}

/// Whether the tap is switched on (written only on the tap's thread).
static TAP_ON: AtomicBool = AtomicBool::new(false);
/// The last armed state asked for, so a frame asks the tap's thread only on a change.
static WANT: AtomicBool = AtomicBool::new(false);
/// The tap thread's run loop (retained while stored).
static TAP_LOOP: Mutex<Option<Ptr>> = Mutex::new(None);
/// Whether the profile's action can run now (its hotkey names an enabled entry): while not, no click is held.
static RUNNABLE: AtomicBool = AtomicBool::new(false);

/// Runs `f` on the tap's thread, soon (from any thread; the loop stays retained while the lock is held).
fn on_tap_thread(f: fn()) {
    let g = TAP_LOOP.lock().unwrap_or_else(|e| e.into_inner());
    let Some(rl) = *g else { return };
    let block = block2::RcBlock::new(f);
    unsafe {
        CFRunLoopPerformBlock(rl.0, kCFRunLoopCommonModes, &block);
        CFRunLoopWakeUp(rl.0);
    }
}

/// Asks the tap's thread to switch the tap to the gesture's armed state (from any thread, never under the lock).
/// The switch itself (`apply_arm`) runs only there: CGEventTapEnable is a message to the window server, which may
/// be waiting on this very tap's callback, so no thread that the callback could wait for may make it.
fn request_arm(armed: bool) {
    if WANT.swap(armed, Ordering::Relaxed) == armed {
        return;
    }
    on_tap_thread(apply_arm);
}

/// On the tap's thread: the tap on exactly while the gesture is armed (and `WANT` what it applied, so a frame that
/// computed its armed state before a mouse up changed it still asks again).
fn apply_arm() {
    let Some((tap, armed)) = with(|i| (i.tap, i.clicks.armed())) else { return };
    WANT.store(armed, Ordering::Relaxed);
    if let Some(t) = tap {
        if TAP_ON.load(Ordering::Relaxed) != armed {
            TAP_ON.store(armed, Ordering::Relaxed);
            unsafe { CGEventTapEnable(t.0, armed) };
        }
    }
}

/// Posts a held down again, tagged so the tap lets it pass, then releases it.
fn give_back(e: Ptr) {
    if LISTEN.load(Ordering::Relaxed) {
        // A listening tap held nothing: the original went on already.
        return unsafe { CFRelease(e.0) };
    }
    unsafe {
        CGEventSetIntegerValueField(e.0, FIELD_USER_DATA, super::tap::DICTATION_EVENT_TAG);
        CGEventPost(HID_TAP, e.0);
        CFRelease(e.0);
    }
}

fn drop_held(i: &mut Inner) {
    i.give_back_pending = false;
    if let Some(e) = i.held.take() {
        unsafe { CFRelease(e.0) };
    }
}

/// The held down a touch frame gave back, if not posted yet (taken: the caller posts it).
fn take_pending(i: &mut Inner) -> Option<Ptr> {
    if !std::mem::take(&mut i.give_back_pending) {
        return None;
    }
    i.held.take()
}

/// On the tap's thread: posts a down a touch frame gave back (unless a mouse event already did).
fn flush_pending() {
    if let Some(Some(e)) = with(take_pending) {
        give_back(e);
    }
}

/// A touch frame from one trackpad (the framework's thread).
extern "C" fn on_frame(dev: Ref, touches: *const MtTouch, n: i32, _ts: f64, _frame: i32) -> i32 {
    let n = n.clamp(0, 16) as usize;
    let list = if touches.is_null() || n == 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(touches, n) } };
    if RECORD.load(Ordering::Relaxed) {
        record_frame(dev, list);
    }
    let back = with(|i| {
        let (w, h) = i.pads.iter().find(|p| p.0 == dev as usize).map(|p| (p.1, p.2)).unwrap_or((100.0, 70.0));
        let mut c = [Contact { id: 0, x_mm: 0.0, y_mm: 0.0, major_mm: 0.0, touching: false, pressure: 0.0 }; 16];
        for (k, t) in list.iter().enumerate() {
            c[k] = contact(t, w, h);
        }
        let f = i.clicks.frame_at(dev as u64, now_ms(), &c[..list.len()]);
        if f.replay && i.held.is_some() {
            i.give_back_pending = true;
        }
        if f.fire {
            // The press's release, read from the fingers: the held down is the gesture's and stays from the app.
            drop_held(i);
        }
        (f.armed, f.replay, f.fire)
    });
    if let Some((armed, replay, fire)) = back {
        // Posted on the tap's thread, so it cannot arrive after its own release (which that thread may be handling).
        if replay {
            on_tap_thread(flush_pending);
        }
        request_arm(armed);
        if fire {
            fire_on_main();
        }
    }
    0
}

/// One framework touch as the gesture reads it.
pub fn contact(t: &MtTouch, w_mm: f32, h_mm: f32) -> Contact {
    Contact { id: t.identifier, x_mm: t.nx * w_mm, y_mm: t.ny * h_mm, major_mm: t.major_axis, touching: matches!(t.state, 3 | 4), pressure: t.pressure }
}

/// The mouse tap (its own thread).
extern "C-unwind" fn on_mouse(_proxy: Ref, ty: u32, event: Ref, _user: Ref) -> Ref {
    let _guard = AbortOnUnwind;
    if ty == TAP_DISABLED_TIMEOUT || ty == TAP_DISABLED_USER {
        // Our own CGEventTapEnable(false) arrives as "disabled by user input" (measured: one per disarm), so only a
        // tap that should be on was switched off by macOS: give back what it held and switch it on again.
        if ty == TAP_DISABLED_USER && !TAP_ON.load(Ordering::Relaxed) {
            return event;
        }
        // A disable of ours whose notice arrives after a quick switch back on: the tap is on, nothing was lost.
        if ty == TAP_DISABLED_USER && with(|i| i.tap).flatten().is_some_and(|t| unsafe { CGEventTapIsEnabled(t.0) }) {
            return event;
        }
        let back = with(|i| {
            i.clicks.reset_held();
            i.held.take()
        });
        if let Some(Some(e)) = back {
            give_back(e);
        }
        TAP_ON.store(false, Ordering::Relaxed);
        apply_arm();
        {
            log(&format!("[trackpad] *** macOS disabled the mouse tap ({}); a held click was given back and the tap is on again as needed ***", if ty == TAP_DISABLED_TIMEOUT { "timeout" } else { "user input" }));
        }
        return event;
    }
    if unsafe { CGEventGetIntegerValueField(event, FIELD_USER_DATA) } == super::tap::DICTATION_EVENT_TAG {
        return event;
    }
    // A down a touch frame gave back goes first, so this event cannot overtake it.
    let flushed = with(take_pending).flatten();
    if let Some(e) = flushed {
        give_back(e);
    }
    let t = now_ms();
    enum Then {
        Pass,
        Swallow,
        Fire,
        Replay(Option<Ptr>, Ptr),
    }
    let runnable = RUNNABLE.load(Ordering::Relaxed);
    let then = with(|i| match ty {
        LEFT_DOWN if !runnable => Then::Pass,
        LEFT_DOWN => match i.clicks.mouse_down(t) {
            Down::Hold => {
                drop_held(i);
                i.held = Some(Ptr(unsafe { CGEventCreateCopy(event) }));
                Then::Swallow
            }
            Down::Pass => Then::Pass,
        },
        LEFT_UP => {
            let r = match i.clicks.mouse_up(t) {
                Up::Fire => Then::Fire,
                Up::Swallow => Then::Swallow,
                // The held down first, then a copy of this release, both through the tap in order.
                Up::Replay => Then::Replay(i.held.take(), Ptr(unsafe { CGEventCreateCopy(event) })),
                Up::Pass => Then::Pass,
            };
            if matches!(r, Then::Fire) {
                drop_held(i);
            }
            r
        }
        // A drag or a pressure stage of a click that is held or fired stays with it.
        _ if i.clicks.mouse_held() => Then::Swallow,
        _ => Then::Pass,
    });
    if RECORD.load(Ordering::Relaxed) {
        record_mouse(ty, event);
    }
    if ty == LEFT_UP {
        // On this thread already: the tap off again once the gesture is over.
        apply_arm();
    }
    match then.unwrap_or(Then::Pass) {
        // After a given-back down was posted, this event follows it through the tap rather than overtaking it.
        Then::Pass if flushed.is_some() => {
            give_back(Ptr(unsafe { CGEventCreateCopy(event) }));
            std::ptr::null_mut()
        }
        Then::Pass => event,
        Then::Swallow => std::ptr::null_mut(),
        Then::Fire => {
            fire_on_main();
            std::ptr::null_mut()
        }
        Then::Replay(down, up) => {
            if let Some(d) = down {
                give_back(d);
            }
            give_back(up);
            std::ptr::null_mut()
        }
    }
}

struct AbortOnUnwind;
impl Drop for AbortOnUnwind {
    fn drop(&mut self) {
        if std::thread::panicking() {
            std::process::abort();
        }
    }
}

// ── What a gesture runs (main thread) ───────────────────────────────────────

thread_local! {
    /// The profile in force while the gesture is on.
    static PROFILE: RefCell<Option<Profile>> = const { RefCell::new(None) };
    static ON: RefCell<Option<On>> = const { RefCell::new(None) };
}

fn fire_on_main() {
    super::sys::on_main(fire);
}

fn fire() {
    let Some(p) = PROFILE.with(|p| p.borrow().clone()) else { return };
    if LISTEN.load(Ordering::Relaxed) {
        return log(&format!("[trackpad] three-finger click (listen-only measurement: {} not run)", run_name(&p)));
    }
    log(&format!("[trackpad] three-finger click -> {}", run_name(&p)));
    match &p.hotkey {
        Some(id) => {
            super::hotkeys::trigger_press(id, "the trackpad's three-finger click", usize::from(p.presses));
        }
        None => super::dictation::act(p.action, crate::option_tap::Side::Left),
    }
}

/// What the profile runs, for the log.
pub fn run_name(p: &Profile) -> String {
    match &p.hotkey {
        Some(id) if p.presses > 1 => format!("hotkey {id}, press {}", p.presses),
        Some(id) => format!("hotkey {id}"),
        None => format!("dictation action {}", p.action.name()),
    }
}

// ── On and off (main thread) ────────────────────────────────────────────────

/// What exists while the gesture is on (the tap's run loop is in `TAP_LOOP`).
struct On {
    devices: Ptr,
}

/// Whether three finger drag is on (either trackpad's domain): then only the trackpad's button state
/// tells a press from a drag.
pub fn three_finger_drag() -> bool {
    ["com.apple.AppleMultitouchTrackpad", "com.apple.driver.AppleBluetoothMultitouch.trackpad"].iter().any(|d| pref_true("TrackpadThreeFingerDrag", d))
}

fn cfstr(s: &str) -> Ref {
    let c = std::ffi::CString::new(s).unwrap_or_default();
    unsafe { CFStringCreateWithCString(std::ptr::null_mut(), c.as_ptr(), 0x0800_0100) }
}

fn pref_true(key: &str, domain: &str) -> bool {
    let (k, d) = (cfstr(key), cfstr(domain));
    let v = unsafe { CFPreferencesCopyAppValue(k, d) };
    let on = !v.is_null()
        && unsafe {
            if CFGetTypeID(v) == CFBooleanGetTypeID() {
                CFBooleanGetValue(v) != 0
            } else if CFGetTypeID(v) == CFNumberGetTypeID() {
                let mut n: i64 = 0;
                CFNumberGetValue(v, 4, (&raw mut n).cast()) != 0 && n != 0
            } else {
                false
            }
        };
    unsafe {
        if !v.is_null() {
            CFRelease(v);
        }
        CFRelease(k);
        CFRelease(d);
    }
    on
}

fn test_run() -> bool {
    dictation_core::env::var("DICTATION_TEST_NO_LIVE_DIRS").is_ok_and(|v| !v.is_empty())
}

/// Called with every loaded profile list (`devices::sync`, main thread): on, off or unchanged.
pub fn sync(profiles: &[Profile]) {
    let want = devices::trackpad(profiles).cloned();
    let was = PROFILE.with(|p| p.borrow().clone());
    match (was, want) {
        (None, None) => {}
        (Some(_), None) => {
            stop();
            PROFILE.with(|p| *p.borrow_mut() = None);
            log("[trackpad] three-finger click off: no trackpad is read, no mouse tap");
        }
        (Some(old), Some(new)) => {
            if old.hotkey != new.hotkey || old.action != new.action || old.presses != new.presses {
                log(&format!("[trackpad] three-finger click now runs {}", run_name(&new)));
            }
            PROFILE.with(|p| *p.borrow_mut() = Some(new));
            hotkeys_changed();
        }
        (None, Some(new)) => {
            if test_run() {
                return log("[trackpad] test run: the trackpad is never read (DICTATION_TEST_NO_LIVE_DIRS)");
            }
            let m = match mt() {
                Ok(m) => m,
                Err(why) => return log(&format!("[trackpad] *** {why}: the three-finger click stays off; nothing else changes ***")),
            };
            let _ = m;
            PROFILE.with(|p| *p.borrow_mut() = Some(new.clone()));
            // The press is read from the fingers' pressure, never from the left mouse down alone, which three
            // finger drag makes from fingers that only touch.
            start(true);
            hotkeys_changed();
            log(&format!("[trackpad] three-finger click on: runs {}", run_name(&new)));
        }
    }
}

/// Whether the profile's action can run (main thread): a dictation action always; a hotkey while an enabled
/// entry has that id. Called on every sync and every hotkeys apply; while it cannot, no click is held, so a press
/// reaches the app as an ordinary click instead of vanishing.
pub fn hotkeys_changed() {
    let Some(p) = PROFILE.with(|p| p.borrow().clone()) else { return };
    let ok = p.hotkey.as_deref().is_none_or(|id| super::hotkeys::has_press(id, usize::from(p.presses)));
    if RUNNABLE.swap(ok, Ordering::Relaxed) != ok && super::hotkeys::applied() {
        if ok {
            log(&format!("[trackpad] three-finger click can run {} again", run_name(&p)));
        } else {
            log(&format!("[trackpad] *** the three-finger click names {}, but no enabled hotkeys.toml entry has that id (with a command for that press): clicks go through untouched until one does ***", run_name(&p)));
        }
    }
}

fn start(button: bool) {
    *SHARED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Inner { clicks: Clicks::new(Tuning::default(), button), pads: Vec::new(), held: None, give_back_pending: false, tap: None });
    start_tap_thread();
    let devices = scan();
    ON.with(|o| *o.borrow_mut() = Some(On { devices }));
    watch_devices();
}

fn stop() {
    let Some(on) = ON.with(|o| o.borrow_mut().take()) else { return };
    stop_devices(on.devices);
    // The tap first, so nothing new is held; then what it held goes back to the app (the tap is gone, so it passes).
    let tap = with(|i| i.tap.take()).flatten();
    if let Some(t) = tap {
        unsafe {
            CGEventTapEnable(t.0, false);
            CFMachPortInvalidate(t.0);
            CFRelease(t.0);
        }
    }
    if let Some(Some(e)) = with(|i| {
        i.give_back_pending = false;
        i.held.take()
    }) {
        give_back(e);
    }
    // The run loop has no source left and returns; stopping it makes that certain. Released here, under the lock
    // `on_tap_thread` holds while it uses it.
    if let Some(rl) = TAP_LOOP.lock().unwrap_or_else(|e| e.into_inner()).take() {
        unsafe {
            CFRunLoopStop(rl.0);
            CFRelease(rl.0);
        }
    }
    TAP_ON.store(false, Ordering::Relaxed);
    WANT.store(false, Ordering::Relaxed);
    RUNNABLE.store(false, Ordering::Relaxed);
    *SHARED.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// The mouse tap on a thread of its own, created switched off; its run loop is kept (retained) in `TAP_LOOP`.
fn start_tap_thread() {
    let listen = dictation_core::env::var("DICTATION_TRACKPAD_LISTEN_ONLY").as_deref() == Ok("1");
    LISTEN.store(listen, Ordering::Relaxed);
    if listen {
        log("[trackpad] DICTATION_TRACKPAD_LISTEN_ONLY=1: the mouse tap only listens (a measurement): no click is held and nothing runs");
    }
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let spawned = std::thread::Builder::new().name("inkwire-trackpad".into()).spawn(move || unsafe {
        let port = CGEventTapCreate(HID_TAP, HEAD, if listen { LISTEN_ONLY } else { DEFAULT_TAP }, mask(), on_mouse, std::ptr::null_mut());
        if port.is_null() {
            log("[trackpad] *** CGEventTapCreate refused the mouse tap: the three-finger click cannot keep a click from the app, so it stays off ***");
            let _ = tx.send(());
            return;
        }
        CGEventTapEnable(port, false);
        let src = CFMachPortCreateRunLoopSource(std::ptr::null_mut(), port, 0);
        let rl = CFRunLoopGetCurrent();
        CFRunLoopAddSource(rl, src, kCFRunLoopCommonModes);
        CFRelease(src);
        with(|i| i.tap = Some(Ptr(port)));
        TAP_ON.store(false, Ordering::Relaxed);
        WANT.store(false, Ordering::Relaxed);
        *TAP_LOOP.lock().unwrap_or_else(|e| e.into_inner()) = Some(Ptr(CFRetain(rl) as Ref));
        let _ = tx.send(());
        CFRunLoopRun();
    });
    if spawned.is_ok() {
        let _ = rx.recv();
    }
}

/// Reads the trackpads and starts each one's callbacks. Returns the device list (retained).
fn scan() -> Ptr {
    let Ok(m) = mt() else { return Ptr(std::ptr::null_mut()) };
    let list = unsafe { (m.create_list)() };
    let n = if list.is_null() { 0 } else { unsafe { CFArrayGetCount(list) } };
    let mut pads = Vec::with_capacity(n as usize);
    let mut names = Vec::new();
    for k in 0..n {
        let dev = unsafe { CFArrayGetValueAtIndex(list, k) } as Ref;
        let (mut w, mut h) = (0i32, 0i32);
        unsafe { (m.surface)(dev, &mut w, &mut h) };
        let (w, h) = if w > 0 && h > 0 { (w as f32 / 100.0, h as f32 / 100.0) } else { (100.0, 70.0) };
        pads.push((dev as usize, w, h));
        names.push(format!("{} {w:.0}x{h:.0} mm", if unsafe { (m.builtin)(dev) } { "built-in" } else { "external" }));
        unsafe {
            (m.register)(dev, on_frame);
            let rc = (m.start)(dev, 0);
            if rc != 0 {
                let msg = format!("[trackpad] *** MTDeviceStart returned {rc} for trackpad {} ***", k + 1);
                if RECORD.load(Ordering::Relaxed) {
                    eprintln!("{msg}");
                } else {
                    log(&msg);
                }
            }
        }
    }
    let drag = three_finger_drag();
    with(|i| i.pads = pads);
    // `trackpad record` is a command, not the resident: it writes nothing to the bridge's log.
    if RECORD.load(Ordering::Relaxed) {
        return Ptr(list);
    }
    log(&format!(
        "[trackpad] reading {} trackpad(s){}{}",
        n,
        if names.is_empty() { String::new() } else { format!(": {}", names.join(", ")) },
        if drag { "; three finger drag is on: the trackpad's own button decides a press" } else { "" }
    ));
    Ptr(list)
}

fn stop_devices(list: Ptr) {
    let Ok(m) = mt() else { return };
    if list.0.is_null() {
        return;
    }
    unsafe {
        for k in 0..CFArrayGetCount(list.0) {
            let dev = CFArrayGetValueAtIndex(list.0, k) as Ref;
            (m.unregister)(dev, on_frame);
            (m.stop)(dev);
        }
        CFRelease(list.0);
    }
}

/// Reads the trackpads again (a trackpad came or went, or the Mac woke).
fn rescan(why: &str) {
    let ok = ON.with(|o| o.borrow().is_some());
    if !ok {
        return;
    }
    log(&format!("[trackpad] {why}: reading the trackpads again"));
    let old = ON.with(|o| o.borrow().as_ref().map(|on| on.devices));
    if let Some(old) = old {
        stop_devices(old);
    }
    // The devices' fingers start over; a click held meanwhile goes back to the app on the tap's thread.
    let held = with(|i| {
        i.clicks = Clicks::new(i.clicks.tuning, i.clicks.button_known);
        i.held.is_some()
    });
    if held == Some(true) {
        with(|i| i.give_back_pending = true);
        on_tap_thread(flush_pending);
    }
    let fresh = scan();
    request_arm(false);
    ON.with(|o| {
        if let Some(on) = o.borrow_mut().as_mut() {
            on.devices = fresh;
        }
    });
}

static PENDING: AtomicBool = AtomicBool::new(false);

/// One rescan `delay` s from now, however many causes arrive meanwhile.
fn rescan_soon(why: &'static str, delay: f64) {
    if PENDING.swap(true, Ordering::Relaxed) {
        return;
    }
    super::sys::add_timer_on_main(delay, move || {
        PENDING.store(false, Ordering::Relaxed);
        super::sys::on_main(move || rescan(why));
    });
}

/// IOKit notifications for multitouch devices arriving and leaving, and the wake notification: registered the first
/// time the gesture is turned on, on the main run loop, and kept for the process (they schedule nothing while it is off).
fn watch_devices() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        let port = IONotificationPortCreate(0);
        if port.is_null() {
            return log("[trackpad] *** IONotificationPortCreate failed: a trackpad connected later is read at the next wake ***");
        }
        CFRunLoopAddSource(CFRunLoopGetMain(), IONotificationPortGetRunLoopSource(port), kCFRunLoopCommonModes);
        for (ty, cb) in [(c"IOServiceFirstMatch", arrived as IoCb), (c"IOServiceTerminate", left as IoCb)] {
            let mut iter = 0u32;
            let rc = IOServiceAddMatchingNotification(port, ty.as_ptr(), IOServiceMatching(c"AppleMultitouchDevice".as_ptr()), cb, std::ptr::null_mut(), &mut iter);
            if rc == 0 {
                drain(iter); // arms the notification; the devices present now were just read
            }
        }
        super::sys::on_did_wake(|| {
            if on() {
                rescan_soon("the Mac woke", 2.0);
            }
        });
    });
}

fn drain(iter: u32) -> usize {
    let mut n = 0;
    loop {
        let o = unsafe { IOIteratorNext(iter) };
        if o == 0 {
            return n;
        }
        unsafe { IOObjectRelease(o) };
        n += 1;
    }
}

/// Whether the gesture is on (main thread).
fn on() -> bool {
    ON.with(|o| o.borrow().is_some())
}

extern "C" fn arrived(_r: Ref, iter: u32) {
    if drain(iter) > 0 && on() {
        rescan_soon("a trackpad was connected", 1.0);
    }
}

extern "C" fn left(_r: Ref, iter: u32) {
    if drain(iter) > 0 && on() {
        rescan_soon("a trackpad went away", 1.0);
    }
}

// ── `dictation trackpad record`: the owner's check ──────────────────────────

static OUT: Mutex<Option<std::io::BufWriter<std::fs::File>>> = Mutex::new(None);

fn record_line(s: &str) {
    use std::io::Write;
    if let Some(w) = OUT.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        let _ = writeln!(w, "{s}");
    }
}

/// What `trackpad watch` shows live: fingers touching now, their pressure sum, the button, the last touch.
static LIVE_FINGERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static LIVE_SUM: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static LIVE_DOWN: AtomicBool = AtomicBool::new(false);
static LIVE_CLICKS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static LIVE_LAST_TOUCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static LIVE_STARTED: AtomicBool = AtomicBool::new(false);

fn record_frame(dev: Ref, list: &[MtTouch]) {
    let touching: Vec<&MtTouch> = list.iter().filter(|t| matches!(t.state, 3 | 4)).collect();
    LIVE_FINGERS.store(touching.len(), Ordering::Relaxed);
    LIVE_SUM.store(touching.iter().map(|t| t.pressure).sum::<f32>() as u32, Ordering::Relaxed);
    if !touching.is_empty() {
        LIVE_STARTED.store(true, Ordering::Relaxed);
        LIVE_LAST_TOUCH.store(now_ms(), Ordering::Relaxed);
    }
    let (w, h) = with(|i| i.pads.iter().find(|p| p.0 == dev as usize).map(|p| (p.1, p.2))).flatten().unwrap_or((100.0, 70.0));
    let touches: Vec<String> = list
        .iter()
        .map(|t| {
            format!(
                "{{\"id\":{},\"state\":{},\"x_mm\":{:.2},\"y_mm\":{:.2},\"major\":{:.2},\"minor\":{:.2},\"total\":{:.3},\"pressure\":{:.3},\"density\":{:.3}}}",
                t.identifier,
                t.state,
                t.nx * w,
                t.ny * h,
                t.major_axis,
                t.minor_axis,
                t.total,
                t.pressure,
                t.density
            )
        })
        .collect();
    record_line(&format!("{{\"t\":{},\"frame\":{{\"pad\":{},\"touches\":[{}]}}}}", now_ms(), dev as usize, touches.join(",")));
}

fn record_mouse(ty: u32, e: Ref) {
    match ty {
        LEFT_DOWN => {
            LIVE_DOWN.store(true, Ordering::Relaxed);
            LIVE_CLICKS.fetch_add(1, Ordering::Relaxed);
        }
        LEFT_UP => LIVE_DOWN.store(false, Ordering::Relaxed),
        _ => {}
    }
    let (p, sub) = unsafe { (CGEventGetDoubleValueField(e, FIELD_PRESSURE), CGEventGetIntegerValueField(e, FIELD_SUBTYPE)) };
    let name = match ty {
        LEFT_DOWN => "down",
        LEFT_UP => "up",
        LEFT_DRAGGED => "dragged",
        PRESSURE => "pressure",
        _ => "other",
    };
    // Every other integer field the event carries (fields 0 to 199 that are not zero), for downs and ups only: what
    // tells the trackpad's own click from three finger drag's down is still being looked for.
    let mut extra = String::new();
    if ty == LEFT_DOWN || ty == LEFT_UP {
        for f in 0..200u32 {
            if f == FIELD_PRESSURE || f == FIELD_SUBTYPE || f == FIELD_USER_DATA {
                continue;
            }
            let v = unsafe { CGEventGetIntegerValueField(e, f) };
            if v != 0 {
                extra.push_str(&format!(",\"f{f}\":{v}"));
            }
        }
    }
    record_line(&format!("{{\"t\":{},\"mouse\":{{\"type\":\"{name}\",\"pressure\":{p:.3},\"subtype\":{sub}{extra}}}}}", now_ms()));
}

extern "C-unwind" fn on_mouse_listen(_proxy: Ref, ty: u32, event: Ref, _user: Ref) -> Ref {
    let _guard = AbortOnUnwind;
    if ty == LEFT_DOWN || ty == LEFT_UP || ty == LEFT_DRAGGED || ty == PRESSURE {
        record_mouse(ty, event);
        // What the gesture would have done, beside the raw events.
        let t = now_ms();
        let v = with(|i| match ty {
            LEFT_DOWN => format!("{:?}", i.clicks.mouse_down(t)),
            LEFT_UP => format!("{:?}", i.clicks.mouse_up(t)),
            _ => String::new(),
        })
        .unwrap_or_default();
        if !v.is_empty() {
            record_line(&format!("{{\"t\":{t},\"verdict\":\"{v}\"}}"));
        }
    }
    event
}

/// `dictation trackpad record --out FILE [--seconds N]`: every touch frame, the trackpad's button
/// and the left mouse events (listen-only: nothing is kept from any app), with what the gesture
/// would decide, as JSON lines. Touch positions and sizes only: no keys, no window, no text.
/// `dictation trackpad watch --expect CASE --out FILE`: the same recording of one asked-for gesture
/// (dictation-core's `CHECK_CASES`), showing the fingers, their pressure and the click live, stopping by itself
/// once the gesture is over, then printing `RESULT PASS|FAIL|NOT-SEEN <what it saw>` (exit 0, 1, 2).
/// `dictation trackpad status`: the framework, the trackpads, three finger drag. Exit 0, 64 usage,
/// 69 when the framework cannot be used.
pub fn cli(args: &[String]) -> i32 {
    let verb = args.first().map(String::as_str).unwrap_or("");
    let opt = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    match verb {
        "status" => {
            let m = match mt() {
                Ok(m) => m,
                Err(why) => {
                    println!("{{\"framework\":false,\"why\":{why:?}}}");
                    return 69;
                }
            };
            let list = unsafe { (m.create_list)() };
            let n = if list.is_null() { 0 } else { unsafe { CFArrayGetCount(list) } };
            let mut pads = Vec::new();
            for k in 0..n {
                let dev = unsafe { CFArrayGetValueAtIndex(list, k) } as Ref;
                let (mut w, mut h) = (0i32, 0i32);
                unsafe { (m.surface)(dev, &mut w, &mut h) };
                pads.push(format!("{{\"built_in\":{},\"width_mm\":{:.1},\"height_mm\":{:.1}}}", unsafe { (m.builtin)(dev) }, w as f32 / 100.0, h as f32 / 100.0));
            }
            if !list.is_null() {
                unsafe { CFRelease(list) };
            }
            println!("{{\"framework\":true,\"press_from\":\"pressure\",\"three_finger_drag\":{},\"trackpads\":[{}]}}", three_finger_drag(), pads.join(","));
            0
        }
        "record" | "watch" => {
            let watch = verb == "watch";
            let case = opt("--expect").unwrap_or_default();
            let Some(out) = opt("--out") else {
                eprintln!("usage: dictation trackpad record --out FILE [--seconds N] | watch --expect CASE --out FILE [--seconds N]");
                return 64;
            };
            let fire = match dictation_core::trackpad::CHECK_CASES.iter().find(|c| c.0 == case) {
                Some(c) => c.2,
                None if watch => {
                    eprintln!("watch --expect is one of {}", dictation_core::trackpad::CHECK_CASES.map(|c| c.0).join(", "));
                    return 64;
                }
                None => false,
            };
            let secs: f64 = opt("--seconds").and_then(|s| s.parse().ok()).unwrap_or(if watch { 20.0 } else { 90.0 });
            let result = opt("--result");
            // The verdict goes to --result (one line, `PASS|FAIL|NOT-SEEN<TAB>what`) as well as stdout: the framework
            // prints its own lines to stdout, so a script reads the file, never the output.
            let verdict = |text: &str| -> i32 {
                match dictation_core::trackpad::check(text, &case) {
                    Ok(c) => {
                        let v = c.verdict(fire);
                        println!("RESULT {v} {}", c.what);
                        if let Some(r) = &result {
                            if let Err(e) = std::fs::write(r, format!("{v}\t{}\n", c.what)) {
                                eprintln!("{r}: {e}");
                                return 73;
                            }
                        }
                        match v {
                            "PASS" => 0,
                            "FAIL" => 1,
                            _ => 2,
                        }
                    }
                    Err(e) => {
                        eprintln!("{out}: {e}");
                        65
                    }
                }
            };
            // --replay FILE (tests of the person's check): the recording stands in for the trackpad.
            if let (true, Some(rec)) = (watch, opt("--replay")) {
                let text = match std::fs::read_to_string(&rec) {
                    Ok(t) => t,
                    Err(e) => {
                        eprintln!("{rec}: {e}");
                        return 66;
                    }
                };
                if let Err(e) = std::fs::write(&out, &text) {
                    eprintln!("{out}: {e}");
                    return 73;
                }
                return verdict(&text);
            }
            if let Err(why) = mt() {
                eprintln!("{why}");
                return 69;
            }
            let file = match std::fs::File::create(&out) {
                Ok(f) => f,
                Err(e) => {
                    eprintln!("{out}: {e}");
                    return 73;
                }
            };
            *OUT.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::io::BufWriter::new(file));
            let drag = three_finger_drag();
            *SHARED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Inner { clicks: Clicks::new(Tuning::default(), true), pads: Vec::new(), held: None, give_back_pending: false, tap: None });
            record_line(&format!("{{\"t\":0,\"start\":{{\"three_finger_drag\":{drag}}}}}"));
            RECORD.store(true, Ordering::Relaxed);
            let list = scan();
            let port = unsafe { CGEventTapCreate(1 /* session */, HEAD, LISTEN_ONLY, mask(), on_mouse_listen, std::ptr::null_mut()) };
            if port.is_null() {
                eprintln!("note: no listen-only mouse tap (the mouse events are missing from the recording)");
            } else {
                unsafe {
                    let src = CFMachPortCreateRunLoopSource(std::ptr::null_mut(), port, 0);
                    CFRunLoopAddSource(CFRunLoopGetCurrent(), src, kCFRunLoopCommonModes);
                    CFRelease(src);
                }
            }
            if watch {
                // Live: the fingers, their pressure and the click, until the gesture is over (nothing has touched
                // for 0.7 s after something did, and no click is held) or the time is up.
                use std::io::Write;
                let start = now_ms();
                loop {
                    unsafe { objc2_core_foundation::CFRunLoop::run_in_mode(objc2_core_foundation::kCFRunLoopDefaultMode, 0.1, false) };
                    let (n, sum, down, clicks) = (LIVE_FINGERS.load(Ordering::Relaxed), LIVE_SUM.load(Ordering::Relaxed), LIVE_DOWN.load(Ordering::Relaxed), LIVE_CLICKS.load(Ordering::Relaxed));
                    eprint!("\r    fingers {n}   pressure {sum:>4}   click {}   clicks so far {clicks}      ", if down { "DOWN" } else { "up  " });
                    let _ = std::io::stderr().flush();
                    let quiet = LIVE_STARTED.load(Ordering::Relaxed) && n == 0 && !down && now_ms().saturating_sub(LIVE_LAST_TOUCH.load(Ordering::Relaxed)) >= 700;
                    if quiet || now_ms().saturating_sub(start) as f64 >= secs * 1000.0 {
                        break;
                    }
                }
                eprintln!();
            } else {
                eprintln!("recording the trackpad for {secs:.0} s into {out} (touch positions, the click and mouse events only)");
                unsafe { objc2_core_foundation::CFRunLoop::run_in_mode(objc2_core_foundation::kCFRunLoopDefaultMode, secs, false) };
            }
            RECORD.store(false, Ordering::Relaxed);
            stop_devices(list);
            if let Some(mut w) = OUT.lock().unwrap_or_else(|e| e.into_inner()).take() {
                use std::io::Write;
                let _ = w.flush();
            }
            if !watch {
                eprintln!("done: {out}");
                return 0;
            }
            let text = std::fs::read_to_string(&out).unwrap_or_default();
            verdict(&text)
        }
        _ => {
            eprintln!("usage: dictation trackpad status | record --out FILE [--seconds N] | watch --expect CASE --out FILE [--seconds N]");
            64
        }
    }
}

// ── `--probe-trackpad`: the switch and the gesture, with no trackpad or tap touched ─────────────

/// `--probe-trackpad [FILE...]`: loads the scratch settings folder's device profiles and syncs them as the
/// resident does (in a test run the trackpad is never read), prints `profile on <what it runs>` or
/// `profile off`, then plays each recording through the gesture (dictation-core's `replay`, the format
/// `trackpad record` writes) and prints `<file> fires=N given_back=N eaten=N`, its decisions indented. Last,
/// `frames N grew_kib K`: the footprint growth over that many frames fed to one gesture state.
pub fn probe(files: &[String]) -> i32 {
    let profiles = super::devices::load_for_probe();
    sync(&profiles);
    match devices::trackpad(&profiles) {
        Some(p) => println!("profile on {}", run_name(p)),
        None => println!("profile off"),
    }
    let mut code = 0;
    for f in files {
        let text = match std::fs::read_to_string(f) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("{f}: {e}");
                code = 66;
                continue;
            }
        };
        match dictation_core::trackpad::replay(&text, None) {
            Ok(r) => {
                println!("{f} fires={} given_back={} eaten={}", r.fires, r.given_back, r.eaten);
                for l in r.lines {
                    println!("  {l}");
                }
            }
            Err(e) => {
                eprintln!("{f}: {e}");
                code = 65;
            }
        }
    }
    let fp = || super::counters::footprint(super::sys::getpid()).map(|f| f.0 / 1024).unwrap_or(0);
    let mut c = Clicks::new(Tuning::default(), true);
    let t = MtTouch { frame: 0, timestamp: 0.0, identifier: 1, state: 4, finger_id: 1, hand_id: 1, nx: 0.3, ny: 0.3, nvx: 0.0, nvy: 0.0, total: 1.0, pressure: 0.0, angle: 0.0, major_axis: 10.0, minor_axis: 8.0, ax: 0.0, ay: 0.0, avx: 0.0, avy: 0.0, unknown14: 0, unknown15: 0, density: 0.0 };
    let touches = [t, MtTouch { identifier: 2, nx: 0.45, ..t }, MtTouch { identifier: 3, nx: 0.6, ..t }];
    let before = fp();
    let n = 200_000;
    for k in 0..n {
        let m = (k % 4) as usize;
        let mut cs = [Contact { id: 0, x_mm: 0.0, y_mm: 0.0, major_mm: 0.0, touching: false, pressure: 0.0 }; 3];
        for (j, tt) in touches[..m.min(3)].iter().enumerate() {
            cs[j] = contact(tt, 156.0, 96.0);
        }
        let f = c.frame(1, &cs[..m.min(3)]);
        std::hint::black_box(f);
    }
    println!("frames {n} grew_kib {}", fp().saturating_sub(before));
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_framework_touch_reads_as_a_contact_in_millimetres() {
        let t = MtTouch { frame: 1, timestamp: 0.0, identifier: 7, state: 4, finger_id: 2, hand_id: 1, nx: 0.5, ny: 0.25, nvx: 0.0, nvy: 0.0, total: 1.0, pressure: 0.0, angle: 0.0, major_axis: 11.0, minor_axis: 9.0, ax: 0.0, ay: 0.0, avx: 0.0, avy: 0.0, unknown14: 0, unknown15: 0, density: 0.0 };
        let c = contact(&t, 156.0, 96.0);
        assert_eq!((c.id, c.x_mm, c.y_mm, c.major_mm, c.touching), (7, 78.0, 24.0, 11.0, true));
        for (state, touching) in [(0, false), (1, false), (2, false), (3, true), (4, true), (5, false), (6, false), (7, false)] {
            assert_eq!(contact(&MtTouch { state, ..t }, 156.0, 96.0).touching, touching, "state {state}");
        }
    }

    #[test]
    fn the_touch_record_has_the_frameworks_offsets() {
        let t = std::mem::MaybeUninit::<MtTouch>::uninit();
        let base = t.as_ptr() as usize;
        // SAFETY: field addresses only, never read.
        let off = |p: *const u8| p as usize - base;
        unsafe {
            let p = t.as_ptr();
            assert_eq!(off(std::ptr::addr_of!((*p).timestamp).cast()), 8);
            assert_eq!(off(std::ptr::addr_of!((*p).state).cast()), 20);
            assert_eq!(off(std::ptr::addr_of!((*p).nx).cast()), 32);
            assert_eq!(off(std::ptr::addr_of!((*p).pressure).cast()), 52);
            assert_eq!(off(std::ptr::addr_of!((*p).major_axis).cast()), 60);
            assert_eq!(off(std::ptr::addr_of!((*p).density).cast()), 92);
        }
    }
}
