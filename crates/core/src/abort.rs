//! An abort handle for one dictation's network work (item 473, the owner's decision of
//! 2026-12-11: a cancel while transcribing or polishing aborts the request in flight, the
//! socket closed, not just its answer ignored).
//!
//! The shell makes one [`Abort`] per job and runs the job's worker threads inside it
//! ([`Abort::run`]); the machine's [`crate::dictation::Effect::Abort`] tells it to fire. The
//! shell's HTTP adapter reads [`current`] for each request: inside a job it sends through a
//! client of that job's own (kept in the handle with [`Abort::keep`], so the transcription and
//! the polish of one dictation still share a connection) and registers that client's shutdown
//! with [`Abort::on_abort`], which closes its sockets and wakes a read or write blocked on them.
//! Outside a job (or inside [`shielded`]) the adapter's shared client is used as before.
//!
//! [`shielded`] is for a request that must finish once sent: a sign-in token refresh, whose
//! server has spent the old refresh token by the time it answers, so an abort there would
//! cost the person a new sign-in.
//!
//! Pure std: an atomic flag, a list of hooks run once, a typed slot, and a thread-local.

use std::any::Any;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

type Hook = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct Inner {
    aborted: AtomicBool,
    hooks: Mutex<Vec<Hook>>,
    kept: Mutex<Option<Box<dyn Any + Send>>>,
}

/// One job's abort handle; clones share it.
#[derive(Clone, Default)]
pub struct Abort(Arc<Inner>);

thread_local! {
    static CURRENT: RefCell<Option<Abort>> = const { RefCell::new(None) };
}

/// The words a request that was aborted fails with (adapters start their error with it).
pub const ABORTED: &str = "cancelled";

impl Abort {
    pub fn new() -> Abort {
        Abort::default()
    }

    /// Fires it: every hook runs once, here, and later hooks run as they are added. True the
    /// first time only.
    pub fn abort(&self) -> bool {
        if self.0.aborted.swap(true, Ordering::SeqCst) {
            return false;
        }
        let hooks = std::mem::take(&mut *self.0.hooks.lock().unwrap_or_else(|p| p.into_inner()));
        for h in hooks {
            h();
        }
        true
    }

    pub fn aborted(&self) -> bool {
        self.0.aborted.load(Ordering::SeqCst)
    }

    /// Runs `f` when the handle fires (at once when it already has).
    pub fn on_abort(&self, f: impl FnOnce() + Send + 'static) {
        {
            let mut hooks = self.0.hooks.lock().unwrap_or_else(|p| p.into_inner());
            if !self.aborted() {
                hooks.push(Box::new(f));
                return;
            }
        }
        f();
    }

    /// The value of type `T` kept in this handle, made by `make` the first time (the adapter's
    /// client for this job). One value per handle; a different type replaces it.
    pub fn keep<T: Clone + Send + 'static>(&self, make: impl FnOnce() -> T) -> T {
        let mut slot = self.0.kept.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(v) = slot.as_ref().and_then(|b| b.downcast_ref::<T>()) {
            return v.clone();
        }
        let v = make();
        *slot = Some(Box::new(v.clone()));
        v
    }

    /// Runs `f` on this thread with this handle as [`current`] (the one before it restored after).
    pub fn run<R>(&self, f: impl FnOnce() -> R) -> R {
        with_current(Some(self.clone()), f)
    }
}

/// The handle the request being made on this thread belongs to, if any.
pub fn current() -> Option<Abort> {
    CURRENT.with(|c| c.borrow().clone())
}

/// Runs `f` with no handle current: what it sends is never aborted (a token refresh).
pub fn shielded<R>(f: impl FnOnce() -> R) -> R {
    with_current(None, f)
}

fn with_current<R>(a: Option<Abort>, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<Abort>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let prev = self.0.take();
            CURRENT.with(|c| *c.borrow_mut() = prev);
        }
    }
    let prev = CURRENT.with(|c| std::mem::replace(&mut *c.borrow_mut(), a));
    let _restore = Restore(prev);
    f()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn hooks_run_once_and_late_hooks_at_once() {
        let a = Abort::new();
        let n = Arc::new(AtomicUsize::new(0));
        let m = n.clone();
        a.on_abort(move || {
            m.fetch_add(1, Ordering::SeqCst);
        });
        assert_eq!(n.load(Ordering::SeqCst), 0);
        assert!(a.abort());
        assert!(!a.abort(), "the second abort is a no-op");
        assert_eq!(n.load(Ordering::SeqCst), 1);
        let m = n.clone();
        a.on_abort(move || {
            m.fetch_add(10, Ordering::SeqCst);
        });
        assert_eq!(n.load(Ordering::SeqCst), 11, "a hook added after the abort runs at once");
        assert!(a.aborted());
    }

    #[test]
    fn current_is_scoped_and_shielded_hides_it() {
        assert!(current().is_none());
        let a = Abort::new();
        a.run(|| {
            assert!(current().is_some());
            shielded(|| assert!(current().is_none()));
            assert!(current().is_some(), "restored after the shield");
        });
        assert!(current().is_none());
        // Restored even when the closure panics.
        let _ = std::panic::catch_unwind(|| a.run(|| panic!("x")));
        assert!(current().is_none());
    }

    #[test]
    fn keep_makes_the_value_once() {
        let a = Abort::new();
        let made = AtomicUsize::new(0);
        let v1 = a.keep(|| {
            made.fetch_add(1, Ordering::SeqCst);
            Arc::new(7)
        });
        let v2 = a.keep(|| {
            made.fetch_add(1, Ordering::SeqCst);
            Arc::new(8)
        });
        assert_eq!((*v1, *v2, made.load(Ordering::SeqCst)), (7, 7, 1));
        assert!(Arc::ptr_eq(&v1, &v2));
    }
}
