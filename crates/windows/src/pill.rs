//! The pill: a small topmost, never-focused window near the bottom of the screen. Main thread
//! only; nothing runs while its view does not change (the recording view repaints at 10 Hz for
//! its level bars, the resident's meter timer, only while recording).
//!
//! What it shows and how it is laid out is pill_draw.rs (shared with the render tests, which
//! draw the same calls into PNGs); this file is the window: GDI, the pointer, the rename field,
//! the menu and the appearance.
//!
//! - The idle strip has two click targets: the display name (renames it in place) and the polish
//!   style (the "Polish styles" menu, `popup_menu`). A right click anywhere opens the menu, whose
//!   "Rename…" item is the keyboard and accessibility path to the same field. A click anywhere else
//!   (the free area) opens or closes the key-term panel beside the pill (item 571, keyterm_panel.rs;
//!   one hit test, `pill_draw::press_at`): on the idle strip and a failed dictation's message, never
//!   while a dictation runs. Recording, transcribing and hiding close the panel; it follows a drag.
//! - The pointer: WM_MOUSEMOVE and one TrackMouseEvent for the leave (events, no timer). Over a
//!   target the cursor is a hand and the target gets its hover fill and hint; elsewhere an arrow.
//! - Renaming: an EDIT control inside the name's target, the current name selected. Enter saves,
//!   Esc cancels, a click anywhere else saves (the field loses focus). The pill becomes the
//!   foreground window only while the field is open (WS_EX_NOACTIVATE refuses activation by a
//!   click, not SetForegroundWindow), and gives the foreground back to the window that had it.
//!   The dictation key still works while editing: the resident cancels the edit first
//!   (`cancel_rename`), so the dictation goes where it would have gone.
//! - Moving it (item 184, 2026-12-03): a press anywhere but the idle strip's name, in every view,
//!   goes to DragDetect (the system's drag rectangle, SM_CXDRAG x SM_CYDRAG). A press that leaves
//!   the rectangle with the button down drags the pill (the pointer captured, the window moved with
//!   it, no activation); a press released inside it is a click (on the style its menu, on the
//!   free area the key-term panel, item 571). The spot is the window's top-left corner when the drag ends, reported to the resident
//!   (`WM_PILL_MOVED`), which keeps it in the state folder (dictation-core's `pill_spot`) and hands
//!   it back at the next start (`set_spot`). Every view is placed at the spot, fitted inside the
//!   work area of the monitor it is on (`place`); a spot on a monitor that is gone falls back to the
//!   bottom centre of the primary work area. Without a spot the pill sits bottom centre as before.
//! - The appearance follows Windows' app mode (AppsUseLightTheme), read once and again when
//!   Windows broadcasts WM_SETTINGCHANGE "ImmersiveColorSet" (no poll).
//!
//! Drawn with GDI into a memory bitmap and copied in one BitBlt (no flicker at 10 Hz). The window
//! takes clicks but never activation (WM_MOUSEACTIVATE answers MA_NOACTIVATE) unless the rename
//! field is open, so a click on the recording pill does not take the keyboard from the app being
//! dictated into.

pub use crate::pill_draw::{MenuItem as Item, Tone, View};
use crate::pill_draw::{self as draw, Canvas, Font, Hit, Press, Rect, Rgb, Theme, Ui, BARS};
use crate::window::wide;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::Mutex;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{DragDetect, GetCapture, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_ESCAPE, VK_RETURN};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// The idle pill was clicked outside the name, or right-clicked: the resident opens the menu
/// (wParam/lParam: screen x, y).
pub const WM_PILL_CLICK: u32 = WM_APP + 5;
/// The name was clicked: the resident starts renaming (`begin_rename`).
pub const WM_PILL_RENAME: u32 = WM_APP + 6;
/// The rename field closed: wParam 1 with the typed name in `take_renamed`, 0 when cancelled.
pub const WM_PILL_RENAMED: u32 = WM_APP + 7;
/// The pointer came onto the pill: the resident shows the strip again (it re-reads the name,
/// so a name set by `dictation display-name set` shows before anyone clicks).
pub const WM_PILL_HOVER: u32 = WM_APP + 8;
/// A drag of the pill ended: the resident saves the spot (wParam: the left edge, lParam: the
/// top edge, both screen pixels as i32).
pub const WM_PILL_MOVED: u32 = WM_APP + 11;
/// The cancel control was clicked (item 473): the resident calls its `cancel` action. The pill
/// never takes the focus for it (WM_MOUSEACTIVATE answers MA_NOACTIVATE).
pub const WM_PILL_CANCEL: u32 = WM_APP + 13;
/// The field's own keys and focus, handled on the pill's procedure (never while the EDIT's
/// procedure is on the stack): wParam 0 cancel, 1 Enter, 2 focus lost.
const WM_EDIT_DONE: u32 = WM_APP + 9;
/// The EDIT control's id (WM_COMMAND's low word).
const EDIT_ID: usize = 1;
// The EDIT messages (winuser.h; windows-sys keeps them behind Win32_UI_Controls).
const EM_SETSEL: u32 = 0x00B1;
const EM_LIMITTEXT: u32 = 0x00C5;
const EM_SETMARGINS: u32 = 0x00D3;
/// TrackMouseEvent's leave notification (winuser.h; also behind Win32_UI_Controls).
const WM_MOUSELEAVE: u32 = 0x02A3;

