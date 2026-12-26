//! What a shell does with the person's ChatGPT account around one recording, written once (2026-12-08: moved from
//! the Mac shell's `gpt.rs` and `polish_call.rs` so the Linux binary's speech endpoint runs the same chain):
//!
//! - [`transcribe_any`]: a recording of any length. The silence gate on the WAV, one request up to
//!   [`SINGLE_REQUEST_S`] (an Ogg Opus copy sent instead when given), else chunks cut by ffmpeg to Ogg Opus, three at
//!   a time, each retried once, joined by [`crate::chunk_join`].
//! - [`polish_any`]: the polish with the model fallback ([`crate::chatgpt`]'s `polish_any`: each style first as the
//!   newest of its family in the account's model list, then with its configured name, then the next style; a model
//!   this account is refused is skipped for the life of the process), the keyterms listed with the text, and the
//!   model list refreshed afterwards on a thread of its own when one is due.
//!
//! The shell fills in [`Shell`]: its log, its ChatGPT account (HTTP, sign-in store, servers), its folders and how it
//! starts a child process. The environment variables read here are the shells' shared test seams:
//! `DICTATION_GPT_POLISH_URL`, `DICTATION_POLISH_MODELS_URL`, `DICTATION_FFMPEG`, `DICTATION_GPT_SCRATCH_DIR`.

use crate::chatgpt::ChatGpt;
use crate::polish::{Model, Settings, Template};
use crate::polish_models;
use crate::transcriber::{Error, ErrorKind, Upload};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The most audio one request takes (the endpoint accepts 1,400 s, measured 2026-11-20).
pub const SINGLE_REQUEST_S: f64 = 1380.0;
const PARALLEL_REQUESTS: usize = 3;

/// What the chain needs from a shell.
pub trait Shell: Sync {
    /// One log line: sizes, timings, reasons; never the text.
    fn log(&self, line: &str);
    /// Runs `f` once with this device's ChatGPT account.
    fn with_chatgpt(&self, f: &mut dyn FnMut(&ChatGpt));
    /// Where recordings are kept (a failed or empty one, the speech endpoint's staged uploads), and where a long
    /// recording's chunks are cut unless `DICTATION_GPT_SCRATCH_DIR` names another folder.
    fn recordings_dir(&self) -> PathBuf;
    /// The keyterms the polish request lists beside `text`.
    fn keyterms_for_polish(&self, text: &str) -> Vec<String>;
    /// The cache of the account's model list ([`polish_models::CACHE_FILE`]).
    fn models_cache(&self) -> PathBuf;
    /// The local speech engine when the person chose it (dictation-core's `local_asr::choice::resolve`): `None` for the
    /// ChatGPT chain, `Some(Err)` when it was chosen and cannot run (the dictation fails with that message; it never
    /// goes to ChatGPT instead).
    #[cfg(feature = "local-asr")]
    fn local_engine(&self) -> Option<Result<std::sync::Arc<crate::local_asr::engine::LocalEngine>, Error>> {
        None
    }
    /// Runs `program` with `args`, bounded by `timeout`: its standard output when it exited 0.
    fn run(&self, program: &str, args: &[&str], timeout: Duration) -> Option<Vec<u8>> {
        run_bounded(program, args, timeout)
    }
}

/// [`Shell::with_chatgpt`] with a result.
pub fn gpt<T>(s: &dyn Shell, f: impl FnOnce(&ChatGpt) -> T) -> T {
    let (mut f, mut out) = (Some(f), None);
    s.with_chatgpt(&mut |g| {
        if let Some(f) = f.take() {
            out = Some(f(g));
        }
    });
    out.expect("Shell::with_chatgpt must call its closure once")
}

