//! [`LocalEngine`]: the local model as a [`Transcriber`], run in a helper process the engine starts for the first
//! dictation and the helper ends itself after an idle time, so all of the model's memory goes back to the system
//! between uses. The resident only ever holds this struct, a pipe and a small reader thread while the helper lives.
//!
//! Rules (design § Failure handling):
//! - **At most one helper**, and one transcription at a time: a second dictation that arrives while the first is
//!   transcribed waits for it, then runs on the same helper (never a second model in memory).
//! - **The recording is never touched**: the helper reads it by path. Every failure is an [`Error`] that says the
//!   recording is kept and the person can try again or choose another engine. The engine never falls back to
//!   another engine by itself.
//! - **A helper that dies** (a crash, a stop, the system ending it for memory) costs that attempt only: the next
//!   dictation starts a new one. A helper that has just left on its idle timer when a request arrives is started
//!   again and the request sent once more, because it never began.
//! - **A helper that hangs** past the deadline (load: [`Config::load_timeout`]; transcription: a base plus a multiple
//!   of the recording's length) is killed.
//! - **A long recording goes in pieces** ([`super::pieces`]), one after the other on the same helper, and their texts are
//!   joined. A piece the helper answers with a failure ("output began repeating") is halved and tried again, at most
//!   [`HALVINGS`] times over; one it answers with no text is halved once, and then taken as a part where nobody spoke.
//!   If a part still fails, the whole dictation fails and says which part it was: a text with a
//!   gap in it is never handed over as if it were complete.
//! - Lines on the helper's standard output that are not JSON are logged by length and skipped.

use super::pieces::{self, Recording, Scratch};
use super::protocol::{self, Answer, Kind, Ready, Request};
use crate::transcriber::{Cause, Error, ErrorKind, Transcriber, Upload};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Ends every failure: what the person can do.
pub const KEPT: &str = "Your recording is kept: try again, or choose another speech engine.";

/// How many times over a piece the engine failed on is halved: a 60 s piece ends as parts of about 15 s.
const HALVINGS: u8 = 2;

/// How to run the helper.
#[derive(Debug, Clone)]
pub struct Config {
    /// The helper binary.
    pub helper: PathBuf,
    /// The verified weights ([`super::download::check`]).
    pub model: PathBuf,
    /// The helper leaves after this long without a request.
    pub idle_exit: Duration,
    /// The longest a start may take, model load included (a cold read of 2 GB from a slow disk).
    pub load_timeout: Duration,
    /// A transcription may take this long, plus [`Config::per_audio_second`] for every second of audio.
    pub base_timeout: Duration,
    pub per_audio_second: Duration,
    /// The longest piece a recording is cut into ([`pieces::MAX_S`]); `u32::MAX` never cuts (the benchmarks).
    pub piece_s: u32,
    /// Arguments put before the helper's own (the tests' re-run of themselves).
    pub prefix_args: Vec<String>,
    /// Variables set for the helper.
    pub env: Vec<(String, String)>,
    /// Where the helper's standard error goes (its log: runtime lines, never text); None drops it.
    pub log_file: Option<PathBuf>,
    /// Where the running helper's process id and path are written (`<pid>\n<path>\n`), so the engine's screen, a
    /// process of its own, can end it before removing or replacing its files ([`super::sys::end_helper`]).
    pub pid_file: Option<PathBuf>,
}

impl Config {
    pub fn new(helper: PathBuf, model: PathBuf) -> Config {
        Config {
            helper,
            model,
            idle_exit: Duration::from_secs(300),
            load_timeout: Duration::from_secs(120),
            base_timeout: Duration::from_secs(60),
            // A slow CPU-only laptop with the 1.7B model is under real time; three times the audio leaves room.
            per_audio_second: Duration::from_secs(3),
            piece_s: pieces::MAX_S,
            prefix_args: vec![],
            env: vec![],
            log_file: None,
            pid_file: None,
        }
    }
}

struct Helper {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
    backend: String,
    load_ms: u64,
    ready_mem_kib: u64,
    fresh: bool,
}

/// What the last transcription cost (the benchmarks and the log; never the text).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct Stats {
    /// Whether this transcription started the helper (its load is in the wait).
    pub started: bool,
    pub backend: String,
    pub load_ms: u64,
    /// The helper's private memory right after loading, then after this transcription, and its peak so far (KiB).
    pub ready_mem_kib: u64,
    pub mem_kib: u64,
    pub peak_kib: u64,
    pub audio_ms: u64,
    pub wall_ms: u64,
    /// How many pieces the recording went in.
    pub pieces: u32,
}

