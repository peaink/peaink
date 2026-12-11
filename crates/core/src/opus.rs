//! The upload in Ogg Opus instead of WAV: the same speech in about an eighth of the bytes.
//!
//! Every Inkwire records 16 kHz mono 16-bit WAV, 32,000 bytes a second, and uploaded it as it
//! was. ChatGPT's transcribe endpoint takes Ogg Opus too, and the Mac has sent it Ogg Opus
//! for every recording over 23 minutes since 2026-11-20: its chunks are cut by
//! `ffmpeg -ac 1 -ar 16000 -c:a libopus -b:a 32k` (`gptTranscribeLong`,
//! `Sources/inkwire/ChatGPTDictation.swift`), measured there at 2.5 % WER on a 57.6-minute
//! interview, and an 8 kb/s Opus copy of a 23-minute clip came back with 3,534 words against
//! the WAV's 3,548 (the ChatGPT dictation spoke, § The length limit). So this encodes what
//! that path sends, at [`BITRATE_BPS`] (32 kb/s), 4,000 bytes a second plus Ogg's framing.
//!
//! The encoder is opus-pure (BSD-3-Clause, pure Rust, no C, no FFI, no dependencies), whose
//! integer path is byte-exact with libopus 1.6.1 (`encode_s16` reproduces `opus_encode`
//! packet for packet, per its README), so Windows and Linux need no libopus and the binary
//! no C toolchain. `Application::Voip` (speech: SILK at wideband), 20 ms frames.
//!
//! Streaming: [`OggOpusStream`] takes PCM in any slices (a recorder's buffers) and writes
//! pages as it goes, so neither a WAV nor the Opus file is ever held in memory. While it
//! encodes it also measures the silence gate's levels ([`crate::audio::Meter`]), so a
//! recording read once for its upload is gated in the same pass. The end is exact (RFC 7845
//! § 4.4): enough silence to flush the encoder's delay, and a final granule that says where
//! the audio stopped, so the file decodes to the recording's length.
//!
//! A shell keeps the WAV until the transcript is in (a failed upload is retried from it),
//! falls back to sending the WAV when encoding fails, and names the Opus file `*.ogg` so the
//! upload's form part says `audio/ogg` (`crate::chatgpt::upload_type`, from the extension).

use crate::audio::{wav_pcm, Levels, Meter};
use opus_pure::{Application, OggOpusWriter, OpusEncoder, OpusHead, MAX_PACKET_BYTES};
use std::io::{Read, Write};
use std::path::Path;

/// What the Mac's long-recording chunks use (`-b:a 32k`), proven on ChatGPT's endpoint.
/// Lower rates were tested and kept out (2026-12-10, night 10): every packet stays SILK
/// wideband down to 16 kb/s, and the bytes fall 24 % at 24 kb/s, 37 % at 20 and 49 % at 16, but
/// in the paired accuracy test (`tool/opus-accuracy/run.ts --complexity 5 --bitrate
/// 32000,24000,20000,16000`, the same 294 test-other utterances and margin as for
/// [`COMPLEXITY`]) each one's word error rate rose: +0.17 points (95 % interval −0.20 to +0.54),
/// +0.20 (−0.17 to +0.58) and +0.33 (−0.08 to +0.76), every upper end past +0.3.
pub const BITRATE_BPS: i32 = 32_000;
/// 5, not libopus's default 9 (2026-12-09, night 9): below 7 the encoder skips its tonality
/// analysis, and at 5 SILK's searches are lighter. Measured on 457 s of real speech (M3 Max,
/// release): 451 → 255 ms of CPU per minute of audio (−43 %), 0.7 % fewer bytes. The paired
/// accuracy test (`tool/opus-accuracy/run.ts`: 294 LibriSpeech test-other utterances through
/// whisper.cpp small.en, margin +0.3 points stated before the run) put complexity 5's word
/// error rate 0.17 points below 9's (95 % interval −0.47 to +0.13); 262 test-clean utterances
/// 0.09 below (−0.34 to +0.09).
pub const COMPLEXITY: i32 = 5;

