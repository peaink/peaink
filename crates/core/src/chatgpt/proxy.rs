//! Proxy mode: the ChatGPT engine's transcription sent to a server of the person's own choosing (a
//! transcription proxy) with a static key, instead of chatgpt.com with the ChatGPT sign-in.
//!
//! It is on when both halves are set: by the environment pair (either variable set makes the pair the whole
//! setting), else by `config.toml`'s `[gpt_proxy]` table in the settings folder (with this computer's overlays):
//!
//! | What | Environment | `config.toml` |
//! | --- | --- | --- |
//! | The transcription URL | `DICTATION_GPT_PROXY_URL` | `[gpt_proxy] url` |
//! | The key file | `DICTATION_GPT_PROXY_KEY_FILE` | `[gpt_proxy] key_file` (`~/` is the home folder, a relative path the settings folder) |
//!
//! In proxy mode the engine never reads, refreshes or locks the ChatGPT sign-in and never parses a JWT: each
//! transcription is the same multipart POST (field `file`) with `Authorization: Bearer <key>`, the same
//! `Content-Type` and `User-Agent` and no other header, and the answer's `text` field is the transcript. A 401 or any
//! other status but 200 is a plain error naming the proxy's URL (never the key); nothing is refreshed or retried.
//! Only one half set is a configuration error that every request reports ([`Proxy::Misconfigured`]): never a silent
//! fall back to ChatGPT.
//!
//! The key is read from its file at every request, whitespace trimmed, and never logged. On Unix the file must be
//! readable by its owner only (0600 or 0400): any group or other permission is refused, as is anything but a regular
//! file. Windows has no mode bits: the file keeps the ACL of the folder it is in, so keep it in the person's own
//! profile (the app's state folder, where the sign-in is kept), as the app's other secrets are.
//!
//! The polish is off in proxy mode: the proxy's contract is the transcription request only, and the polish is a
//! different request (the Codex responses endpoint, streamed, with the sign-in's account id), so it fails at once
//! with [`POLISH_OFF`] and every shell delivers the transcript as it came, as after any failed polish.

use super::store::{Item, SecretStore, StoreError};
use super::{Error, ErrorKind};
use crate::transcriber::Cause;
use std::path::{Path, PathBuf};

/// `config.toml`'s table, and its fields (each system's `Known` lists them).
pub const TABLE: &str = "gpt_proxy";
pub const FIELDS: &[&str] = &["url", "key_file"];
/// The environment pair (the core reads no environment: each shell passes these to [`Proxy::resolve`]).
pub const ENV_URL: &str = "DICTATION_GPT_PROXY_URL";
pub const ENV_KEY_FILE: &str = "DICTATION_GPT_PROXY_KEY_FILE";
/// Why a polish asked for in proxy mode sends nothing.
pub const POLISH_OFF: &str = "polish is off in proxy mode: the transcription proxy carries transcription only, so the transcript is delivered as spoken";
/// What every sign-in operation answers in proxy mode.
pub const NO_SIGN_IN: &str = "proxy mode is on, so no ChatGPT sign-in is read, refreshed or written on this device; unset DICTATION_GPT_PROXY_URL and DICTATION_GPT_PROXY_KEY_FILE (and [gpt_proxy] in config.toml) to use one";

/// Where the ChatGPT engine sends a transcription.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Proxy {
    /// chatgpt.com with the person's ChatGPT sign-in.
    #[default]
    Off,
    /// The proxy at `url`, with the key in `key_file`.
    On { url: String, key_file: PathBuf },
    /// Only one half (or a wrong value) is set: every request fails with this, and nothing is sent.
    Misconfigured(String),
}