impl Stats {
    /// The pieces of one recording as one transcription.
    fn add(&mut self, next: Stats) {
        self.mem_kib = next.mem_kib;
        self.peak_kib = self.peak_kib.max(next.peak_kib);
        self.audio_ms += next.audio_ms;
        self.wall_ms += next.wall_ms;
        self.pieces += next.pieces;
    }
}

/// The local engine. `Sync`: the shells share one between their dictation threads.
pub struct LocalEngine {
    cfg: Config,
    log: Box<dyn Fn(&str) + Send + Sync>,
    helper: Mutex<Option<Helper>>,
    next_id: std::sync::atomic::AtomicU64,
    starts: std::sync::atomic::AtomicU64,
    last: Mutex<Option<Stats>>,
}

fn fail(message: String) -> Error {
    Error::new(ErrorKind::Provider, message)
}

enum Outcome {
    Text(String),
    /// The helper left (idle, or closed) before it began: start a new one and send again.
    Again,
    /// The helper answered with a failure: it stays for the next dictation.
    Answered(Failure),
}

/// Why one file got no text.
struct Failure {
    error: Error,
    /// The runtime's own words when it failed on this audio, which a shorter piece may get past.
    runtime: Option<String>,
}

impl From<Error> for Failure {
    fn from(error: Error) -> Failure {
        Failure { error, runtime: None }
    }
}

impl LocalEngine {
    pub fn new(cfg: Config, log: Box<dyn Fn(&str) + Send + Sync>) -> LocalEngine {
        LocalEngine { cfg, log, helper: Mutex::new(None), next_id: 1.into(), starts: 0.into(), last: Mutex::new(None) }
    }

