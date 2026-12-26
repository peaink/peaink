//! The person's ChatGPT account on this Mac, through dictation-core (the port of
//! ChatGPTDictation.swift § 3-4 and InkwireCore.swift's ports): the sign-in in Codex's layout
//! at `DICTATION_GPT_CODEX_HOME` (default the config folder's `chatgpt/`, so the live bridge's
//! sign-in is read in place), the core's refresh under the store's lock, the transcribe request
//! streamed from the recording, the browser and device-code sign-ins, and the long recording's
//! chunks (ffmpeg to Ogg Opus, three at a time, each retried once, joined by the core).
//!
//! `DICTATION_GPT_READ_ONLY=1` (a scratch copy reading the live sign-in): the store refuses its
//! lock and every write, so the core uses an unexpired token as it is and never refreshes. A
//! refresh from a second process would rotate the refresh token under the live bridge.

use super::counters::log;
use super::http::Ureq;
use super::run::run_process;
use dictation_core::chatgpt::browser::{BrowserPorts, DevUrandom, OpenUrl, StdLoopback};
use dictation_core::chatgpt::signin::{Failure, Next};
use dictation_core::chatgpt::store::{FileStore, Item, SecretStore, StoreError};
use dictation_core::chatgpt::proxy::{NoStore, Proxy};
use dictation_core::chatgpt::{jwt_claims, ChatGpt, Endpoints};
use dictation_core::transcriber::{Error, ErrorKind};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const USER_AGENT: &str = "dictation (macOS)";
/// How a person runs this binary from a shell: it is not on PATH. The app bundle's executable when this
/// process is one (the cask's install), else the bare install's path.
pub fn cli() -> String {
    match super::app_bundle::bundle_root() {
        Some(_) => format!("\"{}\" gpt-dictate", std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default()),
        None => "\"$HOME/Library/Application Support/dictation/dictation\" gpt-dictate".into(),
    }
}

pub fn codex_home() -> PathBuf {
    dictation_core::env::var_os("DICTATION_GPT_CODEX_HOME").map(PathBuf::from).unwrap_or_else(|| crate::config::get().state_dir.join("chatgpt"))
}

pub fn endpoints() -> Endpoints {
    let d = Endpoints::default();
    let env = |k: &str| dictation_core::env::var(k).ok();
    Endpoints {
        transcribe_url: env("DICTATION_GPT_TRANSCRIBE_URL").unwrap_or(d.transcribe_url),
        refresh_url: env("DICTATION_GPT_REFRESH_URL").unwrap_or(d.refresh_url),
        auth_issuer: env("DICTATION_GPT_AUTH_ISSUER").unwrap_or(d.auth_issuer),
        proxy: proxy(),
    }
}

/// Proxy mode (dictation-core's `chatgpt::proxy`): `DICTATION_GPT_PROXY_URL` and `DICTATION_GPT_PROXY_KEY_FILE`, else
/// config.toml's `[gpt_proxy]` (read through the kept settings, so no file is read per call unless one changed).
pub fn proxy() -> Proxy {
    let home = std::path::PathBuf::from(dictation_core::env::var("HOME").unwrap_or_default());
    Proxy::resolve(&|k| dictation_core::env::var(k).ok(), &crate::config::folder().extra, &crate::config::get().config_dir, &home)
}

/// A FileStore that never writes and never locks (`DICTATION_GPT_READ_ONLY=1`).
struct ReadOnly(FileStore);

impl SecretStore for ReadOnly {
    fn read(&self, item: Item) -> Result<Option<Vec<u8>>, StoreError> {
        self.0.read(item)
    }
    fn write(&self, _: Item, _: &[u8]) -> Result<(), StoreError> {
        Err(StoreError::Lock("read-only sign-in (DICTATION_GPT_READ_ONLY=1)".into()))
    }
    fn remove(&self, _: Item) -> Result<(), StoreError> {
        Err(StoreError::Lock("read-only sign-in (DICTATION_GPT_READ_ONLY=1)".into()))
    }
    fn with_lock(&self, _: &mut dyn FnMut()) -> Result<(), StoreError> {
        Err(StoreError::Lock("read-only sign-in (DICTATION_GPT_READ_ONLY=1): no refresh from this process".into()))
    }
    fn location(&self, item: Item) -> String {
        self.0.location(item)
    }
}

