//! Device profiles on the Mac (item 474; the owner's decisions of 2026-12-11; the rules are dictation-core's
//! `devices`): a catalogued USB device's button runs a named dictation action (`dictation::act`), never a fake key.
//!
//! - **Exclusive or nothing.** The app opens a profile's device with `kIOHIDOptionsTypeSeizeDevice` ("This will
//!   prevent the system and other clients from receiving events from the device", IOHIDKeys.h), so the button's
//!   original key (the DJI receiver's Volume Up) never reaches macOS. It never falls back to a shared open: a
//!   shared open would let the volume move, and while another program holds the device (Karabiner-Elements' device
//!   grab, which turns the button into F13) both would act on one press. A refused open is logged with its reason
//!   (held by another program, or no Input Monitoring grant), and the other program's mapping keeps working.
//! - **No idle cost.** With no enabled profile there is no HID manager at all. With one, the manager only matches
//!   the profiles' vendor and product ids (an in-kernel notification), and a device is opened in the matching
//!   callback, when it is connected, and closed when it goes or its profile is turned off.
//! - **Tests never touch a real device.** In a test run (`DICTATION_TEST_NO_LIVE_DIRS`, every Mac suite's scratch)
//!   no catalogued device is ever opened, so a scratch copy cannot seize the receiver a maintainer's Karabiner holds;
//!   the suites use a made-up vendor id instead.
//!
//! Everything here runs on the main thread: the manager is scheduled on the main run loop, and `act` is the
//! dictation engine's, which lives there.

use super::counters::log;
use crate::option_tap::Side;
use dictation_core::devices::{self, Action, Buttons, Profile};
use dictation_core::layers::{self, Kind};
use objc2_core_foundation::CFString;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::ffi::c_void;

type Ref = *mut c_void;
type MatchCb = extern "C" fn(ctx: Ref, result: i32, sender: Ref, device: Ref);
type ValueCb = extern "C" fn(ctx: Ref, result: i32, sender: Ref, value: Ref);

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFRunLoopCommonModes: *const c_void;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
    static kCFTypeArrayCallBacks: c_void;
    fn CFRunLoopGetMain() -> Ref;
    fn CFDictionaryCreateMutable(alloc: *const c_void, cap: isize, keys: *const c_void, values: *const c_void) -> Ref;
    fn CFDictionarySetValue(d: Ref, key: *const c_void, value: *const c_void);
    fn CFNumberCreate(alloc: *const c_void, ty: isize, value: *const c_void) -> Ref;
    fn CFNumberGetValue(n: *const c_void, ty: isize, out: *mut c_void) -> u8;
    fn CFArrayCreate(alloc: *const c_void, values: *const *const c_void, n: isize, cb: *const c_void) -> Ref;
    fn CFGetTypeID(v: *const c_void) -> usize;
    fn CFNumberGetTypeID() -> usize;
    fn CFRetain(p: *const c_void) -> *const c_void;
    fn CFRelease(p: *const c_void);
}

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOHIDManagerCreate(alloc: *const c_void, options: u32) -> Ref;
    fn IOHIDManagerSetDeviceMatchingMultiple(m: Ref, multiple: *const c_void);
    fn IOHIDManagerRegisterDeviceMatchingCallback(m: Ref, cb: Option<MatchCb>, ctx: Ref);
    fn IOHIDManagerRegisterDeviceRemovalCallback(m: Ref, cb: Option<MatchCb>, ctx: Ref);
    fn IOHIDManagerScheduleWithRunLoop(m: Ref, rl: Ref, mode: *const c_void);
    fn IOHIDManagerUnscheduleFromRunLoop(m: Ref, rl: Ref, mode: *const c_void);
    fn IOHIDDeviceOpen(d: Ref, options: u32) -> i32;
    fn IOHIDDeviceClose(d: Ref, options: u32) -> i32;
    fn IOHIDDeviceGetProperty(d: Ref, key: *const c_void) -> *const c_void;
    fn IOHIDDeviceRegisterInputValueCallback(d: Ref, cb: Option<ValueCb>, ctx: Ref);
    fn IOHIDValueGetElement(v: Ref) -> Ref;
    fn IOHIDValueGetIntegerValue(v: Ref) -> isize;
    fn IOHIDElementGetUsagePage(e: Ref) -> u32;
    fn IOHIDElementGetUsage(e: Ref) -> u32;
}