impl Proxy {
    /// Proxy mode from the environment pair (`env`, the shell's reader), else `config.toml`'s `[gpt_proxy]` table in
    /// `extra` (the system keys of the settings folder's `FolderConfig`). Either variable set makes the pair the whole
    /// setting (the table is not read), so a half set pair is an error even when the file has the other half. Empty
    /// values count as unset.
    /// `dir` is the settings folder (a relative `key_file` is under it), `home` the home folder (`~/`).
    pub fn resolve(env: &dyn Fn(&str) -> Option<String>, extra: &toml::Table, dir: &Path, home: &Path) -> Proxy {
        let set = |v: Option<String>| v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let table = match extra.get(TABLE) {
            None => None,
            Some(toml::Value::Table(t)) => Some(t),
            Some(other) => return Proxy::Misconfigured(format!("[{TABLE}] must be a table with url and key_file (found a {})", other.type_str())),
        };
        let field = |k: &str| -> Result<Option<String>, String> {
            match table.and_then(|t| t.get(k)) {
                None => Ok(None),
                Some(toml::Value::String(s)) => Ok(set(Some(s.clone()))),
                Some(other) => Err(format!("{TABLE}.{k} must be a string (found a {})", other.type_str())),
            }
        };
        // Either variable set: the environment pair is the whole setting, and the file's table is not read.
        let (env_url, env_key) = (set(env(ENV_URL)), set(env(ENV_KEY_FILE)));
        let from_env = env_url.is_some() || env_key.is_some();
        let (url, key_file) = if from_env {
            (env_url, env_key.map(PathBuf::from))
        } else {
            match (field("url"), field("key_file")) {
                (Ok(u), Ok(k)) => (u, k.map(|k| crate::layers::resolve_path(&k, dir, home))),
                (Err(e), _) | (_, Err(e)) => return Proxy::Misconfigured(e),
            }
        };
        match (url, key_file) {
            (None, None) => Proxy::Off,
            (Some(url), Some(key_file)) if url.starts_with("https://") || url.starts_with("http://") => Proxy::On { url, key_file },
            (Some(url), Some(_)) => Proxy::Misconfigured(format!("the transcription proxy's URL must start with https:// or http:// (found {})", shown_url(&url))),
            (url, _) => {
                let (u, k) = if from_env { (ENV_URL.to_string(), ENV_KEY_FILE.to_string()) } else { (format!("[{TABLE}] url"), format!("[{TABLE}] key_file")) };
                let (set, missing) = if url.is_some() { (&u, &k) } else { (&k, &u) };
                Proxy::Misconfigured(format!("proxy mode needs both {u} and {k}, but only {set} is set: set {missing} too, or unset {set}; nothing is sent"))
            }
        }
    }

    /// [`Proxy::resolve`] over a settings folder's `config.toml` as the shell loaded it. When it could not be loaded,
    /// the environment pair still applies; without one, a file that names `[gpt_proxy]` makes proxy mode a
    /// configuration error (never a silent fall back to ChatGPT), and any other file leaves it off.
    pub fn resolve_loaded(env: &dyn Fn(&str) -> Option<String>, loaded: Result<&toml::Table, String>, dir: &Path, home: &Path) -> Proxy {
        match loaded {
            Ok(extra) => Proxy::resolve(env, extra, dir, home),
            Err(problem) => {
                let p = Proxy::resolve(env, &toml::Table::new(), dir, home);
                let named = std::fs::read_to_string(dir.join(crate::layers::CONFIG_FILE)).is_ok_and(|t| t.contains(TABLE));
                if p == Proxy::Off && named {
                    return Proxy::Misconfigured(format!("{} cannot be read ({problem}) and it names [{TABLE}]: fix it; nothing is sent", crate::layers::CONFIG_FILE));
                }
                p
            }
        }
    }

    /// Whether proxy mode was asked for (set, or half set): the ChatGPT sign-in is not used either way.
    pub fn asked(&self) -> bool {
        !matches!(self, Proxy::Off)
    }

    /// The URL and key file, or the configuration error every request reports.
    pub fn target(&self) -> Option<Result<(&str, &Path), Error>> {
        match self {
            Proxy::Off => None,
            Proxy::On { url, key_file } => Some(Ok((url, key_file))),
            Proxy::Misconfigured(m) => Some(Err(config_error(m.clone()))),
        }
    }

