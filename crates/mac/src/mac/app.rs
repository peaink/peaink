//! The main thread's app event loop (Hotkeys.swift parkMainRunLoop): `NSApplication.run()` with
//! the activation policy `prohibited` (no Dock icon, no menu bar), because Carbon hotkeys and the
//! pill's AppKit work are dispatched only by an app event loop, never by a bare CFRunLoopRun. App
//! Nap is held off with one activity, as the Swift bridge does.

use objc2::rc::Retained;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};

pub fn park_main_thread() -> ! {
    let Some(mtm) = MainThreadMarker::new() else {
        super::counters::log("[app] park_main_thread called off the main thread");
        std::process::exit(70);
    };
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    let reason = NSString::from_str(concat!(dictation_core::brand_display_name!(), ": keyboard taps and hotkeys must not be napped"));
    let activity: Retained<_> = NSProcessInfo::processInfo().beginActivityWithOptions_reason(NSActivityOptions::UserInitiatedAllowingIdleSystemSleep, &reason);
    std::mem::forget(activity);
    app.run();
    std::process::exit(0)
}
