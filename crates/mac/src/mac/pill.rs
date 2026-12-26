//! The floating pill of a ChatGPT dictation (GPTRecordingPill.swift, the same look and rules):
//! recording (level bars from the recorder's meter, speech coloured against the room's tracked
//! floor, the elapsed time, the input), transcribing (the recording's overview with a wave and the
//! bars lighting along the expected wait), polishing, done or raw text, failed, and the idle pill
//! with the template and model pickers. Draggable; its spot (dictation-core `pill_spot`, the same
//! schema on every system) and presence are remembered (`pill_model::save_spot`, `save_state`).
//!
//! HOW IT IS DRAWN. Nothing is drawn in this process but text: the fill, the border, the dot and
//! the 48 bars are plain CALayer properties the window server composites, and each string is its
//! own small CATextLayer (the largest about 380 x 16 points), redrawn only when that string
//! changes. The Swift pill learned why (GPTPillView's WHY, 2026-11-29): drawing the whole 420 x 88
//! pill in one surface switched the bridge's drawing to a GPU context, 197 MB of graphics memory
//! per dictation. Everything that moves while transcribing is a Core Animation animation scheduled
//! once and run by the render server, capped at 30 Hz; while hidden there is no timer and no
//! animation, and nothing exists before the first show.
//!
//! THREADS. Every function here runs on the main thread (AppKit's); callers on other threads use
//! `sys::on_main`. The state lives in a thread-local; a menu is built inside it and popped up after
//! it is released, so a menu's own run loop never meets a held borrow.

use super::counters::log;
use super::polish_call as pc;
use super::sys;
use crate::pill_model as m;
use dictation_core::actions::{CANCEL_LABEL, CANCEL_SYMBOL};
use dictation_core::display_name as dn;
use dictation_core::polish_styles::{self as ps, Lang};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, sel, AllocAnyThread, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityCustomAction, NSTrackingArea, NSTrackingAreaOptions, NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSControlStateValueOff, NSControlStateValueOn, NSEvent, NSFont, NSFontWeightMedium, NSFontWeightSemibold, NSMenu, NSMenuItem, NSPanel, NSResponder, NSScreen,
    NSStatusWindowLevel, NSView, NSWindow, NSWindowCollectionBehavior, NSWindowDelegate, NSWindowStyleMask, NSWorkspace,
};
use objc2_core_foundation::{CFRetained, CFRunLoop, CFRunLoopTimer, CFType, CGFloat, CGPoint, CGRect, CGSize, CFAbsoluteTimeGetCurrent};
use objc2_core_graphics::CGColor;
use objc2_foundation::{NSArray, NSNotification, NSNumber, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, NSValue};
use objc2_quartz_core::{
    kCAAlignmentCenter, kCAAlignmentRight, kCAAnimationCubic, kCAFillModeBackwards, kCAFillModeBoth, kCAMediaTimingFunctionEaseIn, kCAMediaTimingFunctionEaseInEaseOut, kCATransitionFade, kCATruncationEnd, CABasicAnimation, CACurrentMediaTime,
    CAFrameRateRange, CAKeyframeAnimation, CALayer, CAMediaTiming, CAMediaTimingFunction, CATextLayer, CATransaction, CATransform3D, CATransition,
};
use std::cell::RefCell;
use std::collections::HashMap;

const BAR_W: f64 = 5.0;
const BAR_GAP: f64 = 3.0;
const BAR_MAX_H: f64 = 36.0;
const BAR_MID_Y: f64 = 46.0;
const METER_RIGHT: f64 = m::PILL_W - 20.0;
const RADIUS: f64 = 12.0;
/// The display name: where it starts, its size (a step above every other line), and the least of
/// it shown before the secondary text gives way.
const NAME_X: f64 = 30.0;
const NAME_SIZE: f64 = 13.0;
const NAME_MIN: f64 = 72.0;
const HEADER_GAP: f64 = 9.0;
/// The transcription engine, shown beside the name in every state.
const ENGINE: &str = "ChatGPT";
/// The secondary text's grey: 6.0:1 on the pill's fill (WCAG AA for small text).
const ENGINE_GRAY: f64 = 0.62;
/// The idle chips: the space before the first and between them.
const CHIP_LEAD: f64 = 10.0;
const CHIP_GAP: f64 = 6.0;
/// The hint line while the pointer is on the name (the same words on every system).
/// Plain text: a pencil glyph came from a fallback symbol font, +240 KB on the first hover.
const HOVER_HINT: &str = dn::RENAME_HINT;
/// The cancel control at the header's right end (item 473): dictation-core's symbol, its width
/// and where a click on it counts (the glyph plus a margin, so a quick click lands).
const CANCEL_SIZE: f64 = 17.0;
const CANCEL_W: f64 = 20.0;
const CANCEL_SLOP: f64 = 4.0;

fn bar_x(i: usize) -> f64 {
    let meter_w = m::BARS as f64 * (BAR_W + BAR_GAP) - BAR_GAP;
    METER_RIGHT - meter_w + i as f64 * (BAR_W + BAR_GAP)
}

fn rgb(hex: u32) -> CFRetained<CGColor> {
    let c = |s: u32| ((hex >> s) & 0xFF) as CGFloat / 255.0;
    CGColor::new_srgb(c(16), c(8), c(0), 1.0)
}

fn gray(white: f64, alpha: f64) -> CFRetained<CGColor> {
    CGColor::new_generic_gray(white, alpha)
}

/// A CF object as the `id` an animation's from/to value takes (toll-free bridged).
fn obj<T: ?Sized>(r: &T) -> &AnyObject {
    // SAFETY: CGColor, NSValue and NSNumber are all Objective-C objects (CF types bridge to id).
    unsafe { &*(r as *const T as *const AnyObject) }
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> CGRect {
    CGRect::new(CGPoint::new(x, y), CGSize::new(w, h))
}

/// One CATransaction with implicit animations off: every model change here is instant unless an
/// explicit animation says otherwise.
fn quiet<R>(f: impl FnOnce() -> R) -> R {
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    let r = f();
    CATransaction::commit();
    r
}

fn frame_rate(a: &impl CAAnimationLike) {
    a.rate(CAFrameRateRange { minimum: 15.0, maximum: 30.0, preferred: 30.0 });
}

trait CAAnimationLike {
    fn rate(&self, r: CAFrameRateRange);
}
impl CAAnimationLike for CABasicAnimation {
    fn rate(&self, r: CAFrameRateRange) {
        self.setPreferredFrameRateRange(r);
    }
}
impl CAAnimationLike for CAKeyframeAnimation {
    fn rate(&self, r: CAFrameRateRange) {
        self.setPreferredFrameRateRange(r);
    }
}

/// One basic animation (gptAnim): `begin` in the layer's own time (0 = now); `hold` keeps the end
/// value after it finishes (the model value is set separately).
fn anim(key: &str, from: Option<&AnyObject>, to: Option<&AnyObject>, duration: f64, begin: f64, timing: Option<&CAMediaTimingFunction>, hold: bool) -> Retained<CABasicAnimation> {
    let a = CABasicAnimation::animationWithKeyPath(Some(&NSString::from_str(key)));
    // SAFETY: from/to are the property's own type (a CGColor, an NSValue of a rect, an NSNumber).
    unsafe {
        a.setFromValue(from);
        a.setToValue(to);
    }
    a.setDuration(duration);
    if begin > 0.0 {
        a.setBeginTime(begin);
    }
    // SAFETY: the fill-mode constants are CoreAnimation's own statics.
    a.setFillMode(unsafe { if hold { kCAFillModeBoth } else { kCAFillModeBackwards } });
    a.setRemovedOnCompletion(!hold);
    a.setTimingFunction(timing);
    frame_rate(&*a);
    a
}

fn num(x: f64) -> Retained<NSNumber> {
    NSNumber::new_f64(x)
}

fn rect_value(r: CGRect) -> Retained<NSValue> {
    // SAFETY: valueWithRect: copies the struct.
    unsafe { NSValue::valueWithRect(r) }
}

/// Reduce Motion, or DICTATION_GPT_PILL_REDUCE_MOTION=1 to preview it.
fn reduce_motion() -> bool {
    dictation_core::env::var("DICTATION_GPT_PILL_REDUCE_MOTION").as_deref() == Ok("1") || NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

// ── the AppKit classes ───────────────────────────────────────────────────────

define_class!(
    /// Never key, never main: a drag must not take the keyboard from the app being dictated into.
    #[unsafe(super(NSPanel, NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "InkwirePillPanel"]
    struct PillPanel;

    impl PillPanel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            false
        }
        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main(&self) -> bool {
            false
        }
    }
);

define_class!(
    /// The pill's content view: a layer-hosting view (its layer tree is ours; AppKit draws nothing
    /// in it) that turns clicks into the chip menus, the context menu and a window drag.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "InkwirePillView"]
    struct PillView;

    impl PillView {
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _e: Option<&NSEvent>) -> bool {
            true
        }
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            // The view is not flipped (its hosted layer's geometry is AppKit's); the canvas is, so
            // a click is measured from the top as the chips are.
            let p = self.convertPoint_fromView(event.locationInWindow(), None);
            let top = self.bounds().size.height - p.y;
            // An open rename field: a click on the pill saves it (and does nothing else); the
            // second click of the double-click that opened it is ignored.
            if super::rename::editing() {
                if event.clickCount() < 2 && super::rename::open_for().unwrap_or(1.0) > 0.45 {
                    super::rename::commit();
                }
                return;
            }
            // One hit test decides (`Pill::press_at`): the cancel control, the name, a chip, or the free area.
            match PILL.with(|c| c.try_borrow().ok().and_then(|g| g.as_ref().map(|pill| pill.press_at(p.x, top)))).unwrap_or(Press::Free) {
                Press::Cancel => return cancel_clicked(),
                Press::Rename => return start_rename(),
                Press::Chip | Press::Free => {}
            }
            let menu = PILL.with(|c| c.try_borrow_mut().ok().and_then(|mut g| g.as_mut().and_then(|pill| pill.chip_menu_at(p.x, top))));
            match menu {
                Some((menu, at)) => pop_up(&menu, at, self),
                // Anywhere else: a drag moves the pill, a click (no movement past DRAG_SLOP) opens
                // or closes the key-term panel beneath it (item 567).
                None => {
                    if let Some(w) = self.window() {
                        match click_or_drag(&w, event) {
                            Gesture::Drag(e) => w.performWindowDragWithEvent(&e),
                            Gesture::Click => keyterm_panel_clicked(),
                        }
                    }
                }
            }
        }
        /// The pointer entered the name (its tracking area exists only while the name is clickable).
        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _e: &NSEvent) {
            with_existing(|p| p.set_hover(true));
        }
        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _e: &NSEvent) {
            with_existing(|p| p.set_hover(false));
        }
        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            let menu = PILL.with(|c| c.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(|pill| pill.pill_menu())));
            if let Some(menu) = menu {
                if dictation_core::env::var("DICTATION_MENU_IN_PROCESS").as_deref() == Ok("1") {
                    NSMenu::popUpContextMenu_withEvent_forView(&menu, event, self);
                } else {
                    super::menu_helper::show(&menu, NSEvent::mouseLocation(), None, picked);
                }
            }
        }
    }
);

define_class!(
    /// The menus' target (each item's representedObject says what it does) and the panel's
    /// delegate (a drag's end saves the spot).
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "InkwirePillTarget"]
    struct PillTarget;

    impl PillTarget {
        #[unsafe(method(menuPick:))]
        fn menu_pick(&self, item: &NSMenuItem) {
            let what = item.representedObject().and_then(|o| o.downcast::<NSString>().ok()).map(|s| s.to_string()).unwrap_or_default();
            picked(&what);
        }
        /// VoiceOver's Cancel action, present only while the cancel control shows.
        #[unsafe(method(a11yCancel:))]
        fn a11y_cancel(&self, _a: &AnyObject) -> bool {
            cancel_clicked();
            true
        }
        /// VoiceOver's custom action on the pill (its actions rotor): the same as the menu's Rename….
        #[unsafe(method(a11yRename:))]
        fn a11y_rename(&self, _a: &AnyObject) -> bool {
            sys::on_main(start_rename);
            true
        }
    }

    unsafe impl NSObjectProtocol for PillTarget {}

    unsafe impl NSWindowDelegate for PillTarget {
        #[unsafe(method(windowDidMove:))]
        fn window_did_move(&self, _n: &NSNotification) {
            // A move during present() (the borrow is held) is placement, not a drag: not saved.
            let f = PILL.with(|c| c.try_borrow().ok().and_then(|g| g.as_ref().map(|p| p.panel.frame())));
            if let Some(f) = f {
                m::save_spot(f.origin.x, f.origin.y + f.size.height, &screens_and_mouse().0);
                super::keyterm_panel::follow(f.origin.x, f.origin.y, f.size.width);
            }
        }
    }
);

/// What a press on the pill is for, by where it lands: the cancel control first (it sits in the
/// header's corner, never over the name), then the name, then a chip (idle only), else the free area,
/// where a drag moves the pill and a click opens the key-term panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Press {
    Cancel,
    Rename,
    Chip,
    Free,
}

/// A press on the pill's free area, followed until it is a drag or a click.
enum Gesture {
    /// The pointer moved past the slop with the button down: the event that did it starts the drag.
    Drag(Retained<NSEvent>),
    /// Released without moving.
    Click,
}

