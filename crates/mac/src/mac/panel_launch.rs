//! The key-term panel's helper shows its window only once AppKit has finished launching it (item 673).
//!
//! WHY. AppKit ends an app's launch by handling the open-application Apple event it sends itself after
//! `finishLaunching` (`-[NSApplication _handleAEOpenEvent:]`): it restores windows (`_reopenWindowsAsNecessary…`, the
//! "Restoring windows" log line), and its completion block then asks for the app's activation
//! (`_activateUsingEvent:ignoringOtherApps:NO …`) when the app already has a window open (`_appHasOpenNSWindow`), read
//! from AppKit's disassembly on macOS 26. The helper used to show its panel straight after `finishLaunching`, about
//! 0.1 s before that event is handled, so every open made the request. The system usually refuses it, since an
//! accessory app gets no activation unasked; on the installed app it granted it in 3 of 10 live opens on the owner's Mac (item
//! 669's runs, 2026-12-16: `SETFRONT: pid=<helper> … foreground=0` 2 ms after "Restoring windows", WindowServer's
//! `SetFrontProcessWithInfo` on the helper's own connection), and the panel's helper became the front process: the
//! app the person was in lost the front, and validate-live's keys stopped. The helper there runs from the same bundle
//! as the bridge whose pill was just clicked, which may be why the request was granted; a scratch helper with an
//! identity of its own never was (18 of 18 opens).
//!
//! THE FIX. The panel is built at once but shown from NSApplicationDidFinishLaunchingNotification, which AppKit posts
//! after that completion block has run (`_sendFinishLaunchingNotification`, after the reopen): at the moment AppKit
//! decides, the helper has no window open, so it asks for nothing. The panel never saves restorable state
//! (`setRestorable(false)`), so the reopen has nothing to restore and no asynchronous restoration can end later. If the
//! notification never comes, the panel is shown after [`FALLBACK_S`] anyway and the log says so. Cost: the window
//! appears when the launch ends, about 0.1 s later than before.
//!
//! The test hooks: [`state`] (in the probe's `dump`) says how many windows were visible when AppKit finished restoring
//! windows and when it finished launching (both 0 since this fix; 1 before it) and whether the panel was shown after
//! the launch, probe only; `tool/test-keyterm-panel.sh` § 9 checks them, beside the control that shows the panel at once (1 window at
//! both, the cause reproduced). A probe helper made the front process logs `[keyterm-panel] made the front process`.

use super::counters::log;
use std::cell::{Cell, RefCell};

/// How long the panel waits for the launch to finish before it is shown anyway (seconds).
const FALLBACK_S: f64 = 2.0;

/// The panel has been shown: read by the stdin thread, which holds the bridge's lines and the probe's commands until
/// then ([`wait_shown`]), so a command meant for the open panel (a probe's keys sent "at once") reaches its window.
static SHOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

thread_local! {
    static STARTED: Cell<f64> = const { Cell::new(0.0) };
    static FINISHED: Cell<bool> = const { Cell::new(false) };
    static AT_RESTORE: Cell<Option<usize>> = const { Cell::new(None) };
    static AT_FINISH: Cell<Option<usize>> = const { Cell::new(None) };
    static SHOWN_AFTER_LAUNCH: Cell<Option<bool>> = const { Cell::new(None) };
    static SHOWN_MS: Cell<Option<f64>> = const { Cell::new(None) };
    static PENDING: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
}

fn now() -> f64 {
    objc2_core_foundation::CFAbsoluteTimeGetCurrent()
}

/// The app's windows on screen now.
fn visible_windows() -> usize {
    let Some(mtm) = objc2::MainThreadMarker::new() else { return 0 };
    objc2_app_kit::NSApplication::sharedApplication(mtm).windows().iter().filter(|w| w.isVisible()).count()
}

/// Before `finishLaunching`: watch the launch end. The probe also counts the windows on screen as AppKit finishes
/// restoring windows and launching, and logs an activation, which should never come; the live helper does not (each
/// observer and its count measured about 0.1 MB of the helper's footprint, item 673).
pub fn observe(probe: bool) {
    STARTED.set(now());
    super::sys::on_app_note("NSApplicationDidFinishLaunchingNotification", move |_| {
        if probe {
            AT_FINISH.set(Some(visible_windows()));
        }
        FINISHED.set(true);
        show_pending(false);
    });
    if probe {
        super::sys::on_app_note("NSApplicationDidFinishRestoringWindowsNotification", |_| AT_RESTORE.set(Some(visible_windows())));
        super::sys::on_app_note("NSApplicationDidBecomeActiveNotification", |_| log("[keyterm-panel] made the front process (item 673: it should never be)"));
    }
}

/// Runs `show` once the launch has finished (at once if it has), or after [`FALLBACK_S`] if it never does. The probe's
/// control (`DICTATION_KEYTERM_PANEL_TEST_SHOW_EARLY=1` with `DICTATION_KEYTERM_PANEL_PROBE=1`) shows it at once, as
/// before this fix, so the test sees the window AppKit's launch would have found.
pub fn then_show(show: impl FnOnce() + 'static, probe: bool) {
    PENDING.with(|p| *p.borrow_mut() = Some(Box::new(show)));
    if FINISHED.get() || (probe && dictation_core::env::var("DICTATION_KEYTERM_PANEL_TEST_SHOW_EARLY").as_deref() == Ok("1")) {
        return show_pending(false);
    }
    let _ = super::sys::add_timer(FALLBACK_S, 0.0, || show_pending(true));
}

fn show_pending(fallback: bool) {
    let Some(show) = PENDING.with(|p| p.borrow_mut().take()) else { return };
    let ms = (now() - STARTED.get()) * 1000.0;
    SHOWN_AFTER_LAUNCH.set(Some(FINISHED.get()));
    SHOWN_MS.set(Some(ms));
    if fallback {
        log(&format!("[keyterm-panel] the launch did not finish in {FALLBACK_S} s; shown anyway"));
    }
    show();
    SHOWN.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Off the main thread: waits until the panel is shown, at most a little longer than the fallback.
pub fn wait_shown() {
    let t0 = std::time::Instant::now();
    while !SHOWN.load(std::sync::atomic::Ordering::SeqCst) && t0.elapsed().as_secs_f64() < FALLBACK_S + 1.0 {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// The launch as the panel saw it, for the probe's `dump`.
pub fn state() -> serde_json::Value {
    let active = objc2::MainThreadMarker::new().is_some_and(|mtm| objc2_app_kit::NSApplication::sharedApplication(mtm).isActive());
    serde_json::json!({
        "finished": FINISHED.get(), "windows_at_restore": AT_RESTORE.get(), "windows_at_finish": AT_FINISH.get(),
        "shown_after_launch": SHOWN_AFTER_LAUNCH.get(), "shown_ms": SHOWN_MS.get().map(|m| m.round()), "active": active,
    })
}
