//! Small desktop services: cues, notifications, opening a page, the session's environment, the
//! single-instance lock and the process name.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// The freedesktop sound theme's cues, played by PipeWire's `pw-play` (a process for the length
/// of the sound, as the Python client did: `message` at the start, `bell` at the stop,
/// `dialog-error` on a failure). Quiet when `quiet` is set.
pub fn sound(name: &str, quiet: bool) {
    if quiet {
        return;
    }
    let f = PathBuf::from(format!("/usr/share/sounds/freedesktop/stereo/{name}.oga"));
    if f.exists() {
        let child = std::process::Command::new("pw-play").args(["--volume", "0.6"]).arg(&f).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
        // Reap it from a thread, so no zombie is left; pw-play ends with the sound.
        if let Ok(mut c) = child {
            std::thread::spawn(move || {
                let _ = c.wait();
            });
        }
    }
}

/// A desktop notification over D-Bus (org.freedesktop.Notifications), critical urgency.
pub fn notify(app: &str, summary: &str, body: &str) -> Result<(), String> {
    let mut conn = crate::dbus::Conn::session()?;
    let mut hints: HashMap<&str, zbus::Variant> = HashMap::new();
    hints.insert("urgency", zbus::Variant::U8(2));
    conn.call("org.freedesktop.Notifications", "/org/freedesktop/Notifications", "org.freedesktop.Notifications", "Notify", &(app, 0u32, "audio-input-microphone", summary, body, Vec::<&str>::new(), hints, -1i32))
        .map(|_| ())
}

/// Open a page or file in the person's default program (`xdg-open`).
pub struct XdgOpen;

impl dictation_core::chatgpt::browser::OpenUrl for XdgOpen {
    fn open(&self, url: &str) -> Result<(), String> {
        let mut c = std::process::Command::new("xdg-open").arg(url).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().map_err(|e| format!("xdg-open: {e}"))?;
        std::thread::spawn(move || {
            let _ = c.wait();
        });
        Ok(())
    }
}

/// Fill in the desktop-session variables a launcher may have dropped (the Python client's
/// `session_env`): `sudo` resets the environment, so a resident started over ssh had no
/// `XDG_RUNTIME_DIR`, and pw-record failed with "pw_context_connect() failed: Host is down"
/// (2026-11-25). Only what is missing, and only from this user's own runtime directory.
pub fn session_env(run_root: &Path) -> Vec<&'static str> {
    use std::os::unix::fs::MetadataExt;
    let uid = unsafe { libc::getuid() };
    let run = run_root.join(uid.to_string());
    let ours = std::fs::metadata(&run).map(|m| m.is_dir() && m.uid() == uid).unwrap_or(false);
    let mut filled = Vec::new();
    if !ours {
        return filled;
    }
    if dictation_core::env::var_os("XDG_RUNTIME_DIR").is_none_or(|v| v.is_empty()) {
        std::env::set_var("XDG_RUNTIME_DIR", &run);
        filled.push("XDG_RUNTIME_DIR");
    }
    if dictation_core::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none_or(|v| v.is_empty()) && run.join("bus").exists() {
        std::env::set_var("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}", run.join("bus").display()));
        filled.push("DBUS_SESSION_BUS_ADDRESS");
    }
    filled
}

/// The single-instance lock: held while the returned file is open. None if another holds it.
pub fn try_lock(path: &Path) -> std::io::Result<Option<std::fs::File>> {
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).mode(0o600).open(path)?;
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

/// Name the process in `ps` and `top` (PR_SET_NAME, 15 bytes).
pub fn set_process_name(name: &str) {
    let mut b = [0u8; 16];
    for (i, c) in name.bytes().take(15).enumerate() {
        b[i] = c;
    }
    unsafe { libc::prctl(libc::PR_SET_NAME, b.as_ptr()) };
}

/// This process's resident memory and context switches (`/proc/self/status`), for the log.
pub fn self_counters() -> String {
    let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let get = |k: &str| s.lines().find(|l| l.starts_with(k)).and_then(|l| l.split_whitespace().nth(1)).unwrap_or("?").to_string();
    format!("rss={}kB hwm={}kB ctxsw={}+{}", get("VmRSS:"), get("VmHWM:"), get("voluntary_ctxt_switches:"), get("nonvoluntary_ctxt_switches:"))
}
