//! The TigerVNC tier (inkwire.swift): the text goes to the Windows typing receiver of `[delivery] windows_target` (Inkwire
//! for Windows' receiver) as one file, scp'd to a hidden name and renamed into the queue so a
//! half-copied file is never picked up; each step bounded (15 s, BatchMode, keepalives, never a
//! shared ControlMaster). When that fails, typeable ASCII is typed by System Events (osascript,
//! one character per 10 ms, re-checking that TigerVNC is still frontmost) and anything else goes
//! to the clipboard, so a dictation is never dropped.

use super::counters::log;
use super::run::run_process;
use std::time::Duration;

pub const VNC_BUNDLE_ID: &str = "com.tigervnc.tigervnc";
const STEP_TIMEOUT: Duration = Duration::from_secs(15);
const SSH_OPTIONS: [&str; 10] = ["-o", "BatchMode=yes", "-o", "ControlPath=none", "-o", "ConnectTimeout=5", "-o", "ServerAliveInterval=5", "-o", "ServerAliveCountMax=2"];

/// The receiver's ssh target (config.toml `[delivery] windows_target`); None when unset.
pub fn target() -> Option<String> {
    crate::config::windows_target()
}

fn tmp_dir() -> String {
    let d = dictation_core::env::var("TMPDIR").ok().filter(|d| !d.is_empty()).unwrap_or_else(|| "/tmp/".into());
    if d.ends_with('/') { d } else { d + "/" }
}

fn uuid() -> String {
    let b = super::sys::random_bytes(16);
    b.iter().map(|x| format!("{x:02X}")).collect()
}

pub fn send_to_windows_daemon(text: &str) -> bool {
    let Some(target) = target() else {
        log("[type-out] [windows-daemon] no receiver configured (config.toml [delivery] windows_target)");
        return false;
    };
    let queue = crate::config::windows_queue();
    let id = format!("bridge-{}", uuid());
    let local = format!("{}typing-queue-{id}.txt", tmp_dir());
    if let Err(e) = std::fs::write(&local, text) {
        log(&format!("[type-out] [windows-daemon] mac-side write failed: {e}"));
        return false;
    }
    struct Rm(String);
    impl Drop for Rm {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _rm = Rm(local.clone());
    let remote_tmp = format!("{queue}/.{id}.txt.tmp");
    let remote_final = format!("{queue}/{id}.txt");
    let dest = format!("{target}:{remote_tmp}");
    let mut args = vec!["-q"];
    args.extend(SSH_OPTIONS);
    args.extend([local.as_str(), dest.as_str()]);
    let r = run_process("/usr/bin/scp", &args, None, STEP_TIMEOUT, None);
    if !r.ok() {
        log(&format!("[type-out] [windows-daemon] scp {} stderr={}", if r.timed_out { format!("timed out after {}s", STEP_TIMEOUT.as_secs()) } else { format!("exit={}", r.status) }, r.stderr_text()));
        return false;
    }
    let mv = format!("cmd /c move /Y \"{}\" \"{}\"", remote_tmp.replace('/', "\\"), remote_final.replace('/', "\\"));
    let mut args: Vec<&str> = SSH_OPTIONS.to_vec();
    args.extend([target.as_str(), mv.as_str()]);
    let r = run_process("/usr/bin/ssh", &args, None, STEP_TIMEOUT, None);
    if !r.ok() {
        log(&format!("[type-out] [windows-daemon] ssh-rename {} stderr={}", if r.timed_out { format!("timed out after {}s", STEP_TIMEOUT.as_secs()) } else { format!("exit={}", r.status) }, r.stderr_text()));
        return false;
    }
    true
}

/// Types typeable ASCII into TigerVNC through System Events, newlines as Shift+Return; blocking
/// (run it on the delivery thread). False when it timed out or TigerVNC lost the focus.
pub fn type_ascii(text: &str) -> Result<(), String> {
    let escaped = text.replace('\\', "\\\\").replace('"', "\\\"");
    let script = format!(
        r#"set theText to "{escaped}"
tell application "System Events"
    set frontId to bundle identifier of first application process whose frontmost is true
end tell
if frontId is not "{VNC_BUNDLE_ID}" then error "frontmost is " & frontId & ", not TigerVNC -- not typing"
tell application "System Events"
    repeat with i from 1 to count of characters of theText
        set c to character i of theText
        if c is return or c is linefeed then
            key code 36 using {{shift down}}
        else
            keystroke c
        end if
        delay 0.010
    end repeat
end tell"#
    );
    let timeout = Duration::from_secs_f64(10.0 + text.chars().count() as f64 * 0.03);
    let r = run_process("/usr/bin/osascript", &["-e", &script], None, timeout, None);
    if r.ok() {
        Ok(())
    } else if r.timed_out {
        Err(format!("timed out after {}s", timeout.as_secs()))
    } else {
        Err(format!("exit={} {}", r.status, r.stderr_text()))
    }
}
