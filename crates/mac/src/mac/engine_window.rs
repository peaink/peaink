//! The engine's screen on the Mac (feature `local-asr`, off in every public build; stage 2, 2026-12-25): a standard
//! titled window drawn with AppKit's own controls from dictation-core's `local_asr::screen` (what it says and what each
//! button does is the core's, the same on Windows and Linux).
//!
//! A PROCESS OF ITS OWN. The pill's menu item "Speech on this computer…" starts `dictation --engine-window`, which shows
//! the window and exits when it closes, so the bridge's memory is the same before the window opens and after it closes
//! (the pill's menus taught that AppKit leaves memory behind in a long-lived process). One window at a time: a second
//! start finds the lock (`local-asr/window.lock`) held and leaves. Closing the window while a download runs stops it;
//! what was fetched is kept, and the button says "Continue download" next time.
//!
//! ACCESSIBILITY. Native controls only: labels, radio buttons, a progress bar and push buttons, so VoiceOver reads each
//! by its title, the radio buttons carry their size's lines as their help, the bar its words as its value, and the
//! window follows the system's light or dark appearance. Return presses the default button and Escape closes (or
//! cancels a download); Tab reaches every control when the system's keyboard navigation is on, and the arrow keys move
//! between the sizes.
//!
//! THE RECORD (`--demo NAME`, the core's `screen::demo`): the named screen over a host that pretends the disk, memory
//! and processor, reading and writing nothing; with `--shot FILE.png` the window's image is written and the process
//! leaves without showing it, with `--appearance light|dark` it is drawn in that appearance, and with `--dump` every
//! control's role, title, accessibility words, state and key are printed as JSON lines (the gate's test of the names
//! and keys, read back from the real views).

use super::counters::log;
use dictation_core::local_asr::screen::{self, Action, Session, Tone, View};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, sel, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAccessibility, NSAppearance, NSEvent, NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSBitmapImageFileType, NSButton, NSColor, NSControlStateValueOff, NSControlStateValueOn, NSFont, NSFontWeightBold,
    NSFontWeightRegular, NSFontWeightSemibold, NSProgressIndicator, NSProgressIndicatorStyle, NSTextField, NSView, NSWindow, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_foundation::{NSDictionary, NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, NSTimer};
use std::cell::RefCell;
use std::sync::Arc;

/// The window's content width and margin (points).
const W: f64 = 560.0;
const PAD: f64 = 20.0;

/// The bridge's side: the pill's menu item. Starts the window's process and returns at once.
pub fn open() {
    let Some(exe) = std::env::current_exe().ok() else { return };
    match std::process::Command::new(&exe).arg("--engine-window").stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).spawn() {
        Ok(mut child) => {
            log(&format!("[local-asr] engine window opened (pid {})", child.id()));
            // Reaped on a small thread of its own, so the window's process never lingers as a zombie of the bridge.
            let _ = std::thread::Builder::new().name("engine-window-reap".into()).stack_size(32 * 1024).spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => log(&format!("[local-asr] engine window could not start: {e}")),
    }
}

struct Ui {
    s: Session,
    window: Retained<NSWindow>,
    content: Retained<NSView>,
    target: Retained<Target>,
    progress: Option<(Retained<NSProgressIndicator>, Retained<NSTextField>)>,
    last: Option<View>,
    timer: Option<Retained<NSTimer>>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Ui) -> R) -> Option<R> {
    UI.with(|u| u.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

const ACTIONS: [Action; 7] = [Action::Download, Action::Cancel, Action::UseIt, Action::StopUsing, Action::Remove, Action::UpdateHelper, Action::Close];

define_class!(
    /// A view whose origin is its top-left corner, so the screen is laid out from the top down.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "DictationEngineContent"]
    struct Content;

    impl Content {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }
        /// Escape cancels a download, else closes, whichever button holds Return.
        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> objc2::runtime::Bool {
            if event.keyCode() == 53 {
                press(escape_action());
                return objc2::runtime::Bool::YES;
            }
            // SAFETY: NSView's own handling for every other key.
            unsafe { msg_send![super(self), performKeyEquivalent: event] }
        }
    }
);

define_class!(
    /// The radio buttons' and push buttons' target, the timer's and the window's delegate.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "DictationEngineTarget"]
    struct Target;

    impl Target {
        #[unsafe(method(sizePicked:))]
        fn size_picked(&self, sender: Option<&AnyObject>) {
            let Some(b) = sender.and_then(|s| s.downcast_ref::<NSButton>()) else { return };
            let i = b.tag() as usize;
            with(|u| {
                u.s.select(i);
            });
            render();
        }
        #[unsafe(method(buttonPressed:))]
        fn button_pressed(&self, sender: Option<&AnyObject>) {
            let Some(b) = sender.and_then(|s| s.downcast_ref::<NSButton>()) else { return };
            let Some(a) = ACTIONS.get(b.tag() as usize).copied() else { return };
            press(a);
        }
        #[unsafe(method(tick:))]
        fn tick(&self, _t: Option<&AnyObject>) {
            if with(|u| u.s.tick()).unwrap_or(false) {
                render();
            }
        }
    }

    unsafe impl NSObjectProtocol for Target {}

    unsafe impl NSWindowDelegate for Target {
        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _n: &NSNotification) {
            with(|u| u.s.close());
            std::process::exit(0);
        }
    }
);

