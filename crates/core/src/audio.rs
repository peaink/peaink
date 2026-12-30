//! The silence gate: is there any speech in a recording before it is uploaded?
//!
//! Both Inkwires record 16 kHz mono 16-bit WAV and upload it whole; a silent clip costs a
//! request and can come back as a hallucinated phrase (Whisper-style models are known to
//! answer silence with "Thank you", which on the Mac is also the voice-send trigger). This
//! measures a WAV in 50 ms frames, streaming (a two-hour recording is never held in
//! memory), and calls it silent when less than [`MIN_VOICED_MS`] of it rises above
//! [`VOICED_DBFS`].
//!
//! The thresholds, measured on the development Mac (2026-11-27), in the units this module uses (RMS of
//! the recorded samples over 50 ms, dBFS):
//! - Room tone, the quietest tenth of four real recordings: -53 to -58 dBFS.
//! - The quietest real dictation kept (2.4 s, spoken softly; it failed only because the
//!   Mac was offline): 950 ms above -45 dBFS, loudest 50 ms -31.6 dBFS. The other three:
//!   9 to 86 s above -45 dBFS, loudest -6 to -8 dBFS.
//! - The self-hosted endpoint's 81 transcribed clips: whole-clip RMS of at least -24.9 dBFS.
//! - The bridge's own level meter (AVAudioRecorder averagePower) reads about 7 dB hotter
//!   than this measure (-24.8 against -31.6 on the same clip), so its traces of 40 real
//!   dictations (every one above -35 meter dB for at least 2.9 s) agree: at least 2.9 s
//!   above about -42 dBFS here.
//!
//! So the gate calls a clip silent with less than 200 ms above -45 dBFS: a dead or muted
//! microphone, or silence in a quiet room, with a 4.75-fold margin under the quietest real
//! dictation. Silence in a loud room still goes through, as before. Loud clips the service
//! "heard nothing" in (8 on the self-hosted endpoint, some at -3 dBFS RMS) are not silence and not
//! this gate's business. First threshold tried, -35 dBFS, came from the meter's units and
//! left that soft dictation only 400 ms: corrected before release.
//!
//! What the person is told about a silent clip (item 1177, 2026-12-30) has its own border, [`AUDIBLE_DBFS`]; it
//! never decides what is sent. With at least 200 ms above -65 dBFS there was some sound, and the message is that the
//! microphone is very quiet ([`Rejection::VeryQuiet`]); below it, a dead, muted or noise-gated input, it stays
//! "nothing heard" ([`Rejection::Silent`]). Measured on 2026-12-30:
//! - Quiet, understandable speech the gate rejects: all 69 FLEURS clips have 200 ms above -65 dBFS (at -60: 65).
//! - Quiet rooms through an ordinary microphone: their loudest 50 ms lies between -60 and -55 dBFS, so they get the
//!   very quiet message too. No level tells such a room from such speech, so the words never say that anyone spoke.
//! - Inputs that remove noise themselves rest near -85 to -89 dBFS, and digital zero is -120: nothing heard.
//! 200 ms, as in the gate, so that a click in a dead input is not called a quiet microphone.

use std::io::Read;

pub const FRAME_MS: u64 = 50;
/// A frame louder than this (RMS, dBFS) counts as voiced.
pub const VOICED_DBFS: f64 = -45.0;
/// Less voiced time than this and the recording is silent.
pub const MIN_VOICED_MS: u64 = 200;
/// A frame louder than this holds some sound: the border between the two messages for a silent recording.
pub const AUDIBLE_DBFS: f64 = -65.0;
const FLOOR_DBFS: f64 = -120.0;

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct Levels {
    pub duration_ms: u64,
    /// The loudest single sample.
    pub peak_dbfs: f64,
    /// The loudest 50 ms frame (RMS).
    pub loudest_frame_dbfs: f64,
    /// Time in frames louder than VOICED_DBFS.
    pub voiced_ms: u64,
    /// Time in frames louder than AUDIBLE_DBFS.
    pub audible_ms: u64,
}

/// Why a recording is not sent, for the message only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejection {
    /// Digital zero or near-silence: a dead, muted or noise-gated input.
    Silent,
    /// Some sound, less than 200 ms of it above the gate: quiet speech or an ordinary quiet room.
    VeryQuiet,
}

