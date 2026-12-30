//! Which service transcribes, and the calls the resident and the commands share: the operator's
//! speech endpoint (read from `~/.config/dictation-stt/base-url` and `key` at every call, as the
//! Python client did) or the person's own ChatGPT account (dictation-core's sign-in, kept by
//! inkwire-linux's store), then the person's custom spelling and keyterms.

use super::paths::{log, Client, Paths};
use dictation_core::chatgpt::proxy::{NoStore, Proxy};
use dictation_core::chatgpt::{store::SecretStore, ChatGpt, Endpoints};
use dictation_core::speech_endpoint::SpeechEndpoint;
use dictation_core::transcriber::{self, Cause, Error, ErrorKind, Upload};
use std::path::{Path, PathBuf};
use std::time::Instant;

pub const USER_AGENT: &str = "dictation (Linux)";
/// Ends every ChatGPT error that needs a new sign-in: the seat's own command.
pub fn login_hint() -> String {
    format!("sign in again: {} gpt-dictate login", super::paths::seat_name())
}


/// Which service transcribes: the operator's speech endpoint, or the person's ChatGPT account.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EngineKind {
    Endpoint,
    ChatGpt,
}

impl EngineKind {
    pub fn choose(cfg: &Client, p: &Paths) -> EngineKind {
        match cfg.engine.as_str() {
            "chatgpt" => EngineKind::ChatGpt,
            "endpoint" => EngineKind::Endpoint,
            _ if p.conf.join("base-url").exists() => EngineKind::Endpoint,
            _ => EngineKind::ChatGpt,
        }
    }
}

fn env(k: &str) -> Option<String> {
    dictation_core::env::var(k).ok().filter(|v| !v.is_empty())
}

/// The servers: `DICTATION_GPT_<X>` (the Mac's names, which the shared suites set), else `DICTATION_<X>`, else
/// OpenAI's; and proxy mode ([`proxy`]).
pub fn endpoints(p: &Paths) -> Endpoints {
    let d = Endpoints::default();
    let pick = |x: &str| env(&format!("DICTATION_GPT_{x}")).or_else(|| env(&format!("DICTATION_{x}")));
    Endpoints { transcribe_url: pick("TRANSCRIBE_URL").unwrap_or(d.transcribe_url), refresh_url: pick("REFRESH_URL").unwrap_or(d.refresh_url), auth_issuer: pick("AUTH_ISSUER").unwrap_or(d.auth_issuer), proxy: proxy(p) }
}

/// Proxy mode (dictation-core's `chatgpt::proxy`): `DICTATION_GPT_PROXY_URL` and `DICTATION_GPT_PROXY_KEY_FILE`, else
/// config.toml's `[gpt_proxy]` in the settings folder. The same on the seat and in `orca-speech serve`.
pub fn proxy(p: &Paths) -> Proxy {
    let home = PathBuf::from(dictation_core::env::var("HOME").unwrap_or_default());
    let cfg = dictation_core::layers::FolderConfig::load_for(&p.inkwire_conf, super::paths::KNOWN, &super::paths::computer());
    Proxy::resolve_loaded(&|k| dictation_core::env::var(k).ok(), cfg.as_ref().map(|c| &c.extra).map_err(|e| e.to_string()), &p.inkwire_conf, &home)
}

static AUTH_FILE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// `--auth FILE` (before any command): the ChatGPT sign-in is that file (0600) for this run, for `gpt-dictate
/// login|status|logout`, `signin`, `transcribe` and `orca-speech serve` alike; never the Secret Service.
pub fn take_auth_file(args: &mut Vec<String>) -> Result<(), String> {
    let Some(i) = args.iter().position(|a| a == "--auth") else { return Ok(()) };
    let Some(f) = args.get(i + 1).filter(|f| !f.is_empty() && !f.starts_with("--")).cloned() else { return Err("--auth needs a file".into()) };
    args.drain(i..i + 2);
    let f = PathBuf::from(f);
    let f = if f.is_absolute() { f } else { std::env::current_dir().map(|d| d.join(&f)).unwrap_or(f) };
    let _ = AUTH_FILE.set(f);
    Ok(())
}

/// The sign-in file `--auth` named, if any.
pub fn auth_file() -> Option<&'static Path> {
    AUTH_FILE.get().map(PathBuf::as_path)
}

