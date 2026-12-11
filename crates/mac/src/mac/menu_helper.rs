//! The pill's menus, shown by a single-use process of this binary (`dictation --menu-helper`), so
//! that what AppKit keeps after a menu has been on screen is never the bridge's.
//!
//! WHY (2026-11-29, 6.2.0's first hour): one pick from the pill's template menu put 8 MB on the
//! bridge for good (the heartbeat went from 15.1 to 23.4 MB, peak 26.9, and stayed at 21.3-23.5
//! MB); on a scratch pill three popups of the same menu left +8.1, +4.1 and +2.1 MB, none of it
//! returned in the next minute, while the menu built and laid out without being shown costs
//! 0.4 MB. What stays is AppKit's (the menu's windows, their layers and drawing caches), not ours,
//! so the cure is the clipboard keeper's: the work that costs memory runs in a process that exits.
//!
//! The bridge builds the menu as before (pill.rs), [`describe`]s it as JSON (titles, the
//! representedObject each item carries, state, enabled, separators, section headers, key
//! equivalents, tool tips, submenus) and starts the helper with that and the screen point; the
//! helper rebuilds it, pops it up, and prints the picked item's representedObject (or nothing)
//! on stdout. The bridge acts on it on the main thread exactly as a pick in its own menu. A
//! helper that cannot start, or answers nothing usable, leaves the click doing nothing but a log
//! line; it never falls back to an in-process menu (that would bring the 8 MB back).
use super::counters::log;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, sel, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSControlStateValueOff, NSControlStateValueOn, NSEventModifierFlags, NSMenu, NSMenuItem};
use objc2_foundation::{NSObject, NSObjectProtocol, NSPoint, NSString};
use std::cell::RefCell;
use std::io::{Read, Write};
use std::time::Duration;

/// A menu left open longer than this is closed with its helper (nobody is looking at it).
const HELPER_TIMEOUT_S: u64 = 300;

/// The menu as the helper rebuilds it.
pub fn describe(menu: &NSMenu) -> serde_json::Value {
    let items: Vec<serde_json::Value> = menu
        .itemArray()
        .iter()
        .map(|i| {
            if i.isSeparatorItem() {
                return serde_json::json!({"sep": true});
            }
            let what = i.representedObject().and_then(|o| o.downcast::<NSString>().ok()).map(|s| s.to_string());
            let header: bool = i.respondsToSelector(sel!(isSectionHeader)) && unsafe { msg_send![&*i, isSectionHeader] };
            serde_json::json!({
                "title": i.title().to_string(),
                "what": what,
                "on": i.state() == NSControlStateValueOn,
                "enabled": i.isEnabled(),
                "header": header,
                "key": i.keyEquivalent().to_string(),
                "mods": i.keyEquivalentModifierMask().0,
                "tip": i.toolTip().map(|t| t.to_string()),
                "sub": i.submenu().map(|s| describe(&s)),
            })
        })
        .collect();
    serde_json::Value::Array(items)
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "InkwireMenuHelperTarget"]
    struct HelperTarget;

    impl HelperTarget {
        #[unsafe(method(menuPick:))]
        fn menu_pick(&self, item: &NSMenuItem) {
            let what = item.representedObject().and_then(|o| o.downcast::<NSString>().ok()).map(|s| s.to_string());
            PICKED.with(|p| *p.borrow_mut() = what);
        }
    }

    unsafe impl NSObjectProtocol for HelperTarget {}
);

thread_local! {
    static PICKED: RefCell<Option<String>> = const { RefCell::new(None) };
}

fn build(items: &[serde_json::Value], target: &HelperTarget, mtm: MainThreadMarker) -> Retained<NSMenu> {
    let menu = NSMenu::new(mtm);
    menu.setAutoenablesItems(false);
    for v in items {
        if v["sep"].as_bool() == Some(true) {
            menu.addItem(&NSMenuItem::separatorItem(mtm));
            continue;
        }
        let title = NSString::from_str(v["title"].as_str().unwrap_or(""));
        if v["header"].as_bool() == Some(true) {
            let cls = objc2::runtime::AnyClass::get(c"NSMenuItem").filter(|c| c.responds_to(sel!(sectionHeaderWithTitle:)));
            // SAFETY: a class method returning an NSMenuItem, checked above.
            if let Some(i) = cls.and_then(|c| unsafe { msg_send![c, sectionHeaderWithTitle: &*title] }).map(|i: Retained<NSMenuItem>| i) {
                menu.addItem(&i);
                continue;
            }
        }
        let what = v["what"].as_str();
        let key = NSString::from_str(v["key"].as_str().unwrap_or(""));
        // SAFETY: the designated initializer; the action is HelperTarget's menuPick:.
        let i = unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(mtm), &title, what.map(|_| sel!(menuPick:)), &key) };
        i.setKeyEquivalentModifierMask(NSEventModifierFlags(v["mods"].as_u64().unwrap_or(0) as usize));
        if let Some(w) = what {
            let s = NSString::from_str(w);
            // SAFETY: the target lives until the process exits; the object is an NSString.
            unsafe {
                i.setTarget(Some(target));
                i.setRepresentedObject(Some(&s as &AnyObject));
            }
        }
        i.setEnabled(v["enabled"].as_bool().unwrap_or(false));
        i.setState(if v["on"].as_bool() == Some(true) { NSControlStateValueOn } else { NSControlStateValueOff });
        if let Some(t) = v["tip"].as_str() {
            i.setToolTip(Some(&NSString::from_str(t)));
        }
        if let Some(sub) = v["sub"].as_array() {
            i.setSubmenu(Some(&build(sub, target, mtm)));
        }
        menu.addItem(&i);
    }
    menu
}

