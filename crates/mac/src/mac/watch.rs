//! The watchers that run on the kqueue loop (kq.rs), ports of the Swift bridge's GCD sources:
//!
//! - [`SwitchFiles`] (SwitchFiles.swift): a switch-file write applies at once. Vnode watches on
//!   each file (write, extend, delete, rename, attrib) and on their directory (an atomic replace
//!   is a rename into it); a file replaced under a new inode is re-armed; reports coalesce over
//!   0.1 s; the minute backstop re-arms a directory that could not be watched.
//! - [`SynergyLog`] (SynergyPointerState.swift `SynergyLogWatcher`): the Synergy log read
//!   incrementally from the offset it had reached, a rotation (delete or rename, a new inode, a
//!   truncation, a jump over 1 MiB) reopened, the directory watched so a log that appears later is
//!   found, each pointer change and "started server" reported.
//! - [`ProcWatch`] (ProcessTable.swift `ProcessLifecycleWatcher`): the newest process of each
//!   name watched for its exit; after an exit, a rescan every 2 s for 60 s (at most one burst per
//!   120 s) finds the relaunch. The workspace notices of the Swift version are not needed: the
//!   rescan burst and the minute backstop see every launch.

use super::counters::{bump, log, Counter};
use super::kq::{self, Kq};
use super::proc;
use crate::pointer;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;

// ── Switch files ─────────────────────────────────────────────────────────────

pub struct SwitchFiles {
    dir: String,
    names: Vec<String>,
    dir_fd: Option<i32>,
    files: HashMap<String, (u64, i32)>,
    report_timer: u64,
    on_change: Box<dyn FnMut(&mut Kq)>,
}

pub type Shared<T> = Rc<RefCell<T>>;

impl SwitchFiles {
    /// Watches `paths` (one directory). `on_change` runs on the loop, at most every 0.1 s.
    pub fn start(kq: &mut Kq, paths: &[String], on_change: impl FnMut(&mut Kq) + 'static) -> Shared<SwitchFiles> {
        let dir = paths.first().and_then(|p| std::path::Path::new(p).parent()).map(|d| d.display().to_string()).unwrap_or_default();
        let names = paths.iter().filter_map(|p| std::path::Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned())).collect::<Vec<_>>();
        let me = Rc::new(RefCell::new(SwitchFiles { dir, names, dir_fd: None, files: HashMap::new(), report_timer: kq::timer_id(), on_change: Box::new(on_change) }));
        Self::arm_directory(&me, kq, true);
        Self::arm_files(&me, kq);
        let (names, dir) = { let s = me.borrow(); (s.names.join(", "), s.dir.clone()) };
        log(&format!("[switch] watching {names} in {dir}"));
        me
    }

    /// Stops every watch and timer of `me` (a folder no longer named in config.toml).
    pub fn stop(me: &Shared<SwitchFiles>, kq: &mut Kq) {
        let mut s = me.borrow_mut();
        if let Some(fd) = s.dir_fd.take() {
            kq.cancel_vnode(fd);
            kq::close(fd);
        }
        for (_, (_, fd)) in s.files.drain() {
            kq.cancel_vnode(fd);
            kq::close(fd);
        }
        kq.cancel_timer(s.report_timer);
        s.names.clear();
    }

    /// The minute tick: a directory that could not be watched is tried again.
    pub fn backstop(me: &Shared<SwitchFiles>, kq: &mut Kq) {
        if me.borrow().dir_fd.is_some() {
            return;
        }
        Self::arm_directory(me, kq, false);
        if me.borrow().dir_fd.is_some() {
            Self::changed(me, kq);
        }
    }

    fn arm_directory(me: &Shared<SwitchFiles>, kq: &mut Kq, log_failure: bool) {
        let dir = me.borrow().dir.clone();
        let Some(fd) = kq::open_evtonly(&dir) else {
            if log_failure {
                log(&format!("[switch] cannot watch {dir}; switch files are re-read by the minute backstop only"));
            }
            return;
        };
        let m = me.clone();
        kq.watch_vnode(fd, libc::NOTE_WRITE | libc::NOTE_DELETE | libc::NOTE_RENAME, move |kq, flags| {
            if flags & (libc::NOTE_DELETE | libc::NOTE_RENAME) != 0 {
                if let Some(fd) = m.borrow_mut().dir_fd.take() {
                    kq.cancel_vnode(fd);
                    kq::close(fd);
                }
                Self::arm_directory(&m, kq, false);
            }
            Self::changed(&m, kq);
        });
        me.borrow_mut().dir_fd = Some(fd);
    }

    fn arm_files(me: &Shared<SwitchFiles>, kq: &mut Kq) {
        let (dir, names) = { let s = me.borrow(); (s.dir.clone(), s.names.clone()) };
        for name in names {
            let path = format!("{dir}/{name}");
            let ino = kq::inode(&path);
            if let (Some(&(armed, _)), Some(i)) = (me.borrow().files.get(&name), ino) {
                if armed == i {
                    continue;
                }
            }
            if let Some((_, fd)) = me.borrow_mut().files.remove(&name) {
                kq.cancel_vnode(fd);
                kq::close(fd);
            }
            let (Some(i), Some(fd)) = (ino, ino.and_then(|_| kq::open_evtonly(&path))) else { continue };
            let m = me.clone();
            kq.watch_vnode(fd, kq::VNODE_ALL, move |kq, _| Self::changed(&m, kq));
            me.borrow_mut().files.insert(name, (i, fd));
        }
    }

    fn changed(me: &Shared<SwitchFiles>, kq: &mut Kq) {
        bump(Counter::Switch);
        Self::arm_files(me, kq);
        let id = me.borrow().report_timer;
        if kq.has_timer(id) {
            return;
        }
        let m = me.clone();
        kq.timer(id, 100, false, 10, move |kq, _| (m.borrow_mut().on_change)(kq));
    }
}