/// A child process with its standard output captured, killed when it outlives `timeout` (no standard input, its
/// standard error dropped). The default [`Shell::run`].
///
/// The output ends only when every holder of the pipe closes it, and a grandchild holds it too: dash (Debian's and
/// Ubuntu's `/bin/sh`) runs `sh -c "sleep 20"` as a child of its own, so killing the shell left the reader waiting
/// 20 s (the export's clean-clone run on Linux, 2026-12-09). So the wait for the output is bounded as well: on a
/// timeout nothing is waited for, and after a clean exit the reader gets what is left of the time, at least
/// `OUTPUT_GRACE`. A reader still blocked then is left to end with the pipe.
pub fn run_bounded(program: &str, args: &[&str], timeout: Duration) -> Option<Vec<u8>> {
    use std::process::{Command, Stdio};
    const OUTPUT_GRACE: Duration = Duration::from_millis(500);
    let mut child = Command::new(program).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = std::io::Read::read_to_end(&mut stdout, &mut v);
        let _ = tx.send(v);
    });
    let end = std::time::Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if std::time::Instant::now() < end => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    status.filter(|s| s.success())?;
    rx.recv_timeout(end.saturating_duration_since(std::time::Instant::now()).max(OUTPUT_GRACE)).ok()
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// `n` random bytes as hex (the operating system's random source; on a system without /dev/urandom, the clock).
pub fn random_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    #[cfg(unix)]
    let filled = crate::chatgpt::browser::Entropy::fill(&crate::chatgpt::browser::DevUrandom, &mut b).is_ok();
    #[cfg(not(unix))]
    let filled = false;
    if !filled {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0) ^ std::process::id() as u128;
        for (i, x) in b.iter_mut().enumerate() {
            *x = (t >> ((i % 16) * 8)) as u8;
        }
    }
    hex(&b)
}

/// `DICTATION_FFMPEG` names the binary outright (an absent one means "not installed"), else the usual places.
pub fn ffmpeg() -> Option<String> {
    let exec = |p: &str| {
        std::fs::metadata(p)
            .map(|m| {
                #[cfg(unix)]
                let x = std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o111 != 0;
                #[cfg(not(unix))]
                let x = true;
                m.is_file() && x
            })
            .unwrap_or(false)
    };
    if let Ok(forced) = crate::env::var("DICTATION_FFMPEG") {
        return exec(&forced).then_some(forced);
    }
    ["/opt/homebrew/bin/ffmpeg", "/usr/local/bin/ffmpeg", "/usr/bin/ffmpeg"].iter().find(|p| exec(p)).map(|p| p.to_string())
}

/// Seconds of audio: a WAV's own header, else ffprobe beside ffmpeg.
pub fn duration(s: &dyn Shell, file: &Path) -> Option<f64> {
    if let Ok(f) = std::fs::File::open(file) {
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        if let Ok(p) = crate::audio::wav_pcm(std::io::BufReader::new(f)) {
            let rate = p.rate as f64 * p.channels as f64 * 2.0;
            if rate > 0.0 {
                // A data size of 0 (a recording still being written) reads as "to the end".
                return Some(p.samples.limit().min(len.saturating_sub(44)) as f64 / rate);
            }
        }
    }
    let ff = ffmpeg()?;
    let probe = format!("{}/ffprobe", Path::new(&ff).parent()?.display());
    let out = s.run(&probe, &["-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", &file.display().to_string()], Duration::from_secs(30))?;
    String::from_utf8_lossy(&out).trim().parse().ok()
}

/// One audio file through the core's transcribe request (the gate has run already).
pub fn transcribe_file(s: &dyn Shell, file: &Path) -> Result<String, Error> {
    let bytes = std::fs::metadata(file).map(|m| m.len()).unwrap_or(0);
    if bytes == 0 {
        return Err(Error::new(ErrorKind::Provider, format!("cannot read {}", file.display())));
    }
    gpt(s, |g| crate::transcriber::transcribe(g, &Upload { file, bytes, levels: None }))
}

pub struct Long {
    pub text: String,
    pub seams: Vec<crate::chunk_join::Seam>,
    pub chunks: usize,
}

