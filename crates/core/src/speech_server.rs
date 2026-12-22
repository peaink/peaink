//! The OpenAI-compatible speech endpoint Orca IDE's microphone uses (feature `speech-server`, Unix), the Mac's and the
//! Linux binary's one implementation (moved from the Mac shell's `orca_speech.rs` on 2026-12-08; before it,
//! OrcaSpeechEndpoint.swift). On 127.0.0.1: `POST <base>/audio/transcriptions` (multipart `file` and `model`),
//! `GET /v1/info` (API 2), `POST /v1/polish {text, template}`. A recording is transcribed as a ⌥⌥ dictation is
//! ([`crate::gpt_chain::transcribe_any`]), custom-spelled, its closing thank-you scrubbed (Orca has its own Send,
//! [`crate::voice_send`]), and polished with the `prompt` template unless the client asks for another or for `raw`; a
//! polish failure answers the raw text. A Bearer key (the shell's key file, 0600, made on first use) is required; the
//! body is streamed to a 0600 file and read back mapped (file pages, outside the footprint), never held whole on the
//! heap, and capped at 32 MB; it follows the `gpt-dictate` switch (off: 503). Logs carry sizes and timings, never the
//! text.
//!
//! Plain std: a `TcpListener`, its own head and multipart parsers, the core's HTTP port for ChatGPT. Nothing here
//! touches a display, a keyboard or an audio device, so it runs on a headless server.
//!
//! Threads: one accept loop, a thread per connection for reading, and the transcription and polish of one request at
//! a time (a lock), as the Swift's serial work queue.

use crate::custom_spelling::CustomSpelling;
use crate::gpt_chain::{self, Shell};
use crate::polish::Settings;
use crate::switches::{Mode, GPT_DICTATE};
use crate::transcriber::ErrorKind;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const DEFAULT_PORT: u16 = 47622;
const TEMPLATE: &str = "prompt";
const MAX_BODY: usize = 32 << 20;
const MAX_HEAD: usize = 16 << 10;
const API: i64 = 2;
/// The exit code of `serve` when it cannot listen (EX_TEMPFAIL), so launchd or systemd starts it again.
pub const LISTEN_FAILED: i32 = 75;

/// What the endpoint needs from a shell beyond the ChatGPT chain's [`Shell`].
pub trait Host: Shell {
    /// The settings folder, where the `gpt-dictate` switch file is.
    fn settings_dir(&self) -> PathBuf;
    /// The polish styles as they are now (the built-in ones with the person's polish.toml over them).
    fn polish_settings(&self) -> Result<Settings, Vec<String>>;
    /// The person's polish.toml, named in a log line when it gives no usable template.
    fn polish_file(&self) -> PathBuf;
    /// The custom spelling as it is now.
    fn custom_spelling(&self) -> Arc<CustomSpelling>;
    /// The endpoint's API key file (made on first use, 0600).
    fn key_file(&self) -> PathBuf;
    /// The command a person runs this binary as (`dictation`, a seat's name), for the messages.
    fn command(&self) -> String;
    /// How a person sends a kept clip again: the command line its path follows.
    fn retry_command(&self) -> String;
    /// `serve`'s options after `--port N`, for the usage.
    fn serve_options(&self) -> &'static str {
        ""
    }
    /// A last line for the usage (the Mac's daemon runs the listener too).
    fn usage_note(&self) -> String {
        String::new()
    }
    /// One more thing a standalone `serve` logs at its start (where it reads the sign-in).
    fn serve_note(&self) -> Option<String> {
        None
    }
}

/// `DICTATION_ORCA_SPEECH_PORT`, else 47622; None when it says 0 (off) or is not a port.
pub fn port() -> Option<u16> {
    match crate::env::var("DICTATION_ORCA_SPEECH_PORT") {
        Err(_) => Some(DEFAULT_PORT),
        Ok(v) => v.trim().parse::<u16>().ok().filter(|p| *p != 0),
    }
}