const K_CF_NUMBER_SINT32: isize = 3;
/// kIOHIDOptionsTypeSeizeDevice (IOHIDKeys.h).
const SEIZE: u32 = 0x01;
/// kIOReturnExclusiveAccess: another client holds the device exclusively.
const EXCLUSIVE: i32 = 0xE000_02C5_u32 as i32;
/// kIOReturnNotPermitted: TCC has no Input Monitoring grant for this process.
const NOT_PERMITTED: i32 = 0xE000_02E2_u32 as i32;

/// One opened device: its IOHIDDevice (retained), its buttons, and a name for the log.
struct Opened {
    dev: Ref,
    /// An IOHIDDevice this module opened and retained (false: the probe's stand-in key, never dereferenced).
    real: bool,
    buttons: Buttons,
    label: String,
}

struct State {
    /// The HID manager (None in the probe, which never registers one for its attached test devices).
    mgr: Option<Ref>,
    wanted: BTreeSet<(u16, u16)>,
    profiles: Vec<Profile>,
    open: Vec<Opened>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    /// The last profile list that loaded (a broken edit keeps it).
    static GOOD: RefCell<Option<Vec<Profile>>> = const { RefCell::new(None) };
}

/// A test run: the binary is under a suite's scratch folders (tool/lib/test-scratch.sh).
fn test_run() -> bool {
    dictation_core::env::var("DICTATION_TEST_NO_LIVE_DIRS").is_ok_and(|v| !v.is_empty())
}

/// The catalog's devices (never opened in a test run).
fn catalog_devices() -> BTreeSet<(u16, u16)> {
    devices::parse(layers::builtin::DEVICES).map(|p| p.iter().map(|p| (p.vendor, p.product)).collect()).unwrap_or_default()
}

/// The settings folder's profiles, for `--probe-trackpad` (the resident's own reader).
pub fn load_for_probe() -> Vec<Profile> {
    load().unwrap_or_default()
}

/// The profiles of the settings folder, merged over the catalog; a problem keeps the last good list.
fn load() -> Option<Vec<Profile>> {
    let r = crate::config::resolved(Kind::Devices);
    let res = layers::load(&r).map_err(|p| p.to_string()).and_then(|m| devices::parse(&m.text).map_err(|e| layers::parser_problem(&m, &e).to_string()));
    match res {
        Ok(p) => {
            GOOD.with(|g| *g.borrow_mut() = Some(p.clone()));
            Some(p)
        }
        Err(e) => {
            let kept = GOOD.with(|g| g.borrow().clone());
            log(&format!("[devices] *** {e} -- {} ***", if kept.is_some() { "keeping the device profiles in force" } else { "no device profile is used until it is fixed" }));
            kept
        }
    }
}

/// The devices this run may open: the enabled profiles' (never a catalogued one in a test run).
fn wanted_of(profiles: &[Profile]) -> BTreeSet<(u16, u16)> {
    let mut w = devices::wanted(profiles);
    if test_run() {
        let cat = catalog_devices();
        w.retain(|d| !cat.contains(d));
    }
    w
}