// ── The Synergy log ──────────────────────────────────────────────────────────

pub struct SynergyLog {
    path: String,
    fd: Option<i32>,
    inode: u64,
    offset: u64,
    partial: Vec<u8>,
    remote: bool,
    dir_fd: Option<i32>,
    on_pointer: Box<dyn FnMut(bool)>,
    on_server_started: Box<dyn FnMut(&mut Kq)>,
}

const MAX_CHUNK: u64 = 1 << 20;

impl SynergyLog {
    pub fn start(kq: &mut Kq, path: String, on_pointer: impl FnMut(bool) + 'static, on_server_started: impl FnMut(&mut Kq) + 'static) -> Shared<SynergyLog> {
        let me = Rc::new(RefCell::new(SynergyLog { path, fd: None, inode: 0, offset: 0, partial: Vec::new(), remote: false, dir_fd: None, on_pointer: Box::new(on_pointer), on_server_started: Box::new(on_server_started) }));
        Self::reopen(&me, kq, true);
        Self::watch_directory(&me, kq);
        me
    }

    /// The minute tick (and, in a probe, its own 60 s timer).
    pub fn backstop(me: &Shared<SynergyLog>, kq: &mut Kq) {
        if me.borrow().dir_fd.is_none() {
            Self::watch_directory(me, kq);
        }
        Self::poll(me, kq);
    }

    fn watch_directory(me: &Shared<SynergyLog>, kq: &mut Kq) {
        let dir = std::path::Path::new(&me.borrow().path).parent().map(|d| d.display().to_string()).unwrap_or_default();
        let Some(fd) = kq::open_evtonly(&dir) else {
            log(&format!("[pointer] cannot watch {dir}; a rotated log is noticed by the 60 s backstop"));
            return;
        };
        let m = me.clone();
        kq.watch_vnode(fd, libc::NOTE_WRITE | libc::NOTE_DELETE | libc::NOTE_RENAME, move |kq, flags| {
            bump(Counter::LogEvent);
            if flags & (libc::NOTE_DELETE | libc::NOTE_RENAME) != 0 {
                if let Some(fd) = m.borrow_mut().dir_fd.take() {
                    kq.cancel_vnode(fd);
                    kq::close(fd);
                }
                Self::watch_directory(&m, kq);
            }
            Self::poll(&m, kq);
        });
        me.borrow_mut().dir_fd = Some(fd);
    }

    fn publish(me: &Shared<SynergyLog>, remote: bool, force: bool) {
        let mut s = me.borrow_mut();
        if !force && remote == s.remote {
            return;
        }
        s.remote = remote;
        (s.on_pointer)(remote);
    }

    fn close_fd(me: &Shared<SynergyLog>, kq: &mut Kq) {
        if let Some(fd) = me.borrow_mut().fd.take() {
            kq.cancel_vnode(fd);
            kq::close(fd);
        }
    }

