//! The key-term panel (item 567, owner 2026-12-12): a click on the pill opens a panel that extends
//! beneath it, listing every keyterm the dictation uses, sortable, with add, change and remove in
//! place, the count against the cap, and a choice of which term to drop when the list is full. The
//! rules (what is listed, sorting, what a change writes, refusals, the full list) are dictation-core's
//! `keyterm_panel`, the same on every system; this file only draws them with AppKit.
//!
//! MEMORY FIRST. The panel runs in a single-use process of this binary (`dictation --keyterms-panel`),
//! as the menus and the rename field do (menu_helper.rs's WHY: AppKit keeps a table's and a field
//! editor's memory for good): the bridge holds a pipe and a pid while it is open and nothing after.
//! Its panel is non-activating and may become key, so the typing goes to it and the app the person was
//! in stays frontmost. A dictation start closes it (pill.rs); it may be opened again while recording (item
//! 644), and the end of the speech closes it, a delivery waiting until its window is gone
//! ([`hide_before_delivery`]), so a delivery never pastes into it.
//!
//! A change is written at once (the dictation reads the files at its next use) and committed on a
//! thread as the Snippets app's Keyterms view does (`chore(keyterms): …`, `Edited-By: keyterm-panel`,
//! pushed); closing the panel waits for a commit in flight (at most 30 s) before the helper exits.
//!
//! The protocol: the bridge writes one JSON line (`{x, bottom, w}`: the pill's left edge, bottom edge
//! and width in screen points, AppKit's bottom-left origin), then maybe `frame X BOTTOM W` (the pill
//! moved) or `close`. With `DICTATION_KEYTERM_PANEL_PROBE=1` the helper also takes test commands
//! (`add`, `change`, `kind`, `pick`, `type`, `keys`, `paste`, `cmdv`, `clip-restore`, `remove`, `drop`, `cancel`, `sort`, `dump`, `shot`; [`probe`]) and answers
//! each with one JSON line on stdout, so the gate drives the real window without posting a key.

use super::counters::log;
use dictation_core::keyterm_panel::{self as kp, Session, SortBy};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{define_class, msg_send, sel, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAccessibility, NSAppearance, NSAppearanceCustomization, NSAppearanceNameDarkAqua, NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSButton, NSColor, NSControl, NSControlTextEditingDelegate, NSEvent, NSEventMask, NSFont, NSFontWeightRegular, NSFontWeightSemibold,
    NSPanel, NSPopUpButton, NSPopUpButtonCell, NSResponder, NSScreen, NSScrollView, NSTableColumn, NSTableView, NSTableViewDataSource, NSTableViewDelegate, NSTextAlignment, NSTextField, NSTextFieldCell, NSTextFieldDelegate, NSTextView, NSView, NSWindow,
    NSWindowDelegate, NSWindowStyleMask,
};
use objc2_foundation::{NSArray, NSIndexSet, NSInteger, NSNotification, NSNumber, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSSortDescriptor, NSString};
use std::cell::RefCell;
use std::io::{BufRead, Write};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

/// The panel's size (points). It is at least as wide as the pill.
const MIN_W: f64 = 480.0;
const H: f64 = 380.0;
/// The gap between the pill's bottom edge and the panel's top.
const GAP: f64 = 6.0;
/// A panel nobody touched for this long closes itself.
const IDLE_TIMEOUT_S: f64 = 900.0;
/// How long a close waits for a commit in flight.
const COMMIT_WAIT_S: u64 = 30;
/// QuartzCore's own switch, read from the environment: layers are drawn on the CPU, as the panel's first frame always is.
/// Without it Core Animation moves the table to a GPU context at its first redraw, whatever caused it (a sort, a typed
/// letter, a change): the helper went from 19 to 237-243 MB, nearly all graphics memory, and kept 25 MB for good
/// (2026-12-29, macOS 27; the pill's fault of 2026-11-29 again). With it: 21 MB, peak 25. The variable is not documented,
/// so tool/test-keyterm-panel.sh reads the helper's lifetime peak after its redraws and fails if it stops working.
const CPU_DRAWING: (&str, &str) = ("CA_ACCEL_BACKING", "0");
/// The commit's source (the `Edited-By:` trailer).
pub const SOURCE: &str = "keyterm-panel";

// ── the bridge's side ─────────────────────────────────────────────────────────

/// The open panel: the helper's stdin and its pid.
static OPEN: Mutex<Option<(ChildStdin, i32)>> = Mutex::new(None);
/// When the last panel closed: a click on the pill closes an open panel, and the helper may see that
/// same click first (its global monitor) and be gone before the bridge handles it, so a click this
/// soon after a close does not open it again.
static CLOSED_AT: Mutex<Option<std::time::Instant>> = Mutex::new(None);
const REOPEN_GRACE_S: f64 = 0.4;
/// The helper whose window is gone (its standard output closed), though it may still wait for a commit.
static HIDDEN: Mutex<Option<i32>> = Mutex::new(None);
/// The longest a delivery waits for an open panel's window to go (item 644).
const HIDE_WAIT_MS: u64 = 1500;