/// `DICTATION_ORCA_SPEECH_KEY_FILE`, else the shell's default.
pub fn key_path(default: PathBuf) -> PathBuf {
    crate::env::var_os("DICTATION_ORCA_SPEECH_KEY_FILE").map(PathBuf::from).unwrap_or(default)
}

/// The endpoint's API key: read it, or (create) make a random one, 0600.
pub fn key(h: &dyn Host, create: bool) -> Option<String> {
    let p = h.key_file();
    if let Ok(t) = std::fs::read_to_string(&p) {
        let k = t.trim().to_string();
        if k.chars().count() >= 32 {
            return Some(k);
        }
    }
    if !create {
        return None;
    }
    let k = format!("iw-{}", gpt_chain::random_hex(24));
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let mut f = std::fs::OpenOptions::new().create(true).truncate(true).write(true).mode(0o600).open(&p).ok()?;
    f.write_all(format!("{k}\n").as_bytes()).ok()?;
    Some(k)
}

// ── pure parsing ───────────────────────────────────────────────────────────

pub struct Head {
    pub method: String,
    pub path: String,
    pub headers: std::collections::HashMap<String, String>,
    pub body_start: usize,
}

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() || from > hay.len() - needle.len() {
        return None;
    }
    (from..=hay.len() - needle.len()).find(|&i| &hay[i..i + needle.len()] == needle)
}

pub fn parse_head(buf: &[u8]) -> Option<Head> {
    let end = find(buf, b"\r\n\r\n", 0)?;
    let text = String::from_utf8_lossy(&buf[..end]);
    let mut lines = text.split("\r\n");
    let first: Vec<&str> = lines.next()?.split(' ').filter(|s| !s.is_empty()).collect();
    if first.len() < 2 {
        return None;
    }
    let mut headers = std::collections::HashMap::new();
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            headers.insert(k.trim().to_lowercase(), v.trim().to_string());
        }
    }
    Some(Head { method: first[0].into(), path: first[1].into(), headers, body_start: end + 4 })
}

pub fn boundary(ct: Option<&str>) -> Option<String> {
    let ct = ct?;
    if !ct.to_lowercase().starts_with("multipart/form-data") {
        return None;
    }
    for p in ct.split(';').skip(1) {
        let kv = p.trim();
        if kv.to_lowercase().starts_with("boundary=") {
            let mut b = kv["boundary=".len()..].to_string();
            if b.len() >= 2 && b.starts_with('"') && b.ends_with('"') {
                b = b[1..b.len() - 1].to_string();
            }
            return (!b.is_empty()).then_some(b);
        }
    }
    None
}

pub struct Part {
    pub name: String,
    pub filename: Option<String>,
    pub range: std::ops::Range<usize>,
}

pub fn parts(body: &[u8], boundary: &str) -> Vec<Part> {
    let delim = format!("--{boundary}").into_bytes();
    let mut next_delim = b"\r\n".to_vec();
    next_delim.extend_from_slice(&delim);
    let mut out = Vec::new();
    let Some(mut cur) = find(body, &delim, 0) else { return out };
    loop {
        let after = cur + delim.len();
        if body.len() >= after + 2 && &body[after..after + 2] == b"--" {
            break;
        }
        let Some(head_end) = find(body, b"\r\n\r\n", after) else { break };
        let Some(next) = find(body, &next_delim, head_end + 4) else { break };
        let head = String::from_utf8_lossy(&body[after..head_end]);
        let (mut name, mut filename) = (None, None);
        for line in head.split("\r\n").filter(|l| l.to_lowercase().starts_with("content-disposition:")) {
            for attr in line.split(';').skip(1) {
                let kv = attr.trim();
                let value = |k: &str| {
                    kv.strip_prefix(&format!("{k}=")).map(|v| if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') { v[1..v.len() - 1].to_string() } else { v.to_string() })
                };
                if let Some(v) = value("name") {
                    name = Some(v);
                }
                if let Some(v) = value("filename") {
                    filename = Some(v);
                }
            }
        }
        if let Some(name) = name {
            out.push(Part { name, filename, range: head_end + 4..next });
        }
        cur = next + 2;
    }
    out
}

pub fn route(path: &str) -> Option<&'static str> {
    let p = path.split('?').next().unwrap_or(path);
    if p.ends_with("/audio/transcriptions") {
        Some("transcriptions")
    } else if p.ends_with("/v1/polish") {
        Some("polish")
    } else if p.ends_with("/v1/info") {
        Some("info")
    } else {
        None
    }
}

