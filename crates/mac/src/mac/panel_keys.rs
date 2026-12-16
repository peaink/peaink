//! The key-term panel's first keys on the Mac (item 644): the window's key events through [`crate::early_keys`]'s gate,
//! so a key typed before the helper's text input is live is held and replayed in order, never lost. The rule and why
//! are in `early_keys.rs`; this file feeds it the panel's events and the field editor's state and carries out its steps
//! (a replay goes back through the panel's own `sendEvent:` or `performKeyEquivalent:` with the gate stepped aside).
//!
//! Test seams, honoured only in the probe (`DICTATION_KEYTERM_PANEL_PROBE=1`): `DICTATION_KEYTERM_PANEL_TEST_DROP_S`
//! drops every key and editing command (⌘V and the rest, item 668) that reaches the field within that many seconds of
//! the open, as the live text input did on a macOS 26 Mac, and `DICTATION_KEYTERM_PANEL_NO_GATE=1` turns the gate off,
//! the control that shows the drop is real.

use crate::early_keys::{self, Gate, Kind, Step};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{msg_send, sel, Message};
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSTextView, NSWindow};
use objc2_foundation::NSRange;
use std::cell::{Cell, RefCell};

/// How a held key goes on when its turn comes: the window's own dispatch, or its key-equivalent handling (⌘V and the
/// rest, which AppKit offers the window before dispatching the key).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Via {
    Window,
    KeyEquivalent,
}

type Held = (Retained<NSEvent>, Via);

/// The field editor's state a probe is judged by: its text, the selection, whether an input method composes.
#[derive(PartialEq)]
struct Snapshot(String, (usize, usize), bool);

thread_local! {
    static GATE: RefCell<Option<Gate<Held>>> = const { RefCell::new(None) };
    static WINDOW: RefCell<Option<Retained<NSWindow>>> = const { RefCell::new(None) };
    static SNAP: RefCell<Option<Snapshot>> = const { RefCell::new(None) };
    static REPLAYING: Cell<bool> = const { Cell::new(false) };
    static OPENED: Cell<f64> = const { Cell::new(0.0) };
    static DROP_S: Cell<f64> = const { Cell::new(0.0) };
    static KEYBOARD_SEEN: Cell<bool> = const { Cell::new(false) };
    static SYNTHETIC: Cell<bool> = const { Cell::new(false) };
}

/// Every event the panel's window gets: a key or a modifier press from the window server proves the keyboard reaches it.
/// A probe's own `keys` are made in this process, not by the window server (`synthetic`), so they never count.
pub fn note_event(event: &NSEvent) {
    use objc2_app_kit::NSEventType;
    if !SYNTHETIC.get() && !REPLAYING.get() && matches!(event.r#type(), NSEventType::KeyDown | NSEventType::FlagsChanged) {
        KEYBOARD_SEEN.set(true);
    }
}

/// The probe's `keys` mark the events it makes itself, so they never count as the keyboard reaching the window.
pub fn synthetic<R>(f: impl FnOnce() -> R) -> R {
    SYNTHETIC.set(true);
    let r = f();
    SYNTHETIC.set(false);
    r
}

/// Whether the keyboard has reached the panel's window since it opened.
pub fn keyboard_seen() -> bool {
    KEYBOARD_SEEN.get()
}

fn now() -> f64 {
    objc2_core_foundation::CFAbsoluteTimeGetCurrent()
}

/// The panel opened (its window shown, made key unless a probe): the gate starts closed.
pub fn arm(window: &NSWindow, probe: bool) {
    let env = dictation_core::env::var;
    if probe {
        DROP_S.set(env("DICTATION_KEYTERM_PANEL_TEST_DROP_S").ok().and_then(|v| v.parse().ok()).unwrap_or(0.0));
    }
    OPENED.set(now());
    WINDOW.with(|w| *w.borrow_mut() = Some(window.retain()));
    if !(probe && env("DICTATION_KEYTERM_PANEL_NO_GATE").as_deref() == Ok("1")) {
        GATE.with(|g| *g.borrow_mut() = Some(Gate::new(now())));
    }
}

/// Whether the panel's own handlers should pass this event straight to AppKit (a replay, or no gate).
pub fn replaying() -> bool {
    REPLAYING.get()
}

/// A key-down reached the panel's `sendEvent:`. True when the gate took it (held, or sent on by the gate itself).
pub fn window_key(event: &NSEvent) -> bool {
    let flags = event.modifierFlags();
    let cmd_ctrl = flags.intersects(NSEventModifierFlags::Command | NSEventModifierFlags::Control);
    let chars = event.characters().map(|c| c.to_string()).unwrap_or_default();
    let kind = if early_keys::types_text(&chars, cmd_ctrl) { Kind::Changes } else { Kind::Other };
    take(event, Via::Window, kind)
}

