//! Finding a process by its executable file name, and its start time, in-process (the port of
//! ProcessTable.swift): `proc_listallpids` plus one short-info call per pid. A name that fills
//! the 15-byte short name is re-checked against the kernel's 16-byte name, and one that fills
//! that too against `proc_pidpath`'s file name, so a long name is never taken for its prefix.
//! Start times come from `sysctl(KERN_PROC_PID)`, which answers for every user's processes
//! (PROC_PIDTBSDINFO does not for another user's). Plus the lifecycle watcher's bookkeeping, which
//! the watch thread drives with kqueue exit events (watch.rs).

use std::ffi::c_void;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    pub pid: i32,
    pub uid: u32,
    /// (seconds, microseconds) since the epoch.
    pub start: Option<(i64, i64)>,
}

impl Entry {
    pub fn start_epoch(&self) -> Option<f64> {
        self.start.map(|(s, u)| s as f64 + u as f64 / 1e6)
    }
}

const SHORT_COMM_CUT: usize = 15;
const COMM_CUT: usize = 16;
// struct kinfo_proc on Darwin (measured with offsetof, macOS 26 arm64; stable since 10.0).
const KINFO_PROC_SIZE: usize = 648;
const KP_STARTTIME: usize = 0;
const KP_PID: usize = 40;
const KP_COMM: usize = 243;

fn cstr(b: &[u8]) -> &[u8] {
    &b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())]
}

/// The kernel's 16-byte name and the start time of `pid`.
fn kernel_info(pid: i32) -> Option<(Vec<u8>, (i64, i64))> {
    let mut buf = [0u8; KINFO_PROC_SIZE];
    let mut size = KINFO_PROC_SIZE;
    let mut mib = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_PID, pid];
    let rc = unsafe { libc::sysctl(mib.as_mut_ptr(), 4, buf.as_mut_ptr().cast(), &mut size, std::ptr::null_mut(), 0) };
    if rc != 0 || size == 0 {
        return None;
    }
    let i32_at = |o: usize| i32::from_ne_bytes(buf[o..o + 4].try_into().unwrap_or_default());
    let i64_at = |o: usize| i64::from_ne_bytes(buf[o..o + 8].try_into().unwrap_or_default());
    if i32_at(KP_PID) != pid {
        return None;
    }
    let comm = cstr(&buf[KP_COMM..KP_COMM + 17]).to_vec();
    Some((comm, (i64_at(KP_STARTTIME), i32_at(KP_STARTTIME + 8) as i64)))
}

pub fn executable_path(pid: i32) -> Option<String> {
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    (n > 0).then(|| String::from_utf8_lossy(&buf[..n as usize]).into_owned())
}

/// The parent of `pid` (1 for a process launchd started), None when it cannot be read.
pub fn parent_pid(pid: i32) -> Option<i32> {
    let size = std::mem::size_of::<libc::proc_bsdshortinfo>() as i32;
    let mut si: libc::proc_bsdshortinfo = unsafe { std::mem::zeroed() };
    let n = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDT_SHORTBSDINFO, 0, (&mut si as *mut libc::proc_bsdshortinfo).cast(), size) };
    (n == size).then_some(si.pbsi_ppid as i32)
}

/// Every process named exactly `name` (what `pgrep -x` lists), ascending by pid.
pub fn processes(name: &str) -> Vec<Entry> {
    let want = name.as_bytes();
    if want.is_empty() {
        return Vec::new();
    }
    let estimate = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if estimate <= 0 {
        return Vec::new();
    }
    let mut pids = vec![0i32; estimate as usize + 64];
    let n = unsafe { libc::proc_listallpids(pids.as_mut_ptr() as *mut c_void, (pids.len() * 4) as i32) };
    let mut out = Vec::new();
    let size = std::mem::size_of::<libc::proc_bsdshortinfo>() as i32;
    for &pid in pids.iter().take(n.max(0) as usize).filter(|p| **p > 0) {
        let mut si: libc::proc_bsdshortinfo = unsafe { std::mem::zeroed() };
        if unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDT_SHORTBSDINFO, 0, (&mut si as *mut libc::proc_bsdshortinfo).cast(), size) } != size {
            continue;
        }
        let comm: Vec<u8> = si.pbsi_comm.iter().map(|&c| c as u8).collect();
        let short = cstr(&comm);
        if short.is_empty() || short.len() > want.len() || !want.starts_with(short) {
            continue;
        }
        if short.len() < SHORT_COMM_CUT {
            if short.len() != want.len() {
                continue;
            }
            out.push(Entry { pid, uid: si.pbsi_uid, start: kernel_info(pid).map(|k| k.1) });
            continue;
        }
        let Some((kcomm, start)) = kernel_info(pid) else { continue };
        if kcomm.len() < COMM_CUT {
            if kcomm != want {
                continue;
            }
        } else {
            let file = executable_path(pid).and_then(|p| p.rsplit('/').next().map(str::to_string));
            if file.as_deref().map(str::as_bytes) != Some(want) {
                continue;
            }
        }
        out.push(Entry { pid, uid: si.pbsi_uid, start: Some(start) });
    }
    out.sort_by_key(|e| e.pid);
    out
}

/// The latest-started process named `name` (start time, then pid; one without a start time
/// loses to one with).
pub fn newest(name: &str) -> Option<Entry> {
    processes(name).into_iter().max_by(|a, b| match (a.start, b.start) {
        (None, None) => a.pid.cmp(&b.pid),
        (None, Some(_)) => std::cmp::Ordering::Less,
        (Some(_), None) => std::cmp::Ordering::Greater,
        (Some(x), Some(y)) => (x, a.pid).cmp(&(y, b.pid)),
    })
}