/// Follows a mouse-down until the button is released (a click) or the pointer moves past
/// `pill_model::DRAG_SLOP` (a drag, which AppKit then runs as before, so moving the pill is unchanged).
fn click_or_drag(w: &NSWindow, down: &NSEvent) -> Gesture {
    use objc2_app_kit::{NSEventMask, NSEventType};
    let start = down.locationInWindow();
    loop {
        let Some(e) = w.nextEventMatchingMask(NSEventMask::LeftMouseDragged | NSEventMask::LeftMouseUp) else { return Gesture::Click };
        if e.r#type() == NSEventType::LeftMouseUp {
            return Gesture::Click;
        }
        let p = e.locationInWindow();
        if m::is_drag((start.x, start.y), (p.x, p.y)) {
            return Gesture::Drag(e);
        }
    }
}

/// Whether the pill's mode lets a click open the key-term panel: not while a dictation records,
/// transcribes or is polished (its delivery must never land in the panel).
/// Whether a click on the pill opens the key-term panel: between dictations, and while recording (item
/// 644: to look up or add a term mid-sentence; the panel never activates, so the app being dictated into
/// stays frontmost, and it closes when the speech is finished, before the delivery).
fn panel_allowed(mode: Mode) -> bool {
    matches!(mode, Mode::Idle | Mode::Done | Mode::Failed | Mode::Recording)
}

/// A click on the pill's free area: the key-term panel opens under the pill, or closes.
fn keyterm_panel_clicked() {
    let at = PILL.with(|c| c.try_borrow().ok().and_then(|g| g.as_ref().map(|p| (p.mode, p.panel.frame()))));
    let Some((mode, f)) = at else { return };
    if !panel_allowed(mode) {
        return super::keyterm_panel::close();
    }
    super::keyterm_panel::toggle(f.origin.x, f.origin.y, f.size.width);
}

/// What this Mac can do with `[pill] placement` (item 184): in front, behind every window, or in
/// the menu bar (tray.rs).
fn placement_caps() -> dictation_core::placement::Caps {
    dictation_core::placement::Caps { behind: Ok(()), tray: Ok(()) }
}

/// What the menu-bar item says for a state of the pill.
fn tray_status(mode: Mode) -> dictation_core::tray::Status {
    use dictation_core::tray::Status;
    match mode {
        Mode::Idle => Status::Idle,
        Mode::Recording => Status::Recording,
        Mode::Transcribing => Status::Busy,
        Mode::Done => Status::Done,
        Mode::Failed => Status::Failed,
    }
}

/// The pill's window level for a placement. Front: the status level, above every app's windows
/// (and in full-screen spaces). Behind: one above the desktop icons, so it sits under every window
/// and over the wallpaper, seen wherever nothing covers it (Apple: "The stacking of levels takes
/// precedence over the stacking of windows within each level").
fn level_for(p: dictation_core::placement::Placement) -> isize {
    match p {
        dictation_core::placement::Placement::Behind => objc2_core_graphics::CGWindowLevelForKey(objc2_core_graphics::CGWindowLevelKey::DesktopIconWindowLevelKey) as isize + 1,
        _ => NSStatusWindowLevel,
    }
}

/// `[pill] placement` from config.toml (read through the kept folder config: a stat while nothing
/// changed) as this Mac can do it; its line is logged when it changes, a wrong value with it.
pub fn placement() -> dictation_core::placement::Placement {
    static LAST: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
    let asked = dictation_core::placement::from_extra(&crate::config::folder().extra);
    let r = dictation_core::placement::resolve(asked.clone().ok().flatten(), &placement_caps());
    let line = match &asked {
        Err(e) => format!("{} ({e}; front applies)", r.line()),
        Ok(_) => r.line(),
    };
    if let Ok(mut g) = LAST.lock() {
        if *g != line {
            log(&line);
            *g = line;
        }
    }
    r.effective
}

/// The menus' last lines: how a dictation starts, ends and picks its style, and at idle, when
/// the idle style keys are held, how the next dictation's style is picked (never a key that
/// does nothing now).
fn keys_lines() -> Vec<&'static str> {
    let mut v = vec!["Either ⌥⌥ starts · Left ⌥⌥ ends with the polish style, Right ⌥⌥ raw", "While recording: ⌥1–9 pick · ⌥0 Raw · ⌥Tab / ⌥← → next/previous"];
    v.push(if super::idle_keys::any() { IDLE_HINT } else { IDLE_HINT_CLICK });
    v
}

/// The idle strip's hint (and the menus' last line) while the idle style keys are held, and
/// when they are not (switched off, or another app holds the chords).
const IDLE_HINT: &str = "⌃⌥1–9 or click: next dictation's style";
const IDLE_HINT_CLICK: &str = "Click the style: next dictation's style";

/// Every pill menu opens in the menu helper, a process of its own (menu_helper.rs's WHY);
/// `DICTATION_MENU_IN_PROCESS=1` opens it in the bridge as before (a measurement's control).
fn pop_up(menu: &NSMenu, at: NSPoint, view: &NSView) {
    if dictation_core::env::var("DICTATION_MENU_IN_PROCESS").as_deref() == Ok("1") {
        menu.popUpMenuPositioningItem_atLocation_inView(None, at, Some(view));
        return;
    }
    let Some(w) = view.window() else { return };
    let screen = w.convertPointToScreen(view.convertPoint_toView(at, None));
    super::menu_helper::show(menu, screen, PROBE_CANCEL_S.with(|c| c.get()), picked);
}

thread_local! {
    /// --probe-dictation --menu only: the helper closes its menu after this many seconds.
    static PROBE_CANCEL_S: std::cell::Cell<Option<f64>> = const { std::cell::Cell::new(None) };
}

// ── state ─────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Idle,
    Recording,
    Transcribing,
    Done,
    Failed,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Mode::Idle => "idle",
            Mode::Recording => "recording",
            Mode::Transcribing => "transcribing",
            Mode::Done => "done",
            Mode::Failed => "failed",
        }
    }
}

type Sample = Box<dyn Fn() -> Option<(f32, f32, f64)>>;

struct Chip {
    box_: Retained<CALayer>,
    text: Retained<CATextLayer>,
    /// The chip's full width (its text plus padding).
    width: f64,
}

struct Pill {
    mtm: MainThreadMarker,
    panel: Retained<PillPanel>,
    _view: Retained<PillView>,
    target: Retained<PillTarget>,
    canvas: Retained<CALayer>,
    root: Retained<CALayer>,
    fill: Retained<CALayer>,
    dot: Retained<CALayer>,
    meter: Retained<CALayer>,
    bars: Vec<Retained<CALayer>>,
    /// The display name, leading every state (name.rs; brand.toml's display name unless the person renamed it).
    title_l: Retained<CATextLayer>,
    /// Secondary text after the name: the engine ("ChatGPT") or what is happening (Transcribing…).
    engine_l: Retained<CATextLayer>,
    /// Behind the name while the pointer is on it: says the name is a control.
    name_bg: Retained<CALayer>,
    /// The name's frame on the canvas (top-left origin), where a click renames.
    name_rect: CGRect,
    hover: bool,
    tracking: Option<Retained<NSTrackingArea>>,
    right_l: Retained<CATextLayer>,
    /// The cancel control (dictation-core's `actions::CANCEL_SYMBOL`), shown while a dictation
    /// records, transcribes or is polished; `cancel_rect` is where a click cancels (top-left origin).
    cancel_l: Retained<CATextLayer>,
    cancel_rect: CGRect,
    /// VoiceOver's custom actions: Rename… always, Cancel while the cancel control shows.
    rename_action: Retained<NSAccessibilityCustomAction>,
    cancel_action: Retained<NSAccessibilityCustomAction>,
    detail_l: Retained<CATextLayer>,
    /// The recording pill's last line: the input's name, on a line of its own (2026-11-29).
    input_l: Retained<CATextLayer>,
    /// The recording pill's stop line ("Left ⌥⌥ → Prompt (terra fast) · Right ⌥⌥ → Raw").
    stop_l: Retained<CATextLayer>,
    chips: Vec<Chip>,
    /// The recording pill's polish styles, one chip each (style id, chip), and their rows.
    style_chips: Vec<(String, Chip)>,
    style_rows: usize,
    input: String,
    chip_rects: Vec<(String, CGRect)>,
    /// The idle chips' keys ("template", "model"), in the chips' order.
    chip_keys: Vec<String>,
    scale: f64,
    mode: Mode,
    /// The secondary text after the name (the engine or the status word, as the probes print it).
    title: String,
    /// The display name drawn now.
    name: String,
    right: String,
    right_warn: bool,
    detail: String,
    /// The stop line as written; its layer holds it wrapped.
    stop: String,
    meter_timer: Option<CFRetained<CFRunLoopTimer>>,
    /// The recorder's buffers drive the meter (audio_tick); the timer is then only the 1 Hz
    /// fallback for an input that stalls.
    audio_driven: bool,
    last_tick: Option<std::time::Instant>,
    second_timer: Option<CFRetained<CFRunLoopTimer>>,
    hide_timer: Option<CFRetained<CFRunLoopTimer>>,
    raised_policy: bool,
    epoch: u64,
    owner: Option<String>,
    // recording
    heights: Vec<f64>,
    colors: Vec<CFRetained<CGColor>>,
    levels: Vec<(f32, f32)>,
    tracker: m::Ambient,
    overview: m::Overview,
    trace: Vec<(f32, f32)>,
    sample: Option<Sample>,
    cap: f64,
    // transcribing
    visible: Vec<usize>,
    lit_color: HashMap<usize, CFRetained<CGColor>>,
    light_at: HashMap<usize, f64>,
    wait_began: f64,
    expected: f64,
    progress_shown: bool,
    stalled: bool,
}

/// What "Reprocess last dictation" calls: None = raw, else a template id.
type Reprocess = Box<dyn Fn(Option<String>)>;

thread_local! {
    static PILL: RefCell<Option<Pill>> = const { RefCell::new(None) };
    /// The last ChatGPT dictation's text, for "Reprocess" and "Add keyterm" (set by the engine).
    static LAST_TEXT: RefCell<Option<String>> = const { RefCell::new(None) };
    /// What "Reprocess last dictation" calls (the engine registers it): None = raw, else a template id.
    static REPROCESS: RefCell<Option<Reprocess>> = const { RefCell::new(None) };
    /// What a click on the cancel control calls (the engine registers its `cancel` action).
    static CANCEL: RefCell<Option<Box<dyn Fn()>>> = const { RefCell::new(None) };
}

pub fn set_last_text(text: &str) {
    LAST_TEXT.with(|t| *t.borrow_mut() = Some(text.to_string()));
}

pub fn on_reprocess(f: impl Fn(Option<String>) + 'static) {
    REPROCESS.with(|r| *r.borrow_mut() = Some(Box::new(f)));
}

pub fn on_cancel(f: impl Fn() + 'static) {
    CANCEL.with(|c| *c.borrow_mut() = Some(Box::new(f)));
}

/// A click on the cancel control (or VoiceOver's Cancel action): the engine's `cancel` action, run
/// after the event returns so the pill is never re-entered from its own handler.
fn cancel_clicked() {
    log("[gpt-pill] cancel clicked");
    sys::on_main(|| CANCEL.with(|c| {
        if let Some(f) = c.borrow().as_ref() {
            f();
        }
    }));
}

/// Runs `f` on the pill, creating it first; None off the main thread or while the pill is busy
/// (a re-entrant call from inside one of its own steps).
fn with<R>(f: impl FnOnce(&mut Pill) -> R) -> Option<R> {
    let mtm = MainThreadMarker::new()?;
    PILL.with(|c| {
        let mut g = c.try_borrow_mut().ok()?;
        if g.is_none() {
            *g = Some(Pill::new(mtm));
        }
        g.as_mut().map(|p| quiet(|| f(p)))
    })
}

/// Runs `f` only on a pill that already exists (timers, delegate calls).
fn with_existing(f: impl FnOnce(&mut Pill)) {
    PILL.with(|c| {
        if let Ok(mut g) = c.try_borrow_mut() {
            if let Some(p) = g.as_mut() {
                quiet(|| f(p));
            }
        }
    });
}

fn timer(delay: f64, interval: f64, tolerance: f64, f: impl Fn() + 'static) -> Option<CFRetained<CFRunLoopTimer>> {
    let block = block2::RcBlock::new(move |_t: *mut CFRunLoopTimer| f());
    let at = CFAbsoluteTimeGetCurrent() + delay;
    // SAFETY: the block is retained by the timer; it runs on this (the main) run loop.
    let t = unsafe { CFRunLoopTimer::with_handler(None, at, interval, 0, 0, Some(&block)) }?;
    // SAFETY: a plain setter on a timer we own.
    unsafe { t.set_tolerance(tolerance) };
    CFRunLoop::main()?.add_timer(Some(&t), sys::common_modes());
    Some(t)
}

fn text_layer(size: f64, weight: f64, mono_digits: bool, color: &CGColor, right: bool) -> Retained<CATextLayer> {
    let t = CATextLayer::new();
    let font = if mono_digits { NSFont::monospacedDigitSystemFontOfSize_weight(size, weight) } else { NSFont::systemFontOfSize_weight(size, weight) };
    // SAFETY: an NSFont is a CTFont (toll-free bridged), the type CATextLayer.font takes.
    unsafe { t.setFont(Some(&*(Retained::as_ptr(&font) as *const CFType))) };
    t.setFontSize(size);
    t.setForegroundColor(Some(color));
    // SAFETY: CoreAnimation's own constants.
    unsafe {
        t.setTruncationMode(kCATruncationEnd);
        if right {
            t.setAlignmentMode(kCAAlignmentRight);
        }
    }
    t
}

