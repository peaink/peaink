//! The microphone: 16 kHz mono 16-bit PCM from PipeWire's default source (or a named node),
//! streamed straight into a WAV file whose sizes are written at the stop, with the RMS of each
//! 50 ms chunk kept for the pill's level bars (-60 to 0 dBFS → 0 to 1, the Python client's
//! scale). Nothing is held in memory but the last 24 levels: the Python client kept the whole
//! recording (19 MB for its 10-minute limit) before writing it.
//!
//! Backends ([`Backend`]), chosen by measurement on an XFCE desktop (
//! § Audio, decision 5.8): `pw-record` (a child process, PipeWire's own tool, the Python
//! client's way; links no audio library; the default), `pipewire` (the pipewire crate in a
//! thread, feature `audio-pipewire`, links libpipewire-0.3) and `cpal` (ALSA through
//! PipeWire's ALSA plugin, feature `audio-cpal`, links libasound). The microphone is open only
//! while recording.

use dictation_core::audio::{wav_header, BYTES_PER_SECOND};
use std::collections::VecDeque;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

pub const LEVELS_KEPT: usize = 24;
const CHUNK_BYTES: usize = (BYTES_PER_SECOND / 20) as usize; // 50 ms

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    PwRecord,
    #[cfg(feature = "audio-pipewire")]
    PipeWire,
    #[cfg(feature = "audio-cpal")]
    Cpal,
}

