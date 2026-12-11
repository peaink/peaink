//! Record the default microphone to a WAV file, 16 kHz mono 16-bit (the format
//! ChatGPT's transcribe takes), through the waveIn API: Windows' audio engine converts
//! from the device's own format, so there is no resampler here. Eight 100 ms buffers
//! are recycled and each is appended to the file as it fills, so memory stays flat
//! however long the recording runs. The recorder thread exists only while recording.
//!
//! With `opus`, each buffer is also encoded as it arrives into an Ogg Opus copy beside the
//! WAV (`<name>.ogg`, dictation-core's `opus`: 32 kb/s, about an eighth of the bytes), which
//! is what gets uploaded: about 0.4 ms of encoding per 100 ms buffer on the recorder thread
//! (measured on an M3 Max: 235 times real time at complexity 5), so nothing is left to encode
//! when the recording stops. The copy is written as `<name>.ogg.part` and renamed only when
//! complete; any encoder error drops it (logged) and the WAV is sent instead.
//!
//! `start` returns only once the first buffer of sound has arrived, so the start sound
//! and the red pill mean the microphone is live, however long a cold device takes to
//! wake; the log records how long that was ("microphone live N ms after start"; 22 ms
//! on the ASUS Zenbook S 14, 2026-11-26).
//!
//! THE TEST INPUT (validate-live's scratch resident only: `DICTATION_TEST_INPUT_WAV` with
//! `DICTATION_TEST_TAGGED_TRIGGERS=1`, ../../inkwire/src/config.rs § THE TEST HOOK): with
//! `test_wav`, no device is opened; the file is read in the same 100 ms buffers at real-time
//! pace (test_input.rs), then silence until the stop, into the same `Sink` the microphone feeds.

use dictation_core::audio::{peak_level, wav_header, BYTES_PER_SECOND, CHANNELS, SAMPLE_RATE};
use dictation_core::opus::OggOpusStream;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Media::Audio::*;
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

/// The last 100 ms buffer's peak level (0..1, f32 bits), for the pill's level bars; 0 when idle.
pub static LEVEL: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

const BUFFERS: usize = 8;
const BUFFER_BYTES: usize = (BYTES_PER_SECOND / 10) as usize; // 100 ms

pub struct Recording {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<Result<(PathBuf, f32, f32), String>>,
}

impl Recording {
    /// `test_wav`: the scratch resident's test input instead of the microphone (module header).
    pub fn start(dir: &Path, opus: bool, test_wav: Option<&Path>) -> Result<Recording, String> {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let path = dir.join(format!("dictation-{}.wav", dictation_core::time::Clock::now_unix_ms(&dictation_core::time::SystemClock)));
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::channel();
        let stop2 = stop.clone();
        let test_wav = test_wav.map(Path::to_path_buf);
        let thread = std::thread::spawn(move || match test_wav {
            Some(w) => record_file(path, &w, opus, stop2, ready_tx),
            None => record(path, opus, stop2, ready_tx),
        });
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Recording { stop, thread }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => Err("recorder thread ended".into()),
        }
    }

    /// Stop and finish the file: (path, seconds of audio, peak level 0..1).
    pub fn stop(self) -> Result<(PathBuf, f32), String> {
        self.stop.store(true, Ordering::SeqCst);
        let (path, seconds, peak) = self.thread.join().map_err(|_| "recorder thread panicked".to_string())??;
        crate::logf!("[audio] {:.1} s recorded, peak level {:.3}", seconds, peak);
        Ok((path, seconds))
    }
}

type OpusCopy = OggOpusStream<std::io::BufWriter<std::fs::File>>;

/// The Ogg Opus copy's encoder, writing `<name>.ogg.part`; None (logged) when it cannot start.
fn opus_copy(wav: &Path) -> Option<(OpusCopy, PathBuf)> {
    let part = wav.with_extension("ogg.part");
    let made = std::fs::File::create(&part)
        .map_err(|e| e.to_string())
        .and_then(|f| OggOpusStream::new(std::io::BufWriter::new(f), CHANNELS, SAMPLE_RATE));
    match made {
        Ok(enc) => Some((enc, part)),
        Err(e) => {
            crate::logf!("[audio] no Opus copy ({e}): the WAV will be sent");
            let _ = std::fs::remove_file(&part);
            None
        }
    }
}