impl Target {
    fn new(mtm: MainThreadMarker) -> Retained<Target> {
        // SAFETY: NSObject's plain initializer.
        unsafe { msg_send![Target::alloc(mtm), init] }
    }
}

/// What Escape does now: cancel a download, else close.
fn escape_action() -> Action {
    if with(|u| u.s.busy()).unwrap_or(false) {
        Action::Cancel
    } else {
        Action::Close
    }
}

fn press(a: Action) {
    let out = with(|u| u.s.press(a));
    if out == Some(screen::Outcome::Close) {
        with(|u| u.window.close());
        return;
    }
    render();
}

fn ns(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

fn text(t: &str, size: f64, weight: f64, wrap: bool, mtm: MainThreadMarker) -> Retained<NSTextField> {
    let l = if wrap { NSTextField::wrappingLabelWithString(&ns(t), mtm) } else { NSTextField::labelWithString(&ns(t), mtm) };
    l.setFont(Some(&NSFont::systemFontOfSize_weight(size, weight)));
    l.setSelectable(false);
    l
}

/// Places a wrapping label at `y` across `width` and returns the y under it.
fn place_text(content: &NSView, l: &NSTextField, x: f64, y: f64, width: f64) -> f64 {
    l.setPreferredMaxLayoutWidth(width);
    let h = l.cell().map(|c| c.cellSizeForBounds(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(width, 10_000.0))).height).unwrap_or(17.0).ceil();
    l.setFrame(NSRect::new(NSPoint::new(x, y), NSSize::new(width, h)));
    content.addSubview(l);
    y + h
}

/// The view without its progress, to tell a progress tick (update the bar) from a change (draw again).
fn shape(v: &View) -> View {
    View { progress: v.progress.as_ref().map(|_| screen::ProgressView { fraction: 0.0, words: String::new() }), ..v.clone() }
}

/// Draws the session's view: in place when only the progress moved, else from scratch.
fn render() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    UI.with(|cell| {
        let mut g = cell.borrow_mut();
        let Some(u) = g.as_mut() else { return };
        let v = u.s.view();
        if u.last.as_ref().is_some_and(|l| shape(l) == shape(&v)) {
            if let (Some((bar, words)), Some(p)) = (&u.progress, &v.progress) {
                bar.setDoubleValue(p.fraction);
                // SAFETY: an NSString is a valid accessibility value.
                unsafe { bar.setAccessibilityValue(Some(&*ns(&p.words))) };
                words.setStringValue(&ns(&p.words));
            }
            u.last = Some(v);
            return;
        }
        build(u, &v, mtm);
        // The timer runs only while a download does.
        match (u.s.busy(), u.timer.is_some()) {
            (true, false) => {
                // SAFETY: the target outlives the timer (both live until the process exits); tick: is Target's.
                u.timer = Some(unsafe { NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(0.2, &u.target, sel!(tick:), None, true) });
            }
            (false, true) => {
                if let Some(t) = u.timer.take() {
                    t.invalidate();
                }
            }
            _ => {}
        }
        u.last = Some(v);
    });
}

