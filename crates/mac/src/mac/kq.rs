//! One kqueue, one thread: the shell's event loop for everything that is not a key, a window or a
//! recording. File changes (switch files, the Synergy log, config files), process exits
//! (synergy-core, BetterTouchTool), Darwin notifications (the mic button) and the minute tick all
//! arrive here as kernel events, so an idle shell sleeps in one `kevent64` call and wakes only
//! when something happened. This replaces the Swift bridge's GCD sources (SwitchFiles.swift,
//! SynergyPointerState.swift, ProcessTable.swift's watcher) and its run-loop timers.
//!
//! Handlers run on the loop's thread and may register or cancel any watch, including their own.
//! Other threads hand work to the loop with [`Handle::post`] (an EVFILT_USER trigger).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub type Handler = Box<dyn FnMut(&mut Kq, u32)>;
type Posted = Box<dyn FnOnce(&mut Kq) + Send>;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Key(i16, u64);

pub struct Kq {
    fd: i32,
    handlers: HashMap<Key, (Handler, bool)>,
    calling: Option<Key>,
    call_cancelled: bool,
    posted: Arc<Mutex<Vec<Posted>>>,
    stop: bool,
}

/// What another thread holds to hand work to the loop.
#[derive(Clone)]
pub struct Handle {
    fd: i32,
    posted: Arc<Mutex<Vec<Posted>>>,
}

impl Handle {
    pub fn post(&self, f: impl FnOnce(&mut Kq) + Send + 'static) {
        if let Ok(mut p) = self.posted.lock() {
            p.push(Box::new(f));
        }
        let ev = ev64(0, libc::EVFILT_USER, 0, libc::NOTE_TRIGGER, 0);
        unsafe { libc::kevent64(self.fd, &ev, 1, std::ptr::null_mut(), 0, 0, std::ptr::null()) };
    }
}

fn ev64(ident: u64, filter: i16, flags: u16, fflags: u32, data: i64) -> libc::kevent64_s {
    libc::kevent64_s { ident, filter, flags, fflags, data, udata: 0, ext: [0, 0] }
}

pub const VNODE_ALL: u32 = libc::NOTE_WRITE | libc::NOTE_EXTEND | libc::NOTE_DELETE | libc::NOTE_RENAME | libc::NOTE_ATTRIB;

impl Kq {
    pub fn new() -> std::io::Result<Kq> {
        let fd = unsafe { libc::kqueue() };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut kq = Kq { fd, handlers: HashMap::new(), calling: None, call_cancelled: false, posted: Default::default(), stop: false };
        kq.change(ev64(0, libc::EVFILT_USER, libc::EV_ADD | libc::EV_CLEAR, 0, 0));
        Ok(kq)
    }

    pub fn handle(&self) -> Handle {
        Handle { fd: self.fd, posted: self.posted.clone() }
    }

    fn change(&mut self, ev: libc::kevent64_s) -> bool {
        unsafe { libc::kevent64(self.fd, &ev, 1, std::ptr::null_mut(), 0, 0, std::ptr::null()) == 0 }
    }

    fn insert(&mut self, key: Key, h: Handler, oneshot: bool) {
        if self.calling == Some(key) {
            self.call_cancelled = true;
        }
        self.handlers.insert(key, (h, oneshot));
    }

    /// Changes to the file or directory open as `fd` (O_EVTONLY); the handler gets the NOTE_* bits.
    pub fn watch_vnode(&mut self, fd: i32, mask: u32, h: impl FnMut(&mut Kq, u32) + 'static) -> bool {
        let ok = self.change(ev64(fd as u64, libc::EVFILT_VNODE, libc::EV_ADD | libc::EV_CLEAR, mask, 0));
        if ok {
            self.insert(Key(libc::EVFILT_VNODE, fd as u64), Box::new(h), false);
        }
        ok
    }