    /// How many helpers this engine has started (the tests, and the log).
    pub fn starts(&self) -> u64 {
        self.starts.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// What the last successful transcription cost.
    pub fn last_stats(&self) -> Option<Stats> {
        self.last.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Whether a helper is alive now.
    pub fn running(&self) -> bool {
        let mut g = self.helper.lock().unwrap_or_else(|e| e.into_inner());
        let alive = matches!(g.as_mut().map(|h| h.child.try_wait()), Some(Ok(None)));
        if !alive {
            *g = None;
        }
        alive
    }

    /// Ends the helper now (before a model is removed, or the app quits). Waits for any transcription in flight.
    pub fn stop(&self) {
        let mut g = self.helper.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut h) = g.take() {
            let _ = h.stdin.write_all(protocol::line(&Request::Quit).as_bytes());
            drop(h.stdin);
            let end = Instant::now() + Duration::from_secs(2);
            while Instant::now() < end && matches!(h.child.try_wait(), Ok(None)) {
                std::thread::sleep(Duration::from_millis(20));
            }
            let _ = h.child.kill();
            let _ = h.child.wait();
            (self.log)("[local-asr] helper stopped");
        }
    }

    fn start(&self) -> Result<Helper, Error> {
        // Checked first: where a failed exec is not reported to the parent (seen under Rosetta's x86-64 Linux, where the
        // child exits 127 instead), a missing helper would read as a crash.
        if !self.cfg.helper.is_file() {
            return Err(fail(format!("The local speech engine could not start (no helper at {}). {KEPT}", self.cfg.helper.display())));
        }
        let mut cmd = Command::new(&self.cfg.helper);
        cmd.args(&self.cfg.prefix_args)
            .arg("--model")
            .arg(&self.cfg.model)
            .arg("--idle-exit-ms")
            .arg(self.cfg.idle_exit.as_millis().to_string())
            .envs(self.cfg.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        match &self.cfg.log_file {
            Some(p) => match std::fs::OpenOptions::new().create(true).append(true).open(p) {
                Ok(f) => cmd.stderr(f),
                Err(_) => cmd.stderr(Stdio::null()),
            },
            None => cmd.stderr(Stdio::null()),
        };
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd.spawn().map_err(|e| fail(format!("The local speech engine could not start ({e}). {KEPT}")))?;
        self.starts.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if let Some(p) = &self.cfg.pid_file {
            let _ = std::fs::write(p, format!("{}\n{}\n", child.id(), self.cfg.helper.display()));
        }
        let stdin = child.stdin.take().expect("piped");
        let stdout = child.stdout.take().expect("piped");
        let (tx, lines) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("local-asr-reader".into())
            .stack_size(64 * 1024)
            .spawn(move || {
                for line in std::io::BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| fail(format!("The local speech engine could not start ({e}). {KEPT}")))?;
        let mut h = Helper { child, stdin, lines, backend: String::new(), load_ms: 0, ready_mem_kib: 0, fresh: true };
        let ready: Ready = match self.next_json(&mut h, self.cfg.load_timeout) {
            Ok(r) => r,
            Err(e) => {
                self.end(&mut h);
                return Err(e);
            }
        };
        if !ready.ready {
            self.end(&mut h);
            let why = ready.message.unwrap_or_default();
            return Err(fail(match ready.kind {
                Some(Kind::Cpu) => format!("This computer's processor cannot run the local speech engine: {why} Choose another speech engine."),
                Some(Kind::Memory) => format!("There is not enough free memory to load the local speech model: {why} Close some apps and try again, or choose another speech engine. {KEPT}"),
                Some(Kind::Model) => format!("The local speech model could not be loaded: {why} Remove it and download it again. {KEPT}"),
                _ => format!("The local speech engine could not start: {why} {KEPT}"),
            }));
        }
        if ready.protocol != protocol::VERSION {
            self.end(&mut h);
            return Err(fail(format!("The local speech engine's helper speaks protocol {}, this app {}: the app and its helper are from different versions. Open the speech engine's window and choose Update the helper. {KEPT}", ready.protocol, protocol::VERSION)));
        }
        h.backend = ready.backend.unwrap_or_default();
        h.load_ms = ready.load_ms.unwrap_or(0);
        h.ready_mem_kib = ready.mem_kib.unwrap_or(0);
        (self.log)(&format!("[local-asr] helper ready: {} on {}, loaded in {} ms", ready.model.unwrap_or_default(), h.backend, ready.load_ms.unwrap_or(0)));
        Ok(h)
    }

    /// The next JSON line of type `T`, skipping (and logging) anything else; a closed stream or the deadline is an error.
    fn next_json<T: serde::de::DeserializeOwned>(&self, h: &mut Helper, limit: Duration) -> Result<T, Error> {
        let deadline = Instant::now() + limit;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match h.lines.recv_timeout(left) {
                Ok(line) => match serde_json::from_str::<T>(&line) {
                    Ok(v) => return Ok(v),
                    Err(_) => (self.log)(&format!("[local-asr] skipped a line of {} bytes from the helper", line.len())),
                },
                Err(RecvTimeoutError::Timeout) => {
                    return Err(fail(format!("The local speech engine did not start within {} s and was stopped. {KEPT}", limit.as_secs())).with_cause(Cause::Timeout));
                }
                Err(RecvTimeoutError::Disconnected) => return Err(self.died(h)),
            }
        }
    }

    /// The error for a helper whose output ended: how it ended, in words.
    fn died(&self, h: &mut Helper) -> Error {
        let end = Instant::now() + Duration::from_secs(2);
        let status = loop {
            match h.child.try_wait() {
                Ok(Some(s)) => break Some(s),
                Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(10)),
                _ => {
                    let _ = h.child.kill();
                    break h.child.wait().ok();
                }
            }
        };
        let how = describe_exit(status);
        (self.log)(&format!("[local-asr] helper ended: {how}"));
        fail(format!("The local speech engine stopped ({how}). {KEPT}"))
    }

    fn end(&self, h: &mut Helper) {
        let _ = h.child.kill();
        let _ = h.child.wait();
        if let Some(p) = &self.cfg.pid_file {
            let _ = std::fs::remove_file(p);
        }
    }

    fn deadline(&self, bytes: u64) -> Duration {
        let audio_s = bytes.saturating_sub(44) / 32_000;
        self.cfg.base_timeout + self.cfg.per_audio_second * u32::try_from(audio_s).unwrap_or(u32::MAX)
    }

    fn once(&self, h: &mut Helper, file: &Path, bytes: u64) -> Result<Outcome, Error> {
        let id = self.next_id.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let req = Request::Transcribe { id, wav: file.to_string_lossy().into_owned() };
        if h.stdin.write_all(protocol::line(&req).as_bytes()).and_then(|_| h.stdin.flush()).is_err() {
            // The helper's input is closed: it has left (its idle timer) and never saw this request.
            return Ok(Outcome::Again);
        }
        let limit = self.deadline(bytes);
        let deadline = Instant::now() + limit;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = match h.lines.recv_timeout(left) {
                Ok(l) => l,
                Err(RecvTimeoutError::Timeout) => {
                    self.end(h);
                    (self.log)(&format!("[local-asr] no answer within {} s: helper killed", limit.as_secs()));
                    return Err(fail(format!("The local speech engine did not finish within {} s and was stopped. {KEPT}", limit.as_secs())).with_cause(Cause::Timeout));
                }
                Err(RecvTimeoutError::Disconnected) => return Err(self.died(h)),
            };
            match serde_json::from_str::<Answer>(&line) {
                Ok(Answer::Bye { .. }) => return Ok(Outcome::Again),
                Ok(Answer::Done { id: got, ok, text, wall_ms, audio_ms, mem_kib, peak_kib, kind, message }) if got == id => {
                    if ok {
                        (self.log)(&format!("[local-asr] transcribed {audio_ms} ms of audio in {wall_ms} ms on {}, helper {mem_kib} KiB (peak {peak_kib} KiB), {} characters", h.backend, text.chars().count()));
                        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Some(Stats { started: h.fresh, backend: h.backend.clone(), load_ms: h.load_ms, ready_mem_kib: h.ready_mem_kib, mem_kib, peak_kib, audio_ms, wall_ms, pieces: 1 });
                        h.fresh = false;
                        return Ok(Outcome::Text(text));
                    }
                    let why = message.unwrap_or_default();
                    let error = fail(match kind {
                        Some(Kind::Audio) => format!("The local speech engine could not read the recording: {why} {KEPT}"),
                        Some(Kind::Memory) => format!("The local speech engine ran out of memory: {why} Close some apps and try again, or choose another speech engine. {KEPT}"),
                        _ => format!("The local speech engine failed: {why} {KEPT}"),
                    });
                    return Ok(Outcome::Answered(Failure { error, runtime: (kind == Some(Kind::Runtime)).then_some(why) }));
                }
                Ok(Answer::Done { id: got, .. }) => (self.log)(&format!("[local-asr] skipped an answer to request {got}, not {id}")),
                Err(_) => (self.log)(&format!("[local-asr] skipped a line of {} bytes from the helper", line.len())),
            }
        }
    }
}

