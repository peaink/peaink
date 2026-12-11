//! The menu-bar item (item 184, `[pill] placement = "tray"`): the app's place between dictations
//! when the person chose the tray, instead of the idle pill.
//!
//! - One `NSStatusItem` whose icon says what the app is doing (dictation-core `tray::Status`): one
//!   shape per status from `tray::template_alpha`, a template image so the menu bar colours it for
//!   its light or dark look; the tooltip is led by the display name. Not SF Symbols: loading the
//!   symbol catalog kept about 0.7 MB in the bridge (measured, 2026-12-03). Its autosave name keeps
//!   where the person dragged it among the items.
//! - A click opens the pill's own menu at the item, through the menu helper process
//!   (`menu_helper.rs`): never an `NSMenu` attached to the item, because a menu shown inside the
//!   bridge left 8 MB behind for good (6.2.0, measured). The item itself costs about 2.3 MB (a
//!   throwaway probe on a pill-like panel, item 184's evaluation).
//! - Apple: status items "are not guaranteed to be available at all times … always provide a user
//!   preference for hiding your application's status items": that preference is the placement.
//! - Main thread only, like the pill.

use super::counters::log;
use dictation_core::tray::Status;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, sel, AllocAnyThread, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSBitmapImageRep, NSDeviceRGBColorSpace, NSImage, NSStatusBar, NSStatusItem};
use objc2_foundation::{NSObject, NSObjectProtocol, NSPoint, NSSize, NSString};
use std::cell::RefCell;

define_class!(
    /// The item's button target: a click opens the pill's menu below the item.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "InkwireTrayTarget"]
    struct TrayTarget;

    impl TrayTarget {
        #[unsafe(method(trayClick:))]
        fn tray_click(&self, _sender: &AnyObject) {
            if let Some(at) = below_item() {
                super::pill::open_menu_at(at);
            }
        }
    }

    unsafe impl NSObjectProtocol for TrayTarget {}
);

struct Item {
    item: Retained<NSStatusItem>,
    _target: Retained<TrayTarget>,
    status: Status,
    tip: String,
}

/// The words over the item: the display name in force and the status.
fn tip_for(status: Status) -> String {
    dictation_core::tray::tooltip(&super::name::current(), status, "")
}

thread_local! {
    static ITEM: RefCell<Option<Item>> = const { RefCell::new(None) };
}

/// The icon's size in points (a menu-bar icon's), drawn at twice that for Retina screens.
const PT: f64 = 16.0;

/// The status's word for probes and tests.
fn word(s: Status) -> &'static str {
    s.words()
}

/// The status's template image: black with the shape's coverage as alpha, `PT` points square.
fn image(s: Status) -> Option<Retained<NSImage>> {
    let px = (PT * 2.0) as usize;
    let alpha = dictation_core::tray::template_alpha(s, px as u32);
    // SAFETY: null planes ask AppKit to allocate the buffer; 8-bit RGBA, meshed, rows of px * 4 bytes.
    let rep = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(NSBitmapImageRep::alloc(), std::ptr::null_mut(), px as isize, px as isize, 8, 4, true, false, NSDeviceRGBColorSpace, (px * 4) as isize, 32)
    }?;
    let data = rep.bitmapData();
    if data.is_null() {
        return None;
    }
    // SAFETY: the buffer AppKit allocated above is px * px * 4 bytes; premultiplied black is (0, 0, 0, a).
    let out = unsafe { std::slice::from_raw_parts_mut(data, px * px * 4) };
    for (o, a) in out.as_chunks_mut::<4>().0.iter_mut().zip(alpha) {
        *o = [0, 0, 0, a];
    }
    rep.setSize(NSSize::new(PT, PT));
    let img = NSImage::initWithSize(NSImage::alloc(), NSSize::new(PT, PT));
    img.addRepresentation(&rep);
    img.setTemplate(true);
    Some(img)
}