fn build(u: &mut Ui, v: &View, mtm: MainThreadMarker) {
    for s in u.content.subviews().iter() {
        s.removeFromSuperview();
    }
    u.progress = None;
    u.window.setTitle(&ns(&v.title));
    let inner = W - 2.0 * PAD;
    let mut y = PAD;
    // SAFETY: AppKit's font weight constants.
    let (bold, semibold, regular) = unsafe { (NSFontWeightBold, NSFontWeightSemibold, NSFontWeightRegular) };
    let heading = text(&v.heading, 17.0, bold, true, mtm);
    heading.setAccessibilityRole(Some(&ns("AXHeading")));
    y = place_text(&u.content, &heading, PAD, y, inner) + 8.0;
    for p in &v.intro {
        y = place_text(&u.content, &text(p, 13.0, regular, true, mtm), PAD, y, inner) + 6.0;
    }
    y += 8.0;
    let group = text(&v.options_label, 13.0, semibold, false, mtm);
    y = place_text(&u.content, &group, PAD, y, inner) + 6.0;
    for (i, o) in v.options.iter().enumerate() {
        // SAFETY: the target lives until the process exits; sizePicked: is Target's.
        let r = unsafe { NSButton::radioButtonWithTitle_target_action(&ns(&o.title), Some(&u.target), Some(sel!(sizePicked:)), mtm) };
        r.setTag(i as isize);
        r.setState(if o.selected { NSControlStateValueOn } else { NSControlStateValueOff });
        r.setEnabled(o.enabled);
        r.setAccessibilityHelp(Some(&ns(&o.lines.join(" "))));
        r.setFont(Some(&NSFont::systemFontOfSize_weight(13.0, semibold)));
        r.setFrame(NSRect::new(NSPoint::new(PAD, y), NSSize::new(inner, 20.0)));
        u.content.addSubview(&r);
        y += 22.0;
        for line in &o.lines {
            let l = text(line, 12.0, regular, true, mtm);
            l.setTextColor(Some(&NSColor::secondaryLabelColor()));
            // VoiceOver reads these as the radio button's help; read again here they would be heard twice.
            l.setAccessibilityElement(false);
            if let Some(c) = l.cell() {
                c.setAccessibilityElement(false);
            }
            y = place_text(&u.content, &l, PAD + 22.0, y, inner - 22.0) + 2.0;
        }
        y += 8.0;
    }
    if let Some(p) = &v.progress {
        let bar = NSProgressIndicator::initWithFrame(NSProgressIndicator::alloc(mtm), NSRect::new(NSPoint::new(PAD, y), NSSize::new(inner, 20.0)));
        bar.setStyle(NSProgressIndicatorStyle::Bar);
        bar.setIndeterminate(false);
        bar.setMinValue(0.0);
        bar.setMaxValue(1.0);
        bar.setDoubleValue(p.fraction);
        bar.setAccessibilityLabel(Some(&ns("Download progress")));
        // SAFETY: an NSString is a valid accessibility value.
        unsafe { bar.setAccessibilityValue(Some(&*ns(&p.words))) };
        u.content.addSubview(&bar);
        y += 24.0;
        let words = text(&p.words, 12.0, regular, true, mtm);
        y = place_text(&u.content, &words, PAD, y, inner) + 8.0;
        u.progress = Some((bar, words));
    }
    if let Some(n) = &v.notice {
        let l = text(&n.text, 13.0, if n.tone == Tone::Error { semibold } else { regular }, true, mtm);
        let colour = match n.tone {
            Tone::Error => NSColor::systemRedColor(),
            Tone::Warning => NSColor::systemOrangeColor(),
            Tone::Good => NSColor::systemGreenColor(),
            Tone::Info => NSColor::labelColor(),
        };
        l.setTextColor(Some(&colour));
        y = place_text(&u.content, &l, PAD, y, inner) + 8.0;
    }
    y += 8.0;
    // The buttons, right to left from the margin, Close last on the right as the Mac lays out dialogs.
    let mut x = W - PAD;
    let mut first: Option<Retained<NSButton>> = None;
    for b in v.buttons.iter().rev() {
        let i = ACTIONS.iter().position(|a| *a == b.action).unwrap_or(0);
        // SAFETY: the target lives until the process exits; buttonPressed: is Target's.
        let btn = unsafe { NSButton::buttonWithTitle_target_action(&ns(&b.label), Some(&u.target), Some(sel!(buttonPressed:)), mtm) };
        btn.setTag(i as isize);
        btn.setEnabled(b.enabled);
        if b.default {
            btn.setKeyEquivalent(&ns("\r"));
            first = Some(btn.clone());
        }
        btn.sizeToFit();
        let bw = btn.frame().size.width.max(90.0);
        x -= bw;
        btn.setFrame(NSRect::new(NSPoint::new(x, y), NSSize::new(bw, 28.0)));
        u.content.addSubview(&btn);
        x -= 8.0;
    }
    y += 28.0 + PAD;
    // The window grows or shrinks to the screen's content, its top-left corner kept.
    let old = u.window.frame();
    u.window.setContentSize(NSSize::new(W, y));
    let new = u.window.frame();
    u.window.setFrameOrigin(NSPoint::new(old.origin.x, old.origin.y + old.size.height - new.size.height));
    u.content.setFrame(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(W, y)));
    if let Some(b) = first {
        u.window.setInitialFirstResponder(Some(&b));
        u.window.makeFirstResponder(Some(&b));
    }
}