/// What an encode produced.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Encoded {
    /// The silence gate's levels of the PCM that went in.
    pub levels: Levels,
    /// Bytes written (the Ogg file's size).
    pub bytes: u64,
}

struct Counting<W> {
    inner: W,
    bytes: u64,
}

impl<W: Write> Write for Counting<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.bytes += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// An Ogg Opus file being written from 16-bit PCM pushed in any slices.
pub struct OggOpusStream<W: Write> {
    encoder: OpusEncoder,
    writer: OggOpusWriter<Counting<W>>,
    meter: Meter,
    channels: usize,
    /// Samples per channel in one 20 ms frame.
    frame: usize,
    /// Granule ticks (48 kHz) per input sample.
    ticks: u64,
    pre_skip: u64,
    block: Vec<i16>,
    packet: Vec<u8>,
    /// Sample frames (per channel) pushed so far.
    total: u64,
}

fn err(e: impl std::fmt::Display) -> String {
    format!("Opus: {e}")
}

impl<W: Write> OggOpusStream<W> {
    /// `rate` must be one Opus takes (8, 12, 16, 24 or 48 kHz); `channels` 1 or 2. At
    /// [`BITRATE_BPS`] and [`COMPLEXITY`].
    pub fn new(sink: W, channels: u16, rate: u32) -> Result<Self, String> {
        Self::with_settings(sink, channels, rate, BITRATE_BPS, COMPLEXITY)
    }

    /// [`new`](Self::new) at another bitrate (bits a second) and complexity (0 to 10), for
    /// measuring the trade (examples/upload_cost.rs).
    pub fn with_settings(sink: W, channels: u16, rate: u32, bitrate_bps: i32, complexity: i32) -> Result<Self, String> {
        if ![8_000, 12_000, 16_000, 24_000, 48_000].contains(&rate) || !(1..=2).contains(&channels) {
            return Err(format!("Opus: {rate} Hz with {channels} channels cannot be encoded as it is"));
        }
        let mut encoder = OpusEncoder::new(rate as i32, channels as usize, Application::Voip).map_err(err)?;
        encoder.bitrate_bps = bitrate_bps;
        encoder.complexity = complexity;
        let head = OpusHead::for_encoder(&encoder, rate);
        let pre_skip = u64::from(head.pre_skip);
        let writer = OggOpusWriter::new(Counting { inner: sink, bytes: 0 }, head).map_err(err)?;
        let frame = (rate / 50) as usize;
        Ok(OggOpusStream {
            encoder,
            writer,
            meter: Meter::new(channels, rate),
            channels: channels as usize,
            frame,
            ticks: 48_000 / rate as u64,
            pre_skip,
            block: Vec::with_capacity(frame * channels as usize),
            packet: vec![0u8; MAX_PACKET_BYTES],
            total: 0,
        })
    }

    /// Interleaved samples; a partial frame waits for the next push.
    pub fn push(&mut self, mut pcm: &[i16]) -> Result<(), String> {
        self.meter.feed(pcm);
        self.total += (pcm.len() / self.channels) as u64;
        let per_frame = self.frame * self.channels;
        while !pcm.is_empty() {
            let take = (per_frame - self.block.len()).min(pcm.len());
            self.block.extend_from_slice(&pcm[..take]);
            pcm = &pcm[take..];
            if self.block.len() == per_frame {
                self.encode_block(None)?;
            }
        }
        Ok(())
    }

    fn encode_block(&mut self, last_duration: Option<u32>) -> Result<(), String> {
        let n = self.encoder.encode_s16(&self.block, self.frame, &mut self.packet).map_err(err)?;
        match last_duration {
            Some(d) => self.writer.write_packet_with_duration(&self.packet[..n], d),
            None => self.writer.write_packet(&self.packet[..n]),
        }
        .map_err(err)?;
        self.block.clear();
        Ok(())
    }

