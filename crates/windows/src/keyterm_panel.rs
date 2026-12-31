//! The key-term panel on Windows (item 571, the Mac's item 567): a click on the idle pill's free area
//! opens a panel beside it listing every keyterm the dictation uses, sortable, with add, change and
//! remove in place, the count against the cap, and a choice of which term to drop when the list is
//! full. The rules (what is listed, sorting, what a change writes, refusals, the full list) are
//! dictation-core's `keyterm_panel`, the same on every system; this file only draws them, with a
//! ComCtl32 ListView (report view, virtual rows, in-place label editing) and an add row. No web view.
//!
//! MEMORY FIRST. The panel runs in a single-use process of this binary (`dictation --keyterms-panel`),
//! as the folder picker does (folder_pick.rs): the resident holds a pipe, a pid and a waiting thread
//! while it is open and nothing after. ComCtl32 is never imported by the exe (it would load into the
//! resident at every start): the helper alone loads version 6 at run time, under an activation context
//! made from the exe's second manifest resource (`KEYTERM_PANEL_MANIFEST_ID`, crates/inkwire/build.rs),
//! and calls `InitCommonControlsEx` through `GetProcAddress`; the same goes for uxtheme's Explorer look.
//!
//! THE KEYBOARD. Unlike the Mac's non-activating panel, a Windows window that takes typing is the
//! foreground window: the resident lets the helper take the foreground (`AllowSetForegroundWindow`;
//! the click on the pill was the resident's input), and the helper gives it back to the window that
//! had it when it closes, unless the person moved on to another window (a click elsewhere closes the
//! panel, as a drop-down does). A dictation start closes it (pill.rs), so a delivery never lands in it.
//!
//! A change is written at once (the dictation reads the files at its next use) and committed on a
//! thread as the Snippets app's Keyterms view does (`chore(keyterms): …`, `Edited-By: keyterm-panel`,
//! pushed); closing waits for a commit in flight (at most `COMMIT_WAIT_S`) before the helper exits.
//!
//! The protocol: the resident writes `pill L T R B` (the pill's window, screen pixels) first, then
//! again when the pill moves, and `close`. With `DICTATION_KEYTERM_PANEL_PROBE=1` the helper is shown
//! without taking the foreground and also takes the Mac's test commands (`add`, `change`, `kind`,
//! `remove`, `drop`, `cancel`, `sort`, `dump`; `keys`, `ctrlv` and `clip-restore` for a paste at once,
//! item 668), each acting through the same functions a click or a key does, and answers each with one
//! JSON line on stdout, the Mac's fields.

use crate::keyterm_panel_model::{self as model, Line};
use crate::pill_draw::Rect;
use crate::window::wide;
use dictation_core::keyterm_panel::{self as kp, Session, SortBy};
use std::cell::{Cell, RefCell};
use std::io::{BufRead, Write};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;
use windows_sys::core::w;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::ApplicationInstallationAndServicing::{ActivateActCtx, CreateActCtxW, ACTCTXW};
use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX, PROCESS_MEMORY_COUNTERS_EX2};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi, SetProcessDpiAwarenessContext, SystemParametersInfoForDpi, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, SetFocus, VK_DELETE, VK_F2, VK_RETURN};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// The exe's resource holding the ComCtl32 version 6 manifest (crates/inkwire/build.rs writes it; an
/// id the loader never applies by itself, so only the helper's activation context uses it).
pub const KEYTERM_PANEL_MANIFEST_ID: u16 = 101;

// ── the resident's side ─────────────────────────────────────────────────────────

/// The open panel: the helper's stdin and its pid.
static OPEN: Mutex<Option<(ChildStdin, u32)>> = Mutex::new(None);
/// When the last panel closed (`model::may_open`).
static CLOSED_AT: Mutex<Option<Instant>> = Mutex::new(None);
/// The helper whose window is gone (its standard output closed), though it may still wait for a commit.
static HIDDEN: Mutex<Option<u32>> = Mutex::new(None);