/// Reads the profiles and brings the HID manager in line (at the start and after every settings reload; the main
/// thread). Unchanged devices keep their open; a remapped action takes effect at once.
pub fn sync() {
    let Some(profiles) = load() else { return };
    super::trackpad::sync(&profiles);
    let wanted = wanted_of(&profiles);
    let same = STATE.with(|s| s.borrow().as_ref().is_some_and(|st| st.wanted == wanted));
    if same {
        // The same devices: only the profiles (an action, a usage) may have changed.
        STATE.with(|s| {
            if let Some(st) = s.borrow_mut().as_mut() {
                for o in &mut st.open {
                    let (v, p) = o.buttons.device();
                    if let Some(b) = Buttons::for_device(&profiles, v, p) {
                        o.buttons = b;
                    }
                }
                st.profiles = profiles;
            }
        });
        return;
    }
    stop();
    if wanted.is_empty() {
        if test_run() && !devices::wanted(&profiles).is_empty() {
            log("[devices] test run: catalogued devices are never opened (DICTATION_TEST_NO_LIVE_DIRS)");
        }
        return log("[devices] no enabled device profile: no HID manager");
    }
    let Some(mgr) = (unsafe { manager_for(&wanted) }) else {
        return log("[devices] *** IOHIDManagerCreate failed: device profiles are off ***");
    };
    let list = wanted.iter().map(|(v, p)| format!("0x{v:04X}:0x{p:04X}")).collect::<Vec<_>>().join(", ");
    STATE.with(|s| *s.borrow_mut() = Some(State { mgr: Some(mgr), wanted, profiles, open: Vec::new() }));
    // Scheduled after the state is in place: the matching callback of a device already connected comes from the run loop.
    unsafe { IOHIDManagerScheduleWithRunLoop(mgr, CFRunLoopGetMain(), kCFRunLoopCommonModes) };
    log(&format!("[devices] watching for {list} (opened exclusively when connected)"));
}

/// Closes every opened device and drops the manager.
fn stop() {
    let Some(st) = STATE.with(|s| s.borrow_mut().take()) else { return };
    for o in st.open {
        unsafe { close(&o) };
        log(&format!("[devices] {} closed (its profile is off)", o.label));
    }
    if let Some(m) = st.mgr {
        unsafe {
            IOHIDManagerRegisterDeviceMatchingCallback(m, None, std::ptr::null_mut());
            IOHIDManagerRegisterDeviceRemovalCallback(m, None, std::ptr::null_mut());
            IOHIDManagerUnscheduleFromRunLoop(m, CFRunLoopGetMain(), kCFRunLoopCommonModes);
            CFRelease(m);
        }
    }
}

/// # Safety
/// `o.dev` must be the retained device this module opened.
unsafe fn close(o: &Opened) {
    if o.real {
        IOHIDDeviceRegisterInputValueCallback(o.dev, None, std::ptr::null_mut());
        IOHIDDeviceClose(o.dev, 0);
        CFRelease(o.dev);
    }
}

/// A manager matching exactly these vendor and product ids, its callbacks registered (not scheduled yet).
///
/// # Safety
/// Main thread.
unsafe fn manager_for(wanted: &BTreeSet<(u16, u16)>) -> Option<Ref> {
    let m = IOHIDManagerCreate(std::ptr::null(), 0);
    if m.is_null() {
        return None;
    }
    let (vk, pk) = (CFString::from_static_str("VendorID"), CFString::from_static_str("ProductID"));
    let mut dicts: Vec<*const c_void> = Vec::new();
    for (v, p) in wanted {
        let d = CFDictionaryCreateMutable(std::ptr::null(), 2, (&raw const kCFTypeDictionaryKeyCallBacks).cast(), (&raw const kCFTypeDictionaryValueCallBacks).cast());
        for (key, n) in [(&vk, *v as i32), (&pk, *p as i32)] {
            let num = CFNumberCreate(std::ptr::null(), K_CF_NUMBER_SINT32, (&raw const n).cast());
            CFDictionarySetValue(d, (&**key as *const CFString).cast(), num);
            CFRelease(num);
        }
        dicts.push(d);
    }
    let arr = CFArrayCreate(std::ptr::null(), dicts.as_ptr(), dicts.len() as isize, (&raw const kCFTypeArrayCallBacks).cast());
    IOHIDManagerSetDeviceMatchingMultiple(m, arr);
    CFRelease(arr);
    for d in dicts {
        CFRelease(d);
    }
    IOHIDManagerRegisterDeviceMatchingCallback(m, Some(matched), std::ptr::null_mut());
    IOHIDManagerRegisterDeviceRemovalCallback(m, Some(removed), std::ptr::null_mut());
    Some(m)
}

