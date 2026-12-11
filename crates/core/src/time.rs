//! Time, as a port: the core never reads the system clock itself. Every caller passes a
//! [`Clock`], so tests run on a fake one and never sleep. Two kinds of time, never mixed:
//! wall time (epoch milliseconds) for what outlives a process or comes from a server (a
//! token's expiry, a sign-in code's 15 minutes, `last_refresh`), and monotonic time for
//! deadlines inside one process (how long to keep polling), which a clock change cannot move.
//! Plus RFC 3339 UTC timestamps without a date library.

use std::time::{Duration, Instant};

pub trait Clock {
    /// Wall time: milliseconds since 1970-01-01 UTC.
    fn now_unix_ms(&self) -> i64;
    /// Monotonic time, for deadlines.
    fn monotonic(&self) -> Instant;
    /// Wait. A fake clock advances both times instead.
    fn sleep(&self, d: Duration);
}

/// The system's clocks.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_unix_ms(&self) -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    }
    fn monotonic(&self) -> Instant {
        Instant::now()
    }
    fn sleep(&self, d: Duration) {
        std::thread::sleep(d)
    }
}

/// Days since 1970-01-01 to (year, month, day), Howard Hinnant's civil_from_days.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// `unix_ms` as `YYYY-MM-DDTHH:MM:SS.mmmZ`.
pub fn rfc3339_utc(unix_ms: i64) -> String {
    let secs = unix_ms.div_euclid(1000);
    let ms = unix_ms.rem_euclid(1000);
    let (y, mo, d) = civil_from_days(secs.div_euclid(86_400));
    let sod = secs.rem_euclid(86_400);
    format!("{y:04}-{mo:02}-{d:02}T{:02}:{:02}:{:02}.{ms:03}Z", sod / 3600, sod % 3600 / 60, sod % 60)
}

/// A clock for tests: starts at `unix_ms` and moves only when slept or advanced.
#[cfg(test)]
pub struct FakeClock {
    base: Instant,
    unix_ms: std::cell::Cell<i64>,
    elapsed: std::cell::Cell<Duration>,
}

#[cfg(test)]
impl FakeClock {
    pub fn at(unix_ms: i64) -> Self {
        FakeClock { base: Instant::now(), unix_ms: std::cell::Cell::new(unix_ms), elapsed: std::cell::Cell::new(Duration::ZERO) }
    }
    pub fn advance(&self, d: Duration) {
        self.unix_ms.set(self.unix_ms.get() + d.as_millis() as i64);
        self.elapsed.set(self.elapsed.get() + d);
    }
    /// Wall time jumps (a clock change); monotonic time does not.
    pub fn set_wall(&self, unix_ms: i64) {
        self.unix_ms.set(unix_ms);
    }
    pub fn slept(&self) -> Duration {
        self.elapsed.get()
    }
}

#[cfg(test)]
impl Clock for FakeClock {
    fn now_unix_ms(&self) -> i64 {
        self.unix_ms.get()
    }
    fn monotonic(&self) -> Instant {
        self.base + self.elapsed.get()
    }
    fn sleep(&self, d: Duration) {
        self.advance(d)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fake_clock_moves_only_when_told() {
        let c = FakeClock::at(1_000);
        let t0 = c.monotonic();
        c.sleep(Duration::from_secs(2));
        assert_eq!((c.now_unix_ms(), c.monotonic() - t0), (3_000, Duration::from_secs(2)));
        c.set_wall(0);
        assert_eq!(c.monotonic() - t0, Duration::from_secs(2), "a wall-clock jump leaves deadlines alone");
    }

    #[test]
    fn timestamps() {
        assert_eq!(rfc3339_utc(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(rfc3339_utc(1_795_123_456_789), "2026-11-19T21:24:16.789Z");
        assert_eq!(rfc3339_utc(951_782_400_000), "2000-02-29T00:00:00.000Z");
        assert_eq!(rfc3339_utc(-1), "1969-12-31T23:59:59.999Z");
    }
}
