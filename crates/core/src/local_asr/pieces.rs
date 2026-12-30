//! Cutting a long recording into short pieces before the local engine hears it, and joining their texts, the same on
//! every system. The engine makes far more errors on minutes of speech in one go than on the same speech in short
//! pieces, and needs three times the memory (the speech benchmark's round 2, 2026-12-30).
//!
//! - **Only cuts, never drops.** The pieces are the whole recording, end to end: every sample goes to the engine once,
//!   silence and quiet speech included. So the level measure can choose a poor place to cut, but can never lose speech.
//! - **Where:** the quietest half second between [`MIN_S`] and [`MAX_S`] after the last cut ([`PAUSE_FRAMES`]), and in it
//!   the quietest 200 ms ([`GAP_FRAMES`]), by the 50 ms frames the silence check measures ([`crate::audio`]). Half a
//!   second, because longer pauses fall at sentence ends, and the engine ends every piece with a full stop; 200 ms,
//!   because fast speech has no longer gap between two words. There is no threshold: a pause is what is quieter than the
//!   speech around it, in a loud room, on a quiet microphone, and in speech without a pause, where it is the weakest
//!   moment found.
//! - **A recording of at most [`MAX_S`] is not touched:** the engine gets the file itself, as before.

use crate::audio;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// The longest piece, and so the longest recording that goes to the engine whole.
/// Measured on 73 minutes of speech cut at several lengths (2026-12-30): no loss up to 60 s, a loss from 90 s on.
pub const MAX_S: u32 = 60;
/// The shortest piece a cut leaves.
pub const MIN_S: u32 = 10;
/// The pause a cut looks for, and the gap in it that it cuts, in frames of [`audio::FRAME_MS`].
const PAUSE_FRAMES: usize = 10;
const GAP_FRAMES: usize = 4;
const FRAME: u64 = audio::SAMPLE_RATE as u64 * audio::FRAME_MS / 1000;
const FRAMES_PER_S: usize = (1000 / audio::FRAME_MS) as usize;
/// The names of the piece files: `piece-<process id>-<number>.wav`.
const NAME: &str = "piece-";

/// A recording the engine can take in pieces: 16 kHz mono 16-bit PCM, its samples starting at byte `at`.
pub struct Recording {
    file: std::fs::File,
    at: u64,
    pub samples: u64,
}

/// A stretch of a recording, in samples: `from..to`.
pub type Span = std::ops::Range<u64>;

impl Recording {
    /// None for a file that is not the recorders' format: it goes to the engine as it is, whose answer says why.
    pub fn open(path: &Path) -> Option<Recording> {
        let mut file = std::fs::File::open(path).ok()?;
        let len = file.metadata().ok()?.len();
        let pcm = audio::wav_pcm(&mut file).ok()?;
        if pcm.rate != audio::SAMPLE_RATE || pcm.channels != audio::CHANNELS {
            return None;
        }
        let limit = pcm.samples.limit();
        let at = file.stream_position().ok()?;
        Some(Recording { file, at, samples: limit.min(len.saturating_sub(at)) / 2 })
    }

    pub fn whole(&self) -> Span {
        0..self.samples
    }

    /// The energy of each 50 ms frame of `span`, the last one possibly short. Read in slices, never held whole.
    fn energies(&mut self, span: &Span) -> std::io::Result<Vec<f32>> {
        self.file.seek(SeekFrom::Start(self.at + span.start * 2))?;
        let mut left = ((span.end - span.start) * 2) as usize;
        let mut out = Vec::with_capacity(left / (FRAME as usize * 2) + 1);
        let mut buf = vec![0u8; FRAME as usize * 2 * FRAMES_PER_S];
        while left > 0 {
            let n = left.min(buf.len());
            self.file.read_exact(&mut buf[..n])?;
            left -= n;
            out.extend(buf[..n].chunks(FRAME as usize * 2).map(|f| f.as_chunks::<2>().0.iter().map(|s| (i16::from_le_bytes(*s) as f32).powi(2)).sum::<f32>() / FRAME as f32));
        }
        Ok(out)
    }

    /// The pieces of the recording, each at most `max_s` long: one, untouched, when it is no longer than that.
    pub fn plan(&mut self, max_s: u32) -> std::io::Result<Vec<Span>> {
        let whole = self.whole();
        let max = max_s as usize * FRAMES_PER_S;
        if self.samples <= max as u64 * FRAME {
            return Ok(vec![whole]);
        }
        let e = self.energies(&whole)?;
        Ok(spans(&whole, &cuts(&e, (MIN_S as usize * FRAMES_PER_S).min(max / 2), max)))
    }