impl Backend {
    /// `pw-record` unless the name picks a backend this build has.
    pub fn named(name: &str) -> Result<Backend, String> {
        match name {
            "" | "pw-record" => Ok(Backend::PwRecord),
            #[cfg(feature = "audio-pipewire")]
            "pipewire" => Ok(Backend::PipeWire),
            #[cfg(feature = "audio-cpal")]
            "cpal" => Ok(Backend::Cpal),
            other => Err(format!("no audio backend {other:?} in this build (pw-record{}{})", if cfg!(feature = "audio-pipewire") { ", pipewire" } else { "" }, if cfg!(feature = "audio-cpal") { ", cpal" } else { "" })),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Options {
    /// A PipeWire node to record from instead of the default source (tests).
    pub target: Option<String>,
    /// Record a sink's monitor (tests: speech played into a null sink).
    pub capture_sink: bool,
}

/// What the capture thread shares with the main loop.
#[derive(Default)]
pub struct Meter {
    pub levels: VecDeque<f32>,
    pub bytes: u64,
    pub error: Option<String>,
    pub ended: bool,
}

/// 0..1 for one chunk of s16 samples: RMS in dBFS, -60 → 0, 0 → 1.
pub fn level(pcm: &[u8]) -> f32 {
    let n = pcm.len() / 2;
    if n == 0 {
        return 0.0;
    }
    let sum: f64 = pcm.as_chunks::<2>().0.iter().map(|c| {
        let s = i16::from_le_bytes(*c) as f64;
        s * s
    }).sum();
    let rms = (sum / n as f64).sqrt();
    let db = 20.0 * (rms.max(1.0) / 32768.0).log10();
    ((db + 60.0) / 60.0).clamp(0.0, 1.0) as f32
}

/// The WAV file and the meter, fed by whichever backend captures.
pub struct Sink {
    file: std::io::BufWriter<std::fs::File>,
    meter: Arc<Mutex<Meter>>,
    carry: Vec<u8>,
}

impl Sink {
    fn create(path: &Path, meter: Arc<Mutex<Meter>>) -> Result<Sink, String> {
        let mut f = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
        f.write_all(&wav_header(0)).map_err(|e| e.to_string())?;
        Ok(Sink { file: std::io::BufWriter::new(f), meter, carry: Vec::with_capacity(CHUNK_BYTES * 2) })
    }

    /// Append PCM; a level per whole 50 ms chunk.
    pub fn push(&mut self, pcm: &[u8]) {
        if let Err(e) = self.file.write_all(pcm) {
            self.meter.lock().unwrap().error.get_or_insert(format!("writing the recording: {e}"));
            return;
        }
        self.carry.extend_from_slice(pcm);
        let mut levels = Vec::new();
        while self.carry.len() >= CHUNK_BYTES {
            levels.push(level(&self.carry[..CHUNK_BYTES]));
            self.carry.drain(..CHUNK_BYTES);
        }
        let mut m = self.meter.lock().unwrap();
        m.bytes += pcm.len() as u64;
        for l in levels {
            if m.levels.len() == LEVELS_KEPT {
                m.levels.pop_front();
            }
            m.levels.push_back(l);
        }
    }

    /// Write the sizes into the header; the data length in bytes.
    fn finish(mut self) -> Result<u64, String> {
        let bytes = self.meter.lock().unwrap().bytes;
        let data = (bytes / 2 * 2).min(u32::MAX as u64 - 36) as u32;
        self.file.flush().map_err(|e| e.to_string())?;
        let mut f = self.file.into_inner().map_err(|e| e.to_string())?;
        f.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
        f.write_all(&wav_header(data)).map_err(|e| e.to_string())?;
        f.sync_data().ok();
        Ok(data as u64)
    }
}

pub(crate) trait Capture: Send {
    fn alive(&mut self) -> bool;
    /// Stop capturing and hand back the sink (all PCM written).
    fn stop(self: Box<Self>) -> Result<Sink, String>;
}

pub struct Recording {
    pub path: PathBuf,
    meter: Arc<Mutex<Meter>>,
    started: Instant,
    capture: Option<Box<dyn Capture>>,
}

impl Recording {
    pub fn start(backend: Backend, path: &Path, opts: &Options) -> Result<Recording, String> {
        let meter = Arc::new(Mutex::new(Meter { levels: VecDeque::from(vec![0.0; LEVELS_KEPT]), ..Default::default() }));
        let sink = Sink::create(path, meter.clone())?;
        let capture: Box<dyn Capture> = match backend {
            Backend::PwRecord => Box::new(PwRecord::start(sink, opts)?),
            #[cfg(feature = "audio-pipewire")]
            Backend::PipeWire => Box::new(crate::audio_pipewire::PwStream::start(sink, opts)?),
            #[cfg(feature = "audio-cpal")]
            Backend::Cpal => Box::new(crate::audio_cpal::CpalStream::start(sink, opts)?),
        };
        Ok(Recording { path: path.to_path_buf(), meter, started: Instant::now(), capture: Some(capture) })
    }

    /// The last `n` levels, oldest first.
    pub fn levels(&self, n: usize) -> Vec<f32> {
        let m = self.meter.lock().unwrap();
        m.levels.iter().skip(m.levels.len().saturating_sub(n)).copied().collect()
    }

    pub fn elapsed(&self) -> f32 {
        self.started.elapsed().as_secs_f32()
    }

    /// False when the capture died by itself (its reason in [`Recording::error`]).
    pub fn alive(&mut self) -> bool {
        let m = self.meter.lock().unwrap();
        if m.ended || m.error.is_some() {
            return false;
        }
        drop(m);
        self.capture.as_mut().is_some_and(|c| c.alive())
    }

    pub fn error(&self) -> Option<String> {
        self.meter.lock().unwrap().error.clone()
    }

    /// Stop, finish the WAV; the seconds of audio in it.
    pub fn stop(mut self) -> Result<(PathBuf, f32), String> {
        let capture = self.capture.take().ok_or("already stopped")?;
        let sink = capture.stop()?;
        let data = sink.finish()?;
        Ok((self.path.clone(), data as f32 / BYTES_PER_SECOND as f32))
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        if let Some(c) = self.capture.take() {
            let _ = c.stop();
        }
    }
}

// ── pw-record: PipeWire's own recorder as a child, its stdout read by a thread ────────────────

struct PwRecord {
    child: std::process::Child,
    pump: Option<std::thread::JoinHandle<Sink>>,
}

impl PwRecord {
    fn start(mut sink: Sink, opts: &Options) -> Result<PwRecord, String> {
        use std::io::Read;
        use std::process::{Command, Stdio};
        let mut cmd = Command::new("pw-record");
        cmd.args(["--raw", "--rate", "16000", "--channels", "1", "--format", "s16", "--latency", "50ms"]);
        if let Some(t) = &opts.target {
            cmd.args(["--target", t]);
        }
        if opts.capture_sink {
            cmd.args(["-P", "{ stream.capture.sink = true }"]);
        }
        let mut child = cmd.arg("-").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("pw-record: {e}"))?;
        let mut out = child.stdout.take().unwrap();
        let mut err = child.stderr.take().unwrap();
        let meter = sink.meter.clone();
        let pump = std::thread::Builder::new()
            .name("pw-record".into())
            .spawn(move || {
                let mut buf = vec![0u8; CHUNK_BYTES];
                loop {
                    match out.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => sink.push(&buf[..n]),
                    }
                }
                let mut e = String::new();
                let _ = err.read_to_string(&mut e);
                let mut m = meter.lock().unwrap();
                m.ended = true;
                let e = e.trim();
                if !e.is_empty() && m.bytes == 0 {
                    m.error.get_or_insert(e.chars().take(300).collect());
                }
                drop(m);
                sink
            })
            .map_err(|e| e.to_string())?;
        Ok(PwRecord { child, pump: Some(pump) })
    }
}

impl Capture for PwRecord {
    fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn stop(mut self: Box<Self>) -> Result<Sink, String> {
        // Stop our own child with SIGINT (pw-record flushes and exits), then SIGTERM.
        let pid = self.child.id() as i32;
        unsafe { libc::kill(pid, libc::SIGINT) };
        let t0 = Instant::now();
        while matches!(self.child.try_wait(), Ok(None)) {
            if t0.elapsed().as_secs() >= 3 {
                unsafe { libc::kill(pid, libc::SIGTERM) };
                let _ = self.child.wait();
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        self.pump.take().unwrap().join().map_err(|_| "the pw-record reader panicked".to_string())
    }
}

/// The name of the input that records (`wpctl inspect`'s node.description), or "".
pub fn input_name(target: Option<&str>) -> String {
    let out = std::process::Command::new("wpctl").args(["inspect", target.unwrap_or("@DEFAULT_AUDIO_SOURCE@")]).stderr(std::process::Stdio::null()).output();
    let Ok(out) = out else { return String::new() };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find(|l| l.contains("node.description") && l.contains('='))
        .map(|l| l.split_once('=').unwrap().1.trim().trim_matches('"').to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_follow_the_python_scale() {
        assert_eq!(level(&[0, 0, 0, 0]), 0.0);
        let full: Vec<u8> = std::iter::repeat([0xff, 0x7f]).take(800).flatten().collect();
        assert!(level(&full) > 0.99);
        // -30 dBFS is half way.
        let a = (32768.0 * 10f64.powf(-30.0 / 20.0)) as i16;
        let half: Vec<u8> = std::iter::repeat(a.to_le_bytes()).take(800).flatten().collect();
        assert!((level(&half) - 0.5).abs() < 0.01);
    }

    #[test]
    fn the_sink_writes_a_wav_with_its_sizes() {
        let p = std::env::temp_dir().join(format!("inkwire-sink-{}.wav", std::process::id()));
        let meter = Arc::new(Mutex::new(Meter::default()));
        let mut s = Sink::create(&p, meter.clone()).unwrap();
        s.push(&vec![1u8; 1000]);
        s.push(&vec![1u8; 2200]);
        assert_eq!(meter.lock().unwrap().levels.len(), 2, "two whole 50 ms chunks");
        assert_eq!(s.finish().unwrap(), 3200);
        let b = std::fs::read(&p).unwrap();
        assert_eq!(b.len(), 44 + 3200);
        assert_eq!(&b[40..44], &3200u32.to_le_bytes());
        let _ = std::fs::remove_file(p);
    }
}