    /// Flush the encoder's delay with silence, end the file exactly where the audio stopped,
    /// and return the levels and the file's size with the sink.
    pub fn finish(mut self) -> Result<(Encoded, W), String> {
        let per_frame = self.frame * self.channels;
        // The encoder runs pre_skip (48 kHz ticks) behind its input: that much silence, in
        // input samples, flushes it; then whole frames, since Opus has no partial ones.
        let flush = self.pre_skip.div_ceil(self.ticks);
        let buffered = (self.block.len() / self.channels) as u64;
        let frames = (buffered + flush).div_ceil(self.frame as u64).max(1);
        let final_granule = self.pre_skip + self.total * self.ticks;
        for i in 0..frames {
            self.block.resize(per_frame, 0);
            if i + 1 == frames {
                let granule = self.writer.granule().max(0) as u64;
                let d = final_granule.saturating_sub(granule);
                self.encode_block(Some(d as u32))?;
            } else {
                self.encode_block(None)?;
            }
        }
        let levels = self.meter.finish();
        let sink = self.writer.finish().map_err(err)?;
        let bytes = sink.bytes;
        Ok((Encoded { levels, bytes }, sink.inner))
    }
}

/// Encode a 16-bit PCM WAV read from `r` into Ogg Opus on `w`, streaming.
pub fn wav_to_ogg_opus<W: Write>(r: impl Read, w: W) -> Result<(Encoded, W), String> {
    let mut pcm = wav_pcm(r)?;
    let mut stream = OggOpusStream::new(w, pcm.channels, pcm.rate)?;
    let mut buf = vec![0u8; 16 * 1024];
    let mut samples: Vec<i16> = Vec::with_capacity(buf.len() / 2);
    let mut odd: Option<u8> = None;
    loop {
        let n = pcm.samples.read(&mut buf).map_err(|e| e.to_string())?;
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
        stream.push(&samples)?;
    }
    stream.finish()
}

/// [`wav_to_ogg_opus`] from one file to another; the output is removed when encoding fails.
pub fn wav_file_to_ogg_opus(wav: &Path, out: &Path) -> Result<Encoded, String> {
    let run = || -> Result<Encoded, String> {
        let r = std::io::BufReader::new(std::fs::File::open(wav).map_err(|e| format!("{}: {e}", wav.display()))?);
        let f = std::fs::File::create(out).map_err(|e| format!("{}: {e}", out.display()))?;
        let (enc, w) = wav_to_ogg_opus(r, std::io::BufWriter::new(f))?;
        w.into_inner().map_err(|e| format!("{}: {e}", out.display()))?.sync_all().ok();
        Ok(enc)
    };
    let result = run();
    if result.is_err() {
        let _ = std::fs::remove_file(out);
    }
    result
}

/// A 16-bit PCM WAV that another program is still writing (the Mac's AVAudioRecorder), encoded
/// into Ogg Opus as it grows, so the upload is ready the moment the recording stops (2026-11-29).
///
/// [`poll`](Self::poll) reads whatever whole samples were appended since the last call;
/// [`finish`](Self::finish) reads the rest, up to the data size the finished header gives (or to
/// the end of the file when the writer never filled it in, as a recorder that was not stopped
/// leaves it), and ends the Ogg file. The bytes are the same as [`wav_file_to_ogg_opus`] on the
/// finished WAV, however the polls fall. A tail dropped without `finish` (a cancelled
/// recording), or one whose encode failed, removes its output, so a shell falls back to the WAV.
#[cfg(unix)]
pub struct WavTail {
    wav: std::fs::File,
    out: std::path::PathBuf,
    stream: Option<OggOpusStream<std::io::BufWriter<std::fs::File>>>,
    /// Where the samples start in the WAV, once its header is complete; and the frame size.
    data_start: Option<(u64, u64)>,
    /// Bytes of samples consumed so far.
    consumed: u64,
    failed: Option<String>,
    buf: Vec<u8>,
    samples: Vec<i16>,
}

/// Header bytes read to find the data chunk: AVAudioRecorder's samples start at 4,096.
#[cfg(unix)]
const TAIL_HEADER_BYTES: usize = 64 * 1024;