/// Before a delivery pastes: an open panel (opened during the recording, item 644) is closed and its
/// window gone, so the paste lands in the app the person was in. The pill closes it when the speech
/// is finished (show_transcribing); this waits, bounded, for the helper to say its window is gone.
/// None when no panel was open; else whether its window went in time and the milliseconds waited.
pub fn hide_before_delivery() -> Option<(bool, u128)> {
    let pid = OPEN.lock().ok().and_then(|g| g.as_ref().map(|(_, p)| *p))?;
    close();
    let t0 = std::time::Instant::now();
    while t0.elapsed().as_millis() < u128::from(HIDE_WAIT_MS) {
        let hidden = HIDDEN.lock().map(|h| *h == Some(pid)).unwrap_or(true);
        if hidden || !is_open() {
            let ms = t0.elapsed().as_millis();
            log(&format!("[keyterm-panel] gone before the delivery ({ms} ms)"));
            return Some((true, ms));
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    log(&format!("[keyterm-panel] still on screen after {HIDE_WAIT_MS} ms; delivering anyway"));
    Some((false, t0.elapsed().as_millis()))
}

pub fn is_open() -> bool {
    OPEN.lock().map(|g| g.is_some()).unwrap_or(false)
}

fn send(line: &str) -> bool {
    let Ok(mut g) = OPEN.lock() else { return false };
    let Some((stdin, _)) = g.as_mut() else { return false };
    stdin.write_all(format!("{line}\n").as_bytes()).and_then(|_| stdin.flush()).is_ok()
}

/// Closes the panel (a dictation starts, the pill hides, a second click on the pill).
pub fn close() {
    if is_open() {
        send("close");
    }
}

/// The pill moved: the panel follows.
pub fn follow(x: f64, bottom: f64, w: f64) {
    if is_open() {
        send(&format!("frame {x} {bottom} {w}"));
    }
}

/// The binary the helper runs from: this one. A scratch copy (`DICTATION_TEST_TAGGED_TRIGGERS=1`, validate-live's) takes
/// `DICTATION_KEYTERM_PANEL_EXE` instead, so validate-live's `--panel-app` runs the helper from inside an app bundle laid
/// out as the cask installs it (item 644: the panel's keyboard checked against the bundled layout, not only a bare binary).
fn helper_exe() -> Option<std::path::PathBuf> {
    let env = dictation_core::env::var;
    if env("DICTATION_TEST_TAGGED_TRIGGERS").as_deref() == Ok("1") {
        if let Ok(p) = env("DICTATION_KEYTERM_PANEL_EXE") {
            return Some(p.into());
        }
    }
    std::env::current_exe().ok()
}

/// A click on the pill: opens the panel under it, or closes it when it is open.
pub fn toggle(x: f64, bottom: f64, w: f64) {
    if is_open() {
        return close();
    }
    if CLOSED_AT.lock().ok().and_then(|g| *g).is_some_and(|t| t.elapsed().as_secs_f64() < REOPEN_GRACE_S) {
        return;
    }
    let Some(exe) = helper_exe() else { return log("[keyterm-panel] no path to this binary") };
    // Its standard output says when its window is gone: it closes then (hide_before_delivery). Its standard error is the
    // bridge's, which is the bridge's log, so the panel's own lines ("[keyterm-panel] saved …", the commit's outcome) are
    // in it: validate-live's panel-term reads the save there (until 6.20.1 they went to /dev/null).
    let child = Command::new(&exe).arg("--keyterms-panel").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => return log(&format!("[keyterm-panel] helper failed to start: {e}")),
    };
    super::counters::bump(super::counters::Counter::Spawn);
    let Some(mut stdin) = child.stdin.take() else { return };
    let spec = serde_json::json!({"x": x, "bottom": bottom, "w": w}).to_string();
    if stdin.write_all(format!("{spec}\n").as_bytes()).and_then(|_| stdin.flush()).is_err() {
        let _ = child.kill();
        let _ = child.wait();
        return log("[keyterm-panel] helper did not take its input");
    }
    let pid = child.id() as i32;
    if let Ok(mut g) = OPEN.lock() {
        *g = Some((stdin, pid));
    }
    log(&format!("[keyterm-panel] open (pid {pid})"));
    let stdout = child.stdout.take();
    let _ = std::thread::Builder::new().name("inkwire-keyterm-panel".into()).spawn(move || {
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
            *c = Some(std::time::Instant::now());
        }
        log(&format!("[keyterm-panel] closed ({status:?})"));
    });
}

// ── the helper's side (`dictation --keyterms-panel`) ────────────────────────────

define_class!(
    /// May become key without activating its app: the typing goes to the panel, and the app the
    /// person was in stays frontmost.
    #[unsafe(super(NSPanel, NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "InkwireKeytermPanel"]
    struct KeytermPanel;

    impl KeytermPanel {
        /// Never in the probe: AppKit makes the first window of an app it counts as active the key window even
        /// when it is only ordered front, and a probe panel run from the app bundle (LSUIElement) took a person's
        /// typing that way during a gate run (2026-12-16). A probe must never take the keyboard.
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            !PROBE_PANEL.load(Ordering::Relaxed)
        }
        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main(&self) -> bool {
            false
        }
        /// Accessibility's "focused" for this window: it is the key window and the keyboard has reached it since it
        /// opened (a key or a modifier press delivered to it), so a reader outside can tell that the typing goes here
        /// (item 644). AppKit answers false for a key non-activating panel whose app is not frontmost; its own
        /// isKeyWindow is true in states where the window server sends the keys elsewhere (a probe panel shown
        /// beside an app that holds the keyboard); and on macOS 26 the system-wide element no longer names the
        /// focused element at all (kAXErrorCannotComplete for every app). validate-live's helper presses Shift,
        /// which types nothing anywhere, and reads this.
        #[unsafe(method(isAccessibilityFocused))]
        fn accessibility_focused(&self) -> bool {
            self.isKeyWindow() && super::panel_keys::keyboard_seen()
        }
        /// Every key-down goes through the first-keys gate (item 644, panel_keys.rs): a key typed before the
        /// helper's text input is live is held and replayed in order once it is.
        #[unsafe(method(sendEvent:))]
        fn send_event(&self, event: &NSEvent) {
            super::panel_keys::note_event(event);
            let gated = event.r#type() == objc2_app_kit::NSEventType::KeyDown && !super::panel_keys::replaying() && super::panel_keys::window_key(event);
            if !gated {
                // SAFETY: NSWindow's own sendEvent:.
                let _: () = unsafe { msg_send![super(self), sendEvent: event] };
            }
        }
        /// Esc: a pending drop is cancelled first, then the panel closes.
        #[unsafe(method(cancelOperation:))]
        fn cancel_operation(&self, _s: Option<&AnyObject>) {
            escape();
        }
        /// ⌘V, ⌘C, ⌘X, ⌘A, ⌘Z and ⇧⌘Z (item 644). An app reaches a text field's paste: through its Edit
        /// menu's key equivalents; this helper is an accessory app whose panel never activates it, so it
        /// has no menu bar and ⌘V did nothing. The panel sends each action down the responder chain
        /// itself (to the add field or a cell being edited), as the Edit menu would.
        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            // Behind keys held while the text input comes up, a shortcut waits its turn (panel_keys.rs).
            if !super::panel_keys::replaying() && super::panel_keys::key_equivalent(event) {
                return true.into();
            }
            // The probe's seam (item 668): an editing command performed this soon after the open is lost.
            if edit_action(event).is_some() && super::panel_keys::seam_drops() {
                return true.into();
            }
            // SAFETY: a standard editing action, tried along this window's responder chain from its first responder
            // (the add field's editor or a cell's): this window's own chain, key or not (a probe's never is).
            let sent = edit_action(event).is_some_and(|action| self.firstResponder().is_some_and(|r| unsafe { r.tryToPerform_with(action, Some(self)) }));
            if sent {
                touch();
                true
            } else {
                // SAFETY: NSWindow's own performKeyEquivalent:.
                unsafe { msg_send![super(self), performKeyEquivalent: event] }
            }
        }
    }
);

/// The editing action a ⌘ key stands for in an Edit menu, or None.
pub(super) fn edit_action(event: &NSEvent) -> Option<Sel> {
    use objc2_app_kit::{NSEventModifierFlags, NSEventType};
    if event.r#type() != NSEventType::KeyDown {
        return None;
    }
    let flags = event.modifierFlags() & NSEventModifierFlags::DeviceIndependentFlagsMask;
    let shift = flags.contains(NSEventModifierFlags::Shift);
    if !flags.contains(NSEventModifierFlags::Command) || flags.intersects(NSEventModifierFlags::Control | NSEventModifierFlags::Option) {
        return None;
    }
    let key = event.charactersIgnoringModifiers()?.to_string().to_lowercase();
    edit_selector(&key, shift)
}

/// The Edit menu's key equivalents: a key (lowercase) with ⌘, and whether ⇧ is held.
fn edit_selector(key: &str, shift: bool) -> Option<Sel> {
    Some(match (key, shift) {
        ("v", false) => sel!(paste:),
        ("c", false) => sel!(copy:),
        ("x", false) => sel!(cut:),
        ("a", false) => sel!(selectAll:),
        ("z", false) => sel!(undo:),
        ("z", true) => sel!(redo:),
        _ => return None,
    })
}

