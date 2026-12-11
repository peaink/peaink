//! The resident's message-only window, as the adapters see it: the handle `RegisterHotKey`
//! needs, the toggle message the key hook posts, and UTF-16 strings for every W call.

use std::sync::OnceLock;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

/// The key (hook or hotkey) was pressed: start or stop a dictation.
pub const WM_TOGGLE: u32 = WM_APP + 1;
/// A polish style's quick key during a recording (wParam: keys::quick_code).
pub const WM_STYLE: u32 = WM_APP + 4;
/// A device profile's button was pressed (wParam: devices::action_code).
pub const WM_DEVICE: u32 = WM_APP + 30;

static MAIN_HWND: OnceLock<isize> = OnceLock::new();

pub fn set_main_hwnd(hwnd: HWND) {
    let _ = MAIN_HWND.set(hwnd as isize);
}

pub fn main_hwnd() -> HWND {
    MAIN_HWND.get().copied().unwrap_or(0) as HWND
}

pub fn post_toggle() {
    unsafe {
        PostMessageW(main_hwnd(), WM_TOGGLE, 0, 0);
    }
}

pub fn post_device(code: usize) {
    unsafe {
        PostMessageW(main_hwnd(), WM_DEVICE, code, 0);
    }
}

pub fn post_style(code: usize) {
    unsafe {
        PostMessageW(main_hwnd(), WM_STYLE, code, 0);
    }
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