/// `dictation --menu-helper`: one menu ({"x", "y" in screen points, "items", "cancel_after_s"} on stdin) popped up at
/// the point; the pick's representedObject on stdout, nothing when dismissed. Exit 0, or 65 for
/// unreadable input.
pub fn run_helper() -> i32 {
    let Some(mtm) = MainThreadMarker::new() else { return 70 };
    let mut input = String::new();
    let _ = std::io::stdin().read_to_string(&mut input);
    let Ok(spec) = serde_json::from_str::<serde_json::Value>(&input) else { return 65 };
    let (Some(x), Some(y), Some(items)) = (spec["x"].as_f64(), spec["y"].as_f64(), spec["items"].as_array()) else { return 65 };
    // NSApp first: an item's action is sent through it (performActionForItemAtIndex: too).
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    if let Some(want) = spec["pick"].as_str() {
        // The probes' pick: the item carrying `want` performs its action as a click would (its
        // target and action are what is tested), and the pick is printed; nothing is shown.
        let target: Retained<HelperTarget> = unsafe { msg_send![HelperTarget::alloc(mtm), init] };
        let menu = build(items, &target, mtm);
        let at = menu.itemArray().iter().position(|i| i.representedObject().and_then(|o| o.downcast::<NSString>().ok()).is_some_and(|s| s.to_string() == want));
        if let Some(at) = at {
            menu.performActionForItemAtIndex(at as isize);
        }
        print!("{}", PICKED.with(|p| p.borrow_mut().take()).unwrap_or_default());
        return 0;
    }
    if spec["dry"].as_bool() == Some(true) {
        // The probes' round trip: the rebuilt menu described back, never shown.
        let target: Retained<HelperTarget> = unsafe { msg_send![HelperTarget::alloc(mtm), init] };
        println!("{}", describe(&build(items, &target, mtm)));
        return 0;
    }
    app.finishLaunching();
    let target: Retained<HelperTarget> = unsafe { msg_send![HelperTarget::alloc(mtm), init] };
    let menu = build(items, &target, mtm);
    // The probes only: the menu closes itself (nothing is clicked or typed to close it).
    let m2 = menu.clone();
    let _t = spec["cancel_after_s"].as_f64().map(|s| super::sys::add_timer(s, 0.0, move || m2.cancelTracking()));
    menu.popUpMenuPositioningItem_atLocation_inView(None, NSPoint::new(x, y), None);
    if let Some(w) = PICKED.with(|p| p.borrow_mut().take()) {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(w.as_bytes());
        let _ = out.flush();
    }
    0
}

/// Shows `menu` at the screen point through the helper; `done(what)` on the main thread with the
/// pick. Returns at once (the helper runs on a thread of its own).
pub fn show(menu: &NSMenu, at_screen: NSPoint, cancel_after_s: Option<f64>, done: fn(&str)) {
    let spec = serde_json::json!({"x": at_screen.x, "y": at_screen.y, "items": describe(menu), "cancel_after_s": cancel_after_s}).to_string();
    let Ok(exe) = std::env::current_exe() else { return log("[gpt-pill] menu helper: no path to this binary") };
    let _ = std::thread::Builder::new().name("inkwire-menu".into()).spawn(move || {
        let exe = exe.display().to_string();
        let r = super::run::run_process(&exe, &["--menu-helper"], Some(spec.as_bytes()), Duration::from_secs(HELPER_TIMEOUT_S), None);
        if !r.ok() {
            return log(&format!("[gpt-pill] menu helper failed (exit {}{}): {}", r.status, if r.timed_out { ", timed out" } else { "" }, r.stderr_text().lines().last().unwrap_or("")));
        }
        let what = String::from_utf8_lossy(&r.stdout).trim().to_string();
        if !what.is_empty() {
            super::sys::on_main(move || done(&what));
        }
    });
}

/// The probes: whether the helper rebuilds `menu` exactly (its description round-trips, the
/// helper run with "dry") and hands a pick back (run with "pick"); nothing is shown.
pub fn roundtrip(menu: &NSMenu) -> bool {
    let want = describe(menu);
    let spec = serde_json::json!({"x": 0.0, "y": 0.0, "items": want, "dry": true}).to_string();
    let Ok(exe) = std::env::current_exe() else { return false };
    let r = super::run::run_process(&exe.display().to_string(), &["--menu-helper"], Some(spec.as_bytes()), Duration::from_secs(20), None);
    if !(r.ok() && serde_json::from_slice::<serde_json::Value>(&r.stdout).ok().as_ref() == Some(&want)) {
        return false;
    }
    // And a pick comes back: the first enabled item with an action, picked in the helper.
    let Some(first) = want.as_array().and_then(|a| a.iter().find(|v| v["enabled"].as_bool() == Some(true) && v["what"].is_string())).and_then(|v| v["what"].as_str()) else { return true };
    let spec = serde_json::json!({"x": 0.0, "y": 0.0, "items": want, "pick": first}).to_string();
    let r = super::run::run_process(&exe.display().to_string(), &["--menu-helper"], Some(spec.as_bytes()), Duration::from_secs(20), None);
    r.ok() && r.stdout == first.as_bytes()
}