/// One JSON line per control, read back from the views (the gate's test of names, states and keys).
fn dump(content: &NSView) {
    for v in content.subviews().iter() {
        let mut j = serde_json::json!({});
        if let Some(b) = v.downcast_ref::<NSButton>() {
            let radio = b.accessibilityRole().map(|r| r.to_string()).unwrap_or_default();
            j = serde_json::json!({"role": radio, "title": b.title().to_string(), "help": b.accessibilityHelp().map(|h| h.to_string()), "enabled": b.isEnabled(), "on": b.state() == NSControlStateValueOn, "key": b.keyEquivalent().to_string()});
        } else if let Some(t) = v.downcast_ref::<NSTextField>() {
            j = serde_json::json!({"role": t.accessibilityRole().map(|r| r.to_string()).unwrap_or_default(), "text": t.stringValue().to_string()});
        } else if let Some(p) = v.downcast_ref::<NSProgressIndicator>() {
            j = serde_json::json!({"role": p.accessibilityRole().map(|r| r.to_string()).unwrap_or_default(), "label": p.accessibilityLabel().map(|l| l.to_string()), "value": p.doubleValue()});
        }
        println!("{j}");
    }
}

/// The window as macOS's accessibility interface hands it to VoiceOver (NSAccessibility: the window's accessibility
/// children, depth first, each one's role, label, title, help, value, enabled and focused), then the key view loop
/// (the order Tab follows when the system's keyboard navigation is on). One JSON line each: the gate's test of names,
/// roles and focus order, read through the interface itself rather than from this file's own list of views.
fn dump_accessible(window: &NSWindow) {
    fn text(v: Option<Retained<AnyObject>>) -> Option<String> {
        // SAFETY: -description returns an NSString for any object.
        v.map(|v| unsafe { msg_send![&*v, description] }).map(|d: Retained<NSString>| d.to_string()).filter(|t| !t.is_empty())
    }
    fn walk(obj: &AnyObject, depth: usize) {
        type O = Option<Retained<AnyObject>>;
        // Only what the element answers: AppKit's own proxies (the title bar's) do not answer every getter, and an
        // unanswered selector would be an Objective-C exception.
        let has = |sel: objc2::runtime::Sel| -> bool {
            // SAFETY: -respondsToSelector: on an object.
            unsafe { msg_send![obj, respondsToSelector: sel] }
        };
        macro_rules! get_o {
            ($sel:ident) => {
                if has(sel!($sel)) {
                    // SAFETY: an NSAccessibility getter returning an object or nil, answered (checked above).
                    let v: O = unsafe { msg_send![obj, $sel] };
                    v
                } else {
                    None
                }
            };
        }
        macro_rules! get_b {
            ($sel:ident) => {
                has(sel!($sel)) && {
                    // SAFETY: an NSAccessibility BOOL getter, answered (checked above).
                    let v: bool = unsafe { msg_send![obj, $sel] };
                    v
                }
            };
        }
        let element = get_b!(isAccessibilityElement);
        if element || depth == 0 {
            println!(
                "{}",
                serde_json::json!({"ax": depth, "role": text(get_o!(accessibilityRole)), "label": text(get_o!(accessibilityLabel)), "title": text(get_o!(accessibilityTitle)), "help": text(get_o!(accessibilityHelp)), "value": text(get_o!(accessibilityValue)), "description": text(get_o!(accessibilityRoleDescription)), "enabled": get_b!(isAccessibilityEnabled), "focused": get_b!(isAccessibilityFocused)})
            );
        }
        let kids: Option<Retained<objc2_foundation::NSArray<AnyObject>>> = if has(sel!(accessibilityChildren)) {
            // SAFETY: accessibilityChildren returns an NSArray of objects or nil.
            unsafe { msg_send![obj, accessibilityChildren] }
        } else {
            None
        };
        if let Some(kids) = kids {
            for k in kids.iter() {
                walk(&k, depth + 1);
            }
        }
    }
    walk(window, 0);
    println!("{}", serde_json::json!({"escape": format!("{:?}", escape_action())}));
    let Some(start) = window.initialFirstResponder() else { return };
    let mut v = start.clone();
    let mut order = vec![];
    for _ in 0..32 {
        // The controls in the loop's order (the labels between them never take the keyboard).
        if let Some(b) = v.downcast_ref::<NSButton>() {
            order.push(b.title().to_string());
        }
        // SAFETY: a plain getter on a view of this window.
        match unsafe { v.nextKeyView() } {
            Some(n) if Retained::as_ptr(&n) != Retained::as_ptr(&start) => v = n,
            _ => break,
        }
    }
    println!("{}", serde_json::json!({"key_view_loop": order}));
}

