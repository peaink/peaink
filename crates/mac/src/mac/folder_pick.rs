//! The pill menu's "Settings folder…" (dictation-core folders): the system's folder picker, shown by a
//! single-use process of this binary (`dictation --pick-folder [START]`), as the menus are
//! (menu_helper.rs), so what AppKit keeps after an open panel has been on screen is never the
//! bridge's. The helper prints the chosen folder (nothing when cancelled); the bridge stores it as
//! the app's setting and exits 75, and launchd's KeepAlive starts it again on the new folder (the
//! settings folder is read once, at start).
use super::counters::log;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSModalResponseOK, NSOpenPanel};
use objc2_foundation::{NSString, NSURL};
use std::time::Duration;

/// A picker left open longer than this is closed with its helper.
const HELPER_TIMEOUT_S: u64 = 900;

/// `dictation --pick-folder [START]`: an open panel for folders, starting in START; the chosen
/// folder's path on stdout. Exit 0 (chosen or cancelled), 70 off the main thread.
pub fn run_helper(start: Option<&str>) -> i32 {
    let Some(mtm) = MainThreadMarker::new() else { return 70 };
    let app = NSApplication::sharedApplication(mtm);
    // An accessory app: a panel in front without a Dock icon or a menu bar of its own.
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setCanChooseFiles(false);
    panel.setCanChooseDirectories(true);
    panel.setCanCreateDirectories(true);
    panel.setAllowsMultipleSelection(false);
    panel.setPrompt(Some(&NSString::from_str("Use This Folder")));
    panel.setMessage(Some(&NSString::from_str(&format!("Choose {}'s settings folder: a git clone of your settings or a folder in your cloud drive", dictation_core::brand::DISPLAY_NAME))));
    if let Some(s) = start.filter(|s| std::path::Path::new(s).is_dir()) {
        panel.setDirectoryURL(Some(&NSURL::fileURLWithPath(&NSString::from_str(s))));
    }
    if panel.runModal() == NSModalResponseOK {
        if let Some(p) = panel.URL().and_then(|u| u.path()) {
            println!("{p}");
        }
    }
    0
}

/// The menu pick: the picker in its helper (a thread waits for it), then the setting, then a restart.
pub fn choose() {
    let Ok(exe) = std::env::current_exe() else { return log("[settings] folder picker: no path to this binary") };
    let cfg = crate::config::get();
    let home = crate::config::home(); // only to store the chosen folder as ~/… (folders::set)
    let (start, state) = (cfg.config_dir.display().to_string(), cfg.state_dir.clone());
    let _ = std::thread::Builder::new().name("inkwire-folder-pick".into()).spawn(move || {
        let r = super::run::run_process(&exe.display().to_string(), &["--pick-folder", &start], None, Duration::from_secs(HELPER_TIMEOUT_S), None);
        if !r.ok() {
            return log(&format!("[settings] folder picker failed (exit {}{})", r.status, if r.timed_out { ", timed out" } else { "" }));
        }
        let picked = String::from_utf8_lossy(&r.stdout).trim().to_string();
        if picked.is_empty() || picked == start {
            return;
        }
        match dictation_core::folders::set(&state, std::path::Path::new(&picked), &home) {
            Ok(stored) => {
                log(&format!("[settings] folder set to {stored} from the menu: exiting 75; launchd starts the bridge again on it"));
                std::process::exit(75);
            }
            Err(e) => log(&format!("[settings] *** folder not changed: {e} ***")),
        }
    });
}