/// Where every 100 ms buffer goes, from the microphone or the test input: the WAV, the Ogg
/// Opus copy, the level, the peak.
struct Sink {
    path: PathBuf,
    file: std::fs::File,
    copy: Option<(OpusCopy, PathBuf)>,
    samples: Vec<i16>,
    data_len: u64,
    peak: f32,
    write_err: Option<String>,
}

impl Sink {
    fn create(path: PathBuf) -> Result<Sink, String> {
        let mut file = std::fs::File::create(&path).map_err(|e| e.to_string())?;
        let _ = file.write_all(&wav_header(0));
        Ok(Sink { path, file, copy: None, samples: Vec::with_capacity(BUFFER_BYTES / 2), data_len: 0, peak: 0.0, write_err: None })
    }

    /// Starts the Opus copy, once the source is live (as before).
    fn start_copy(&mut self, opus: bool) {
        self.copy = if opus { opus_copy(&self.path) } else { None };
    }

    fn push(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let level = peak_level(data);
        LEVEL.store(level.to_bits(), Ordering::Relaxed);
        self.peak = self.peak.max(level);
        if let Err(e) = self.file.write_all(data) {
            self.write_err.get_or_insert(e.to_string());
        }
        let samples = &mut self.samples;
        let failed = self.copy.as_mut().and_then(|(enc, _)| {
            samples.clear();
            samples.extend(data.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)));
            enc.push(samples).err()
        });
        if let Some(e) = failed {
            crate::logf!("[audio] Opus copy dropped ({e}): the WAV will be sent");
            if let Some((_, part)) = self.copy.take() {
                let _ = std::fs::remove_file(part);
            }
        }
        self.data_len += data.len() as u64;
    }

    /// Finishes both files: (path, seconds of audio, peak level 0..1).
    fn finish(self) -> Result<(PathBuf, f32, f32), String> {
        let Sink { path, mut file, copy, data_len, peak, write_err, .. } = self;
        LEVEL.store(0, Ordering::Relaxed);
        // The Opus copy first: a WAV that cannot be finished below fails the recording, and
        // then neither file may be left behind.
        if let Some((enc, part)) = copy {
            let done = enc.finish().and_then(|(e, w)| {
                w.into_inner().map_err(|e| e.to_string())?;
                std::fs::rename(&part, path.with_extension("ogg")).map_err(|e| e.to_string())?;
                Ok(e.bytes)
            });
            match done {
                Ok(bytes) => crate::logf!("[audio] Ogg Opus copy {bytes} bytes for {data_len} bytes of PCM"),
                Err(e) => {
                    crate::logf!("[audio] Opus copy failed at the end ({e}): the WAV will be sent");
                    let _ = std::fs::remove_file(&part);
                }
            }
        }
        let len32 = data_len.min(u32::MAX as u64 - 36) as u32;
        let finished = (|| {
            file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
            file.write_all(&wav_header(len32)).map_err(|e| e.to_string())?;
            file.sync_all().map_err(|e| e.to_string())?;
            match write_err {
                Some(e) => Err(format!("writing the recording failed: {e}")),
                None => Ok(()),
            }
        })();
        if let Err(e) = finished {
            let _ = std::fs::remove_file(path.with_extension("ogg"));
            return Err(e);
        }
        Ok((path, data_len as f32 / BYTES_PER_SECOND as f32, peak))
    }
}

/// The test input: the file at real-time pace in 100 ms buffers, then silence, until the stop.
fn record_file(path: PathBuf, wav: &Path, opus: bool, stop: Arc<AtomicBool>, ready: mpsc::Sender<Result<(), String>>) -> Result<(PathBuf, f32, f32), String> {
    let opened = crate::test_input::TestInput::open(wav).and_then(|i| Sink::create(path).map(|s| (i, s)));
    let (mut input, mut sink) = match opened {
        Ok(x) => x,
        Err(e) => {
            let _ = ready.send(Err(e.clone()));
            return Err(e);
        }
    };
    crate::logf!("[audio] microphone live 0 ms after start (test input: DICTATION_TEST_INPUT_WAV, no device opened)");
    let _ = ready.send(Ok(()));
    sink.start_copy(opus);
    let mut buf = vec![0u8; BUFFER_BYTES];
    let t0 = std::time::Instant::now();
    let mut sent: u64 = 0;
    let mut logged_end = false;
    while !stop.load(Ordering::SeqCst) {
        // Buffer n is due at n x 100 ms, as a device delivers them.
        if let Some(wait) = std::time::Duration::from_millis(100 * sent).checked_sub(t0.elapsed()) {
            std::thread::sleep(wait.min(std::time::Duration::from_millis(100)));
            continue;
        }
        input.fill(&mut buf);
        sink.push(&buf);
        sent += 1;
        if input.ended() && !logged_end {
            logged_end = true;
            crate::logf!("[audio] test input ended after {:.1} s; silence until the stop", sent as f32 / 10.0);
        }
    }
    sink.finish()
}