    /// `pid` exits (once). False when it is already gone.
    pub fn watch_exit(&mut self, pid: i32, h: impl FnMut(&mut Kq, u32) + 'static) -> bool {
        let ok = self.change(ev64(pid as u64, libc::EVFILT_PROC, libc::EV_ADD | libc::EV_ONESHOT, libc::NOTE_EXIT, 0));
        if ok {
            self.insert(Key(libc::EVFILT_PROC, pid as u64), Box::new(h), true);
        }
        ok
    }

    /// A timer `id` firing after `ms`, then every `ms` when `repeat`; the kernel may defer it by
    /// up to `leeway_ms` to coalesce wakeups (as the Swift timers' tolerance).
    pub fn timer(&mut self, id: u64, ms: u64, repeat: bool, leeway_ms: u64, h: impl FnMut(&mut Kq, u32) + 'static) {
        let flags = libc::EV_ADD | if repeat { 0 } else { libc::EV_ONESHOT };
        let mut ev = ev64(id, libc::EVFILT_TIMER, flags, libc::NOTE_LEEWAY, ms as i64);
        ev.ext[1] = leeway_ms;
        if self.change(ev) {
            self.insert(Key(libc::EVFILT_TIMER, id), Box::new(h), !repeat);
        }
    }

    pub fn cancel_timer(&mut self, id: u64) {
        self.cancel(Key(libc::EVFILT_TIMER, id));
    }

    pub fn has_timer(&self, id: u64) -> bool {
        self.handlers.contains_key(&Key(libc::EVFILT_TIMER, id))
    }

    /// Stops watching `fd` (the caller closes it afterwards).
    pub fn cancel_vnode(&mut self, fd: i32) {
        self.cancel(Key(libc::EVFILT_VNODE, fd as u64));
    }

    pub fn cancel_exit(&mut self, pid: i32) {
        self.cancel(Key(libc::EVFILT_PROC, pid as u64));
    }

    fn cancel(&mut self, key: Key) {
        if self.calling == Some(key) {
            self.call_cancelled = true;
        }
        if self.handlers.remove(&key).is_some() || self.calling == Some(key) {
            self.change(ev64(key.1, key.0, libc::EV_DELETE, 0, 0));
        }
    }

    pub fn stop(&mut self) {
        self.stop = true;
    }

    /// Runs until [`Kq::stop`].
    pub fn run(&mut self) {
        let mut out = [ev64(0, 0, 0, 0, 0); 16];
        while !self.stop {
            let n = unsafe { libc::kevent64(self.fd, std::ptr::null(), 0, out.as_mut_ptr(), out.len() as i32, 0, std::ptr::null()) };
            if n < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return;
            }
            for e in out.iter().take(n as usize) {
                if e.filter == libc::EVFILT_USER {
                    let jobs: Vec<Posted> = self.posted.lock().map(|mut p| std::mem::take(&mut *p)).unwrap_or_default();
                    for j in jobs {
                        j(self);
                    }
                    continue;
                }
                let key = Key(e.filter, e.ident);
                let Some((mut h, oneshot)) = self.handlers.remove(&key) else { continue };
                self.calling = Some(key);
                self.call_cancelled = false;
                h(self, e.fflags);
                self.calling = None;
                if !oneshot && !self.call_cancelled && !self.handlers.contains_key(&key) {
                    self.handlers.insert(key, (h, oneshot));
                }
                if self.stop {
                    return;
                }
            }
        }
    }
}

impl Drop for Kq {
    fn drop(&mut self) {
        unsafe { libc::close(self.fd) };
    }
}

/// A timer id no other watcher uses.
pub fn timer_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1000);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// open(path, O_RDONLY | O_EVTONLY): a descriptor that watches without keeping a volume busy.
pub fn open_evtonly(path: &str) -> Option<i32> {
    let c = std::ffi::CString::new(path).ok()?;
    let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_EVTONLY) };
    (fd >= 0).then_some(fd)
}

pub fn close(fd: i32) {
    unsafe { libc::close(fd) };
}

/// The inode of `path`, if it exists.
pub fn inode(path: &str) -> Option<u64> {
    std::fs::metadata(path).ok().map(|m| std::os::unix::fs::MetadataExt::ino(&m))
}