fn apply(i: &Item, mtm: MainThreadMarker) {
    let Some(b) = i.item.button(mtm) else { return };
    let name = NSString::from_str(&i.tip);
    match image(i.status) {
        Some(img) => {
            img.setAccessibilityDescription(Some(&name));
            b.setImage(Some(&img));
        }
        None => b.setTitle(&NSString::from_str("●")),
    }
    b.setToolTip(Some(&name));
}

/// The item for the placement in effect: made when it is the tray, removed when it is not.
pub fn sync(tray: bool) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    ITEM.with(|c| {
        let mut g = c.borrow_mut();
        match (tray, g.is_some()) {
            (true, false) => {
                let item = NSStatusBar::systemStatusBar().statusItemWithLength(-1.0); // NSVariableStatusItemLength
                item.setAutosaveName(Some(&NSString::from_str(concat!(dictation_core::identity_name!(), "-tray"))));
                // SAFETY: init is NSObject's designated initializer.
                let target: Retained<TrayTarget> = unsafe { msg_send![TrayTarget::alloc(mtm), init] };
                if let Some(b) = item.button(mtm) {
                    // SAFETY: the target lives as long as the item (both kept in ITEM).
                    unsafe {
                        b.setTarget(Some(&target));
                        b.setAction(Some(sel!(trayClick:)));
                    }
                }
                let i = Item { item, _target: target, status: Status::Idle, tip: tip_for(Status::Idle) };
                apply(&i, mtm);
                *g = Some(i);
                log("[tray] menu-bar item added");
            }
            (false, true) => {
                if let Some(i) = g.take() {
                    NSStatusBar::systemStatusBar().removeStatusItem(&i.item);
                    log("[tray] menu-bar item removed");
                }
            }
            _ => {}
        }
    });
}

/// The item follows the dictation (nothing when there is no item, or nothing changed).
pub fn set(status: Status) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    ITEM.with(|c| {
        if let Ok(mut g) = c.try_borrow_mut() {
            if let Some(i) = g.as_mut() {
                let tip = tip_for(status);
                if i.status != status || i.tip != tip {
                    i.status = status;
                    i.tip = tip;
                    apply(i, mtm);
                }
            }
        }
    });
}

/// The display name changed: the tooltip says the new one.
pub fn name_changed() {
    let s = ITEM.with(|c| c.try_borrow().ok().and_then(|g| g.as_ref().map(|i| i.status)));
    if let Some(s) = s {
        set(s);
    }
}

/// The point under the item's bottom-left corner, in screen coordinates (where its menu opens).
fn below_item() -> Option<NSPoint> {
    let mtm = MainThreadMarker::new()?;
    ITEM.with(|c| {
        let g = c.try_borrow().ok()?;
        let b = g.as_ref()?.item.button(mtm)?;
        let w = b.window()?;
        let f = w.frame();
        // Under the menu bar, with a gap: on a Mac with a notch the bar is taller than the item, and
        // a menu whose top touches it opens scrolled, its first row (the name) behind a scroll arrow
        // (seen on a notched Mac, 2026-12-03; 8 points below shows it whole).
        let top = w.screen().map(|s| s.visibleFrame()).map(|v| v.origin.y + v.size.height).unwrap_or(f.origin.y);
        Some(NSPoint::new(f.origin.x, f.origin.y.min(top) - 8.0))
    })
}

/// For probes and tests: the item's tooltip (what Accessibility reads) and its status word.
pub fn snapshot() -> Option<(String, &'static str)> {
    ITEM.with(|c| c.try_borrow().ok().and_then(|g| g.as_ref().map(|i| (i.tip.clone(), word(i.status)))))
}

/// For probes: the item's button clicked as AppKit does on a click (its action, no event posted).
pub fn click_for_probe() -> bool {
    let Some(mtm) = MainThreadMarker::new() else { return false };
    let b = ITEM.with(|c| c.try_borrow().ok().and_then(|g| g.as_ref().and_then(|i| i.item.button(mtm))));
    match b {
        Some(b) => {
            // SAFETY: the main thread; a sender of nil is what a click without a source passes.
            unsafe { b.performClick(None) };
            true
        }
        None => false,
    }
}