/// How a helper ended, in words a person can act on.
pub fn describe_exit(status: Option<std::process::ExitStatus>) -> String {
    let Some(s) = status else { return "its end could not be read".into() };
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        match s.signal() {
            Some(9) => return "it was ended by the system, which usually means the computer ran out of memory".into(),
            Some(15) => return "it was asked to stop".into(),
            Some(n) => return format!("it crashed with signal {n}"),
            None => {}
        }
    }
    match s.code() {
        Some(0) => "it exited before answering".into(),
        // Windows: STATUS_NO_MEMORY and STATUS_COMMITMENT_LIMIT, the codes of a process the system could not give memory.
        Some(c) if c as u32 == 0xC000_0017 || c as u32 == 0xC000_012D => "it ran out of memory".into(),
        Some(c) if c < 0 || c > 255 => format!("it crashed with code 0x{:08X}", c as u32),
        Some(c) => format!("it exited with code {c}"),
        None => "it crashed".into(),
    }
}

impl LocalEngine {
    /// One file through the helper, which is started when it is not there.
    fn file(&self, g: &mut Option<Helper>, file: &Path, bytes: u64) -> Result<String, Failure> {
        for _attempt in 0..2 {
            let alive = matches!(g.as_mut().map(|h| h.child.try_wait()), Some(Ok(None)));
            if !alive {
                *g = Some(self.start()?);
            }
            let h = g.as_mut().expect("started above");
            match self.once(h, file, bytes) {
                Ok(Outcome::Text(t)) => return Ok(t),
                Ok(Outcome::Answered(f)) => return Err(f),
                Ok(Outcome::Again) => {
                    (self.log)("[local-asr] the helper had just left on its idle timer: starting it again");
                    if let Some(mut old) = g.take() {
                        self.end(&mut old);
                    }
                }
                Err(e) => {
                    if let Some(mut old) = g.take() {
                        self.end(&mut old);
                    }
                    return Err(e.into());
                }
            }
        }
        Err(fail(format!("The local speech engine kept leaving before it answered. {KEPT}")).into())
    }
}

