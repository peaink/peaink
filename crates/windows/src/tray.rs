//! The notification-area icon (item 184, `[pill] placement = "tray"`): the app's place between
//! dictations when the person chose the tray, instead of the idle strip.
//!
//! - `Shell_NotifyIconW` with `NOTIFYICON_VERSION_4` ("NIM_SETVERSION must be called every time a
//!   notification area icon is added"), owned by the resident's message-only window, which gets
//!   [`WM_TRAY`]: a click, Enter on it or its context menu opens the pill's menu at the icon.
//! - Identity: a stable GUID for the installed resident, so Windows keeps the person's choice of
//!   showing it on the taskbar across restarts; a scratch resident (validate-live, pill-check) uses
//!   an id instead, so it never takes the installed one's GUID (Windows ties a GUID to the binary's
//!   path). A refused GUID falls back to the id, with a log line.
//! - The icon and its tooltip follow the dictation ([`set`]), from dictation-core's `tray`.
//! - Windows 11 (and 10) put a new icon in the hidden icons; only the person can bring it to the
//!   taskbar ("Only the user can promote an icon from the overflow to the notification area"). The
//!   first time, a notification says where it is and how to keep it visible ([`hint`]).
//! - Explorer restarts drop every icon; the resident adds it again on `TaskbarCreated` ([`readd`]). The
//!   resident's own window is message-only, and "a message-only window … does not receive broadcast
//!   messages", so the pill's hidden top-level window takes the broadcast and posts it on
//!   ([`is_taskbar_created`]).

use crate::window::wide;
use dictation_core::tray::Status;
use std::sync::Mutex;
use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Gdi::{CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPV5HEADER, BI_BITFIELDS, DIB_RGB_COLORS};
use windows_sys::Win32::UI::Shell::{Shell_NotifyIconW, NIF_GUID, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NOTIFYICONDATAW, NOTIFYICON_VERSION_4};
use windows_sys::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, DestroyIcon, GetSystemMetrics, RegisterWindowMessageW, HICON, ICONINFO, SM_CXSMICON, WM_APP};

/// The icon's callback message to the resident's window (version 4: lParam's low word is the
/// event, wParam the anchor point in screen pixels).
pub const WM_TRAY: u32 = WM_APP + 12;
/// The installed resident's icon identity (fixed; a new one would lose the person's taskbar choice).
pub const GUID_ITEM: GUID = GUID::from_u128(0x90cb2c72_7228_43ef_8288_329bf1f5fcb2);
/// The id a scratch resident's icon uses instead.
const ID: u32 = 1;

struct Icon {
    hwnd: isize,
    guid: bool,
    hicon: isize,
    status: Status,
    tip: String,
}

static ICON: Mutex<Option<Icon>> = Mutex::new(None);
/// `TaskbarCreated`'s message number, once registered (0 before).
static TASKBAR: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn data(i: &Icon) -> NOTIFYICONDATAW {
    let mut d: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    d.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    d.hWnd = i.hwnd as HWND;
    if i.guid {
        d.uFlags |= NIF_GUID;
        d.guidItem = GUID_ITEM;
    } else {
        d.uID = ID;
    }
    d
}

fn put_str(dst: &mut [u16], s: &str) {
    let w: Vec<u16> = s.encode_utf16().take(dst.len() - 1).collect();
    dst[..w.len()].copy_from_slice(&w);
    dst[w.len()] = 0;
}