/// Where the sign-in is kept: `--auth FILE`; else `DICTATION_GPT_CODEX_HOME`'s folder (a test's scratch sign-in, as on
/// the Mac); else the Secret Service when it answers, else `~/.local/share/dictation/chatgpt/auth.json` (0600).
pub fn token_store(p: &Paths) -> Box<dyn SecretStore + Send + Sync> {
    if let Some(f) = auth_file() {
        return Box::new(dictation_core::chatgpt::store::FileStore::for_file(f));
    }
    if let Some(d) = dictation_core::env::var_os("DICTATION_GPT_CODEX_HOME").filter(|d| !d.is_empty()) {
        return Box::new(dictation_core::chatgpt::store::FileStore::new(PathBuf::from(d)));
    }
    dictation_linux::open_store(&p.chatgpt_dir, log)
}

pub fn with_chatgpt<T>(p: &Paths, f: impl FnOnce(&ChatGpt) -> T) -> T {
    let http = dictation_linux::http::Ureq;
    let ep = endpoints(p);
    // Proxy mode opens no sign-in (no Secret Service, no file).
    let store: Box<dyn SecretStore + Send + Sync> = if ep.proxy.asked() { Box::new(NoStore) } else { token_store(p) };
    let hint = login_hint();
    f(&ChatGpt { endpoints: &ep, http: &http, store: &*store, clock: &dictation_core::time::SystemClock, user_agent: USER_AGENT, login_hint: &hint, log: &log })
}

/// The speech endpoint's base URL and key, read each time (the Python `_base_and_key`).
pub fn endpoint_settings(p: &Paths) -> Result<(String, String), Error> {
    let read = |n: &str| std::fs::read_to_string(p.conf.join(n)).map(|s| s.trim().to_string());
    match (read("base-url"), read("key")) {
        (Ok(b), Ok(k)) => Ok((b.trim_end_matches('/').to_string(), k)),
        (Err(e), _) | (_, Err(e)) => {
            let why = match e.kind() {
                std::io::ErrorKind::NotFound => "No such file or directory".to_string(),
                std::io::ErrorKind::PermissionDenied => "Permission denied".to_string(),
                _ => e.to_string(),
            };
            Err(Error::new(ErrorKind::Provider, why).with_cause(Cause::Settings))
        }
    }
}

pub fn with_endpoint<T>(p: &Paths, language: &str, f: impl FnOnce(&SpeechEndpoint) -> Result<T, Error>) -> Result<T, Error> {
    let (base, key) = endpoint_settings(p)?;
    let http = dictation_linux::http::Ureq;
    f(&SpeechEndpoint { base, key, language: Some(language.to_string()).filter(|l| !l.is_empty()), http: &http, user_agent: USER_AGENT, log: &log })
}

/// Transcribe a WAV with the shared rules (silence gate, trimming), then the person's custom
/// spelling and keyterms (the Mac's raw-path correction). The time it took.
pub fn transcribe(p: &Paths, kind: EngineKind, language: &str, wav: &Path) -> (Result<String, Error>, f32) {
    let t0 = Instant::now();
    let bytes = std::fs::metadata(wav).map(|m| m.len()).unwrap_or(0);
    let levels = dictation_core::audio::wav_file_levels(wav).ok();
    if let Some(l) = &levels {
        log(&l.log_line());
    }
    let up = Upload { file: wav, bytes, levels: levels.as_ref() };
    // The local engine when the person chose it in config.toml's [engine] (feature local-asr): it wins over the seat's
    // own engine key, and a choice that cannot run fails with its message, never another engine.
    #[cfg(feature = "local-asr")]
    if let Some(local) = super::local_engine::resolve(p) {
        let r = local.and_then(|e| transcriber::transcribe(&*e, &up));
        return (r.map(|t| finish_text(p, &t).0), t0.elapsed().as_secs_f32());
    }
    let r = match kind {
        EngineKind::Endpoint => with_endpoint(p, language, |ep| transcriber::transcribe(ep, &up)),
        EngineKind::ChatGpt => with_chatgpt(p, |g| transcriber::transcribe(g, &up)),
    };
    (r.map(|t| finish_text(p, &t).0), t0.elapsed().as_secs_f32())
}

