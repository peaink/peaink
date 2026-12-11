//! The key feed (item 175, 2026-12-03): keys another program forwards while Secure Event Input
//! blinds every keyboard tap, fed to the snippet matcher as if the snippet tap had seen them.
//!
//! While any app holds Secure Input (Google Chrome kept it for hours after a password fill), no
//! tap sees a key-down, so no snippet expands. A program that reads the keyboard below Secure
//! Input (a Karabiner-Elements rule with `send_user_command`) can send each key as one datagram
//! to `<local state dir>/key-feed.sock`: JSON `{"kc": <virtual keycode>, "shift": bool, "opt":
//! bool}`. A key is fed only while Secure Input is on (otherwise the tap sees it and it would be
//! counted twice) and is never logged; only counts are (`counts`).
//!
//! The forwarding side is armed by `secure_input.rs` through the settings folder's optional
//! `hooks/secure-input` program (`armed` / `disarmed`), so nothing is forwarded while no hold
//! needs it. Without such a program nothing ever arrives here and the socket costs one idle thread.

use super::counters::log;
use super::tap::TapThread;
use std::os::unix::net::UnixDatagram;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

static FED: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);

const SHIFT: u64 = 0x0002_0000; // kCGEventFlagMaskShift
const ALTERNATE: u64 = 0x0008_0000; // kCGEventFlagMaskAlternate
/// Keys less than this apart are one burst, logged as one line when it ends.
const BURST_GAP: std::time::Duration = std::time::Duration::from_secs(2);

pub fn socket_path() -> PathBuf {
    crate::config::get().local_state_dir().join("key-feed.sock")
}

/// Keys fed and keys refused (Secure Input off) since the last call; both reset.
pub fn counts() -> (u64, u64) {
    (FED.swap(0, Ordering::Relaxed), REFUSED.swap(0, Ordering::Relaxed))
}

/// One datagram's key: (virtual keycode, CGEvent flags). None: not a key.
pub fn parse(datagram: &[u8]) -> Option<(u16, u64)> {
    let v: serde_json::Value = serde_json::from_slice(datagram).ok()?;
    let kc = u16::try_from(v.get("kc")?.as_u64()?).ok().filter(|k| *k < 128)?;
    let on = |k: &str| v.get(k).and_then(serde_json::Value::as_bool).unwrap_or(false);
    Some((kc, if on("shift") { SHIFT } else { 0 } | if on("opt") { ALTERNATE } else { 0 }))
}

/// Binds the socket (owner-only) and starts its thread. `taps`: the taps' thread, where the matcher
/// lives; without taps (a scratch copy), keys are matched on the feed's own thread.
pub fn start(taps: Option<Arc<TapThread>>) {
    let path = socket_path();
    let _ = std::fs::remove_file(&path);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let sock = match UnixDatagram::bind(&path) {
        Ok(s) => s,
        Err(e) => return log(&format!("[snippet] key feed: could not bind {}: {e}", path.display())),
    };
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    let shown = path.display().to_string();
    let spawned = std::thread::Builder::new().name("inkwire-key-feed".into()).spawn(move || {
        let mut buf = [0u8; 512];
        // One line per burst (keys less than 2 s apart), counts only: which link failed is then readable
        // from the log alone (2026-12-04: "$auq did not expand" could not be traced to Karabiner or the matcher).
        // The 2 s timeout is set only while a burst is open: with no key pending the thread blocks with
        // none, so an idle feed never wakes. A timeout set for good woke it every 2 s, 30 of the idle bridge's
        // 34 wakeups a minute in the heartbeat from 2026-12-04 to 12-07.
        let (mut burst, mut refused_burst) = (0u32, 0u32);
        loop {
            let open = burst + refused_burst > 0;
            let n = match sock.recv(&mut buf) {
                Ok(n) => n,
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                    if open {
                        let front = objc2_app_kit::NSWorkspace::sharedWorkspace().frontmostApplication().and_then(|a| a.bundleIdentifier()).map(|b| b.to_string()).unwrap_or_else(|| "?".into());
                        log(&format!("[snippet] key feed: a burst of {burst} keys fed, {refused_burst} refused (Secure Input off), front={front}"));
                        (burst, refused_burst) = (0, 0);
                    }
                    let _ = sock.set_read_timeout(None);
                    continue;
                }
                Err(_) => break,
            };
            if !open {
                let _ = sock.set_read_timeout(Some(BURST_GAP));
            }
            let Some((kc, flags)) = parse(&buf[..n]) else { continue };
            if !super::secure_input::is_on() {
                REFUSED.fetch_add(1, Ordering::Relaxed);
                refused_burst += 1;
                continue;
            }
            FED.fetch_add(1, Ordering::Relaxed);
            burst += 1;
            match &taps {
                Some(t) => t.run(move || super::snippets_live::on_tap_event(0, kc, flags, false, false)),
                None => super::snippets_live::on_tap_event(0, kc, flags, false, false),
            }
        }
    });
    match spawned {
        Ok(_) => log(&format!("[snippet] key feed listening on {shown} (keys are taken only while Secure Input is on)")),
        Err(e) => log(&format!("[snippet] key feed: no thread: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn datagrams_parse_to_a_keycode_and_flags() {
        assert_eq!(parse(br#"{"kc":21,"shift":true}"#), Some((21, SHIFT)));
        assert_eq!(parse(br#"{"kc":0}"#), Some((0, 0)));
        assert_eq!(parse(br#"{"kc":12,"opt":true,"shift":true}"#), Some((12, SHIFT | ALTERNATE)));
        assert_eq!(parse(br#"{"kc":300}"#), None);
        assert_eq!(parse(br#"{"key":"a"}"#), None);
        assert_eq!(parse(b"hello"), None);
    }
}
