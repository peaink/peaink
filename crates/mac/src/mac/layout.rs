//! The current keyboard layout (SnippetRecognizer.swift KeyboardLayoutCache): the UCKeyboardLayout
//! bytes and whether an input method (Pinyin, not a plain layout) is selected, read with the Text
//! Input Sources API when the input source changes, never per key. `translate` turns a keycode
//! into the character it types (UCKeyTranslate, no dead keys).

use objc2_core_foundation::{CFData, CFString};
use std::ffi::c_void;
use std::sync::RwLock;

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    fn TISCopyCurrentKeyboardInputSource() -> *mut c_void;
    fn TISCopyCurrentKeyboardLayoutInputSource() -> *mut c_void;
    fn TISGetInputSourceProperty(src: *mut c_void, key: *const c_void) -> *const c_void;
    static kTISPropertyInputSourceType: *const c_void;
    static kTISPropertyInputSourceID: *const c_void;
    static kTISPropertyUnicodeKeyLayoutData: *const c_void;
    static kTISTypeKeyboardLayout: *const c_void;
    fn LMGetKbdType() -> u8;
    fn UCKeyTranslate(layout: *const c_void, code: u16, action: u16, mods: u32, kbd: u32, opts: u32, dead: *mut u32, max: usize, len: *mut usize, chars: *mut u16) -> i32;
    fn CFRelease(cf: *const c_void);
}

#[derive(Default, Clone)]
pub struct Layout {
    bytes: Option<Vec<u8>>,
    pub ime: bool,
    pub source: String,
    kbd: u32,
}

static CURRENT: RwLock<Option<Layout>> = RwLock::new(None);

fn cfstring(p: *const c_void) -> Option<String> {
    if p.is_null() {
        return None;
    }
    // SAFETY: a CFStringRef we do not own (a Get rule): borrowed for the copy.
    Some(unsafe { &*(p as *const CFString) }.to_string())
}

/// Re-reads the input source (main thread or any; TIS is thread-safe for reads).
pub fn refresh() {
    let mut l = Layout { kbd: unsafe { LMGetKbdType() } as u32, source: "?".into(), ..Default::default() };
    // SAFETY: Copy-rule sources released below; properties read under the Get rule.
    unsafe {
        let cur = TISCopyCurrentKeyboardInputSource();
        if !cur.is_null() {
            let ty = cfstring(TISGetInputSourceProperty(cur, kTISPropertyInputSourceType));
            l.ime = ty.as_deref() != cfstring(kTISTypeKeyboardLayout).as_deref();
            l.source = cfstring(TISGetInputSourceProperty(cur, kTISPropertyInputSourceID)).unwrap_or_else(|| "?".into());
            CFRelease(cur);
        }
        let src = TISCopyCurrentKeyboardLayoutInputSource();
        if !src.is_null() {
            let raw = TISGetInputSourceProperty(src, kTISPropertyUnicodeKeyLayoutData);
            if !raw.is_null() {
                l.bytes = Some((*(raw as *const CFData)).to_vec());
            }
            CFRelease(src);
        }
    }
    if let Ok(mut g) = CURRENT.write() {
        *g = Some(l);
    }
}

pub fn current() -> Layout {
    CURRENT.read().ok().and_then(|g| g.clone()).unwrap_or_default()
}

/// Whether an input method is selected (the Mac expander pauses).
pub fn ime_active() -> bool {
    CURRENT.read().ok().and_then(|g| g.as_ref().map(|l| l.ime)).unwrap_or(false)
}

/// The character `keycode` types with Shift / Caps Lock; None when nothing printable.
pub fn translate(keycode: u16, shift: bool, caps: bool) -> Option<char> {
    let g = CURRENT.read().ok()?;
    let l = g.as_ref()?;
    let bytes = l.bytes.as_ref()?;
    let mut mods = 0u32;
    if shift {
        mods |= 0x02; // (shiftKey >> 8) & 0xFF
    }
    if caps {
        mods |= 0x04; // (alphaLock >> 8) & 0xFF
    }
    let (mut dead, mut len) = (0u32, 0usize);
    let mut chars = [0u16; 4];
    // SAFETY: the layout bytes are a UCKeyboardLayout; kUCKeyActionDown = 0, kUCKeyTranslateNoDeadKeysBit = 0 -> mask 1.
    let st = unsafe { UCKeyTranslate(bytes.as_ptr() as *const c_void, keycode, 0, mods, l.kbd, 1, &mut dead, 4, &mut len, chars.as_mut_ptr()) };
    if st != 0 || len != 1 {
        return None;
    }
    let u = chars[0];
    if u < 0x20 || u == 0x7F {
        return None;
    }
    char::from_u32(u as u32)
}

// The system's "selected input source changed" notification (kTISNotifySelectedKeyboardInputSourceChanged,
// a distributed notification), the Swift's `KeyboardLayoutCache.startObserving`.
#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFNotificationCenterGetDistributedCenter() -> *mut c_void;
    fn CFNotificationCenterAddObserver(
        center: *mut c_void,
        observer: *const c_void,
        callback: extern "C" fn(*mut c_void, *mut c_void, *const c_void, *const c_void, *const c_void),
        name: *const c_void,
        object: *const c_void,
        behavior: isize,
    );
}
#[link(name = "Carbon", kind = "framework")]
extern "C" {
    static kTISNotifySelectedKeyboardInputSourceChanged: *const c_void;
}
const DELIVER_IMMEDIATELY: isize = 4; // CFNotificationSuspensionBehaviorDeliverImmediately

static ON_CHANGE: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

extern "C" fn source_changed(_: *mut c_void, _: *mut c_void, _: *const c_void, _: *const c_void, _: *const c_void) {
    refresh();
    if let Some(f) = ON_CHANGE.get() {
        f();
    }
}

/// The daemon's start (SnippetRecognizer.swift startSnippetExpander): read the layout now, and
/// again whenever the input source changes, then call `on_change`. Without this the resident
/// shell has no layout, `translate` answers None for every key, and no snippet can ever match
/// (found by `test-end-to-end-mac-snippet.sh` on 2026-11-29: the probes refresh it themselves,
/// so no hermetic suite saw it). On the main thread: the observer delivers on its run loop.
pub fn start_observing(on_change: fn()) {
    refresh();
    if ON_CHANGE.set(on_change).is_err() {
        return; // observing already
    }
    // SAFETY: the distributed center is a process singleton; the name is a constant CFStringRef
    // from Carbon; the observer is only an identity (a static's address, never dereferenced) for a
    // removal that never happens: the daemon observes for its lifetime.
    unsafe {
        CFNotificationCenterAddObserver(
            CFNotificationCenterGetDistributedCenter(),
            std::ptr::addr_of!(ON_CHANGE).cast(),
            source_changed,
            kTISNotifySelectedKeyboardInputSourceChanged,
            std::ptr::null(),
            DELIVER_IMMEDIATELY,
        );
    }
}