/// Where `kind` comes from on this seat (dictation-core layers): an environment override, else
/// `~/.config/dictation/config.toml`'s `[files]`, else that folder; the built-in entries underneath
/// unless `[builtin]` turns them off. A broken config.toml is logged and read as the defaults.
pub fn resolved(p: &Paths, kind: dictation_core::layers::Kind) -> dictation_core::layers::Resolved {
    let cfg = dictation_core::layers::FolderConfig::load_for(&p.inkwire_conf, super::paths::KNOWN, &super::paths::computer()).unwrap_or_else(|e| {
        log(&format!("[config] {e}; the defaults apply"));
        Default::default()
    });
    for w in &cfg.warnings {
        log(&format!("[config] {w}"));
    }
    let home = PathBuf::from(dictation_core::env::var("HOME").unwrap_or_else(|_| "/tmp".into()));
    dictation_core::layers::resolve(kind, &p.inkwire_conf, &home, &cfg, &|v| dictation_core::env::var(v).ok().filter(|x| !x.is_empty()).map(PathBuf::from))
}

use dictation_core::custom_spelling::{CustomSpelling, Term};
use dictation_core::keyterms::{Keyterm, Keyterms};
use dictation_core::kept::{Compiled, Kept, COMPILED_IDLE};
use dictation_core::idle_drop::IdleDrop;
use std::sync::Mutex;

/// The parsed lists, kept until a file changes (a broken edit keeps the last good one); their compiled matchers
/// only while a dictation uses them and COMPILED_IDLE after (memory first, 2026-12-02: kept for the resident's
/// life, the compiled lists held 650 KB with 300 spellings and 90 keyterms).
static KEPT_SPELLING: Mutex<Kept<Vec<Term>>> = Mutex::new(Kept::new());
static KEPT_KEYTERMS: Mutex<Kept<Vec<Keyterm>>> = Mutex::new(Kept::new());
static COMPILED_SPELLING: Compiled<Vec<Term>, CustomSpelling> = IdleDrop::new(COMPILED_IDLE);
static COMPILED_KEYTERMS: Compiled<Vec<Keyterm>, Keyterms> = IdleDrop::new(COMPILED_IDLE);

/// The custom spelling as it is now: the built-in spellings with the seat's files over them, kept until a file
/// changes (a broken edit keeps the last good list, logged once with its file:line:column), compiled while in use.
pub fn spelling(p: &Paths) -> std::sync::Arc<CustomSpelling> {
    use dictation_core::layers::{self, Kind};
    let r = resolved(p, Kind::CustomSpelling);
    let (terms, e) = layers::kept_load(&KEPT_SPELLING, &r, &p.inkwire_conf, &|l| log(&format!("custom-spelling: {l}")), || layers::custom_spelling(&r).map(|(t, _)| t));
    if let Some(e) = e {
        log(&format!("custom-spelling: {e}; keeping the last good list"));
    }
    match terms.filter(|t| !t.is_empty()) {
        Some(t) => dictation_core::kept::compiled(&COMPILED_SPELLING, &t, |t| CustomSpelling::compile(t)),
        None => std::sync::Arc::new(CustomSpelling::default()),
    }
}

/// The keyterms as they are now and their compiled matcher (None: no keyterms), kept the same way.
pub fn keyterms(p: &Paths) -> Option<(std::sync::Arc<Vec<Keyterm>>, std::sync::Arc<Keyterms>)> {
    use dictation_core::layers::{self, Kind};
    let r = resolved(p, Kind::Keyterms);
    let (list, e) = layers::kept_load(&KEPT_KEYTERMS, &r, &p.inkwire_conf, &|l| log(&format!("keyterms: {l}")), || layers::keyterms(&r).map(|(l, _)| l));
    if let Some(e) = e {
        log(&format!("keyterms: {}; keeping the last good list", e.join("; ")));
    }
    let l = list.filter(|l| !l.is_empty())?;
    let k = dictation_core::kept::compiled(&COMPILED_KEYTERMS, &l, |l| Keyterms::compile(l));
    Some((l, k))
}

/// Custom spelling's exact pairs, then keyterms' clear-winner correction; the two counts.
pub fn finish_text(p: &Paths, text: &str) -> (String, usize, usize) {
    let (text, spelled) = spelling(p).apply(text);
    match keyterms(p) {
        Some((_, k)) => {
            let c = k.correct(&text, Default::default());
            let n = c.replaced.len();
            (c.text, spelled, n)
        }
        None => (text, spelled, 0),
    }
}