fn set_string(t: &CATextLayer, s: &str) {
    let ns = NSString::from_str(s);
    // SAFETY: CATextLayer.string takes an NSString.
    unsafe { t.setString(Some(&ns)) };
}

/// Puts `text` on `t` laid out by measured width: wrapped to lines no wider than `w` as the
/// layer's own font measures them (`wrap_lines`: at " · ", then spaces, then characters), at
/// most MAX_LINES with "…" only past the last; returns the height the lines take.
fn fit(t: &CATextLayer, text: &str, w: f64) -> f64 {
    let lines = ps::wrap_lines(text, w as f32, m::MAX_LINES, |s| {
        set_string(t, s);
        t.preferredFrameSize().width as f32
    });
    set_string(t, &lines.join("\n"));
    t.preferredFrameSize().height.ceil().max(m::LINE_H)
}

impl Pill {
    fn new(mtm: MainThreadMarker) -> Pill {
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(m::PILL_W, m::PILL_H));
        // SAFETY: the designated initializer, with a valid style mask and backing.
        let panel: Retained<PillPanel> = unsafe {
            msg_send![PillPanel::alloc(mtm), initWithContentRect: frame, styleMask: NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel, backing: NSBackingStoreType::Buffered, defer: false]
        };
        panel.setLevel(NSStatusWindowLevel);
        panel.setOpaque(false);
        panel.setBackgroundColor(Some(&objc2_app_kit::NSColor::clearColor()));
        panel.setHasShadow(true);
        panel.setIgnoresMouseEvents(false);
        panel.setBecomesKeyOnlyIfNeeded(true);
        panel.setHidesOnDeactivate(false);
        // SAFETY: we keep our own reference; the panel is never closed.
        unsafe { panel.setReleasedWhenClosed(false) };
        panel.setMovableByWindowBackground(true);
        panel.setCollectionBehavior(NSWindowCollectionBehavior::CanJoinAllSpaces | NSWindowCollectionBehavior::Stationary | NSWindowCollectionBehavior::IgnoresCycle | NSWindowCollectionBehavior::FullScreenAuxiliary);
        // SAFETY: initWithFrame: is NSView's designated initializer.
        let view: Retained<PillView> = unsafe { msg_send![PillView::alloc(mtm), initWithFrame: frame] };
        let root = CALayer::new();
        root.setCornerRadius(RADIUS + 0.5);
        root.setBorderWidth(1.0);
        root.setBorderColor(Some(&gray(1.0, 0.12)));
        view.setLayer(Some(&root));
        view.setWantsLayer(true);
        // Top-left origin: AppKit owns the hosted layer's own geometry, so everything sits in a
        // flipped sublayer that follows the pill's height (present()).
        let canvas = CALayer::new();
        canvas.setFrame(rect(0.0, 0.0, m::PILL_W, m::PILL_H));
        canvas.setGeometryFlipped(true);
        root.addSublayer(&canvas);
        let fill = CALayer::new();
        fill.setCornerRadius(RADIUS);
        fill.setFrame(rect(0.5, 0.5, m::PILL_W - 1.0, m::PILL_H - 1.0));
        canvas.addSublayer(&fill);
        let meter = CALayer::new();
        meter.setFrame(rect(0.0, 0.0, m::PILL_W, m::PILL_H));
        canvas.addSublayer(&meter);
        let dot = CALayer::new();
        dot.setFrame(rect(12.0, 12.0, 9.0, 9.0));
        dot.setCornerRadius(4.5);
        canvas.addSublayer(&dot);
        let mut bars = Vec::with_capacity(m::BARS);
        for i in 0..m::BARS {
            let b = CALayer::new();
            b.setCornerRadius(BAR_W / 2.0);
            b.setBounds(rect(0.0, 0.0, BAR_W, 2.0));
            b.setPosition(CGPoint::new(bar_x(i) + BAR_W / 2.0, BAR_MID_Y));
            meter.addSublayer(&b);
            bars.push(b);
        }
        // SAFETY: NSFontWeight constants are AppKit's statics.
        let (semibold, medium) = unsafe { (NSFontWeightSemibold, NSFontWeightMedium) };
        let title_l = text_layer(NAME_SIZE, semibold, false, &gray(1.0, 1.0), false);
        let engine_l = text_layer(12.0, 0.0, false, &gray(ENGINE_GRAY, 1.0), false);
        let name_bg = CALayer::new();
        name_bg.setCornerRadius(5.0);
        name_bg.setHidden(true);
        canvas.addSublayer(&name_bg);
        let right_l = text_layer(12.0, medium, true, &gray(0.85, 1.0), true);
        let detail_l = text_layer(11.0, 0.0, false, &gray(0.65, 1.0), false);
        let stop_l = text_layer(11.0, medium, false, &gray(0.92, 1.0), false);
        stop_l.setHidden(true);
        let input_l = text_layer(11.0, 0.0, false, &gray(0.65, 1.0), false);
        input_l.setHidden(true);
        let cancel_l = text_layer(CANCEL_SIZE, 0.0, false, &gray(0.85, 1.0), false);
        // SAFETY: CoreAnimation's own constant.
        unsafe { cancel_l.setAlignmentMode(kCAAlignmentCenter) };
        set_string(&cancel_l, CANCEL_SYMBOL);
        cancel_l.setHidden(true);
        for t in [&title_l, &engine_l, &right_l, &detail_l, &stop_l, &input_l, &cancel_l] {
            canvas.addSublayer(t);
        }
        let target: Retained<PillTarget> = unsafe { msg_send![PillTarget::alloc(mtm), init] };
        panel.setContentView(Some(&view));
        panel.setDelegate(Some(ProtocolObject::from_ref(&*target)));
        let scale = NSScreen::mainScreen(mtm).map(|s| s.backingScaleFactor()).unwrap_or(2.0);
        view.setAccessibilityElement(true);
        // SAFETY: AppKit's role constant.
        view.setAccessibilityRole(Some(unsafe { objc2_app_kit::NSAccessibilityGroupRole }));
        // SAFETY: the designated initializer; the target outlives the view (both live as long as the pill).
        let rename_action = unsafe { NSAccessibilityCustomAction::initWithName_target_selector(NSAccessibilityCustomAction::alloc(), &NSString::from_str(dn::RENAME_MENU), ProtocolObject::from_ref(&*target), sel!(a11yRename:)) };
        view.setAccessibilityCustomActions(Some(&NSArray::from_retained_slice(std::slice::from_ref(&rename_action))));
        // SAFETY: as the rename action's.
        let cancel_action = unsafe { NSAccessibilityCustomAction::initWithName_target_selector(NSAccessibilityCustomAction::alloc(), &NSString::from_str(CANCEL_LABEL), ProtocolObject::from_ref(&*target), sel!(a11yCancel:)) };
        let mut p = Pill {
            mtm, panel, _view: view, target, canvas, root, fill, dot, meter, bars, title_l, engine_l, name_bg, name_rect: rect(0.0, 0.0, 0.0, 0.0), hover: false, tracking: None, name: String::new(), right_l, cancel_l, cancel_rect: rect(0.0, 0.0, 0.0, 0.0), rename_action, cancel_action, detail_l, input_l, stop_l, chips: Vec::new(), chip_keys: Vec::new(), style_chips: Vec::new(), style_rows: 1, input: String::new(), chip_rects: Vec::new(), scale: 0.0,
            mode: Mode::Recording, title: String::new(), right: String::new(), right_warn: false, detail: String::new(), stop: String::new(),
            meter_timer: None, audio_driven: false, last_tick: None, second_timer: None, hide_timer: None, raised_policy: false, epoch: 0, owner: None,
            heights: vec![0.0; m::BARS], colors: (0..m::BARS).map(|_| rgb(m::METER_AMBIENT)).collect(), levels: vec![(-160.0, -160.0); m::BARS],
            tracker: m::Ambient::default(), overview: m::Overview::default(), trace: Vec::new(), sample: None, cap: 0.0,
            visible: Vec::new(), lit_color: HashMap::new(), light_at: HashMap::new(), wait_began: 0.0, expected: 0.0, progress_shown: false, stalled: false,
        };
        p.set_scale(scale);
        p.apply_name();
        p
    }

    fn set_scale(&mut self, s: f64) {
        if s == self.scale || s <= 0.0 {
            return;
        }
        self.scale = s;
        for t in [&self.title_l, &self.engine_l, &self.right_l, &self.detail_l, &self.stop_l, &self.input_l] {
            t.setContentsScale(s);
        }
        for c in self.chips.iter().chain(self.style_chips.iter().map(|(_, c)| c)) {
            c.text.setContentsScale(s);
        }
    }

    // ── text ──

    fn set_mode(&mut self, mode: Mode) {
        let was = self.cancellable();
        self.mode = mode;
        if was != self.cancellable() {
            let mut actions = vec![self.rename_action.clone()];
            if self.cancellable() {
                actions.push(self.cancel_action.clone());
            }
            self._view.setAccessibilityCustomActions(Some(&NSArray::from_retained_slice(&actions)));
        }
        super::tray::set(tray_status(mode));
        let fill = if mode == Mode::Failed { CGColor::new_srgb(0.42, 0.06, 0.06, 0.94) } else { gray(0.07, 0.97) };
        self.fill.setBackgroundColor(Some(&fill));
        self.detail_l.setForegroundColor(Some(&gray(if mode == Mode::Failed { 0.95 } else { 0.65 }, 1.0)));
        // On the failed pill's red the usual grey is 4.2:1; this is 7:1 (WCAG AA).
        self.engine_l.setForegroundColor(Some(&gray(if mode == Mode::Failed { 0.86 } else { ENGINE_GRAY }, 1.0)));
    }

    /// The secondary text after the name: the engine, or what is happening now.
    fn set_title(&mut self, s: &str) {
        if self.title != s {
            self.title = s.to_string();
            // The engine stays in view in every state: "ChatGPT · Transcribing".
            let shown = if s.is_empty() || s.starts_with(ENGINE) { s.to_string() } else { format!("{ENGINE} \u{b7} {s}") };
            set_string(&self.engine_l, &shown);
        }
        self.layout_text();
    }

    /// The name in force (name.rs) on the title layer and in the pill's accessibility label.
    fn apply_name(&mut self) {
        let n = super::name::current();
        if self.name != n {
            set_string(&self.title_l, &n);
            self._view.setAccessibilityLabel(Some(&NSString::from_str(&format!("{n} dictation pill"))));
            self.name = n;
        }
    }

    /// Whether the cancel control shows: while a dictation records, transcribes or is polished
    /// (everything before the paste).
    fn cancellable(&self) -> bool {
        matches!(self.mode, Mode::Recording | Mode::Transcribing)
    }

    fn cancel_hit(&self, x: f64, top: f64) -> bool {
        let r = self.cancel_rect;
        self.cancellable() && r.size.width > 0.0 && x >= r.origin.x - CANCEL_SLOP && x <= r.origin.x + r.size.width + CANCEL_SLOP && top >= r.origin.y - CANCEL_SLOP && top <= r.origin.y + r.size.height + CANCEL_SLOP
    }

    /// Whether the name is a control in this state: the idle strip and the recording pill.
    fn name_clickable(&self) -> bool {
        matches!(self.mode, Mode::Idle | Mode::Recording)
    }

    /// What a press at (x, top) is for ([`Press`]).
    fn press_at(&self, x: f64, top: f64) -> Press {
        if self.cancel_hit(x, top) {
            Press::Cancel
        } else if self.name_hit(x, top) {
            Press::Rename
        } else if self.mode == Mode::Idle && self.chip_rects.iter().any(|(_, r)| x >= r.origin.x - 3.0 && x <= r.origin.x + r.size.width + 3.0 && top >= r.origin.y - 3.0 && top <= r.origin.y + r.size.height + 3.0) {
            Press::Chip
        } else {
            Press::Free
        }
    }

    fn name_hit(&self, x: f64, top: f64) -> bool {
        let r = self.name_rect;
        self.name_clickable() && r.size.width > 0.0 && x >= r.origin.x - 4.0 && x <= r.origin.x + r.size.width + 4.0 && top >= r.origin.y - 4.0 && top <= r.origin.y + r.size.height + 4.0
    }

    /// The pointer on the name: a soft plate behind it, and a hint line says what a click does.
    /// Off: both restored.
    fn set_hover(&mut self, on: bool) {
        let on = on && self.name_clickable() && !super::rename::editing();
        if self.hover == on {
            return;
        }
        self.hover = on;
        self.name_bg.setBackgroundColor(Some(&gray(1.0, 0.13)));
        self.name_bg.setHidden(!on);
        // No pointing-hand cursor: it loaded the cursor images into the bridge, about 5 MB kept
        // after the first hover (measured 2026-11-29); the plate and the hint say it instead.
        // The hint takes the least needed line: the idle strip's hint, the recording pill's input
        // name (never its keys), in that line's own grey.
        let line = self.hint_line();
        if on {
            if !line.isHidden() {
                set_string(line, HOVER_HINT);
                line.setForegroundColor(Some(&gray(0.80, 1.0)));
            }
        } else {
            line.setForegroundColor(Some(&gray(0.65, 1.0)));
            self.layout_text();
        }
    }

    /// Where the hover hint goes: the recording pill's input line, else the hint line.
    fn hint_line(&self) -> &CATextLayer {
        if self.mode == Mode::Recording { &self.input_l } else { &self.detail_l }
    }

    /// While the rename field is open over the name, what sits beside and under it is hidden, so
    /// no half-covered chip or line shows at the field's edges (at 15 % a cut chip still ghosted
    /// beside the field); restored when the field closes.
    fn set_editing(&mut self, on: bool) {
        let a = if on { 0.0 } else { 1.0 };
        for l in [&*self.engine_l, &*self.detail_l, &*self.right_l] {
            l.setOpacity(a);
        }
        for c in &self.chips {
            c.box_.setOpacity(a);
        }
    }

    /// The name's tracking area follows its frame, and exists only while the name is clickable,
    /// so the pointer crossing the rest of the pill sends nothing.
    fn track_name(&mut self) {
        let want = self.name_clickable() && self.name_rect.size.width > 0.0;
        let h = self.canvas.frame().size.height;
        let r = self.name_rect;
        let in_view = NSRect::new(NSPoint::new(r.origin.x - 4.0, h - r.origin.y - r.size.height - 4.0), NSSize::new(r.size.width + 8.0, r.size.height + 8.0));
        if let Some(t) = &self.tracking {
            if want && t.rect() == in_view {
                return;
            }
            self._view.removeTrackingArea(t);
            self.tracking = None;
        }
        if want {
            let opts = NSTrackingAreaOptions::MouseEnteredAndExited | NSTrackingAreaOptions::ActiveAlways;
            // SAFETY: the designated initializer; the owner (the view) outlives the area, which it holds.
            let t = unsafe { NSTrackingArea::initWithRect_options_owner_userInfo(NSTrackingArea::alloc(), in_view, opts, Some(&self._view), None) };
            self._view.addTrackingArea(&t);
            self.tracking = Some(t);
        }
    }

    fn set_right(&mut self, s: &str, warn: bool) {
        if self.right != s {
            self.right = s.to_string();
            set_string(&self.right_l, s);
        }
        if self.right_warn != warn {
            self.right_warn = warn;
            // systemOrange in dark mode, as NSColor.systemOrange drew it.
            self.right_l.setForegroundColor(Some(&*if warn { rgb(m::STALL_AMBER) } else { gray(0.85, 1.0) }));
        }
    }

    fn set_detail(&mut self, s: &str) {
        if self.detail != s {
            self.detail = s.to_string();
            self.relayout();
        }
    }

    /// Where the header's text ends: after the secondary text when it shows, else after the name.
    fn title_end(&self) -> f64 {
        if self.engine_l.isHidden() {
            self.name_rect.origin.x + self.name_rect.size.width
        } else {
            let f = self.engine_l.frame();
            f.origin.x + f.size.width
        }
    }

    /// The header: the name first (semibold, larger), then the engine or status in grey, each cut
    /// with "…" only when the room runs out (`room` is what the row leaves them). A long name gives
    /// up the secondary text before it is cut short of NAME_MIN.
    fn layout_header(&mut self, y: f64, room: f64) {
        let nw = self.title_l.preferredFrameSize().width.ceil() + 1.0;
        let ew = if self.title.is_empty() { 0.0 } else { self.engine_l.preferredFrameSize().width.ceil() + 1.0 };
        // The engine stays visible (the brief): a long name is cut with "…" first, down to
        // NAME_MIN; its whole text is in the menu's header, the rename field and the recording
        // header, which has more room.
        let show_engine = ew > 0.0 && nw.min(NAME_MIN) + HEADER_GAP + ew <= room;
        let name_w = if show_engine { nw.min(room - HEADER_GAP - ew) } else { nw.min(room) }.max(0.0);
        self.title_l.setFrame(rect(NAME_X, y, name_w, NAME_SIZE + 4.0));
        self.name_rect = rect(NAME_X, y, name_w, NAME_SIZE + 4.0);
        self.name_bg.setFrame(rect(NAME_X - 4.0, y - 2.0, name_w + 8.0, NAME_SIZE + 8.0));
        self.engine_l.setHidden(!show_engine);
        if show_engine {
            let ex = NAME_X + name_w + HEADER_GAP;
            self.engine_l.setFrame(rect(ex, y + 1.5, ew.min(room - name_w - HEADER_GAP), 16.0));
        }
    }

    /// Every string's place for the current mode, and the idle pill's chips; returns the pill's
    /// height for the mode. Each text line is laid out by measured width (`fit`): one that does
    /// not fit wraps and the pill grows, never a fixed width (2026-11-29).
    fn layout_text(&mut self) -> f64 {
        let w = m::PILL_W;
        let idle = self.mode == Mode::Idle;
        if idle {
            // The chips keep their full width; the name and its engine take what is left.
            let chips: f64 = self.chips.iter().map(|c| c.width + CHIP_GAP).sum();
            let room = w - NAME_X - CHIP_LEAD - chips - 8.0 + if self.chips.is_empty() { CHIP_LEAD } else { 0.0 };
            self.layout_header((m::IDLE_H - NAME_SIZE - 4.0) / 2.0, room.max(NAME_MIN));
            let mut x = self.title_end() + CHIP_LEAD;
            self.chip_rects.clear();
            for (c, key) in self.chips.iter().zip(&self.chip_keys) {
                let cw = c.width.min(w - x - 8.0);
                let r = rect(x, (m::IDLE_H - 20.0) / 2.0, cw, 20.0);
                c.box_.setFrame(r);
                c.text.setFrame(rect(7.0, 3.0, cw - 14.0, 14.0));
                c.box_.setHidden(cw <= 24.0);
                if cw > 24.0 {
                    self.chip_rects.push((key.clone(), r));
                }
                x += cw + CHIP_GAP;
            }
        } else {
            let rw = if self.right.is_empty() { 0.0 } else { self.right_l.preferredFrameSize().width.ceil() + 12.0 };
            let cw = if self.cancellable() { CANCEL_W + 4.0 } else { 0.0 };
            self.layout_header(7.0, w - NAME_X - 12.0 - rw - cw);
        }
        let cancel = self.cancellable();
        let cw = if cancel { CANCEL_W + 4.0 } else { 0.0 };
        self.right_l.setFrame(rect(w - 12.0 - cw - 160.0, 8.0, 160.0, 16.0));
        self.right_l.setHidden(idle);
        self.cancel_rect = if cancel { rect(w - 8.0 - CANCEL_W, 4.0, CANCEL_W, CANCEL_W + 2.0) } else { rect(0.0, 0.0, 0.0, 0.0) };
        self.cancel_l.setFrame(rect(w - 8.0 - CANCEL_W, 3.0, CANCEL_W, CANCEL_W + 2.0));
        self.cancel_l.setHidden(!cancel);
        let recording = self.mode == Mode::Recording;
        let height = if recording {
            let lw = w - 2.0 * m::STYLE_MARGIN;
            let line = |t: &CATextLayer, s: &str| if s.is_empty() { 0.0 } else { fit(t, s, lw) };
            let hs = [line(&self.stop_l, &self.stop), line(&self.detail_l, &self.detail), line(&self.input_l, &self.input)];
            let (tops, h) = m::recording_layout(self.style_rows, hs);
            for ((t, top), lh) in [&self.stop_l, &self.detail_l, &self.input_l].into_iter().zip(tops).zip(hs) {
                t.setFrame(rect(m::STYLE_MARGIN, top, lw, lh));
                t.setHidden(lh <= 0.0);
            }
            h
        } else if idle {
            // The idle strip: the title and the pickers on the top row, the hint under them.
            let dh = if self.detail.is_empty() { 0.0 } else { fit(&self.detail_l, &self.detail, w - 40.0) };
            self.detail_l.setFrame(rect(28.0, m::IDLE_HINT_Y, w - 40.0, dh));
            m::idle_layout(dh)
        } else if self.mode == Mode::Failed {
            let dh = fit(&self.detail_l, &self.detail, w - 40.0);
            self.detail_l.setFrame(rect(NAME_X, m::FAIL_DETAIL_Y, w - 40.0, dh));
            m::failed_layout(dh)
        } else {
            let dh = fit(&self.detail_l, &self.detail, w - 40.0);
            self.detail_l.setFrame(rect(28.0, m::DETAIL_Y, w - 40.0, dh));
            m::detail_layout(dh)
        };
        if !recording {
            self.stop_l.setHidden(true);
            self.input_l.setHidden(true);
            self.detail_l.setHidden(idle && self.detail.is_empty());
        }
        if !idle {
            for c in &self.chips {
                c.box_.setHidden(true);
            }
        }
        for (_, c) in &self.style_chips {
            c.box_.setHidden(!recording);
        }
        if self.hover && !self.hint_line().isHidden() {
            set_string(self.hint_line(), HOVER_HINT);
        }
        self.track_name();
        height
    }

    /// Lays the text out again; a pill on screen whose height that changed is resized around its
    /// top edge (a wrapped detail, a style list that changed under a recording).
    fn relayout(&mut self) {
        let h = self.layout_text();
        if self.mode != Mode::Idle && self.panel.isVisible() && self.panel.frame().size.height != h {
            self.present(h);
        }
    }

    /// The recording pill's style chips, one per polish style, flowed into rows under the meter.
    fn build_styles(&mut self) {
        for (_, c) in self.style_chips.drain(..) {
            c.box_.removeFromSuperlayer();
        }
        self.style_rows = 1;
        let Some((_, styles, _)) = pc::current_styles() else { return };
        // SAFETY: NSFontWeight constants are AppKit's statics.
        let medium = unsafe { NSFontWeightMedium };
        let mut made = Vec::with_capacity(styles.list().len());
        for st in styles.list() {
            let t = text_layer(10.5, medium, false, &gray(0.7, 1.0), false);
            t.setContentsScale(self.scale);
            set_string(&t, &st.label());
            let w = (t.preferredFrameSize().width + 12.0).ceil().min(m::PILL_W - 2.0 * m::STYLE_MARGIN);
            made.push((st.id.clone(), t, w));
        }
        let widths: Vec<f64> = made.iter().map(|(_, _, w)| *w).collect();
        let places = m::flow(&widths, m::PILL_W);
        for ((id, t, w), (row, x)) in made.into_iter().zip(places) {
            let b = CALayer::new();
            b.setFrame(rect(x, m::style_row_y(row), w, m::STYLE_ROW_H));
            b.setCornerRadius(5.0);
            b.setBorderWidth(0.5);
            t.setFrame(rect(6.0, 2.0, w - 12.0, 14.0));
            b.addSublayer(&t);
            self.canvas.addSublayer(&b);
            self.style_rows = self.style_rows.max(row + 1);
            self.style_chips.push((id, Chip { box_: b, text: t, width: w }));
        }
    }

    /// Lights the current style's chip and writes the stop line and the footer. Rebuilds the
    /// chips when polish.toml's list changed under the recording.
    fn refresh_styles(&mut self) {
        let Some((_, styles, model)) = pc::current_styles() else {
            self.stop = "Either ⌥⌥ → Raw (no usable polish.toml)".into();
            self.detail.clear();
            self.relayout();
            return;
        };
        let ids: Vec<&str> = styles.list().iter().map(|s| s.id.as_str()).collect();
        if ids != self.style_chips.iter().map(|(i, _)| i.as_str()).collect::<Vec<_>>() {
            self.build_styles();
        }
        let cur = styles.current().id.as_str();
        let (on_fill, on_edge) = (CGColor::new_srgb(0.39, 0.82, 1.0, 0.30), CGColor::new_srgb(0.39, 0.82, 1.0, 0.95));
        // Not clickable while recording (the keys pick), so no button outline: a flat tag, the
        // current one lit with the accent.
        let (off_fill, off_edge) = (gray(1.0, 0.07), gray(1.0, 0.0));
        for (id, c) in &self.style_chips {
            let on = id == cur;
            c.box_.setBackgroundColor(Some(if on { &on_fill } else { &off_fill }));
            c.box_.setBorderColor(Some(if on { &on_edge } else { &off_edge }));
            c.text.setForegroundColor(Some(&gray(if on { 1.0 } else { 0.62 }, 1.0)));
        }
        self.stop = ps::stop_line(&styles, "Left ⌥⌥", Some("Right ⌥⌥"), Some(&model.label));
        self.detail = ps::keys_hint("⌥", true, Lang::En);
        self.relayout();
    }

    /// The idle pill's pickers, as rounded chips after the title.
    fn set_chips(&mut self, chips: &[(&str, String)]) {
        for c in self.chips.drain(..) {
            c.box_.removeFromSuperlayer();
        }
        self.chip_rects.clear();
        self.chip_keys.clear();
        // SAFETY: NSFontWeight constants are AppKit's statics.
        let medium = unsafe { NSFontWeightMedium };
        // Placed by layout_text, after the name.
        for (key, text) in chips {
            let t = text_layer(11.0, medium, false, &gray(0.9, 1.0), false);
            t.setContentsScale(self.scale);
            set_string(&t, &format!("{text} ▾"));
            let b = CALayer::new();
            b.setCornerRadius(6.0);
            b.setBackgroundColor(Some(&gray(1.0, 0.10)));
            b.setBorderColor(Some(&gray(1.0, 0.18)));
            b.setBorderWidth(0.5);
            b.addSublayer(&t);
            self.canvas.addSublayer(&b);
            let width = (t.preferredFrameSize().width + 14.0).ceil();
            self.chip_keys.push(key.to_string());
            self.chips.push(Chip { box_: b, text: t, width });
        }
    }

    // ── states ──

    fn show_recording(&mut self, id: &str, input: Option<&str>, cap: f64, sample: Sample) {
        // A dictation never waits on (or types into) an open rename field or key-term panel.
        super::rename::cancel();
        super::keyterm_panel::close();
        self.reset();
        self.owner = Some(id.to_string());
        self.set_mode(Mode::Recording);
        self.set_title("ChatGPT");
        self.set_right("0:00", false);
        self.input = input.unwrap_or("default input").to_string();
        self.build_styles();
        self.refresh_styles();
        self.heights = vec![0.0; m::BARS];
        self.colors = (0..m::BARS).map(|_| rgb(m::METER_AMBIENT)).collect();
        self.levels = vec![(-160.0, -160.0); m::BARS];
        self.tracker = m::Ambient::default();
        self.overview = m::Overview::default();
        self.trace = Vec::with_capacity(20 * 600);
        self.sample = Some(sample);
        self.cap = cap;
        self.dot.setBackgroundColor(Some(&rgb(0xFF453A)));
        self.meter.setHidden(false);
        self.draw_recording_bars();
        let h = self.layout_text();
        self.present(h);
        // 20 Hz until the recorder's first buffer arrives (audio_tick); a pill shown with no
        // recorder behind it (the probes) keeps this timer.
        self.audio_driven = false;
        self.last_tick = None;
        self.meter_timer = timer(1.0 / m::METER_HZ, 1.0 / m::METER_HZ, 0.01, || with_existing(|p| p.meter_tick()));
    }

    /// A recorder buffer (50 ms, one meter tick) has arrived. WHY: a 20 Hz timer woke the
    /// main thread from a timer interrupt 1,200 times a minute while recording (2026-11-29: the
    /// heartbeat's wakeups=1375 during a 6-minute dictation); the buffers already come every
    /// 50 ms by CoreAudio's IPC, which wakes no CPU of ours, so the bars are drawn on them and
    /// the timer drops to a 1 Hz fallback that ticks only when no buffer came for 0.25 s. The
    /// bars are the same 50 ms windows as before (one buffer, one bar).
    fn audio_tick(&mut self) {
        if self.mode != Mode::Recording || self.sample.is_none() {
            return;
        }
        if !self.audio_driven {
            self.audio_driven = true;
            if let Some(t) = self.meter_timer.take() {
                t.invalidate();
            }
            self.meter_timer = timer(1.0, 1.0, 0.2, || {
                with_existing(|p| {
                    if p.last_tick.is_none_or(|t| t.elapsed().as_secs_f64() > 0.25) {
                        p.meter_tick();
                    }
                })
            });
        }
        self.meter_tick();
    }

    fn meter_tick(&mut self) {
        let Some((db, peak, elapsed)) = self.sample.as_ref().and_then(|s| s()) else { return };
        self.last_tick = Some(std::time::Instant::now());
        self.trace.push((db, peak));
        let (speech, recolour) = self.tracker.add(db);
        let h = self.tracker.height(db);
        self.heights.rotate_left(1);
        self.heights[m::BARS - 1] = h;
        self.levels.rotate_left(1);
        self.levels[m::BARS - 1] = (db, peak);
        self.colors.rotate_left(1);
        self.colors[m::BARS - 1] = rgb(m::recording_bar_hex(db, peak, speech));
        // A word's onset, seen only now: the bars just before it were speech too.
        for k in (m::BARS.saturating_sub(1 + recolour)..m::BARS - 1).rev() {
            let (a, p) = self.levels[k];
            self.colors[k] = rgb(m::recording_bar_hex(a, p, true));
        }
        self.overview.add(if speech { h } else { 0.0 });
        self.draw_recording_bars();
        self.set_right(&m::clock(elapsed), self.cap - elapsed <= m::CAP_WARN_S);
    }

    fn draw_recording_bars(&self) {
        for (i, b) in self.bars.iter().enumerate() {
            b.setHidden(false);
            b.setBounds(rect(0.0, 0.0, BAR_W, (self.heights[i] * BAR_MAX_H).max(2.0)));
            b.setBackgroundColor(Some(&self.colors[i]));
        }
    }

    fn show_transcribing(&mut self, id: &str, audio_seconds: f64, input: Option<&str>, chunks: usize) {
        super::rename::cancel();
        super::keyterm_panel::close();
        self.set_hover(false);
        self.stop_timers();
        self.epoch += 1;
        self.owner = Some(id.to_string());
        self.sample = None;
        self.set_mode(Mode::Transcribing);
        self.set_title("Transcribing");
        self.set_right("0s", false);
        let mut d = format!("{} of audio", m::clock(audio_seconds));
        if chunks > 1 {
            d += &format!(" in {chunks} chunks");
        }
        if let Some(i) = input {
            d += &format!(" · {i}");
        }
        self.set_detail(&d);
        let h = self.layout_text();
        self.present(h);

        let reduce = reduce_motion();
        self.visible = (0..m::BARS).collect();
        let n = self.visible.len();
        let shape = self.overview.bars(n);
        self.expected = m::expected_wait(audio_seconds, chunks);
        self.progress_shown = self.expected >= m::PROGRESS_MIN_WAIT_S;
        self.stalled = false;
        self.meter.setSpeed(1.0);
        self.meter.setTimeOffset(0.0);
        self.meter.setBeginTime(0.0);
        let now = CACurrentMediaTime();
        self.wait_began = now;
        self.lit_color.clear();
        self.light_at.clear();
        let unlit = rgb(m::UNLIT);
        let settle_fn = CAMediaTimingFunction::functionWithControlPoints(0.2, 0.8, 0.2, 1.0);
        for (k, &i) in self.visible.iter().enumerate() {
            let b = &self.bars[i];
            let lit = rgb(m::blend(m::WORK_FROM, m::WORK_TO, if n > 1 { k as f64 / (n - 1) as f64 } else { 0.0 }));
            let at = if self.progress_shown { m::light_time(k + 1, n, self.expected) } else { Some(0.0) };
            self.light_at.insert(i, at.map(|a| now + a).unwrap_or(f64::INFINITY));
            let start_now = at.unwrap_or(f64::INFINITY) <= 0.0;
            let old_color = b.backgroundColor();
            let old_bounds = b.bounds();
            b.setBounds(rect(0.0, 0.0, BAR_W, (shape[k] * BAR_MAX_H).max(4.0)));
            b.setBackgroundColor(Some(if start_now { &lit } else { &unlit }));
            let settle = if reduce { 0.2 } else { 0.32 };
            let stagger = if reduce { 0.0 } else { (n - 1 - k) as f64 * 0.005 };
            let local = b.convertTime_fromLayer(now, None);
            if !reduce {
                let (from, to) = (rect_value(old_bounds), rect_value(b.bounds()));
                b.addAnimation_forKey(&anim("bounds", Some(obj(&*from)), Some(obj(&*to)), settle, local + stagger, Some(&settle_fn), false), Some(&NSString::from_str("settle")));
            }
            let new_color = b.backgroundColor();
            b.addAnimation_forKey(&anim("backgroundColor", old_color.as_deref().map(obj), new_color.as_deref().map(obj), settle, local + stagger, None, false), Some(&NSString::from_str("settle-color")));
            if let Some(a) = at.filter(|a| *a > 0.0) {
                b.addAnimation_forKey(&anim("backgroundColor", Some(obj(&*unlit)), Some(obj(&*lit)), 0.18, local + a, None, true), Some(&NSString::from_str("light")));
            }
            if !reduce {
                // The wave: each bar 69 ms ahead of the one to its left, two crests running right
                // to left across the bars, against the fill.
                let wave = CAKeyframeAnimation::animationWithKeyPath(Some(&NSString::from_str("transform.scale.y")));
                let values = NSArray::from_retained_slice(&[num(1.0), num(1.15), num(1.0), num(0.7), num(1.0)]);
                let times = NSArray::from_retained_slice(&[num(0.0), num(0.25), num(0.5), num(0.75), num(1.0)]);
                // SAFETY: an array of NSNumbers is what transform.scale.y keyframes take.
                unsafe { wave.setValues(Some(&*(Retained::as_ptr(&values) as *const NSArray))) };
                wave.setKeyTimes(Some(&times));
                // SAFETY: CoreAnimation's constant.
                wave.setCalculationMode(unsafe { kCAAnimationCubic });
                wave.setDuration(1.1);
                wave.setRepeatCount(f32::INFINITY);
                wave.setTimeOffset(((n - 1 - k) as f64 * 0.069) % 1.1);
                frame_rate(&*wave);
                b.addAnimation_forKey(&wave, Some(&NSString::from_str("wave")));
            }
            self.lit_color.insert(i, lit);
        }
        self.dot.setBackgroundColor(Some(&rgb(m::WORK_FROM)));
        if !reduce {
            let (one, low) = (num(1.0), num(0.55));
            let pulse = anim("opacity", Some(obj(&*one)), Some(obj(&*low)), 0.55, 0.0, None, false);
            pulse.setAutoreverses(true);
            pulse.setRepeatCount(f32::INFINITY);
            // SAFETY: CoreAnimation's constant.
            pulse.setTimingFunction(Some(&CAMediaTimingFunction::functionWithName(unsafe { kCAMediaTimingFunctionEaseInEaseOut })));
            self.dot.addAnimation_forKey(&pulse, Some(&NSString::from_str("pulse")));
        }
        let stall_at = m::stall_after(self.expected);
        self.second_timer = timer(1.0, 1.0, 0.2, move || {
            with_existing(|p| {
                let waited = CACurrentMediaTime() - p.wait_began;
                p.set_right(&format!("{}s", waited as i64), false);
                if !p.stalled && waited >= stall_at {
                    p.show_stall();
                }
            })
        });
    }

    fn show_polishing(&mut self, id: &str, template: &str, model: &str) {
        if self.owner.as_deref() != Some(id) || self.mode != Mode::Transcribing {
            return;
        }
        self.set_title("Polishing");
        self.set_detail(&format!("{template} · {model}"));
    }

    fn chunk_done(&mut self, id: &str, done: usize, total: usize) {
        if self.owner.as_deref() != Some(id) || self.mode != Mode::Transcribing || !self.progress_shown || total == 0 {
            return;
        }
        let n = self.visible.len();
        let now = CACurrentMediaTime();
        let unlit = rgb(m::UNLIT);
        for (k, &i) in self.visible.iter().enumerate() {
            if (k + 1) as f64 / n as f64 > done as f64 / total as f64 {
                continue;
            }
            let (Some(&at), Some(lit)) = (self.light_at.get(&i), self.lit_color.get(&i)) else { continue };
            if at <= now {
                continue;
            }
            let b = &self.bars[i];
            let key = NSString::from_str("light");
            b.removeAnimationForKey(&key);
            b.setBackgroundColor(Some(lit));
            b.addAnimation_forKey(&anim("backgroundColor", Some(obj(&*unlit)), Some(obj(&**lit)), 0.18, b.convertTime_fromLayer(now, None), None, false), Some(&key));
            self.light_at.insert(i, now);
        }
        let head = self.detail.split(" · part").next().unwrap_or("").to_string();
        self.set_detail(&format!("{head} · part {} of {total}", (done + 1).min(total)));
    }

    fn show_stall(&mut self) {
        self.stalled = true;
        let now = CACurrentMediaTime();
        let local = self.meter.convertTime_fromLayer(now, None);
        self.meter.setSpeed(0.5);
        self.meter.setTimeOffset(local);
        self.meter.setBeginTime(now);
        self.dot.setBackgroundColor(Some(&rgb(m::STALL_AMBER)));
        let head = self.detail.split(" · ").next().unwrap_or("").to_string();
        self.set_detail(&format!("Still waiting on ChatGPT · {head}"));
    }

    fn show_done(&mut self, id: &str, raw_because: Option<&str>) {
        if self.owner.as_deref() != Some(id) {
            return;
        }
        if self.mode != Mode::Transcribing {
            self.rest();
            return;
        }
        self.stop_timers();
        self.epoch += 1;
        let mine = self.epoch;
        let reduce = reduce_motion();
        let (title, detail, hex, hold) = m::done_label(raw_because);
        self.set_mode(Mode::Done);
        self.set_title(&title);
        if let Some(d) = detail {
            self.set_detail(&d);
        }
        let now = CACurrentMediaTime();
        self.dot.removeAllAnimations();
        let color = rgb(hex);
        self.dot.setBackgroundColor(Some(&color));
        let n = self.visible.len().max(1);
        for (k, &i) in self.visible.iter().enumerate() {
            let b = &self.bars[i];
            let local = b.convertTime_fromLayer(now, None);
            // SAFETY: presentationLayer is a copy CoreAnimation owns; read once here.
            let from = unsafe { b.presentationLayer() }.and_then(|p| p.backgroundColor()).or_else(|| b.backgroundColor());
            b.removeAnimationForKey(&NSString::from_str("light"));
            b.removeAnimationForKey(&NSString::from_str("settle-color"));
            b.setBackgroundColor(Some(&color));
            let sweep = if reduce { 0.0 } else { 0.12 * k as f64 / n as f64 };
            b.addAnimation_forKey(&anim("backgroundColor", from.as_deref().map(obj), Some(obj(&*color)), if reduce { 0.2 } else { 0.15 }, local + sweep, None, false), Some(&NSString::from_str("done")));
        }
        self.after(hold, mine, move |p| {
            p.fade_out();
            p.after(0.2, mine, |p| p.rest());
        });
    }

    fn fade_out(&self) {
        // SAFETY: animator returns the window's animation proxy; setting its alpha animates.
        let a: Retained<NSWindow> = unsafe { msg_send![&*self.panel, animator] };
        a.setAlphaValue(0.0);
    }

    fn show_failure(&mut self, message: &str, id: Option<&str>) {
        if let Some(id) = id {
            if self.owner.as_deref() != Some(id) {
                return;
            }
        }
        self.owner = None;
        self.stop_timers();
        self.epoch += 1;
        let mine = self.epoch;
        if self.mode != Mode::Transcribing || reduce_motion() {
            self.present_failure(message);
            return;
        }
        let now = CACurrentMediaTime();
        self.dot.removeAllAnimations();
        let red = rgb(m::FAIL_RED);
        self.dot.setBackgroundColor(Some(&red));
        // SAFETY: CoreAnimation's constant.
        let ease = CAMediaTimingFunction::functionWithName(unsafe { kCAMediaTimingFunctionEaseIn });
        for (k, &i) in self.visible.iter().enumerate() {
            let b = &self.bars[i];
            let local = b.convertTime_fromLayer(now, None) + 0.004 * k as f64;
            // SAFETY: as in show_done.
            let from = unsafe { b.presentationLayer() }.and_then(|p| p.backgroundColor()).or_else(|| b.backgroundColor());
            b.removeAllAnimations();
            b.setBackgroundColor(Some(&red));
            b.setTransform(CATransform3D::new_scale(1.0, 0.1, 1.0));
            let (one, tenth) = (num(1.0), num(0.1));
            b.addAnimation_forKey(&anim("transform.scale.y", Some(obj(&*one)), Some(obj(&*tenth)), 0.22, local, Some(&ease), false), Some(&NSString::from_str("drop")));
            b.addAnimation_forKey(&anim("backgroundColor", from.as_deref().map(obj), Some(obj(&*red)), 0.22, local, None, false), Some(&NSString::from_str("drop-color")));
        }
        let message = message.to_string();
        self.after(0.25, mine, move |p| p.present_failure(&message));
    }

    fn present_failure(&mut self, message: &str) {
        let mine = self.epoch;
        let fade = CATransition::new();
        // SAFETY: CoreAnimation's constant.
        fade.setType(unsafe { kCATransitionFade });
        fade.setDuration(0.15);
        self.root.addAnimation_forKey(&fade, Some(&NSString::from_str("fade")));
        self.reset_layers();
        self.meter.setHidden(true);
        self.dot.setBackgroundColor(Some(&rgb(0xFFFFFF)));
        self.set_mode(Mode::Failed);
        self.set_title("ChatGPT dictation failed");
        self.set_right("", false);
        self.set_detail(message);
        let h = self.layout_text();
        self.present(h);
        self.after(m::FAIL_S, mine, |p| p.rest());
    }

    /// Between dictations: the idle pill when the presence is "always" and dictation is live (in
    /// the menu bar, never: the pill shows only while a dictation runs).
    fn rest(&mut self) {
        let placement = placement();
        super::tray::sync(placement == dictation_core::placement::Placement::Tray);
        super::tray::set(dictation_core::tray::Status::Idle);
        if dictation_core::placement::idle_pill(placement, m::presence() == "always") && super::tap::GPT_LIVE.load(std::sync::atomic::Ordering::Relaxed) {
            self.show_idle();
        } else {
            self.hide();
        }
    }

    fn show_idle(&mut self) {
        self.reset();
        self.set_mode(Mode::Idle);
        self.set_title("ChatGPT");
        self.set_right("", false);
        // Only where there are styles to pick; the idle keys' half only while they are held.
        let hint = if pc::current_styles().is_some() { if super::idle_keys::any() { IDLE_HINT } else { IDLE_HINT_CLICK } } else { "" };
        self.set_detail(hint);
        let chips: Vec<(&str, String)> = match pc::current_styles() {
            Some((_, st, md)) => vec![("template", st.current().name.clone()), ("model", md.label)],
            None => vec![("template", "raw (no polish.toml)".into())],
        };
        self.set_chips(&chips);
        self.layout_text();
        self.meter.setHidden(true);
        // A solid dim dot, the same shape as the recording (red) and done (green) dots: a state,
        // not a control (a hollow ring read as a radio button).
        self.dot.setBackgroundColor(Some(&rgb(0x6E6E73)));
        self.dot.setBorderWidth(0.0);
        self.dot.setFrame(rect(12.0, (m::IDLE_H - 9.0) / 2.0, 9.0, 9.0));
        let h = self.layout_text();
        self.present(h);
    }

    fn hide(&mut self) {
        super::rename::cancel();
        super::keyterm_panel::close();
        self.set_hover(false);
        self.reset();
        self.panel.orderOut(None);
        self.panel.setAlphaValue(1.0);
        if self.raised_policy {
            NSApplication::sharedApplication(self.mtm).setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
            self.raised_policy = false;
        }
    }

    // ── internals ──

    fn reset(&mut self) {
        self.stop_timers();
        self.epoch += 1;
        self.owner = None;
        self.sample = None;
        self.panel.setAlphaValue(1.0);
        self.reset_layers();
    }

    fn reset_layers(&mut self) {
        self.meter.setSpeed(1.0);
        self.meter.setTimeOffset(0.0);
        self.meter.setBeginTime(0.0);
        self.dot.removeAllAnimations();
        self.dot.setOpacity(1.0);
        self.dot.setBorderWidth(0.0);
        self.dot.setFrame(rect(12.0, 12.0, 9.0, 9.0));
        for b in &self.bars {
            b.removeAllAnimations();
            // SAFETY: CATransform3DIdentity is CoreAnimation's constant.
            b.setTransform(unsafe { objc2_quartz_core::CATransform3DIdentity });
        }
        if self.mode != Mode::Idle {
            for c in self.chips.drain(..) {
                c.box_.removeFromSuperlayer();
            }
            self.chip_keys.clear();
            self.chip_rects.clear();
        }
    }

    fn stop_timers(&mut self) {
        for t in [self.meter_timer.take(), self.second_timer.take(), self.hide_timer.take()].into_iter().flatten() {
            t.invalidate();
        }
    }

    /// `f` after `seconds`, unless a later show or hide has bumped the epoch.
    fn after(&mut self, seconds: f64, mine: u64, f: impl Fn(&mut Pill) + 'static) {
        if let Some(t) = self.hide_timer.take() {
            t.invalidate();
        }
        self.hide_timer = timer(seconds, 0.0, 0.05, move || {
            with_existing(|p| {
                if p.epoch == mine {
                    f(p)
                }
            })
        });
    }

    /// Shows the panel at `height`; a pill already on screen changes height around its top edge.
    fn present(&mut self, height: f64) {
        let p = self.panel.clone();
        if !p.isVisible() {
            let app = NSApplication::sharedApplication(self.mtm);
            if app.activationPolicy() == NSApplicationActivationPolicy::Prohibited {
                app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
                self.raised_policy = true;
            }
            let (screens, mouse) = screens_and_mouse();
            let (x, y) = m::start_origin(height, &screens, mouse);
            p.setFrame_display(NSRect::new(NSPoint::new(x, y), NSSize::new(m::PILL_W, height)), true);
        } else if p.frame().size.height != height {
            let f = p.frame();
            let top = f.origin.y + f.size.height;
            p.setFrame_display(NSRect::new(NSPoint::new(f.origin.x, top - height), NSSize::new(m::PILL_W, height)), true);
        }
        self.canvas.setFrame(rect(0.0, 0.0, m::PILL_W, height));
        self.fill.setFrame(rect(0.5, 0.5, m::PILL_W - 1.0, height - 1.0));
        self.set_scale(p.backingScaleFactor());
        self.layout_text();
        let level = level_for(placement());
        if p.level() != level {
            p.setLevel(level);
        }
        p.orderFrontRegardless();
    }

    // ── menus ──

    fn item(&self, title: &str, what: Option<&str>) -> Retained<NSMenuItem> {
        // SAFETY: the designated initializer; the action is PillTarget's menuPick:.
        let i = unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(self.mtm), &NSString::from_str(title), what.map(|_| sel!(menuPick:)), &NSString::from_str("")) };
        if let Some(w) = what {
            let s = NSString::from_str(w);
            // SAFETY: the target outlives every menu (it lives as long as the pill); the object is an NSString.
            unsafe {
                i.setTarget(Some(&self.target));
                i.setRepresentedObject(Some(&s));
            }
        } else {
            i.setEnabled(false);
        }
        i
    }

    fn tick(i: &NSMenuItem, on: bool) {
        i.setState(if on { NSControlStateValueOn } else { NSControlStateValueOff });
    }

    fn tip(i: &NSMenuItem, note: Option<&str>) {
        if let Some(n) = note {
            i.setToolTip(Some(&NSString::from_str(n)));
        }
    }

    /// The chip under a click, its menu and where it opens (just below the chip).
    fn chip_menu_at(&mut self, x: f64, y: f64) -> Option<(Retained<NSMenu>, NSPoint)> {
        if self.mode != Mode::Idle {
            return None;
        }
        let (key, r) = self.chip_rects.iter().find(|(_, r)| x >= r.origin.x - 3.0 && x <= r.origin.x + r.size.width + 3.0 && y >= r.origin.y - 3.0 && y <= r.origin.y + r.size.height + 3.0)?.clone();
        // In the (unflipped) view's coordinates: the menu's top-left corner, 4 pt under the chip.
        let at = NSPoint::new(r.origin.x, self.panel.frame().size.height - (r.origin.y + r.size.height + 4.0));
        let Some((settings, styles, md)) = pc::current_styles() else { return Some((self.pill_menu(), NSPoint::new(28.0, 0.0))) };
        let menu = NSMenu::new(self.mtm);
        if key == "template" {
            self.add_styles(&menu, &styles);
        } else {
            for mo in &settings.models {
                let i = self.item(&format!("{}   {}", mo.label, mo.model), Some(&format!("model:{}", mo.id)));
                Self::tick(&i, mo.id == md.id);
                Self::tip(&i, mo.note.as_deref());
                menu.addItem(&i);
            }
        }
        menu.addItem(&NSMenuItem::separatorItem(self.mtm));
        if key == "template" {
            if let Some(t) = styles.polished_template().and_then(|id| settings.template(id)) {
                menu.addItem(&self.item(&format!("{}: prompt and history…", t.name), Some(&format!("history:{}", t.id))));
            }
        }
        menu.addItem(&self.reprocess_item());
        for line in keys_lines() {
            menu.addItem(&self.item(line, None));
        }
        Some((menu, at))
    }

    /// A menu section headed "Polish styles": each style with its number and ⌥-digit, the current
    /// one ticked, Raw last.
    fn add_styles(&self, menu: &NSMenu, styles: &ps::Styles) {
        menu.addItem(&self.section_header(ps::GROUP));
        for st in styles.list() {
            let title = if st.is_raw() { format!("{} (no polish)", st.name) } else { st.name.clone() };
            let i = self.item(&title, Some(&format!("template:{}", st.id)));
            if let Some(d) = st.digit {
                // Beside the item, the keys that pick it now: ⌥1 … ⌥0 during a recording, ⌃⌥1 …
                // ⌃⌥0 otherwise while the idle style keys hold that chord, else none.
                use objc2_app_kit::NSEventModifierFlags as F;
                let mods = if self.mode == Mode::Recording { Some(F::Option) } else if super::idle_keys::holds(d) { Some(F::Option | F::Control) } else { None };
                if let Some(mods) = mods {
                    i.setKeyEquivalent(&NSString::from_str(&d.to_string()));
                    i.setKeyEquivalentModifierMask(mods);
                }
            }
            Self::tick(&i, st.id == styles.current().id);
            Self::tip(&i, st.note.as_deref());
            menu.addItem(&i);
        }
    }

    /// A section header (macOS 14's `sectionHeaderWithTitle:`), else a disabled item.
    fn section_header(&self, title: &str) -> Retained<NSMenuItem> {
        let cls = objc2::runtime::AnyClass::get(c"NSMenuItem");
        if let Some(cls) = cls.filter(|c| c.responds_to(sel!(sectionHeaderWithTitle:))) {
            let t = NSString::from_str(title);
            // SAFETY: a class method returning an autoreleased NSMenuItem, checked above.
            let i: Option<Retained<NSMenuItem>> = unsafe { msg_send![cls, sectionHeaderWithTitle: &*t] };
            if let Some(i) = i {
                return i;
            }
        }
        self.item(title, None)
    }

    fn reprocess_item(&self) -> Retained<NSMenuItem> {
        let item = self.item("Reprocess last dictation", None);
        let Some(last) = LAST_TEXT.with(|t| t.borrow().clone()).filter(|t| !t.is_empty()) else {
            item.setToolTip(Some(&NSString::from_str("nothing transcribed yet")));
            return item;
        };
        item.setEnabled(true);
        let sub = NSMenu::new(self.mtm);
        let preview = last.replace('\n', " ");
        let short: String = preview.chars().take(48).collect();
        let more = if preview.chars().count() > 48 { "…" } else { "" };
        sub.addItem(&self.item(&format!("“{short}{more}”"), None));
        sub.addItem(&NSMenuItem::separatorItem(self.mtm));
        sub.addItem(&self.item("Raw (no polish)", Some("reprocess:")));
        if let Some((settings, _, md)) = pc::current_choice() {
            for tpl in &settings.templates {
                let i = self.item(&format!("{}   with {}", tpl.name, md.label), Some(&format!("reprocess:{}", tpl.id)));
                Self::tip(&i, tpl.note.as_deref());
                sub.addItem(&i);
            }
        }
        item.setSubmenu(Some(&sub));
        item
    }

    fn add_keyterm_item(&self) -> Retained<NSMenuItem> {
        let item = self.item("Add keyterm", None);
        item.setEnabled(true);
        let sub = NSMenu::new(self.mtm);
        let words = LAST_TEXT.with(|t| t.borrow().clone()).map(|t| crate::keyterms::suggestions(&t)).unwrap_or_default();
        if !words.is_empty() {
            sub.addItem(&self.item("from the last dictation", None));
            for w in &words {
                sub.addItem(&self.item(w, Some(&format!("keyterm:{w}"))));
            }
            sub.addItem(&NSMenuItem::separatorItem(self.mtm));
        }
        sub.addItem(&self.item("Other…", Some("keyterm:")));
        item.setSubmenu(Some(&sub));
        item
    }

    /// Right-click: when the pill is on screen, reprocessing, keyterms, and where templates are edited.
    fn pill_menu(&self) -> Retained<NSMenu> {
        let menu = NSMenu::new(self.mtm);
        // The app's name heads its menu, with the way to change it right under it.
        menu.addItem(&self.section_header(&self.name));
        let r = self.item(dn::RENAME_MENU, Some("rename:"));
        Self::tip(&r, Some(concat!("Change the name this pill shows (empty restores ", dictation_core::brand_display_name!(), ")")));
        menu.addItem(&r);
        menu.addItem(&NSMenuItem::separatorItem(self.mtm));
        // In the menu bar the pill shows only while dictating whatever this says: not offered there.
        if placement() != dictation_core::placement::Placement::Tray {
            let presence = m::presence();
            for (title, value) in [("Always show", "always"), ("Show only while dictating", "dictation")] {
                let i = self.item(title, Some(&format!("presence:{value}")));
                Self::tick(&i, presence == value);
                menu.addItem(&i);
            }
        }
        let k = self.item("⌃⌥1–9 and ⌃⌥0 pick the next style at idle", Some("idle_keys:toggle"));
        Self::tick(&k, m::idle_keys_on());
        menu.addItem(&k);
        menu.addItem(&NSMenuItem::separatorItem(self.mtm));
        if let Some((_, styles, _)) = pc::current_styles() {
            self.add_styles(&menu, &styles);
            menu.addItem(&NSMenuItem::separatorItem(self.mtm));
        }
        menu.addItem(&self.reprocess_item());
        menu.addItem(&self.add_keyterm_item());
        menu.addItem(&NSMenuItem::separatorItem(self.mtm));
        menu.addItem(&self.item("Edit polish styles…", Some("edit")));
        menu.addItem(&NSMenuItem::separatorItem(self.mtm));
        let f = self.item(dictation_core::folders::MENU, Some("settings_folder"));
        Self::tip(&f, Some(&format!("Now: {} (choose a git clone of your settings or a folder in your cloud drive; the app restarts on it)", crate::config::get().config_dir.display())));
        menu.addItem(&f);
        #[cfg(feature = "local-asr")]
        {
            let e = self.item(dictation_core::local_asr::screen::MENU, Some("engine_window"));
            Self::tip(&e, Some("The optional speech engine that runs on this computer: choose it, download it, remove it"));
            menu.addItem(&e);
        }
        menu
    }
}

