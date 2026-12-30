//! `dictation --transcribe-file <audio>` (TranscribeFileCLI.swift, for scripts and agents): one media
//! file in, ChatGPT's transcript out as one JSON line. ffmpeg (file protocol and media demuxers
//! only, metadata dropped) writes one audio stream as 16 kHz mono WAV into a private 0700
//! directory; `gpt::transcribe_any` sends it as ⌥⌥ does (chunked past 23 min), with one retry for a
//! single request; raw unless `--custom-spelling` or `--custom-spelling-file F`. No GUI, tap or
//! microphone. The private directory goes on exit and on SIGINT, SIGTERM or SIGHUP (a running
//! ffmpeg is stopped first, #176); a signal the caller ignored stays ignored. Exit codes are
//! sysexits.h, the Swift's (its header lists them); stderr's last line on failure is
//! `{"error","exit","file","message"}`.

use super::counters::log;
use super::gpt;
use super::run as proc_run;
use dictation_core::transcriber::ErrorKind;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const ENGINE: &str = "chatgpt-backend-api-transcribe";
const DEMUXERS: &str = "matroska,mov,flac,wav,w64,ogg,mp3,aac,aiff,caf,avi";
const FFMPEG_TIMEOUT: Duration = Duration::from_secs(1800);
pub const USAGE: &str = "usage: dictation --transcribe-file <audio> [--audio-stream N] [--custom-spelling | --custom-spelling-file F]
  A media file (mkv, webm, mp4, mov, m4a, flac, wav, ogg, opus, mp3, aac, aiff, caf, avi): its
  audio is converted to 16 kHz mono WAV and transcribed by ChatGPT (the ⌥⌥ chain, chunked past
  23 min, one retry). Raw text unless
  --custom-spelling (custom-spelling.toml) or --custom-spelling-file F is given. No GUI, hotkey or
  Accessibility; the running bridge is not touched.
  --audio-stream N   which audio stream of the file, counting from 0 (default 0)
stdout: {\"chunks\",\"duration_s\",\"engine\",\"file\",\"seams\",\"text\",\"wall_s\"} as one JSON line
stderr: the last line is {\"error\",\"exit\",\"file\",\"message\"} on failure
exit: 0 ok (text \"\" when nothing was heard) · 64 usage · 65 no decodable audio · 66 no such
      file · 69 no ffmpeg · 73 no temp dir · 75 transient, retry · 77 sign-in needed ·
      78 custom spelling file missing or invalid";

struct Failure {
    kind: &'static str,
    exit: i32,
    message: String,
}

fn fail(kind: &'static str, exit: i32, message: impl Into<String>) -> Failure {
    Failure { kind, exit, message: message.into() }
}

struct Opts {
    path: String,
    stream: u32,
    spelling: Option<PathBuf>,
}

fn parse(args: &[String]) -> Result<Opts, Failure> {
    let usage = |why: String| fail("usage", 64, why);
    let (mut path, mut stream, mut spelling, mut default_spelling) = (None::<String>, 0u32, None::<String>, false);
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--transcribe-file" | "--audio-stream" | "--custom-spelling-file" => {
                let Some(v) = args.get(i + 1) else { return Err(usage(format!("{a} needs a value"))) };
                match a {
                    "--transcribe-file" => {
                        if path.is_some() {
                            return Err(usage("--transcribe-file given twice".into()));
                        }
                        path = Some(v.clone());
                    }
                    "--audio-stream" => match v.parse::<u32>() {
                        Ok(n) => stream = n,
                        Err(_) => return Err(usage(format!("--audio-stream takes a number from 0, not '{v}'"))),
                    },
                    _ => {
                        if spelling.is_some() {
                            return Err(usage("--custom-spelling-file given twice".into()));
                        }
                        spelling = Some(v.clone());
                    }
                }
                i += 2;
            }
            "--custom-spelling" => {
                default_spelling = true;
                i += 1;
            }
            "--help" | "-h" => return Err(fail("help", 0, "")),
            _ => return Err(usage(format!("unknown argument '{a}'"))),
        }
    }
    let path = path.filter(|p| !p.is_empty()).ok_or_else(|| usage("--transcribe-file needs an audio file".into()))?;
    if default_spelling {
        if spelling.is_some() {
            return Err(usage("give --custom-spelling or --custom-spelling-file F, not both".into()));
        }
        spelling = Some(crate::config::get().custom_spelling_file().display().to_string());
    }
    Ok(Opts { path, stream, spelling: spelling.map(PathBuf::from) })
}

fn error_line(f: &Failure, file: &str) -> String {
    json!({"error": f.kind, "exit": f.exit, "file": file, "message": f.message}).to_string()
}

fn round_ms(s: f64) -> f64 {
    (s * 1000.0).round() / 1000.0
}