define_class!(
    /// The table, with Delete and Backspace removing the selected term.
    #[unsafe(super(NSTableView, objc2_app_kit::NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "InkwireKeytermTable"]
    struct KeytermTable;

    impl KeytermTable {
        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            let c = event.charactersIgnoringModifiers().map(|s| s.to_string()).unwrap_or_default();
            if c == "\u{7f}" || c == "\u{f728}" {
                remove_selected();
            } else {
                // SAFETY: NSTableView's own keyDown:.
                unsafe { msg_send![super(self), keyDown: event] }
            }
        }
    }
);

struct Ui {
    s: Session,
    panel: Retained<KeytermPanel>,
    table: Retained<KeytermTable>,
    header: Retained<NSTextField>,
    status: Retained<NSTextField>,
    field: Retained<NSTextField>,
    kind: Retained<NSPopUpButton>,
    remove: Retained<NSButton>,
    cancel: Retained<NSButton>,
    last_touch: f64,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    static TARGET: RefCell<Option<Retained<Target>>> = const { RefCell::new(None) };
}

/// Commits in flight (a close waits for them).
static COMMITS: AtomicUsize = AtomicUsize::new(0);
/// This helper is the probe (`DICTATION_KEYTERM_PANEL_PROBE=1`): its panel may never become key.
static PROBE_PANEL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

define_class!(
    /// The table's data source and delegate, the buttons' target, the add field's and the panel's delegate.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "InkwireKeytermTarget"]
    struct Target;

    impl Target {
        #[unsafe(method(addClicked:))]
        fn add_clicked(&self, _s: Option<&AnyObject>) {
            add_from_field();
        }
        #[unsafe(method(kindPicked:))]
        fn kind_picked(&self, _s: Option<&AnyObject>) {
            kind_picked();
        }
        #[unsafe(method(removeClicked:))]
        fn remove_clicked(&self, _s: Option<&AnyObject>) {
            remove_selected();
        }
        #[unsafe(method(cancelClicked:))]
        fn cancel_clicked(&self, _s: Option<&AnyObject>) {
            with(|u| {
                u.s.cancel_drop();
            });
            refresh(None);
        }
    }

    unsafe impl NSObjectProtocol for Target {}

    unsafe impl NSTableViewDataSource for Target {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn number_of_rows(&self, _t: &NSTableView) -> NSInteger {
            UI.with(|u| u.try_borrow().ok().and_then(|g| g.as_ref().map(|u| u.s.len() as NSInteger)).unwrap_or(0))
        }

        #[unsafe(method_id(tableView:objectValueForTableColumn:row:))]
        fn object_value(&self, _t: &NSTableView, column: Option<&NSTableColumn>, row: NSInteger) -> Option<Retained<AnyObject>> {
            let key = column.map(|c| c.identifier().to_string()).unwrap_or_default();
            UI.with(|u| {
                let g = u.try_borrow().ok()?;
                let ui = g.as_ref()?;
                let v = usize::try_from(row).ok()?;
                if key == "kind" {
                    return Some(Retained::into_super(Retained::into_super(NSNumber::new_isize(ui.s.kind_index(v) as isize))).into());
                }
                Some(Retained::into_super(Retained::into_super(NSString::from_str(&ui.s.cell(v, &key)))))
            })
        }

        #[unsafe(method(tableView:setObjectValue:forTableColumn:row:))]
        unsafe fn set_object_value(&self, _t: &NSTableView, object: Option<&AnyObject>, column: Option<&NSTableColumn>, row: NSInteger) {
            let key = column.map(|c| c.identifier().to_string()).unwrap_or_default();
            if let (Ok(v), Some(o)) = (usize::try_from(row), object) {
                set_cell(&key, v, o);
            }
        }

        #[unsafe(method(tableView:sortDescriptorsDidChange:))]
        fn sort_changed(&self, table: &NSTableView, _old: &NSArray<NSSortDescriptor>) {
            let first = table.sortDescriptors().firstObject();
            let Some(d) = first else { return };
            let by = d.key().and_then(|k| SortBy::from_key(&k.to_string())).unwrap_or(SortBy::Term);
            with(|u| u.s.set_sort(by, d.ascending()));
            refresh(None);
        }
    }

    unsafe impl NSControlTextEditingDelegate for Target {
        /// The add field changed (a key, a paste): the table shows the terms it matches (item 644).
        #[unsafe(method(controlTextDidChange:))]
        fn text_did_change(&self, n: &NSNotification) {
            let ours = with(|u| n.object().is_some_and(|o| std::ptr::eq(&*o as *const AnyObject as *const u8, &*u.field as *const NSTextField as *const u8))).unwrap_or(false);
            if ours {
                field_changed();
            }
        }
        /// Return in the add field adds; Esc closes (or cancels a pending drop).
        #[unsafe(method(control:textView:doCommandBySelector:))]
        unsafe fn do_command(&self, _c: &NSControl, _t: &NSTextView, cmd: Sel) -> bool {
            if cmd == sel!(insertNewline:) {
                add_from_field();
                true
            } else if cmd == sel!(cancelOperation:) {
                escape();
                true
            } else {
                false
            }
        }
    }

    unsafe impl NSTextFieldDelegate for Target {}

    unsafe impl NSTableViewDelegate for Target {
        #[unsafe(method(tableView:shouldEditTableColumn:row:))]
        fn should_edit(&self, _t: &NSTableView, column: Option<&NSTableColumn>, row: NSInteger) -> bool {
            let key = column.map(|c| c.identifier().to_string()).unwrap_or_default();
            UI.with(|u| u.try_borrow().ok().and_then(|g| g.as_ref().map(|u| usize::try_from(row).is_ok_and(|v| u.s.editable(v, &key)))).unwrap_or(false))
        }

        /// Read-only rows are grey, and their kind cannot be picked.
        #[unsafe(method(tableView:willDisplayCell:forTableColumn:row:))]
        unsafe fn will_display(&self, _t: &NSTableView, cell: &AnyObject, column: Option<&NSTableColumn>, row: NSInteger) {
            let key = column.map(|c| c.identifier().to_string()).unwrap_or_default();
            let editable = UI.with(|u| u.try_borrow().ok().and_then(|g| g.as_ref().map(|u| usize::try_from(row).ok().and_then(|v| u.s.row(v)).is_some_and(|r| r.editable()))).unwrap_or(false));
            if let Some(c) = cell.downcast_ref::<NSTextFieldCell>() {
                c.setTextColor(Some(&*if editable { NSColor::colorWithWhite_alpha(0.93, 1.0) } else { NSColor::colorWithWhite_alpha(0.55, 1.0) }));
            } else if let Some(c) = cell.downcast_ref::<NSPopUpButtonCell>() {
                c.setEnabled(editable && key == "kind");
            }
        }

        #[unsafe(method(tableViewSelectionDidChange:))]
        fn selection_changed(&self, _n: &NSNotification) {
            touch();
            update_buttons();
        }
    }

    unsafe impl NSWindowDelegate for Target {}
);

impl Target {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        // SAFETY: NSObject's init.
        unsafe { msg_send![Self::alloc(mtm), init] }
    }
}

