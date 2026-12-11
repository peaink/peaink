//! Renaming the app in place (2026-11-29, the owner: "allowing white label or users rename it to
//! whatever they like ... in-place easily via gui point and click"): a click on the pill's name, or
//! the pill menu's "Rename…", opens a text field exactly over the name, holding it selected; Return
//! or a click elsewhere saves, Esc cancels, an empty field restores the default.
//!
//! The field is shown by a single-use process of this binary (`dictation --rename-helper`), as the
//! menus are (menu_helper.rs's WHY: what AppKit keeps after a menu, and a text field's field editor,
//! is AppKit's memory, never returned; here it leaves with the helper). Its panel is non-activating
//! and may become key, so it takes the typing without activating anything: the app being dictated
//! into stays frontmost, and nothing but the field sees the keys.
//!
//! The protocol: the bridge writes one JSON line (where the name is on screen, the name, its font
//! size) and later, maybe, `commit` or `cancel` lines; the helper prints the text to save on stdout
//! (nothing when cancelled) and exits. The bridge validates and saves it (dictation-core's rules) and
//! redraws the pill. A dictation started while the field is open (Left ⌥⌥, the mic button) cancels
//! the edit first, so the dictation hotkey is never swallowed and its text never lands in the field.

use super::counters::log;
use dictation_core::display_name as dn;
use objc2::rc::Retained;
use objc2::runtime::{ProtocolObject, Sel};
use objc2::{define_class, msg_send, sel, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAccessibility, NSAppearance, NSAppearanceCustomization, NSAppearanceNameDarkAqua, NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSColor, NSControl, NSControlTextEditingDelegate, NSEvent, NSEventMask, NSFont, NSFontWeightRegular,
    NSFontWeightSemibold, NSPanel, NSResponder, NSScreen, NSTextAlignment, NSTextField, NSTextFieldDelegate, NSTextView, NSView, NSWindow, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_foundation::{NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString};
use std::cell::{Cell, RefCell};
use std::io::{BufRead, Write};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::Mutex;

/// A field left open longer than this is cancelled (nobody is typing in it).
const HELPER_TIMEOUT_S: f64 = 300.0;
/// Clicks elsewhere in the first moments are the click (or double-click) that opened the field.
const OPEN_GRACE_S: f64 = 0.45;

// ── the bridge's side ─────────────────────────────────────────────────────────

/// The open edit: the helper's stdin (for commit and cancel), when it opened, and its pid.
static EDIT: Mutex<Option<(ChildStdin, std::time::Instant, i32)>> = Mutex::new(None);

/// Whether a rename field is open. A helper still there well past its own time-out is wedged: it
/// is killed and forgotten, so the pill never waits on a field nobody can see.
pub fn editing() -> bool {
    let Ok(mut g) = EDIT.lock() else { return false };
    if let Some((_, at, pid)) = g.as_ref() {
        if at.elapsed().as_secs_f64() > HELPER_TIMEOUT_S + 30.0 {
            // SAFETY: a signal to our own child's pid (the reader thread still reaps it).
            unsafe { libc::kill(*pid, libc::SIGKILL) };
            log(&format!("[name] rename helper {pid} outlived its time-out; killed"));
            *g = None;
        }
    }
    g.is_some()
}

/// Seconds since the field opened (None when none is open).
pub fn open_for() -> Option<f64> {
    EDIT.lock().ok().and_then(|g| g.as_ref().map(|(_, at, _)| at.elapsed().as_secs_f64()))
}

fn send(line: &str) {
    if let Ok(mut g) = EDIT.lock() {
        if let Some((stdin, _, _)) = g.as_mut() {
            let _ = stdin.write_all(format!("{line}\n").as_bytes());
            let _ = stdin.flush();
        }
    }
}

/// Saves what is in the field and closes it (a click on the pill outside the field).
pub fn commit() {
    send("commit");
}

/// Closes the field without saving (a dictation starts, the pill hides).
pub fn cancel() {
    if editing() {
        log("[name] rename cancelled (a dictation started or the pill closed)");
        send("cancel");
    }
}

/// Opens the field over the name: `x`, `top` (screen points, AppKit's bottom-left origin) and
/// `width` of the name as drawn, its font size. `saved` runs on the main thread after a save,
/// `closed` after every end (saved, cancelled or failed).
pub fn start(x: f64, top: f64, width: f64, font_size: f64, current: &str, saved: fn(), closed: fn()) {
    if editing() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        super::sys::on_main(closed);
        return log("[name] rename helper: no path to this binary");
    };
    let spec = serde_json::json!({"x": x, "top": top, "w": width, "size": font_size, "name": current, "default": dn::DEFAULT, "max": dn::MAX_NAME_CHARS}).to_string();
    let child = Command::new(&exe).arg("--rename-helper").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => {
            super::sys::on_main(closed);
            return log(&format!("[name] rename helper failed to start: {e}"));
        }
    };
    super::counters::bump(super::counters::Counter::Spawn);
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        super::sys::on_main(closed);
        return;
    };
    if stdin.write_all(format!("{spec}\n").as_bytes()).and_then(|_| stdin.flush()).is_err() {
        let _ = child.kill();
        let _ = child.wait();
        super::sys::on_main(closed);
        return log("[name] rename helper did not take its input");
    }
    if let Ok(mut g) = EDIT.lock() {
        *g = Some((stdin, std::time::Instant::now(), child.id() as i32));
    }
    log("[name] rename field open");
    let _ = std::thread::Builder::new().name("inkwire-rename".into()).spawn(move || {
        let mut out = String::new();
        let _ = std::io::BufReader::new(stdout).read_line(&mut out);
        let status = child.wait();
        if let Ok(mut g) = EDIT.lock() {
            *g = None;
        }
        let typed = out.strip_suffix('\n').unwrap_or(&out).to_string();
        match status {
            Ok(s) if s.success() && !out.is_empty() => match super::name::save(&typed) {
                Ok(_) => super::sys::on_main(saved),
                Err(e) => log(&format!("[name] not renamed: {e}")),
            },
            Ok(s) if s.success() => log("[name] rename closed without a change"),
            other => log(&format!("[name] rename helper failed: {other:?}")),
        }
        super::sys::on_main(closed);
    });
}