/// Removes the private directory, retrying briefly (an ffmpeg started just before a signal can
/// still create a file while the walk runs).
fn remove_scratch(p: &Path) -> bool {
    for k in 0..20 {
        let _ = std::fs::remove_dir_all(p);
        if !p.exists() {
            return true;
        }
        if k < 19 {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    false
}

fn transcribe(o: &Opts, abs: &str, scratch: &Path, started: Instant) -> Result<serde_json::Value, Failure> {
    let p = Path::new(abs);
    if !p.exists() || p.is_dir() {
        return Err(fail("no-input", 66, format!("no such file: {abs}")));
    }
    if std::fs::File::open(p).is_err() {
        return Err(fail("no-input", 66, format!("not readable: {abs}")));
    }
    // The custom spelling before any upload: a broken file never spends a request.
    let table = match &o.spelling {
        None => None,
        // The person's own file (bare --custom-spelling) is read merged over the built-in spellings,
        // as a dictation uses it; a named file is read alone.
        // A file named by DICTATION_CUSTOM_SPELLING_FILE is the exact file asked for: missing is an error.
        Some(f) if *f == crate::config::get().custom_spelling_file() => {
            let r = crate::config::resolved(dictation_core::layers::Kind::CustomSpelling);
            if r.source == dictation_core::layers::Source::Env && !f.exists() {
                return Err(fail("custom-spelling", 78, format!("custom spelling {} is missing or invalid: no such file", f.display())));
            }
            match dictation_core::layers::custom_spelling(&r) {
                Ok((terms, _)) => Some(dictation_core::custom_spelling::CustomSpelling::compile(&terms)),
                Err(e) => return Err(fail("custom-spelling", 78, format!("custom spelling is invalid: {e}"))),
            }
        }
        Some(f) => match std::fs::read_to_string(f).map_err(|e| e.to_string()).and_then(|t| dictation_core::custom_spelling::CustomSpelling::parse(&t)) {
            Ok(t) => Some(t),
            Err(e) => return Err(fail("custom-spelling", 78, format!("custom spelling {} is missing or invalid: {e}", f.display()))),
        },
    };
    let Some(ff) = gpt::ffmpeg() else { return Err(fail("no-ffmpeg", 69, "ffmpeg is not installed (brew install ffmpeg)")) };
    let wav = scratch.join("audio.wav");
    let map = format!("0:a:{}", o.stream);
    let w = wav.display().to_string();
    let args = ["-nostdin", "-hide_banner", "-loglevel", "error", "-y", "-protocol_whitelist", "file", "-format_whitelist", DEMUXERS, "-i", abs, "-map", &map, "-map_metadata", "-1", "-vn", "-sn", "-dn", "-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le", "-bitexact", &w];
    let r = proc_run::run_process(&ff, &args, None, FFMPEG_TIMEOUT, None);
    if r.timed_out {
        return Err(fail("transient", 75, format!("ffmpeg did not finish decoding within {} s", FFMPEG_TIMEOUT.as_secs())));
    }
    if r.status != 0 {
        let err = String::from_utf8_lossy(&r.stderr[..r.stderr.len().min(400)]).to_string();
        let why = err.lines().take(2).collect::<Vec<_>>().join(" / ");
        let said = if why.is_empty() { format!("exit {}", r.status) } else { why };
        // Not the file's fault, worth a retry: ffmpeg did not start, was killed (nothing said), or
        // ran out of disk or memory.
        let killed = err.trim().is_empty() && [128 + 9, 128 + 15, 128 + 2, 128 + 1].contains(&r.status);
        // 126/127: the shell's "cannot execute" / "not found" when the named ffmpeg is no program.
        if r.status == -1 || r.status == 126 || r.status == 127 || killed || err.contains("No space left") || err.contains("Cannot allocate memory") || err.starts_with("spawn failed") {
            return Err(fail("transient", 75, format!("ffmpeg failed for a reason that is not the file ({said})")));
        }
        return Err(fail("bad-input", 65, format!("no decodable audio stream {} in {abs} (ffmpeg: {said})", o.stream)));
    }
    let duration = gpt::duration(&wav).filter(|d| *d > 0.0).ok_or_else(|| fail("bad-input", 65, format!("the audio of {abs} holds no samples")))?;
    let mut answer = gpt::transcribe_any(&wav, None, &|_, _| {});
    if let Err(e) = &answer {
        if (e.kind == ErrorKind::Provider || e.kind == ErrorKind::Store) && duration <= gpt::SINGLE_REQUEST_S {
            log(&format!("[transcribe-file] {} -- retrying once", e.message));
            answer = gpt::transcribe_any(&wav, None, &|_, _| {});
        }
    }
    let (text, seams, chunks) = match answer {
        Ok(l) => (l.text, serde_json::to_value(&l.seams).unwrap_or(json!([])), l.chunks),
        // Silence is a valid answer for a screen-recording segment, not a failure.
        Err(e) if e.kind == ErrorKind::NothingHeard => {
            // The answer stays "" and exit 0; why there is no text goes to stderr.
            log(&format!("[transcribe-file] {}", e.message));
            (String::new(), json!([]), if duration <= gpt::SINGLE_REQUEST_S { 1 } else { dictation_core::chunk_join::plan_default(duration).len() })
        }
        Err(e) if e.kind == ErrorKind::SignIn => return Err(fail("auth", 77, e.message)),
        Err(e) => return Err(fail("transient", 75, e.message)),
    };
    let text = table.map(|t| t.apply(&text).0).unwrap_or(text);
    Ok(json!({"chunks": chunks, "duration_s": round_ms(duration), "engine": ENGINE, "file": abs, "seams": seams, "text": text, "wall_s": round_ms(started.elapsed().as_secs_f64())}))
}

static SIGNAL_PIPE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
/// Set the moment a signal arrives: from then on the signal's thread owns the exit, and the main
/// path (whose ffmpeg that thread is killing) must not print or exit first.
static SIGNALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn on_signal(sig: libc::c_int) {
    SIGNALLED.store(true, std::sync::atomic::Ordering::SeqCst);
    let fd = SIGNAL_PIPE.load(std::sync::atomic::Ordering::Relaxed);
    let b = sig as u8;
    // SAFETY: write(2) is async-signal-safe; one byte to our own pipe.
    unsafe { libc::write(fd, &b as *const u8 as *const libc::c_void, 1) };
}

/// The signal handlers: a byte down a pipe, read by a thread that stops ffmpeg, removes the private
/// directory, writes the error line and exits 128 + N. A signal already ignored stays ignored.
fn guard_signals(scratch: PathBuf, file: String) {
    let mut fds = [0i32; 2];
    // SAFETY: a plain pipe(2).
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return;
    }
    SIGNAL_PIPE.store(fds[1], std::sync::atomic::Ordering::Relaxed);
    for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: installing a handler that only writes to a pipe; an ignored signal is put back.
        unsafe {
            let prev = libc::signal(sig, on_signal as *const () as libc::sighandler_t);
            if prev == libc::SIG_IGN {
                libc::signal(sig, libc::SIG_IGN);
            }
        }
    }
    let rfd = fds[0];
    let _ = std::thread::Builder::new().name("inkwire-signals".into()).spawn(move || {
        let mut b = 0u8;
        // SAFETY: a blocking one-byte read of our pipe.
        if unsafe { libc::read(rfd, &mut b as *mut u8 as *mut libc::c_void, 1) } != 1 {
            return;
        }
        let sig = b as i32;
        let (running, killed) = proc_run::stop_children(Duration::from_secs(2));
        let gone = remove_scratch(&scratch);
        let children = if running == 0 { String::new() } else { format!("; stopped {running} child process{}{}", if running == 1 { "" } else { "es" }, if killed > 0 { format!(" ({killed} by SIGKILL)") } else { String::new() }) };
        let msg = format!("stopped by signal {sig}{children}; {}", if gone { "the private copies were removed".to_string() } else { format!("could not remove {}", scratch.display()) });
        eprintln!("{}", error_line(&fail("signal", 128 + sig, msg), &file));
        // SAFETY: exit at once, as the Swift's _exit.
        unsafe { libc::_exit(128 + sig) };
    });
}