impl Transcriber for LocalEngine {
    fn transcribe(&self, upload: &Upload) -> Result<String, Error> {
        let mut g = self.helper.lock().unwrap_or_else(|e| e.into_inner());
        // Not the recorders' format: the helper gets the file as it is and says why it cannot read it.
        let Some(mut rec) = Recording::open(upload.file) else { return self.file(&mut g, upload.file, upload.bytes).map_err(|f| f.error) };
        let io = |e: std::io::Error| fail(format!("The recording could not be cut into pieces for the local speech engine ({e}). {KEPT}"));
        let plan = rec.plan(self.cfg.piece_s).map_err(io)?;
        if plan.len() > 1 {
            (self.log)(&format!("[local-asr] long recording: {} s in {} pieces", rec.samples / 16_000, plan.len()));
        }
        let scratch = Scratch::new(self.cfg.model.parent().unwrap_or(Path::new(".")));
        let abort = crate::abort::current();
        let mut todo: Vec<(pieces::Span, u8)> = plan.into_iter().rev().map(|s| (s, 0)).collect();
        let mut texts = Vec::new();
        let mut stats: Option<Stats> = None;
        while let Some((span, halved)) = todo.pop() {
            // A cancel stops the pieces that have not begun.
            if span.start > 0 && abort.as_ref().is_some_and(|a| a.aborted()) {
                return Err(fail(crate::abort::ABORTED.into()));
            }
            let whole = span == rec.whole();
            let answer = if whole {
                self.file(&mut g, upload.file, upload.bytes)
            } else {
                rec.write(&span, &scratch.0).map_err(io)?;
                self.file(&mut g, &scratch.0, (span.end - span.start) * 2)
            };
            if answer.is_ok() {
                if let Some(s) = self.last_stats() {
                    match &mut stats {
                        Some(sum) => sum.add(s),
                        None => stats = Some(s),
                    }
                }
            }
            let (from, to) = (pieces::clock(span.start), pieces::clock(span.end));
            // Why this piece deserves a second try in two halves, and what to do when it cannot have one.
            let (why, tries, otherwise) = match answer {
                // Speech would be missing if the engine was wrong, so an empty answer is looked at once more.
                Ok(text) if text.trim().is_empty() && !whole => ("it wrote nothing".to_string(), 1, None),
                Ok(text) => {
                    texts.push(text);
                    continue;
                }
                Err(Failure { error, runtime: Some(why) }) => {
                    let gap = || fail(format!("The local speech engine failed on the part from {from} to {to}: {why}. No text is given, because it would have a gap there. {KEPT}"));
                    let error = if whole { error } else { gap() };
                    (why, HALVINGS, Some(error))
                }
                Err(f) => return Err(f.error),
            };
            match (if halved < tries { rec.halve(&span).map_err(io)? } else { None }, otherwise) {
                (Some([a, b]), _) => {
                    (self.log)(&format!("[local-asr] {from} to {to}: {why}; trying it in two halves"));
                    todo.extend([(b, halved + 1), (a, halved + 1)]);
                }
                (None, Some(error)) => return Err(error),
                (None, None) => (self.log)(&format!("[local-asr] {from} to {to}: nothing heard")),
            }
        }
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = stats;
        Ok(crate::chunk_join::join_texts(&texts))
    }
}

impl Drop for LocalEngine {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    // The fake helper is this test binary run again on one test, `fake_helper`, which acts as a helper when
    // DICTATION_TEST_FAKE_HELPER names a mode (libtest's own lines on its output are not JSON, so the engine skips
    // them, as it would any stray line). Works wherever the tests run: macOS, Linux, Windows and Wine.
    fn cfg(mode: &str, scratch: &Path) -> Config {
        let mut c = Config::new(std::env::current_exe().unwrap(), scratch.join("model.gguf"));
        c.prefix_args = vec!["--exact".into(), "local_asr::engine::tests::fake_helper".into(), "--nocapture".into(), "--test-threads=1".into(), "--".into()];
        c.env = vec![("DICTATION_TEST_FAKE_HELPER".into(), mode.into()), ("DICTATION_TEST_FAKE_DIR".into(), scratch.to_string_lossy().into_owned())];
        c.load_timeout = Duration::from_secs(20);
        c.base_timeout = Duration::from_secs(5);
        c.per_audio_second = Duration::ZERO;
        c
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("dictation-local-engine-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn recording(dir: &Path, name: &str) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, crate::audio::tests::wav(&[(500, 0.5)], None)).unwrap();
        p
    }

    fn up(p: &Path) -> Upload<'_> {
        Upload { file: p, bytes: std::fs::metadata(p).unwrap().len(), levels: None }
    }

    fn engine(mode: &str, dir: &Path) -> (LocalEngine, Arc<Mutex<Vec<String>>>) {
        let logs = Arc::new(Mutex::new(vec![]));
        let l = logs.clone();
        (LocalEngine::new(cfg(mode, dir), Box::new(move |s| l.lock().unwrap().push(s.to_string()))), logs)
    }