    fn reopen(me: &Shared<SynergyLog>, kq: &mut Kq, initial: bool) {
        Self::close_fd(me, kq);
        me.borrow_mut().partial.clear();
        let path = me.borrow().path.clone();
        let Some(fd) = kq::open_evtonly(&path) else {
            return Self::publish(me, false, initial);
        };
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut st) } != 0 {
            kq::close(fd);
            return Self::publish(me, false, initial);
        }
        {
            let mut s = me.borrow_mut();
            s.fd = Some(fd);
            s.inode = st.st_ino;
            s.offset = st.st_size as u64;
        }
        Self::publish(me, pointer::is_remote(&path), initial);
        let m = me.clone();
        kq.watch_vnode(fd, libc::NOTE_WRITE | libc::NOTE_EXTEND | libc::NOTE_DELETE | libc::NOTE_RENAME, move |kq, flags| {
            bump(Counter::LogEvent);
            if flags & (libc::NOTE_DELETE | libc::NOTE_RENAME) != 0 {
                Self::reopen(&m, kq, false);
            } else {
                Self::read_new(&m, kq);
            }
        });
    }

    fn poll(me: &Shared<SynergyLog>, kq: &mut Kq) {
        let path = me.borrow().path.clone();
        let Ok(md) = std::fs::metadata(&path) else {
            if me.borrow().fd.is_some() {
                Self::close_fd(me, kq);
                Self::publish(me, false, false);
            }
            return;
        };
        let (fd, ino, off) = { let s = me.borrow(); (s.fd, s.inode, s.offset) };
        if fd.is_none() || std::os::unix::fs::MetadataExt::ino(&md) != ino {
            return Self::reopen(me, kq, false);
        }
        if md.len() != off {
            Self::read_new(me, kq);
        }
    }

    fn read_new(me: &Shared<SynergyLog>, kq: &mut Kq) {
        let Some(fd) = me.borrow().fd else { return };
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut st) } != 0 {
            return;
        }
        let size = st.st_size as u64;
        let off = me.borrow().offset;
        if size < off || size - off > MAX_CHUNK {
            return Self::reopen(me, kq, false);
        }
        if size == off {
            return;
        }
        let mut buf = vec![0u8; (size - off) as usize];
        let n = unsafe { libc::pread(fd, buf.as_mut_ptr().cast(), buf.len(), off as i64) };
        if n <= 0 {
            return;
        }
        let (last, server_started) = {
            let mut s = me.borrow_mut();
            s.offset += n as u64;
            s.partial.extend_from_slice(&buf[..n as usize]);
            let (mut last, mut started) = (None, false);
            while let Some(nl) = s.partial.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = s.partial.drain(..=nl).collect();
                if let Some(m) = pointer::classify(&String::from_utf8_lossy(&line[..line.len() - 1])) {
                    last = Some(m);
                    started |= m == pointer::Marker::ServerStarted;
                }
            }
            if s.partial.len() > 64 * 1024 {
                s.partial.clear();
            }
            (last, started)
        };
        if server_started {
            (me.borrow_mut().on_server_started)(kq);
        }
        if let Some(m) = last {
            Self::publish(me, m.is_remote(), false);
        }
    }
}

// ── Process lifecycles ───────────────────────────────────────────────────────

pub struct ProcWatch {
    names: Vec<String>,
    watched: HashMap<String, i32>,
    burst_timer: u64,
    burst_until: Option<Instant>,
    last_burst: Option<Instant>,
    on_event: OnEvent,
}

/// What a ProcWatch calls when a watched process starts or exits: (kqueue, its name, a line saying what happened).
type OnEvent = Box<dyn FnMut(&mut Kq, &str, &str)>;

const BURST_INTERVAL_MS: u64 = 2000;
const BURST_LENGTH_S: u64 = 60;
const BURST_MIN_SPACING_S: u64 = 120;

impl ProcWatch {
    pub fn start(kq: &mut Kq, names: Vec<String>, on_event: impl FnMut(&mut Kq, &str, &str) + 'static) -> Shared<ProcWatch> {
        let list = names.join(", ");
        let me = Rc::new(RefCell::new(ProcWatch { names, watched: HashMap::new(), burst_timer: kq::timer_id(), burst_until: None, last_burst: None, on_event: Box::new(on_event) }));
        Self::rescan(&me, kq, false);
        log(&format!("[proc] watching {list} for exits and launches"));
        me
    }

    /// Re-arms each name on its newest process; `report` says each new one ("NAME started").
    pub fn rescan(me: &Shared<ProcWatch>, kq: &mut Kq, report: bool) {
        let names = me.borrow().names.clone();
        for name in names {
            let current = proc::newest(&name).map(|e| e.pid);
            let previous = me.borrow().watched.get(&name).copied();
            if current == previous {
                continue;
            }
            if let Some(p) = me.borrow_mut().watched.remove(&name) {
                kq.cancel_exit(p);
            }
            let Some(pid) = current else { continue };
            let (m, n) = (me.clone(), name.clone());
            if !kq.watch_exit(pid, move |kq, _| Self::exited(&m, kq, &n, pid)) {
                continue;
            }
            me.borrow_mut().watched.insert(name.clone(), pid);
            if report {
                (me.borrow_mut().on_event)(kq, &name, &format!("{name} started (pid {pid})"));
            }
        }
    }

    fn exited(me: &Shared<ProcWatch>, kq: &mut Kq, name: &str, pid: i32) {
        if me.borrow().watched.get(name) != Some(&pid) {
            return;
        }
        me.borrow_mut().watched.remove(name);
        (me.borrow_mut().on_event)(kq, name, &format!("{name} exited (pid {pid})"));
        let now = Instant::now();
        let id = me.borrow().burst_timer;
        let spaced = me.borrow().last_burst.is_none_or(|t| now.duration_since(t).as_secs() >= BURST_MIN_SPACING_S);
        if kq.has_timer(id) || !spaced {
            return;
        }
        {
            let mut s = me.borrow_mut();
            s.last_burst = Some(now);
            s.burst_until = Some(now + std::time::Duration::from_secs(BURST_LENGTH_S));
        }
        bump(Counter::ProcBurst);
        let m = me.clone();
        kq.timer(id, BURST_INTERVAL_MS, true, 200, move |kq, _| {
            Self::rescan(&m, kq, true);
            if m.borrow().burst_until.is_none_or(|u| Instant::now() > u) {
                kq.cancel_timer(id);
            }
        });
    }
}