/// The whole command; its exit code.
pub fn run(args: &[String]) -> i32 {
    let started = Instant::now();
    let o = match parse(args) {
        Ok(o) => o,
        Err(f) if f.kind == "help" => {
            println!("{USAGE}");
            return 0;
        }
        Err(f) => {
            eprintln!("{USAGE}");
            eprintln!("{}", error_line(&f, ""));
            return f.exit;
        }
    };
    let abs = {
        let p = Path::new(&o.path);
        let joined = if p.is_absolute() { p.to_path_buf() } else { std::env::current_dir().unwrap_or_default().join(p) };
        // Standardized like URL.standardizedFileURL: "." and ".." resolved lexically.
        let mut out = PathBuf::new();
        for c in joined.components() {
            match c {
                std::path::Component::ParentDir => {
                    out.pop();
                }
                std::path::Component::CurDir => {}
                other => out.push(other),
            }
        }
        out.display().to_string()
    };
    let base = dictation_core::env::var("TMPDIR").map(PathBuf::from).unwrap_or_else(|_| std::env::temp_dir());
    let template = std::ffi::CString::new(base.join("inkwire-transcribe-XXXXXX").display().to_string()).unwrap_or_default();
    let mut buf = template.into_bytes_with_nul();
    // SAFETY: mkdtemp writes the name in place into our NUL-terminated buffer (mode 0700).
    if unsafe { libc::mkdtemp(buf.as_mut_ptr() as *mut libc::c_char) }.is_null() {
        let f = fail("scratch", 73, format!("cannot make a private directory in {}: {}", base.display(), std::io::Error::last_os_error()));
        eprintln!("{}", error_line(&f, &abs));
        return f.exit;
    }
    buf.pop();
    let scratch = PathBuf::from(String::from_utf8_lossy(&buf).into_owned());
    std::env::set_var("DICTATION_GPT_SCRATCH_DIR", &scratch);
    guard_signals(scratch.clone(), abs.clone());
    let r = transcribe(&o, &abs, &scratch, started);
    while SIGNALLED.load(std::sync::atomic::Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(50));
    }
    remove_scratch(&scratch);
    match r {
        Ok(v) => {
            println!("{v}");
            0
        }
        Err(f) => {
            eprintln!("{}", error_line(&f, &abs));
            f.exit
        }
    }
}
