//! The dictation key.
//!
//! The Copilot key on 2024+ laptops (here an ASUS Zenbook S 14 UX5406SA) sends Left Win
//! down, Left Shift down, F23 down, then the three ups. A listen-only low-level hook
//! (WH_KEYBOARD_LL) sees them: on F23 down it toggles dictation and swallows F23 (so
//! Windows does not open the Copilot app), and when Win comes up it first injects an
//! unassigned key (vk 0xE8, AutoHotkey's "menu mask key"), so Windows does not read a
//! lone Win press and open the Start menu. Every other key passes untouched; the
//! callback does no I/O and returns at once (Windows drops a hook that is slow).
//!
//! Windows removes a low-level hook without telling anyone when one call is slow, which
//! happens most around sleep and the lock screen ("There is no way for the application to
//! know whether the hook is removed", LowLevelKeyboardProc). So the hook is installed
//! afresh after every unlock and every wake from sleep (both are events, no polling;
//! win/mod.rs registers for them), and on `dictation rehook`.
//!
//! The same hook applies the rest of the `hotkey` setting (hotkey.rs `Rules`: a Right Ctrl or
//! Right Alt double tap, the Menu key, Scroll Lock, Pause) and, while a dictation records, the
//! polish styles' quick keys (Alt + 1-9 / 0 / ← →), which it swallows and posts to the
//! resident; the Alt release that served one is masked like the Win release above. A chord
//! setting (`hotkey = "ctrl+alt+d"`) is a RegisterHotKey on top; the hook still runs for the
//! quick keys. Our own injected input carries OUR_EXTRA in dwExtraInfo and is ignored; a
//! scratch resident under validate-live (TAGGED_TRIGGERS) takes ONLY such keys (hotkey.rs
//! `hook_takes`).

use crate::hotkey::{Hotkey, Key, Rules, Verdict};
use dictation_core::polish_styles::Quick;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const OUR_EXTRA: usize = 0x494E_4B57; // "INKW"
const VK_MASK: u16 = 0xE8;

static HOOK: AtomicIsize = AtomicIsize::new(0);
static HOOK_THREAD: AtomicU32 = AtomicU32::new(0);
/// A thread message to the hook thread: install the hook again.
const WM_REHOOK: u32 = WM_APP + 20;
static WIN_DOWN: AtomicBool = AtomicBool::new(false);
static F23_DOWN: AtomicBool = AtomicBool::new(false);
static MASK_PENDING: AtomicBool = AtomicBool::new(false);
/// The Copilot key is one of the setting's keys.
static COPILOT: AtomicBool = AtomicBool::new(false);
/// A dictation records: the quick keys are taken (the resident sets it).
pub static CAPTURE: AtomicBool = AtomicBool::new(false);
/// The test hook (DICTATION_TEST_TAGGED_TRIGGERS=1, a scratch resident only; the resident sets it
/// before installing the hook): only keys tagged OUR_EXTRA count.
pub static TAGGED_TRIGGERS: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// The setting's other keys and the quick keys, on the hook's own thread.
    static RULES: RefCell<Option<Rules>> = const { RefCell::new(None) };
}

/// A quick key as the WM_STYLE message's wParam: 0-9 pick, 100 next, 101 previous.
pub fn quick_code(q: Quick) -> usize {
    match q {
        Quick::Pick(d) => d as usize,
        Quick::Next => 100,
        Quick::Prev => 101,
    }
}

pub fn quick_from_code(c: usize) -> Option<Quick> {
    match c {
        0..=9 => Some(Quick::Pick(c as u8)),
        100 => Some(Quick::Next),
        101 => Some(Quick::Prev),
        _ => None,
    }
}

pub fn key_input(vk: u16, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: if up { KEYEVENTF_KEYUP } else { 0 }, time: 0, dwExtraInfo: OUR_EXTRA },
        },
    }
}

