//! Where a dictation's text goes, decided when it arrives (inkwire.swift and ChatGPTDictation.swift
//! routeGPTText): the TigerVNC viewer in front → the Windows typing daemon (fallbacks: typed
//! ASCII, then the clipboard); the Synergy pointer on the sway host (config.toml `[delivery]`) → sway through wtype over ssh; else
//! the Mac takeover (voice.rs). The VNC and sway sends block on the network, so they run on worker
//! threads; sway's on one shared serial thread, so a snippet and a dictation never interleave.

use super::counters::log;
use super::{pasteboard, run, voice, vnc};
use crate::text;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// `--probe-dictation`'s dry delivery file: set only by that probe.
pub static DRY: OnceLock<std::path::PathBuf> = OnceLock::new();

const VNC_BUNDLE: &str = "com.tigervnc.tigervnc";
/// The key that ended the dictation finishes crossing Synergy and waynergy first.
const SWAY_SETTLE_S: f64 = 0.35;

pub fn vnc_frontmost() -> bool {
    objc2_app_kit::NSWorkspace::sharedWorkspace().frontmostApplication().and_then(|a| a.bundleIdentifier()).is_some_and(|b| b.to_string() == VNC_BUNDLE)
}

/// "vnc", "sway" or "pasteboard", now.
pub fn now() -> &'static str {
    if vnc_frontmost() {
        "vnc"
    } else if super::tap::POINTER_REMOTE.load(std::sync::atomic::Ordering::Relaxed) && crate::config::sway_host().is_some() {
        "sway"
    } else {
        "pasteboard"
    }
}

fn newline_chord() -> &'static str {
    if dictation_core::env::var("DICTATION_SWAY_NEWLINE").as_deref() == Ok("return") { "wtype -k Return" } else { "wtype -M shift -k Return -m shift" }
}

/// The remote script that types stdin into sway's focused window line by line (sendToSwayViaWtype):
/// the text never becomes an argument; Return (voice-send) only after every line typed cleanly.
pub fn sway_script(send_return: bool) -> String {
    // The session's own folder and display (the login user's), not one machine's numbers.
    let mut s = String::from("export XDG_RUNTIME_DIR=\"${XDG_RUNTIME_DIR:-/run/user/$(id -u)}\" WAYLAND_DISPLAY=\"${WAYLAND_DISPLAY:-wayland-1}\"\n");
    s += &format!(
        "rc=0\nfirst=1\nwhile IFS= read -r line || [ -n \"$line\" ]; do\n  if [ \"$first\" -eq 0 ]; then {} || rc=$?; fi\n  first=0\n  if [ -n \"$line\" ]; then printf '%s' \"$line\" | wtype - || rc=$?; fi\ndone\n",
        newline_chord()
    );
    if send_return {
        s += "if [ \"$rc\" -eq 0 ]; then sleep 0.12; wtype -k Return || rc=$?; fi\n";
    }
    s += "exit \"$rc\"";
    s
}

/// Types `text` into the sway session of `[delivery] sway_host` over ssh, bounded; blocks (never
/// call on main). False when no host is configured.
pub fn send_to_sway(text: &str, send_return: bool) -> bool {
    if text.is_empty() && !send_return {
        return false;
    }
    let budget = 20.0 + text.chars().count() as f64 * 0.02;
    let Some(target) = crate::config::sway_host() else {
        log("[type-out] [sway] no sway host configured (config.toml [delivery] sway_host)");
        return false;
    };
    let script = sway_script(send_return);
    let r = run::run_process("/usr/bin/ssh", &["-o", "ConnectTimeout=10", "-o", "BatchMode=yes", "-o", "ServerAliveInterval=5", &target, &script], Some(text.as_bytes()), Duration::from_secs_f64(budget), None);
    if !r.ok() {
        log(&format!("[type-out] [sway] exit={} timedOut={} budget={}s stderr={}", r.status, r.timed_out, budget as i64, r.stderr_text().trim()));
        return false;
    }
    true
}

type Work = Box<dyn FnOnce() + Send>;