/// Any length (gptTranscribeAny): the silence gate on the WAV, one request up to [`SINGLE_REQUEST_S`] (`upload`, an
/// Ogg Opus copy, sent instead when given), else chunks cut by ffmpeg to Ogg Opus, three at a time, each retried once,
/// joined. `progress(done, of)` after each chunk. Blocking.
pub fn transcribe_any(s: &dyn Shell, file: &Path, upload: Option<&Path>, progress: &(dyn Fn(usize, usize) + Sync)) -> Result<Long, Error> {
    if let Ok(levels) = crate::audio::wav_file_levels(file) {
        if levels.silent() {
            let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            s.log(&format!("[gpt-dictate] {name} is silent, not uploaded: {}", levels.describe()));
            return Err(Error::new(ErrorKind::NothingHeard, format!("nothing heard: the microphone was silent ({})", levels.describe())));
        }
    }
    // The local engine takes the whole recording (the WAV, never the Opus copy), whatever its length.
    #[cfg(feature = "local-asr")]
    if let Some(engine) = s.local_engine() {
        let engine = engine?;
        let bytes = std::fs::metadata(file).map(|m| m.len()).unwrap_or(0);
        return crate::transcriber::transcribe(&*engine, &Upload { file, bytes, levels: None }).map(|text| Long { text, seams: Vec::new(), chunks: 1 });
    }
    let secs = duration(s, file).unwrap_or(0.0);
    if secs <= SINGLE_REQUEST_S {
        return transcribe_file(s, upload.unwrap_or(file)).map(|text| Long { text, seams: Vec::new(), chunks: 1 });
    }
    let Some(ff) = ffmpeg() else {
        let how = if cfg!(target_os = "macos") { "brew install ffmpeg" } else { "apt install ffmpeg" };
        return Err(Error::new(ErrorKind::Provider, format!("a recording over {} minutes is cut with ffmpeg, which is not installed ({how})", (SINGLE_REQUEST_S / 60.0) as i64)));
    };
    let plan = crate::chunk_join::plan_default(secs);
    let base = crate::env::var_os("DICTATION_GPT_SCRATCH_DIR").map(PathBuf::from).unwrap_or_else(|| s.recordings_dir());
    let dir = base.join(format!("chunks-{}", random_hex(4)));
    let _ = std::fs::create_dir_all(&dir);
    #[cfg(unix)]
    let _ = std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700));
    struct Rm(PathBuf);
    impl Drop for Rm {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _rm = Rm(dir.clone());
    let mut files = Vec::new();
    // The job's abort handle (crate::abort), carried into the chunk threads: a cancel stops the cutting and every
    // request in flight.
    let abort = crate::abort::current();
    let cancelled = || Error::new(ErrorKind::Provider, crate::abort::ABORTED);
    for (k, (a, b)) in plan.iter().enumerate() {
        if abort.as_ref().is_some_and(|a| a.aborted()) {
            return Err(cancelled());
        }
        let out = dir.join(format!("{k:02}.ogg"));
        let (ss, to, inp, o) = (format!("{a:.3}"), format!("{b:.3}"), file.display().to_string(), out.display().to_string());
        if s.run(&ff, &["-loglevel", "error", "-y", "-ss", &ss, "-to", &to, "-i", &inp, "-ac", "1", "-ar", "16000", "-c:a", "libopus", "-b:a", "32k", &o], Duration::from_secs(300)).is_none() {
            return Err(Error::new(ErrorKind::Provider, format!("ffmpeg could not cut chunk {} of {}", k + 1, plan.len())));
        }
        files.push(out);
    }
    s.log(&format!("[gpt-dictate] long recording: {} s in {} chunks, {PARALLEL_REQUESTS} at a time", secs as i64, plan.len()));
    let results: std::sync::Mutex<Vec<Option<Result<String, Error>>>> = std::sync::Mutex::new(vec![None; files.len()]);
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|sc| {
        for _ in 0..PARALLEL_REQUESTS.min(files.len()) {
            sc.spawn(|| loop {
                let k = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let Some(f) = files.get(k) else { break };
                let one = || match &abort {
                    Some(a) if a.aborted() => Err(cancelled()),
                    Some(a) => a.run(|| transcribe_file(s, f)),
                    None => transcribe_file(s, f),
                };
                let mut r = one();
                if matches!(&r, Err(e) if e.kind == ErrorKind::Provider || e.kind == ErrorKind::Store) {
                    r = one();
                }
                let done = {
                    let mut g = results.lock().unwrap_or_else(|e| e.into_inner());
                    g[k] = Some(r);
                    g.iter().filter(|x| x.is_some()).count()
                };
                progress(done, files.len());
            });
        }
    });
    let results = results.into_inner().unwrap_or_else(|e| e.into_inner());
    let mut chunks = Vec::new();
    for (k, ((a, b), r)) in plan.iter().zip(results).enumerate() {
        let text = match r {
            Some(Ok(t)) => t,
            Some(Err(err)) if err.kind == ErrorKind::NothingHeard => String::new(),
            Some(Err(err)) => return Err(Error::new(err.kind, format!("chunk {} of {}: {}", k + 1, plan.len(), err.message))),
            None => return Err(Error::new(ErrorKind::Provider, format!("chunk {} of {} never finished", k + 1, plan.len()))),
        };
        chunks.push(crate::chunk_join::Chunk { start: *a, end: *b, text });
    }
    let (text, seams) = crate::chunk_join::join(&chunks);
    let mut labels: std::collections::BTreeMap<&str, usize> = Default::default();
    for x in &seams {
        *labels.entry(x.label).or_default() += 1;
    }
    s.log(&format!("[gpt-dictate] long recording joined: {} chunks, seams {}", plan.len(), labels.iter().map(|(l, n)| format!("{l} {n}")).collect::<Vec<_>>().join(", ")));
    if text.is_empty() {
        return Err(Error::new(ErrorKind::NothingHeard, "ChatGPT heard nothing"));
    }
    Ok(Long { text, seams, chunks: plan.len() })
}