/// A cell edited in place: the term's text, or the kind's pop-up index.
fn set_cell(key: &str, v: usize, object: &AnyObject) {
    if key == "term" {
        let Some(t) = object.downcast_ref::<NSString>().map(|s| s.to_string()) else { return };
        edit(move |s| s.change_term(v, &t), None);
    } else if key == "kind" {
        let Some(i) = object.downcast_ref::<NSNumber>().map(|n| n.integerValue()) else { return };
        let Some(kind) = usize::try_from(i).ok().and_then(|i| kp::KINDS.get(i).copied()) else { return };
        edit(move |s| s.change_kind(v, kind), None);
    }
}

fn with<R>(f: impl FnOnce(&mut Ui) -> R) -> Option<R> {
    UI.with(|u| u.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn now() -> f64 {
    objc2_core_foundation::CFAbsoluteTimeGetCurrent()
}

fn touch() {
    with(|u| u.last_touch = now());
}

fn ns(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

/// The selected view row, if any.
fn selected(u: &Ui) -> Option<usize> {
    usize::try_from(u.table.selectedRow()).ok()
}

/// Redraws everything from the session; `keep` selects that term afterwards.
fn refresh(keep: Option<String>) {
    let keep = keep.or_else(|| with(|u| selected(u).and_then(|v| u.s.row(v).map(|r| r.term.clone()))).flatten());
    let Some(table) = with(|u| {
        u.header.setStringValue(&ns(&u.s.header()));
        u.status.setStringValue(&ns(&u.s.status.0));
        u.status.setTextColor(Some(&*if u.s.status.1 { NSColor::colorWithSRGBRed_green_blue_alpha(1.0, 0.55, 0.5, 1.0) } else { NSColor::colorWithWhite_alpha(0.72, 1.0) }));
        u.table.clone()
    }) else {
        return;
    };
    // reloadData asks the data source for every row again, so nothing may be borrowed while it runs.
    table.reloadData();
    let row = with(|u| keep.as_deref().and_then(|t| u.s.view_row(t))).flatten();
    if let Some(v) = row {
        table.selectRowIndexes_byExtendingSelection(&NSIndexSet::indexSetWithIndex(v), false);
        table.scrollRowToVisible(v as NSInteger);
    } else if with(|u| u.s.pending.is_some()).unwrap_or(false) {
        // Drop mode: the least used editable term is selected, ready to drop.
        let first = with(|u| (0..u.s.len()).find(|v| u.s.row(*v).is_some_and(|r| r.editable()))).flatten();
        if let Some(v) = first {
            table.selectRowIndexes_byExtendingSelection(&NSIndexSet::indexSetWithIndex(v), false);
            table.scrollRowToVisible(v as NSInteger);
        }
    }
    update_buttons();
}

/// The bottom buttons: Remove, or "Drop and add" with Cancel while a full list waits for a drop.
fn update_buttons() {
    let resort = with(|u| {
        let sel = selected(u).and_then(|v| u.s.row(v)).is_some_and(|r| r.editable());
        match &u.s.pending {
            Some((t, _)) => {
                u.remove.setTitle(&ns(&format!("Drop and add \u{201C}{}\u{201D}", shorten(t, 24))));
                u.cancel.setHidden(false);
            }
            None => {
                u.remove.setTitle(&ns("Remove"));
                u.cancel.setHidden(true);
            }
        }
        u.remove.setEnabled(sel);
        // Sort indicator follows the session (a drop switches to least used first).
        let key = match u.s.sort { SortBy::Term => "term", SortBy::Kind => "kind", SortBy::Source => "source", SortBy::Uses => "uses" };
        let current = u.table.sortDescriptors().firstObject();
        let same = current.as_ref().is_some_and(|d| d.key().is_some_and(|k| k.to_string() == key) && d.ascending() == u.s.ascending);
        if !same {
            let d = NSSortDescriptor::sortDescriptorWithKey_ascending(Some(&ns(key)), u.s.ascending);
            // Setting descriptors calls sortDescriptorsDidChange:, which borrows the state: done after this borrow.
            Some(d)
        } else {
            None
        }
    })
    .flatten();
    if let (Some(d), Some(t)) = (resort, with(|u| u.table.clone())) {
        t.setSortDescriptors(&NSArray::from_retained_slice(&[d]));
    }
}

fn shorten(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { format!("{}…", s.chars().take(n - 1).collect::<String>()) }
}

/// Runs one change on the session; a save is committed on a thread. `keep` is the term to select after.
fn edit(f: impl FnOnce(&mut Session) -> Option<kp::Saved>, keep: Option<String>) {
    touch();
    let saved = with(|u| f(&mut u.s)).flatten();
    if let Some(sv) = &saved {
        log(&format!("[keyterm-panel] saved {} file(s): {}", sv.files.len(), sv.subject));
        commit(sv.clone());
    }
    refresh(keep);
}

fn commit(sv: kp::Saved) {
    COMMITS.fetch_add(1, Ordering::SeqCst);
    let _ = std::thread::Builder::new().name("keyterm-panel-commit".into()).spawn(move || {
        let r = dictation_core::add::commit_edited_files(&sv.files, &sv.subject, SOURCE, 5, &|a| std::thread::sleep(std::time::Duration::from_secs(1u64 << a.min(4))));
        COMMITS.fetch_sub(1, Ordering::SeqCst);
        let line = serde_json::to_string(&r).unwrap_or_default();
        super::sys::on_main(move || {
            let r: Vec<dictation_core::add::GitResult> = serde_json::from_str::<Vec<serde_json::Value>>(&line).ok().map(|v| v.iter().map(git_result).collect()).unwrap_or_default();
            with(|u| u.s.committed(&r));
            refresh(None);
        });
    });
}

fn git_result(v: &serde_json::Value) -> dictation_core::add::GitResult {
    dictation_core::add::GitResult {
        repo: v["repo"].as_bool().unwrap_or(false),
        committed: v["committed"].as_bool().unwrap_or(false),
        commit: v["commit"].as_str().map(String::from),
        pushed: v["pushed"].as_bool().unwrap_or(false),
        attempts: v["attempts"].as_u64().unwrap_or(0) as u32,
        reason: v["reason"].as_str().map(String::from),
    }
}

fn add_from_field() {
    let Some((term, kind)) = with(|u| {
        let t = u.field.stringValue().to_string();
        (t, kp::add_kind(usize::try_from(u.kind.indexOfSelectedItem()).unwrap_or(0)))
    }) else {
        return;
    };
    if term.trim().is_empty() {
        return;
    }
    let keep = term.split_whitespace().collect::<Vec<_>>().join(" ");
    edit(move |s| s.add(&term, kind), Some(keep));
    // Added (or waiting for a drop): the field empties only once it is saved.
    with(|u| {
        if u.s.pending.is_none() && !u.s.status.1 {
            u.field.setStringValue(&ns(""));
        }
    });
}

/// The kind menu changed: the next term's kind, and the only kind the table shows (Auto: all).
fn kind_picked() {
    touch();
    with(|u| {
        let i = usize::try_from(u.kind.indexOfSelectedItem()).unwrap_or(0);
        u.s.set_add_kind(i);
    });
    refresh(None);
}

/// The add field's text changed: the table narrows to the terms it matches (item 644).
fn field_changed() {
    touch();
    with(|u| {
        let t = u.field.stringValue().to_string();
        u.s.set_query(&t);
    });
    refresh(None);
}

fn remove_selected() {
    let Some((v, pending)) = with(|u| selected(u).map(|v| (v, u.s.pending.clone()))).flatten() else { return };
    match pending {
        Some((t, _)) => {
            edit(move |s| s.drop_and_add(v), Some(t));
            with(|u| {
                if u.s.pending.is_none() && !u.s.status.1 {
                    u.field.setStringValue(&ns(""));
                }
            });
        }
        None => edit(move |s| s.remove(v), None),
    }
}

fn escape() {
    let pending = with(|u| u.s.pending.is_some()).unwrap_or(false);
    if pending {
        with(|u| u.s.cancel_drop());
        refresh(None);
    } else {
        finish();
    }
}

/// Closes the panel: any edit in a cell is ended (and so saved), the window goes, a commit in flight
/// is waited for, and the helper exits.
fn finish() {
    probe::clip_restore();
    let panel = with(|u| u.panel.clone());
    if let Some(p) = panel {
        p.makeFirstResponder(None);
        p.orderOut(None);
    }
    say_hidden();
    let t0 = std::time::Instant::now();
    while COMMITS.load(Ordering::SeqCst) > 0 && t0.elapsed().as_secs() < COMMIT_WAIT_S {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    std::process::exit(0);
}

/// Tells the bridge the window is gone: standard output is pointed at /dev/null, so the bridge's
/// end of the pipe reads its end and a delivery waiting in [`hide_before_delivery`] goes on.
fn say_hidden() {
    // SAFETY: plain descriptor calls on this process's own standard output.
    unsafe {
        let fd = libc::open(c"/dev/null".as_ptr(), libc::O_WRONLY);
        if fd >= 0 {
            libc::dup2(fd, 1);
            libc::close(fd);
        }
    }
}

fn label(text: &str, size: f64, semibold: bool, mtm: MainThreadMarker) -> Retained<NSTextField> {
    let l = NSTextField::labelWithString(&ns(text), mtm);
    // SAFETY: AppKit's weight constants.
    l.setFont(Some(&NSFont::systemFontOfSize_weight(size, unsafe { if semibold { NSFontWeightSemibold } else { NSFontWeightRegular } })));
    l.setTextColor(Some(&NSColor::colorWithWhite_alpha(if semibold { 0.95 } else { 0.72 }, 1.0)));
    l
}

/// Where the panel goes: under the pill when it fits on the pill's screen, else above it.
fn place(x: f64, bottom: f64, w: f64, mtm: MainThreadMarker) -> NSRect {
    let width = w.max(MIN_W);
    let mut origin = NSPoint::new(x, bottom - GAP - H);
    if let Some(s) = NSScreen::screens(mtm).iter().find(|s| {
        let f = s.frame();
        x >= f.origin.x && x <= f.origin.x + f.size.width && bottom >= f.origin.y && bottom <= f.origin.y + f.size.height
    }) {
        let v = s.visibleFrame();
        if origin.y < v.origin.y + 4.0 {
            // No room below: open above the pill (its top is bottom + the pill's height, unknown here,
            // so the panel's bottom sits a gap above the pill's bottom plus a pill's usual height).
            origin.y = (bottom + 96.0 + GAP).min(v.origin.y + v.size.height - H);
        }
        origin.x = origin.x.clamp(v.origin.x + 4.0, v.origin.x + v.size.width - width - 4.0);
    }
    NSRect::new(origin, NSSize::new(width, H))
}

fn column(id: &str, title: &str, width: f64, editable: bool, mtm: MainThreadMarker) -> Retained<NSTableColumn> {
    let c = NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), &ns(id));
    c.setTitle(&ns(title));
    c.setWidth(width);
    c.setEditable(editable);
    c.setSortDescriptorPrototype(Some(&NSSortDescriptor::sortDescriptorWithKey_ascending(Some(&ns(id)), id != "uses")));
    c
}

/// `dictation --keyterms-panel`: one JSON line on stdin ({x, bottom, w}), then `frame X BOTTOM W` and
/// `close` lines. Exit 0; 65 for bad input.
pub fn run_helper() -> i32 {
    let Some(mtm) = MainThreadMarker::new() else { return 70 };
    // Before AppKit, and before this process has a second thread.
    std::env::set_var(CPU_DRAWING.0, CPU_DRAWING.1);
    let mut first = String::new();
    let mut stdin = std::io::BufReader::new(std::io::stdin());
    let _ = stdin.read_line(&mut first);
    let Ok(spec) = serde_json::from_str::<serde_json::Value>(&first) else { return 65 };
    let (Some(x), Some(bottom)) = (spec["x"].as_f64(), spec["bottom"].as_f64()) else { return 65 };
    let pill_w = spec["w"].as_f64().unwrap_or(MIN_W);

    PROBE_PANEL.store(dictation_core::env::var("DICTATION_KEYTERM_PANEL_PROBE").as_deref() == Ok("1"), Ordering::Relaxed);
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    super::panel_launch::observe(PROBE_PANEL.load(Ordering::Relaxed));
    app.finishLaunching();

    let frame = place(x, bottom, pill_w, mtm);
    let (w, h) = (frame.size.width, frame.size.height);
    // SAFETY: the designated initializer with a valid style mask and backing.
    let panel: Retained<KeytermPanel> = unsafe {
        msg_send![KeytermPanel::alloc(mtm), initWithContentRect: frame, styleMask: NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel, backing: NSBackingStoreType::Buffered, defer: false]
    };
    panel.setLevel(objc2_app_kit::NSStatusWindowLevel);
    // SAFETY: AppKit's appearance name constant.
    panel.setAppearance(NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua }).as_deref());
    panel.setOpaque(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setHasShadow(true);
    panel.setHidesOnDeactivate(false);
    // SAFETY: we keep our own reference; the process exits instead of closing it.
    unsafe { panel.setReleasedWhenClosed(false) };
    let content = NSView::initWithFrame(NSView::alloc(mtm), NSRect::new(NSPoint::new(0.0, 0.0), frame.size));
    content.setWantsLayer(true);
    if let Some(l) = content.layer() {
        l.setCornerRadius(12.0);
        l.setBackgroundColor(Some(&objc2_core_graphics::CGColor::new_generic_gray(0.11, 1.0)));
        l.setBorderWidth(1.0);
        l.setBorderColor(Some(&objc2_core_graphics::CGColor::new_generic_gray(1.0, 0.16)));
    }
    panel.setContentView(Some(&content));
    let target = Target::new(mtm);
    let pad = 12.0;

    let header = label("", 13.0, true, mtm);
    header.setFrame(NSRect::new(NSPoint::new(pad, h - 30.0), NSSize::new(w - 2.0 * pad, 18.0)));
    header.setAccessibilityLabel(Some(&ns("Key terms count")));
    content.addSubview(&header);

    // The add row: a field, the kind (Auto guesses it) and Add.
    let field = NSTextField::textFieldWithString(&ns(""), mtm);
    field.setPlaceholderString(Some(&ns("Add a name, term or email address")));
    field.setFrame(NSRect::new(NSPoint::new(pad, h - 62.0), NSSize::new(w - 2.0 * pad - 170.0, 24.0)));
    field.setAccessibilityLabel(Some(&ns("New key term")));
    // SAFETY: the target lives until the process exits; the field holds its delegate weakly.
    unsafe { field.setDelegate(Some(ProtocolObject::from_ref(&*target))) };
    content.addSubview(&field);
    let kind = NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(mtm), NSRect::new(NSPoint::new(w - pad - 164.0, h - 63.0), NSSize::new(88.0, 26.0)), false);
    for k in kp::ADD_KINDS {
        kind.addItemWithTitle(&ns(k));
    }
    kind.setAccessibilityLabel(Some(&ns("Kind of the new key term")));
    // SAFETY: the target lives until the process exits; kindPicked: is Target's.
    unsafe {
        kind.setTarget(Some(&target));
        kind.setAction(Some(sel!(kindPicked:)));
    }
    content.addSubview(&kind);
    // SAFETY: the target outlives the button; addClicked: is Target's.
    let add = unsafe { NSButton::buttonWithTitle_target_action(&ns("Add"), Some(&target), Some(sel!(addClicked:)), mtm) };
    add.setFrame(NSRect::new(NSPoint::new(w - pad - 72.0, h - 63.0), NSSize::new(72.0, 26.0)));
    content.addSubview(&add);

    // The table.
    let table: Retained<KeytermTable> = unsafe { msg_send![KeytermTable::alloc(mtm), initWithFrame: NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(w - 2.0 * pad, h - 128.0))] };
    // Kind, list and uses fixed; the term takes the rest (the scroller and the cell spacing left out).
    let widths = [w - 2.0 * pad - 16.0 - 12.0 - 196.0, 76.0, 72.0, 48.0];
    for (i, (id, title)) in kp::COLUMNS.iter().enumerate() {
        let c = column(id, title, widths[i], matches!(*id, "term" | "kind"), mtm);
        if *id == "kind" {
            let cell = NSPopUpButtonCell::initTextCell_pullsDown(NSPopUpButtonCell::alloc(mtm), &ns(""), false);
            for k in kp::KINDS {
                cell.addItemWithTitle(&ns(kp::kind_label(k)));
            }
            cell.setBordered(false);
            cell.setControlSize(objc2_app_kit::NSControlSize::Small);
            // SAFETY: AppKit's weight constant.
            cell.setFont(Some(&NSFont::systemFontOfSize_weight(12.0, unsafe { NSFontWeightRegular })));
            // SAFETY: a cell made for this column, kept by it.
            unsafe { c.setDataCell(&cell) };
        }
        if *id == "uses" {
            if let Ok(cell) = c.dataCell().downcast::<NSTextFieldCell>() {
                cell.setAlignment(NSTextAlignment::Right);
            }
        }
        table.addTableColumn(&c);
    }
    table.setUsesAlternatingRowBackgroundColors(true);
    table.setColumnAutoresizingStyle(objc2_app_kit::NSTableViewColumnAutoresizingStyle::NoColumnAutoresizing);
    table.setRowHeight(20.0);
    // Plain: no inset margins, so the columns' widths below are the visible width.
    table.setStyle(objc2_app_kit::NSTableViewStyle::Plain);
    table.setAccessibilityLabel(Some(&ns("Key terms")));
    // SAFETY: the target lives until the process exits; the table holds both weakly.
    unsafe {
        table.setDataSource(Some(ProtocolObject::from_ref(&*target)));
        table.setDelegate(Some(ProtocolObject::from_ref(&*target)));
    }
    let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), NSRect::new(NSPoint::new(pad, 60.0), NSSize::new(w - 2.0 * pad, h - 128.0)));
    scroll.setDocumentView(Some(&table));
    // The columns' widths as laid out (the table may have resized them when it joined the scroll view), the term
    // taking what the others leave of the visible width, so the Uses column is never cut.
    let visible = scroll.contentSize().width;
    let fixed: f64 = widths[1..].iter().sum::<f64>() + 3.0 * table.intercellSpacing().width * 1.5;
    let cols = table.tableColumns();
    for (i, c) in cols.iter().enumerate() {
        c.setWidth(if i == 0 { (visible - fixed).max(120.0) } else { widths[i] });
    }
    scroll.setHasVerticalScroller(true);
    scroll.setAutohidesScrollers(true);
    content.addSubview(&scroll);

    // The bottom row: the status line, Cancel (a pending drop) and Remove / Drop and add.
    // Two lines at most (a full list's question is long), cut with an ellipsis after that.
    let status = NSTextField::wrappingLabelWithString(&ns(""), mtm);
    // SAFETY: AppKit's weight constant.
    status.setFont(Some(&NSFont::systemFontOfSize_weight(10.5, unsafe { NSFontWeightRegular })));
    status.setFrame(NSRect::new(NSPoint::new(pad, 33.0), NSSize::new(w - 2.0 * pad, 27.0)));
    status.setUsesSingleLineMode(false);
    status.setMaximumNumberOfLines(2);
    content.addSubview(&status);
    // SAFETY: as for Add.
    let cancel = unsafe { NSButton::buttonWithTitle_target_action(&ns("Cancel"), Some(&target), Some(sel!(cancelClicked:)), mtm) };
    cancel.setFrame(NSRect::new(NSPoint::new(pad, 6.0), NSSize::new(80.0, 26.0)));
    cancel.setHidden(true);
    content.addSubview(&cancel);
    // SAFETY: as for Add.
    let remove = unsafe { NSButton::buttonWithTitle_target_action(&ns("Remove"), Some(&target), Some(sel!(removeClicked:)), mtm) };
    remove.setFrame(NSRect::new(NSPoint::new(w - pad - 200.0, 6.0), NSSize::new(200.0, 26.0)));
    content.addSubview(&remove);
    panel.setDelegate(Some(ProtocolObject::from_ref(&*target)));

    let r = crate::config::resolved(dictation_core::layers::Kind::Keyterms);
    let s = Session::new(r, Box::new(uses()));
    UI.with(|u| *u.borrow_mut() = Some(Ui { s, panel: panel.clone(), table: table.clone(), header, status, field: field.clone(), kind, remove, cancel, last_touch: now() }));
    TARGET.with(|t| *t.borrow_mut() = Some(target));
    refresh(None);
    if let Some(sv) = with(|u| u.s.owed()).flatten() {
        commit(sv);
    }

    let probe = dictation_core::env::var("DICTATION_KEYTERM_PANEL_PROBE").as_deref() == Ok("1");
    // Nothing saved about this window, so AppKit's launch never has a restoration of it to wait for (item 673).
    // SAFETY: NSWindow's restorable setter (its typed binding sits behind a feature this crate does not turn on).
    let _: () = unsafe { msg_send![&*panel, setRestorable: false] };
    // Shown once AppKit has finished launching this process, never before (item 673, panel_launch.rs).
    let (p2, f2) = (panel.clone(), field.clone());
    super::panel_launch::then_show(move || {
        if probe {
            // A test never takes the keyboard from whoever is at the Mac: shown, never key.
            p2.orderFrontRegardless();
        } else {
            p2.makeKeyAndOrderFront(None);
            p2.makeFirstResponder(Some(&f2));
        }
        super::panel_keys::arm(&p2, probe);
    }, probe);

    // A click in another app's window or on the desktop closes the panel, as a drop-down does; a
    // click on the pill reaches the bridge, which sends `close`.
    let pinned = dictation_core::env::var_os("DICTATION_KEYTERM_PANEL_PIN").is_some();
    let monitor_block = block2::RcBlock::new(move |_e: std::ptr::NonNull<NSEvent>| {
        if !pinned && !probe {
            finish();
        }
    });
    let _monitor = NSEvent::addGlobalMonitorForEventsMatchingMask_handler(NSEventMask::LeftMouseDown | NSEventMask::RightMouseDown, &monitor_block);
    let _ = std::thread::Builder::new().name("keyterm-panel-stdin".into()).spawn(move || {
        let mut line = String::new();
        loop {
            line.clear();
            let read = stdin.read_line(&mut line);
            // A line is acted on once the panel is shown (item 673: it waits for AppKit's launch to finish).
            super::panel_launch::wait_shown();
            match read {
                Ok(0) | Err(_) => break super::sys::on_main(finish),
                Ok(_) => {
                    let l = line.trim_end_matches('\n').to_string();
                    if l == "close" {
                        break super::sys::on_main(finish);
                    }
                    super::sys::on_main(move || command(&l, probe));
                }
            }
        }
    });
    let _idle = super::sys::add_timer(60.0, 60.0, || {
        if with(|u| now() - u.last_touch > IDLE_TIMEOUT_S).unwrap_or(false) {
            finish();
        }
    });
    app.run();
    0
}