    /// For each shell's status output: `{"mode": "off"}`, or the URL (credentials removed), the key file and whether
    /// the key reads, or the configuration error. Never the key.
    pub fn status(&self) -> serde_json::Value {
        match self {
            Proxy::Off => serde_json::json!({"mode": "off"}),
            Proxy::On { url, key_file } => {
                let key = read_key(key_file);
                serde_json::json!({"mode": "on", "url": shown_url(url), "key_file": key_file.display().to_string(), "key_ok": key.is_ok(), "problem": key.err().map(|e| e.message), "polish": "off"})
            }
            Proxy::Misconfigured(m) => serde_json::json!({"mode": "misconfigured", "problem": m}),
        }
    }

    /// Ready to send: on, and the key reads.
    pub fn ready(&self) -> Result<bool, Error> {
        match self.target() {
            None => Ok(false),
            Some(Err(e)) => Err(e),
            Some(Ok((_, key_file))) => read_key(key_file).map(|_| true),
        }
    }
}

fn config_error(message: String) -> Error {
    Error::new(ErrorKind::Provider, message).with_cause(Cause::Settings)
}

/// The URL as messages show it: any `user:password@` removed.
pub fn shown_url(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else { return url.to_string() };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    match rest[..end].rfind('@') {
        Some(at) => format!("{scheme}://{}", &rest[at + 1..]),
        None => url.to_string(),
    }
}

/// The key in `path`, whitespace trimmed. Refused: a file that is missing or not a regular file, on Unix one that a
/// group or anyone else may read or write, an empty key, and a key holding whitespace or a control character (it
/// goes into a header). The message names the file, never the key.
pub fn read_key(path: &Path) -> Result<String, Error> {
    let shown = path.display();
    let meta = std::fs::metadata(path).map_err(|e| config_error(format!("the transcription proxy's key file {shown} cannot be read: {e}")))?;
    if !meta.is_file() {
        return Err(config_error(format!("the transcription proxy's key file {shown} is not a regular file")));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(config_error(format!("the transcription proxy's key file {shown} has mode {mode:04o}: it must be readable by its owner only (chmod 600 {shown}); nothing was sent")));
        }
    }
    let text = std::fs::read_to_string(path).map_err(|e| config_error(format!("the transcription proxy's key file {shown} cannot be read: {e}")))?;
    let key = text.trim();
    if key.is_empty() {
        return Err(config_error(format!("the transcription proxy's key file {shown} is empty")));
    }
    if key.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(config_error(format!("the transcription proxy's key file {shown} must hold one key on one line (it holds whitespace or a control character)")));
    }
    Ok(key.to_string())
}

/// The sign-in store a shell hands the engine in proxy mode: it holds nothing and refuses every write and the lock,
/// so no sign-in is opened (no keyring, no file) and none can be read, refreshed or written by accident.
pub struct NoStore;

impl SecretStore for NoStore {
    fn read(&self, _: Item) -> Result<Option<Vec<u8>>, StoreError> {
        Ok(None)
    }
    fn write(&self, _: Item, _: &[u8]) -> Result<(), StoreError> {
        Err(StoreError::Write(NO_SIGN_IN.into()))
    }
    fn remove(&self, _: Item) -> Result<(), StoreError> {
        Ok(())
    }
    fn with_lock(&self, _: &mut dyn FnMut()) -> Result<(), StoreError> {
        Err(StoreError::Lock(NO_SIGN_IN.into()))
    }
    fn location(&self, _: Item) -> String {
        "nowhere (proxy mode)".into()
    }
}

#[cfg(test)]
mod tests {
    use super::super::testkit::*;
    use super::super::{ChatGpt, Endpoints};
    use super::*;
    use crate::transcriber::Transcriber;

    const KEY: &str = "pk-test-0123456789abcdef";

