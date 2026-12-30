//! The log line format, the per-source counters and the heartbeat's idle-cost line (the port of
//! Counters.swift and inkwire.swift's `log`), so doctor.sh, deploy.sh and validate-live read the
//! Rust shell's log exactly as the Swift bridge's.

use super::sys;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// `YYYY-MM-DD HH:MM:SS  message` on stderr (launchd's StandardErrorPath), local time.
pub fn log(msg: &str) {
    use std::io::Write;
    let mut t: libc::time_t = 0;
    let mut parts: libc::tm = unsafe { std::mem::zeroed() };
    let mut buf = [0u8; 32];
    let n = unsafe {
        libc::time(&mut t);
        libc::localtime_r(&t, &mut parts);
        libc::strftime(buf.as_mut_ptr().cast(), buf.len(), c"%Y-%m-%d %H:%M:%S".as_ptr(), &parts)
    };
    let stamp = if n > 0 { std::str::from_utf8(&buf[..n]).unwrap_or("????-??-?? ??:??:??") } else { "????-??-?? ??:??:??" };
    let _ = std::io::stderr().lock().write_all(format!("{stamp}  {msg}\n").as_bytes());
}

#[derive(Clone, Copy, Debug)]
pub enum Counter {
    LogEvent,
    Switch,
    Proc,
    ProcBurst,
    TapOrder,
    Spawn,
    Hotkey,
    /// A settings reload (the settings watch, after its quiet time).
    Settings,
}

const LABELS: [&str; 8] = ["logEvents", "switch", "proc", "procBursts", "taporder", "spawns", "hotkeys", "settings"];

static COUNTS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

pub fn bump(c: Counter) {
    COUNTS[c as usize].fetch_add(1, Ordering::Relaxed);
}

/// Physical footprint, current and lifetime peak, in bytes (proc_pid_rusage).
pub fn footprint(pid: i32) -> Option<(u64, u64)> {
    sys::usage(pid).map(|u| (u.footprint, u.peak_footprint))
}

/// This process's own TASK_VM_INFO (revision 7 and later), as bytes. struct task_vm_info: 93 natural_t.
fn vm_info() -> Option<Vec<u8>> {
    const COUNT: u32 = 93;
    let mut buf = [0u32; COUNT as usize];
    let mut count = COUNT;
    let kr = unsafe { sys::task_info_self(22, buf.as_mut_ptr(), &mut count) };
    if kr != 0 || count <= 248 / 4 {
        return None;
    }
    Some(buf.iter().flat_map(|w| w.to_ne_bytes()).collect())
}

fn u64_at(bytes: &[u8], o: usize) -> u64 {
    u64::from_ne_bytes(bytes[o..o + 8].try_into().unwrap_or_default())
}

/// The graphics and media shares of this process's footprint, from its own ledgers: the graphics ledger at byte 272
/// and media at 240 (offsetof, macOS 26 arm64).
pub fn ledgers() -> Option<(u64, u64)> {
    vm_info().map(|b| (u64_at(&b, 272), u64_at(&b, 240)))
}

/// (reusable, compressed) bytes, at 80 and 120 of the same struct. Reusable: freed pages malloc has given back
/// (MADV_FREE_REUSABLE), resident but not in the footprint. When the system's page scan recounts or compresses them,
/// they enter the footprint although this process allocated nothing.
pub fn reusable_and_compressed() -> Option<(u64, u64)> {
    vm_info().map(|b| (u64_at(&b, 80), u64_at(&b, 120)))
}

/// CPU seconds and wakeups (interrupt + package idle) of this process so far (the probes' phases).
pub fn cpu_and_wakeups() -> Option<(f64, u64)> {
    cost()
}

/// The same, for the heartbeat's per-minute differences.
fn cost() -> Option<(f64, u64)> {
    sys::usage(sys::getpid()).map(|u| (u.cpu_ns as f64 / 1e9, u.interrupt_wakeups + u.idle_wakeups))
}

/// "fp=22.1MB gfx=0.0MB" for a dictation's phase lines.
pub fn footprint_tag() -> String {
    let mb = footprint(sys::getpid()).map(|f| f.0).unwrap_or(0) as f64 / 1_048_576.0;
    let gfx = ledgers().map(|(g, _)| format!(" gfx={:.1}MB", g as f64 / 1_048_576.0)).unwrap_or_default();
    format!("fp={mb:.1}MB{gfx}")
}

/// "22.1MB": footprintTag(bare: true), the right side of a phase line's "before->after".
pub fn footprint_bare() -> String {
    format!("{:.1}MB", footprint(sys::getpid()).map(|f| f.0).unwrap_or(0) as f64 / 1_048_576.0)
}

/// The heartbeat's line: footprint, the last interval's CPU and wakeups, the counters that fired.
#[derive(Default)]
pub struct Heartbeat {
    last: Mutex<Option<(f64, u64)>>,
}

impl Heartbeat {
    pub fn line(&self) -> String {
        let mut parts = vec!["heartbeat".to_string()];
        if let Some((cur, peak)) = footprint(sys::getpid()) {
            parts.push(format!("footprint={}KiB peak={}KiB", cur / 1024, peak / 1024));
        }
        if let Some((g, m)) = ledgers() {
            parts.push(format!("gfx={}KiB media={}KiB", g / 1024, m / 1024));
        }
        if let Some(now) = cost() {
            let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(prev) = *last {
                parts.push(format!("cpu={:.3}s wakeups={}", now.0 - prev.0, now.1.wrapping_sub(prev.1)));
            }
            *last = Some(now);
        }
        let active: Vec<String> = COUNTS.iter().zip(LABELS).filter_map(|(c, l)| {
            let n = c.swap(0, Ordering::Relaxed);
            (n > 0).then(|| format!("{l}={n}"))
        }).collect();
        parts.push(if active.is_empty() { "events=none".into() } else { active.join(" ") });
        parts.join(" ")
    }
}
