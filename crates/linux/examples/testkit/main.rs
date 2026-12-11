//! Test tools for the Linux build, run inside a scratch Linux machine by `linux/test/e2e.sh`
//! (never on a person's seat). One binary, seven commands:
//!
//!   testkit serve --port P --log FILE      a fake speech endpoint (API 2) and a fake ChatGPT
//!                                          (OAuth authorize with PKCE, token, transcribe)
//!   testkit paste-target --class C --out F an X11 window that takes the focus and appends what
//!                                          a Ctrl+V or Ctrl+Shift+V pastes into it to F
//!   testkit keyboard [--bus N --vendor V --product P --name S --keys C,C]
//!                                          a uinput keyboard (or another device: a device profile's
//!                                          after the hwdb remap); reads "tap CODE", "double CODE
//!                                          [HOLD_MS GAP_MS]", "press CODE", "release CODE",
//!                                          "sleep MS" lines from stdin
//!   testkit clear-selection [--name SEL]  leave CLIPBOARD (or SEL) with no owner: empty
//!   testkit tone --out F --seconds S [--db D]  a 16 kHz mono WAV of a 300 Hz tone at D dBFS
//!   testkit shot --out F.png [--crop X,Y,W,H] [--scale N]  the X screen (the scratch session's) as a PNG
//!   testkit sni-watcher --out F [--icon F.png]  a tray stand-in (item 184): the StatusNotifierWatcher, each item
//!                                          that registers logged to F, its 32-pixel icon kept as a PNG
//!
//! The fake endpoint's behaviour is set by files beside its log: `api` (the api number /info
//! reports), `fail-transcribe` and `fail-polish` (an HTTP status to answer instead), `text`
//! (the transcript). Every request is logged as one JSON line (method, path, status, sizes;
//! the Authorization header's last 4 characters).


#[cfg(target_os = "linux")]
include!("linux.rs");

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("testkit runs on Linux");
}