fn error(message: &str) -> Value {
    json!({"error": {"message": message}})
}

/// Constant-time comparison of the presented key with the expected one.
pub fn key_matches(auth: Option<&str>, key: &str) -> bool {
    let Some(a) = auth.filter(|a| a.to_lowercase().starts_with("bearer ")) else { return false };
    let got = a[7..].trim().as_bytes();
    let want = key.as_bytes();
    if got.len() != want.len() {
        return false;
    }
    got.iter().zip(want).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

#[derive(Debug, PartialEq, Eq)]
pub enum Choice {
    Raw,
    Template(String),
}

pub fn choice(field: Option<&str>, templates: &[String]) -> Choice {
    let v = field.unwrap_or("").trim().to_lowercase();
    if v == "raw" {
        Choice::Raw
    } else if templates.contains(&v) {
        Choice::Template(v)
    } else {
        Choice::Template(TEMPLATE.into())
    }
}

/// A file mapped read-only (mmap, MAP_PRIVATE): its pages are the file's own, clean and reclaimable, so reading a
/// large file this way adds nothing to the process's footprint, where `std::fs::read` puts every byte on the heap
/// (orca-speech's 6-minute upload: +11.4 MB, which malloc then kept for minutes after the free). The file must not
/// shrink while mapped (a read past its new end faults); only the endpoint's own 0600 staging files are mapped.
struct Mapped {
    ptr: *mut libc::c_void,
    len: usize,
}

impl Mapped {
    fn file(f: &std::fs::File) -> std::io::Result<Mapped> {
        use std::os::fd::AsRawFd;
        let len = usize::try_from(f.metadata()?.len()).map_err(|_| std::io::Error::other("file too large to map"))?;
        if len == 0 {
            return Ok(Mapped { ptr: std::ptr::null_mut(), len: 0 });
        }
        // SAFETY: a fresh read-only private mapping of an open file; checked against MAP_FAILED.
        let ptr = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_PRIVATE, f.as_raw_fd(), 0) };
        if ptr == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Mapped { ptr, len })
    }
}

impl std::ops::Deref for Mapped {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        if self.len == 0 {
            return &[];
        }
        // SAFETY: ptr..ptr+len is mapped readable until drop.
        unsafe { std::slice::from_raw_parts(self.ptr.cast::<u8>(), self.len) }
    }
}

impl Drop for Mapped {
    fn drop(&mut self) {
        if self.len != 0 {
            // SAFETY: unmaps exactly the region mmap returned.
            unsafe { libc::munmap(self.ptr, self.len) };
        }
    }
}

// ── the chain ──────────────────────────────────────────────────────────────

fn live(h: &dyn Host) -> bool {
    GPT_DICTATE.read_in(&h.settings_dir()).0 == Mode::Live
}

fn off(h: &dyn Host) -> (u16, Value) {
    (503, error(&format!("{}'s ChatGPT dictation is off ({})", crate::brand::DISPLAY_NAME, GPT_DICTATE.path_in(&h.settings_dir()).display())))
}

fn template_ids(h: &dyn Host) -> Vec<String> {
    h.polish_settings().map(|s| s.templates.iter().map(|t| t.id.clone()).collect()).unwrap_or_default()
}