/// `config path|check|effective|init|adopt` (dictation-core cli::config) over ~/.config/dictation.
pub fn config_cli(p: &Paths, args: &[String]) -> dictation_core::cli::Output {
    settings_cli(p, args, None)
}

/// `add <kind> …` (dictation-core add) over the same settings folder.
pub fn add_cli(p: &Paths, args: &[String], stdin: &mut dyn FnMut() -> std::io::Result<Vec<u8>>) -> dictation_core::cli::Output {
    settings_cli(p, args, Some(stdin))
}

/// `commit --source NAME` (dictation-core add::commit_edits) over the same settings folder.
pub fn commit_cli(p: &Paths, args: &[String]) -> dictation_core::cli::Output {
    settings_cli_inner(p, args, None, true)
}

fn settings_cli(p: &Paths, args: &[String], add: Option<&mut dyn FnMut() -> std::io::Result<Vec<u8>>>) -> dictation_core::cli::Output {
    settings_cli_inner(p, args, add, false)
}

fn settings_cli_inner(p: &Paths, args: &[String], add: Option<&mut dyn FnMut() -> std::io::Result<Vec<u8>>>, commit: bool) -> dictation_core::cli::Output {
    use dictation_core::layers::Kind;
    let kinds = [Kind::CustomSpelling, Kind::Keyterms];
    let resolve = |k: Kind| resolved(p, k);
    let host = dictation_core::cli::ConfigHost {
        dir: p.inkwire_conf.clone(),
        source: p.settings_source,
        state: p.app_state.clone(),
        home: PathBuf::from(dictation_core::env::var("HOME").unwrap_or_else(|_| "/tmp".into())),
        computer: super::paths::computer(),
        state_files: &[dictation_core::folders::ADOPT_RECORD],
        kinds: &kinds,
        resolve: &resolve,
        typed: &|_, _| None,
        config: dictation_core::layers::FolderConfig::load_for(&p.inkwire_conf, super::paths::KNOWN, &super::paths::computer()).map(|c| c.warnings),
        folder: dictation_core::layers::FolderConfig::load_for(&p.inkwire_conf, super::paths::KNOWN, &super::paths::computer()).unwrap_or_default(),
        now: dictation_core::time::rfc3339_utc(dictation_core::time::Clock::now_unix_ms(&dictation_core::time::SystemClock)),
    };
    if commit {
        return dictation_core::cli::commit_command(args, &host);
    }
    match add {
        Some(stdin) => dictation_core::cli::add_command(args, &host, stdin),
        None => dictation_core::cli::config(args, &host),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Through a real local server: a recording under the silence gate opens no connection, whether it is quiet or
    /// silent, and the pill's words tell the two apart.
    #[test]
    fn a_quiet_recording_is_not_sent_and_says_what_helps() {
        let dir = std::env::temp_dir().join(format!("dictation-quiet-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        server.set_nonblocking(true).unwrap();
        let mut p = Paths::resolve();
        p.conf = dir.clone();
        p.inkwire_conf = dir.clone();
        std::fs::write(dir.join("base-url"), format!("http://{}", server.local_addr().unwrap())).unwrap();
        std::fs::write(dir.join("key"), "k").unwrap();
        let wav = dir.join("a.wav");
        for (amplitude, said) in [(100.0, "麦克风声音很小。请靠近麦克风，或者调高麦克风的输入音量。"), (0.0, "没听到说话。请靠近麦克风再说一遍。")] {
            let pcm: Vec<i16> = (0..32_000).map(|i| ((i as f64 * 0.09).sin() * amplitude) as i16).collect();
            let mut v = dictation_core::audio::wav_header(64_000).to_vec();
            pcm.iter().for_each(|s| v.extend_from_slice(&s.to_le_bytes()));
            std::fs::write(&wav, v).unwrap();
            let e = transcribe(&p, EngineKind::Endpoint, "", &wav).0.unwrap_err();
            assert_eq!(super::super::words::api_reason(&e), (said.to_string(), false));
            assert_eq!(server.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock, "nothing is sent");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
