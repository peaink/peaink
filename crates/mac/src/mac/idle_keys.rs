//! The idle style keys (2026-11-29, the owner: "options 1, 2, 3, 4, 5, 6, and 0 only work when the
//! spectrometer is showing"): ⌃⌥1–9 and ⌃⌥0 pick the next dictation's polish style while no
//! dictation records, as ⌥1–9 and ⌥0 do during one.
//!
//! WHY ⌃⌥ AND CARBON. Plain ⌥digit cannot be global on the Mac: it types ¡™£¢∞§¶ºª, so taking it
//! at idle would break typing. ⌃⌥ + digit is nearly free on macOS (on the developers' Macs the ⌃⌥
//! family claims only C and S, and Karabiner, Ghostty's config and hotkeys.toml use no ⌃⌥digit,
//! read 2026-11-29). RegisterEventHotKey needs no Accessibility and no event tap, and costs no
//! wakeup at idle: the window server matches the chord and the app's own event loop delivers it.
//! The firewall tap never takes a key with Control held (dictation-core's `quick_key`), so during a
//! recording ⌃⌥digit reaches these hot keys too and picks the same way.
//!
//! WHEN. Registered while ChatGPT dictation is live and the switch is on: the pill state's
//! `idle_keys` (default on; the pill menu's "⌃⌥1–9 at idle" item toggles it). A scratch copy
//! registers them only with `DICTATION_IDLE_STYLE_KEYS=1` (as hotkeys.toml's chords: the live bridge
//! holds the real ones). A chord another app holds fails to register; it is logged and the menus
//! then show no ⌃⌥ number for it.
//!
//! Own Carbon handler, own signature: hotkeys.rs's handler passes any other signature on
//! (eventNotHandledErr), and so does this one.

use super::counters::log;
use dictation_core::polish_styles::Quick;
use std::cell::RefCell;
use std::ffi::c_void;

const SIGNATURE: u32 = 0x4957_534B; // 'IWSK'
/// ANSI key codes of 0-9 (kVK_ANSI_0 ... kVK_ANSI_9).
pub const DIGIT_KEYS: [u32; 10] = [29, 18, 19, 20, 21, 23, 22, 26, 28, 25];
/// Carbon's controlKey | optionKey.
const CONTROL_OPTION: u32 = 0x1000 | 0x0800;
pub const ENV: &str = "DICTATION_IDLE_STYLE_KEYS";

#[repr(C)]
struct EventTypeSpec {
    class: u32,
    kind: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct EventHotKeyId {
    signature: u32,
    id: u32,
}

type Handler = extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32;

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    fn GetApplicationEventTarget() -> *mut c_void;
    fn GetEventDispatcherTarget() -> *mut c_void;
    fn InstallEventHandler(target: *mut c_void, handler: Handler, n: u32, list: *const EventTypeSpec, user: *mut c_void, out: *mut *mut c_void) -> i32;
    fn GetEventParameter(event: *mut c_void, name: u32, ty: u32, out_type: *mut u32, size: usize, out_size: *mut usize, data: *mut c_void) -> i32;
    fn RegisterEventHotKey(code: u32, mods: u32, id: EventHotKeyId, target: *mut c_void, options: u32, out: *mut *mut c_void) -> i32;
    fn UnregisterEventHotKey(r: *mut c_void) -> i32;
}

const K_EVENT_CLASS_KEYBOARD: u32 = 0x6B65_7962; // 'keyb'
const K_EVENT_HOT_KEY_PRESSED: u32 = 5;
const K_EVENT_PARAM_DIRECT_OBJECT: u32 = 0x2D2D_2D2D; // '----'
const TYPE_EVENT_HOT_KEY_ID: u32 = 0x686B_6964; // 'hkid'
const EVENT_NOT_HANDLED_ERR: i32 = -9874;

#[derive(Default)]
struct Keys {
    handler: bool,
    /// (digit, EventHotKeyRef) for each chord registered.
    refs: Vec<(u8, usize)>,
}

thread_local! {
    static KEYS: RefCell<Keys> = RefCell::new(Keys::default());
}