#[cfg(unix)]
impl WavTail {
    /// Opens `wav` for reading (it must exist; its header may still be incomplete). `out` is
    /// created when the header is first complete.
    pub fn open(wav: &Path, out: &Path) -> Result<Self, String> {
        let f = std::fs::File::open(wav).map_err(|e| format!("{}: {e}", wav.display()))?;
        Ok(WavTail { wav: f, out: out.to_path_buf(), stream: None, data_start: None, consumed: 0, failed: None, buf: vec![0u8; 64 * 1024], samples: Vec::new() })
    }

    /// The header, once it holds a data chunk: (where the samples start, the data size it
    /// declares or None while unset, bytes per sample frame, channels, rate).
    #[allow(clippy::type_complexity)] // the five fields are named in the line above, read once by the caller
    fn header(&self) -> Result<Option<(u64, Option<u64>, u64, u16, u32)>, String> {
        use std::os::unix::fs::FileExt;
        let mut head = vec![0u8; TAIL_HEADER_BYTES];
        let n = self.wav.read_at(&mut head, 0).map_err(|e| e.to_string())?;
        head.truncate(n);
        let mut c = std::io::Cursor::new(head);
        match wav_pcm(&mut c) {
            Ok(pcm) => {
                let limit = pcm.samples.limit();
                let start = pcm.samples.into_inner().position();
                Ok(Some((start, (limit != u64::MAX).then_some(limit), 2 * u64::from(pcm.channels), pcm.channels, pcm.rate)))
            }
            // Still being written: no data chunk yet.
            Err(e) if e == "no data chunk" || e == "not a RIFF/WAVE file" && n < 12 => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Encodes the whole samples appended since the last call. An error is kept: `finish`
    /// then fails and the output is removed.
    pub fn poll(&mut self) -> Result<(), String> {
        self.advance(None)
    }

    fn advance(&mut self, end: Option<u64>) -> Result<(), String> {
        if let Some(e) = &self.failed {
            return Err(e.clone());
        }
        let r = self.advance_inner(end);
        if let Err(e) = &r {
            self.failed = Some(e.clone());
        }
        r
    }

    fn advance_inner(&mut self, end: Option<u64>) -> Result<(), String> {
        use std::os::unix::fs::FileExt;
        if self.data_start.is_none() {
            let Some((start, _, frame, channels, rate)) = self.header()? else { return Ok(()) };
            let f = std::fs::File::create(&self.out).map_err(|e| format!("{}: {e}", self.out.display()))?;
            self.stream = Some(OggOpusStream::new(std::io::BufWriter::new(f), channels, rate)?);
            self.data_start = Some((start, frame));
        }
        let (start, frame) = self.data_start.expect("set above");
        let len = self.wav.metadata().map_err(|e| e.to_string())?.len();
        let end = end.unwrap_or(len).min(len);
        let avail = end.saturating_sub(start + self.consumed);
        let mut todo = avail - avail % frame;
        while todo > 0 {
            let want = (todo as usize).min(self.buf.len());
            let n = self.wav.read_at(&mut self.buf[..want], start + self.consumed).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            let n = n - n % 2;
            self.samples.clear();
            self.samples.extend(self.buf[..n].as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)));
            self.stream.as_mut().expect("set with data_start").push(&self.samples)?;
            self.consumed += n as u64;
            todo -= n as u64;
        }
        Ok(())
    }

    /// Reads the rest (the finished header's data size, else to the end of the file) and ends
    /// the Ogg file: its levels and size. On any failure the output is removed.
    pub fn finish(mut self) -> Result<Encoded, String> {
        let r = (|| {
            let (start, size) = match self.header()? {
                Some((start, size, ..)) => (start, size),
                None => return Err("the recording never got a data chunk".to_string()),
            };
            self.advance(size.map(|s| start + s))?;
            let stream = self.stream.take().ok_or("the recording never got a data chunk")?;
            let (enc, w) = stream.finish()?;
            w.into_inner().map_err(|e| format!("{}: {e}", self.out.display()))?;
            Ok(enc)
        })();
        if r.is_err() {
            let _ = std::fs::remove_file(&self.out);
        }
        self.data_start = None; // finished: Drop leaves a good file alone
        r
    }
}