/// The keyterm-hits ledger as a lookup by folded term (read only; `dictation keyterms stats` writes it).
fn uses() -> impl Fn(&str) -> u64 {
    let path = crate::config::get().keyterm_hits_file();
    let v: serde_json::Value = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let map: std::collections::HashMap<String, u64> = v["hits"].as_object().map(|m| m.iter().map(|(k, e)| (dictation_core::keyterms::fold(k), e["count"].as_u64().unwrap_or(0))).collect()).unwrap_or_default();
    move |f: &str| map.get(f).copied().unwrap_or(0)
}

/// One line from the bridge (`frame X BOTTOM W`) or, in probe mode, a test command.
fn command(line: &str, probe: bool) {
    let mut it = line.splitn(2, ' ');
    let verb = it.next().unwrap_or("");
    let arg = it.next().unwrap_or("").to_string();
    if verb == "frame" {
        let n: Vec<f64> = arg.split(' ').filter_map(|x| x.parse().ok()).collect();
        if let ([x, b, w], Some(mtm)) = (n.as_slice(), MainThreadMarker::new()) {
            let f = place(*x, *b, *w, mtm);
            with(|u| u.panel.setFrameOrigin(f.origin));
        }
        return;
    }
    if probe {
        probe::run(verb, &arg);
    }
}