/// Polish `text` as asked (fail-open to the text).
fn polish_text(h: &'static dyn Host, text: &str, c: &Choice, id: &str, note: &str) -> String {
    let Choice::Template(want) = c else {
        h.log(&format!("[orca-speech] id={id} {note}raw requested: {} chars, no polish", text.chars().count()));
        return text.into();
    };
    let unusable = || h.log(&format!("[orca-speech] id={id} no usable '{want}' template in {} -- returning the raw text", h.polish_file().display()));
    let Ok(settings) = h.polish_settings() else {
        unusable();
        return text.into();
    };
    let (Some(t), Some(m)) = (settings.template(want).or_else(|| settings.template(TEMPLATE)), settings.model(&settings.default_model)) else {
        unusable();
        return text.into();
    };
    let t0 = Instant::now();
    let (r, used) = gpt_chain::polish_any(h, text, &settings, t, m);
    match r {
        Ok(p) => {
            h.log(&format!("[orca-speech] id={id} {note}{} with {} in {} ms: {} -> {} chars", t.id, used.id, t0.elapsed().as_millis(), text.chars().count(), p.chars().count()));
            p
        }
        Err(e) => {
            h.log(&format!("[orca-speech] id={id} polish FAILED ({}) -- returning the raw text ({} chars)", e.message, text.chars().count()));
            text.into()
        }
    }
}

fn info(h: &dyn Host) -> Value {
    let templates: Vec<Value> = h.polish_settings().map(|s| s.templates.iter().map(|t| json!({"id": t.id, "name": t.name, "note": t.note.clone().unwrap_or_default()})).collect()).unwrap_or_default();
    json!({"api": API, "default_template": TEMPLATE, "dictation": if live(h) { "live" } else { "off" }, "raw": "raw", "service": concat!(crate::identity_name!(), "-stt"), "templates": templates})
}

fn answer(h: &'static dyn Host, audio: &Path, id: &str, model: Option<&str>) -> (u16, Value) {
    if !live(h) {
        return off(h);
    }
    let began = Instant::now();
    let raw = match gpt_chain::transcribe_any(h, audio, None, &|_, _| {}) {
        Ok(r) => r.text,
        Err(e) => {
            h.log(&format!("[orca-speech] id={id} transcription failed: {}", e.message));
            return match e.kind {
                ErrorKind::NothingHeard => (200, json!({"text": ""})),
                ErrorKind::SignIn => (503, error(&format!("{}'s ChatGPT sign-in needs renewing: run `{} gpt-dictate login`", crate::brand::DISPLAY_NAME, h.command()))),
                _ => (502, error(&format!("ChatGPT transcription failed: {}", e.message))),
            };
        }
    };
    let t_ms = began.elapsed().as_millis();
    let (mut text, hits) = h.custom_spelling().apply_hits(&raw);
    if let Some(s) = crate::voice_send::find(&text).and_then(|m| m.scrubbed) {
        text = s;
    }
    let text = text.trim().to_string();
    if text.is_empty() {
        return (200, json!({"text": ""}));
    }
    let c = choice(model, &template_ids(h));
    let out = polish_text(h, &text, &c, id, &format!("transcribed in {t_ms} ms, {} custom spelling hit(s), ", hits.len()));
    (200, json!({"text": out}))
}

static WORK: Mutex<()> = Mutex::new(());

fn reply(s: &mut TcpStream, status: u16, body: &Value) {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Error",
    };
    let b = body.to_string();
    let _ = write!(s, "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}", b.len());
    let _ = s.flush();
}

fn short_id() -> String {
    gpt_chain::random_hex(4)
}