    /// The fake helper's modes:
    /// ok      reads the WAV and answers "heard <samples> samples from <file name>"
    /// slow    the same after 300 ms
    /// crash   exits with code 3 on the first request (mid-transcription)
    /// kill    ends itself with SIGKILL on the first request (Unix: what the system does for memory)
    /// hang    never answers a request
    /// cpu     refuses at start: no AVX2
    /// idle    honours --idle-exit-ms: says bye and leaves when no request came in time
    /// oldproto  says protocol 0 at start
    /// picky   answers "<samples>" for at most 28 s, else fails in the runtime's words
    /// marked  the same whatever the length, but fails on audio with the sample 12345 in it
    /// mute    as picky, but answers with no text instead of failing
    /// Every start appends its process id to <dir>/starts.
    #[test]
    fn fake_helper() {
        let Ok(mode) = std::env::var("DICTATION_TEST_FAKE_HELPER") else { return };
        let dir = PathBuf::from(std::env::var("DICTATION_TEST_FAKE_DIR").unwrap());
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("starts")).unwrap();
        writeln!(f, "{}", std::process::id()).unwrap();
        let args: Vec<String> = std::env::args().collect();
        let idle_ms: u64 = args.iter().position(|a| a == "--idle-exit-ms").and_then(|i| args.get(i + 1)).and_then(|v| v.parse().ok()).unwrap();
        let out = |s: String| {
            let mut o = std::io::stdout().lock();
            o.write_all(s.as_bytes()).unwrap();
            o.flush().unwrap();
        };
        // libtest has printed "test … fake_helper ... " with no newline: end that line first.
        out("\n".into());
        match mode.as_str() {
            "cpu" => {
                out(protocol::line(&Ready::refused(Kind::Cpu, "this build needs AVX2, FMA and F16C.")));
                std::process::exit(3);
            }
            "oldproto" => out("{\"ready\":true,\"protocol\":0}\n".into()),
            _ => out(protocol::line(&Ready::ok("model.gguf".into(), "Fake".into(), 1, 1))),
        }
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for l in std::io::stdin().lock().lines() {
                if tx.send(l.unwrap()).is_err() {
                    break;
                }
            }
        });
        loop {
            let line = match rx.recv_timeout(Duration::from_millis(idle_ms)) {
                Ok(l) => l,
                Err(RecvTimeoutError::Timeout) => {
                    out(protocol::line(&Answer::Bye { bye: "idle".into() }));
                    std::process::exit(0);
                }
                Err(RecvTimeoutError::Disconnected) => std::process::exit(0),
            };
            let Ok(Request::Transcribe { id, wav }) = serde_json::from_str::<Request>(&line) else { std::process::exit(0) };
            match mode.as_str() {
                "crash" => std::process::exit(3),
                #[cfg(unix)]
                "kill" => {
                    let _ = Command::new("kill").args(["-9", &std::process::id().to_string()]).status();
                    std::thread::sleep(Duration::from_secs(10));
                }
                "hang" => std::thread::sleep(Duration::from_secs(600)),
                "slow" => std::thread::sleep(Duration::from_millis(300)),
                _ => {}
            }
            if let "picky" | "marked" | "mute" = mode.as_str() {
                let s = protocol::wav_samples(&std::fs::read(&wav).unwrap()).unwrap();
                let bad = if mode != "marked" { s.len() > 28 * 16_000 } else { s.contains(&(12345.0 / 32768.0)) };
                out(protocol::line(&if bad && mode == "mute" { Answer::text(id, String::new(), 1, 1, 1, 1) } else if bad { Answer::failed(id, Kind::Runtime, "output began repeating") } else { Answer::text(id, s.len().to_string(), s.len() as u64 / 16, 1, 1, id) }));
                continue;
            }
            let text = match std::fs::read(&wav).map_err(|e| e.to_string()).and_then(|b| protocol::wav_samples(&b)) {
                Ok(s) => Answer::text(id, format!("heard {} samples from {}", s.len(), Path::new(&wav).file_name().unwrap().to_string_lossy()), 500, 1, 1, 1),
                Err(e) => Answer::failed(id, Kind::Audio, e),
            };
            out(protocol::line(&text));
        }
    }

    fn starts(dir: &Path) -> usize {
        std::fs::read_to_string(dir.join("starts")).map(|s| s.lines().count()).unwrap_or(0)
    }

    #[test]
    fn the_helper_starts_on_the_first_dictation_and_is_reused() {
        let dir = scratch("ok");
        let (e, logs) = engine("ok", &dir);
        assert!(!e.running());
        assert_eq!(starts(&dir), 0, "nothing runs until a dictation");
        let a = recording(&dir, "a.wav");
        assert_eq!(crate::transcriber::transcribe(&e, &up(&a)).unwrap(), "heard 8000 samples from a.wav");
        assert_eq!(e.transcribe(&up(&a)).unwrap(), "heard 8000 samples from a.wav");
        assert_eq!((starts(&dir), e.starts()), (1, 1));
        assert!(e.running());
        let l = logs.lock().unwrap().join("\n");
        assert!(l.contains("helper ready: model.gguf on Fake"), "{l}");
        assert!(!l.contains("heard 8000"), "the log never holds the text: {l}");
        e.stop();
        assert!(!e.running());
    }

    #[test]
    fn a_crash_mid_transcription_keeps_the_recording_and_the_next_try_starts_a_new_helper() {
        let dir = scratch("crash");
        let (e, _) = engine("crash", &dir);
        let a = recording(&dir, "a.wav");
        let err = e.transcribe(&up(&a)).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Provider);
        assert_eq!(err.message, format!("The local speech engine stopped (it exited with code 3). {KEPT}"));
        assert!(a.exists(), "the recording is never touched");
        assert!(e.transcribe(&up(&a)).is_err());
        assert_eq!(starts(&dir), 2, "each try a fresh helper");
    }

    #[cfg(unix)]
    #[test]
    fn a_helper_the_system_ends_for_memory_is_named_so() {
        let dir = scratch("kill");
        let (e, _) = engine("kill", &dir);
        let a = recording(&dir, "a.wav");
        let err = e.transcribe(&up(&a)).unwrap_err();
        assert!(err.message.contains("ended by the system, which usually means the computer ran out of memory"), "{}", err.message);
        assert!(err.message.ends_with(KEPT));
        assert!(a.exists());
    }

    #[test]
    fn a_second_dictation_while_the_first_runs_waits_its_turn_on_the_same_helper() {
        let dir = scratch("two");
        let (e, _) = engine("slow", &dir);
        let e = Arc::new(e);
        let (a, b) = (recording(&dir, "first.wav"), recording(&dir, "second.wav"));
        let t0 = Instant::now();
        let e2 = e.clone();
        let b2 = b.clone();
        let first = std::thread::spawn(move || e2.transcribe(&up(&a)));
        std::thread::sleep(Duration::from_millis(50));
        let second = e.transcribe(&up(&b2)).unwrap();
        let first = first.join().unwrap().unwrap();
        assert_eq!(first, "heard 8000 samples from first.wav");
        assert_eq!(second, "heard 8000 samples from second.wav");
        assert!(t0.elapsed() >= Duration::from_millis(600), "one after the other, not side by side");
        assert_eq!(starts(&dir), 1, "never two helpers");
    }

    #[test]
    fn a_hung_helper_is_killed_at_the_deadline() {
        let dir = scratch("hang");
        let (mut e, _) = engine("hang", &dir);
        e.cfg.base_timeout = Duration::from_millis(500);
        let a = recording(&dir, "a.wav");
        let t0 = Instant::now();
        let err = e.transcribe(&up(&a)).unwrap_err();
        assert!(t0.elapsed() < Duration::from_secs(10));
        assert_eq!(err.cause, Cause::Timeout);
        assert!(err.message.contains("did not finish within 0 s and was stopped"), "{}", err.message);
        assert!(!e.running());
    }

    #[test]
    fn the_helper_leaves_when_idle_and_the_next_dictation_starts_it_again() {
        let dir = scratch("idle");
        let (mut e, logs) = engine("idle", &dir);
        e.cfg.idle_exit = Duration::from_millis(200);
        let a = recording(&dir, "a.wav");
        e.transcribe(&up(&a)).unwrap();
        std::thread::sleep(Duration::from_millis(800));
        assert!(!e.running(), "gone after its idle time");
        assert_eq!(e.transcribe(&up(&a)).unwrap(), "heard 8000 samples from a.wav");
        assert_eq!(starts(&dir), 2);
        // Leaving exactly as a request arrives: the bye comes instead of the answer, and the request is sent again.
        let dir = scratch("race");
        let (mut e, _) = engine("idle", &dir);
        e.cfg.idle_exit = Duration::from_millis(300);
        e.transcribe(&up(&a)).unwrap();
        let mut g = e.helper.lock().unwrap();
        let h = g.as_mut().unwrap();
        std::thread::sleep(Duration::from_millis(600));
        // The bye is waiting in the pipe; the request goes to a helper that has left.
        let out = e.once(h, &a, 0).unwrap();
        assert!(matches!(out, Outcome::Again));
        drop(g);
        assert_eq!(e.transcribe(&up(&a)).unwrap(), "heard 8000 samples from a.wav");
        let _ = logs;
    }

    #[test]
    fn a_refusal_at_start_says_what_to_do() {
        let dir = scratch("cpu");
        let (e, _) = engine("cpu", &dir);
        let a = recording(&dir, "a.wav");
        let err = e.transcribe(&up(&a)).unwrap_err();
        assert_eq!(err.message, "This computer's processor cannot run the local speech engine: this build needs AVX2, FMA and F16C. Choose another speech engine.");
        let dir = scratch("proto");
        let (e, _) = engine("oldproto", &dir);
        let m = e.transcribe(&up(&a)).unwrap_err().message;
        assert!(m.contains("speaks protocol 0, this app 1"), "{m}");
        // A missing helper binary.
        let dir = scratch("missing");
        let mut c = cfg("ok", &dir);
        c.helper = dir.join("no-such-helper");
        let e = LocalEngine::new(c, Box::new(|_| {}));
        let m = e.transcribe(&up(&a)).unwrap_err().message;
        assert!(m.starts_with("The local speech engine could not start ("), "{m}");
    }

    #[test]
    fn an_unreadable_recording_is_the_helpers_answer_not_a_crash() {
        let dir = scratch("audio");
        let (e, _) = engine("ok", &dir);
        let bad = dir.join("bad.wav");
        std::fs::write(&bad, b"not audio at all").unwrap();
        let err = e.transcribe(&up(&bad)).unwrap_err();
        assert_eq!(err.message, format!("The local speech engine could not read the recording: not a WAV file {KEPT}"));
        assert!(e.running(), "the helper stays for the next dictation");
    }

    /// `secs` seconds of a steady tone, with `mark` at second `at`.
    fn long(dir: &Path, secs: usize, mark: Option<usize>) -> PathBuf {
        let p = dir.join("long.wav");
        let mut s = vec![1000i16; secs * 16_000];
        if let Some(at) = mark {
            s[at * 16_000] = 12345;
        }
        let mut b = crate::audio::wav_header(s.len() as u32 * 2).to_vec();
        b.extend(s.iter().flat_map(|v| v.to_le_bytes()));
        std::fs::write(&p, b).unwrap();
        p
    }

    fn left_over(dir: &Path) -> usize {
        std::fs::read_dir(dir).unwrap().flatten().filter(|f| f.file_name().to_string_lossy().starts_with("piece-")).count()
    }

    #[test]
    fn a_long_recording_goes_in_pieces_on_one_helper_and_a_short_one_whole() {
        let dir = scratch("long");
        let (e, logs) = engine("marked", &dir);
        let text = e.transcribe(&up(&long(&dir, 200, None))).unwrap();
        let got: Vec<usize> = text.split(' ').map(|n| n.parse().unwrap()).collect();
        assert!(got.len() >= 4 && got.iter().all(|n| *n <= 60 * 16_000), "{text}");
        assert_eq!(got.iter().sum::<usize>(), 200 * 16_000, "every sample once");
        let st = e.last_stats().unwrap();
        assert_eq!((st.pieces as usize, st.audio_ms, st.started, st.peak_kib), (got.len(), 200_000, true, got.len() as u64), "the pieces together");
        assert_eq!((starts(&dir), left_over(&dir)), (1, 0));
        assert!(logs.lock().unwrap().iter().any(|l| l == &format!("[local-asr] long recording: 200 s in {} pieces", got.len())));
        assert_eq!(e.transcribe(&up(&long(&dir, 60, None))).unwrap(), "960000", "up to the limit: the file itself");
        assert_eq!(e.last_stats().unwrap().pieces, 1);
    }

    #[test]
    fn a_piece_the_engine_fails_on_is_halved_and_a_part_that_keeps_failing_is_never_left_out() {
        let dir = scratch("halves");
        let (e, logs) = engine("picky", &dir);
        let text = e.transcribe(&up(&long(&dir, 130, None))).unwrap();
        assert_eq!(text.split(' ').map(|n| n.parse::<usize>().unwrap()).sum::<usize>(), 130 * 16_000, "nothing missing after the halving: {text}");
        assert!(logs.lock().unwrap().iter().any(|l| l.contains("trying it in two halves")));
        let dir = scratch("gap");
        let (e, _) = engine("marked", &dir);
        let p = long(&dir, 100, Some(50));
        let m = e.transcribe(&up(&p)).unwrap_err().message;
        assert!(m.starts_with("The local speech engine failed on the part from 0:") && m.contains("output began repeating. No text is given, because it would have a gap there."), "{m}");
        assert!(m.ends_with(KEPT) && p.exists() && e.running());
        assert_eq!(left_over(&dir), 0);
    }

    #[test]
    fn a_piece_without_a_text_is_looked_at_once_more() {
        let dir = scratch("mute");
        let (e, logs) = engine("mute", &dir);
        // Pieces of more than 28 s are answered with nothing, their halves with text.
        let text = e.transcribe(&up(&long(&dir, 100, None))).unwrap();
        assert_eq!(text.split(' ').map(|n| n.parse::<usize>().unwrap()).sum::<usize>(), 100 * 16_000, "{text}");
        assert!(logs.lock().unwrap().iter().any(|l| l.contains("it wrote nothing; trying it in two halves")));
        assert_eq!(e.transcribe(&up(&long(&dir, 60, None))).unwrap(), "", "a short recording: the engine's answer, as before");
    }

    #[test]
    fn a_cancel_stops_the_pieces_that_have_not_begun() {
        let dir = scratch("cancel");
        let (e, _) = engine("marked", &dir);
        let a = crate::abort::Abort::new();
        a.abort();
        let p = long(&dir, 100, None);
        assert_eq!(a.run(|| e.transcribe(&up(&p))).unwrap_err().message, crate::abort::ABORTED);
    }

    #[test]
    fn exits_in_words() {
        assert_eq!(describe_exit(None), "its end could not be read");
    }
}
