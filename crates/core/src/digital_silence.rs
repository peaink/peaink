//! Digital silence in a recording: stretches where the input delivered exact zero samples
//! (2026-12-25).
//!
//! A live microphone never delivers exact zeros for long: its own noise floor moves the lowest
//! bits of every sample, even in a quiet room (a MacBook's built-in microphone sits near -60 dBFS).
//! A stretch of exact zeros means the samples never came from a microphone at all: the system
//! muted the input under the recording. On macOS 27.3.1
//! Siri's voice trigger did exactly that: whenever the built-in speakers had been idle for about
//! 2.7 s, `corespeechd` handed the built-in microphone back to the always-on processor and the
//! driver muted it for every other client (`bcvl` mute 1 in coreaudiod's log), so every
//! dictation kept only its first 2.8 s (the start cue had woken the speakers) and the rest was
//! zeros. The transcript was then only the first few seconds of speech, with no error anywhere.
//!
//! [`Tracker`] counts the zero stretches of at least [`MIN_RUN_S`] while the samples arrive, so
//! a recording that was cut this way says so in the log, whatever muted it.

/// The shortest stretch of exact zeros that counts (seconds). A real microphone's noise floor
/// never holds every sample at zero this long; a muted or disconnected input does.
pub const MIN_RUN_S: f64 = 0.5;

/// Counts the stretches of exact zero samples in one recording, fed in order.
#[derive(Debug, Clone)]
pub struct Tracker {
    rate: u32,
    min_run: u64,
    /// Samples seen so far.
    pos: u64,
    /// Where the current run of zeros began, if the last sample was zero.
    run_start: Option<u64>,
    /// Totals over the runs that reached `min_run`.
    silent: u64,
    longest: u64,
    first: Option<u64>,
    runs: u32,
}

/// What [`Tracker::report`] found: only stretches of at least [`MIN_RUN_S`] count.
#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    /// Seconds of the recording that were digital silence.
    pub silent_s: f64,
    /// Where the first such stretch began (seconds from the start).
    pub first_at_s: f64,
    /// The longest stretch (seconds).
    pub longest_s: f64,
    /// The recording's length (seconds).
    pub total_s: f64,
    /// How many stretches.
    pub runs: u32,
    /// Whether the last stretch lasted to the end of the recording.
    pub to_the_end: bool,
}

impl Tracker {
    /// A tracker for 16-bit samples at `rate` Hz.
    pub fn new(rate: u32) -> Self {
        Tracker { rate, min_run: (MIN_RUN_S * rate as f64).ceil() as u64, pos: 0, run_start: None, silent: 0, longest: 0, first: None, runs: 0 }
    }

    /// One buffer of samples, in order.
    pub fn feed(&mut self, samples: impl IntoIterator<Item = i16>) {
        for s in samples {
            if s == 0 {
                if self.run_start.is_none() {
                    self.run_start = Some(self.pos);
                }
            } else {
                self.close_run();
            }
            self.pos += 1;
        }
    }

    /// One buffer of 16-bit little-endian PCM (a trailing odd byte is ignored).
    pub fn feed_le_bytes(&mut self, data: &[u8]) {
        self.feed(data.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])));
    }

    fn close_run(&mut self) {
        if let Some(start) = self.run_start.take() {
            self.count(start, self.pos);
        }
    }

    fn count(&mut self, start: u64, end: u64) {
        let len = end - start;
        if len >= self.min_run {
            self.silent += len;
            self.longest = self.longest.max(len);
            self.first.get_or_insert(start);
            self.runs += 1;
        }
    }

    /// The stretches found so far, counting a run still open at the end; None when there is none.
    pub fn report(&self) -> Option<Report> {
        let mut t = self.clone();
        let open = t.run_start.take().map(|start| (start, t.pos));
        let before = t.runs;
        if let Some((start, end)) = open {
            t.count(start, end);
        }
        let first = t.first?;
        let secs = |n: u64| n as f64 / self.rate as f64;
        Some(Report { silent_s: secs(t.silent), first_at_s: secs(first), longest_s: secs(t.longest), total_s: secs(t.pos), runs: t.runs, to_the_end: t.runs > before })
    }
}

impl Report {
    /// Whether most of the recording after the first stretch was silence: the input was cut off,
    /// not merely quiet for a moment.
    pub fn cut_off(&self) -> bool {
        let after = self.total_s - self.first_at_s;
        after > 0.0 && self.silent_s >= 0.5 * after
    }