/// Writes the window's image (its frame, title bar included) as a PNG.
fn shot(window: &NSWindow, content: &NSView, path: &str) -> bool {
    // SAFETY: a plain getter; the content view's superview is the window's frame view.
    let view = unsafe { content.superview() }.unwrap_or_else(|| objc2::Message::retain(content));
    let bounds = view.bounds();
    let Some(rep) = view.bitmapImageRepForCachingDisplayInRect(bounds) else { return false };
    view.cacheDisplayInRect_toBitmapImageRep(bounds, &rep);
    let _ = window;
    // SAFETY: an empty properties dictionary is valid for PNG.
    let Some(data) = (unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) }) else { return false };
    std::fs::write(path, data.to_vec()).is_ok()
}

/// `dictation --engine-window [--demo NAME] [--appearance light|dark] [--shot FILE.png] [--dump]`.
pub fn run_helper(args: &[String]) -> i32 {
    let Some(mtm) = MainThreadMarker::new() else { return 70 };
    let flag = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();
    let demo = flag("--demo");
    let shot_to = flag("--shot");
    let dumping = args.iter().any(|a| a == "--dump");
    let name = super::name::current();
    let session = match &demo {
        Some(d) => match screen::demo::session(d, &name) {
            Some(s) => s,
            None => {
                eprintln!("engine-window: no demo {d:?}; choose one of: {}", screen::demo::NAMES.join(", "));
                return 64;
            }
        },
        None => {
            // One window at a time.
            let dir = super::local_engine::models_dir();
            let _ = std::fs::create_dir_all(&dir);
            let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("window.lock"));
            match lock {
                Ok(f) if f.try_lock().is_ok() => std::mem::forget(f),
                Ok(_) => {
                    eprintln!("engine-window: the window is already open");
                    return 0;
                }
                Err(e) => {
                    eprintln!("engine-window: {e}");
                    return 74;
                }
            }
            Session::new(Arc::new(super::local_engine::Mac::new()), &name)
        }
    };
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    app.finishLaunching();
    let frame = NSRect::new(NSPoint::new(200.0, 200.0), NSSize::new(W, 400.0));
    // SAFETY: the designated initializer with a valid style mask and backing.
    let window: Retained<NSWindow> = unsafe {
        msg_send![NSWindow::alloc(mtm), initWithContentRect: frame, styleMask: NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Miniaturizable, backing: NSBackingStoreType::Buffered, defer: false]
    };
    // SAFETY: we keep our own reference; the process exits when it closes.
    unsafe { window.setReleasedWhenClosed(false) };
    // SAFETY: -setRestorable: takes a BOOL.
    let _: () = unsafe { msg_send![&window, setRestorable: false] };
    window.setAutorecalculatesKeyViewLoop(true);
    match flag("--appearance").as_deref() {
        // SAFETY: AppKit's appearance name constants.
        Some("dark") => window.setAppearance(NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua }).as_deref()),
        Some("light") => window.setAppearance(NSAppearance::appearanceNamed(unsafe { NSAppearanceNameAqua }).as_deref()),
        _ => {}
    }
    // SAFETY: a plain NSView subclass initialised with a frame.
    let content: Retained<Content> = unsafe { msg_send![Content::alloc(mtm), initWithFrame: NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(W, 400.0))] };
    let content: Retained<NSView> = content.into_super();
    window.setContentView(Some(&content));
    let target = Target::new(mtm);
    window.setDelegate(Some(ProtocolObject::from_ref(&*target)));
    UI.with(|u| *u.borrow_mut() = Some(Ui { s: session, window: window.clone(), content: content.clone(), target, progress: None, last: None, timer: None }));
    render();
    if dumping {
        dump(&content);
        window.recalculateKeyViewLoop();
        dump_accessible(&window);
    }
    if let Some(p) = shot_to {
        return if shot(&window, &content, &p) { 0 } else { 74 };
    }
    if dumping {
        return 0;
    }
    window.center();
    window.makeKeyAndOrderFront(None);
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
    app.run();
    0
}
