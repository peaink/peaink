//! The engine's screen on Windows (feature `local-asr`, off in every public build; stage 2, 2026-12-25): a standard
//! window of Win32's own controls drawn from dictation-core's `local_asr::screen` (what it says and what each button
//! does is the core's, the same on the Mac and Linux).
//!
//! A PROCESS OF ITS OWN. The pill menu's "Speech on this computer…" starts `dictation.exe engine-window`, which shows
//! the window and exits when it closes, so the resident's memory is the same before the window opens and after it
//! closes. One window at a time: a second start finds the window by its class and brings it forward. Closing the
//! window while a download runs stops it; what was fetched is kept, and the button says "Continue download" next time.
//!
//! ACCESSIBILITY. Native controls only (STATIC, BUTTON, the ComCtl32 progress bar under the same version 6 activation
//! context as the key-term panel), so Narrator and other screen readers read each by its text: each size's radio button
//! carries its lines in its own text (several lines), and the progress bar follows the label that names it. Tab and
//! Shift+Tab reach every control, the arrow keys move between the sizes, Return presses the default button and Esc
//! cancels a download or closes (IsDialogMessage). The window follows Windows' app mode (AppsUseLightTheme): dark
//! title bar (DWM), dark background and light text in dark mode; high contrast keeps the system's colours.
//!
//! THE RECORD (`--demo NAME`, the core's `screen::demo`): the named screen over a host that pretends the disk, memory
//! and processor, reading and writing nothing; `--appearance light|dark|high-contrast` overrides the app mode
//! (high-contrast: as under Windows' high contrast, the system's colours only); `--shot FILE.bmp`
//! writes the window's image (its pixels on screen) and leaves; `--dump` prints every control's class, text, state and keyboard
//! flags as JSON lines (the gate's test of names and keys, read back from the real windows).
#![cfg(feature = "local-asr")]

use crate::window::wide;
use dictation_core::local_asr::screen::{self, Action, Session, Tone, View};
use std::cell::RefCell;
use std::sync::Arc;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, SetProcessDpiAwarenessContext, SystemParametersInfoForDpi, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows_sys::core::GUID;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled, SetFocus};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const ACTIONS: [Action; 7] = [Action::Download, Action::Cancel, Action::UseIt, Action::StopUsing, Action::Remove, Action::UpdateHelper, Action::Close];
const ID_BUTTON: usize = 100;
const ID_SIZE: usize = 200;
const IDOK_: usize = 1;
const IDCANCEL_: usize = 2;
const TIMER_TICK: usize = 1;
/// The window's client width at 96 dpi.
const W: i32 = 560;

struct Ui {
    s: Session,
    win: HWND,
    dpi: u32,
    font: HFONT,
    bold: HFONT,
    heading: HFONT,
    dark: bool,
    bg: HBRUSH,
    notice: HWND,
    tone: Option<Tone>,
    progress: Option<(HWND, HWND)>,
    last: Option<View>,
    busy_timer: bool,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Ui) -> R) -> Option<R> {
    UI.with(|u| u.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

/// Windows' app mode: dark when AppsUseLightTheme is 0 (absent: light, as the system's own default for apps).
fn read_dark() -> bool {
    let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let name = wide("AppsUseLightTheme");
    let mut v: u32 = 1;
    let mut size = 4u32;
    // SAFETY: a registry read into a local DWORD of the size given.
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_DWORD, std::ptr::null_mut(), (&mut v as *mut u32).cast(), &mut size) };
    r == 0 && v == 0
}

/// STATIC's "no & prefix" style (winuser.h), as the key-term panel names it.
const SS_NOPREFIX: u32 = 0x80;

/// HIGHCONTRASTW (winuser.h): its own definition here, as windows-sys has it only under a feature the crate does not
/// otherwise need.
#[repr(C)]
struct HighContrast {
    cb_size: u32,
    flags: u32,
    scheme: *mut u16,
}