#[cfg(unix)]
impl Drop for WavTail {
    fn drop(&mut self) {
        // Dropped before finish (a cancelled recording): no half-written upload is left.
        if self.data_start.is_some() {
            self.stream = None;
            let _ = std::fs::remove_file(&self.out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opus_pure::{OggOpusReader, Trim};

    /// 16 kHz mono: a voiced-sounding signal (two harmonics with a slow envelope), `ms` long.
    fn speechy(ms: usize) -> Vec<i16> {
        (0..ms * 16)
            .map(|i| {
                let t = i as f64 / 16_000.0;
                let env = 0.5 + 0.5 * (2.0 * std::f64::consts::PI * 3.0 * t).sin();
                let v = env * (0.4 * (2.0 * std::f64::consts::PI * 220.0 * t).sin() + 0.2 * (2.0 * std::f64::consts::PI * 660.0 * t).sin());
                (v * 32767.0 * 0.5) as i16
            })
            .collect()
    }

    fn wav_of(samples: &[i16]) -> Vec<u8> {
        let mut v = crate::audio::wav_header((samples.len() * 2) as u32).to_vec();
        for s in samples {
            v.extend_from_slice(&s.to_le_bytes());
        }
        v
    }

    /// Decode with opus-pure's reader, trimmed as RFC 7845 says a player must.
    fn decode(ogg: &[u8]) -> Vec<i16> {
        let mut r = OggOpusReader::new(ogg).unwrap();
        let mut dec = r.head().decoder(16_000).unwrap();
        let mut trim = Trim::new(r.head(), 16_000, 1).unwrap();
        let mut out = Vec::new();
        let mut pcm = vec![0i16; opus_pure::MAX_PACKET_SAMPLES];
        while let Some(p) = r.read_packet().unwrap() {
            let n = dec.decode_s16(&p.data, opus_pure::MAX_PACKET_SAMPLES, &mut pcm).unwrap();
            out.extend_from_slice(trim.keep(&p, &pcm[..n]));
        }
        out
    }

    /// AVAudioRecorder's WAV while it records: JUNK, fmt, FLLR padding to 4,096, data of size 0.
    #[cfg(unix)]
    fn recorder_header(data_size: u32) -> Vec<u8> {
        let mut v = b"RIFF".to_vec();
        v.extend_from_slice(&(if data_size == 0 { 4088 } else { 4088 + data_size }).to_le_bytes());
        v.extend_from_slice(b"WAVEJUNK");
        v.extend_from_slice(&28u32.to_le_bytes());
        v.extend_from_slice(&[0u8; 28]);
        v.extend_from_slice(b"fmt ");
        v.extend_from_slice(&16u32.to_le_bytes());
        v.extend_from_slice(&[1, 0, 1, 0]);
        v.extend_from_slice(&16_000u32.to_le_bytes());
        v.extend_from_slice(&32_000u32.to_le_bytes());
        v.extend_from_slice(&[2, 0, 16, 0]);
        v.extend_from_slice(b"FLLR");
        v.extend_from_slice(&4008u32.to_le_bytes());
        v.extend_from_slice(&[0u8; 4008]);
        v.extend_from_slice(b"data");
        v.extend_from_slice(&data_size.to_le_bytes());
        assert_eq!(v.len(), 4096);
        v
    }

    #[cfg(unix)]
    fn tail_dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("inkwire-tail-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Grows a recorder-shaped WAV in uneven pieces (odd byte counts, a half sample left over)
    /// with polls between, then finishes it with (`finalize`) or without the data size filled in:
    /// the same bytes as encoding the finished file in one go.
    #[cfg(unix)]
    fn tail_case(name: &str, finalize: bool) {
        use std::io::{Seek, SeekFrom, Write};
        let d = tail_dir(name);
        let (wav, ogg, whole) = (d.join("rec.wav"), d.join("rec.ogg"), d.join("whole.ogg"));
        let pcm: Vec<u8> = speechy(3_170).iter().flat_map(|s| s.to_le_bytes()).collect();
        let mut f = std::fs::File::create(&wav).unwrap();
        let mut tail = WavTail::open(&wav, &ogg).unwrap();
        tail.poll().unwrap(); // empty file: nothing yet
        assert!(!ogg.exists());
        f.write_all(&recorder_header(0)[..100]).unwrap();
        tail.poll().unwrap(); // half a header
        f.write_all(&recorder_header(0)[100..]).unwrap();
        let mut at = 0;
        for piece in [1usize, 999, 4_097, 33, 20_001, 7].iter().cycle() {
            if at >= pcm.len() {
                break;
            }
            let n = (*piece).min(pcm.len() - at);
            f.write_all(&pcm[at..at + n]).unwrap();
            at += n;
            tail.poll().unwrap();
        }
        if finalize {
            f.seek(SeekFrom::Start(0)).unwrap();
            f.write_all(&recorder_header(pcm.len() as u32)[..]).unwrap();
        }
        drop(f);
        let enc = tail.finish().unwrap();
        let mut whole_wav = recorder_header(pcm.len() as u32);
        whole_wav.extend_from_slice(&pcm);
        std::fs::write(d.join("whole.wav"), &whole_wav).unwrap();
        let want = wav_file_to_ogg_opus(&d.join("whole.wav"), &whole).unwrap();
        assert_eq!(std::fs::read(&ogg).unwrap(), std::fs::read(&whole).unwrap(), "same bytes as the finished file encoded at once");
        assert_eq!(enc, want);
        assert_eq!(decode(&std::fs::read(&ogg).unwrap()).len(), pcm.len() / 2, "decodes to the recording's length");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_growing_recording_encodes_to_the_same_bytes() {
        tail_case("final", true);
    }

    #[cfg(unix)]
    #[test]
    fn a_recording_whose_header_was_never_finished_still_encodes_whole() {
        tail_case("unfinished", false);
    }

    #[cfg(unix)]
    #[test]
    fn a_dropped_tail_leaves_no_upload_and_a_bad_file_fails() {
        let d = tail_dir("drop");
        let (wav, ogg) = (d.join("rec.wav"), d.join("rec.ogg"));
        let mut v = recorder_header(0);
        v.extend_from_slice(&[0u8; 3_200]);
        std::fs::write(&wav, &v).unwrap();
        let mut tail = WavTail::open(&wav, &ogg).unwrap();
        tail.poll().unwrap();
        assert!(ogg.exists());
        drop(tail);
        assert!(!ogg.exists(), "a cancelled recording leaves no Ogg file");
        std::fs::write(&wav, b"RIFF\0\0\0\0WAVEnot a wav at all, but long enough").unwrap();
        let tail = WavTail::open(&wav, &ogg).unwrap();
        assert!(tail.finish().is_err());
        assert!(!ogg.exists());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn an_eighth_of_the_bytes_and_the_same_length_back() {
        let pcm = speechy(10_000);
        let wav = wav_of(&pcm);
        let (enc, ogg) = wav_to_ogg_opus(&wav[..], Vec::new()).unwrap();
        assert_eq!(enc.bytes as usize, ogg.len());
        assert_eq!(&ogg[0..4], b"OggS");
        // 32 kb/s for 10 s is at most 40,000 bytes of packets; Ogg pages add a little. Two steady
        // tones are cheap for SILK's VBR: 20,662 bytes at complexity 5, every packet SILK. At 9
        // the tonality analysis took them for music and sent 484 of 501 packets as CELT at the
        // full rate (41,899 bytes); real speech stays SILK at both (0.7 % of packets were CELT at 9).
        assert!(ogg.len() < 46_000 && ogg.len() > 15_000, "{} bytes", ogg.len());
        assert!(ogg.len() * 7 < wav.len(), "{} vs {}", ogg.len(), wav.len());
        let back = decode(&ogg);
        assert_eq!(back.len(), pcm.len(), "decodes to the recording's exact length");
        // Same levels as the silence gate's own reading of the WAV.
        assert_eq!(enc.levels, crate::audio::wav_levels(&wav[..]).unwrap());
    }

    #[test]
    fn the_signal_survives() {
        let pcm = speechy(3_000);
        let (_, ogg) = wav_to_ogg_opus(&wav_of(&pcm)[..], Vec::new()).unwrap();
        let back = decode(&ogg);
        // A lossy codec: compare energy and correlation, not samples.
        let dot: f64 = pcm.iter().zip(&back).map(|(a, b)| *a as f64 * *b as f64).sum();
        let ea: f64 = pcm.iter().map(|a| (*a as f64).powi(2)).sum();
        let eb: f64 = back.iter().map(|b| (*b as f64).powi(2)).sum();
        let corr = dot / (ea.sqrt() * eb.sqrt());
        assert!(corr > 0.9, "correlation {corr:.3}");
        assert!((eb / ea - 1.0).abs() < 0.25, "energy ratio {:.3}", eb / ea);
    }

    #[test]
    fn pushes_of_any_size_give_the_same_file() {
        let pcm = speechy(1_234);
        let whole = {
            let mut s = OggOpusStream::new(Vec::new(), 1, 16_000).unwrap();
            s.push(&pcm).unwrap();
            s.finish().unwrap()
        };
        let pieces = {
            let mut s = OggOpusStream::new(Vec::new(), 1, 16_000).unwrap();
            for c in pcm.chunks(37) {
                s.push(c).unwrap();
            }
            s.finish().unwrap()
        };
        assert_eq!(whole.1, pieces.1);
        assert_eq!(whole.0, pieces.0);
        // An odd split of the WAV's bytes reads the same samples.
        let wav = wav_of(&pcm);
        struct Dribble<'a>(&'a [u8]);
        impl Read for Dribble<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let n = self.0.len().min(buf.len()).min(333);
                buf[..n].copy_from_slice(&self.0[..n]);
                self.0 = &self.0[n..];
                Ok(n)
            }
        }
        assert_eq!(wav_to_ogg_opus(Dribble(&wav), Vec::new()).unwrap().1, whole.1);
    }

    #[test]
    fn silence_and_tiny_inputs_still_make_a_valid_file() {
        for ms in [0usize, 1, 19, 20, 21] {
            let pcm = vec![0i16; ms * 16];
            let (enc, ogg) = wav_to_ogg_opus(&wav_of(&pcm)[..], Vec::new()).unwrap();
            assert!(enc.levels.silent());
            assert_eq!(decode(&ogg).len(), pcm.len(), "{ms} ms");
        }
    }

    #[test]
    fn what_opus_cannot_take_is_refused_so_the_wav_is_sent() {
        let mut w = crate::audio::wav_header(4).to_vec();
        w[24..28].copy_from_slice(&44_100u32.to_le_bytes());
        w.extend_from_slice(&[0, 0, 0, 0]);
        assert!(wav_to_ogg_opus(&w[..], Vec::new()).unwrap_err().contains("44100 Hz"));
        assert!(wav_to_ogg_opus(&b"not a wav"[..], Vec::new()).is_err());
        let d = std::env::temp_dir().join(format!("inkwire-opus-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let (bad, out) = (d.join("bad.wav"), d.join("bad.ogg"));
        std::fs::write(&bad, &w).unwrap();
        assert!(wav_file_to_ogg_opus(&bad, &out).is_err());
        assert!(!out.exists(), "a failed encode leaves no file behind");
        let good = d.join("good.wav");
        std::fs::write(&good, wav_of(&speechy(500))).unwrap();
        let enc = wav_file_to_ogg_opus(&good, &out).unwrap();
        assert_eq!(std::fs::metadata(&out).unwrap().len(), enc.bytes);
        let _ = std::fs::remove_dir_all(&d);
    }
}