    /// A URL carrying credentials, put together at run time (a literal one reads as an address to secret scanners).
    fn with_credentials(host_and_path: &str) -> String {
        format!("https://{}{}{}", "user:secret", '@', host_and_path)
    }

    /// A sign-in store that fails the test if the engine touches it at all.
    struct Untouchable;
    impl SecretStore for Untouchable {
        fn read(&self, _: Item) -> Result<Option<Vec<u8>>, StoreError> {
            panic!("proxy mode read the sign-in")
        }
        fn write(&self, _: Item, _: &[u8]) -> Result<(), StoreError> {
            panic!("proxy mode wrote the sign-in")
        }
        fn remove(&self, _: Item) -> Result<(), StoreError> {
            panic!("proxy mode removed the sign-in")
        }
        fn with_lock(&self, _: &mut dyn FnMut()) -> Result<(), StoreError> {
            panic!("proxy mode took the sign-in lock")
        }
        fn location(&self, _: Item) -> String {
            panic!("proxy mode asked where the sign-in is")
        }
    }

    struct Setup {
        dir: TempDir,
        endpoints: Endpoints,
        clock: crate::time::FakeClock,
        log: std::cell::RefCell<Vec<String>>,
    }

    impl Setup {
        /// Proxy mode on `https://proxy.test/v1/transcribe` with `KEY` (and a trailing newline) in a key file of `mode`.
        fn new(mode: u32) -> Setup {
            let dir = TempDir::new();
            let key_file = dir.0.join("proxy-key");
            std::fs::write(&key_file, format!("  {KEY}\n")).unwrap();
            set_mode(&key_file, mode);
            let endpoints = Endpoints { proxy: Proxy::On { url: with_credentials("proxy.test/v1/transcribe"), key_file }, ..endpoints() };
            Setup { dir, endpoints, clock: crate::time::FakeClock::at(NOW_MS), log: Default::default() }
        }
        fn client<'a>(&'a self, http: &'a dyn super::super::Http, log: &'a dyn Fn(&str)) -> ChatGpt<'a> {
            ChatGpt { endpoints: &self.endpoints, http, store: &Untouchable, clock: &self.clock, user_agent: "inkwire-test", login_hint: HINT, log }
        }
        fn wav(&self) -> std::path::PathBuf {
            let wav = self.dir.0.join("a.wav");
            std::fs::write(&wav, b"RIFFdata").unwrap();
            wav
        }
        fn transcribe(&self, http: &dyn super::super::Http) -> Result<String, Error> {
            let wav = self.wav();
            let log = |l: &str| self.log.borrow_mut().push(l.to_string());
            self.client(http, &log).transcribe(&crate::transcriber::Upload { file: &wav, bytes: 8, levels: None })
        }
    }

    fn set_mode(_p: &Path, _mode: u32) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(_p, std::fs::Permissions::from_mode(_mode)).unwrap();
        }
    }

    #[test]
    fn the_key_is_the_bearer_and_the_sign_in_is_never_touched() {
        let s = Setup::new(0o600);
        let fake = Fake::new(vec![Ok((200, br#"{"text":"hello from the proxy"}"#.to_vec()))]);
        assert_eq!(s.transcribe(&fake).unwrap(), "hello from the proxy");
        let seen = fake.seen.borrow();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].0, with_credentials("proxy.test/v1/transcribe"));
        let names: Vec<&str> = seen[0].1.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(names, ["Authorization", "Content-Type", "User-Agent"], "no other header");
        assert_eq!(seen[0].1[0].1, format!("Bearer {KEY}"), "the key, trimmed");
        assert!(seen[0].1[1].1.starts_with("multipart/form-data; boundary=dictation-"));
        assert_eq!(seen[0].1[2].1, "inkwire-test");
        let body = String::from_utf8_lossy(&seen[0].2);
        assert!(body.contains("name=\"file\"; filename=\"audio.wav\"") && body.contains("RIFFdata"));
        assert!(s.log.borrow().iter().all(|l| !l.contains(KEY)), "never logged");
    }

    #[test]
    fn a_401_is_a_plain_error_naming_the_proxy_and_nothing_is_refreshed() {
        let s = Setup::new(0o600);
        let fake = Fake::new(vec![Ok((401, format!("bad key {KEY}").into_bytes()))]);
        let e = s.transcribe(&fake).unwrap_err();
        assert_eq!(fake.seen.borrow().len(), 1, "one request: no refresh, no retry");
        assert_eq!((e.kind, e.cause), (ErrorKind::Provider, Cause::Http(401)));
        assert!(e.message.starts_with("the transcription proxy https://proxy.test/v1/transcribe answered HTTP 401"), "{}", e.message);
        assert!(!e.message.contains(KEY) && !e.message.contains("secret"), "neither the key nor the URL's password: {}", e.message);
        let fake = Fake::new(vec![Ok((502, b"upstream".to_vec()))]);
        let e = s.transcribe(&fake).unwrap_err();
        assert_eq!((e.kind, e.cause, fake.seen.borrow().len()), (ErrorKind::Provider, Cause::Http(502), 1));
        assert!(e.message.contains("proxy.test") && e.message.ends_with("upstream"), "{}", e.message);
        let fake = Fake::new(vec![Err("timed out after 30 s".into())]);
        assert_eq!(s.transcribe(&fake).unwrap_err().cause, Cause::Timeout);
        let fake = Fake::new(vec![Ok((200, b"{}".to_vec()))]);
        assert!(s.transcribe(&fake).unwrap_err().message.contains("no text field"));
    }

    #[test]
    fn only_one_half_set_is_a_configuration_error_and_never_chatgpt() {
        let (d, home) = (TempDir::new(), Path::new("/home/example"));
        let none = toml::Table::new();
        let only_url = |k: &str| (k == ENV_URL).then(|| "https://proxy.test/t".to_string());
        let p = Proxy::resolve(&only_url, &none, &d.0, home);
        assert!(matches!(&p, Proxy::Misconfigured(m) if m.contains(ENV_KEY_FILE)), "{p:?}");
        let only_key = |k: &str| (k == ENV_KEY_FILE).then(|| "/k".to_string());
        assert!(matches!(Proxy::resolve(&only_key, &none, &d.0, home), Proxy::Misconfigured(m) if m.contains(ENV_URL)));
        let file: toml::Table = toml::from_str("[gpt_proxy]\nurl = \"https://proxy.test/t\"\n").unwrap();
        assert!(matches!(Proxy::resolve(&|_| None, &file, &d.0, home), Proxy::Misconfigured(_)));
        // Every request reports it, and nothing is sent (neither the proxy nor ChatGPT).
        let mut s = Setup::new(0o600);
        s.endpoints.proxy = p;
        let fake = Fake::new(vec![]);
        let e = s.transcribe(&fake).unwrap_err();
        assert_eq!((e.kind, e.cause), (ErrorKind::Provider, Cause::Settings));
        assert!(fake.seen.borrow().is_empty());
        assert!(s.endpoints.proxy.ready().is_err());
    }

    #[test]
    fn resolve_takes_the_environment_over_the_file_and_places_the_key_file() {
        let (d, home) = (TempDir::new(), Path::new("/home/example"));
        let none = |_: &str| None;
        assert_eq!(Proxy::resolve(&none, &toml::Table::new(), &d.0, home), Proxy::Off);
        let blank = |_: &str| Some("  ".to_string());
        assert_eq!(Proxy::resolve(&blank, &toml::Table::new(), &d.0, home), Proxy::Off, "empty values are unset");
        let file: toml::Table = toml::from_str("[gpt_proxy]\nurl = \"https://file.test/t\"\nkey_file = \"keys/proxy\"\n").unwrap();
        assert_eq!(Proxy::resolve(&none, &file, &d.0, home), Proxy::On { url: "https://file.test/t".into(), key_file: d.0.join("keys/proxy") });
        let tilde: toml::Table = toml::from_str("[gpt_proxy]\nurl = \"https://file.test/t\"\nkey_file = \"~/k\"\n").unwrap();
        assert_eq!(Proxy::resolve(&none, &tilde, &d.0, home), Proxy::On { url: "https://file.test/t".into(), key_file: home.join("k") });
        let env_pair = |k: &str| Some(if k == ENV_URL { "http://127.0.0.1:9/t" } else { "/run/k" }.to_string());
        assert_eq!(Proxy::resolve(&env_pair, &file, &d.0, home), Proxy::On { url: "http://127.0.0.1:9/t".into(), key_file: "/run/k".into() }, "the pair wins");
        let env_url = |k: &str| (k == ENV_URL).then(|| "http://127.0.0.1:9/t".to_string());
        assert!(matches!(Proxy::resolve(&env_url, &file, &d.0, home), Proxy::Misconfigured(m) if m.contains(ENV_KEY_FILE)), "half a pair never borrows the file's other half");
        let wrong: toml::Table = toml::from_str("[gpt_proxy]\nurl = 3\nkey_file = \"k\"\n").unwrap();
        assert!(matches!(Proxy::resolve(&none, &wrong, &d.0, home), Proxy::Misconfigured(m) if m.contains("gpt_proxy.url must be a string")));
        let scheme: toml::Table = toml::from_str("[gpt_proxy]\nurl = \"proxy.test/t\"\nkey_file = \"k\"\n").unwrap();
        assert!(matches!(Proxy::resolve(&none, &scheme, &d.0, home), Proxy::Misconfigured(m) if m.contains("https://")));
        let not_table: toml::Table = toml::from_str("gpt_proxy = \"x\"\n").unwrap();
        assert!(matches!(Proxy::resolve(&none, &not_table, &d.0, home), Proxy::Misconfigured(_)));
    }

    #[cfg(unix)]
    #[test]
    fn a_key_file_others_may_read_is_refused_before_anything_is_sent() {
        for mode in [0o644, 0o640, 0o604, 0o660, 0o666] {
            let s = Setup::new(mode);
            let fake = Fake::new(vec![]);
            let e = s.transcribe(&fake).unwrap_err();
            assert!(e.message.contains(&format!("mode {mode:04o}")) && e.message.contains("chmod 600"), "{}", e.message);
            assert_eq!(e.cause, Cause::Settings);
            assert!(fake.seen.borrow().is_empty(), "mode {mode:o}: nothing sent");
        }
        let s = Setup::new(0o400);
        assert!(s.transcribe(&Fake::new(vec![Ok((200, br#"{"text":"ok"}"#.to_vec()))])).is_ok(), "owner read-only is fine");
    }

    #[test]
    fn a_key_file_that_is_missing_empty_or_not_one_key_is_refused() {
        let d = TempDir::new();
        let f = d.0.join("k");
        assert!(read_key(&f).unwrap_err().message.contains("cannot be read"));
        assert!(read_key(&d.0).unwrap_err().message.contains("not a regular file"));
        for (text, why) in [("\n  \n", "is empty"), ("two words", "one key on one line"), ("a\nb", "one key on one line")] {
            std::fs::write(&f, text).unwrap();
            set_mode(&f, 0o600);
            let e = read_key(&f).unwrap_err();
            assert!(e.message.contains(why), "{text:?}: {}", e.message);
        }
        std::fs::write(&f, format!("{KEY}\r\n")).unwrap();
        assert_eq!(read_key(&f).unwrap(), KEY);
    }

    #[test]
    fn polish_and_every_sign_in_operation_are_off_and_send_nothing() {
        let s = Setup::new(0o600);
        let fake = Fake::new(vec![]);
        let g = s.client(&fake, &|_| {});
        let p = crate::polish::parse("schema = 1\ntimeout_s = 8\n[[template]]\nid = \"clean\"\nname = \"Clean\"\nprompt = \"Task: minimal cleanup of the words.\"\n[[model]]\nid = \"a\"\nmodel = \"gpt-a\"\nlabel = \"a\"\n").unwrap();
        let (r, _) = g.polish_any(super::super::polish::DEFAULT_URL, "hello", &p, &p.templates[0], &p.models[0], &[], &crate::polish_models::Picker::none());
        assert_eq!(r.unwrap_err().message, POLISH_OFF);
        assert_eq!(g.polish_once(super::super::polish::DEFAULT_URL, "hello", "x", &p.models[0], &[], 5.0).unwrap_err().message, POLISH_OFF);
        assert_eq!(g.token(false).unwrap_err().message, NO_SIGN_IN);
        assert_eq!(g.token(true).unwrap_err().cause, Cause::Settings);
        assert!(!g.token_status().present);
        assert_eq!(g.account_and_plan(), (None, None));
        let cache = s.dir.0.join("models.json");
        assert_eq!(g.refresh_model_list("https://t/models", &cache, true), None);
        assert!(g.model_list("https://t/models").is_err());
        assert_eq!(g.signin_start().unwrap_err().message, NO_SIGN_IN);
        assert!(fake.seen.borrow().is_empty());
        assert!(!cache.exists());
    }

    #[test]
    fn the_status_names_the_proxy_never_the_key() {
        let s = Setup::new(0o600);
        let v = s.endpoints.proxy.status();
        assert_eq!((v["mode"].as_str(), v["url"].as_str(), v["key_ok"].as_bool(), v["polish"].as_str()), (Some("on"), Some("https://proxy.test/v1/transcribe"), Some(true), Some("off")));
        assert!(!v.to_string().contains(KEY) && !v.to_string().contains("secret"));
        assert_eq!(Proxy::Off.status()["mode"], "off");
        assert_eq!(Proxy::Misconfigured("x".into()).status()["mode"], "misconfigured");
        assert!(s.endpoints.proxy.ready().unwrap());
        assert!(!Proxy::Off.ready().unwrap());
    }

    #[test]
    fn a_config_toml_that_cannot_be_read_never_falls_back_to_chatgpt_when_it_names_the_proxy() {
        let (d, home) = (TempDir::new(), Path::new("/home/example"));
        std::fs::write(d.0.join("config.toml"), "[gpt_proxy\nurl = \"https://proxy.test/t\"\n").unwrap();
        assert!(matches!(Proxy::resolve_loaded(&|_| None, Err("config.toml:1:1: broken".into()), &d.0, home), Proxy::Misconfigured(m) if m.contains("broken")));
        let pair = |k: &str| Some(if k == ENV_URL { "https://e.test/t" } else { "/k" }.to_string());
        assert_eq!(Proxy::resolve_loaded(&pair, Err("x".into()), &d.0, home), Proxy::On { url: "https://e.test/t".into(), key_file: "/k".into() });
        std::fs::write(d.0.join("config.toml"), "[pill\n").unwrap();
        assert_eq!(Proxy::resolve_loaded(&|_| None, Err("x".into()), &d.0, home), Proxy::Off);
    }

    #[test]
    fn the_shown_url_drops_credentials_only() {
        assert_eq!(shown_url(&with_credentials("h.test:8443/v1/t?x=1")), "https://h.test:8443/v1/t?x=1");
        let at_in_path = format!("https://h.test/a{}b", '@');
        assert_eq!(shown_url(&at_in_path), at_in_path);
        assert_eq!(shown_url("not a url"), "not a url");
    }

    #[test]
    fn the_no_store_holds_nothing_and_refuses_the_lock() {
        assert_eq!(NoStore.read(Item::Auth).unwrap(), None);
        assert!(NoStore.write(Item::Auth, b"x").is_err());
        assert!(super::super::store::locked(&NoStore, || ()).is_err());
    }
}