/// # Safety
/// `dev` must be a live IOHIDDevice.
unsafe fn id_property(dev: Ref, key: &'static str) -> Option<u16> {
    let k = CFString::from_static_str(key);
    let v = IOHIDDeviceGetProperty(dev, (&*k as *const CFString).cast());
    if v.is_null() || CFGetTypeID(v) != CFNumberGetTypeID() {
        return None;
    }
    let mut n: i32 = 0;
    (CFNumberGetValue(v, K_CF_NUMBER_SINT32, (&raw mut n).cast()) != 0).then_some(n).and_then(|n| u16::try_from(n).ok())
}

extern "C" fn matched(_ctx: Ref, _result: i32, _sender: Ref, dev: Ref) {
    let (Some(v), Some(p)) = (unsafe { id_property(dev, "VendorID") }, unsafe { id_property(dev, "ProductID") }) else { return };
    admit(dev, true, v, p, || unsafe { IOHIDDeviceOpen(dev, SEIZE) });
}

/// A device of `vendor:product` connected: opened exclusively when an enabled profile names it, else left alone.
/// `open` opens it (IOHIDDeviceOpen with the seize option; the probe's stand-in returns 0, `real` false). Returns
/// what was done.
fn admit(dev: Ref, real: bool, vendor: u16, product: u16, open: impl FnOnce() -> i32) -> &'static str {
    let plan = STATE.with(|s| {
        let s = s.borrow();
        let st = s.as_ref()?;
        if !st.wanted.contains(&(vendor, product)) || st.open.iter().any(|o| o.dev == dev) {
            return None;
        }
        let b = Buttons::for_device(&st.profiles, vendor, product)?;
        let name = st.profiles.iter().find(|x| x.enabled && x.vendor == vendor && x.product == product).map(|x| x.id.clone()).unwrap_or_default();
        Some((b, format!("{name} (0x{vendor:04X}:0x{product:04X})")))
    });
    let Some((buttons, label)) = plan else { return "ignored" };
    let rc = open();
    if rc != 0 {
        let why = match rc {
            EXCLUSIVE => "another program holds it exclusively (Karabiner-Elements' device grab, for example): left to that program, whose own mapping keeps working; quit it or remove its grab of this device to let the app read the button".to_string(),
            NOT_PERMITTED => "this app has no Input Monitoring grant (System Settings > Privacy & Security > Input Monitoring)".to_string(),
            other => format!("IOHIDDeviceOpen returned 0x{:08X}", other as u32),
        };
        log(&format!("[devices] *** {label} connected but not opened: {why}. Never opened shared, so its original key still does what it did ***"));
        return "refused";
    }
    if real {
        unsafe {
            CFRetain(dev);
            IOHIDDeviceRegisterInputValueCallback(dev, Some(value), dev);
        }
    }
    let actions: Vec<&str> = STATE.with(|s| s.borrow().as_ref().map(|st| st.profiles.iter().filter(|x| x.enabled && x.vendor == vendor && x.product == product).map(|x| x.action.name()).collect()).unwrap_or_default());
    log(&format!("[devices] {label} connected: opened exclusively; its button runs {}", actions.join(", ")));
    STATE.with(|s| {
        if let Some(st) = s.borrow_mut().as_mut() {
            st.open.push(Opened { dev, real, buttons, label });
        }
    });
    "opened"
}

extern "C" fn removed(_ctx: Ref, _result: i32, _sender: Ref, dev: Ref) {
    let gone = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let st = s.as_mut()?;
        let i = st.open.iter().position(|o| o.dev == dev)?;
        Some(st.open.remove(i))
    });
    if let Some(o) = gone {
        // The device is gone: release our reference (closing it would only fail).
        if o.real {
            unsafe {
                IOHIDDeviceRegisterInputValueCallback(o.dev, None, std::ptr::null_mut());
                CFRelease(o.dev);
            }
        }
        log(&format!("[devices] {} disconnected", o.label));
    }
}