// ── the helper's side (`dictation --rename-helper`) ─────────────────────────────

define_class!(
    /// May become key without activating its app: the typing goes to the field, and the app
    /// being dictated into stays frontmost.
    #[unsafe(super(NSPanel, NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "InkwireRenamePanel"]
    struct RenamePanel;

    impl RenamePanel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            true
        }
        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main(&self) -> bool {
            false
        }
    }
);

struct Ui {
    field: Retained<NSTextField>,
    caption: Retained<NSTextField>,
    count: Retained<NSTextField>,
    default: String,
    max: usize,
    opened: f64,
    done: Cell<bool>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "InkwireRenameTarget"]
    struct RenameTarget;

    unsafe impl NSObjectProtocol for RenameTarget {}

    unsafe impl NSControlTextEditingDelegate for RenameTarget {
        #[unsafe(method(controlTextDidChange:))]
        fn control_text_did_change(&self, _n: &NSNotification) {
            refresh();
        }

        #[unsafe(method(control:textView:doCommandBySelector:))]
        unsafe fn do_command(&self, _c: &NSControl, _t: &NSTextView, cmd: Sel) -> bool {
            if cmd == sel!(insertNewline:) {
                finish(End::Return);
                true
            } else if cmd == sel!(cancelOperation:) {
                finish(End::Cancel);
                true
            } else {
                false
            }
        }
    }

    unsafe impl NSTextFieldDelegate for RenameTarget {}

    unsafe impl NSWindowDelegate for RenameTarget {
        /// A click in another window (any app's) takes the key status: that is "a click outside".
        #[unsafe(method(windowDidResignKey:))]
        fn window_did_resign_key(&self, _n: &NSNotification) {
            finish(End::Outside);
        }
    }
);