extern "C" fn on_hot_key(_call: *mut c_void, event: *mut c_void, _user: *mut c_void) -> i32 {
    let mut hk = EventHotKeyId::default();
    // SAFETY: Carbon hands a hot-key event; the parameter is an EventHotKeyID of that size.
    let st = unsafe { GetEventParameter(event, K_EVENT_PARAM_DIRECT_OBJECT, TYPE_EVENT_HOT_KEY_ID, std::ptr::null_mut(), std::mem::size_of::<EventHotKeyId>(), std::ptr::null_mut(), (&mut hk as *mut EventHotKeyId).cast()) };
    if st != 0 || hk.signature != SIGNATURE || hk.id > 9 {
        return EVENT_NOT_HANDLED_ERR;
    }
    super::dictation::on_style_key(Quick::Pick(hk.id as u8));
    0
}

/// Whether this process may hold the chords: the real bridge always, a scratch copy only with
/// `DICTATION_IDLE_STYLE_KEYS=1`.
fn allowed() -> bool {
    !super::cues::scratch() || dictation_core::env::var(ENV).as_deref() == Ok("1")
}

/// Registers the chords when they should be held (dictation live, the switch on, allowed) and
/// unregisters them when not. Main thread; cheap when nothing changes.
pub fn sync() {
    let want = allowed() && crate::pill_model::idle_keys_on() && super::tap::GPT_LIVE.load(std::sync::atomic::Ordering::Relaxed);
    let before = any();
    set(want);
    if any() != before {
        // The idle strip's hint and the menus name the chords only while they are held.
        super::pill::styles_changed();
    }
}

/// For probes: holds or drops the chords regardless of the switches; returns how many are held.
pub fn set(want: bool) -> usize {
    KEYS.with(|cell| {
        let k = &mut *cell.borrow_mut();
        if want == !k.refs.is_empty() {
            return k.refs.len();
        }
        if !want {
            for (_, r) in k.refs.drain(..) {
                // SAFETY: a ref RegisterEventHotKey returned, unregistered once.
                unsafe { UnregisterEventHotKey(r as *mut c_void) };
            }
            log("[polish] idle style keys ⌃⌥0-9 released");
            return 0;
        }
        if !k.handler {
            let spec = EventTypeSpec { class: K_EVENT_CLASS_KEYBOARD, kind: K_EVENT_HOT_KEY_PRESSED };
            // SAFETY: main thread; the handler is a plain function for the process's life.
            let st = unsafe { InstallEventHandler(GetApplicationEventTarget(), on_hot_key, 1, &spec, std::ptr::null_mut(), std::ptr::null_mut()) };
            if st != 0 {
                log(&format!("[polish] *** idle style keys: InstallEventHandler failed ({st}) ***"));
                return 0;
            }
            k.handler = true;
        }
        let mut failed = Vec::new();
        for (d, &code) in DIGIT_KEYS.iter().enumerate() {
            let mut out: *mut c_void = std::ptr::null_mut();
            // SAFETY: main thread; `out` receives the EventHotKeyRef.
            let st = unsafe { RegisterEventHotKey(code, CONTROL_OPTION, EventHotKeyId { signature: SIGNATURE, id: d as u32 }, GetEventDispatcherTarget(), 0, &mut out) };
            if st == 0 && !out.is_null() {
                k.refs.push((d as u8, out as usize));
            } else {
                failed.push(format!("⌃⌥{d} ({st})"));
            }
        }
        log(&format!("[polish] idle style keys: {} of 10 held{}", k.refs.len(), if failed.is_empty() { String::new() } else { format!("; taken: {}", failed.join(", ")) }));
        k.refs.len()
    })
}

/// Whether ⌃⌥`digit` is held by this process now (the menus show it only then).
pub fn holds(digit: u8) -> bool {
    KEYS.with(|cell| cell.borrow().refs.iter().any(|(d, _)| *d == digit))
}

/// Whether any of the chords is held.
pub fn any() -> bool {
    KEYS.with(|cell| !cell.borrow().refs.is_empty())
}