/// The gate's hooks (`DICTATION_KEYTERM_PANEL_PROBE=1`): each command acts through the same functions
/// a click or a key does, then prints the state as one JSON line.
mod probe {
    use super::*;

    fn view_row(term: &str) -> Option<usize> {
        with(|u| u.s.view_row(term)).flatten()
    }

    fn select(term: &str) {
        let Some(v) = view_row(term) else { return };
        if let Some(t) = with(|u| u.table.clone()) {
            t.selectRowIndexes_byExtendingSelection(&NSIndexSet::indexSetWithIndex(v), false);
        }
    }

    pub fn run(verb: &str, arg: &str) {
        match verb {
            // add TERM[\tKIND]: typed into the field, the kind picked, then Add (as Return does).
            "add" => {
                let (t, k) = arg.split_once('\t').unwrap_or((arg, "Auto"));
                with(|u| u.field.setStringValue(&ns(t)));
                pick(k);
                add_from_field();
            }
            // change OLD\tNEW: the term cell edited, through the data source's setter.
            "change" => {
                if let Some((old, new)) = arg.split_once('\t') {
                    if let Some(v) = view_row(old) {
                        set_cell("term", v, &ns(new));
                    }
                }
            }
            // kind TERM\tKIND: the kind cell's pop-up picked.
            "kind" => {
                if let Some((term, k)) = arg.split_once('\t') {
                    let i = kp::KINDS.iter().position(|x| kp::kind_label(*x) == k).unwrap_or(0);
                    if let Some(v) = view_row(term) {
                        set_cell("kind", v, &NSNumber::new_isize(i as isize));
                    }
                }
            }
            // remove TERM / drop TERM: the row selected, then the bottom button.
            "remove" | "drop" => {
                select(arg);
                remove_selected();
            }
            "cancel" => escape(),
            // sort KEY asc|desc: a column header clicked.
            "sort" => {
                let (k, dir) = arg.split_once(' ').unwrap_or((arg, "asc"));
                if let Some(t) = with(|u| u.table.clone()) {
                    t.setSortDescriptors(&NSArray::from_retained_slice(&[NSSortDescriptor::sortDescriptorWithKey_ascending(Some(&ns(k)), dir != "desc")]));
                }
            }
            // type TEXT: the add field's text set as keys would leave it (each keystroke ends the same way).
            "type" => {
                with(|u| u.field.setStringValue(&ns(arg)));
                field_changed();
            }
            // keys TEXT: each character as a key-down and key-up event sent to the panel's window, as typing arrives
            // (through the first-keys gate), into the add field; `keys` right after the open is typing at once.
            "keys" => keys(arg),
            // pick KIND: the add row's kind menu picked (the table shows that kind; Auto all).
            "pick" => pick(arg),
            // paste TEXT: TEXT on the clipboard and ⌘V pressed in the empty add field, through the panel's own
            // key-equivalent handling (the path a person's ⌘V takes); the clipboard is put back as it was after.
            "paste" => paste(arg),
            // cmdv TEXT: TEXT on the clipboard (the clipboard as it was kept, once, to put back) and a ⌘V key-down sent
            // to the panel's window as the window server's arrives (its key-equivalent pass first, then the window),
            // the field left as it is: `cmdv` right after the open is a paste pressed at once (item 668).
            "cmdv" => cmdv(arg),
            // clip-restore: the clipboard put back as `cmdv` found it, while it still holds the test's text.
            "clip-restore" => clip_restore(),
            "shot" => {
                if let Some(n) = with(|u| u.panel.windowNumber()) {
                    let _ = Command::new("/usr/sbin/screencapture").args(["-x", "-o", "-l", &n.to_string()]).arg(arg).status();
                }
            }
            _ => {}
        }
        dump();
    }