impl RenameTarget {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        // SAFETY: NSObject's init.
        unsafe { msg_send![Self::alloc(mtm), init] }
    }
}

fn caption_color(error: bool) -> Retained<NSColor> {
    if error {
        // systemRed in dark mode reads at 5.2:1 on the panel's fill (WCAG AA for small text).
        NSColor::colorWithSRGBRed_green_blue_alpha(1.0, 0.45, 0.42, 1.0)
    } else {
        NSColor::colorWithWhite_alpha(0.72, 1.0)
    }
}

/// The caption and the counter for what is in the field now.
fn refresh() {
    UI.with(|u| {
        let g = u.borrow();
        let Some(ui) = g.as_ref() else { return };
        let text = ui.field.stringValue().to_string();
        let (caption, error) = match dn::parse(&text) {
            Ok(n) if dn::is_default(&n) && text.trim().is_empty() => (format!("Empty: Return restores \u{201C}{}\u{201D}", ui.default), false),
            Ok(_) => ("Return to save · Esc to cancel".to_string(), false),
            Err(e) => (format!("{} · Esc to cancel", capitalise(&e.text())), true),
        };
        ui.caption.setStringValue(&NSString::from_str(&caption));
        ui.caption.setTextColor(Some(&caption_color(error)));
        let n = dn::chars(text.trim());
        ui.count.setStringValue(&NSString::from_str(&format!("{n}/{}", ui.max)));
        ui.count.setTextColor(Some(&caption_color(n > ui.max)));
    });
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

/// How an edit ends.
#[derive(Clone, Copy, PartialEq)]
enum End {
    /// Return: saves a valid name; an invalid one keeps the field open (the caption says why; no beep).
    Return,
    /// Esc, the bridge's cancel, its end, the time-out: nothing saved.
    Cancel,
    /// A click elsewhere (another window, the desktop, the pill): saves a valid name, drops an
    /// invalid one; ignored in the first moments (the click that opened the field, or its second half).
    Outside,
    /// The bridge's commit (a click on the pill): saves a valid name, drops an invalid one.
    Commit,
}

/// Ends the edit as `how` says: prints the text to save (a valid name), else nothing, and exits.
fn finish(how: End) {
    let out = UI.with(|u| {
        let g = u.borrow();
        let ui = g.as_ref()?;
        // The probes' pin (DICTATION_RENAME_PIN): a click or app switch elsewhere on the Mac under
        // test must not end the field the probe is about to cancel with a dictation start.
        let pinned = dictation_core::env::var_os("DICTATION_RENAME_PIN").is_some();
        if ui.done.get() || (how == End::Outside && (pinned || now() - ui.opened < OPEN_GRACE_S)) {
            return None;
        }
        let text = ui.field.stringValue().to_string();
        let valid = dn::parse(&text).is_ok();
        if how == End::Return && !valid {
            return None;
        }
        ui.done.set(true);
        Some((how != End::Cancel && valid).then_some(text))
    });
    let Some(out) = out else { return };
    if let Some(t) = out {
        let mut o = std::io::stdout().lock();
        let _ = o.write_all(format!("{}\n", t.replace('\n', " ")).as_bytes());
        let _ = o.flush();
    }
    std::process::exit(0);
}

fn now() -> f64 {
    objc2_core_foundation::CFAbsoluteTimeGetCurrent()
}

fn label(text: &str, size: f64, mtm: MainThreadMarker) -> Retained<NSTextField> {
    let l = NSTextField::labelWithString(&NSString::from_str(text), mtm);
    // SAFETY: AppKit's weight constant.
    l.setFont(Some(&NSFont::systemFontOfSize_weight(size, unsafe { NSFontWeightRegular })));
    l.setTextColor(Some(&caption_color(false)));
    l
}

/// `dictation --rename-helper`: one JSON line on stdin ({x, top, w, size, name, default, max}), then
/// optional `commit` / `cancel` lines. Prints the text to save, or nothing. Exit 0, 65 for bad input.
pub fn run_helper() -> i32 {
    let Some(mtm) = MainThreadMarker::new() else { return 70 };
    let mut first = String::new();
    let mut stdin = std::io::BufReader::new(std::io::stdin());
    let _ = stdin.read_line(&mut first);
    let Ok(spec) = serde_json::from_str::<serde_json::Value>(&first) else { return 65 };
    let (Some(x), Some(top), Some(name)) = (spec["x"].as_f64(), spec["top"].as_f64(), spec["name"].as_str()) else { return 65 };
    let name_w = spec["w"].as_f64().unwrap_or(80.0);
    let size = spec["size"].as_f64().unwrap_or(13.0);
    let default = spec["default"].as_str().unwrap_or(dn::DEFAULT).to_string();
    let max = spec["max"].as_u64().unwrap_or(dn::MAX_NAME_CHARS as u64) as usize;

    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    app.finishLaunching();

    // Geometry: the field's text sits where the name was drawn; the caption under it.
    // pad_x 4: the panel starts at the pill's status dot's right edge, never across it.
    let (pad, pad_x, field_h, cap_h) = (8.0, 4.0, size + 11.0, 15.0);
    let width = (name_w + 100.0).clamp(236.0, 400.0);
    let height = pad + field_h + 4.0 + cap_h + pad - 2.0;
    let mut origin = NSPoint::new(x - pad_x - 2.0, top + pad + (field_h - size - 3.0) / 2.0 - height);
    if let Some(s) = NSScreen::screens(mtm).iter().find(|s| {
        let f = s.frame();
        x >= f.origin.x && x <= f.origin.x + f.size.width && top >= f.origin.y && top <= f.origin.y + f.size.height
    }) {
        let v = s.visibleFrame();
        origin.x = origin.x.clamp(v.origin.x + 4.0, v.origin.x + v.size.width - width - 4.0);
        origin.y = origin.y.clamp(v.origin.y + 4.0, v.origin.y + v.size.height - height);
    }
    let frame = NSRect::new(origin, NSSize::new(width, height));
    // SAFETY: the designated initializer with a valid style mask and backing.
    let panel: Retained<RenamePanel> = unsafe {
        msg_send![RenamePanel::alloc(mtm), initWithContentRect: frame, styleMask: NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel, backing: NSBackingStoreType::Buffered, defer: false]
    };
    // Above the pill (status level), dark like it in either system appearance.
    panel.setLevel(objc2_app_kit::NSStatusWindowLevel + 1);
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
        l.setCornerRadius(10.0);
        l.setBackgroundColor(Some(&objc2_core_graphics::CGColor::new_generic_gray(0.11, 1.0)));
        l.setBorderWidth(1.0);
        l.setBorderColor(Some(&objc2_core_graphics::CGColor::new_generic_gray(1.0, 0.16)));
    }
    panel.setContentView(Some(&content));

    let field = NSTextField::textFieldWithString(&NSString::from_str(name), mtm);
    // SAFETY: AppKit's weight constant.
    field.setFont(Some(&NSFont::systemFontOfSize_weight(size, unsafe { NSFontWeightSemibold })));
    field.setPlaceholderString(Some(&NSString::from_str(&default)));
    field.setFrame(NSRect::new(NSPoint::new(pad_x, height - pad - field_h), NSSize::new(width - pad_x - pad, field_h)));
    // No bezel: the focus ring is the field's only outline (a bezel under it drew a double border).
    field.setBezeled(false);
    field.setTextColor(Some(&NSColor::colorWithWhite_alpha(1.0, 1.0)));
    field.setBackgroundColor(Some(&NSColor::colorWithWhite_alpha(0.17, 1.0)));
    field.setDrawsBackground(true);
    field.setAccessibilityLabel(Some(&NSString::from_str("Name shown on the dictation pill")));
    content.addSubview(&field);

    let count = label("", 10.5, mtm);
    count.setAlignment(NSTextAlignment::Right);
    count.setFrame(NSRect::new(NSPoint::new(width - pad - 50.0, pad - 3.0), NSSize::new(50.0, cap_h)));
    content.addSubview(&count);
    let caption = label("", 10.5, mtm);
    caption.setFrame(NSRect::new(NSPoint::new(pad_x + 2.0, pad - 3.0), NSSize::new(width - pad_x - pad - 56.0, cap_h)));
    content.addSubview(&caption);

    let target = RenameTarget::new(mtm);
    // SAFETY: the delegate (target) lives until the process exits; the field holds it weakly.
    unsafe { field.setDelegate(Some(ProtocolObject::from_ref(&*target))) };
    panel.setDelegate(Some(ProtocolObject::from_ref(&*target)));
    UI.with(|u| *u.borrow_mut() = Some(Ui { field: field.clone(), caption, count, default, max, opened: now(), done: Cell::new(false) }));
    refresh();

    panel.makeKeyAndOrderFront(None);
    panel.makeFirstResponder(Some(&field));
    // SAFETY: selectText: takes any sender.
    unsafe { field.selectText(None) };

    // A click anywhere else (another app's window, the desktop, the pill itself): save.
    let monitor_block = block2::RcBlock::new(|_e: std::ptr::NonNull<NSEvent>| finish(End::Outside));
    let _monitor = NSEvent::addGlobalMonitorForEventsMatchingMask_handler(NSEventMask::LeftMouseDown | NSEventMask::RightMouseDown, &monitor_block);
    // The bridge's commands, and its end (stdin closed): cancel.
    let _ = std::thread::Builder::new().name("rename-stdin".into()).spawn(move || {
        let mut line = String::new();
        loop {
            line.clear();
            match stdin.read_line(&mut line) {
                Ok(0) | Err(_) => break super::sys::on_main(|| finish(End::Cancel)),
                Ok(_) if line.trim() == "commit" => super::sys::on_main(|| finish(End::Commit)),
                Ok(_) if line.trim() == "cancel" => break super::sys::on_main(|| finish(End::Cancel)),
                Ok(_) => {}
            }
        }
    });
    let _t = super::sys::add_timer(HELPER_TIMEOUT_S, 0.0, || finish(End::Cancel));
    // The probes' hooks (--probe-gpt-pill-name): a screenshot of this window alone, then, maybe,
    // text put in the field and Return, so the save path runs with no key posted anywhere.
    let shot = dictation_core::env::var_os("DICTATION_RENAME_SHOT").map(std::path::PathBuf::from);
    let typed = dictation_core::env::var("DICTATION_RENAME_TYPE").ok();
    let number = panel.windowNumber();
    let _hook = (shot.is_some() || typed.is_some()).then(|| {
        super::sys::add_timer(0.7, 0.0, move || {
            if let Some(t) = &typed {
                UI.with(|u| {
                    if let Some(ui) = u.borrow().as_ref() {
                        ui.field.setStringValue(&NSString::from_str(t));
                    }
                });
                refresh();
            }
            if let Some(out) = &shot {
                // Where the panel is (screen points), for a composite with the pill's own shot.
                let f = UI.with(|u| u.borrow().as_ref().and_then(|ui| ui.field.window()).map(|w| w.frame()));
                if let Some(f) = f {
                    let _ = std::fs::write(out.with_extension("frame"), format!("{} {} {} {}\n", f.origin.x, f.origin.y, f.size.width, f.size.height));
                }
                let _ = Command::new("/usr/sbin/screencapture").args(["-x", "-o", "-l", &number.to_string()]).arg(out).status();
            }
            if typed.is_some() {
                finish(End::Return);
            }
        })
    });
    let _keep = (&target, &panel);
    app.run();
    0
}