// ── The polish ───────────────────────────────────────────────────────────────

/// `DICTATION_GPT_POLISH_URL` (a test's fake), else the Codex responses endpoint.
pub fn polish_url() -> String {
    crate::env::var("DICTATION_GPT_POLISH_URL").unwrap_or_else(|_| crate::chatgpt::polish::DEFAULT_URL.into())
}

/// `DICTATION_POLISH_MODELS_URL`, else beside the polish URL (a test's fake has its own).
pub fn models_url() -> String {
    crate::env::var("DICTATION_POLISH_MODELS_URL").unwrap_or_else(|_| polish_models::list_url_for(&polish_url()))
}

/// The picker for this account from the cached model list.
pub fn picker(s: &dyn Shell) -> polish_models::Picker {
    let cache = s.models_cache();
    gpt(s, |g| g.model_picker(&cache))
}

/// Fetches the model list when one is due (at most daily; a failure retried hourly), here and now.
pub fn refresh_models(s: &dyn Shell, force: bool) {
    let (url, cache) = (models_url(), s.models_cache());
    if let Some(line) = gpt(s, |g| g.refresh_model_list(&url, &cache, force)) {
        s.log(&line);
    }
}

static REFRESHING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// [`refresh_models`] on a thread of its own, one at a time: never on a dictation's path.
pub fn refresh_models_later(s: &'static dyn Shell) {
    use std::sync::atomic::Ordering;
    if REFRESHING.swap(true, Ordering::SeqCst) {
        return;
    }
    let spawned = std::thread::Builder::new().name("polish-models".into()).spawn(move || {
        refresh_models(s, false);
        REFRESHING.store(false, Ordering::SeqCst);
    });
    if spawned.is_err() {
        REFRESHING.store(false, Ordering::SeqCst);
    }
}

/// The polish of `text` with `template`, from `preferred` on down the fallback (the chatgpt module's `polish_any`),
/// then a model-list refresh when one is due. The model sent comes back with the result. Blocking; FAIL-OPEN is the
/// caller's.
pub fn polish_any(s: &'static dyn Shell, text: &str, settings: &Settings, template: &Template, preferred: &Model) -> (Result<String, Error>, Model) {
    let (url, keyterms, pk) = (polish_url(), s.keyterms_for_polish(text), picker(s));
    let r = gpt(s, |g| g.polish_any(&url, text, settings, template, preferred, &keyterms, &pk));
    refresh_models_later(s);
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_child_is_bounded_and_its_output_kept() {
        if !Path::new("/bin/sh").exists() {
            return;
        }
        assert_eq!(run_bounded("/bin/sh", &["-c", "printf hi"], Duration::from_secs(5)).as_deref(), Some(&b"hi"[..]));
        assert_eq!(run_bounded("/bin/sh", &["-c", "exit 3"], Duration::from_secs(5)), None, "a failed child gives nothing");
        let t0 = std::time::Instant::now();
        assert_eq!(run_bounded("/bin/sh", &["-c", "sleep 20"], Duration::from_millis(300)), None);
        assert!(t0.elapsed() < Duration::from_secs(5), "killed at its time, not waited for");
        // A grandchild holding the pipe after its parent is killed (the shell's own child; dash forks for `sleep`
        // even as the last command, so force the fork here on every /bin/sh) must not hold the call past its time.
        let t0 = std::time::Instant::now();
        assert_eq!(run_bounded("/bin/sh", &["-c", "sleep 20; :"], Duration::from_millis(300)), None);
        assert!(t0.elapsed() < Duration::from_secs(5), "a grandchild holding the output is not waited for");
        // Nor after a clean exit: the child exits 0 at once, its background grandchild keeps the pipe open.
        let t0 = std::time::Instant::now();
        let _ = run_bounded("/bin/sh", &["-c", "sleep 20 & printf hi"], Duration::from_millis(300));
        assert!(t0.elapsed() < Duration::from_secs(5), "an exited child's lingering grandchild is not waited for");
    }

    #[test]
    fn hex_and_random() {
        assert_eq!(hex(&[0, 15, 255]), "000fff");
        let (a, b) = (random_hex(8), random_hex(8));
        assert_eq!(a.len(), 16);
        assert_ne!(a, b);
    }
}