/// One connection: the head, the key, the body streamed to a 0600 file, then the work.
fn handle(h: &'static dyn Host, mut s: TcpStream, key: &str) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(60)));
    let mut head = Vec::new();
    let mut buf = vec![0u8; 1 << 16];
    let hd = loop {
        let n = match s.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        head.extend_from_slice(&buf[..n]);
        if let Some(hd) = parse_head(&head) {
            break hd;
        }
        if head.len() > MAX_HEAD {
            return reply(&mut s, 400, &error("request head too large"));
        }
    };
    let Some(r) = route(&hd.path) else { return reply(&mut s, 404, &error(&format!("not found: {}", hd.path))) };
    if hd.method != if r == "info" { "GET" } else { "POST" } {
        return reply(&mut s, 405, &error(if r == "info" { "GET only" } else { "POST only" }));
    }
    if !key_matches(hd.headers.get("authorization").map(String::as_str), key) {
        return reply(&mut s, 401, &error(&format!("{} rejected this API key (see `{} orca-speech key`)", crate::brand::DISPLAY_NAME, h.command())));
    }
    if r == "info" {
        return reply(&mut s, 200, &info(h));
    }
    let Some(len) = hd.headers.get("content-length").and_then(|v| v.trim().parse::<usize>().ok()) else { return reply(&mut s, 400, &error("Content-Length is required")) };
    if len > MAX_BODY {
        return reply(&mut s, 413, &error(&format!("over {} MB", MAX_BODY >> 20)));
    }
    let dir = h.recordings_dir();
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700));
    let body_path = dir.join(format!("orca-{}.body", short_id()));
    let mut rm = Rm(vec![body_path.clone()]);
    let Ok(mut f) = std::fs::OpenOptions::new().create(true).truncate(true).write(true).read(true).mode(0o600).open(&body_path) else {
        return reply(&mut s, 503, &error("cannot stage the upload"));
    };
    let first = &head[hd.body_start.min(head.len())..];
    let mut got = first.len().min(len);
    let _ = f.write_all(&first[..got]);
    while got < len {
        let n = match s.read(&mut buf[..(len - got).min(1 << 16)]) {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        if f.write_all(&buf[..n]).is_err() {
            return reply(&mut s, 503, &error("cannot stage the upload"));
        }
        got += n;
    }
    drop(f);
    let id = short_id();
    let _work = WORK.lock().unwrap_or_else(|e| e.into_inner());
    let (status, body) = if r == "polish" { polish_request(h, &body_path, &id) } else { transcription(h, &body_path, &hd, &id, &mut rm) };
    reply(&mut s, status, &body);
}

fn polish_request(h: &'static dyn Host, body: &Path, id: &str) -> (u16, Value) {
    let obj: Option<Value> = std::fs::read(body).ok().and_then(|d| serde_json::from_slice(&d).ok());
    let Some(text) = obj.as_ref().and_then(|o| o["text"].as_str()).map(|t| t.trim().to_string()).filter(|t| !t.is_empty()) else {
        return (400, error("the body must be JSON {\"text\": \"...\", \"template\": \"...\"}"));
    };
    if !live(h) {
        return off(h);
    }
    let names = template_ids(h);
    let asked = obj.as_ref().and_then(|o| o["template"].as_str()).map(str::to_lowercase);
    if let Some(a) = &asked {
        if a != "raw" && !names.contains(a) {
            return (400, error(&format!("no template {a}; GET /v1/info lists them")));
        }
    }
    let c = choice(asked.as_deref(), &names);
    (200, json!({"text": polish_text(h, &text, &c, id, "reprocess, ")}))
}