extern "C" fn value(ctx: Ref, _result: i32, _sender: Ref, v: Ref) {
    let (page, usage, val) = unsafe {
        let e = IOHIDValueGetElement(v);
        (IOHIDElementGetUsagePage(e), IOHIDElementGetUsage(e), IOHIDValueGetIntegerValue(v) as i64)
    };
    if let Some(action) = dispatch(ctx, page, usage, val) {
        super::dictation::act(action, Side::Left);
    }
}

/// One HID value from the opened device `dev`: the action of a press of a bound button, else None. Allocates
/// nothing but the press's log line.
fn dispatch(dev: Ref, page: u32, usage: u32, val: i64) -> Option<Action> {
    let (page, usage) = (u16::try_from(page).ok()?, u16::try_from(usage).ok()?);
    let hit = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let o = s.as_mut()?.open.iter_mut().find(|o| o.dev == dev)?;
        o.buttons.hid(page, usage, val).map(|a| (a, o.label.clone()))
    });
    let (action, label) = hit?;
    log(&format!("[devices] {label}: press -> {}", action.name()));
    Some(action)
}

/// `--probe-devices`: the adapter without a real device (tool/test-device-profiles.sh). Loads the profiles and
/// registers the manager as the resident does (sync), then reads commands from stdin:
///   attach VID PID                 a device connects (the open stands in: no IOKit open)
///   value VID PID PAGE USAGE V     one HID value from it; prints `action <name>` for a press
///   many N VID PID PAGE USAGE      N values alternating down and up; prints `actions <count> grew_kib <n>`
///   footprint                      prints `footprint_kib <n>`
/// and prints `manager none|registered wanted=<list>` first, with the footprint before and after the sync.
pub fn probe() -> i32 {
    use std::io::BufRead;
    let fp = || super::counters::footprint(super::sys::getpid()).map(|f| f.0 / 1024).unwrap_or(0);
    let before = fp();
    sync();
    let after = fp();
    let (registered, wanted) = STATE.with(|s| s.borrow().as_ref().map(|st| (st.mgr.is_some(), st.wanted.iter().map(|(v, p)| format!("{v:04x}:{p:04x}")).collect::<Vec<_>>().join(","))).unwrap_or_default());
    println!("manager {} wanted={wanted} sync_grew_kib={}", if registered { "registered" } else { "none" }, after.saturating_sub(before));
    // Attached test devices stand in for IOHIDDevices: small distinct non-null keys, never dereferenced (`real` false).
    let key = |v: u16, p: u16| ((v as usize ^ p as usize) % 0xF00 + 0x10) as Ref;
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        let w: Vec<&str> = line.split_whitespace().collect();
        let n = |i: usize| w.get(i).and_then(|s| if let Some(h) = s.strip_prefix("0x") { u64::from_str_radix(h, 16).ok() } else { s.parse().ok() });
        match w.first().copied() {
            Some("attach") => {
                let (Some(v), Some(p)) = (n(1), n(2)) else { continue };
                let (v, p) = (v as u16, p as u16);
                println!("attach {}", admit(key(v, p), false, v, p, || 0));
            }
            Some("value") => {
                let (Some(v), Some(p), Some(pg), Some(u), Some(x)) = (n(1), n(2), n(3), n(4), n(5)) else { continue };
                match dispatch(key(v as u16, p as u16), pg as u32, u as u32, x as i64) {
                    Some(a) => println!("action {}", a.name()),
                    None => println!("none"),
                }
            }
            Some("many") => {
                let (Some(count), Some(v), Some(p), Some(pg), Some(u)) = (n(1), n(2), n(3), n(4), n(5)) else { continue };
                let k = key(v as u16, p as u16);
                let start = fp();
                let mut acts = 0;
                for i in 0..count {
                    acts += dispatch(k, pg as u32, u as u32, (i % 2 == 0) as i64).is_some() as u32;
                }
                println!("actions {acts} grew_kib {}", fp().saturating_sub(start));
            }
            Some("footprint") => println!("footprint_kib {}", fp()),
            _ => {}
        }
    }
    stop();
    0
}