/// A menu item was picked (its representedObject, "verb:argument").
fn picked(what: &str) {
    let (verb, arg) = what.split_once(':').unwrap_or((what, ""));
    match verb {
        "template" | "model" => {
            let Some((_, t, md)) = pc::current_choice() else { return };
            let sel = if verb == "template" { crate::polish::Selection { template: arg.into(), model: md.id } } else { crate::polish::Selection { template: t.id, model: arg.into() } };
            pc::save_selection(&sel);
            log(&format!("[polish] {verb} picked: {arg}"));
            styles_changed();
        }
        "presence" => {
            m::save_state(Some(arg));
            log(&format!("[gpt-pill] presence: {arg}"));
            with_existing(|p| {
                if p.mode == Mode::Idle {
                    p.rest()
                }
            });
        }
        "idle_keys" => {
            let on = !m::idle_keys_on();
            m::save_idle_keys(on);
            log(&format!("[gpt-pill] idle style keys: {}", if on { "on" } else { "off" }));
            super::idle_keys::sync();
        }
        "rename" => start_rename(),
        "history" => pc::open_editor_view("/polish", None, Some(format!("history={arg}"))),
        "edit" => pc::open_editor_view("/polish", None, None),
        "settings_folder" => super::folder_pick::choose(),
        #[cfg(feature = "local-asr")]
        "engine_window" => super::engine_window::open(),
        "keyterm" => pc::open_keyterms_view(Some(arg).filter(|a| !a.is_empty())),
        "reprocess" => {
            let t = Some(arg.to_string()).filter(|a| !a.is_empty());
            REPROCESS.with(|r| match r.borrow().as_ref() {
                Some(f) => f(t),
                None => log("[gpt-pill] reprocess: no dictation engine in this build"),
            });
        }
        _ => {}
    }
}

