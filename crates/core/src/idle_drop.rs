//! A value shared while it is in use and for a short while after, then dropped (2026-12-01).
//!
//! The Mac and Linux HTTP adapters built a new ureq agent for every request, so the polish that follows a
//! transcription to the same host opened a second TCP connection and TLS handshake. One agent for the whole process
//! would reuse the connection, but its pool then holds the idle connection's buffers until the next request:
//! 567,747 bytes of heap measured against chatgpt.com, kept for the resident's whole idle life. This keeps one value while
//! any [`Lease`] of it is alive and for `idle` after the last one ends, then drops it from a one-shot thread: a
//! dictation's requests share one agent, and an idle resident holds nothing (one sleep per burst of requests, no
//! timer while idle).
//!
//! Measured 2026-12-01.

use std::ops::Deref;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The shared value and its users. Hold it in a `static`.
pub struct IdleDrop<T> {
    idle: Duration,
    state: Mutex<State<T>>,
}

struct State<T> {
    value: Option<T>,
    users: usize,
    last_use: Option<Instant>,
    reaper: bool,
}

impl<T: Clone + Send + 'static> IdleDrop<T> {
    /// Nothing kept yet; a value is dropped `idle` after its last lease ends.
    pub const fn new(idle: Duration) -> Self {
        IdleDrop { idle, state: Mutex::new(State { value: None, users: 0, last_use: None, reaper: false }) }
    }

    fn lock(&self) -> MutexGuard<'_, State<T>> {
        // A panic while the lock was held leaves consistent state behind (every update is one assignment).
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The kept value, made with `make` when there is none; kept at least until the lease is dropped.
    pub fn get(&'static self, make: impl FnOnce() -> T) -> Lease<T> {
        let mut s = self.lock();
        let value = s.value.get_or_insert_with(make).clone();
        s.users += 1;
        Lease { owner: self, value }
    }

    /// [`get`](Self::get), but a kept value `valid` refuses is dropped first and made again (a value built from a
    /// source that has changed since).
    pub fn get_valid(&'static self, valid: impl FnOnce(&T) -> bool, make: impl FnOnce() -> T) -> Lease<T> {
        let mut s = self.lock();
        if s.value.as_ref().is_some_and(|v| !valid(v)) {
            s.value = None;
        }
        let value = s.value.get_or_insert_with(make).clone();
        s.users += 1;
        Lease { owner: self, value }
    }

    /// Whether a value is kept now (for tests and probes).
    pub fn is_kept(&self) -> bool {
        self.lock().value.is_some()
    }

    fn release(&'static self) {
        let mut s = self.lock();
        s.users -= 1;
        s.last_use = Some(Instant::now());
        if s.users == 0 && !s.reaper && s.value.is_some() {
            s.reaper = true;
            drop(s);
            let spawned = std::thread::Builder::new().name("idle-drop".into()).spawn(move || self.reap());
            if spawned.is_err() {
                // No thread: keep the value (the next lease's end tries again); never drop it under a user.
                self.lock().reaper = false;
            }
        }
    }

    fn reap(&'static self) {
        loop {
            let wait = {
                let mut s = self.lock();
                if s.users > 0 {
                    // In use again: the last of those leases starts a new reaper when it ends.
                    s.reaper = false;
                    return;
                }
                let since = s.last_use.map_or(self.idle, |t| t.elapsed());
                if since >= self.idle {
                    let v = s.value.take();
                    s.reaper = false;
                    drop(s);
                    drop(v);
                    return;
                }
                self.idle - since
            };
            std::thread::sleep(wait);
        }
    }
}

/// One use of the kept value: derefs to it; the value is kept while any lease lives.
pub struct Lease<T: Clone + Send + 'static> {
    owner: &'static IdleDrop<T>,
    value: T,
}

impl<T: Clone + Send + 'static> Deref for Lease<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T: Clone + Send + 'static> Drop for Lease<T> {
    fn drop(&mut self) {
        self.owner.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn leaked(idle_ms: u64) -> &'static IdleDrop<Arc<u32>> {
        Box::leak(Box::new(IdleDrop::new(Duration::from_millis(idle_ms))))
    }

    /// Polls up to 5 s, so a loaded test host does not fail a test that only waits for a drop.
    fn eventually(f: impl Fn() -> bool) -> bool {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(5) {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    #[test]
    fn leases_close_together_share_one_value() {
        let d = leaked(10_000);
        let a = d.get(|| Arc::new(1));
        let first = Arc::clone(&a);
        drop(a);
        let b = d.get(|| Arc::new(2));
        assert!(Arc::ptr_eq(&first, &b), "a second lease inside the idle time must reuse the value");
        assert_eq!(**b, 1);
    }

    #[test]
    fn the_value_is_dropped_after_the_idle_time() {
        let d = leaked(20);
        let weak = Arc::downgrade(&*d.get(|| Arc::new(1)));
        assert!(eventually(|| weak.upgrade().is_none() && !d.is_kept()), "the value outlived its idle time");
        assert_eq!(**d.get(|| Arc::new(2)), 2, "a lease after the drop makes a new value");
    }

    #[test]
    fn never_dropped_while_a_lease_lives() {
        let d = leaked(1);
        let held = d.get(|| Arc::new(1));
        // A second lease ends and starts a reaper while the first still holds the value.
        drop(d.get(|| Arc::new(2)));
        std::thread::sleep(Duration::from_millis(100));
        assert!(d.is_kept(), "dropped under a live lease");
        let weak = Arc::downgrade(&*held);
        drop(held);
        assert!(eventually(|| weak.upgrade().is_none()), "not dropped once the last lease ended");
    }

    #[test]
    fn a_lease_taken_while_the_reaper_waits_keeps_the_value() {
        let d = leaked(150);
        drop(d.get(|| Arc::new(1)));
        std::thread::sleep(Duration::from_millis(50));
        let again = d.get(|| Arc::new(2));
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(**again, 1);
        assert!(d.is_kept(), "the reaper dropped a value that was leased again");
        drop(again);
        assert!(eventually(|| !d.is_kept()));
    }
}