    /// One log sentence (no identifiers, no audio).
    pub fn sentence(&self) -> String {
        format!(
            "the input delivered digital silence (exact zero samples) for {:.1} s of {:.1} s in {} stretch{}, the first from {:.1} s, the longest {:.1} s{}",
            self.silent_s,
            self.total_s,
            self.runs,
            if self.runs == 1 { "" } else { "es" },
            self.first_at_s,
            self.longest_s,
            if self.to_the_end { ", the last one to the end" } else { "" }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 16_000;

    /// A stand-in for a microphone's noise floor: small values, never all zero.
    fn noise(n: usize) -> Vec<i16> {
        (0..n).map(|i| [3, -2, 1, -4, 2, -1][i % 6]).collect()
    }

    fn secs(s: f64) -> usize {
        (s * RATE as f64) as usize
    }

    #[test]
    fn a_whole_recording_reports_nothing() {
        let mut t = Tracker::new(RATE);
        for _ in 0..60 {
            t.feed(noise(secs(1.0)));
        }
        assert_eq!(t.report(), None);
    }

    #[test]
    fn single_zero_samples_and_short_gaps_do_not_count() {
        let mut t = Tracker::new(RATE);
        let mut v = noise(secs(2.0));
        for i in (0..v.len()).step_by(7) {
            v[i] = 0;
        }
        t.feed(v);
        t.feed(vec![0; secs(0.4)]);
        t.feed(noise(secs(1.0)));
        assert_eq!(t.report(), None);
    }

    /// The incident's shape: 2.8 s of speech, then zeros to the end.
    #[test]
    fn speech_then_zeros_to_the_end_is_cut_off() {
        let mut t = Tracker::new(RATE);
        t.feed(noise(secs(2.8)));
        for _ in 0..50 {
            t.feed(vec![0; 800]); // 50 ms buffers, as the recorder delivers them
        }
        let r = t.report().expect("a stretch");
        assert_eq!(r.runs, 1);
        assert!((r.first_at_s - 2.8).abs() < 1e-9, "{r:?}");
        assert!((r.silent_s - 2.5).abs() < 1e-9, "{r:?}");
        assert!((r.total_s - 5.3).abs() < 1e-9, "{r:?}");
        assert!(r.to_the_end);
        assert!(r.cut_off());
        assert!(r.sentence().contains("for 2.5 s of 5.3 s in 1 stretch, the first from 2.8 s"), "{}", r.sentence());
    }

    /// The 28-minute recording's shape: bursts of sound between long muted stretches.
    #[test]
    fn bursts_between_muted_stretches_are_counted_each() {
        let mut t = Tracker::new(RATE);
        t.feed(noise(secs(9.4)));
        t.feed(vec![0; secs(85.6)]);
        t.feed(noise(secs(11.4)));
        t.feed(vec![0; secs(53.4)]);
        t.feed(noise(secs(11.4)));
        let r = t.report().expect("stretches");
        assert_eq!(r.runs, 2);
        assert!(!r.to_the_end);
        assert!((r.longest_s - 85.6).abs() < 1e-3, "{r:?}");
        assert!((r.silent_s - 139.0).abs() < 1e-3, "{r:?}");
        assert!(r.cut_off(), "{r:?}");
    }

    #[test]
    fn a_short_pause_in_a_long_recording_is_not_a_cut() {
        let mut t = Tracker::new(RATE);
        t.feed(noise(secs(10.0)));
        t.feed(vec![0; secs(1.0)]);
        t.feed(noise(secs(30.0)));
        let r = t.report().expect("one stretch");
        assert!(!r.cut_off(), "{r:?}");
    }

    #[test]
    fn bytes_are_read_as_little_endian_samples() {
        let mut t = Tracker::new(RATE);
        let mut bytes: Vec<u8> = noise(secs(1.0)).iter().flat_map(|s| s.to_le_bytes()).collect();
        bytes.extend(std::iter::repeat_n(0u8, secs(1.0) * 2));
        bytes.push(7); // an odd trailing byte
        t.feed_le_bytes(&bytes);
        let r = t.report().expect("a stretch");
        assert!((r.first_at_s - 1.0).abs() < 1e-9 && (r.silent_s - 1.0).abs() < 1e-9, "{r:?}");
    }

    #[test]
    fn report_does_not_close_the_open_run() {
        let mut t = Tracker::new(RATE);
        t.feed(noise(secs(1.0)));
        t.feed(vec![0; secs(1.0)]);
        let _ = t.report();
        t.feed(vec![0; secs(1.0)]);
        let r = t.report().expect("a stretch");
        assert_eq!(r.runs, 1);
        assert!((r.silent_s - 2.0).abs() < 1e-9, "{r:?}");
    }
}