impl Levels {
    pub fn silent(&self) -> bool {
        self.voiced_ms < MIN_VOICED_MS
    }

    /// None: the recording is sent. Exactly the recordings [`Levels::silent`] calls silent have a reason.
    pub fn rejection(&self) -> Option<Rejection> {
        match (self.silent(), self.audible_ms >= MIN_VOICED_MS) {
            (false, _) => None,
            (true, true) => Some(Rejection::VeryQuiet),
            (true, false) => Some(Rejection::Silent),
        }
    }

    /// The log line every system writes for every dictation, accepted or not: numbers and
    /// the verdict only. Accepted: it goes to the chosen engine, which may be the one on this computer.
    pub fn log_line(&self) -> String {
        let verdict = match self.rejection() {
            None => "accepted",
            Some(Rejection::VeryQuiet) => "rejected, very quiet",
            Some(Rejection::Silent) => "rejected, silent",
        };
        format!("levels: {}; {verdict}", self.describe())
    }

    /// One line for a log or an error: numbers only, never audio.
    pub fn describe(&self) -> String {
        format!(
            "{} ms of audio, {} ms above {VOICED_DBFS} dBFS, loudest 50 ms {:.1} dBFS, peak {:.1} dBFS, {} ms above {AUDIBLE_DBFS} dBFS",
            self.duration_ms, self.voiced_ms, self.loudest_frame_dbfs, self.peak_dbfs, self.audible_ms
        )
    }
}

fn dbfs(x: f64) -> f64 {
    if x <= 0.0 {
        FLOOR_DBFS
    } else {
        (20.0 * (x / 32768.0).log10()).max(FLOOR_DBFS)
    }
}