fn record(path: PathBuf, opus: bool, stop: Arc<AtomicBool>, ready: mpsc::Sender<Result<(), String>>) -> Result<(PathBuf, f32, f32), String> {
    unsafe {
        let event = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
        let fmt = WAVEFORMATEX {
            wFormatTag: 1, // PCM
            nChannels: 1,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: BYTES_PER_SECOND,
            nBlockAlign: 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let mut hwi: HWAVEIN = std::mem::zeroed();
        let rc = waveInOpen(&mut hwi, WAVE_MAPPER, &fmt, event as usize, 0, CALLBACK_EVENT);
        if rc != 0 {
            CloseHandle(event);
            let e = format!("no microphone could be opened (waveInOpen {rc})");
            let _ = ready.send(Err(e.clone()));
            return Err(e);
        }
        let mut sink = match Sink::create(path) {
            Ok(s) => s,
            Err(e) => {
                waveInClose(hwi);
                CloseHandle(event);
                let _ = ready.send(Err(e.clone()));
                return Err(e);
            }
        };
        let mut bufs: Vec<Box<[u8]>> = (0..BUFFERS).map(|_| vec![0u8; BUFFER_BYTES].into_boxed_slice()).collect();
        let mut hdrs: Vec<Box<WAVEHDR>> = Vec::with_capacity(BUFFERS);
        let hsize = std::mem::size_of::<WAVEHDR>() as u32;
        for b in bufs.iter_mut() {
            let mut h: Box<WAVEHDR> = Box::new(std::mem::zeroed());
            h.lpData = b.as_mut_ptr();
            h.dwBufferLength = BUFFER_BYTES as u32;
            waveInPrepareHeader(hwi, &mut *h, hsize);
            waveInAddBuffer(hwi, &mut *h, hsize);
            hdrs.push(h);
        }
        waveInStart(hwi);
        // Wait for the first full buffer (or 1.5 s, for a device that never delivers).
        let t0 = std::time::Instant::now();
        while t0.elapsed() < std::time::Duration::from_millis(1500) {
            if hdrs.iter().any(|h| h.dwFlags & WHDR_DONE != 0) {
                break;
            }
            WaitForSingleObject(event, 50);
        }
        let live_ms = t0.elapsed().as_millis();
        if hdrs.iter().any(|h| h.dwFlags & WHDR_DONE != 0) {
            // The first buffer holds 100 ms, so sound began about 100 ms before this.
            crate::logf!("[audio] microphone live {} ms after start", live_ms.saturating_sub(100));
        } else {
            crate::logf!("[audio] no sound from the microphone after {live_ms} ms; recording anyway");
        }
        let _ = ready.send(Ok(()));
        sink.start_copy(opus);
        let drain = |hdrs: &mut Vec<Box<WAVEHDR>>, requeue: bool, sink: &mut Sink| {
            // A buffer the driver has filled carries WHDR_DONE: append it, then hand it
            // back (while recording) or leave it (after waveInReset, which returns all).
            for h in hdrs.iter_mut() {
                if h.dwFlags & WHDR_DONE == 0 {
                    continue;
                }
                let n = h.dwBytesRecorded as usize;
                if n > 0 {
                    sink.push(std::slice::from_raw_parts(h.lpData, n));
                }
                h.dwBytesRecorded = 0;
                if requeue {
                    waveInAddBuffer(hwi, &mut **h, hsize);
                } else {
                    h.dwFlags &= !WHDR_DONE;
                }
            }
        };
        while !stop.load(Ordering::SeqCst) {
            WaitForSingleObject(event, 250);
            drain(&mut hdrs, true, &mut sink);
        }
        LEVEL.store(0, Ordering::Relaxed);
        waveInReset(hwi); // returns every buffer, marked done
        drain(&mut hdrs, false, &mut sink);
        for h in hdrs.iter_mut() {
            waveInUnprepareHeader(hwi, &mut **h, hsize);
        }
        waveInClose(hwi);
        CloseHandle(event);
        drop(bufs);
        sink.finish()
    }
}