/// Opens the rename field over the name as it is drawn now (rename.rs). Nothing when the pill is
/// not on screen.
fn start_rename() {
    // In the menu bar no strip is on screen between dictations: show it for the field.
    let hidden = PILL.with(|c| c.try_borrow().ok().and_then(|g| g.as_ref().map(|p| !p.panel.isVisible())).unwrap_or(true));
    if hidden {
        with(|p| p.show_idle());
    }
    let at = PILL.with(|c| {
        c.try_borrow().ok().and_then(|g| {
            g.as_ref().and_then(|p| {
                if !p.panel.isVisible() || p.name_rect.size.width <= 0.0 {
                    return None;
                }
                let f = p.panel.frame();
                let r = p.name_rect;
                Some((f.origin.x + r.origin.x, f.origin.y + f.size.height - r.origin.y, r.size.width, p.name.clone()))
            })
        })
    });
    let Some((x, top, w, current)) = at else { return };
    with_existing(|p| {
        p.set_hover(false);
        p.set_editing(true);
    });
    super::rename::start(x, top, w, NAME_SIZE, &current, name_changed, || {
        with_existing(|p| {
            p.set_editing(false);
            // The strip shown only for the field goes again (the tray, or "only while dictating").
            if p.mode == Mode::Idle {
                p.rest();
            }
        })
    });
}