    /// `span` in two at its quietest moment, away from its ends; None when it is too short to be worth it.
    pub fn halve(&mut self, span: &Span) -> std::io::Result<Option<[Span; 2]>> {
        let e = self.energies(span)?;
        if e.len() < 8 * FRAMES_PER_S {
            return Ok(None);
        }
        let at = span.start + quietest(&e, e.len() / 3, e.len() * 2 / 3) as u64 * FRAME;
        Ok(Some([span.start..at, at..span.end]))
    }

    /// Writes `span` as a WAV of its own at `to`, for this user only.
    pub fn write(&mut self, span: &Span, to: &Path) -> std::io::Result<()> {
        let mut body = vec![0u8; ((span.end - span.start) * 2) as usize];
        self.file.seek(SeekFrom::Start(self.at + span.start * 2))?;
        self.file.read_exact(&mut body)?;
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        let mut f = o.open(to)?;
        f.write_all(&audio::wav_header(body.len() as u32))?;
        f.write_all(&body)
    }
}

/// The frames to cut at, each `min..=max` frames after the one before, and `min` before the end.
fn cuts(e: &[f32], min: usize, max: usize) -> Vec<usize> {
    let mut out = Vec::new();
    let mut from = 0;
    while e.len() - from > max {
        from = quietest(e, from + min, (from + max).min(e.len() - min));
        out.push(from);
    }
    out
}

/// The frame in `lo..=hi` to cut at: the middle of the quietest gap in the quietest pause.
fn quietest(e: &[f32], lo: usize, hi: usize) -> usize {
    let pause = least(e, lo, hi, PAUSE_FRAMES);
    let reach = (PAUSE_FRAMES - GAP_FRAMES) / 2;
    least(e, lo.max(pause.saturating_sub(reach)), hi.min(pause + reach), GAP_FRAMES)
}

/// The frame in `lo..=hi` whose surrounding `width` frames hold the least energy. Of equals (digital silence) the middle
/// of the latest run.
fn least(e: &[f32], lo: usize, hi: usize, width: usize) -> usize {
    let around: Vec<f32> = (lo..=hi).map(|c| e[c.saturating_sub(width / 2)..(c + width / 2).min(e.len())].iter().sum()).collect();
    let low = around.iter().copied().fold(f32::INFINITY, f32::min);
    let last = around.iter().rposition(|v| *v == low).unwrap_or(0);
    let first = around[..last].iter().rposition(|v| *v != low).map_or(0, |i| i + 1);
    lo + (first + last) / 2
}

fn spans(whole: &Span, cuts: &[usize]) -> Vec<Span> {
    let mut at: Vec<u64> = vec![whole.start];
    at.extend(cuts.iter().map(|c| whole.start + *c as u64 * FRAME));
    at.push(whole.end);
    at.windows(2).map(|w| w[0]..w[1]).collect()
}