fn transcription(h: &'static dyn Host, body_path: &Path, hd: &Head, id: &str, rm: &mut Rm) -> (u16, Value) {
    let Some(b) = boundary(hd.headers.get("content-type").map(String::as_str)) else { return (400, error("multipart/form-data with a boundary is required")) };
    // Mapped, not read: a 6-minute recording is an 11.4 MB body, which on the heap held the
    // bridge at 27 MB for minutes after the answer (2026-11-29, 6.4.0's first hour live).
    let Ok(body) = std::fs::File::open(body_path).and_then(|f| Mapped::file(&f)) else { return (503, error("cannot read the staged upload")) };
    let ps = parts(&body, &b);
    let Some(file) = ps.iter().find(|p| p.name == "file" && !p.range.is_empty()) else { return (400, error("no audio: the form needs a `file` field")) };
    let ext = Path::new(file.filename.as_deref().unwrap_or("dictation.wav")).extension().map(|e| e.to_string_lossy().to_lowercase()).filter(|e| !e.is_empty()).unwrap_or_else(|| "wav".into());
    let audio = body_path.with_extension(ext);
    rm.0.push(audio.clone());
    let ok = std::fs::OpenOptions::new().create(true).truncate(true).write(true).mode(0o600).open(&audio).and_then(|mut f| f.write_all(&body[file.range.clone()])).is_ok();
    if !ok {
        return (503, error("cannot stage the audio"));
    }
    let levels = crate::audio::wav_file_levels(&audio).ok().map(|l| format!(", {}", l.describe())).unwrap_or_default();
    h.log(&format!("[orca-speech] id={id} {} bytes of audio{levels}", file.range.len()));
    let model = ps.iter().find(|p| p.name == "model").map(|p| String::from_utf8_lossy(&body[p.range.clone()]).into_owned());
    drop(body);
    let (status, v) = answer(h, &audio, id, model.as_deref());
    // A clip that failed or came back empty is kept, like a failed ⌥⌥ recording.
    if status == 502 || v == json!({"text": ""}) {
        let kept = h.recordings_dir().join(format!("orca-kept-{id}.wav"));
        if std::fs::rename(&audio, &kept).is_ok() {
            h.log(&format!("[orca-speech] id={id} kept {}; retry: {} {}", kept.display(), h.retry_command(), kept.display()));
        }
    }
    (status, v)
}

/// The request's staged files, removed when it ends, whatever the answer.
struct Rm(Vec<PathBuf>);