pub fn send(inputs: &[INPUT]) -> u32 {
    unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), std::mem::size_of::<INPUT>() as i32) }
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let k = &*(lparam as *const KBDLLHOOKSTRUCT);
        if crate::hotkey::hook_takes(k.dwExtraInfo == OUR_EXTRA, TAGGED_TRIGGERS.load(Ordering::Relaxed)) {
            let msg = wparam as u32;
            let down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
            let up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
            let vk = k.vkCode as u16;
            let copilot = COPILOT.load(Ordering::Relaxed);
            if copilot && (vk == VK_LWIN || vk == VK_RWIN) {
                if down {
                    WIN_DOWN.store(true, Ordering::Relaxed);
                } else if up {
                    WIN_DOWN.store(false, Ordering::Relaxed);
                    if MASK_PENDING.swap(false, Ordering::Relaxed) {
                        send(&[key_input(VK_MASK, false), key_input(VK_MASK, true)]);
                    }
                }
            } else if copilot && vk == VK_F23 {
                if down {
                    // Auto-repeat sends more downs while the key is held: toggle once.
                    if !F23_DOWN.swap(true, Ordering::Relaxed) {
                        crate::window::post_toggle();
                    }
                    if WIN_DOWN.load(Ordering::Relaxed) {
                        MASK_PENDING.store(true, Ordering::Relaxed);
                    }
                } else if up {
                    F23_DOWN.store(false, Ordering::Relaxed);
                }
                return 1; // swallowed: Windows never sees the Copilot shortcut
            }
            if down || up {
                // A device profile's button (item 474), armed only while its device is connected: swallowed from
                // every keyboard, a press posting the profile's action (devices.rs says why it cannot be per device).
                match crate::devices::hook_key(vk, down) {
                    crate::devices::Verdict::Run(a) => {
                        crate::window::post_device(crate::devices::action_code(a));
                        return 1;
                    }
                    crate::devices::Verdict::Swallow => return 1,
                    crate::devices::Verdict::Pass => {}
                }
                let t = k.time as f64 / 1000.0;
                let fake_ctrl = k.scanCode & 0x200 != 0;
                let capture = CAPTURE.load(Ordering::Relaxed);
                let v = RULES.with(|r| r.borrow_mut().as_mut().map(|r| r.event(vk, down, t, fake_ctrl, capture)));
                match v {
                    Some(Verdict::Toggle { swallow }) => {
                        crate::window::post_toggle();
                        if swallow {
                            return 1;
                        }
                    }
                    Some(Verdict::Style(q)) => {
                        crate::window::post_style(quick_code(q));
                        return 1;
                    }
                    Some(Verdict::Swallow) => return 1,
                    Some(Verdict::MaskThenPass) => {
                        send(&[key_input(VK_MASK, false), key_input(VK_MASK, true)]);
                    }
                    _ => {}
                }
            }
        }
    }
    CallNextHookEx(HOOK.load(Ordering::Relaxed) as HHOOK, code, wparam, lparam)
}

pub fn install(hotkey: &Hotkey) -> Result<(), String> {
    COPILOT.store(hotkey.keys().contains(&Key::Copilot), Ordering::Relaxed);
    let rules = Rules::new(hotkey);
    unsafe {
        // The hook gets its own thread whose only job is this message loop. A low-level hook is
        // called through its thread's message loop; on the main thread, opening the microphone
        // blocked it past LowLevelHooksTimeout and Windows silently removed the hook (measured
        // 2026-11-26: the stop press never arrived). Installed for every setting: the quick keys
        // need it even when the dictation key is a chord.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            RULES.with(|r| *r.borrow_mut() = Some(rules));
            let h = SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), GetModuleHandleW(std::ptr::null()), 0);
            let _ = tx.send(if h.is_null() { Err(GetLastError()) } else { Ok(()) });
            if h.is_null() {
                return;
            }
            HOOK.store(h as isize, Ordering::Relaxed);
            HOOK_THREAD.store(GetCurrentThreadId(), Ordering::Relaxed);
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                if msg.hwnd.is_null() && msg.message == WM_REHOOK {
                    reinstall();
                    continue;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        });
        match rx.recv() {
            Ok(Ok(())) => crate::logf!("[keys] keyboard hook installed on its own thread (dictation key: {})", hotkey.label()),
            Ok(Err(e)) => return Err(format!("SetWindowsHookExW failed ({e})")),
            Err(_) => return Err("hook thread ended".into()),
        }
        if let Hotkey::Chord { mods, vk } = hotkey {
            if RegisterHotKey(crate::window::main_hwnd(), 1, *mods | MOD_NOREPEAT, *vk) == 0 {
                return Err(format!("RegisterHotKey failed ({}): the chord is taken", GetLastError()));
            }
            crate::logf!("[keys] chord registered (mods {mods:#x}, vk {vk:#x})");
        }
    }
    Ok(())
}

/// On the hook thread: drop the hook (if Windows has not already) and install a new one,
/// forgetting any half-seen key state (a Win press whose release happened on the lock
/// screen never reached us).
unsafe fn reinstall() {
    let old = HOOK.swap(0, Ordering::Relaxed) as HHOOK;
    if !old.is_null() {
        UnhookWindowsHookEx(old);
    }
    WIN_DOWN.store(false, Ordering::Relaxed);
    F23_DOWN.store(false, Ordering::Relaxed);
    MASK_PENDING.store(false, Ordering::Relaxed);
    RULES.with(|r| {
        if let Some(r) = r.borrow_mut().as_mut() {
            r.forget();
        }
    });
    let h = SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), GetModuleHandleW(std::ptr::null()), 0);
    if h.is_null() {
        crate::logf!("[keys] hook re-install FAILED ({})", GetLastError());
    } else {
        HOOK.store(h as isize, Ordering::Relaxed);
        crate::logf!("[keys] hook re-installed");
    }
}