/// `--appearance high-contrast` (the record's demos): behave as under high contrast, the system's colours kept, so a
/// test can draw the window with a high-contrast colour scheme set in its own Wine prefix.
static FORCE_HIGH_CONTRAST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether high contrast is on: then the system's colours are kept, whatever the app mode.
fn high_contrast() -> bool {
    if FORCE_HIGH_CONTRAST.load(std::sync::atomic::Ordering::Relaxed) {
        return true;
    }
    let mut hc = HighContrast { cb_size: std::mem::size_of::<HighContrast>() as u32, flags: 0, scheme: std::ptr::null_mut() };
    // SAFETY: the documented call with a sized struct.
    unsafe { SystemParametersInfoW(SPI_GETHIGHCONTRAST, hc.cb_size, (&mut hc as *mut HighContrast).cast(), 0) != 0 && hc.flags & 1 != 0 }
}

/// A dark title bar (DWMWA_USE_IMMERSIVE_DARK_MODE, attribute 20), dwmapi loaded at run time.
unsafe fn dark_title(win: HWND) {
    let lib = LoadLibraryW(wide("dwmapi.dll").as_ptr());
    if lib.is_null() {
        return;
    }
    if let Some(f) = GetProcAddress(lib, c"DwmSetWindowAttribute".as_ptr().cast()) {
        let set: unsafe extern "system" fn(HWND, u32, *const core::ffi::c_void, u32) -> i32 = std::mem::transmute(f);
        let on: i32 = 1;
        set(win, 20, (&on as *const i32).cast(), 4);
    }
}

/// uxtheme's theme for one control: "DarkMode_Explorer" for push buttons in dark mode, "" (classic) for radio buttons,
/// so their text takes the colours WM_CTLCOLORSTATIC gives.
unsafe fn theme(h: HWND, name: &str) {
    let lib = LoadLibraryW(wide("uxtheme.dll").as_ptr());
    if lib.is_null() {
        return;
    }
    if let Some(f) = GetProcAddress(lib, c"SetWindowTheme".as_ptr().cast()) {
        let set: unsafe extern "system" fn(HWND, *const u16, *const u16) -> i32 = std::mem::transmute(f);
        let n = wide(name);
        set(h, n.as_ptr(), if name.is_empty() { n.as_ptr() } else { std::ptr::null() });
    }
}

unsafe fn ui_font(dpi: u32, weight: i32, scale: i32) -> HFONT {
    let mut m: NONCLIENTMETRICSW = std::mem::zeroed();
    m.cbSize = std::mem::size_of::<NONCLIENTMETRICSW>() as u32;
    SystemParametersInfoForDpi(SPI_GETNONCLIENTMETRICS, m.cbSize, (&mut m as *mut NONCLIENTMETRICSW).cast(), 0, dpi);
    if weight > 0 {
        m.lfMessageFont.lfWeight = weight;
    }
    m.lfMessageFont.lfHeight = m.lfMessageFont.lfHeight * scale / 100;
    CreateFontIndirectW(&m.lfMessageFont)
}

unsafe fn child(class: *const u16, text: &str, style: u32, id: usize, parent: HWND, font: HFONT) -> HWND {
    let h = CreateWindowExW(0, class, wide(text).as_ptr(), WS_CHILD | WS_VISIBLE | style, 0, 0, 0, 0, parent, id as HMENU, GetModuleHandleW(std::ptr::null()), std::ptr::null());
    SendMessageW(h, WM_SETFONT, font as usize, 0);
    h
}

/// The height `text` takes across `width` pixels in `font` (word wrap).
unsafe fn text_height(win: HWND, font: HFONT, text: &str, width: i32) -> i32 {
    let dc = GetDC(win);
    let old = SelectObject(dc, font as HGDIOBJ);
    let mut r = RECT { left: 0, top: 0, right: width, bottom: 0 };
    let t: Vec<u16> = text.encode_utf16().collect();
    DrawTextW(dc, t.as_ptr(), t.len() as i32, &mut r, DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX);
    SelectObject(dc, old);
    ReleaseDC(win, dc);
    r.bottom
}