    fn keys(text: &str) {
        use objc2_app_kit::{NSEventModifierFlags, NSEventType};
        let Some((panel, field)) = with(|u| (u.panel.clone(), u.field.clone())) else { return };
        if panel.firstResponder().and_then(|r| r.downcast::<NSTextView>().ok()).is_none() {
            panel.makeFirstResponder(Some(&field));
        }
        let n = panel.windowNumber();
        for c in text.chars() {
            let s = ns(&c.to_string());
            for ty in [NSEventType::KeyDown, NSEventType::KeyUp] {
                // SAFETY: AppKit's key-event constructor; a nil graphics context is allowed.
                let ev: Option<Retained<NSEvent>> = unsafe {
                    msg_send![objc2::class!(NSEvent), keyEventWithType: ty, location: NSPoint::new(0.0, 0.0), modifierFlags: NSEventModifierFlags::empty(), timestamp: 0.0f64, windowNumber: n, context: std::ptr::null_mut::<AnyObject>(), characters: &*s, charactersIgnoringModifiers: &*s, isARepeat: false, keyCode: 0u16]
                };
                if let Some(e) = ev {
                    super::super::panel_keys::synthetic(|| panel.sendEvent(&e));
                }
            }
        }
    }

    thread_local! {
        /// The clipboard as the first `cmdv` found it, and the text it put there.
        static CLIP: RefCell<Option<(super::super::pasteboard::Saved, String)>> = const { RefCell::new(None) };
    }