impl Drop for Rm {
    fn drop(&mut self) {
        for p in &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Listens on 127.0.0.1:`port` on a thread of its own. `exit_on_failure`: the standalone `serve` exits
/// [`LISTEN_FAILED`] so launchd or systemd can retry; the Mac's daemon only logs.
pub fn start(h: &'static dyn Host, port: u16, key: String, exit_on_failure: bool) -> bool {
    let l = match TcpListener::bind(("127.0.0.1", port)) {
        Ok(l) => l,
        Err(e) => {
            h.log(&format!("[orca-speech] *** listener failed on port {port}: {e}{}", if exit_on_failure { " -- exiting so the service manager restarts it" } else { "" }));
            if exit_on_failure {
                std::process::exit(LISTEN_FAILED);
            }
            return false;
        }
    };
    h.log(&format!("[orca-speech] listening on http://127.0.0.1:{port}/v1 (template {TEMPLATE})"));
    // Proxy mode: say where transcriptions go and that polish is off (never the key).
    let proxy = gpt_chain::gpt(h, |g| g.endpoints.proxy.clone());
    match proxy.target() {
        Some(Ok((url, key_file))) => h.log(&format!("[orca-speech] proxy mode: transcriptions go to {} with the key in {}; polish is off (raw text is returned)", crate::chatgpt::proxy::shown_url(url), key_file.display())),
        Some(Err(e)) => h.log(&format!("[orca-speech] *** proxy mode is misconfigured: {} (every transcription fails until it is fixed)", e.message)),
        None => {}
    }
    let _ = std::thread::Builder::new().name("inkwire-orca-speech".into()).spawn(move || {
        for c in l.incoming().flatten() {
            let k = key.clone();
            let _ = std::thread::Builder::new().name("inkwire-orca-speech-conn".into()).spawn(move || handle(h, c, &k));
        }
    });
    true
}

/// `<command> orca-speech url | key | serve [--port N]`: 0 ok, 1 cannot, 64 usage; `serve` runs until killed (exit
/// [`LISTEN_FAILED`] when it cannot listen).
pub fn cli(h: &'static dyn Host, args: &[String]) -> i32 {
    match args.first().map(String::as_str) {
        Some("url") => match port() {
            Some(p) => {
                println!("http://127.0.0.1:{p}/v1");
                0
            }
            None => {
                eprintln!("the listener is off (DICTATION_ORCA_SPEECH_PORT=0)");
                1
            }
        },
        Some("key") => match key(h, true) {
            Some(k) => {
                println!("{k}");
                0
            }
            None => {
                eprintln!("cannot read or create {}", h.key_file().display());
                1
            }
        },
        Some("serve") => {
            let mut p = port().unwrap_or(DEFAULT_PORT);
            if let Some(v) = args.iter().position(|a| a == "--port").and_then(|i| args.get(i + 1)).and_then(|v| v.parse().ok()) {
                p = v;
            }
            let Some(k) = key(h, true) else {
                eprintln!("cannot start the listener on port {p}: cannot read or create {}", h.key_file().display());
                return 1;
            };
            if let Some(n) = h.serve_note() {
                h.log(&format!("[orca-speech] {n}"));
            }
            start(h, p, k, true);
            loop {
                std::thread::park();
            }
        }
        _ => {
            let c = h.command();
            let pad = " ".repeat(c.len());
            eprintln!(
                "usage: {c} orca-speech url             the base URL to enter in Orca (Settings > Dictation > OpenAI-compatible)\n       {pad} orca-speech key             the API key to enter there (made on first use, {})\n       {pad} orca-speech serve [--port N]{} run only the listener in the foreground (exit {LISTEN_FAILED} when it cannot listen)\nThe port: --port, else DICTATION_ORCA_SPEECH_PORT, else {DEFAULT_PORT}.{}",
                h.key_file().display(),
                h.serve_options(),
                h.usage_note()
            );
            64
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_and_choice() {
        let body = b"--XX\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nraw\r\n--XX\r\nContent-Disposition: form-data; name=\"file\"; filename=\"d.wav\"\r\n\r\nRIFF\r\n--XX--\r\n";
        let p = parts(body, "XX");
        assert_eq!(p.len(), 2);
        assert_eq!(&body[p[1].range.clone()], b"RIFF");
        assert_eq!(choice(Some("raw"), &[]), Choice::Raw);
        // A client may send any model name: a name that is no template keeps the default, as it did before the
        // `inkwire-` prefix rule was dropped.
        assert_eq!(choice(Some("inkwire-prompt"), &["prompt".into()]), Choice::Template("prompt".into()));
        assert_eq!(choice(Some("x"), &[]), Choice::Template("prompt".into()));
        assert!(key_matches(Some("Bearer abc"), "abc") && !key_matches(Some("Bearer abd"), "abc"));
    }

    #[test]
    fn head_routes_and_boundaries() {
        let h = parse_head(b"POST /v1/audio/transcriptions?x=1 HTTP/1.1\r\nContent-Type: multipart/form-data; boundary=\"b1\"\r\nContent-Length: 5\r\n\r\nhello").unwrap();
        assert_eq!((h.method.as_str(), route(&h.path)), ("POST", Some("transcriptions")));
        assert_eq!(boundary(h.headers.get("content-type").map(String::as_str)).as_deref(), Some("b1"));
        assert_eq!(&b"POST /v1/audio/transcriptions?x=1 HTTP/1.1\r\nContent-Type: multipart/form-data; boundary=\"b1\"\r\nContent-Length: 5\r\n\r\nhello"[h.body_start..], b"hello");
        assert_eq!((route("/v1/info"), route("/v1/polish"), route("/v1/chat/completions")), (Some("info"), Some("polish"), None));
        assert_eq!(boundary(Some("application/json")), None);
        assert!(parse_head(b"GET / HTTP/1.1\r\n").is_none(), "no end of head yet");
    }

    #[test]
    fn a_mapped_file_reads_back_and_an_empty_one_is_empty() {
        let d = std::env::temp_dir().join(format!("speech-server-map-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a"), b"abc").unwrap();
        std::fs::write(d.join("e"), b"").unwrap();
        assert_eq!(&*Mapped::file(&std::fs::File::open(d.join("a")).unwrap()).unwrap(), b"abc");
        assert!(Mapped::file(&std::fs::File::open(d.join("e")).unwrap()).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(d);
    }
}
