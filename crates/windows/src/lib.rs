//! Inkwire's Windows adapters: what the `inkwire` binary needs from Windows, behind the
//! core's ports (WinHTTP for `Http`, DPAPI for `Seal`) or as the shell's own devices (the
//! microphone, the key, the paste, the pill, the Mac's queue). One crate per system (the
//! owner's decision 5.2, 2026-11-28); the resident that drives them lives in the binary
//! (`../inkwire/src/resident.rs`).
//!
//! The pure parts (`text`, `hotkey`, `devices`, `log`, `test_input`, `pill_draw`, `keyterm_panel_model`) build on every host, so their tests run on the
//! Mac; everything that calls Windows is `cfg(windows)`.

#![cfg_attr(not(windows), allow(dead_code))]

pub mod devices;
pub mod hotkey;
pub mod keyterm_panel_model;
pub mod log;
pub mod pill_draw;
pub mod sealing;
pub mod test_input;
pub mod text;

#[cfg(windows)]
pub mod audio;
#[cfg(windows)]
pub mod browser;
#[cfg(windows)]
pub mod deliver;
#[cfg(windows)]
pub mod dpapi;
#[cfg(windows)]
pub mod http;
#[cfg(windows)]
pub mod engine_window; // only with the local-asr feature (the file's own #![cfg])
#[cfg(windows)]
pub mod keyterm_panel;
#[cfg(windows)]
pub mod keys;
#[cfg(windows)]
pub mod pill;
#[cfg(windows)]
pub mod receiver;
#[cfg(windows)]
pub mod tray;
#[cfg(windows)]
pub mod window;