/// `1:05` for a sample's place in the recording.
pub fn clock(sample: u64) -> String {
    let s = sample / audio::SAMPLE_RATE as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

/// The one file the pieces of a recording are written to, one after the other, in the model's own folder (this user's
/// state, on disk). Removed when dropped; one a crash left behind is removed by the next long recording.
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new(dir: &Path) -> Scratch {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        const LEFT_BEHIND: std::time::Duration = std::time::Duration::from_secs(3600);
        for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let old = || f.metadata().ok()?.modified().ok()?.elapsed().ok();
            if f.file_name().to_string_lossy().starts_with(NAME) && old().is_some_and(|d| d > LEFT_BEHIND) {
                let _ = std::fs::remove_file(f.path());
            }
        }
        Scratch(dir.join(format!("{NAME}{}-{}.wav", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed))))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: usize = FRAMES_PER_S;

    /// Frames of loudness `level(second)`.
    fn frames(secs: usize, level: impl Fn(f64) -> f32) -> Vec<f32> {
        (0..secs * S).map(|i| level(i as f64 / S as f64)).collect()
    }

    /// Every sample once and in order, no piece longer than the limit, none shorter than the least.
    fn check(e: &[f32], c: &[usize], min: usize, max: usize) {
        let mut at = vec![0];
        at.extend(c);
        at.push(e.len());
        for w in at.windows(2) {
            assert!(w[1] - w[0] <= max && w[1] - w[0] >= min, "{at:?}");
        }
    }

    #[test]
    fn a_cut_falls_in_the_middle_of_a_pause_whatever_the_volume() {
        // Speech with a 600 ms pause at 23.0 s and a shorter, less quiet dip at 27 s: loud, and 40 dB quieter.
        for gain in [1.0, 1e-4] {
            let e = frames(45, |t| gain * if (23.0..23.6).contains(&t) { 10.0 } else if (27.0..27.1).contains(&t) { 500.0 } else { 1e6 });
            let c = cuts(&e, 10 * S, 30 * S);
            assert_eq!(c.len(), 1);
            let at = c[0] as f64 / S as f64;
            assert!((23.15..=23.45).contains(&at), "cut at {at}");
            check(&e, &c, 10 * S, 30 * S);
        }
    }

    #[test]
    fn fast_speech_is_cut_in_the_gap_between_two_words() {
        let e = frames(45, |t| if (23.0..23.1).contains(&t) { 10.0 } else { 1e6 });
        assert_eq!(cuts(&e, 10 * S, 30 * S), [23 * S + 1]);
    }

    #[test]
    fn speech_without_a_pause_and_plain_silence_are_still_cut_within_the_limits() {
        for secs in [31, 39, 40, 61, 300, 3600] {
            for e in [frames(secs, |_| 1e6), frames(secs, |_| 0.0), frames(secs, |t| 1e6 + (t * 7.0).sin() as f32)] {
                check(&e, &cuts(&e, 10 * S, 30 * S), 10 * S, 30 * S);
            }
        }
        assert!(cuts(&frames(30, |_| 1.0), 10 * S, 30 * S).is_empty());
    }

    fn file(name: &str, samples: &[i16]) -> PathBuf {
        let p = std::env::temp_dir().join(format!("dictation-pieces-{name}-{}.wav", std::process::id()));
        let mut b = audio::wav_header(samples.len() as u32 * 2).to_vec();
        b.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
        std::fs::write(&p, b).unwrap();
        p
    }

    fn samples(p: &Path) -> Vec<i16> {
        std::fs::read(p).unwrap()[44..].as_chunks::<2>().0.iter().map(|s| i16::from_le_bytes(*s)).collect()
    }

    #[test]
    fn the_pieces_are_the_recording_to_the_sample() {
        // 75.0123 s of a changing signal, its middle at a level the silence check calls silent.
        let all: Vec<i16> = (0..75 * 16_000 + 197).map(|i: i32| if (480_000..720_000).contains(&i) { (i % 7) as i16 } else { (i.wrapping_mul(7919) % 20_000) as i16 }).collect();
        let p = file("whole", &all);
        let mut r = Recording::open(&p).unwrap();
        assert_eq!(r.samples, all.len() as u64);
        let plan = r.plan(30).unwrap();
        assert!(plan.len() >= 3);
        let out = Scratch::new(&std::env::temp_dir());
        let mut again = Vec::new();
        for s in &plan {
            r.write(s, &out.0).unwrap();
            assert_eq!(Recording::open(&out.0).unwrap().samples, s.end - s.start);
            again.extend(samples(&out.0));
        }
        assert!(again == all, "a sample was lost, doubled or moved");
        let kept = out.0.clone();
        drop(out);
        assert!(!kept.exists(), "the piece is removed");
        let [a, b] = r.halve(&plan[0]).unwrap().unwrap();
        assert_eq!((a.start, a.end, b.end), (plan[0].start, b.start, plan[0].end));
        assert_eq!(r.halve(&(0..16_000)).unwrap(), None, "a second is not worth halving");
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn a_recording_up_to_the_limit_is_one_piece_and_another_format_is_left_alone() {
        let p = file("short", &vec![1000; MAX_S as usize * 16_000]);
        let mut r = Recording::open(&p).unwrap();
        assert_eq!(r.plan(MAX_S).unwrap(), vec![r.whole()]);
        assert_eq!(r.plan(u32::MAX).unwrap(), vec![r.whole()]);
        let mut b = std::fs::read(&p).unwrap();
        b[22] = 2;
        std::fs::write(&p, b).unwrap();
        assert!(Recording::open(&p).is_none());
        let _ = std::fs::remove_file(p);
        assert_eq!(clock(65 * 16_000 + 5), "1:05");
    }
}