pub fn read_only() -> bool {
    dictation_core::env::var("DICTATION_GPT_READ_ONLY").as_deref() == Ok("1")
}

fn store(e: &Endpoints) -> Box<dyn SecretStore> {
    // Proxy mode opens no sign-in at all.
    if e.proxy.asked() {
        return Box::new(NoStore);
    }
    let fs = FileStore::new(codex_home());
    if read_only() { Box::new(ReadOnly(fs)) } else { Box::new(fs) }
}

/// Runs `f` with this Mac's ChatGPT account (in proxy mode, the proxy and no sign-in).
pub fn with_gpt<T>(f: impl FnOnce(&ChatGpt, &dyn SecretStore) -> T) -> T {
    let e = endpoints();
    let st = store(&e);
    let hint = format!("run: {} login", cli());
    let logf = |s: &str| log(s);
    let g = ChatGpt { endpoints: &e, http: &Ureq, store: &*st, clock: &dictation_core::time::SystemClock, user_agent: USER_AGENT, login_hint: &hint, log: &logf };
    f(&g, &*st)
}

pub struct Summary {
    pub present: bool,
    pub plan: Option<String>,
    pub email_domain: Option<String>,
    pub expires_unix: Option<i64>,
    pub last_refresh: Option<String>,
}

/// What `status` and doctor.sh print: never a token. Sends nothing.
pub fn summary() -> Summary {
    with_gpt(|g, st| {
        let s = g.token_status();
        let v: Value = st.read(Item::Auth).ok().flatten().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
        let claims = v["tokens"]["access_token"].as_str().and_then(jwt_claims).unwrap_or(Value::Null);
        let email = claims["https://api.openai.com/profile"]["email"].as_str();
        Summary {
            present: s.present,
            plan: claims["https://api.openai.com/auth"]["chatgpt_plan_type"].as_str().map(str::to_string),
            email_domain: email.and_then(|e| e.rsplit_once('@')).map(|(_, d)| d.to_string()),
            expires_unix: s.expires_unix,
            last_refresh: s.last_refresh,
        }
    })
}

/// This Mac as dictation-core's ChatGPT chain sees it (`gpt_chain::Shell`): the bridge's log, this Mac's sign-in,
/// its recordings folder, its keyterms and model-list cache, and its child processes through [`super::run`] (one
/// spawn at a time: macOS's pipes, run.rs). The speech endpoint's `Host` is in `orca_speech.rs`.
pub struct MacShell;
pub static SHELL: MacShell = MacShell;

impl dictation_core::gpt_chain::Shell for MacShell {
    fn log(&self, line: &str) {
        log(line)
    }
    fn with_chatgpt(&self, f: &mut dyn FnMut(&ChatGpt)) {
        with_gpt(|g, _| f(g))
    }
    fn recordings_dir(&self) -> PathBuf {
        recordings_dir()
    }
    fn keyterms_for_polish(&self, text: &str) -> Vec<String> {
        crate::keyterms::for_polish(text)
    }
    fn models_cache(&self) -> PathBuf {
        super::polish_call::models_path()
    }
    fn run(&self, program: &str, args: &[&str], timeout: Duration) -> Option<Vec<u8>> {
        let r = run_process(program, args, None, timeout, None);
        r.ok().then_some(r.stdout)
    }
    #[cfg(feature = "local-asr")]
    fn local_engine(&self) -> Option<Result<std::sync::Arc<dictation_core::local_asr::engine::LocalEngine>, Error>> {
        super::local_engine::resolve()
    }
}

pub use dictation_core::gpt_chain::{ffmpeg, Long, SINGLE_REQUEST_S};

/// Seconds of audio (dictation-core's gpt_chain: a WAV's header, else ffprobe).
pub fn duration(file: &Path) -> Option<f64> {
    dictation_core::gpt_chain::duration(&SHELL, file)
}

pub fn recordings_dir() -> PathBuf {
    dictation_core::env::var_os("DICTATION_GPT_RECORDINGS_DIR").map(PathBuf::from).unwrap_or_else(|| crate::config::live("Library/Caches/com.vanjobber.dictation").join("gpt-dictate"))
}