// ── the API (main thread only; elsewhere, through sys::on_main) ──────────────

/// The display name changed (the rename field, the CLI, an edit of the file): every surface of
/// the pill shows the new one at once.
pub fn name_changed() {
    with_existing(|p| {
        p.apply_name();
        p.relayout();
    });
    super::tray::name_changed();
}

/// config.toml changed: `[pill] placement` may have. Between dictations the pill (and the menu-bar
/// item) follow at once; during one, at its end.
pub fn placement_changed() {
    // None: no pill yet (none is made for this: the menu-bar item alone follows).
    let resting = PILL.with(|c| c.try_borrow().ok().map(|g| g.as_ref().map(|p| p.mode == Mode::Idle || !p.panel.isVisible())));
    match resting {
        Some(Some(true)) => rest(),
        Some(None) => super::tray::sync(placement() == dictation_core::placement::Placement::Tray),
        _ => {}
    }
}

/// The menu-bar item was clicked: the pill's menu at `at` (screen coordinates), through the menu
/// helper like every pill menu, never an in-process NSMenu.
pub fn open_menu_at(at: NSPoint) {
    if let Some(menu) = with(|p| p.pill_menu()) {
        super::menu_helper::show(&menu, at, PROBE_CANCEL_S.with(|c| c.get()), picked);
    }
}