/// Before a delivery pastes: an open panel (opened during the recording, item 644) is closed, its window
/// gone and the foreground given back, so the paste lands in the window the person was in. The pill
/// closes it when the speech is finished; this waits, bounded by [`model::HIDE_WAIT_MS`], for the
/// helper to say its window is gone. None when no panel was open; else whether it went in time and
/// the milliseconds waited.
pub fn hide_before_delivery() -> Option<(bool, u128)> {
    let pid = OPEN.lock().ok().and_then(|g| g.as_ref().map(|(_, p)| *p))?;
    close();
    let t0 = Instant::now();
    while t0.elapsed().as_millis() < u128::from(model::HIDE_WAIT_MS) {
        let hidden = HIDDEN.lock().map(|h| *h == Some(pid)).unwrap_or(true);
        if hidden || !is_open() {
            let ms = t0.elapsed().as_millis();
            crate::logf!("[keyterm-panel] gone before the delivery ({ms} ms)");
            return Some((true, ms));
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    crate::logf!("[keyterm-panel] still on screen after {} ms; delivering anyway", model::HIDE_WAIT_MS);
    Some((false, t0.elapsed().as_millis()))
}

pub fn is_open() -> bool {
    OPEN.lock().map(|g| g.is_some()).unwrap_or(false)
}

/// The open panel's process id (probes).
pub fn helper_pid() -> Option<u32> {
    OPEN.lock().ok().and_then(|g| g.as_ref().map(|(_, p)| *p))
}

fn send_line(line: &str) -> bool {
    let Ok(mut g) = OPEN.lock() else { return false };
    let Some((stdin, _)) = g.as_mut() else { return false };
    stdin.write_all(format!("{line}\n").as_bytes()).and_then(|_| stdin.flush()).is_ok()
}

/// Closes the panel (a dictation starts, the pill hides, a second click on the pill).
pub fn close() {
    if is_open() {
        send_line("close");
    }
}

/// The pill moved: the panel follows.
pub fn follow(pill: Rect) {
    if is_open() {
        send_line(&model::pill_line(pill));
    }
}

/// A click on the pill's free area: opens the panel beside the pill at `pill` (its window, screen
/// pixels), or closes it when it is open.
pub fn toggle(pill: Rect) {
    if is_open() {
        return close();
    }
    if !model::may_open(CLOSED_AT.lock().ok().and_then(|g| g.map(|t| t.elapsed().as_millis()))) {
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return crate::logf!("[keyterm-panel] no path to this binary") };
    let mut child = match Command::new(&exe).arg(model::HELPER_ARG).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn() {
        Ok(c) => c,
        Err(e) => return crate::logf!("[keyterm-panel] helper failed to start: {e}"),
    };
    let Some(mut stdin) = child.stdin.take() else { return };
    // SAFETY: a plain call; the click on the pill was this process's input, so it may pass the
    // foreground on to the helper, which takes it for the typing. Before the helper gets its input
    // line: it builds its window and calls SetForegroundWindow once it has read it, and a call that
    // came first would be refused (the window flashes on the taskbar and the typing stays where it was).
    unsafe {
        AllowSetForegroundWindow(child.id());
    }
    if stdin.write_all(format!("{}\n", model::pill_line(pill)).as_bytes()).and_then(|_| stdin.flush()).is_err() {
        let _ = child.kill();
        let _ = child.wait();
        return crate::logf!("[keyterm-panel] helper did not take its input");
    }
    let pid = child.id();
    if let Ok(mut g) = OPEN.lock() {
        *g = Some((stdin, pid));
    }
    crate::logf!("[keyterm-panel] open (pid {pid})");
    // Its standard output closes when its window is gone (hide_before_delivery).
    let stdout = child.stdout.take();
    let _ = std::thread::Builder::new().name("keyterm-panel-wait".into()).stack_size(64 * 1024).spawn(move || {
        if let Some(mut out) = stdout {
            let _ = std::io::copy(&mut out, &mut std::io::sink());
        }
        if let Ok(mut h) = HIDDEN.lock() {
            *h = Some(pid);
        }
        let status = child.wait();
        if let Ok(mut g) = OPEN.lock() {
            if g.as_ref().is_some_and(|(_, p)| *p == pid) {
                *g = None;
            }
        }
        if let Ok(mut c) = CLOSED_AT.lock() {
            *c = Some(Instant::now());
        }
        crate::logf!("[keyterm-panel] closed ({status:?})");
    });
}

/// A process's memory (KiB), as Windows counts it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Memory {
    /// The private working set, where Windows reports it (Windows 10 22H2 and later, `PROCESS_MEMORY_COUNTERS_EX2`).
    pub private_ws: Option<u64>,
    /// Private bytes (the commit charge).
    pub private: u64,
    pub working_set: u64,
}

impl Memory {
    /// The figure to compare: the private working set, else private bytes, else the working set
    /// (Wine reports neither private figure), with its name.
    pub fn headline(&self) -> (&'static str, u64) {
        match self.private_ws {
            Some(k) => ("private working set", k),
            None if self.private > 0 => ("private bytes", self.private),
            None => ("working set", self.working_set),
        }
    }
}

/// A process's memory; `pid` None: this one.
pub fn memory_kib(pid: Option<u32>) -> Option<Memory> {
    // SAFETY: a handle opened for querying only and closed after; each call gets a zeroed struct of
    // the size it names in `cb`.
    unsafe {
        let h = match pid {
            Some(p) => OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, p),
            None => GetCurrentProcess(),
        };
        if h.is_null() {
            return None;
        }
        let mut ex2: PROCESS_MEMORY_COUNTERS_EX2 = std::mem::zeroed();
        ex2.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32;
        let out = if K32GetProcessMemoryInfo(h, (&mut ex2 as *mut PROCESS_MEMORY_COUNTERS_EX2).cast::<PROCESS_MEMORY_COUNTERS>(), ex2.cb) != 0 && ex2.PrivateWorkingSetSize > 0 {
            Some(Memory { private_ws: Some(ex2.PrivateWorkingSetSize as u64 / 1024), private: ex2.PrivateUsage as u64 / 1024, working_set: ex2.WorkingSetSize as u64 / 1024 })
        } else {
            let mut ex: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
            ex.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
            (K32GetProcessMemoryInfo(h, (&mut ex as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(), ex.cb) != 0).then_some(Memory { private_ws: None, private: ex.PrivateUsage as u64 / 1024, working_set: ex.WorkingSetSize as u64 / 1024 })
        };
        if pid.is_some() {
            CloseHandle(h);
        }
        out
    }
}

// ── the helper's side (`dictation --keyterms-panel`) ─────────────────────────────

const ID_FIELD: usize = 11;
const ID_KIND: usize = 12;
const ID_ADD: usize = 13;
const ID_LIST: usize = 14;
const ID_REMOVE: usize = 15;
const ID_CANCEL: usize = 16;
const IDOK_: usize = 1;
const IDCANCEL_: usize = 2;
/// A line from the resident or a test (lParam: a `Box<String>`).
const WM_LINE: u32 = WM_APP + 40;
/// A commit finished (lParam: a `Box<Vec<GitResult>>`).
const WM_COMMITTED: u32 = WM_APP + 41;
/// A term edited in place, applied after the ListView's notification returns (lParam: `Box<(usize, String)>`).
const WM_CHANGE_TERM: u32 = WM_APP + 42;
/// The probe's state line, after what the command posted has run.
const WM_PROBE_DUMP: u32 = WM_APP + 43;
const TIMER_IDLE: usize = 1;
// The context menu's commands (the kind ids are 100 + its index in `kp::KINDS`).
const MENU_KIND: usize = 100;
const MENU_EDIT: usize = 110;
const MENU_REMOVE: usize = 111;
const SS_NOPREFIX: u32 = 0x80;
const LVSICF_NOSCROLL: isize = 2;

/// The windows (Copy, so no borrow is held while a control calls back).
#[derive(Clone, Copy)]
struct Hw {
    win: HWND,
    list: HWND,
    header: HWND,
    status: HWND,
    field: HWND,
    kind: HWND,
    remove: HWND,
    cancel: HWND,
}

struct State {
    s: Session,
    last_touch: Instant,
}

thread_local! {
    static HW: Cell<Option<Hw>> = const { Cell::new(None) };
    static ST: RefCell<Option<State>> = const { RefCell::new(None) };
}

static PANEL: AtomicIsize = AtomicIsize::new(0);
/// Commits in flight (a close waits for them).
static COMMITS: AtomicUsize = AtomicUsize::new(0);
static PROBE: AtomicBool = AtomicBool::new(false);
static PINNED: AtomicBool = AtomicBool::new(false);
static FINISHING: AtomicBool = AtomicBool::new(false);
/// The foreground window when the helper started: it gets the foreground back at a close.
static PREV_FOREGROUND: AtomicIsize = AtomicIsize::new(0);

fn hw() -> Option<Hw> {
    HW.with(Cell::get)
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    ST.with(|s| s.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn touch() {
    with(|u| u.last_touch = Instant::now());
}

fn text_of(h: HWND) -> String {
    // SAFETY: a buffer of the length the control reports, plus its terminator.
    unsafe {
        let n = GetWindowTextLengthW(h).max(0) as usize;
        let mut buf = vec![0u16; n + 1];
        let got = GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as i32).max(0) as usize;
        String::from_utf16_lossy(&buf[..got])
    }
}

fn set_text(h: HWND, s: &str) {
    if text_of(h) != s {
        // SAFETY: a NUL-terminated UTF-16 string that outlives the call.
        unsafe {
            SetWindowTextW(h, wide(s).as_ptr());
        }
    }
}

fn send(h: HWND, msg: u32, w: usize, l: isize) -> isize {
    // SAFETY: messages to this process's own windows, with arguments of the types each message documents.
    unsafe { SendMessageW(h, msg, w, l) }
}

/// The selected view row, if any.
fn selected() -> Option<usize> {
    let h = hw()?;
    usize::try_from(send(h.list, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize)).ok()
}

fn select(v: Option<usize>) {
    let Some(h) = hw() else { return };
    let mut item: LVITEMW = unsafe { std::mem::zeroed() };
    item.stateMask = LVIS_SELECTED | LVIS_FOCUSED;
    // Every row unselected (-1 is every item), then the one wanted.
    send(h.list, LVM_SETITEMSTATE, usize::MAX, (&mut item as *mut LVITEMW) as isize);
    if let Some(v) = v {
        item.state = LVIS_SELECTED | LVIS_FOCUSED;
        send(h.list, LVM_SETITEMSTATE, v, (&mut item as *mut LVITEMW) as isize);
        send(h.list, LVM_ENSUREVISIBLE, v, 0);
    }
}

/// Redraws everything from the session; `keep` selects that term afterwards.
fn refresh(keep: Option<String>) {
    let Some(h) = hw() else { return };
    let keep = keep.or_else(|| selected().and_then(|v| with(|u| u.s.row(v).map(|r| r.term.clone())).flatten()));
    let Some((header, status, len)) = with(|u| (u.s.header(), u.s.status.0.clone(), u.s.len())) else { return };
    set_text(h.header, &header);
    set_text(h.status, &status);
    // SAFETY: plain calls on this process's own windows.
    unsafe {
        InvalidateRect(h.status, std::ptr::null(), 1);
    }
    send(h.list, LVM_SETITEMCOUNT, len, LVSICF_NOSCROLL);
    unsafe {
        InvalidateRect(h.list, std::ptr::null(), 0);
    }
    let row = with(|u| keep.as_deref().and_then(|t| u.s.view_row(t))).flatten();
    let row = match row {
        Some(v) => Some(v),
        // Drop mode: the least used editable term is selected, ready to drop.
        None if with(|u| u.s.pending.is_some()).unwrap_or(false) => with(|u| (0..u.s.len()).find(|v| u.s.row(*v).is_some_and(|r| r.editable()))).flatten(),
        None => None,
    };
    select(row);
    update_buttons();
}

/// The bottom buttons (Remove, or "Drop and add" with Cancel while a full list waits for a drop) and
/// the header's sort arrow.
fn update_buttons() {
    let Some(h) = hw() else { return };
    let sel = selected();
    let Some((title, pending, editable, sort, asc)) = with(|u| (model::remove_title(u.s.pending.as_ref().map(|p| p.0.as_str())), u.s.pending.is_some(), sel.and_then(|v| u.s.row(v)).is_some_and(|r| r.editable()), u.s.sort, u.s.ascending)) else { return };
    set_text(h.remove, &title);
    // SAFETY: plain calls on this process's own windows; HDITEMW is zeroed and names what it carries.
    unsafe {
        EnableWindow(h.remove, editable as i32);
        ShowWindow(h.cancel, if pending { SW_SHOWNA } else { SW_HIDE });
        let hdr = send(h.list, LVM_GETHEADER, 0, 0) as HWND;
        for (i, (key, _)) in kp::COLUMNS.iter().enumerate() {
            let mut it: HDITEMW = std::mem::zeroed();
            it.mask = HDI_FORMAT;
            SendMessageW(hdr, HDM_GETITEMW, i, (&mut it as *mut HDITEMW) as isize);
            it.fmt &= !(HDF_SORTUP | HDF_SORTDOWN);
            if SortBy::from_key(key) == Some(sort) {
                it.fmt |= if asc { HDF_SORTUP } else { HDF_SORTDOWN };
            }
            SendMessageW(hdr, HDM_SETITEMW, i, (&mut it as *mut HDITEMW) as isize);
        }
    }
}

/// Runs one change on the session; a save is committed on a thread. `keep` is the term to select after.
fn edit(f: impl FnOnce(&mut Session) -> Option<kp::Saved>, keep: Option<String>) {
    touch();
    let saved = with(|u| f(&mut u.s)).flatten();
    if let Some(sv) = saved {
        crate::logf!("[keyterm-panel] saved {} file(s): {}", sv.files.len(), sv.subject);
        commit(sv);
    }
    refresh(keep);
}

fn commit(sv: kp::Saved) {
    COMMITS.fetch_add(1, Ordering::SeqCst);
    let _ = std::thread::Builder::new().name("keyterm-panel-commit".into()).spawn(move || {
        let r = dictation_core::add::commit_edited_files(&sv.files, &sv.subject, model::SOURCE, 5, &|a| std::thread::sleep(std::time::Duration::from_secs(1u64 << a.min(4))));
        COMMITS.fetch_sub(1, Ordering::SeqCst);
        let win = PANEL.load(Ordering::SeqCst) as HWND;
        let p = Box::into_raw(Box::new(r));
        // SAFETY: the box is taken back by WM_COMMITTED, or here when the post fails.
        if unsafe { PostMessageW(win, WM_COMMITTED, 0, p as isize) } == 0 {
            drop(unsafe { Box::from_raw(p) });
        }
    });
}

fn add_from_field() {
    let Some(h) = hw() else { return };
    let term = text_of(h.field);
    let kind = model::add_kind(usize::try_from(send(h.kind, CB_GETCURSEL, 0, 0)).unwrap_or(0));
    if term.trim().is_empty() {
        return;
    }
    let keep = term.split_whitespace().collect::<Vec<_>>().join(" ");
    edit(move |s| s.add(&term, kind), Some(keep));
    // Added (or waiting for a drop): the field empties only once it is saved.
    if with(|u| u.s.pending.is_none() && !u.s.status.1).unwrap_or(false) {
        set_text(h.field, "");
    }
}

fn remove_selected() {
    let Some(v) = selected() else { return };
    match with(|u| u.s.pending.clone()).flatten() {
        Some((t, _)) => {
            edit(move |s| s.drop_and_add(v), Some(t));
            if let Some(h) = hw() {
                if with(|u| u.s.pending.is_none() && !u.s.status.1).unwrap_or(false) {
                    set_text(h.field, "");
                }
            }
        }
        None => edit(move |s| s.remove(v), None),
    }
}

fn set_kind(v: usize, kind: dictation_core::keyterms::Kind) {
    edit(move |s| s.change_kind(v, kind), None);
}

fn sort_by(key: &str, ascending: Option<bool>) {
    let Some(by) = SortBy::from_key(key) else { return };
    touch();
    // A click on the sorted column turns it round; a new column starts ascending (uses: most first).
    with(|u| {
        let asc = ascending.unwrap_or(if u.s.sort == by { !u.s.ascending } else { key != "uses" });
        u.s.set_sort(by, asc);
    });
    refresh(None);
}

fn cancel_drop() {
    with(|u| u.s.cancel_drop());
    refresh(None);
}

fn escape() {
    if with(|u| u.s.pending.is_some()).unwrap_or(false) {
        cancel_drop();
    } else {
        finish();
    }
}

/// Starts editing a row's term in place (F2, the context menu).
fn edit_label(v: usize) {
    let Some(h) = hw() else { return };
    if with(|u| u.s.editable(v, "term")).unwrap_or(false) {
        // SAFETY: plain calls on this process's own windows.
        unsafe {
            SetFocus(h.list);
        }
        send(h.list, LVM_EDITLABELW, v, 0);
    }
}

/// The kind cell or a right click: a menu of the kinds (and, from a right click, edit and remove).
fn row_menu(v: usize, full: bool) {
    let Some(h) = hw() else { return };
    let Some((kind, can)) = with(|u| (u.s.kind_index(v), u.s.editable(v, "kind"))) else { return };
    if !can && !full {
        return;
    }
    // SAFETY: a menu made, shown modally and destroyed here; the strings outlive each AppendMenuW.
    unsafe {
        let m = CreatePopupMenu();
        for (i, k) in kp::KINDS.iter().enumerate() {
            let flags = MF_STRING | if i == kind { MF_CHECKED } else { 0 } | if can { 0 } else { MF_GRAYED };
            AppendMenuW(m, flags, MENU_KIND + i, wide(kp::kind_label(*k)).as_ptr());
        }
        if full {
            AppendMenuW(m, MF_SEPARATOR, 0, std::ptr::null());
            AppendMenuW(m, MF_STRING | if can { 0 } else { MF_GRAYED }, MENU_EDIT, wide("Change term\tF2").as_ptr());
            AppendMenuW(m, MF_STRING | if can { 0 } else { MF_GRAYED }, MENU_REMOVE, wide("Remove\tDel").as_ptr());
        }
        let mut p: POINT = std::mem::zeroed();
        GetCursorPos(&mut p);
        let id = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, 0, h.win, std::ptr::null()) as usize;
        DestroyMenu(m);
        match id {
            MENU_EDIT => edit_label(v),
            MENU_REMOVE => {
                select(Some(v));
                remove_selected();
            }
            i if (MENU_KIND..MENU_KIND + kp::KINDS.len()).contains(&i) => set_kind(v, kp::KINDS[i - MENU_KIND]),
            _ => {}
        }
    }
}

/// Closes the panel: an edit in a cell is ended (and so saved), the window goes, the foreground goes
/// back where it was, a commit in flight is waited for, and the helper exits.
fn finish() {
    if FINISHING.swap(true, Ordering::SeqCst) {
        return;
    }
    if PROBE.load(Ordering::SeqCst) {
        probe::clip_restore();
    }
    if let Some(h) = hw() {
        // SAFETY: plain calls on this process's own windows; the message pump runs what the end of
        // an edit posted (the change itself) before the window goes.
        unsafe {
            SetFocus(h.win);
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, std::ptr::null_mut(), WM_CHANGE_TERM, WM_CHANGE_TERM, PM_REMOVE) != 0 {
                DispatchMessageW(&msg);
            }
            let was_front = GetForegroundWindow() == h.win;
            ShowWindow(h.win, SW_HIDE);
            let prev = PREV_FOREGROUND.load(Ordering::SeqCst) as HWND;
            if was_front && !prev.is_null() && IsWindow(prev) != 0 {
                SetForegroundWindow(prev);
            }
        }
    }
    say_hidden();
    let t0 = Instant::now();
    while COMMITS.load(Ordering::SeqCst) > 0 && t0.elapsed().as_secs() < model::COMMIT_WAIT_S {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    std::process::exit(0);
}

/// Tells the resident the window is gone: standard output is pointed at NUL and the pipe's handle
/// closed, so the resident's end reads its end and a delivery waiting in [`hide_before_delivery`] goes on.
fn say_hidden() {
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_GENERIC_WRITE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows_sys::Win32::System::Console::{GetStdHandle, SetStdHandle, STD_OUTPUT_HANDLE};
    let _ = std::io::stdout().lock().flush();
    // SAFETY: plain handle calls on this process's own standard output.
    unsafe {
        let old = GetStdHandle(STD_OUTPUT_HANDLE);
        let nul = CreateFileW(w!("NUL"), FILE_GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut());
        if nul != INVALID_HANDLE_VALUE {
            SetStdHandle(STD_OUTPUT_HANDLE, nul);
        }
        if !old.is_null() && old != INVALID_HANDLE_VALUE {
            CloseHandle(old);
        }
    }
}

/// The kind menu changed: the next term's kind, and the only kind the table shows (Auto: all).
fn kind_picked() {
    let Some(h) = hw() else { return };
    let i = usize::try_from(send(h.kind, CB_GETCURSEL, 0, 0)).unwrap_or(0);
    with(|u| u.s.set_add_kind(i));
    touch();
    refresh(None);
}

/// The add field changed (a key, a paste): the table shows the terms it matches (item 644).
fn field_changed() {
    let Some(h) = hw() else { return };
    let t = text_of(h.field);
    let changed = with(|u| {
        let before = u.s.query.clone();
        u.s.set_query(&t);
        before != u.s.query
    })
    .unwrap_or(false);
    if changed {
        touch();
        refresh(None);
    }
}

/// One message through the panel's loop: IsDialogMessage first (Tab, Return, Esc), else translated and dispatched.
unsafe fn pump(win: HWND, msg: &MSG) {
    if IsDialogMessageW(win, msg) == 0 {
        TranslateMessage(msg);
        DispatchMessageW(msg);
    }
}

/// Writes `s` into a ListView's text buffer (at most `max` UTF-16 units with the terminator).
unsafe fn fill(buf: *mut u16, max: i32, s: &str) {
    if buf.is_null() || max <= 0 {
        return;
    }
    let mut n = 0usize;
    for u in s.encode_utf16().take(max as usize - 1) {
        *buf.add(n) = u;
        n += 1;
    }
    *buf.add(n) = 0;
}

unsafe fn read_wide(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let n = (0..).take_while(|&i| *p.add(i) != 0).count();
    String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
}

/// The list's notifications.
unsafe fn on_list_notify(h: Hw, hdr: *const NMHDR, lparam: LPARAM) -> LRESULT {
    match (*hdr).code {
        LVN_GETDISPINFOW => {
            let d = lparam as *mut NMLVDISPINFOW;
            let it = &mut (*d).item;
            if it.mask & LVIF_TEXT != 0 {
                let key = kp::COLUMNS.get(it.iSubItem as usize).map(|c| c.0).unwrap_or("");
                let s = with(|u| u.s.cell(it.iItem as usize, key)).unwrap_or_default();
                fill(it.pszText, it.cchTextMax, &s);
            }
            0
        }
        // TRUE refuses the edit: only a term in an editable list, and not while a drop is pending.
        LVN_BEGINLABELEDITW => {
            let d = lparam as *const NMLVDISPINFOW;
            touch();
            (!with(|u| u.s.editable((*d).item.iItem as usize, "term")).unwrap_or(false)) as LRESULT
        }
        LVN_ENDLABELEDITW => {
            let d = lparam as *const NMLVDISPINFOW;
            // A null text is a cancelled edit. The change runs after this notification returns.
            if !(*d).item.pszText.is_null() && (*d).item.iItem >= 0 {
                let p = Box::into_raw(Box::new(((*d).item.iItem as usize, read_wide((*d).item.pszText))));
                if PostMessageW(h.win, WM_CHANGE_TERM, 0, p as isize) == 0 {
                    drop(Box::from_raw(p));
                }
            }
            0
        }
        LVN_COLUMNCLICK => {
            let n = lparam as *const NMLISTVIEW;
            if let Some((key, _)) = kp::COLUMNS.get((*n).iSubItem as usize) {
                sort_by(key, None);
            }
            0
        }
        LVN_ITEMCHANGED => {
            touch();
            update_buttons();
            0
        }
        LVN_KEYDOWN => {
            // NMLVKEYDOWN is packed: its key is copied out, never borrowed.
            let key = std::ptr::read_unaligned(std::ptr::addr_of!((*(lparam as *const NMLVKEYDOWN)).wVKey));
            match key {
                v if v == VK_DELETE => remove_selected(),
                v if v == VK_F2 => {
                    if let Some(v) = selected() {
                        edit_label(v);
                    }
                }
                _ => {}
            }
            0
        }
        NM_CLICK | NM_RCLICK => {
            let mut t: LVHITTESTINFO = std::mem::zeroed();
            GetCursorPos(&mut t.pt);
            ScreenToClient(h.list, &mut t.pt);
            send(h.list, LVM_SUBITEMHITTEST, 0, (&mut t as *mut LVHITTESTINFO) as isize);
            if let Ok(v) = usize::try_from(t.iItem) {
                if (*hdr).code == NM_RCLICK {
                    select(Some(v));
                    row_menu(v, true);
                } else if kp::COLUMNS.get(t.iSubItem as usize).is_some_and(|c| c.0 == "kind") {
                    row_menu(v, false);
                }
            }
            0
        }
        // Rows in a read-only list are grey.
        NM_CUSTOMDRAW => {
            let cd = lparam as *mut NMLVCUSTOMDRAW;
            match (*cd).nmcd.dwDrawStage {
                CDDS_PREPAINT => CDRF_NOTIFYITEMDRAW as LRESULT,
                CDDS_ITEMPREPAINT => {
                    let v = (*cd).nmcd.dwItemSpec;
                    if !with(|u| u.s.row(v).is_some_and(|r| r.editable())).unwrap_or(true) {
                        (*cd).clrText = GetSysColor(COLOR_GRAYTEXT);
                    }
                    CDRF_NEWFONT as LRESULT
                }
                _ => CDRF_DODEFAULT as LRESULT,
            }
        }
        _ => 0,
    }
}

unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let Some(h) = hw() else { return DefWindowProcW(hwnd, msg, wparam, lparam) };
    match msg {
        WM_NOTIFY => {
            let hdr = lparam as *const NMHDR;
            if (*hdr).hwndFrom == h.list {
                return on_list_notify(h, hdr, lparam);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_COMMAND => {
            let (id, code) = (wparam & 0xFFFF, ((wparam >> 16) & 0xFFFF) as u32);
            match id {
                ID_ADD if code == BN_CLICKED => add_from_field(),
                ID_REMOVE if code == BN_CLICKED => remove_selected(),
                ID_CANCEL if code == BN_CLICKED => cancel_drop(),
                ID_FIELD if code == EN_CHANGE => field_changed(),
                ID_KIND if code == CBN_SELCHANGE => kind_picked(),
                // Return (IsDialogMessage): in the add row it adds; on the list it edits the term.
                IDOK_ => {
                    let f = GetFocus();
                    if f == h.list {
                        if let Some(v) = selected() {
                            edit_label(v);
                        }
                    } else {
                        add_from_field();
                    }
                }
                // Esc: a pending drop is cancelled first, then the panel closes.
                IDCANCEL_ => escape(),
                _ => {}
            }
            0
        }
        WM_CTLCOLORSTATIC if lparam as HWND == h.status => {
            let hdc = wparam as HDC;
            let err = with(|u| u.s.status.1).unwrap_or(false);
            SetTextColor(hdc, if err { 0x0020_20C0 } else { GetSysColor(COLOR_WINDOWTEXT) });
            SetBkColor(hdc, GetSysColor(COLOR_BTNFACE));
            GetSysColorBrush(COLOR_BTNFACE) as LRESULT
        }
        // A click in another window closes the panel, as a drop-down does (never in a test).
        WM_ACTIVATE if (wparam & 0xFFFF) as u32 == WA_INACTIVE => {
            if !PROBE.load(Ordering::SeqCst) && !PINNED.load(Ordering::SeqCst) {
                finish();
            }
            0
        }
        WM_TIMER if wparam == TIMER_IDLE => {
            if with(|u| u.last_touch.elapsed().as_secs() > model::IDLE_TIMEOUT_S).unwrap_or(false) {
                finish();
            }
            0
        }
        WM_LINE => {
            let line = *Box::from_raw(lparam as *mut String);
            on_line(h, &line);
            0
        }
        WM_COMMITTED => {
            let r = *Box::from_raw(lparam as *mut Vec<dictation_core::add::GitResult>);
            with(|u| u.s.committed(&r));
            refresh(None);
            0
        }
        WM_CHANGE_TERM => {
            let (v, t) = *Box::from_raw(lparam as *mut (usize, String));
            let keep = t.split_whitespace().collect::<Vec<_>>().join(" ");
            edit(move |s| s.change_term(v, &t), Some(keep));
            0
        }
        WM_PROBE_DUMP => {
            probe::dump();
            0
        }
        WM_CLOSE => {
            finish();
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// The monitor work area holding most of `r` (screen pixels).
fn work_area(r: Rect) -> Rect {
    // SAFETY: MONITORINFO is zeroed with its size set.
    unsafe {
        let rc = RECT { left: r.left, top: r.top, right: r.right, bottom: r.bottom };
        let m = MonitorFromRect(&rc, MONITOR_DEFAULTTONEAREST);
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(m, &mut mi) == 0 {
            return Rect::new(0, 0, 1920, 1040);
        }
        Rect::new(mi.rcWork.left, mi.rcWork.top, mi.rcWork.right, mi.rcWork.bottom)
    }
}

/// One line from the resident (`pill L T R B`, `close`) or, in a test, a command.
fn on_line(h: Hw, line: &str) {
    match model::parse_line(line) {
        Some(Line::Close) => finish(),
        Some(Line::Pill(p)) => {
            // SAFETY: plain calls on this process's own window.
            unsafe {
                let r = model::place(p, work_area(p), GetDpiForWindow(h.win) as i32);
                SetWindowPos(h.win, std::ptr::null_mut(), r.left, r.top, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
        None if PROBE.load(Ordering::SeqCst) => {
            let (verb, arg) = line.split_once(' ').unwrap_or((line, ""));
            probe::run(verb, arg);
            // The state once what the command posted (an edit's end) has run.
            // SAFETY: a post to this process's own window.
            unsafe {
                PostMessageW(h.win, WM_PROBE_DUMP, 0, 0);
            }
        }
        None => {}
    }
}

/// ComCtl32 version 6 for this process only: an activation context from the exe's own manifest
/// resource, kept active for the helper's life, then the library loaded and its classes registered.
/// Without it (an exe built before the resource, an odd Wine), version 5 draws the same panel.
/// Also the engine window's (feature `local-asr`), which needs the same version 6 controls.
pub(crate) unsafe fn load_common_controls() {
    let mut path = [0u16; 1024];
    let n = GetModuleFileNameW(std::ptr::null_mut(), path.as_mut_ptr(), path.len() as u32);
    if n > 0 && (n as usize) < path.len() {
        let mut ctx: ACTCTXW = std::mem::zeroed();
        ctx.cbSize = std::mem::size_of::<ACTCTXW>() as u32;
        ctx.dwFlags = 0x8; // ACTCTX_FLAG_RESOURCE_NAME_VALID
        ctx.lpSource = path.as_ptr();
        ctx.lpResourceName = KEYTERM_PANEL_MANIFEST_ID as usize as *const u16;
        let a = CreateActCtxW(&ctx);
        let mut cookie = 0usize;
        if a == INVALID_HANDLE_VALUE || ActivateActCtx(a, &mut cookie) == 0 {
            crate::logf!("[keyterm-panel] no ComCtl32 6 activation context: the classic controls draw the panel");
        }
    }
    let lib = LoadLibraryW(wide("comctl32.dll").as_ptr());
    if lib.is_null() {
        return;
    }
    if let Some(f) = GetProcAddress(lib, c"InitCommonControlsEx".as_ptr().cast()) {
        let init: unsafe extern "system" fn(*const INITCOMMONCONTROLSEX) -> i32 = std::mem::transmute(f);
        let icc = INITCOMMONCONTROLSEX { dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_LISTVIEW_CLASSES | ICC_STANDARD_CLASSES };
        init(&icc);
    }
}

/// uxtheme's Explorer look for the list (row hover, the modern selection), loaded at run time.
unsafe fn explorer_theme(list: HWND) {
    let lib = LoadLibraryW(wide("uxtheme.dll").as_ptr());
    if lib.is_null() {
        return;
    }
    if let Some(f) = GetProcAddress(lib, c"SetWindowTheme".as_ptr().cast()) {
        let set: unsafe extern "system" fn(HWND, *const u16, *const u16) -> i32 = std::mem::transmute(f);
        set(list, wide("Explorer").as_ptr(), std::ptr::null());
    }
}

/// The message font at `dpi` (`weight` 0 keeps its own), for every control.
unsafe fn ui_font(dpi: u32, weight: i32) -> HFONT {
    let mut m: NONCLIENTMETRICSW = std::mem::zeroed();
    m.cbSize = std::mem::size_of::<NONCLIENTMETRICSW>() as u32;
    SystemParametersInfoForDpi(SPI_GETNONCLIENTMETRICS, m.cbSize, (&mut m as *mut NONCLIENTMETRICSW).cast(), 0, dpi);
    if weight > 0 {
        m.lfMessageFont.lfWeight = weight;
    }
    CreateFontIndirectW(&m.lfMessageFont)
}

unsafe fn child(class: *const u16, text: &str, style: u32, ex: u32, id: usize, parent: HWND, font: HFONT) -> HWND {
    let h = CreateWindowExW(ex, class, wide(text).as_ptr(), WS_CHILD | WS_VISIBLE | style, 0, 0, 0, 0, parent, id as HMENU, GetModuleHandleW(std::ptr::null()), std::ptr::null());
    SendMessageW(h, WM_SETFONT, font as usize, 0);
    h
}

/// `dictation --keyterms-panel`: `pill L T R B` on stdin, then `pill …` and `close` lines; the session
/// is the settings folder's keyterms (the binary builds it). Exit 0; 65 for bad input.
pub fn run_helper(session: Session) -> i32 {
    let mut first = String::new();
    let mut stdin = std::io::BufReader::new(std::io::stdin());
    let _ = stdin.read_line(&mut first);
    let Some(Line::Pill(pill)) = model::parse_line(&first) else { return 65 };
    let probe = dictation_core::env::var("DICTATION_KEYTERM_PANEL_PROBE").as_deref() == Ok("1");
    PROBE.store(probe, Ordering::SeqCst);
    PINNED.store(dictation_core::env::var_os("DICTATION_KEYTERM_PANEL_PIN").is_some(), Ordering::SeqCst);
    // SAFETY: the Win32 calls below run on this thread, which owns every window they make; strings
    // passed to them outlive each call; the window procedure reads state set before the windows exist.
    unsafe {
        PREV_FOREGROUND.store(GetForegroundWindow() as isize, Ordering::SeqCst);
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        load_common_controls();
        let hinst = GetModuleHandleW(std::ptr::null());
        let class = wide(concat!(dictation_core::identity_name!(), "-keyterm-panel"));
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(proc_),
            hInstance: hinst,
            lpszClassName: class.as_ptr(),
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            hbrBackground: (COLOR_BTNFACE + 1) as usize as HBRUSH,
            ..std::mem::zeroed()
        };
        RegisterClassExW(&wc);
        // Made at the pill's place first, so its DPI is the pill's monitor's; then sized and placed.
        let win = CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_CONTROLPARENT, class.as_ptr(), wide("Key terms").as_ptr(), WS_POPUP | WS_BORDER | WS_CLIPCHILDREN, pill.left, pill.top, 10, 10, std::ptr::null_mut(), std::ptr::null_mut(), hinst, std::ptr::null());
        if win.is_null() {
            return 70;
        }
        PANEL.store(win as isize, Ordering::SeqCst);
        let dpi = GetDpiForWindow(win).max(96);
        let s = |v: i32| v * dpi as i32 / 96;
        let r = model::place(pill, work_area(pill), dpi as i32);
        SetWindowPos(win, std::ptr::null_mut(), r.left, r.top, r.width(), r.height(), SWP_NOZORDER | SWP_NOACTIVATE);
        let mut c: RECT = std::mem::zeroed();
        GetClientRect(win, &mut c);
        let (w, h) = (c.right, c.bottom);
        let font = ui_font(dpi, 0);
        let bold = ui_font(dpi, 600);
        let pad = s(12);

        let header = child(w!("STATIC"), "", SS_NOPREFIX, 0, 0, win, bold);
        MoveWindow(header, pad, pad, w - 2 * pad, s(20), 0);
        // The add row: a field, the kind (Auto guesses it) and Add.
        let (kind_w, add_w, gap, row_h) = (s(96), s(80), s(6), s(26));
        let y = pad + s(28);
        let field = child(w!("EDIT"), "", WS_TABSTOP | ES_AUTOHSCROLL as u32, WS_EX_CLIENTEDGE, ID_FIELD, win, font);
        MoveWindow(field, pad, y, w - 2 * pad - kind_w - add_w - 2 * gap, row_h, 0);
        SendMessageW(field, EM_SETCUEBANNER, 1, wide("Add a name, term or email address").as_ptr() as isize);
        let kind = child(w!("COMBOBOX"), "", WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWNLIST as u32, 0, ID_KIND, win, font);
        MoveWindow(kind, w - pad - kind_w - add_w - gap, y, kind_w, s(200), 0);
        for k in kp::ADD_KINDS {
            SendMessageW(kind, CB_ADDSTRING, 0, wide(k).as_ptr() as isize);
        }
        SendMessageW(kind, CB_SETCURSEL, 0, 0);
        let add = child(w!("BUTTON"), "Add", WS_TABSTOP | BS_DEFPUSHBUTTON as u32, 0, ID_ADD, win, font);
        MoveWindow(add, w - pad - add_w, y, add_w, row_h, 0);

        // The table: virtual rows (the session gives each cell), the term edited in place.
        let list_top = y + row_h + s(8);
        let bottom_h = s(26) + s(44);
        let list = child(WC_LISTVIEWW, "Key terms", WS_TABSTOP | LVS_REPORT | LVS_OWNERDATA | LVS_SINGLESEL | LVS_SHOWSELALWAYS | LVS_EDITLABELS, WS_EX_CLIENTEDGE, ID_LIST, win, font);
        let list_h = h - list_top - bottom_h - pad;
        MoveWindow(list, pad, list_top, w - 2 * pad, list_h, 0);
        SendMessageW(list, LVM_SETEXTENDEDLISTVIEWSTYLE, (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as usize, (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize);
        explorer_theme(list);
        // Kind, list and uses fixed; the term takes the rest (the scroller and the borders left out).
        let fixed = [s(70), s(76), s(56)];
        let inner = w - 2 * pad - GetSystemMetricsForDpi(SM_CXVSCROLL, dpi) - s(6);
        for (i, (_, title)) in kp::COLUMNS.iter().enumerate() {
            let mut t = wide(title);
            let mut col: LVCOLUMNW = std::mem::zeroed();
            col.mask = LVCF_TEXT | LVCF_WIDTH | LVCF_FMT | LVCF_SUBITEM;
            col.fmt = if i == 3 { LVCFMT_RIGHT } else { LVCFMT_LEFT };
            col.cx = if i == 0 { (inner - fixed.iter().sum::<i32>()).max(s(120)) } else { fixed[i - 1] };
            col.pszText = t.as_mut_ptr();
            col.iSubItem = i as i32;
            SendMessageW(list, LVM_INSERTCOLUMNW, i, (&col as *const LVCOLUMNW) as isize);
        }

        // The bottom: the status line (two lines at most), Cancel (a pending drop) and Remove / Drop and add.
        let status = child(w!("STATIC"), "", SS_NOPREFIX, 0, 0, win, font);
        MoveWindow(status, pad, list_top + list_h + s(4), w - 2 * pad, s(36), 0);
        let by = h - pad - s(26);
        let cancel = child(w!("BUTTON"), "Cancel", WS_TABSTOP | BS_PUSHBUTTON as u32, 0, ID_CANCEL, win, font);
        MoveWindow(cancel, pad, by, s(90), s(26), 0);
        ShowWindow(cancel, SW_HIDE);
        let remove = child(w!("BUTTON"), "Remove", WS_TABSTOP | BS_PUSHBUTTON as u32, 0, ID_REMOVE, win, font);
        MoveWindow(remove, w - pad - s(220), by, s(220), s(26), 0);

        HW.with(|c| c.set(Some(Hw { win, list, header, status, field, kind, remove, cancel })));
        ST.with(|st| *st.borrow_mut() = Some(State { s: session, last_touch: Instant::now() }));
        refresh(None);
        if let Some(sv) = with(|u| u.s.owed()).flatten() {
            commit(sv);
        }
        SetTimer(win, TIMER_IDLE, 60_000, None);

        if probe {
            // A test never takes the keyboard from whoever is at the PC: shown, never the foreground.
            ShowWindow(win, SW_SHOWNOACTIVATE);
        } else {
            ShowWindow(win, SW_SHOW);
            SetForegroundWindow(win);
            SetFocus(field);
        }
        UpdateWindow(win);
    }

    let _ = std::thread::Builder::new().name("keyterm-panel-stdin".into()).spawn(move || {
        let post = |l: String| {
            let p = Box::into_raw(Box::new(l));
            // SAFETY: the box is taken back by WM_LINE, or here when the post fails.
            if unsafe { PostMessageW(PANEL.load(Ordering::SeqCst) as HWND, WM_LINE, 0, p as isize) } == 0 {
                drop(unsafe { Box::from_raw(p) });
            }
        };
        let mut line = String::new();
        loop {
            line.clear();
            match stdin.read_line(&mut line) {
                Ok(0) | Err(_) => break post("close".into()),
                Ok(_) => post(line.trim_end_matches(['\r', '\n']).to_string()),
            }
        }
    });

    // SAFETY: the standard loop; IsDialogMessageW gives the panel Tab, Return and Esc.
    unsafe {
        let win = PANEL.load(Ordering::SeqCst) as HWND;
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            pump(win, &msg);
        }
    }
    finish();
    0
}

/// The gate's hooks (`DICTATION_KEYTERM_PANEL_PROBE=1`): each command acts through the same functions
/// a click or a key does, then the state is printed as one JSON line (the Mac's fields).
mod probe {
    use super::*;

    /// Whether the last `paste` left the pasted text in the field.
    static PASTED: AtomicBool = AtomicBool::new(false);

    fn view_row(term: &str) -> Option<usize> {
        with(|u| u.s.view_row(term)).flatten()
    }

    /// The add row's kind menu set to KIND (Auto, Name, Term, Email) and the CBN_SELCHANGE a person's
    /// pick sends (CB_SETCURSEL alone sends none).
    fn pick(h: &Hw, k: &str) {
        let i = kp::ADD_KINDS.iter().position(|x| x.eq_ignore_ascii_case(k)).unwrap_or(0);
        send(h.kind, CB_SETCURSEL, i, 0);
        send(h.win, WM_COMMAND, ID_KIND | ((CBN_SELCHANGE as usize) << 16), h.kind as isize);
    }

    thread_local! {
        /// The clipboard as the first `ctrlv` found it, and the text it put there.
        static CLIP: RefCell<Option<(crate::deliver::Saved, String)>> = const { RefCell::new(None) };
    }

    /// Each UTF-16 unit of TEXT posted to WND as a WM_CHAR, as a key's translation arrives in the queue.
    fn post_chars(wnd: HWND, text: &str) {
        for u in text.encode_utf16() {
            // SAFETY: a post to this process's own window.
            unsafe {
                PostMessageW(wnd, WM_CHAR, u as usize, 0);
            }
        }
    }

    /// The clipboard put back as the first `ctrlv` found it, only while it still holds the test's text (a newer copy
    /// wins). Also run when the probe panel closes.
    pub fn clip_restore() {
        let Some(h) = hw() else { return };
        if let Some((saved, text)) = CLIP.with(|c| c.borrow_mut().take()) {
            if crate::deliver::read_text(h.win).as_deref() == Some(text.as_str()) {
                saved.restore(h.win);
            }
        }
    }

    pub fn run(verb: &str, arg: &str) {
        let Some(h) = hw() else { return };
        match verb {
            // type TEXT: the add field's text set as keys would leave it (EN_CHANGE, as each keystroke sends).
            "type" => set_text(h.field, arg),
            // paste TEXT: TEXT on the clipboard, the empty add field focused, and the ^V character Ctrl+V
            // translates to through the panel's own loop, IsDialogMessage first; the clipboard is put back after.
            // (The key-down itself is not sent: without Ctrl held, its translation would type a "v".)
            "paste" => {
                let saved = crate::deliver::Saved::capture(h.win, crate::deliver::SAVE_CAP_BYTES);
                if crate::deliver::write_text(h.win, arg, true) {
                    set_text(h.field, "");
                    unsafe {
                        SetFocus(h.field);
                        let mut m: MSG = std::mem::zeroed();
                        m.hwnd = h.field;
                        m.message = WM_CHAR;
                        m.wParam = 0x16;
                        pump(h.win, &m);
                    }
                    PASTED.store(text_of(h.field) == arg, Ordering::SeqCst);
                    if crate::deliver::read_text(h.win).as_deref() == Some(arg) {
                        if let Some(s) = &saved {
                            s.restore(h.win);
                        }
                    }
                }
            }
            // keys TEXT: each character posted to the add field as the WM_CHAR its key translates to, through the
            // panel's own loop (IsDialogMessage first), queued behind whatever came before as typing arrives; `keys`
            // right after the open is typing at once (item 668).
            "keys" => post_chars(h.field, arg),
            // ctrlv TEXT: TEXT on the clipboard (the clipboard as it was kept, once, to put back), then the ^V
            // character Ctrl+V translates to posted to the add field the same way, the field left as it is: `ctrlv`
            // right after the open is a paste pressed at once (item 668).
            "ctrlv" => {
                if !CLIP.with(|c| c.borrow().is_some()) {
                    match crate::deliver::Saved::capture(h.win, crate::deliver::SAVE_CAP_BYTES) {
                        Some(saved) => CLIP.with(|c| *c.borrow_mut() = Some((saved, String::new()))),
                        None => return,
                    }
                }
                if crate::deliver::write_text(h.win, arg, true) {
                    CLIP.with(|c| {
                        if let Some((_, t)) = c.borrow_mut().as_mut() {
                            *t = arg.to_string();
                        }
                    });
                    post_chars(h.field, "\u{16}");
                }
            }
            // clip-restore: the clipboard put back as `ctrlv` found it, while it still holds the test's text.
            "clip-restore" => clip_restore(),
            // add TERM[\tKIND]: typed into the field, the kind picked, then Add (as Return does).
            "add" => {
                let (t, k) = arg.split_once('\t').unwrap_or((arg, "Auto"));
                set_text(h.field, t);
                pick(&h, k);
                add_from_field();
            }
            // pick KIND: the add row's kind menu picked (the table shows that kind; Auto all).
            "pick" => pick(&h, arg),
            // change OLD\tNEW: the term edited in place, as F2, typing and Return do.
            "change" => {
                if let Some((old, new)) = arg.split_once('\t') {
                    if let Some(v) = view_row(old) {
                        select(Some(v));
                        edit_label(v);
                        let e = send(h.list, LVM_GETEDITCONTROL, 0, 0) as HWND;
                        if !e.is_null() {
                            set_text(e, new);
                            send(e, WM_KEYDOWN, VK_RETURN as usize, 0);
                        }
                    }
                }
            }
            // kind TERM\tKIND: picked from the kind cell's menu.
            "kind" => {
                if let Some((term, k)) = arg.split_once('\t') {
                    if let (Some(v), Some(kind)) = (view_row(term), kp::kind_from(k)) {
                        if with(|u| u.s.editable(v, "kind")).unwrap_or(false) {
                            set_kind(v, kind);
                        }
                    }
                }
            }
            // remove TERM / drop TERM: the row selected, then the bottom button.
            "remove" | "drop" => {
                select(view_row(arg));
                remove_selected();
            }
            "cancel" => escape(),
            // sort KEY asc|desc: a column header clicked until it sorts that way.
            "sort" => {
                let (k, dir) = arg.split_once(' ').unwrap_or((arg, "asc"));
                sort_by(k, Some(dir != "desc"));
            }
            _ => {}
        }
    }

    /// The state as the window shows it: header, status, the rows in view order, buttons, the sort.
    pub fn dump() {
        let Some(h) = hw() else { return };
        let sel = selected();
        let shown = send(h.list, LVM_GETITEMCOUNT, 0, 0);
        let mut r: RECT = unsafe { std::mem::zeroed() };
        // SAFETY: plain calls on this process's own windows.
        let cancel_shown = unsafe {
            GetWindowRect(h.win, &mut r);
            IsWindowVisible(h.cancel) != 0
        };
        let (header, status, field, button) = (text_of(h.header), text_of(h.status), text_of(h.field), text_of(h.remove));
        let add_kind = kp::ADD_KINDS.get(usize::try_from(send(h.kind, CB_GETCURSEL, 0, 0)).unwrap_or(0)).copied().unwrap_or("Auto");
        let line = with(|u| {
            let rows: Vec<serde_json::Value> = (0..u.s.len()).map(|v| serde_json::json!([u.s.cell(v, "term"), u.s.cell(v, "kind"), u.s.cell(v, "source"), u.s.cell(v, "uses")])).collect();
            serde_json::json!({
                "header": header, "status": status, "error": u.s.status.1,
                "rows": rows, "table_rows": shown, "selected": sel.map(|v| u.s.cell(v, "term")),
                "button": button, "cancel_shown": cancel_shown, "pending": u.s.pending.as_ref().map(|p| p.0.clone()),
                "sort": [kp::COLUMNS.iter().find(|(k, _)| SortBy::from_key(k) == Some(u.s.sort)).map(|(k, _)| *k), if u.s.ascending { "asc" } else { "desc" }],
                "field": field, "add_kind": add_kind, "frame": [r.left, r.top, r.right - r.left, r.bottom - r.top],
                "commits_in_flight": COMMITS.load(Ordering::SeqCst), "paste_taken": PASTED.load(Ordering::SeqCst),
                "matches": (0..u.s.len()).map(|v| u.s.match_at(v).map(|m| format!("{m:?}"))).collect::<Vec<_>>(),
            })
            .to_string()
        });
        if let Some(l) = line {
            let mut o = std::io::stdout().lock();
            let _ = o.write_all(format!("{l}\n").as_bytes());
            let _ = o.flush();
        }
    }
}