/// An HICON from dictation-core's pixels at the small-icon size (a 32-bit DIB with alpha).
fn hicon(status: Status) -> HICON {
    let n = unsafe { GetSystemMetrics(SM_CXSMICON) }.clamp(16, 64);
    let rgba = dictation_core::tray::icon_rgba(status, n as u32);
    unsafe {
        let mut h: BITMAPV5HEADER = std::mem::zeroed();
        h.bV5Size = std::mem::size_of::<BITMAPV5HEADER>() as u32;
        h.bV5Width = n;
        h.bV5Height = -n; // top-down rows
        h.bV5Planes = 1;
        h.bV5BitCount = 32;
        h.bV5Compression = BI_BITFIELDS;
        h.bV5RedMask = 0x00FF_0000;
        h.bV5GreenMask = 0x0000_FF00;
        h.bV5BlueMask = 0x0000_00FF;
        h.bV5AlphaMask = 0xFF00_0000;
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let color = CreateDIBSection(std::ptr::null_mut(), (&h as *const BITMAPV5HEADER).cast::<BITMAPINFO>(), DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        if color.is_null() || bits.is_null() {
            return std::ptr::null_mut();
        }
        let out = std::slice::from_raw_parts_mut(bits.cast::<u8>(), (n * n * 4) as usize);
        for (o, p) in out.as_chunks_mut::<4>().0.iter_mut().zip(rgba.as_chunks::<4>().0) {
            *o = [p[2], p[1], p[0], p[3]]; // BGRA
        }
        let mask = CreateBitmap(n, n, 1, 1, std::ptr::null());
        let info = ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let icon = CreateIconIndirect(&info);
        DeleteObject(color);
        DeleteObject(mask);
        icon
    }
}

fn add_one(i: &mut Icon) -> bool {
    let mut d = data(i);
    d.uFlags |= NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
    d.uCallbackMessage = WM_TRAY;
    d.hIcon = i.hicon as HICON;
    put_str(&mut d.szTip, &i.tip);
    unsafe {
        if Shell_NotifyIconW(NIM_ADD, &d) == 0 {
            return false;
        }
        let mut v = data(i);
        v.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        Shell_NotifyIconW(NIM_SETVERSION, &v);
    }
    true
}

/// Puts the icon in the notification area (`guid`: the installed resident's identity, else an
/// id). Returns what happened, for the log.
pub fn add(hwnd: HWND, guid: bool, tip: &str) -> String {
    remove();
    let mut i = Icon { hwnd: hwnd as isize, guid, hicon: hicon(Status::Idle) as isize, status: Status::Idle, tip: tip.to_string() };
    let how = if add_one(&mut i) {
        if guid { "added (its GUID)" } else { "added (an id)" }
    } else if guid {
        // A GUID registered to another path of the binary (Windows ties the two): the id instead.
        i.guid = false;
        if add_one(&mut i) { "added with an id (Windows refused the GUID: it belongs to another copy of the app)" } else { "NOT added (Shell_NotifyIcon refused it)" }
    } else {
        "NOT added (Shell_NotifyIcon refused it)"
    };
    if let Ok(mut g) = ICON.lock() {
        *g = Some(i);
    }
    how.to_string()
}

/// The status and tooltip changed: a new icon and tip (nothing when they are the same).
pub fn set(status: Status, tip: &str) {
    let Ok(mut g) = ICON.lock() else { return };
    let Some(i) = g.as_mut() else { return };
    if i.status == status && i.tip == tip {
        return;
    }
    let new = hicon(status);
    let mut d = data(i);
    d.uFlags |= NIF_ICON | NIF_TIP | NIF_SHOWTIP;
    d.hIcon = new;
    put_str(&mut d.szTip, tip);
    unsafe {
        Shell_NotifyIconW(NIM_MODIFY, &d);
        if i.hicon != 0 {
            DestroyIcon(i.hicon as HICON);
        }
    }
    i.hicon = new as isize;
    i.status = status;
    i.tip = tip.to_string();
}

/// The first-run notification: where the icon went and how to keep it on the taskbar.
pub fn hint(title: &str, text: &str) {
    let Ok(g) = ICON.lock() else { return };
    let Some(i) = g.as_ref() else { return };
    let mut d = data(i);
    d.uFlags |= NIF_INFO;
    d.dwInfoFlags = NIIF_INFO;
    put_str(&mut d.szInfoTitle, title);
    put_str(&mut d.szInfo, text);
    unsafe {
        Shell_NotifyIconW(NIM_MODIFY, &d);
    }
}

/// Explorer started again (`TaskbarCreated`): the icon was dropped with the old taskbar.
pub fn readd() -> Option<String> {
    let (hwnd, guid, tip, status) = {
        let g = ICON.lock().ok()?;
        let i = g.as_ref()?;
        (i.hwnd, i.guid, i.tip.clone(), i.status)
    };
    let how = add(hwnd as HWND, guid, &tip);
    set(status, &tip);
    Some(how)
}

/// Takes the icon out of the notification area (the placement changed, or the resident ends).
pub fn remove() {
    let Ok(mut g) = ICON.lock() else { return };
    if let Some(i) = g.take() {
        let d = data(&i);
        unsafe {
            Shell_NotifyIconW(NIM_DELETE, &d);
            if i.hicon != 0 {
                DestroyIcon(i.hicon as HICON);
            }
        }
    }
}

/// The message Explorer broadcasts when its taskbar is (re)created (registered once, then kept).
pub fn taskbar_created() -> u32 {
    let m = unsafe { RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) };
    TASKBAR.store(m, std::sync::atomic::Ordering::Relaxed);
    m
}

/// Whether `msg` is `TaskbarCreated` (false until [`taskbar_created`] has registered it).
pub fn is_taskbar_created(msg: u32) -> bool {
    let t = TASKBAR.load(std::sync::atomic::Ordering::Relaxed);
    t != 0 && msg == t
}

/// What a `WM_TRAY` means (version 4): `Some((x, y))` when the person asked for the menu (a click,
/// Enter on the focused icon, or its context menu) at that point, else None.
pub fn menu_request(wparam: usize, lparam: isize) -> Option<(i32, i32)> {
    const NIN_SELECT: u32 = 0x400;
    const NIN_KEYSELECT: u32 = 0x401;
    const WM_CONTEXTMENU: u32 = 0x007B;
    match (lparam as u32) & 0xFFFF {
        NIN_SELECT | NIN_KEYSELECT | WM_CONTEXTMENU => Some(((wparam & 0xFFFF) as u16 as i16 as i32, ((wparam >> 16) & 0xFFFF) as u16 as i16 as i32)),
        _ => None,
    }
}