/// The one serial thread every sway delivery runs on.
pub fn sway_queue() -> &'static Mutex<Sender<Work>> {
    static Q: OnceLock<Mutex<Sender<Work>>> = OnceLock::new();
    Q.get_or_init(|| {
        let (tx, rx) = channel::<Work>();
        let _ = std::thread::Builder::new().name("inkwire-sway".into()).spawn(move || {
            for w in rx {
                w();
            }
        });
        Mutex::new(tx)
    })
}

fn schedule_sway(text: String, row: String, send_return: bool) {
    log(&format!("[sway] delivering in {SWAY_SETTLE_S:.2}s id={row} len={}", text.chars().count()));
    super::sys::add_timer_on_main(SWAY_SETTLE_S, move || {
        let (text, row) = (text.clone(), row.clone());
        if let Ok(q) = sway_queue().lock() {
            let _ = q.send(Box::new(move || {
                if send_to_sway(&text, send_return) {
                    log(&format!("[sway] delivery OK id={row} len={} return={send_return}", text.chars().count()));
                } else {
                    log(&format!("[sway] delivery FAILED id={row} -- falling back to pasteboard"));
                    super::sys::on_main(move || pasteboard::set_string(&pasteboard::open(None), &text));
                }
            }));
        }
    });
}

/// Types or pastes the final text on `route` (main thread).
pub fn deliver(text: &str, id: &str, route: &str, send_return: bool, at: voice::At) {
    let len = text.chars().count();
    // `--probe-dictation` only: the text goes to a file, nothing is typed or pasted anywhere.
    if let Some(f) = DRY.get() {
        let line = serde_json::json!({"id": id, "route": route, "return": send_return, "text": text}).to_string() + "\n";
        let _ = std::fs::OpenOptions::new().create(true).append(true).open(f).and_then(|mut h| std::io::Write::write_all(&mut h, line.as_bytes()));
        drop(at);
        return log(&format!("[gpt-dictate] id={id} delivered DRY (probe) via {route} len={len} return={send_return} {}", super::counters::footprint_tag()));
    }
    // A key-term panel opened during the recording (item 644) is gone before anything is pasted.
    let _ = super::keyterm_panel::hide_before_delivery();
    match route {
        "vnc" => {
            let (text, id) = (text.to_string(), id.to_string());
            let _ = std::thread::Builder::new().name("inkwire-vnc".into()).spawn(move || {
                if text.is_empty() {
                    log(&format!("[gpt-dictate] id={id}: voice-send left nothing to type on the VNC route"));
                } else if vnc::send_to_windows_daemon(&text) {
                    log(&format!("[gpt-dictate] id={id}: sent {} chars to the Windows typing daemon", text.chars().count()));
                } else if text::VncFallback::for_text(&text) == text::VncFallback::Osascript {
                    let _ = vnc::type_ascii(&text);
                    log(&format!("[gpt-dictate] id={id}: daemon down; ASCII fallback dispatched"));
                } else {
                    super::sys::on_main(move || pasteboard::set_string(&pasteboard::open(None), &text));
                    log(&format!("[gpt-dictate] id={id}: daemon unreachable for non-ASCII; left on the pasteboard"));
                }
            });
        }
        "sway" => schedule_sway(text.to_string(), id.to_string(), send_return),
        _ => voice::schedule_takeover(text, id, send_return, at),
    }
    let used = text.to_string();
    let _ = std::thread::Builder::new().name("inkwire-keyterm-hits".into()).spawn(move || crate::keyterms::record_hits(&used));
    log(&format!("[gpt-dictate] id={id} delivered via {route} len={len} return={send_return} {}", super::counters::footprint_tag()));
}

#[cfg(test)]
mod tests {
    #[test]
    fn sway_script_matches_the_swift() {
        let s = super::sway_script(true);
        assert!(s.starts_with("export XDG_RUNTIME_DIR=\"${XDG_RUNTIME_DIR:-/run/user/$(id -u)}\" WAYLAND_DISPLAY=\"${WAYLAND_DISPLAY:-wayland-1}\"\nrc=0\nfirst=1\n"));
        assert!(s.contains("if [ \"$first\" -eq 0 ]; then wtype -M shift -k Return -m shift || rc=$?; fi\n"));
        assert!(s.ends_with("if [ \"$rc\" -eq 0 ]; then sleep 0.12; wtype -k Return || rc=$?; fi\nexit \"$rc\""));
    }
}