static HWND_PILL: AtomicIsize = AtomicIsize::new(0);
static VIEW: Mutex<View> = Mutex::new(View::Hidden);
static UI: Mutex<Ui> = Mutex::new(Ui { hover: Hit::None, editing: false, edit_error: None, edit_preview: None, hover_cancel: false });
/// The last 24 level readings, newest last (recording only).
static LEVELS: Mutex<[f32; BARS]> = Mutex::new([0.0; BARS]);
static DARK: AtomicBool = AtomicBool::new(true);
/// The pointer is over the pill (TrackMouseEvent asked for its WM_MOUSELEAVE).
static TRACKING: AtomicBool = AtomicBool::new(false);
// The rename field while it is open: the EDIT, its original procedure, its font, its
// background brush, and the window that was in the foreground before it.
static EDIT: AtomicIsize = AtomicIsize::new(0);
static EDIT_PROC: AtomicIsize = AtomicIsize::new(0);
static EDIT_FONT: AtomicIsize = AtomicIsize::new(0);
static FIELD_BRUSH: AtomicIsize = AtomicIsize::new(0);
static PREV_FOREGROUND: AtomicIsize = AtomicIsize::new(0);
/// The foreground window when the menu opened (the menu makes the pill the foreground window,
/// so "Rename…" hands the keyboard back to this one).
static MENU_FOREGROUND: AtomicIsize = AtomicIsize::new(0);
static RENAMED: Mutex<Option<String>> = Mutex::new(None);
/// The pill's window title (screen readers read it): the display name.
static TITLE: Mutex<String> = Mutex::new(String::new());
/// The remembered spot (top-left, screen pixels), `None` until the person drags the pill.
static SPOT: Mutex<Option<(i32, i32)>> = Mutex::new(None);
/// A drag in progress: the pointer and the window's top-left when it began.
static DRAG: Mutex<Option<(i32, i32, i32, i32)>> = Mutex::new(None);
/// `[pill] placement = "behind"` (item 184): the pill stays at the bottom of the z-order, under
/// every window and above the desktop, instead of topmost.
static BEHIND: AtomicBool = AtomicBool::new(false);
/// The press was already handled as a click (DragDetect returned at its release), so the
/// WM_LBUTTONUP that may still follow does nothing.
static CLICK_TAKEN: AtomicBool = AtomicBool::new(false);

// COLORREF is 0x00BBGGRR.
const fn bgr(rgb: Rgb) -> u32 {
    ((rgb & 0xFF) << 16) | (rgb & 0xFF00) | ((rgb >> 16) & 0xFF)
}

fn theme() -> Theme {
    Theme::for_dark(DARK.load(Ordering::Relaxed))
}

/// Windows' app mode: dark unless AppsUseLightTheme is 1 (absent on old builds: dark, the
/// pill's look before it had a light one).
fn read_dark() -> bool {
    let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let name = wide("AppsUseLightTheme");
    let mut v: u32 = 0;
    let mut size = 4u32;
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_DWORD, std::ptr::null_mut(), (&mut v as *mut u32).cast(), &mut size) };
    !(r == 0 && v == 1)
}

/// pill_draw's canvas on a GDI device context; fonts made once per canvas.
struct Gdi {
    hdc: HDC,
    fonts: Vec<(Font, HFONT)>,
}

impl Gdi {
    fn new(hdc: HDC) -> Gdi {
        Gdi { hdc, fonts: Vec::new() }
    }
    fn font(&mut self, f: Font) -> HFONT {
        if let Some((_, h)) = self.fonts.iter().find(|(k, _)| *k == f) {
            return *h;
        }
        let h = make_font(f);
        self.fonts.push((f, h));
        h
    }
}

impl Drop for Gdi {
    fn drop(&mut self) {
        for (_, h) in self.fonts.drain(..) {
            unsafe {
                DeleteObject(h);
            }
        }
    }
}

fn dpi() -> i32 {
    unsafe { GetDpiForSystem() as i32 }
}

fn make_font(f: Font) -> HFONT {
    unsafe { CreateFontW(-(f.size * dpi() / 96), 0, 0, 0, f.weight as i32, 0, 0, 0, 1, 0, 0, 5, 0, wide("Segoe UI").as_ptr()) }
}