/// Ask the hook thread to install the hook again (after an unlock, a wake, or `inkwire
/// rehook`).
pub fn rehook(reason: &str) {
    let t = HOOK_THREAD.load(Ordering::Relaxed);
    if t != 0 {
        crate::logf!("[keys] re-installing the hook: {reason}");
        unsafe {
            PostThreadMessageW(t, WM_REHOOK, 0, 0);
        }
    }
}

/// Test helper: the Copilot key's own sequence, injected as a keyboard would send it.
pub fn press_copilot() {
    let ext = |vk: u16, up: bool| {
        let mut i = key_input(vk, up);
        i.Anonymous.ki.dwExtraInfo = 0; // not ours: the hook must treat it as a real press
        i
    };
    send(&[ext(VK_LWIN, false), ext(VK_LSHIFT, false), ext(VK_F23, false)]);
    std::thread::sleep(std::time::Duration::from_millis(60));
    send(&[ext(VK_F23, true), ext(VK_LSHIFT, true), ext(VK_LWIN, true)]);
}

/// The idle style keys held now, one bit per digit (`hotkey::idle_key_plan`).
pub static IDLE_HELD: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(0);

/// What Ctrl+Alt+digit types on each installed keyboard layout (AltGr on European ones):
/// ToUnicodeEx with Ctrl and Alt held, flag 4 so the layout's dead-key state is left alone.
fn altgr_digits() -> Vec<(u8, char)> {
    let mut out = Vec::new();
    // SAFETY: plain Win32 calls with buffers we own.
    unsafe {
        let n = GetKeyboardLayoutList(0, std::ptr::null_mut());
        let mut hkls = vec![std::ptr::null_mut(); n.max(0) as usize];
        let n = GetKeyboardLayoutList(n, hkls.as_mut_ptr());
        hkls.truncate(n.max(0) as usize);
        let mut state = [0u8; 256];
        for vk in [VK_CONTROL, VK_LCONTROL, VK_MENU, VK_RMENU] {
            state[vk as usize] = 0x80;
        }
        for hkl in hkls {
            for d in 0..=9u8 {
                let vk = (b'0' + d) as u32;
                let scan = MapVirtualKeyExW(vk, MAPVK_VK_TO_VSC, hkl);
                let mut buf = [0u16; 8];
                let r = ToUnicodeEx(vk, scan, state.as_ptr(), buf.as_mut_ptr(), buf.len() as i32, 4, hkl);
                if r != 0 {
                    let c = char::decode_utf16(buf[..r.unsigned_abs() as usize].iter().copied()).next().and_then(|c| c.ok()).unwrap_or('?');
                    out.push((d, c));
                }
            }
        }
    }
    out
}

/// Registers Ctrl+Alt+1-9 and Ctrl+Alt+0 on the resident's window when no installed layout
/// types anything with them (WM_HOTKEY ids `IDLE_KEY_ID` + digit); a chord another program holds
/// is skipped. Returns the digits held, or why none (the pill then offers the click only).
pub fn register_idle_keys(hotkey: &Hotkey) -> Result<Vec<u8>, String> {
    let digits = crate::hotkey::idle_key_plan(hotkey, &altgr_digits())?;
    let mut held = Vec::new();
    let mut taken = Vec::new();
    for d in digits {
        // SAFETY: the resident's own window; ids distinct from the dictation chord's (1).
        if unsafe { RegisterHotKey(crate::window::main_hwnd(), crate::hotkey::IDLE_KEY_ID + d as i32, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, (b'0' + d) as u32) } != 0 {
            held.push(d);
        } else {
            taken.push(d);
        }
    }
    IDLE_HELD.store(held.iter().fold(0u16, |m, d| m | 1 << d), Ordering::Relaxed);
    crate::logf!("[keys] idle style keys Ctrl+Alt+digit: {} held{}", held.len(), if taken.is_empty() { String::new() } else { format!(", taken by another program: {taken:?}") });
    Ok(held)
}

/// Whether Ctrl+Alt+`d` is held by the resident now.
pub fn idle_holds(d: u8) -> bool {
    IDLE_HELD.load(Ordering::Relaxed) & (1 << d) != 0
}