    fn cmdv(text: &str) {
        use super::super::pasteboard;
        use objc2_app_kit::{NSEventModifierFlags, NSEventType};
        let general = pasteboard::open(None);
        let have = CLIP.with(|c| c.borrow().is_some());
        if !have {
            let pasteboard::Capture::Saved(saved) = pasteboard::Saved::capture(&general, 64 << 20) else { return };
            CLIP.with(|c| *c.borrow_mut() = Some((saved, String::new())));
        }
        pasteboard::set_string(&general, text);
        CLIP.with(|c| {
            if let Some((_, t)) = c.borrow_mut().as_mut() {
                *t = text.to_string();
            }
        });
        let Some((panel, field)) = with(|u| (u.panel.clone(), u.field.clone())) else { return };
        if panel.firstResponder().and_then(|r| r.downcast::<NSTextView>().ok()).is_none() {
            panel.makeFirstResponder(Some(&field));
        }
        // SAFETY: AppKit's key-event constructor; a nil graphics context is allowed.
        let ev: Option<Retained<NSEvent>> = unsafe {
            msg_send![objc2::class!(NSEvent), keyEventWithType: NSEventType::KeyDown, location: NSPoint::new(0.0, 0.0), modifierFlags: NSEventModifierFlags::Command, timestamp: 0.0f64, windowNumber: panel.windowNumber(), context: std::ptr::null_mut::<AnyObject>(), characters: &*ns("v"), charactersIgnoringModifiers: &*ns("v"), isARepeat: false, keyCode: 9u16]
        };
        if let Some(e) = ev {
            super::super::panel_keys::synthetic(|| {
                if !panel.performKeyEquivalent(&e) {
                    panel.sendEvent(&e);
                }
            });
        }
    }

    /// The clipboard put back as the first `cmdv` found it, only while it still holds the test's text (a newer copy
    /// wins). Also run when the probe panel closes.
    pub fn clip_restore() {
        use super::super::pasteboard;
        if let Some((saved, text)) = CLIP.with(|c| c.borrow_mut().take()) {
            let general = pasteboard::open(None);
            if pasteboard::string(&general).as_deref() == Some(text.as_str()) {
                saved.restore(&general);
            }
        }
    }

    /// Whether the last `paste` was taken by the panel's ⌘V handling.
    static PASTE_TAKEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    fn paste(text: &str) {
        use super::super::pasteboard;
        use objc2_app_kit::{NSEventModifierFlags, NSEventType};
        let general = pasteboard::open(None);
        let pasteboard::Capture::Saved(saved) = pasteboard::Saved::capture(&general, 64 << 20) else { return };
        let Some((panel, field)) = with(|u| (u.panel.clone(), u.field.clone())) else { return };
        let n = panel.windowNumber();
        // The gate runs clipboard suites beside this one: when another test changed the clipboard between the set
        // and the paste, the paste is tried again (at most three times).
        let mut taken = false;
        for _ in 0..3 {
            pasteboard::set_string(&general, text);
            panel.makeFirstResponder(None);
            field.setStringValue(&ns(""));
            panel.makeFirstResponder(Some(&field));
            // SAFETY: AppKit's key-event constructor; a nil graphics context is allowed.
            let ev: Option<Retained<NSEvent>> = unsafe {
                msg_send![objc2::class!(NSEvent), keyEventWithType: NSEventType::KeyDown, location: NSPoint::new(0.0, 0.0), modifierFlags: NSEventModifierFlags::Command, timestamp: 0.0f64, windowNumber: n, context: std::ptr::null_mut::<AnyObject>(), characters: &*ns("v"), charactersIgnoringModifiers: &*ns("v"), isARepeat: false, keyCode: 9u16]
            };
            taken = ev.is_some_and(|e| panel.performKeyEquivalent(&e));
            if field.stringValue().to_string() == text {
                break;
            }
        }
        PASTE_TAKEN.store(taken, Ordering::SeqCst);
        // Put back only while the clipboard still holds the test's text (a newer copy wins).
        if pasteboard::string(&general).as_deref() == Some(text) {
            saved.restore(&general);
        }
    }

    /// The add row's kind menu set to KIND (Auto, Name, Term, Email) and its action sent, as a person's
    /// pick sends it.
    fn pick(k: &str) {
        let Some(menu) = with(|u| {
            u.kind.selectItemAtIndex(kp::ADD_KINDS.iter().position(|x| x.eq_ignore_ascii_case(k)).unwrap_or(0) as NSInteger);
            u.kind.clone()
        }) else {
            return;
        };
        // SAFETY: the menu's own action and target (kindPicked: on Target), outside the UI borrow.
        unsafe { menu.sendAction_to(menu.action(), menu.target().as_deref()) };
    }

    /// The state as the window shows it: header, status, the rows in view order, buttons, the sort.
    fn dump() {
        let line = with(|u| {
            let rows: Vec<serde_json::Value> = (0..u.s.len()).map(|v| serde_json::json!([u.s.cell(v, "term"), u.s.cell(v, "kind"), u.s.cell(v, "source"), u.s.cell(v, "uses")])).collect();
            let shown = u.table.numberOfRows();
            serde_json::json!({
                "header": u.header.stringValue().to_string(), "status": u.status.stringValue().to_string(), "error": u.s.status.1,
                "rows": rows, "table_rows": shown, "selected": selected(u).map(|v| u.s.cell(v, "term")),
                "button": u.remove.title().to_string(), "cancel_shown": !u.cancel.isHidden(), "pending": u.s.pending.as_ref().map(|p| p.0.clone()),
                "sort": [kp::COLUMNS.iter().find(|(k, _)| SortBy::from_key(k) == Some(u.s.sort)).map(|(k, _)| *k), if u.s.ascending { "asc" } else { "desc" }],
                "field": u.field.stringValue().to_string(), "add_kind": kp::ADD_KINDS.get(usize::try_from(u.kind.indexOfSelectedItem()).unwrap_or(0)).copied().unwrap_or("Auto"), "frame": [u.panel.frame().origin.x, u.panel.frame().origin.y, u.panel.frame().size.width, u.panel.frame().size.height],
                "commits_in_flight": COMMITS.load(Ordering::SeqCst), "paste_taken": PASTE_TAKEN.load(Ordering::SeqCst), "launch": super::super::panel_launch::state(),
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