impl Canvas for Gdi {
    fn dpi(&self) -> i32 {
        dpi()
    }
    fn text_width(&mut self, f: Font, s: &str) -> i32 {
        let h = self.font(f);
        unsafe {
            let old = SelectObject(self.hdc, h);
            let w = wide(s);
            let mut sz: SIZE = std::mem::zeroed();
            GetTextExtentPoint32W(self.hdc, w.as_ptr(), (w.len() - 1) as i32, &mut sz);
            SelectObject(self.hdc, old);
            sz.cx
        }
    }
    fn line_height(&mut self, f: Font) -> i32 {
        let h = self.font(f);
        unsafe {
            let old = SelectObject(self.hdc, h);
            let mut tm: TEXTMETRICW = std::mem::zeroed();
            GetTextMetricsW(self.hdc, &mut tm);
            SelectObject(self.hdc, old);
            tm.tmHeight
        }
    }
    fn text(&mut self, f: Font, s: &str, x: i32, y: i32, color: Rgb) {
        let h = self.font(f);
        unsafe {
            let old = SelectObject(self.hdc, h);
            SetTextColor(self.hdc, bgr(color));
            let w = wide(s);
            TextOutW(self.hdc, x, y, w.as_ptr(), (w.len() - 1) as i32);
            SelectObject(self.hdc, old);
        }
    }
    fn fill(&mut self, r: Rect, color: Rgb) {
        unsafe {
            let b = CreateSolidBrush(bgr(color));
            FillRect(self.hdc, &RECT { left: r.left, top: r.top, right: r.right, bottom: r.bottom }, b);
            DeleteObject(b);
        }
    }
    fn round_rect(&mut self, r: Rect, radius: i32, fill: Rgb, edge: Rgb) {
        unsafe {
            let b = CreateSolidBrush(bgr(fill));
            let p = CreatePen(PS_SOLID, 1, bgr(edge));
            let (ob, op) = (SelectObject(self.hdc, b), SelectObject(self.hdc, p));
            RoundRect(self.hdc, r.left, r.top, r.right, r.bottom, radius, radius);
            SelectObject(self.hdc, ob);
            SelectObject(self.hdc, op);
            DeleteObject(b);
            DeleteObject(p);
        }
    }
    fn ellipse(&mut self, r: Rect, fill: Option<Rgb>, edge: Rgb, pen: i32) {
        unsafe {
            let b = fill.map(|c| CreateSolidBrush(bgr(c)));
            let p = CreatePen(PS_SOLID, pen.max(1), bgr(edge));
            let ob = SelectObject(self.hdc, b.unwrap_or(GetStockObject(NULL_BRUSH)));
            let op = SelectObject(self.hdc, p);
            Ellipse(self.hdc, r.left, r.top, r.right, r.bottom);
            SelectObject(self.hdc, ob);
            SelectObject(self.hdc, op);
            if let Some(b) = b {
                DeleteObject(b);
            }
            DeleteObject(p);
        }
    }
    fn line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, color: Rgb, pen: i32) {
        unsafe {
            // A cosmetic PS_SOLID pen wider than 1 has round ends.
            let p = CreatePen(PS_SOLID, pen.max(1), bgr(color));
            let op = SelectObject(self.hdc, p);
            MoveToEx(self.hdc, x0, y0, std::ptr::null_mut());
            LineTo(self.hdc, x1, y1);
            SelectObject(self.hdc, op);
            DeleteObject(p);
        }
    }
}

fn ui() -> Ui {
    UI.lock().map(|g| g.clone()).unwrap_or_default()
}

fn set_ui(f: impl FnOnce(&mut Ui)) {
    if let Ok(mut g) = UI.lock() {
        f(&mut g);
    }
}

fn view() -> View {
    VIEW.lock().map(|g| g.clone()).unwrap_or(View::Hidden)
}

/// The view's layout, measured on the screen's device context.
fn current_layout() -> draw::Layout {
    unsafe {
        let screen = GetDC(std::ptr::null_mut());
        let l = {
            let mut c = Gdi::new(screen);
            draw::layout(&mut c, &view(), &ui())
        };
        ReleaseDC(std::ptr::null_mut(), screen);
        l
    }
}

fn redraw() {
    unsafe {
        InvalidateRect(hwnd(), std::ptr::null(), 0);
    }
}

fn client_point(lparam: LPARAM) -> (i32, i32) {
    ((lparam & 0xFFFF) as i16 as i32, ((lparam >> 16) & 0xFFFF) as i16 as i32)
}

unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc: RECT = std::mem::zeroed();
            GetClientRect(hwnd, &mut rc);
            let mem = CreateCompatibleDC(hdc);
            let bmp = CreateCompatibleBitmap(hdc, rc.right, rc.bottom);
            let old = SelectObject(mem, bmp);
            SetBkMode(mem, TRANSPARENT as i32);
            let levels = LEVELS.lock().map(|g| *g).unwrap_or([0.0; BARS]);
            {
                let mut c = Gdi::new(mem);
                draw::paint(&mut c, Rect::new(0, 0, rc.right, rc.bottom), &view(), &ui(), &theme(), &levels);
            }
            BitBlt(hdc, 0, 0, rc.right, rc.bottom, mem, 0, 0, SRCCOPY);
            SelectObject(mem, old);
            DeleteObject(bmp);
            DeleteDC(mem);
            EndPaint(hwnd, &ps);
            0
        }
        WM_MOUSEACTIVATE => {
            if editing() {
                MA_ACTIVATE as LRESULT
            } else {
                MA_NOACTIVATE as LRESULT
            }
        }
        WM_LBUTTONDOWN => {
            // Every press starts afresh: a click DragDetect took earlier must not swallow this
            // press's release (the rename field's click-elsewhere save depends on it).
            CLICK_TAKEN.store(false, Ordering::Relaxed);
            if editing() {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            on_left_press(hwnd, lparam);
            0
        }
        WM_WINDOWPOSCHANGING if BEHIND.load(Ordering::Relaxed) => {
            let wp = lparam as *mut WINDOWPOS;
            if !wp.is_null() && (*wp).flags & SWP_NOZORDER == 0 {
                (*wp).hwndInsertAfter = HWND_BOTTOM;
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CAPTURECHANGED => {
            // The capture went elsewhere mid-drag (a dialog, Alt+Tab): the drag ends where it is.
            if DRAG.lock().map(|g| g.is_some()).unwrap_or(false) {
                end_drag(hwnd);
            }
            0
        }
        WM_MOUSEMOVE if DRAG.lock().map(|g| g.is_some()).unwrap_or(false) => {
            drag_to_cursor(hwnd);
            0
        }
        WM_MOUSEMOVE => {
            if !TRACKING.swap(true, Ordering::Relaxed) {
                let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                TrackMouseEvent(&mut t);
                PostMessageW(crate::window::main_hwnd(), WM_PILL_HOVER, 0, 0);
            }
            if matches!(view(), View::Idle { .. }) && !editing() {
                let (x, y) = client_point(lparam);
                let hit = current_layout().hit(x, y);
                if ui().hover != hit {
                    set_ui(|u| u.hover = hit);
                    redraw();
                }
            } else {
                let (x, y) = client_point(lparam);
                let on = current_layout().cancel_hit(x, y);
                if ui().hover_cancel != on {
                    set_ui(|u| u.hover_cancel = on);
                    redraw();
                }
            }
            0
        }
        WM_MOUSELEAVE => {
            TRACKING.store(false, Ordering::Relaxed);
            if ui().hover != Hit::None || ui().hover_cancel {
                set_ui(|u| {
                    u.hover = Hit::None;
                    u.hover_cancel = false;
                });
                redraw();
            }
            0
        }
        // A hand only over what a click does something to.
        // (Only for the pill itself: the rename field asks its parent first and keeps its I-beam.)
        WM_SETCURSOR if wparam as HWND == hwnd && (lparam & 0xFFFF) as u32 == HTCLIENT => {
            let mut p: POINT = std::mem::zeroed();
            GetCursorPos(&mut p);
            ScreenToClient(hwnd, &mut p);
            let l = current_layout();
            let target = (matches!(view(), View::Idle { .. }) && !editing() && l.hit(p.x, p.y) != Hit::None) || l.cancel_hit(p.x, p.y);
            SetCursor(LoadCursorW(std::ptr::null_mut(), if target { IDC_HAND } else { IDC_ARROW }));
            1
        }
        WM_LBUTTONUP if DRAG.lock().map(|g| g.is_some()).unwrap_or(false) => {
            end_drag(hwnd);
            0
        }
        WM_LBUTTONUP if CLICK_TAKEN.swap(false, Ordering::Relaxed) => 0,
        WM_LBUTTONUP | WM_RBUTTONUP => {
            if editing() {
                // A click on the pill outside the field: as a click anywhere else, it saves.
                PostMessageW(hwnd, WM_EDIT_DONE, 2, 0);
            } else if msg == WM_LBUTTONUP {
                let (x, y) = client_point(lparam);
                match draw::press_at(&view(), &current_layout(), x, y) {
                    Press::Rename => {
                        PostMessageW(crate::window::main_hwnd(), WM_PILL_RENAME, 0, 0);
                    }
                    Press::Style => {
                        let mut p: POINT = std::mem::zeroed();
                        GetCursorPos(&mut p);
                        PostMessageW(crate::window::main_hwnd(), WM_PILL_CLICK, p.x as usize, p.y as isize);
                    }
                    Press::Free => panel_clicked(),
                    Press::Cancel => {}
                }
            } else if matches!(view(), View::Idle { .. }) {
                // A right click anywhere on the idle strip: the menu.
                let mut p: POINT = std::mem::zeroed();
                GetCursorPos(&mut p);
                PostMessageW(crate::window::main_hwnd(), WM_PILL_CLICK, p.x as usize, p.y as isize);
            }
            0
        }
        WM_COMMAND if (wparam & 0xFFFF) == EDIT_ID && ((wparam >> 16) & 0xFFFF) as u32 == EN_CHANGE => {
            // Says at once why the typed name cannot be saved (the hint column).
            let err = dictation_core::display_name::parse(&edit_text()).err().map(|e| e.text());
            if ui().edit_error != err {
                set_ui(|u| u.edit_error = err);
                // The hint column's width follows its longest text, the refusal included.
                place();
            }
            0
        }
        WM_CTLCOLOREDIT => {
            let hdc = wparam as HDC;
            let th = theme();
            SetTextColor(hdc, bgr(th.fg));
            SetBkColor(hdc, bgr(th.field));
            FIELD_BRUSH.load(Ordering::Relaxed) as LRESULT
        }
        WM_EDIT_DONE => {
            if editing() {
                match wparam {
                    0 => close_edit(false, true),
                    _ => {
                        let typed = edit_text();
                        match dictation_core::display_name::parse(&typed) {
                            Ok(_) => {
                                if let Ok(mut g) = RENAMED.lock() {
                                    *g = Some(typed);
                                }
                                close_edit(true, true);
                            }
                            // Enter on a refused name: the field stays, the hint (in red) says why.
                            Err(_) if wparam == 1 => {}
                            // Focus gone with a refused name: nothing saved.
                            Err(_) => close_edit(false, true),
                        }
                    }
                }
            }
            0
        }
        // Alt+F4 while the field has the keyboard: close the field, never the pill.
        WM_CLOSE => {
            cancel_rename();
            0
        }
        WM_SETTINGCHANGE => {
            let what = lparam as *const u16;
            if !what.is_null() {
                let n = (0..64).take_while(|&i| *what.add(i) != 0).count();
                if String::from_utf16_lossy(std::slice::from_raw_parts(what, n)) == "ImmersiveColorSet" {
                    let dark = read_dark();
                    if DARK.swap(dark, Ordering::Relaxed) != dark {
                        crate::logf!("[pill] appearance: {}", if dark { "dark" } else { "light" });
                        set_field_brush();
                        redraw();
                    }
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        // Explorer's TaskbarCreated reaches top-level windows only: on to the resident's
        // message-only window, which puts the notification-area icon back (tray.rs).
        m if crate::tray::is_taskbar_created(m) => {
            PostMessageW(crate::window::main_hwnd(), m, 0, 0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// The EDIT's own procedure, in front of the system's: Enter and Esc, and losing the focus.
unsafe extern "system" fn edit_proc(h: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let pill = hwnd();
    match msg {
        WM_KEYDOWN if wparam == VK_RETURN as usize => {
            PostMessageW(pill, WM_EDIT_DONE, 1, 0);
            return 0;
        }
        WM_KEYDOWN if wparam == VK_ESCAPE as usize => {
            PostMessageW(pill, WM_EDIT_DONE, 0, 0);
            return 0;
        }
        // Their characters would beep in a single-line EDIT.
        WM_CHAR if wparam == 0x0D || wparam == 0x1B => return 0,
        WM_KILLFOCUS if editing() => {
            PostMessageW(pill, WM_EDIT_DONE, 2, 0);
        }
        _ => {}
    }
    let orig: WNDPROC = std::mem::transmute(EDIT_PROC.load(Ordering::Relaxed));
    CallWindowProcW(orig, h, msg, wparam, lparam)
}

/// A left press outside the rename field. The idle strip's name keeps its own click (renaming
/// starts at the release); anywhere else DragDetect decides between a drag and a click.
unsafe fn on_left_press(hwnd: HWND, lparam: LPARAM) {
    let (x, y) = client_point(lparam);
    let press = draw::press_at(&view(), &current_layout(), x, y);
    if press == Press::Rename {
        return;
    }
    // The cancel control acts on the press (no drag starts from it); its release is swallowed.
    if press == Press::Cancel {
        CLICK_TAKEN.store(true, Ordering::Relaxed);
        PostMessageW(crate::window::main_hwnd(), WM_PILL_CANCEL, 0, 0);
        return;
    }
    let mut at = POINT { x, y };
    ClientToScreen(hwnd, &mut at);
    if DragDetect(hwnd, at) != 0 {
        let mut r: RECT = std::mem::zeroed();
        GetWindowRect(hwnd, &mut r);
        if let Ok(mut g) = DRAG.lock() {
            *g = Some((at.x, at.y, r.left, r.top));
        }
        SetCapture(hwnd);
        drag_to_cursor(hwnd);
        return;
    }
    // Released inside the drag rectangle: a click. DragDetect's own loop takes the release, so
    // the click is acted on here, once (CLICK_TAKEN covers a release that still arrives): the style
    // opens its menu, the free area the key-term panel.
    CLICK_TAKEN.store(true, Ordering::Relaxed);
    if press == Press::Style {
        let mut p: POINT = std::mem::zeroed();
        GetCursorPos(&mut p);
        PostMessageW(crate::window::main_hwnd(), WM_PILL_CLICK, p.x as usize, p.y as isize);
    } else {
        panel_clicked();
    }
}

/// The pill's window (screen pixels).
fn window_rect() -> Rect {
    let mut r: RECT = unsafe { std::mem::zeroed() };
    // SAFETY: a plain call on the pill's own window.
    unsafe {
        GetWindowRect(hwnd(), &mut r);
    }
    Rect::new(r.left, r.top, r.right, r.bottom)
}

/// A click on the free area: the key-term panel opens beside the pill, or closes; on a view that
/// does not allow it (a dictation at work) an open panel closes and nothing opens.
fn panel_clicked() {
    if !draw::panel_allowed(&view()) {
        return crate::keyterm_panel::close();
    }
    crate::keyterm_panel::toggle(window_rect());
}

/// The key-term panel from the menu ("Key terms…", the keyboard path, and the only one when the pill
/// rests in the notification area): beside the pill when it shows, else at the menu's point.
pub fn open_keyterm_panel(x: i32, y: i32) {
    let at = if view() == View::Hidden { Rect::new(x - 1, y - 1, x + 1, y + 1) } else { window_rect() };
    if !crate::keyterm_panel::is_open() {
        crate::keyterm_panel::toggle(at);
    }
}

/// A point on the pill (client pixels) and where a left press there goes.
pub type PressPoint = (i32, i32, Press);

/// For probes (item 571): where a left press on the pill goes, at the cancel control's centre, the
/// name's, the style's and the first free point found scanning the pill (None where there is none).
pub fn probe_press_points() -> Vec<(&'static str, Option<PressPoint>)> {
    let (v, l) = (view(), current_layout());
    let centre = |r: Rect| (r.width() > 0).then(|| ((r.left + r.right) / 2, (r.top + r.bottom) / 2));
    let at = |p: Option<(i32, i32)>| p.map(|(x, y)| (x, y, draw::press_at(&v, &l, x, y)));
    let idle = matches!(v, View::Idle { .. });
    let free = (0..40).flat_map(|i| (0..8).map(move |j| (l.w * (2 * i + 1) / 80, l.h * (2 * j + 1) / 16))).find(|(x, y)| draw::press_at(&v, &l, *x, *y) == Press::Free);
    vec![("cancel", at(centre(l.cancel))), ("name", at(if idle { centre(l.name) } else { None })), ("style", at(if idle { centre(l.style) } else { None })), ("free", at(free))]
}

/// For probes: a click on the free area, as a press released inside the drag rectangle is.
pub fn probe_free_click() {
    panel_clicked();
}

/// For probes: the pill's window (screen pixels).
pub fn probe_frame() -> Rect {
    window_rect()
}

/// The window follows the pointer, by the offset the drag began with.
unsafe fn drag_to_cursor(hwnd: HWND) {
    let Some((cx, cy, wx, wy)) = DRAG.lock().ok().and_then(|g| *g) else { return };
    let mut p: POINT = std::mem::zeroed();
    GetCursorPos(&mut p);
    SetWindowPos(hwnd, std::ptr::null_mut(), wx + p.x - cx, wy + p.y - cy, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    crate::keyterm_panel::follow(window_rect());
}

/// The drag ended: the window fitted inside its monitor, the spot kept and reported.
unsafe fn end_drag(hwnd: HWND) {
    let was = DRAG.lock().ok().and_then(|mut g| g.take());
    if was.is_none() {
        return;
    }
    if GetCapture() == hwnd {
        ReleaseCapture();
    }
    let mut r: RECT = std::mem::zeroed();
    GetWindowRect(hwnd, &mut r);
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    let (x, y) = fit_spot((r.left, r.top), w, h).unwrap_or((r.left, r.top));
    if (x, y) != (r.left, r.top) {
        SetWindowPos(hwnd, std::ptr::null_mut(), x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        crate::keyterm_panel::follow(window_rect());
    }
    if let Ok(mut g) = SPOT.lock() {
        *g = Some((x, y));
    }
    PostMessageW(crate::window::main_hwnd(), WM_PILL_MOVED, x as isize as usize, y as isize);
}

/// Every monitor's work area (screen pixels; the resident is per-monitor DPI aware).
fn work_areas() -> Vec<dictation_core::pill_spot::Rect> {
    unsafe extern "system" fn each(m: HMONITOR, _dc: HDC, _r: *mut RECT, out: LPARAM) -> windows_sys::core::BOOL {
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(m, &mut mi) != 0 {
            let w = mi.rcWork;
            (*(out as *mut Vec<dictation_core::pill_spot::Rect>)).push(dictation_core::pill_spot::Rect { x: w.left as f64, y: w.top as f64, w: (w.right - w.left) as f64, h: (w.bottom - w.top) as f64 });
        }
        1
    }
    let mut v: Vec<dictation_core::pill_spot::Rect> = Vec::new();
    unsafe {
        EnumDisplayMonitors(std::ptr::null_mut(), std::ptr::null(), Some(each), &mut v as *mut _ as LPARAM);
    }
    v
}

/// Where a `w` x `h` pill goes for the spot `at`: inside the work area of its monitor, or `None`
/// when the spot shows too little on every monitor (dictation-core's rule; the minimum scaled to
/// the screen's DPI).
fn fit_spot(at: (i32, i32), w: i32, h: i32) -> Option<(i32, i32)> {
    let s = dpi() as f64 / 96.0;
    let (mw, mh) = dictation_core::pill_spot::MIN_VISIBLE;
    dictation_core::pill_spot::fit(dictation_core::pill_spot::Spot { x: at.0 as f64, top: at.1 as f64 }, w as f64, h as f64, &work_areas(), (mw * s, mh * s)).map(|(x, y)| (x.round() as i32, y.round() as i32))
}

/// `[pill] placement = "behind"`: the pill under every window (set before the first view).
pub fn set_behind(on: bool) {
    BEHIND.store(on, Ordering::Relaxed);
}

/// The spot the resident remembered (from the state folder at the start), before the first view.
pub fn set_spot(spot: Option<(i32, i32)>) {
    if let Ok(mut g) = SPOT.lock() {
        *g = spot;
    }
}

/// The remembered spot now.
pub fn spot() -> Option<(i32, i32)> {
    SPOT.lock().ok().and_then(|g| *g)
}

fn set_field_brush() {
    unsafe {
        let new = CreateSolidBrush(bgr(theme().field));
        let old = FIELD_BRUSH.swap(new as isize, Ordering::Relaxed);
        if old != 0 {
            DeleteObject(old as HGDIOBJ);
        }
    }
}

pub fn init() {
    DARK.store(read_dark(), Ordering::Relaxed);
    set_field_brush();
    unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let class = wide(concat!(dictation_core::identity_name!(), "-pill"));
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(proc_),
            hInstance: hinst,
            lpszClassName: class.as_ptr(),
            // WM_SETCURSOR picks the hand or the arrow.
            hCursor: std::ptr::null_mut(),
            ..std::mem::zeroed()
        };
        RegisterClassExW(&wc);
        let title = wide(dictation_core::display_name::DEFAULT);
        let h = CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED, class.as_ptr(), title.as_ptr(), WS_POPUP | WS_CLIPCHILDREN, 0, 0, 10, 10, std::ptr::null_mut(), std::ptr::null_mut(), hinst, std::ptr::null());
        if !h.is_null() {
            SetLayeredWindowAttributes(h, 0, 240, LWA_ALPHA);
            HWND_PILL.store(h as isize, Ordering::Relaxed);
        }
    }
}

fn hwnd() -> HWND {
    HWND_PILL.load(Ordering::Relaxed) as HWND
}

/// The name a view carries (the window title follows it).
fn view_name(v: &View) -> Option<&str> {
    match v {
        View::Idle { name, .. } | View::Recording { name, .. } | View::Message { name, .. } => Some(name),
        View::Hidden => None,
    }
}

/// Show a view: resize, bottom centre above the taskbar (while renaming, the left edge stays
/// put, so the field does not move under the pointer), paint now (the caller may block next:
/// the microphone waking up). The same view again only repaints. Any view but the idle strip
/// closes an open rename field first, unsaved.
pub fn show_view(v: View) {
    let h = hwnd();
    if h.is_null() {
        return;
    }
    if !matches!(v, View::Idle { .. }) && editing() {
        cancel_rename();
    }
    if v == View::Hidden {
        return hide();
    }
    // A dictation at work never shares the screen with the key-term panel (its delivery must not land in
    // it): a start closes it, as on the Mac and Linux; while recording a click may open it again (item 644),
    // and the end of the speech closes it.
    let starts = matches!(v, View::Recording { .. }) && !matches!(view(), View::Recording { .. });
    if starts || !draw::panel_allowed(&v) {
        crate::keyterm_panel::close();
    }
    if let Some(n) = view_name(&v) {
        if let Ok(mut t) = TITLE.lock() {
            if *t != n {
                *t = n.to_string();
                unsafe {
                    SetWindowTextW(h, wide(n).as_ptr());
                }
            }
        }
    }
    if let Ok(mut g) = VIEW.lock() {
        *g = v;
    }
    place();
}

/// Size and place the window for the current view and state, and paint it.
fn place() {
    let h = hwnd();
    let l = current_layout();
    unsafe {
        let mut work: RECT = std::mem::zeroed();
        SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut work as *mut RECT).cast(), 0);
        let mut x = work.left + (work.right - work.left - l.w) / 2;
        let mut y = work.bottom - l.h - draw::px(&Gdi::new(std::ptr::null_mut()), 24);
        // The remembered spot, fitted inside its monitor's work area (a wider view slides in;
        // the spot itself stays as the person left it). Mid-drag (a view changing while the
        // person drags, the recording clock) the window stays under the pointer.
        if let Some(at) = spot().and_then(|s| fit_spot(s, l.w, l.h)) {
            (x, y) = at;
        }
        if DRAG.lock().map(|g| g.is_some()).unwrap_or(false) {
            let mut now: RECT = std::mem::zeroed();
            GetWindowRect(h, &mut now);
            (x, y) = (now.left, now.top);
        }
        // While renaming, the field must not move under the pointer: the left edge stays (and the
        // top too when the pill sits at a remembered spot), fitted inside its monitor.
        if editing() {
            let mut now: RECT = std::mem::zeroed();
            GetWindowRect(h, &mut now);
            if spot().is_some() {
                (x, y) = fit_spot((now.left, now.top), l.w, l.h).unwrap_or((now.left, now.top));
            } else {
                x = now.left.min(work.right - l.w).max(work.left);
            }
        }
        // Behind: HWND_BOTTOM ("If the hWnd parameter identifies a topmost window, the window loses
        // its topmost status and is placed at the bottom of all other windows"); WM_WINDOWPOSCHANGING
        // keeps it there when anything (the menu's SetForegroundWindow) would raise it.
        let after = if BEHIND.load(Ordering::Relaxed) { HWND_BOTTOM } else { HWND_TOPMOST };
        SetWindowPos(h, after, x, y, l.w, l.h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        crate::keyterm_panel::follow(Rect::new(x, y, x + l.w, y + l.h));
        let rgn = CreateRoundRectRgn(0, 0, l.w + 1, l.h + 1, l.corner, l.corner);
        SetWindowRgn(h, rgn, 1);
        let e = EDIT.load(Ordering::Relaxed) as HWND;
        if !e.is_null() {
            let lh = {
                let screen = GetDC(std::ptr::null_mut());
                let v = Gdi::new(screen).line_height(draw::FIELD_FONT);
                ReleaseDC(std::ptr::null_mut(), screen);
                v
            };
            let top = (l.edit.top + l.edit.bottom - lh) / 2;
            MoveWindow(e, l.edit.left, top, l.edit.width(), lh, 1);
        }
        InvalidateRect(h, std::ptr::null(), 0);
        UpdateWindow(h);
    }
}

/// The view on screen now (Hidden when none).
pub fn current_view() -> View {
    view()
}

/// One level reading (the recorder's last 100 ms peak), then repaint the recording view's bars.
pub fn push_level(level: f32) {
    if let Ok(mut g) = LEVELS.lock() {
        g.rotate_left(1);
        g[BARS - 1] = level;
    }
    if matches!(view(), View::Recording { .. }) {
        redraw();
    }
}

pub fn clear_levels() {
    if let Ok(mut g) = LEVELS.lock() {
        *g = [0.0; BARS];
    }
}

pub fn hide() {
    if editing() {
        cancel_rename();
    }
    crate::keyterm_panel::close();
    if let Ok(mut g) = VIEW.lock() {
        *g = View::Hidden;
    }
    let h = hwnd();
    if !h.is_null() {
        unsafe {
            ShowWindow(h, SW_HIDE);
        }
    }
}

// ── Renaming in place ─────────────────────────────────────────────────────────────

/// The rename field is open.
pub fn editing() -> bool {
    EDIT.load(Ordering::Relaxed) != 0
}

fn edit_text() -> String {
    let e = EDIT.load(Ordering::Relaxed) as HWND;
    if e.is_null() {
        return String::new();
    }
    unsafe {
        let n = GetWindowTextLengthW(e).max(0) as usize;
        let mut buf = vec![0u16; n + 1];
        let got = GetWindowTextW(e, buf.as_mut_ptr(), buf.len() as i32).max(0) as usize;
        String::from_utf16_lossy(&buf[..got])
    }
}

/// Opens the rename field on the idle strip with `current` selected (a click on the name, or
/// the menu's "Rename…"). Nothing when the strip is not showing.
pub fn begin_rename(current: &str) {
    let h = hwnd();
    if h.is_null() || editing() || !matches!(view(), View::Idle { .. }) {
        return;
    }
    set_ui(|u| {
        u.editing = true;
        u.hover = Hit::None;
        u.edit_error = None;
    });
    unsafe {
        let fg = GetForegroundWindow();
        let prev = if fg == h { MENU_FOREGROUND.load(Ordering::Relaxed) as HWND } else { fg };
        PREV_FOREGROUND.store(prev as isize, Ordering::Relaxed);
        let class = wide("EDIT");
        let text = wide(current);
        let hinst = GetModuleHandleW(std::ptr::null());
        let e = CreateWindowExW(0, class.as_ptr(), text.as_ptr(), WS_CHILD | WS_VISIBLE | ES_AUTOHSCROLL as u32 | ES_LEFT as u32, 0, 0, 10, 10, h, EDIT_ID as HMENU, hinst, std::ptr::null());
        if e.is_null() {
            crate::logf!("[pill] the rename field could not be created ({})", GetLastError());
            set_ui(|u| u.editing = false);
            return;
        }
        let font = make_font(draw::FIELD_FONT);
        EDIT_FONT.store(font as isize, Ordering::Relaxed);
        SendMessageW(e, WM_SETFONT, font as usize, 0);
        SendMessageW(e, EM_SETMARGINS, (EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize, 0);
        // Graphemes are counted on save (parse); this only stops a runaway paste.
        SendMessageW(e, EM_LIMITTEXT, dictation_core::display_name::MAX_NAME_CHARS * 8, 0);
        let orig = SetWindowLongPtrW(e, GWLP_WNDPROC, edit_proc as *const () as isize);
        EDIT_PROC.store(orig, Ordering::Relaxed);
        EDIT.store(e as isize, Ordering::Relaxed);
        place();
        SendMessageW(e, EM_SETSEL, 0, -1);
        // The person just clicked the pill (or picked "Rename…" from its menu), so Windows
        // lets it take the foreground; WS_EX_NOACTIVATE refuses only activation by a click.
        SetForegroundWindow(h);
        if GetForegroundWindow() != h {
            // Windows' foreground lock refused: typing would go to the other app, so no field.
            crate::logf!("[pill] renaming: Windows did not give the pill the keyboard; field closed");
            close_edit(false, false);
            return;
        }
        SetFocus(e);
    }
    crate::logf!("[pill] renaming: field open");
}

/// Closes the field, unsaved (the dictation key, or another view replacing the strip). The
/// resident is told (WM_PILL_RENAMED 0).
pub fn cancel_rename() {
    if editing() {
        close_edit(false, true);
    }
}

/// The name typed into the field that just closed with a save (once).
pub fn take_renamed() -> Option<String> {
    RENAMED.lock().ok().and_then(|mut g| g.take())
}

fn close_edit(saved: bool, give_back_focus: bool) {
    let e = EDIT.swap(0, Ordering::Relaxed) as HWND;
    if e.is_null() {
        return;
    }
    set_ui(|u| {
        u.editing = false;
        u.edit_error = None;
    });
    unsafe {
        // Hand the keyboard back before the field goes, to the window that had it, unless the
        // field closed because the person clicked another window (that window has it now, so
        // the pill is no longer the foreground window).
        let prev = PREV_FOREGROUND.swap(0, Ordering::Relaxed) as HWND;
        if give_back_focus && GetForegroundWindow() == hwnd() && !prev.is_null() && IsWindow(prev) != 0 {
            SetForegroundWindow(prev);
        }
        DestroyWindow(e);
        let f = EDIT_FONT.swap(0, Ordering::Relaxed);
        if f != 0 {
            DeleteObject(f as HGDIOBJ);
        }
        PostMessageW(crate::window::main_hwnd(), WM_PILL_RENAMED, saved as usize, 0);
    }
    crate::logf!("[pill] renaming: field closed, {}", if saved { "saved" } else { "not saved" });
}

/// Pops up a menu at the screen point and returns the chosen command's id (0: none). The pill
/// becomes the foreground window for the menu's life, as TrackPopupMenu requires (the person
/// clicked it, so Windows allows it).
pub fn popup_menu(items: &[Item], x: i32, y: i32) -> u32 {
    let h = hwnd();
    unsafe {
        let m = CreatePopupMenu();
        for it in items {
            match it {
                Item::Header(t) => {
                    let w = wide(t);
                    AppendMenuW(m, MF_STRING | MF_DISABLED | MF_GRAYED, 0, w.as_ptr());
                }
                Item::Separator => {
                    AppendMenuW(m, MF_SEPARATOR, 0, std::ptr::null());
                }
                Item::Command { id, label, checked } => {
                    let w = wide(label);
                    AppendMenuW(m, MF_STRING | if *checked { MF_CHECKED } else { MF_UNCHECKED }, *id as usize, w.as_ptr());
                }
            }
        }
        let fg = GetForegroundWindow();
        if fg != h {
            MENU_FOREGROUND.store(fg as isize, Ordering::Relaxed);
        }
        SetForegroundWindow(h);
        let id = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_CENTERALIGN, x, y, 0, h, std::ptr::null());
        PostMessageW(h, WM_NULL, 0, 0);
        DestroyMenu(m);
        // The pill took the foreground for the menu: hand it back, so the next dictation pastes
        // into the person's window, not the pill ("Rename…" takes it again for its field).
        let prev = MENU_FOREGROUND.load(Ordering::Relaxed) as HWND;
        if GetForegroundWindow() == h && !prev.is_null() && IsWindow(prev) != 0 {
            SetForegroundWindow(prev);
        }
        id as u32
    }
}
