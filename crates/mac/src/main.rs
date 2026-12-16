//! inkwire-mac: the Mac shell of Inkwire in Rust (phase 2 of the one-Rust-codebase study,
//! the one-Rust-codebase study of 2026-11-28, § 5),
//! grown from the phase-0 spike. It replaces the Swift bridge (inkwire/Sources/inkwire) at
//! phase 3's cutover and is not installed before it. The black-box suites in inkwire/tool run
//! against it with DICTATION_BIN (crates/mac/tool/gate.sh runs them).
//!
//! The modules at this level are platform-free (their unit tests run anywhere); `mac/` is the
//! macOS code.

mod config;
mod cue_settings;
mod early_keys;
mod hotkeys;
mod keyterms;
mod modes;
mod option_tap;
mod pill_model;
mod recognizer;
mod pointer;
use dictation_core::polish;
// Moved to dictation-core on 2026-12-08 (the Linux speech endpoint scrubs the thank-you too); the names stay.
use dictation_core::{unicode_props, voice_send};
mod snippet_source;
mod snippets;
mod spelling_tools;
mod sway;
mod text;

#[cfg(target_os = "macos")]
mod mac;

fn main() {
    // First, before any thread: libmalloc's space-efficient mode, by one re-exec (mac/malloc_mode.rs).
    #[cfg(target_os = "macos")]
    mac::malloc_mode::ensure();
    #[cfg(target_os = "macos")]
    std::process::exit(mac::run(std::env::args().collect()));
    #[cfg(not(target_os = "macos"))]
    {
        eprintln!("{} (the Mac build) runs on macOS only", dictation_core::brand::identity::NAME);
        std::process::exit(69);
    }
}