/// The view without its progress, to tell a progress tick (move the bar) from a change (draw again).
fn shape(v: &View) -> View {
    View { progress: v.progress.as_ref().map(|_| screen::ProgressView { fraction: 0.0, words: String::new() }), ..v.clone() }
}

fn render() {
    UI.with(|cell| {
        let mut g = cell.borrow_mut();
        let Some(u) = g.as_mut() else { return };
        let v = u.s.view();
        // SAFETY: every window touched is this thread's.
        unsafe {
            if u.last.as_ref().is_some_and(|l| shape(l) == shape(&v)) {
                if let (Some((label, bar)), Some(p)) = (u.progress, &v.progress) {
                    SetWindowTextW(label, wide(&p.words).as_ptr());
                    SendMessageW(bar, PBM_SETPOS, (p.fraction * 1000.0) as usize, 0);
                }
                u.last = Some(v);
                return;
            }
            build(u, &v);
            match (u.s.busy(), u.busy_timer) {
                (true, false) => {
                    SetTimer(u.win, TIMER_TICK, 200, None);
                    u.busy_timer = true;
                }
                (false, true) => {
                    KillTimer(u.win, TIMER_TICK);
                    u.busy_timer = false;
                }
                _ => {}
            }
        }
        u.last = Some(v);
    });
}