/// For probes: the menu helper closes the next menus by itself after `seconds`.
pub fn set_probe_menu_cancel(seconds: f64) {
    PROBE_CANCEL_S.with(|c| c.set(Some(seconds)));
}

pub fn show_recording(id: &str, input: Option<&str>, cap: f64, sample: impl Fn() -> Option<(f32, f32, f64)> + 'static) {
    with(|p| p.show_recording(id, input, cap, Box::new(sample)));
}

/// The recorder's buffer callback, on the main thread (recorder::notify_meter): one meter tick.
pub fn audio_tick() {
    with_existing(|p| p.audio_tick());
}

/// Whether the recorder's buffers drive the meter now (probes).
pub fn audio_driven() -> bool {
    PILL.with(|c| c.try_borrow().ok().and_then(|g| g.as_ref().map(|p| p.audio_driven)).unwrap_or(false))
}

pub fn show_transcribing(id: &str, audio_seconds: f64, input: Option<&str>, chunks: usize) {
    with(|p| p.show_transcribing(id, audio_seconds, input, chunks));
}

pub fn show_polishing(id: &str, template: &str, model: &str) {
    with(|p| p.show_polishing(id, template, model));
}

pub fn chunk_done(id: &str, done: usize, total: usize) {
    with(|p| p.chunk_done(id, done, total));
}

pub fn show_done(id: &str, raw_because: Option<&str>) {
    with(|p| p.show_done(id, raw_because));
}

pub fn show_failure(message: &str, id: Option<&str>) {
    with(|p| p.show_failure(message, id));
}

pub fn rest() {
    // In the menu bar no pill rests on screen: none is made for it (its panel and layers are made at
    // the first dictation instead); the item alone follows.
    let none = PILL.with(|c| c.try_borrow().map(|g| g.is_none()).unwrap_or(false));
    let placement = placement();
    if none && !dictation_core::placement::idle_pill(placement, m::presence() == "always") {
        super::tray::sync(placement == dictation_core::placement::Placement::Tray);
        super::tray::set(dictation_core::tray::Status::Idle);
        return;
    }
    with(|p| p.rest());
}

/// The polish style or the model changed (a quick key, a menu pick): the recording pill relights
/// its chips and rewrites its stop line; the idle pill shows the new name.
pub fn styles_changed() {
    with_existing(|p| match p.mode {
        Mode::Recording => p.refresh_styles(),
        Mode::Idle => p.show_idle(),
        _ => {}
    });
}

/// For probes: pops up the idle pill's polish-style menu, captures the menu's own window (never
/// the screen behind it) into `out` with screencapture after `after` seconds, and closes it.
pub fn probe_menu_shot(out: &std::path::Path, after: f64) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let menu = PILL.with(|c| {
        c.try_borrow_mut().ok().and_then(|mut g| {
            g.as_mut().and_then(|p| {
                let (_, r) = p.chip_rects.iter().find(|(k, _)| k == "template")?.clone();
                p.chip_menu_at(r.origin.x + 4.0, r.origin.y + 4.0).map(|(m, at)| (m, at, p._view.clone()))
            })
        })
    });
    let Some((menu, at, view)) = menu else { return };
    let out = out.to_path_buf();
    let m2 = menu.clone();
    let mine = window_number();
    let t = timer(after, 0.0, 0.05, move || {
        let app = NSApplication::sharedApplication(mtm);
        let n = app.windows().iter().filter(|w| w.isVisible() && w.windowNumber() != mine).map(|w| w.windowNumber()).max();
        if let Some(n) = n {
            let _ = std::process::Command::new("/usr/sbin/screencapture").args(["-x", "-o", "-l", &n.to_string()]).arg(&out).status();
        }
        m2.cancelTracking();
    });
    pop_up(&menu, at, &view);
    if let Some(t) = t {
        t.invalidate();
    }
}

/// For probes: what a click on the idle strip's style chip and then on a style does, through the
/// same chip lookup (`chip_menu_at`) and the menu's own target and action as a person's click;
/// returns the menu's titles with their key equivalents (as "⌃⌥2"), or None with no idle chip.
pub fn probe_click_style(id: &str) -> Option<Vec<String>> {
    let (menu, titles) = PILL.with(|c| {
        c.try_borrow_mut().ok().and_then(|mut g| {
            g.as_mut().and_then(|p| {
                let (_, r) = p.chip_rects.iter().find(|(k, _)| k == "template")?.clone();
                let (menu, _) = p.chip_menu_at(r.origin.x + 4.0, r.origin.y + 4.0)?;
                let titles = menu.itemArray().iter().map(|i| {
                    let key = i.keyEquivalent().to_string();
                    let mods = i.keyEquivalentModifierMask();
                    let ctl = if mods.contains(objc2_app_kit::NSEventModifierFlags::Control) { "⌃" } else { "" };
                    let opt = if mods.contains(objc2_app_kit::NSEventModifierFlags::Option) { "⌥" } else { "" };
                    if key.is_empty() { i.title().to_string() } else { format!("{}  {ctl}{opt}{key}", i.title()) }
                }).collect::<Vec<_>>();
                Some((menu, titles))
            })
        })
    })?;
    let want = format!("template:{id}");
    let n = menu.itemArray().iter().position(|i| i.representedObject().and_then(|o| o.downcast::<NSString>().ok()).map(|s| s.to_string()).as_deref() == Some(want.as_str()))?;
    // The menu's own dispatch: its item's target (PillTarget) and action (menuPick:).
    menu.performActionForItemAtIndex(n as isize);
    Some(titles)
}

/// For probes: the pointer on (or off) the name, as its tracking area reports it.
pub fn probe_hover(on: bool) {
    with_existing(|p| p.set_hover(on));
}