fn read_exact_or_eof(r: &mut impl Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

/// A 16-bit PCM WAV's format, and a reader left at the start of its samples. Chunks other
/// than `fmt ` and `data` are skipped; a `data` size of 0 or 0xFFFFFFFF (a recording cut off
/// before its header was finished) means "to the end".
pub struct Pcm<R> {
    pub channels: u16,
    pub rate: u32,
    pub samples: std::io::Take<R>,
}

pub fn wav_pcm<R: Read>(mut r: R) -> Result<Pcm<R>, String> {
    let mut head = [0u8; 12];
    if read_exact_or_eof(&mut r, &mut head).map_err(|e| e.to_string())? < 12 || &head[0..4] != b"RIFF" || &head[8..12] != b"WAVE" {
        return Err("not a RIFF/WAVE file".into());
    }
    let mut format: Option<(u16, u16, u32, u16)> = None; // (tag, channels, rate, bits)
    loop {
        let mut ch = [0u8; 8];
        if read_exact_or_eof(&mut r, &mut ch).map_err(|e| e.to_string())? < 8 {
            return Err("no data chunk".into());
        }
        let size = u32::from_le_bytes([ch[4], ch[5], ch[6], ch[7]]) as u64;
        match &ch[0..4] {
            b"fmt " => {
                let mut f = vec![0u8; size.min(64) as usize];
                read_exact_or_eof(&mut r, &mut f).map_err(|e| e.to_string())?;
                if f.len() < 16 {
                    return Err("short fmt chunk".into());
                }
                std::io::copy(&mut (&mut r).take(size - f.len() as u64 + (size & 1)), &mut std::io::sink()).map_err(|e| e.to_string())?;
                let u16_at = |i: usize| u16::from_le_bytes([f[i], f[i + 1]]);
                format = Some((u16_at(0), u16_at(2), u32::from_le_bytes([f[4], f[5], f[6], f[7]]), u16_at(14)));
            }
            b"data" => {
                let (tag, channels, rate, bits) = format.ok_or("data before fmt")?;
                if !(tag == 1 || tag == 0xFFFE) || bits != 16 || channels == 0 || rate == 0 {
                    return Err(format!("not 16-bit PCM (format {tag}, {bits} bits, {channels} channels, {rate} Hz)"));
                }
                let limit = if size == 0 || size == 0xFFFF_FFFF { u64::MAX } else { size };
                return Ok(Pcm { channels, rate, samples: r.take(limit) });
            }
            _ => {
                std::io::copy(&mut (&mut r).take(size + (size & 1)), &mut std::io::sink()).map_err(|e| e.to_string())?;
            }
        }
    }
}

/// Levels of a 16-bit PCM WAV read from `r` (see [`wav_pcm`] for what is accepted).
pub fn wav_levels(r: impl Read) -> Result<Levels, String> {
    let pcm = wav_pcm(r)?;
    Ok(measure(pcm.samples, pcm.channels as u64, pcm.rate as u64))
}

/// The silence gate's measure, fed in any slices (a recorder's buffers, an encoder's
/// frames): 50 ms frames are cut here, so the verdict does not depend on how the samples
/// arrive. `wav_levels` and the Opus upload (`opus.rs`) both use it, so a recording read
/// once for its upload is measured in the same pass.
pub struct Meter {
    frame_samples: usize,
    per_ms: f64,
    // The frame being filled: its sum of squares and sample count.
    sum: f64,
    count: usize,
    samples: u64,
    peak: f64,
    loudest: f64,
    voiced_samples: u64,
    audible_samples: u64,
}

impl Meter {
    pub fn new(channels: u16, rate: u32) -> Self {
        let per_second = rate as u64 * channels as u64;
        Meter {
            frame_samples: (per_second * FRAME_MS / 1000).max(1) as usize,
            per_ms: per_second as f64 / 1000.0,
            sum: 0.0,
            count: 0,
            samples: 0,
            peak: 0.0,
            loudest: FLOOR_DBFS,
            voiced_samples: 0,
            audible_samples: 0,
        }
    }

    pub fn feed(&mut self, samples: &[i16]) {
        for &s in samples {
            let v = s as f64;
            self.peak = self.peak.max(v.abs());
            self.sum += v * v;
            self.count += 1;
            if self.count == self.frame_samples {
                self.close_frame();
            }
        }
    }

    fn close_frame(&mut self) {
        let count = self.count as u64;
        self.samples += count;
        let frame = dbfs((self.sum / count as f64).sqrt());
        self.loudest = self.loudest.max(frame);
        // A short last frame counts only for the time it covers.
        if frame > VOICED_DBFS {
            self.voiced_samples += count;
        }
        if frame > AUDIBLE_DBFS {
            self.audible_samples += count;
        }
        self.sum = 0.0;
        self.count = 0;
    }

    pub fn finish(mut self) -> Levels {
        if self.count > 0 {
            self.close_frame();
        }
        Levels {
            duration_ms: (self.samples as f64 / self.per_ms) as u64,
            peak_dbfs: dbfs(self.peak),
            loudest_frame_dbfs: self.loudest,
            voiced_ms: (self.voiced_samples as f64 / self.per_ms) as u64,
            audible_ms: (self.audible_samples as f64 / self.per_ms) as u64,
        }
    }
}

fn measure(mut r: impl Read, channels: u64, rate: u64) -> Levels {
    let mut meter = Meter::new(channels as u16, rate as u32);
    let mut buf = vec![0u8; 8192];
    let mut samples = Vec::with_capacity(buf.len() / 2);
    let mut odd: Option<u8> = None;
    loop {
        let n = read_exact_or_eof(&mut r, &mut buf).unwrap_or(0);
        if n == 0 {
            break;
        }
        samples.clear();
        let mut bytes = &buf[..n];
        if let Some(lo) = odd.take() {
            samples.push(i16::from_le_bytes([lo, bytes[0]]));
            bytes = &bytes[1..];
        }
        let (pairs, rest) = bytes.as_chunks::<2>();
        if let [b] = rest {
            odd = Some(*b);
        }
        samples.extend(pairs.iter().map(|s| i16::from_le_bytes(*s)));
        meter.feed(&samples);
        if n < buf.len() {
            break;
        }
    }
    meter.finish()
}

pub fn wav_file_levels(path: &std::path::Path) -> Result<Levels, String> {
    let f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    wav_levels(std::io::BufReader::new(f))
}

// ── Writing a WAV (16 kHz mono 16-bit PCM, the format ChatGPT's transcribe takes) ──
// Moved from windows/inkwire/src/pure.rs (2026-11-28): the recorder on every system writes
// this header, and the pill's level meter reads `peak_level`.

pub const SAMPLE_RATE: u32 = 16_000;
pub const CHANNELS: u16 = 1;
pub const BITS: u16 = 16;
pub const BYTES_PER_SECOND: u32 = SAMPLE_RATE * CHANNELS as u32 * (BITS as u32 / 8);

/// The 44-byte RIFF header for `data_len` bytes of PCM.
pub fn wav_header(data_len: u32) -> [u8; 44] {
    let mut h = [0u8; 44];
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&(36 + data_len).to_le_bytes());
    h[8..12].copy_from_slice(b"WAVE");
    h[12..16].copy_from_slice(b"fmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM
    h[22..24].copy_from_slice(&CHANNELS.to_le_bytes());
    h[24..28].copy_from_slice(&SAMPLE_RATE.to_le_bytes());
    h[28..32].copy_from_slice(&BYTES_PER_SECOND.to_le_bytes());
    h[32..34].copy_from_slice(&(CHANNELS * BITS / 8).to_le_bytes());
    h[34..36].copy_from_slice(&BITS.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data_len.to_le_bytes());
    h
}

/// Peak absolute sample of a little-endian 16-bit PCM buffer, 0.0 to 1.0.
pub fn peak_level(pcm: &[u8]) -> f32 {
    let mut peak: i32 = 0;
    for s in pcm.as_chunks::<2>().0 {
        let v = i16::from_le_bytes(*s) as i32;
        peak = peak.max(v.abs());
    }
    peak as f32 / 32768.0
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A 16 kHz mono WAV of `parts`: (milliseconds, amplitude as a fraction of full scale,
    /// a sine at 440 Hz when > 0).
    pub fn wav(parts: &[(u64, f64)], data_size_field: Option<u32>) -> Vec<u8> {
        let mut pcm = Vec::new();
        let mut t = 0u64;
        for &(ms, amp) in parts {
            for _ in 0..ms * 16 {
                let v = (amp * 32767.0 * (t as f64 * 2.0 * std::f64::consts::PI * 440.0 / 16000.0).sin()) as i16;
                pcm.extend_from_slice(&v.to_le_bytes());
                t += 1;
            }
        }
        let mut w = Vec::new();
        w.extend_from_slice(b"RIFF");
        w.extend_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
        w.extend_from_slice(b"WAVEfmt ");
        w.extend_from_slice(&16u32.to_le_bytes());
        w.extend_from_slice(&1u16.to_le_bytes());
        w.extend_from_slice(&1u16.to_le_bytes());
        w.extend_from_slice(&16000u32.to_le_bytes());
        w.extend_from_slice(&32000u32.to_le_bytes());
        w.extend_from_slice(&2u16.to_le_bytes());
        w.extend_from_slice(&16u16.to_le_bytes());
        // AVAudioRecorder puts a FLLR padding chunk before the data.
        w.extend_from_slice(b"FLLR");
        w.extend_from_slice(&3u32.to_le_bytes());
        w.extend_from_slice(&[0, 0, 0, 0]);
        w.extend_from_slice(b"data");
        w.extend_from_slice(&data_size_field.unwrap_or(pcm.len() as u32).to_le_bytes());
        w.extend_from_slice(&pcm);
        w
    }

    fn levels(parts: &[(u64, f64)]) -> Levels {
        wav_levels(&wav(parts, None)[..]).unwrap()
    }

    #[test]
    fn silence_and_a_dead_microphone_are_silent() {
        let l = levels(&[(3000, 0.0)]);
        assert!(l.silent());
        assert_eq!((l.duration_ms, l.voiced_ms, l.peak_dbfs), (3000, 0, FLOOR_DBFS));
        // room tone at -50 dBFS: quiet, but no voice
        assert!(levels(&[(3000, 0.0045)]).silent());
        // speaking softly (-40 dBFS RMS) is still speech
        assert!(!levels(&[(1000, 0.0), (400, 0.0142), (1000, 0.0)]).silent());
    }

    #[test]
    fn a_short_word_is_speech_a_click_is_not() {
        // a sine's RMS is 3 dB under its amplitude: 0.1 of full scale = -23 dBFS RMS
        assert!(!levels(&[(1000, 0.0), (300, 0.1), (1000, 0.0)]).silent());
        assert!(levels(&[(1000, 0.0), (150, 0.1), (1000, 0.0)]).silent());
        let l = levels(&[(1000, 0.0), (300, 0.1)]);
        assert_eq!(l.voiced_ms, 300);
        assert!((l.loudest_frame_dbfs - -23.0).abs() < 0.2, "{l:?}");
    }

    /// Item 1177's table: what is sent (unchanged since 2026-11-27) and what the person is told. Amplitudes are a
    /// 16 kHz sine's, whose RMS is 3 dB lower; run on macOS, Linux and, under Wine, Windows by each system's gate.
    #[test]
    fn what_is_sent_and_what_the_person_is_told() {
        let at = |db: f64| 10f64.powf((db + 3.01) / 20.0);
        let (none, quiet, sent) = (Some(Rejection::Silent), Some(Rejection::VeryQuiet), None);
        let table: &[(&str, &[(u64, f64)], Option<Rejection>)] = &[
            ("digital zero", &[(3000, 0.0)], none),
            ("near-silence, -85 dBFS (a noise-gated input at rest)", &[(3000, at(-85.0))], none),
            ("near-silence, -68 dBFS", &[(3000, at(-68.0))], none),
            ("steady noise at -60 dBFS (a quiet room)", &[(3000, at(-60.0))], quiet),
            ("steady noise at -55 dBFS", &[(3000, at(-55.0))], quiet),
            ("steady noise at -47 dBFS", &[(3000, at(-47.0))], quiet),
            ("steady noise at -43 dBFS (a loud room): sent, as before", &[(3000, at(-43.0))], sent),
            ("steady noise at -30 dBFS: sent, as before", &[(3000, at(-30.0))], sent),
            ("quiet speech at -52 dBFS over a -82 dBFS floor", &[(800, at(-82.0)), (600, at(-52.0)), (300, at(-82.0)), (700, at(-54.0))], quiet),
            ("the quietest FLEURS clip's level, 200 ms at -62 dBFS", &[(1000, at(-82.0)), (200, at(-62.0)), (1000, at(-82.0))], quiet),
            ("a click in a dead input", &[(1000, 0.0), (100, 0.1), (1000, 0.0)], none),
            ("a click in a quiet room", &[(1000, at(-58.0)), (100, 0.1), (1000, at(-58.0))], quiet),
            ("150 ms of voice in a dead input", &[(1000, 0.0), (150, at(-23.0)), (1000, 0.0)], none),
            ("200 ms at -44 dBFS: sent, as before", &[(1000, 0.0), (200, at(-44.0)), (1000, 0.0)], sent),
            ("normal speech at -20 dBFS", &[(500, at(-60.0)), (900, at(-20.0)), (300, at(-60.0)), (800, at(-24.0))], sent),
        ];
        for (name, parts, want) in table {
            let l = levels(parts);
            assert_eq!(l.rejection(), *want, "{name}: {}", l.describe());
            assert_eq!(l.rejection().is_none(), l.voiced_ms >= 200, "{name}: the gate's own rule decides what is sent");
            let end = match want { None => "; accepted", Some(Rejection::VeryQuiet) => "; rejected, very quiet", Some(Rejection::Silent) => "; rejected, silent" };
            assert!(l.log_line().starts_with("levels: ") && l.log_line().ends_with(end), "{name}: {}", l.log_line());
        }
    }

    #[test]
    fn a_cut_off_header_reads_to_the_end() {
        let w = wav(&[(500, 0.0), (500, 0.2)], Some(0));
        let l = wav_levels(&w[..]).unwrap();
        assert_eq!((l.duration_ms, l.voiced_ms), (1000, 500));
    }

    #[test]
    fn not_a_wav_is_an_error_not_a_verdict() {
        assert!(wav_levels(&b"RIFFdata"[..]).is_err());
        assert!(wav_levels(&b"OggS\0\0"[..]).is_err());
        let mut w = wav(&[(100, 0.1)], None);
        w[34] = 8; // 8 bits per sample
        assert!(wav_levels(&w[..]).unwrap_err().contains("not 16-bit PCM"));
    }

    #[test]
    fn wav_header_fields() {
        let h = wav_header(32_000);
        assert_eq!(&h[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(h[4..8].try_into().unwrap()), 32_036);
        assert_eq!(u32::from_le_bytes(h[24..28].try_into().unwrap()), 16_000);
        assert_eq!(u32::from_le_bytes(h[28..32].try_into().unwrap()), 32_000);
        assert_eq!(u32::from_le_bytes(h[40..44].try_into().unwrap()), 32_000);
    }

    #[test]
    fn peak() {
        let pcm: Vec<u8> = [0i16, -16384, 8000].iter().flat_map(|v| v.to_le_bytes()).collect();
        assert!((peak_level(&pcm) - 0.5).abs() < 1e-6);
    }
}