unsafe fn build(u: &mut Ui, v: &View) {
    // Everything drawn again: the old controls go.
    let mut kids = vec![];
    let mut c = GetWindow(u.win, GW_CHILD);
    while !c.is_null() {
        kids.push(c);
        c = GetWindow(c, GW_HWNDNEXT);
    }
    for k in kids {
        DestroyWindow(k);
    }
    u.progress = None;
    SetWindowTextW(u.win, wide(&v.title).as_ptr());
    let s = |x: i32| x * u.dpi as i32 / 96;
    let (pad, inner) = (s(20), s(W) - 2 * s(20));
    let mut y = pad;
    let text = |t: &str, font: HFONT, x: i32, y: i32, width: i32| -> i32 {
        let h = text_height(u.win, font, t, width);
        let c = child(w("STATIC"), t, SS_NOPREFIX, 0, u.win, font);
        MoveWindow(c, x, y, width, h, 0);
        h
    };
    y += text(&v.heading, u.heading, pad, y, inner) + s(8);
    for p in &v.intro {
        y += text(p, u.font, pad, y, inner) + s(6);
    }
    y += s(6);
    y += text(&v.options_label, u.bold, pad, y, inner) + s(6);
    for (i, o) in v.options.iter().enumerate() {
        // The title and every line in the radio button's own text, so a screen reader reads them all as its name.
        let label = std::iter::once(o.title.clone()).chain(o.lines.iter().cloned()).collect::<Vec<_>>().join("\r\n");
        let h = text_height(u.win, u.font, &label, inner - s(24)).max(s(20));
        let mut style = BS_AUTORADIOBUTTON as u32 | BS_MULTILINE as u32 | BS_TOP as u32;
        if i == 0 {
            style |= WS_GROUP | WS_TABSTOP;
        }
        let r = child(w("BUTTON"), &label, style, ID_SIZE + i, u.win, u.font);
        MoveWindow(r, pad, y, inner, h + s(4), 0);
        SendMessageW(r, BM_SETCHECK, if o.selected { BST_CHECKED as usize } else { BST_UNCHECKED as usize }, 0);
        EnableWindow(r, o.enabled as i32);
        if u.dark {
            theme(r, "");
        }
        y += h + s(12);
    }
    if let Some(p) = &v.progress {
        // The label first: a screen reader names the bar by the text before it.
        let h = text(&p.words, u.font, pad, y + s(24), inner);
        let label = GetWindow(u.win, GW_CHILD);
        let label = last_child(label);
        let bar = child(w("msctls_progress32"), "", 0, 0, u.win, u.font);
        MoveWindow(bar, pad, y, inner, s(18), 0);
        SendMessageW(bar, PBM_SETRANGE32, 0, 1000);
        SendMessageW(bar, PBM_SETPOS, (p.fraction * 1000.0) as usize, 0);
        u.progress = Some((label, bar));
        y += s(24) + h + s(8);
    }
    u.notice = std::ptr::null_mut();
    u.tone = None;
    if let Some(n) = &v.notice {
        let font = if n.tone == Tone::Error { u.bold } else { u.font };
        y += text(&n.text, font, pad, y, inner) + s(8);
        u.notice = last_child(GetWindow(u.win, GW_CHILD));
        u.tone = Some(n.tone);
    }
    y += s(8);
    // The buttons, right-aligned in the order given (the default first), Close last as Windows lays out dialogs.
    let widths: Vec<i32> = v.buttons.iter().map(|b| (text_width(u.win, u.font, &b.label) + s(28)).max(s(88))).collect();
    let mut x = s(W) - pad - widths.iter().sum::<i32>() - s(8) * (widths.len() as i32 - 1);
    let mut first: HWND = std::ptr::null_mut();
    for (b, bw) in v.buttons.iter().zip(&widths) {
        let i = ACTIONS.iter().position(|a| *a == b.action).unwrap_or(0);
        let style = WS_TABSTOP | if b.default { BS_DEFPUSHBUTTON as u32 } else { BS_PUSHBUTTON as u32 };
        let h = child(w("BUTTON"), &b.label, style, ID_BUTTON + i, u.win, u.font);
        MoveWindow(h, x, y, *bw, s(28), 0);
        EnableWindow(h, b.enabled as i32);
        if u.dark {
            theme(h, "DarkMode_Explorer");
        }
        if b.default {
            first = h;
        }
        x += bw + s(8);
    }
    y += s(28) + pad;
    // The window fits its content, its top-left corner kept.
    let mut r = RECT { left: 0, top: 0, right: s(W), bottom: y };
    AdjustWindowRectEx(&mut r, GetWindowLongW(u.win, GWL_STYLE) as u32, 0, GetWindowLongW(u.win, GWL_EXSTYLE) as u32);
    SetWindowPos(u.win, std::ptr::null_mut(), 0, 0, r.right - r.left, r.bottom - r.top, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
    if !first.is_null() {
        SetFocus(first);
    }
    InvalidateRect(u.win, std::ptr::null(), 1);
}

fn w(s: &str) -> *const u16 {
    // Class names live for the program's life (a handful of short strings).
    Box::leak(wide(s).into_boxed_slice()).as_ptr()
}

unsafe fn last_child(mut c: HWND) -> HWND {
    let mut last = c;
    while !c.is_null() {
        last = c;
        c = GetWindow(c, GW_HWNDNEXT);
    }
    last
}

unsafe fn text_width(win: HWND, font: HFONT, t: &str) -> i32 {
    let dc = GetDC(win);
    let old = SelectObject(dc, font as HGDIOBJ);
    let mut r = RECT { left: 0, top: 0, right: 10_000, bottom: 0 };
    let t: Vec<u16> = t.encode_utf16().collect();
    DrawTextW(dc, t.as_ptr(), t.len() as i32, &mut r, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
    SelectObject(dc, old);
    ReleaseDC(win, dc);
    r.right
}

fn press(a: Action) {
    if with(|u| u.s.press(a)) == Some(screen::Outcome::Close) {
        if let Some(win) = with(|u| u.win) {
            // SAFETY: this thread's window.
            unsafe { DestroyWindow(win) };
        }
        return;
    }
    render();
}

/// The default button's action, else Close (Return).
fn default_action() -> Action {
    with(|u| u.s.view().buttons.iter().find(|b| b.default && b.enabled).map(|b| b.action)).flatten().unwrap_or(Action::Close)
}

unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let (id, code) = (wparam & 0xFFFF, ((wparam >> 16) & 0xFFFF) as u32);
            match id {
                IDOK_ => press(default_action()),
                IDCANCEL_ => press(if with(|u| u.s.busy()).unwrap_or(false) { Action::Cancel } else { Action::Close }),
                i if (ID_BUTTON..ID_BUTTON + ACTIONS.len()).contains(&i) && code == BN_CLICKED => press(ACTIONS[i - ID_BUTTON]),
                i if (ID_SIZE..ID_SIZE + 8).contains(&i) && code == BN_CLICKED => {
                    with(|u| u.s.select(i - ID_SIZE));
                    render();
                }
                _ => {}
            }
            0
        }
        WM_TIMER if wparam == TIMER_TICK => {
            if with(|u| u.s.tick()).unwrap_or(false) {
                render();
            }
            0
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            let dc = wparam as HDC;
            let (dark, bg, notice, tone) = with(|u| (u.dark, u.bg, u.notice, u.tone)).unwrap_or((false, std::ptr::null_mut(), std::ptr::null_mut(), None));
            let is_notice = lparam as HWND == notice && !notice.is_null();
            let colour = match (is_notice, tone, dark) {
                (true, Some(Tone::Error), false) => Some(0x0000_00C0),
                (true, Some(Tone::Error), true) => Some(0x0080_80FF),
                (true, Some(Tone::Warning), false) => Some(0x0000_5A9D),
                (true, Some(Tone::Warning), true) => Some(0x0040_C0FF),
                (true, Some(Tone::Good), false) => Some(0x0000_7A10),
                (true, Some(Tone::Good), true) => Some(0x0060_D070),
                (_, _, true) => Some(0x00F0_F0F0),
                _ => None,
            };
            // Light (and high contrast): the system's window colours, so the text sits on the window's own background
            // rather than the dialog grey DefWindowProc paints behind a static control.
            let colour = if high_contrast() { None } else { colour }; // high contrast: the person's colours only
            SetTextColor(dc, colour.unwrap_or_else(|| GetSysColor(COLOR_WINDOWTEXT)));
            SetBkMode(dc, TRANSPARENT as i32);
            if dark {
                return bg as LRESULT;
            }
            GetSysColorBrush(COLOR_WINDOW) as LRESULT
        }
        WM_ERASEBKGND => {
            let bg = with(|u| u.bg).unwrap_or(std::ptr::null_mut());
            let mut r: RECT = std::mem::zeroed();
            GetClientRect(hwnd, &mut r);
            FillRect(wparam as HDC, &r, if bg.is_null() { GetSysColorBrush(COLOR_WINDOW) } else { bg });
            1
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            with(|u| u.s.close());
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// One JSON line per control, read back from the windows (class, text, enabled, checked, tab stop, default).
unsafe fn dump(win: HWND) {
    let mut c = GetWindow(win, GW_CHILD);
    while !c.is_null() {
        let mut cls = [0u16; 64];
        let n = GetClassNameW(c, cls.as_mut_ptr(), cls.len() as i32);
        let class = String::from_utf16_lossy(&cls[..n.max(0) as usize]);
        let len = GetWindowTextLengthW(c);
        let mut t = vec![0u16; len as usize + 1];
        GetWindowTextW(c, t.as_mut_ptr(), t.len() as i32);
        let text = String::from_utf16_lossy(&t[..len as usize]);
        let style = GetWindowLongW(c, GWL_STYLE) as u32;
        let checked = class.eq_ignore_ascii_case("button") && SendMessageW(c, BM_GETCHECK, 0, 0) == BST_CHECKED as isize;
        let kind = if class.eq_ignore_ascii_case("button") {
            match style & 0xF {
                x if x == BS_AUTORADIOBUTTON as u32 => "radio",
                x if x == BS_DEFPUSHBUTTON as u32 => "default-button",
                _ => "button",
            }
        } else {
            &class
        };
        // Where it is in the window's picture (`--shot` draws the whole window, frame included, from its top-left).
        let (mut wr, mut cr) = (std::mem::zeroed::<RECT>(), std::mem::zeroed::<RECT>());
        GetWindowRect(win, &mut wr);
        GetWindowRect(c, &mut cr);
        let rect = [cr.left - wr.left, cr.top - wr.top, cr.right - cr.left, cr.bottom - cr.top];
        println!("{}", serde_json::json!({"class": class, "kind": kind, "text": text, "enabled": IsWindowEnabled(c) != 0, "checked": checked, "tabstop": style & WS_TABSTOP != 0, "group": style & WS_GROUP != 0, "rect": rect}));
        c = GetWindow(c, GW_HWNDNEXT);
    }
}

/// One JSON line per control as Windows' accessibility interface sees it (MSAA through oleacc, what Narrator and other
/// screen readers read for these standard controls): its name, role, state and description, in tab order. oleacc is
/// loaded here only, at run time, so neither the resident nor this window's normal use loads it.
unsafe fn dump_accessible(win: HWND) {
    type Afw = unsafe extern "system" fn(HWND, u32, *const GUID, *mut *mut core::ffi::c_void) -> i32;
    let ole = LoadLibraryW(wide("ole32.dll").as_ptr());
    if let Some(f) = GetProcAddress(ole, c"CoInitializeEx".as_ptr().cast()) {
        let init: unsafe extern "system" fn(*const core::ffi::c_void, u32) -> i32 = std::mem::transmute(f);
        init(std::ptr::null(), 2);
    }
    let acc = LoadLibraryW(wide("oleacc.dll").as_ptr());
    let Some(f) = GetProcAddress(acc, c"AccessibleObjectFromWindow".as_ptr().cast()) else {
        println!("{}", serde_json::json!({"accessible": "oleacc.dll is not available"}));
        return;
    };
    let afw: Afw = std::mem::transmute(f);
    // IID_IAccessible {618736E0-3C3D-11CF-810C-00AA00389B71}
    let iid = GUID { data1: 0x618736E0, data2: 0x3C3D, data3: 0x11CF, data4: [0x81, 0x0C, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71] };
    // A VARIANT of VT_I4 0 (CHILDID_SELF): 24 bytes, the type in the first two.
    let me: [u64; 3] = [3, 0, 0];
    let mut c = GetWindow(win, GW_CHILD);
    while !c.is_null() {
        let mut p: *mut core::ffi::c_void = std::ptr::null_mut();
        if afw(c, 0xFFFF_FFFC, &iid, &mut p) == 0 && !p.is_null() {
            let vt = *(p as *const *const usize);
            let slot = |i: usize| *vt.add(i);
            let bstr = |i: usize| -> Option<String> {
                let f: unsafe extern "system" fn(*mut core::ffi::c_void, *const [u64; 3], *mut *mut u16) -> i32 = std::mem::transmute(slot(i));
                let mut b: *mut u16 = std::ptr::null_mut();
                if f(p, &me, &mut b) != 0 || b.is_null() {
                    return None;
                }
                let mut n = 0;
                while *b.add(n) != 0 {
                    n += 1;
                }
                Some(String::from_utf16_lossy(std::slice::from_raw_parts(b, n)))
            };
            let var = |i: usize| -> Option<u32> {
                let f: unsafe extern "system" fn(*mut core::ffi::c_void, *const [u64; 3], *mut [u64; 3]) -> i32 = std::mem::transmute(slot(i));
                let mut out = [0u64; 3];
                (f(p, &me, &mut out) == 0).then_some(out[1] as u32)
            };
            let role = var(13);
            let state = var(14).unwrap_or(0);
            let role_name = match role {
                Some(0x29) => "static text",
                Some(0x2B) => "push button",
                Some(0x2D) => "radio button",
                Some(0x30) => "progress bar",
                Some(0x0A) => "client",
                _ => "other",
            };
            println!("{}", serde_json::json!({"msaa_role": role_name, "role_id": role, "name": bstr(10), "value": bstr(11), "description": bstr(12), "unavailable": state & 0x1 != 0, "checked": state & 0x10 != 0, "default": state & 0x100 != 0, "focusable": state & 0x10_0000 != 0, "focused": state & 0x4 != 0}));
            let release: unsafe extern "system" fn(*mut core::ffi::c_void) -> u32 = std::mem::transmute(slot(2));
            release(p);
        }
        c = GetWindow(c, GW_HWNDNEXT);
    }
}

/// Runs the window's messages for half a second, so it and every child control have painted (under Wine the X
/// server's expose events arrive after UpdateWindow has returned).
unsafe fn settle(win: HWND) {
    let end = std::time::Instant::now() + std::time::Duration::from_millis(500);
    let mut msg: MSG = std::mem::zeroed();
    while std::time::Instant::now() < end {
        while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        RedrawWindow(win, std::ptr::null(), std::ptr::null_mut(), RDW_UPDATENOW | RDW_ALLCHILDREN);
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

/// Writes the window's image as a 24-bit BMP (the whole window with its frame, as it is on screen).
unsafe fn shot(win: HWND, path: &str) -> bool {
    let mut r: RECT = std::mem::zeroed();
    GetWindowRect(win, &mut r);
    let (wd, ht) = (r.right - r.left, r.bottom - r.top);
    let screen = GetDC(std::ptr::null_mut());
    let dc = CreateCompatibleDC(screen);
    let bmp = CreateCompatibleBitmap(screen, wd, ht);
    let old = SelectObject(dc, bmp as HGDIOBJ);
    // The pixels on screen, from the window's own DC (frame included). PrintWindow was tried first: under Wine it
    // returns success having drawn only the last child control, and on Windows it needs every control to answer
    // WM_PRINT; the window is shown, unobscured (a test's own display), and has painted by now (see `settle`).
    let wdc = GetWindowDC(win);
    let ok = BitBlt(dc, 0, 0, wd, ht, wdc, 0, 0, SRCCOPY) != 0;
    ReleaseDC(win, wdc);
    let mut bi: BITMAPINFO = std::mem::zeroed();
    bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bi.bmiHeader.biWidth = wd;
    bi.bmiHeader.biHeight = ht;
    bi.bmiHeader.biPlanes = 1;
    bi.bmiHeader.biBitCount = 24;
    let stride = ((wd * 3 + 3) & !3) as usize;
    let mut px = vec![0u8; stride * ht as usize];
    GetDIBits(dc, bmp, 0, ht as u32, px.as_mut_ptr().cast(), &mut bi, DIB_RGB_COLORS);
    SelectObject(dc, old);
    DeleteObject(bmp as HGDIOBJ);
    DeleteDC(dc);
    ReleaseDC(std::ptr::null_mut(), screen);
    let mut f = Vec::with_capacity(54 + px.len());
    let size = 54 + px.len() as u32;
    f.extend_from_slice(b"BM");
    f.extend_from_slice(&size.to_le_bytes());
    f.extend_from_slice(&[0; 4]);
    f.extend_from_slice(&54u32.to_le_bytes());
    f.extend_from_slice(&40u32.to_le_bytes());
    f.extend_from_slice(&wd.to_le_bytes());
    f.extend_from_slice(&ht.to_le_bytes());
    f.extend_from_slice(&1u16.to_le_bytes());
    f.extend_from_slice(&24u16.to_le_bytes());
    f.extend_from_slice(&[0; 24]);
    f.extend_from_slice(&px);
    ok && std::fs::write(path, f).is_ok()
}

/// `dictation.exe engine-window [--demo NAME] [--appearance light|dark|high-contrast] [--shot FILE.bmp] [--dump]`; `host` is the
/// shell's (dictation's `local_engine::Win`), used unless a demo is named. Exit 0; 64 an unknown demo; 70 no window.
pub fn run(host: Option<Arc<dyn screen::Host>>, name: &str, args: &[String]) -> i32 {
    let flag = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();
    let session = match flag("--demo") {
        Some(d) => match screen::demo::session(&d, name) {
            Some(s) => s,
            None => {
                eprintln!("engine-window: no demo {d:?}; choose one of: {}", screen::demo::NAMES.join(", "));
                return 64;
            }
        },
        None => match host {
            Some(h) => Session::new(h, name),
            None => return 70,
        },
    };
    if flag("--appearance").as_deref() == Some("high-contrast") {
        FORCE_HIGH_CONTRAST.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    let dark = match flag("--appearance").as_deref() {
        Some("dark") => true,
        Some("high-contrast") => false,
        Some("light") => false,
        _ => read_dark() && !high_contrast(),
    };
    let shot_to = flag("--shot");
    let dumping = args.iter().any(|a| a == "--dump");
    // SAFETY: the Win32 calls below run on this thread, which owns every window they make; strings passed to them
    // outlive each call.
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let class = wide(concat!(dictation_core::identity_name!(), "-engine-window"));
        // One window at a time: an open one is brought forward (never for the record's demos).
        if flag("--demo").is_none() {
            let open = FindWindowW(class.as_ptr(), std::ptr::null());
            if !open.is_null() {
                ShowWindow(open, SW_RESTORE);
                SetForegroundWindow(open);
                return 0;
            }
        }
        crate::keyterm_panel::load_common_controls();
        if let Some(f) = GetProcAddress(LoadLibraryW(wide("comctl32.dll").as_ptr()), c"InitCommonControlsEx".as_ptr().cast()) {
            let init: unsafe extern "system" fn(*const INITCOMMONCONTROLSEX) -> i32 = std::mem::transmute(f);
            init(&INITCOMMONCONTROLSEX { dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_PROGRESS_CLASS | ICC_STANDARD_CLASSES });
        }
        let hinst = GetModuleHandleW(std::ptr::null());
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(proc_),
            hInstance: hinst,
            lpszClassName: class.as_ptr(),
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            ..std::mem::zeroed()
        };
        RegisterClassExW(&wc);
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let win = CreateWindowExW(WS_EX_CONTROLPARENT, class.as_ptr(), wide(name).as_ptr(), style, CW_USEDEFAULT, CW_USEDEFAULT, 600, 400, std::ptr::null_mut(), std::ptr::null_mut(), hinst, std::ptr::null());
        if win.is_null() {
            return 70;
        }
        let dpi = GetDpiForWindow(win).max(96);
        if dark {
            dark_title(win);
        }
        let bg = if dark { CreateSolidBrush(0x0020_2020) } else { std::ptr::null_mut() };
        UI.with(|u| {
            *u.borrow_mut() = Some(Ui { s: session, win, dpi, font: ui_font(dpi, 0, 100), bold: ui_font(dpi, 600, 100), heading: ui_font(dpi, 700, 140), dark, bg, notice: std::ptr::null_mut(), tone: None, progress: None, last: None, busy_timer: false })
        });
        render();
        if dumping {
            dump(win);
            dump_accessible(win);
        }
        if shot_to.is_some() || dumping {
            // Shown without taking the foreground (a test never takes the keyboard from whoever is at the PC).
            ShowWindow(win, SW_SHOWNOACTIVATE);
            UpdateWindow(win);
            settle(win);
            let ok = shot_to.as_deref().map(|p| shot(win, p)).unwrap_or(true);
            DestroyWindow(win);
            return if ok { 0 } else { 74 };
        }
        ShowWindow(win, SW_SHOW);
        SetForegroundWindow(win);
        UpdateWindow(win);
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            if IsDialogMessageW(win, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
    0
}