/// For probes: the pill's mode (`Recording`, `Transcribing`, ...).
pub fn mode_name() -> String {
    PILL.with(|c| c.try_borrow().ok().and_then(|g| g.as_ref().map(|p| format!("{:?}", p.mode)))).unwrap_or_default()
}

/// For probes: the pill's frame (x, y, width, height in screen points).
pub fn frame() -> (f64, f64, f64, f64) {
    PILL.with(|c| c.try_borrow().ok().and_then(|g| g.as_ref().map(|p| p.panel.frame())).map(|f| (f.origin.x, f.origin.y, f.size.width, f.size.height)).unwrap_or_default())
}

/// For probes: the hint line as drawn now ("" when hidden).
pub fn hint_shown() -> String {
    PILL.with(|c| match c.try_borrow().ok().as_ref().and_then(|g| g.as_ref()) {
        Some(p) if !p.detail_l.isHidden() => p.detail_l.string().and_then(|o| o.downcast::<NSString>().ok()).map(|s| s.to_string()).unwrap_or_default(),
        _ => String::new(),
    })
}

/// For probes: what a click on the name does (the rename field opens over it).
pub fn probe_rename() {
    start_rename();
}

/// For probes: the header as laid out: (name shown, its width, secondary text or "" when hidden,
/// whether the name is clickable now, the menu's first two titles).
pub fn header_snapshot() -> (String, f64, String, bool, Vec<String>) {
    PILL.with(|c| match c.try_borrow().ok().as_ref().and_then(|g| g.as_ref()) {
        Some(p) => {
            let menu = p.pill_menu().itemArray().iter().take(2).map(|i| i.title().to_string()).collect();
            (p.name.clone(), p.name_rect.size.width, if p.engine_l.isHidden() { String::new() } else { p.title.clone() }, p.name_clickable(), menu)
        }
        None => (String::new(), 0.0, String::new(), false, Vec::new()),
    })
}

/// For probes: the idle strip's height and its hint line.
pub fn idle_snapshot() -> (f64, String) {
    PILL.with(|c| match c.try_borrow().ok().as_ref().and_then(|g| g.as_ref()) {
        Some(p) => (p.panel.frame().size.height, if p.detail_l.isHidden() { String::new() } else { p.detail.clone() }),
        None => (0.0, String::new()),
    })
}

/// For probes: the recording pill's style chips (id, lit) and its stop line.
pub fn styles_snapshot() -> (Vec<(String, bool)>, String) {
    PILL.with(|c| match c.try_borrow().ok().as_ref().and_then(|g| g.as_ref()) {
        Some(p) => {
            let cur = pc::current_styles().map(|(_, st, _)| st.current().id.clone()).unwrap_or_default();
            let chips = p.style_chips.iter().map(|(id, _)| (id.clone(), *id == cur)).collect();
            let stop = p.stop_l.string().and_then(|o| o.downcast::<NSString>().ok()).map(|s| s.to_string()).unwrap_or_default();
            (chips, stop)
        }
        None => (Vec::new(), String::new()),
    })
}

/// For probes: the pill's height and each text line as laid out (stop line, detail, input; a
/// wrapped line keeps its "\n"), with the widest drawn line's width and the room it had.
pub fn text_snapshot() -> (f64, Vec<String>, f64, f64) {
    PILL.with(|c| match c.try_borrow().ok().as_ref().and_then(|g| g.as_ref()) {
        Some(p) => {
            let read = |t: &CATextLayer| t.string().and_then(|o| o.downcast::<NSString>().ok()).map(|s| s.to_string()).unwrap_or_default();
            let layers = [&p.stop_l, &p.detail_l, &p.input_l];
            let widest = layers.iter().filter(|t| !t.isHidden()).map(|t| t.preferredFrameSize().width).fold(0.0, f64::max);
            let room = layers.iter().filter(|t| !t.isHidden()).map(|t| t.frame().size.width).fold(f64::INFINITY, f64::min);
            (p.panel.frame().size.height, layers.iter().filter(|t| !t.isHidden()).map(|t| read(t)).collect(), widest, room)
        }
        None => (0.0, Vec::new(), 0.0, 0.0),
    })
}

/// The meter's verdict on the recording just shown, for the log.
pub fn meter_summary() -> String {
    PILL.with(|c| c.try_borrow().ok().and_then(|g| g.as_ref().map(|p| p.tracker.summary()))).unwrap_or_default()
}

/// The recording's meter ticks, handed over once (for pill_model::write_trace).
pub fn take_meter_trace() -> Vec<(f32, f32)> {
    PILL.with(|c| c.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(|p| std::mem::take(&mut p.trace)))).unwrap_or_default()
}

/// For probes: (mode or "none", owner, visible, title).
pub fn snapshot() -> (&'static str, Option<String>, bool, String) {
    PILL.with(|c| match c.try_borrow().ok().as_ref().and_then(|g| g.as_ref()) {
        Some(p) => (p.mode.name(), p.owner.clone(), p.panel.isVisible(), p.title.clone()),
        None => ("none", None, false, String::new()),
    })
}

/// For probes: whether the pill is on screen.
pub fn visible() -> bool {
    PILL.with(|c| c.try_borrow().ok().and_then(|g| g.as_ref().map(|p| p.panel.isVisible())).unwrap_or(false))
}

/// For probes: the menu-bar item as the bridge keeps it ("tooltip|symbol"), or "none".
pub fn tray_snapshot() -> String {
    super::tray::snapshot().map(|(t, s)| format!("{t}|{s}")).unwrap_or_else(|| "none".into())
}

/// For probes: a click at the cancel control's centre through the same hit test a person's click
/// takes (`mouseDown:`); false when no cancel control shows.
pub fn probe_click_cancel() -> bool {
    let hit = PILL.with(|c| {
        c.try_borrow().ok().and_then(|g| {
            g.as_ref().map(|p| {
                let r = p.cancel_rect;
                p.cancel_hit(r.origin.x + r.size.width / 2.0, r.origin.y + r.size.height / 2.0)
            })
        })
    });
    if hit == Some(true) {
        cancel_clicked();
        return true;
    }
    false
}

/// A point on the pill (x, y from the top) and where a press there goes.
pub type PressPoint = (f64, f64, Press);

/// For probes (item 567): where a press on the pill goes, at the cancel control's centre, the name's,
/// the first chip's and the first free point found scanning the pill (None where there is none).
pub fn probe_press_points() -> Vec<(&'static str, Option<PressPoint>)> {
    PILL.with(|c| {
        let Ok(g) = c.try_borrow() else { return Vec::new() };
        let Some(p) = g.as_ref() else { return Vec::new() };
        let centre = |r: CGRect| (r.size.width > 0.0).then(|| (r.origin.x + r.size.width / 2.0, r.origin.y + r.size.height / 2.0));
        let at = |pt: Option<(f64, f64)>| pt.map(|(x, y)| (x, y, p.press_at(x, y)));
        let f = p.panel.frame().size;
        let free = (0..40).flat_map(|i| (0..8).map(move |j| (f.width * (i as f64 + 0.5) / 40.0, f.height * (j as f64 + 0.5) / 8.0))).find(|(x, y)| p.press_at(*x, *y) == Press::Free);
        vec![
            ("cancel", at(if p.cancellable() { centre(p.cancel_rect) } else { None })),
            ("name", at(if p.name_clickable() { centre(p.name_rect) } else { None })),
            ("chip", at(p.chip_rects.first().and_then(|(_, r)| centre(*r)))),
            ("free", at(free)),
        ]
    })
}

/// For probes: a click on the free area, as `mouseDown:` handles one that was not a drag.
pub fn probe_free_click() {
    keyterm_panel_clicked();
}

/// For probes: the cancel control's centre in AppKit's screen coordinates (origin at the main
/// screen's bottom left), and whether the pill's own window is the topmost one there (so a posted
/// click can land nowhere else); None when no cancel control shows.
pub fn cancel_point() -> Option<(f64, f64, bool)> {
    PILL.with(|c| {
        let g = c.try_borrow().ok()?;
        let p = g.as_ref()?;
        if !p.cancellable() || !p.panel.isVisible() || p.cancel_rect.size.width <= 0.0 {
            return None;
        }
        let f = p.panel.frame();
        let r = p.cancel_rect;
        let (x, y) = (f.origin.x + r.origin.x + r.size.width / 2.0, f.origin.y + f.size.height - (r.origin.y + r.size.height / 2.0));
        let top = NSWindow::windowNumberAtPoint_belowWindowWithWindowNumber(NSPoint::new(x, y), 0, p.mtm);
        Some((x, y, top == p.panel.windowNumber()))
    })
}

pub fn window_number() -> isize {
    PILL.with(|c| c.try_borrow().ok().and_then(|g| g.as_ref().map(|p| p.panel.windowNumber())).unwrap_or(0))
}

/// Every screen's (frame, visible frame) and the pointer, for pill_model::start_origin.
pub fn screens_and_mouse() -> (Vec<(m::Rect, m::Rect)>, (f64, f64)) {
    let Some(mtm) = MainThreadMarker::new() else { return (Vec::new(), (0.0, 0.0)) };
    let r = |f: NSRect| m::Rect { x: f.origin.x, y: f.origin.y, w: f.size.width, h: f.size.height };
    let screens = NSScreen::screens(mtm).iter().map(|s| (r(s.frame()), r(s.visibleFrame()))).collect();
    let p = NSEvent::mouseLocation();
    (screens, (p.x, p.y))
}

/// A probe's app: NSApplication with the daemon's prohibited policy, launched, never run.
pub fn start_app_for_probe() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    app.finishLaunching();
}

pub fn activation_policy() -> isize {
    MainThreadMarker::new().map(|mtm| NSApplication::sharedApplication(mtm).activationPolicy().0).unwrap_or(-1)
}

/// Runs the main run loop for `seconds` (a probe's RunLoop.main.run(until:)).
/// For probes: `seconds` of the app's own event loop, as the daemon's NSApplication.run turns it:
/// each event fetched and sent, so Carbon hot keys are dispatched (`spin` turns only the run
/// loop, which queues them).
pub fn spin_events(seconds: f64) {
    let Some(mtm) = MainThreadMarker::new() else { return spin(seconds) };
    let app = NSApplication::sharedApplication(mtm);
    let until = std::time::Instant::now() + std::time::Duration::from_secs_f64(seconds);
    while std::time::Instant::now() < until {
        let date = objc2_foundation::NSDate::dateWithTimeIntervalSinceNow(0.05);
        // SAFETY: the main thread; NSDefaultRunLoopMode is Foundation's constant.
        let ev = unsafe { app.nextEventMatchingMask_untilDate_inMode_dequeue(objc2_app_kit::NSEventMask::Any, Some(&date), objc2_foundation::NSDefaultRunLoopMode, true) };
        if let Some(ev) = ev {
            app.sendEvent(&ev);
        }
    }
}

pub fn spin(seconds: f64) {
    let until = std::time::Instant::now() + std::time::Duration::from_secs_f64(seconds);
    loop {
        let left = until.saturating_duration_since(std::time::Instant::now()).as_secs_f64();
        if left <= 0.0 {
            break;
        }
        // SAFETY: kCFRunLoopDefaultMode is CoreFoundation's constant.
        let _ = CFRunLoop::run_in_mode(unsafe { objc2_core_foundation::kCFRunLoopDefaultMode }, left, false);
    }
}

/// For probes (`--probe-dictation --menu`): opens the template chip's menu on the pill, exactly
/// as a click on the chip builds it, and cancels it after `hold` seconds from a common-modes
/// timer (no key or click is posted). Returns false when there is no pill.
pub fn probe_chip_menu(hold: f64) -> bool {
    let built = PILL.with(|c| {
        c.try_borrow_mut().ok().and_then(|mut g| {
            g.as_mut().and_then(|p| {
                let key = p.chip_rects.iter().find(|(k, _)| k == "template").map(|(_, r)| (r.origin.x + 1.0, r.origin.y + 1.0));
                let (x, y) = key?;
                let (menu, at) = p.chip_menu_at(x, y)?;
                Some((menu, at, p._view.clone()))
            })
        })
    });
    let Some((menu, at, view)) = built else { return false };
    if hold <= 0.0 {
        // Laid out only (items, fonts, the tick images), never shown.
        let _ = menu.size();
        return true;
    }
    let in_process = dictation_core::env::var("DICTATION_MENU_IN_PROCESS").as_deref() == Ok("1");
    let m2 = menu.clone();
    let _t = in_process.then(|| sys::add_timer(hold, 0.0, move || m2.cancelTracking()));
    PROBE_CANCEL_S.with(|c| c.set(Some(hold)));
    pop_up(&menu, at, &view);
    true
}

/// For probes: whether the menu helper rebuilds the template chip's menu and the right-click
/// menu exactly (menu_helper::roundtrip; nothing is shown). None when there is no idle pill.
pub fn probe_menu_roundtrip() -> Option<(bool, bool)> {
    let menus = PILL.with(|c| {
        c.try_borrow_mut().ok().and_then(|mut g| {
            g.as_mut().and_then(|p| {
                let (x, y) = p.chip_rects.iter().find(|(k, _)| k == "template").map(|(_, r)| (r.origin.x + 1.0, r.origin.y + 1.0))?;
                Some((p.chip_menu_at(x, y)?.0, p.pill_menu()))
            })
        })
    })?;
    Some((super::menu_helper::roundtrip(&menus.0), super::menu_helper::roundtrip(&menus.1)))
}