/// A key equivalent reached the panel's `performKeyEquivalent:`. True when the gate took it (held, or sent on by the
/// gate itself; the caller then answers "handled"); false when it is to be handled at once as before.
pub fn key_equivalent(event: &NSEvent) -> bool {
    // The panel's own editing commands (⌘V, ⌘X, ⌘A, ⌘Z, ⇧⌘Z, ⌘C; item 668) always go through the gate while it is
    // closed: one that will change the field is a probe like a typed key, so a ⌘V pressed at once is held until the
    // field takes it, and the keys typed after it wait for it.
    if let Some(action) = super::keyterm_panel::edit_action(event) {
        return match GATE.with(|g| g.borrow().as_ref().map(Gate::is_open)) {
            Some(true) => false,
            Some(false) => take(event, Via::KeyEquivalent, edit_kind(action)),
            // No gate (the probe's control): handled at once, where the seam's drop applies (`seam_drops`).
            None => false,
        };
    }
    // Any other ⌘ or ⌃ shortcut waits only behind held keys. Not a plain key: AppKit may offer a plain key to the
    // key-equivalent pass too before dispatching it, and held here it would be replayed as a key equivalent, which no
    // field takes; plain keys wait in `window_key`.
    let shortcut = event.modifierFlags().intersects(NSEventModifierFlags::Command | NSEventModifierFlags::Control);
    if !shortcut || !GATE.with(|g| g.borrow().as_ref().is_some_and(|g| g.holding())) {
        return false;
    }
    take(event, Via::KeyEquivalent, Kind::Other)
}

/// Whether an editing command will change the field now, so that its landing can be seen (`Kind::Changes`): ⌘V with
/// text on the clipboard (only its types are looked at, never its contents), ⌘X with a selection, ⌘A with the text
/// not all selected, ⌘Z or ⇧⌘Z with something to undo or redo. ⌘C never changes the field.
fn edit_kind(action: Sel) -> Kind {
    let tv = text_view();
    let changes = if action == sel!(paste:) {
        clipboard_has_text()
    } else if let Some(tv) = tv {
        let sel: NSRange = tv.selectedRange();
        let len = tv.string().length();
        if action == sel!(cut:) {
            sel.length > 0
        } else if action == sel!(selectAll:) {
            len > 0 && (sel.location, sel.length) != (0, len)
        } else if action == sel!(undo:) || action == sel!(redo:) {
            // SAFETY: NSResponder's undoManager, then NSUndoManager's canUndo / canRedo.
            let um: Option<Retained<AnyObject>> = unsafe { msg_send![&*tv, undoManager] };
            um.is_some_and(|um| if action == sel!(undo:) { unsafe { msg_send![&*um, canUndo] } } else { unsafe { msg_send![&*um, canRedo] } })
        } else {
            false
        }
    } else {
        false
    };
    if changes {
        Kind::Changes
    } else {
        Kind::Other
    }
}

/// Whether the clipboard offers plain text, read from its types alone (reading the types asks the person nothing and
/// reads no contents).
fn clipboard_has_text() -> bool {
    let pb = super::pasteboard::open(None);
    pb.types().is_some_and(|ts| ts.to_vec().iter().any(|t| t.to_string() == "public.utf8-plain-text"))
}

fn take(event: &NSEvent, via: Via, kind: Kind) -> bool {
    let steps = GATE.with(|g| g.borrow_mut().as_mut().map(|g| g.key((event.retain(), via), kind, now())));
    match steps {
        // No gate (the probe's control): the seam's drop still applies, so the control loses the early keys.
        None => via == Via::Window && dropping(),
        Some(s) => {
            run(s);
            true
        }
    }
}

fn run(steps: Vec<Step<Held>>) {
    for s in steps {
        match s {
            Step::Send(h) => replay(&h),
            Step::Probe(h) => {
                SNAP.with(|x| *x.borrow_mut() = snapshot());
                replay(&h);
            }
            Step::CheckIn(after) => {
                drop(super::sys::add_timer(after, 0.0, || {
                    let changed = SNAP.with(|x| *x.borrow() != snapshot());
                    let next = GATE.with(|g| g.borrow_mut().as_mut().map(|g| g.observe(changed, now())));
                    if let Some(n) = next {
                        run(n);
                    }
                }));
            }
        }
    }
}

/// A held key sent on through the panel's own handler, the gate stepped aside.
fn replay((event, via): &Held) {
    let Some(w) = WINDOW.with(|w| w.borrow().clone()) else { return };
    // The probe's seam: a key reaching the field this soon after the open is lost, as on a macOS 26 Mac (an editing
    // command's is in the panel's `performKeyEquivalent:`, `seam_drops`).
    if *via == Via::Window && dropping() {
        return;
    }
    REPLAYING.set(true);
    match via {
        Via::Window => w.sendEvent(event),
        Via::KeyEquivalent => {
            let _ = w.performKeyEquivalent(event);
        }
    }
    REPLAYING.set(false);
}

/// The probe's seam (`DICTATION_KEYTERM_PANEL_TEST_DROP_S`): whether a key reaching the field now is lost.
fn dropping() -> bool {
    now() - OPENED.get() < DROP_S.get()
}

/// The probe's seam for an editing command (item 668): whether one performed now is lost, as a ⌘V pressed at once was
/// on a macOS 26 Mac (the clipboard read, the field left empty). Asked where the panel performs the command, so a
/// command run at once and one replayed by the gate meet the same field.
pub fn seam_drops() -> bool {
    dropping()
}

/// The first responder, when it is a text view (the add field's editor, or a cell's).
fn text_view() -> Option<Retained<NSTextView>> {
    let w = WINDOW.with(|w| w.borrow().clone())?;
    w.firstResponder()?.downcast::<NSTextView>().ok()
}

/// The first responder's text state, when it is a text view (the add field's editor, or a cell's).
fn snapshot() -> Option<Snapshot> {
    let tv = text_view()?;
    let sel: NSRange = tv.selectedRange();
    Some(Snapshot(tv.string().to_string(), (sel.location, sel.length), {
        // SAFETY: NSTextInputClient's hasMarkedText, which NSTextView implements.
        let marked: bool = unsafe { msg_send![&*tv, hasMarkedText] };
        marked
    }))
}