/// Any length (dictation-core's gpt_chain::transcribe_any): the silence gate, one request up to
/// [`SINGLE_REQUEST_S`] (`upload`, an Ogg Opus copy, sent instead when given), else ffmpeg's chunks joined. Blocking.
pub fn transcribe_any(file: &Path, upload: Option<&Path>, progress: &(dyn Fn(usize, usize) + Sync)) -> Result<Long, Error> {
    dictation_core::gpt_chain::transcribe_any(&SHELL, file, upload, progress)
}

/// The core's browser port: DICTATION_GPT_BROWSER names a program to run with the URL (the
/// hermetic sign-in test's stand-in for a person), else the default browser through `open`.
struct Opener;

impl OpenUrl for Opener {
    fn open(&self, url: &str) -> Result<(), String> {
        let program = dictation_core::env::var("DICTATION_GPT_BROWSER").unwrap_or_else(|_| "/usr/bin/open".into());
        let mut cmd = std::process::Command::new(&program);
        cmd.arg(url).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        super::run::spawn(&mut cmd).map(|mut c| {
            std::thread::spawn(move || c.wait());
        }).map_err(|e| format!("{program}: {e}"))
    }
}

pub enum SignIn {
    Browser,
    Start,
    Finish,
}

/// The core's sign-in, as `{"ok", "result"}` or `{"ok": false, "next", "message", "json"}`.
pub fn sign_in(which: SignIn, expect_email: Option<&str>, wait_s: Option<u64>) -> Result<Value, Failure> {
    let wait = |d: u64| Duration::from_secs(wait_s.unwrap_or(d).min(dictation_core::chatgpt::signin::CODE_LIFETIME_S as u64));
    with_gpt(|g, _| match which {
        SignIn::Start => g.signin_start(),
        SignIn::Finish => g.signin_finish(expect_email, wait(600)),
        SignIn::Browser => {
            let ports = BrowserPorts { loopback: &StdLoopback, open: &Opener, entropy: &DevUrandom };
            let show = |url: &str| eprintln!("Sign in to ChatGPT in the browser that opens. If none does, open this page yourself:\n{url}");
            dictation_core::chatgpt::browser::set_app_name(&super::name::current());
            g.signin_browser(&ports, expect_email, wait(300), &show)
        }
    })
}

/// Prints a sign-in answer: its JSON on stdout, its message on stderr; 0 ok, 1 try again, 2
/// start again.
pub fn report(r: Result<Value, Failure>) -> i32 {
    match r {
        Ok(v) => {
            println!("{}", sorted(&v));
            0
        }
        Err(f) => {
            if let Some(j) = f.json.filter(|j| !j.is_null()) {
                println!("{}", sorted(&j));
            }
            eprintln!("{}: {}", dictation_core::brand::identity::NAME, f.message);
            if f.next == Next::TryAgain { 1 } else { 2 }
        }
    }
}

/// JSON with sorted keys (JSONSerialization .sortedKeys): serde_json's map is a BTreeMap.
pub fn sorted(v: &Value) -> String {
    let v: Value = serde_json::from_str(&v.to_string()).unwrap_or(Value::Null);
    v.to_string()
}

pub fn status_json(s: &Summary, mode: &str, source: &str, mic: &str) -> Value {
    let e = endpoints();
    let mut o = json!({"mode": mode, "mode_source": source, "codex_home": codex_home().display().to_string(), "signed_in": s.present,
        "microphone_for_this_process": mic, "transcribe_url": e.transcribe_url, "proxy": e.proxy.status(),
        "proxy_env": [dictation_core::chatgpt::proxy::ENV_URL, dictation_core::chatgpt::proxy::ENV_KEY_FILE]});
    if let Some(p) = &s.plan {
        o["plan"] = p.clone().into();
    }
    if let Some(d) = &s.email_domain {
        o["email_domain"] = d.clone().into();
    }
    if let Some(e) = s.expires_unix {
        o["access_token_expires"] = crate::spelling_tools::iso8601(e).into();
    }
    if let Some(l) = &s.last_refresh {
        o["last_refresh"] = l.clone().into();
    }
    o
}

/// Exit code of a transcription failure: 2 sign in, 3 nothing heard, 1 retry.
pub fn exit_code(e: &Error) -> i32 {
    match e.kind {
        ErrorKind::SignIn => 2,
        ErrorKind::NothingHeard => 3,
        _ => 1,
    }
}
