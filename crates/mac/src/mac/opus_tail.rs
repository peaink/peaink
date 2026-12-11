//! The Ogg Opus copy of a WAV that is still being written (OpusUpload.swift's GPTOpusTail):
//! dictation-core's `WavTail` polled once a second on a thread of its own, finished after the
//! writer stopped. Its file is about an eighth of the WAV's bytes, and is what a dictation of at
//! most one request uploads; `DICTATION_GPT_UPLOAD=wav` sends the WAV. Past one request's audio the
//! copy is dropped (the WAV is chunked by ffmpeg then). Any failure falls back to the WAV.

use super::counters::log;
use dictation_core::opus::WavTail;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

pub fn uploads_opus() -> bool {
    dictation_core::env::var("DICTATION_GPT_UPLOAD").as_deref() != Ok("wav")
}

struct Shared {
    tail: Mutex<Option<WavTail>>,
    stop: AtomicBool,
    wake: Condvar,
}

pub struct OpusTail {
    pub ogg: PathBuf,
    wav: PathBuf,
    shared: Arc<Shared>,
    /// --probe-opus-dictation only: where finish() copies the finished Ogg file.
    pub probe_copy: Option<PathBuf>,
}

fn name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

impl OpusTail {
    /// None when the encoder cannot start (the WAV is uploaded then). `wav` must exist.
    pub fn start(wav: &Path) -> Option<OpusTail> {
        let ogg = wav.with_extension("ogg");
        let tail = WavTail::open(wav, &ogg).ok()?;
        let shared = Arc::new(Shared { tail: Mutex::new(Some(tail)), stop: AtomicBool::new(false), wake: Condvar::new() });
        let (s, w) = (shared.clone(), wav.to_path_buf());
        let max_bytes = 4096 + (super::gpt::SINGLE_REQUEST_S * 32_000.0) as u64;
        std::thread::Builder::new()
            .name("inkwire-opus-tail".into())
            .spawn(move || {
                let mut g = s.tail.lock().unwrap_or_else(|e| e.into_inner());
                while !s.stop.load(Ordering::SeqCst) {
                    g = s.wake.wait_timeout(g, Duration::from_secs(1)).unwrap_or_else(|e| e.into_inner()).0;
                    if s.stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let Some(t) = g.as_mut() else { break };
                    let size = std::fs::metadata(&w).map(|m| m.len()).unwrap_or(0);
                    let why = if size > max_bytes {
                        Some("longer than one request: its chunks are cut from the WAV")
                    } else if t.poll().is_err() {
                        Some("the encoder failed")
                    } else {
                        None
                    };
                    if let Some(why) = why {
                        *g = None;
                        log(&format!("[gpt-dictate] Ogg Opus copy of {} dropped ({why}): the WAV is uploaded", name(&w)));
                        break;
                    }
                }
            })
            .ok()?;
        Some(OpusTail { ogg, wav: wav.to_path_buf(), shared, probe_copy: None })
    }

    /// After the writer stopped: encodes the rest and ends the file. The Ogg file to upload, or
    /// None (then the WAV). Blocking.
    pub fn finish(&self) -> Option<PathBuf> {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.wake.notify_all();
        let tail = self.shared.tail.lock().unwrap_or_else(|e| e.into_inner()).take()?;
        let t0 = std::time::Instant::now();
        match tail.finish() {
            Ok(enc) => {
                let wav_bytes = std::fs::metadata(&self.wav).map(|m| m.len()).unwrap_or(0);
                let stem = self.wav.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                log(&format!("[gpt-dictate] {stem}: Ogg Opus {} bytes to upload (WAV {wav_bytes}), the rest encoded in {:.1} ms", enc.bytes, t0.elapsed().as_secs_f64() * 1000.0));
                if let Some(c) = &self.probe_copy {
                    let _ = std::fs::copy(&self.ogg, c);
                }
                Some(self.ogg.clone())
            }
            Err(e) => {
                log(&format!("[gpt-dictate] Ogg Opus copy of {} failed ({e}): the WAV is uploaded", name(&self.wav)));
                None
            }
        }
    }

    /// A discarded recording: stops and removes the Ogg file (WavTail removes it on drop).
    pub fn cancel(&self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.wake.notify_all();
        self.shared.tail.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
}

impl Drop for OpusTail {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// A dictation's transcription (gptTranscribeDictation): the Ogg copy finished and sent when
/// there is one, deleted afterwards.
pub fn transcribe_dictation(wav: &Path, opus: Option<&OpusTail>, progress: &(dyn Fn(usize, usize) + Sync)) -> Result<super::gpt::Long, dictation_core::transcriber::Error> {
    let ogg = opus.and_then(OpusTail::finish);
    let r = super::gpt::transcribe_any(wav, ogg.as_deref(), progress);
    if let Some(o) = ogg {
        let _ = std::fs::remove_file(o);
    }
    r
}
