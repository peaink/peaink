//! ChatGPT sign-in, token refresh and transcription, for every Inkwire that signs in with the
//! person's own ChatGPT account (Windows; the Mac since 2026-11-29, through `crate::ffi`'s
//! `inkwire_chatgpt`, owner's decision 5.4; the Linux daemon of PR #197 next). Moved here from
//! `windows/inkwire/src/gpt.rs` and `signin.rs` (2026-11-28, phase 1 of
//! the one-Rust-codebase study of 2026-11-28), which
//! were ported from the Mac's `ChatGPTDictation.swift`; that Swift copy is deleted.
//!
//! Ports the shell fills in: [`Http`] (WinHTTP on Windows, URLSession on the Mac),
//! [`store::SecretStore`] (DPAPI-sealed files on Windows, the 0600 file on the Mac until its
//! keychain spike, the Secret Service on Linux) and
//! [`crate::time::Clock`]. The core reads no clock, environment variable or recording itself,
//! and owns no exit code: each shell maps [`ErrorKind`] to its own.
//!
//! - **Sign-in** ([`signin`]): the device-code flow Codex uses, so the token is issued
//!   straight to the device and never travels.
//! - **Token** ([`ChatGpt::token`]): the tokens are kept in Codex's `auth.json` layout. Never
//!   share them with another program: each refresh rotates the refresh token, and two
//!   programs refreshing one family sign each other out (`refresh_token_reused`). Refresh is
//!   Codex's own request (JSON grant_type=refresh_token, Codex's public client id) when less
//!   than 24 h is left, written back in one step with every other field kept, and only ever
//!   under the store's lock (fail closed, owner's decision 5.5): without the lock an
//!   unexpired access token is still used, and an expired one is an [`ErrorKind::Store`].
//! - **Transcribe** (`impl Transcriber for ChatGpt`): POST multipart field `file` to
//!   chatgpt.com/backend-api/transcribe with `Authorization: Bearer`, the endpoint
//!   chatgpt.com's dictation button uses; a 401 refreshes once and retries. The answer's
//!   `text` field is the transcript. Call it through [`crate::transcriber::transcribe`], which
//!   applies the silence gate and the rules every backend shares.
//! - **Proxy mode** ([`proxy`]): with a transcription URL and a key file both set, the same
//!   upload goes to that URL with the key as its Bearer, and the sign-in is never read,
//!   refreshed or locked; polish is off.

pub mod browser;
pub mod polish;
pub mod proxy;
pub mod signin;
pub mod store;
#[cfg(test)]
pub(crate) mod testkit;

use crate::time::{rfc3339_utc, Clock};
pub use crate::transcriber::{Error, ErrorKind};
use crate::transcriber::{Transcriber, Upload};
use base64::Engine;
use serde_json::{json, Value};
use std::path::Path;
use store::{locked, Item, SecretStore, StoreError};

/// Codex's public OAuth client id (codex-rs/login/src/oauth/client.rs), as the Mac uses.
pub const CODEX_OAUTH_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
/// Refresh when less than this is left on the access token (it lasts about 10 days).
pub const REFRESH_MARGIN_S: i64 = 24 * 3600;
/// An access token with less than this left is treated as expired.
pub const USABLE_MARGIN_S: i64 = 60;

pub enum Body<'a> {
    Bytes(&'a [u8]),
    /// header bytes, then the file's bytes streamed, then trailer bytes.
    Stream { header: &'a [u8], file: &'a Path, trailer: &'a [u8] },
}

pub trait Http {
    /// Ok((status, body)) when the server answered; Err(reason) when it did not. A reason
    /// that starts with [`TIMED_OUT`] means no answer in time.
    fn post(&self, url: &str, headers: &[(&str, String)], body: Body, timeout_s: u64) -> Result<(u16, Vec<u8>), String>;
    /// `post` bounded by a time that need not be whole seconds, for the whole answer (the polish's: its time plus a
    /// second per 120 characters). Adapters that cannot keep a fraction keep the default, which rounds up.
    fn post_within(&self, url: &str, headers: &[(&str, String)], body: Body, timeout: std::time::Duration) -> Result<(u16, Vec<u8>), String> {
        self.post(url, headers, body, timeout.as_secs_f64().ceil().max(1.0) as u64)
    }
    /// A GET (the speech endpoint's `/info`); adapters that never need one keep the default.
    fn get(&self, url: &str, headers: &[(&str, String)], timeout_s: u64) -> Result<(u16, Vec<u8>), String> {
        let _ = (url, headers, timeout_s);
        Err("this HTTP adapter has no GET".into())
    }
}

/// The start of an [`Http`] error that means the request timed out.
pub const TIMED_OUT: &str = "timed out";

/// The three servers, and proxy mode. Shells may override the servers for tests (a fake
/// ChatGPT) and set proxy mode from their settings; the core reads no environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoints {
    pub transcribe_url: String,
    pub refresh_url: String,
    /// OpenAI's sign-in server, for [`signin`].
    pub auth_issuer: String,
    /// Transcription through a proxy of the person's own with a static key ([`proxy`]).
    pub proxy: proxy::Proxy,
}

impl Default for Endpoints {
    fn default() -> Self {
        Endpoints {
            transcribe_url: "https://chatgpt.com/backend-api/transcribe".into(),
            refresh_url: "https://auth.openai.com/oauth/token".into(),
            auth_issuer: "https://auth.openai.com".into(),
            proxy: proxy::Proxy::Off,
        }
    }
}

/// One device's ChatGPT account: the servers, the shell's ports, and the words the shell
/// wants in its messages.
pub struct ChatGpt<'a> {
    pub endpoints: &'a Endpoints,
    pub http: &'a dyn Http,
    pub store: &'a dyn SecretStore,
    pub clock: &'a dyn Clock,
    /// Sent as `User-Agent`; each shell names itself.
    pub user_agent: &'a str,
    /// Ends every message that asks for a new sign-in, e.g. where the shell documents it.
    pub login_hint: &'a str,
    /// Lifecycle lines for the shell's log (never a token, never transcript text).
    pub log: &'a dyn Fn(&str),
}

pub struct TokenStatus {
    pub present: bool,
    pub expires_unix: Option<i64>,
    pub last_refresh: Option<String>,
}

fn access_of(v: &Value) -> Option<String> {
    v.get("tokens")?.get("access_token")?.as_str().map(str::to_string)
}

/// Pretty JSON, as the Windows files have always been written.
pub(crate) fn to_bytes(v: &Value) -> Vec<u8> {
    serde_json::to_vec_pretty(v).expect("a JSON value always serialises")
}

fn store_error(e: StoreError) -> Error {
    Error::new(ErrorKind::Store, e.to_string())
}

impl ChatGpt<'_> {
    pub(crate) fn now_s(&self) -> i64 {
        self.clock.now_unix_ms() / 1000
    }

    /// In proxy mode, the error every sign-in operation answers (nothing is read or sent).
    pub(crate) fn no_sign_in_in_proxy_mode(&self) -> Result<(), Error> {
        if self.endpoints.proxy.asked() {
            return Err(Error::new(ErrorKind::Provider, proxy::NO_SIGN_IN).with_cause(crate::transcriber::Cause::Settings));
        }
        Ok(())
    }

    fn read_auth(&self) -> Result<Value, Error> {
        self.no_sign_in_in_proxy_mode()?;
        let at = self.store.location(Item::Auth);
        let bytes = match self.store.read(Item::Auth) {
            Ok(Some(b)) => b,
            Ok(None) => return Err(Error::new(ErrorKind::SignIn, format!("no ChatGPT sign-in at {at}; {}", self.login_hint))),
            Err(e) => return Err(store_error(e)),
        };
        serde_json::from_slice(&bytes).map_err(|e| Error::new(ErrorKind::SignIn, format!("auth.json unreadable ({e}); {}", self.login_hint)))
    }

    pub fn token_status(&self) -> TokenStatus {
        match self.read_auth() {
            Ok(v) => TokenStatus {
                present: access_of(&v).is_some(),
                expires_unix: access_of(&v).as_deref().and_then(jwt_expiry),
                last_refresh: v.get("last_refresh").and_then(Value::as_str).map(str::to_string),
            },
            Err(_) => TokenStatus { present: false, expires_unix: None, last_refresh: None },
        }
    }

    /// A valid access token, refreshed when less than 24 h is left (or when `force`), and
    /// never refreshed without the store's lock.
    pub fn token(&self, force: bool) -> Result<String, Error> {
        self.no_sign_in_in_proxy_mode()?;
        match locked(self.store, || self.token_locked(force)) {
            Ok(result) => result,
            Err(lock) => {
                // Fail closed: no refresh without the lock. A token that has not expired is
                // still good, read as it is (writes replace the item in one step).
                let v = self.read_auth()?;
                let access = access_of(&v).ok_or_else(|| Error::new(ErrorKind::SignIn, format!("auth.json has no access token; {}", self.login_hint)))?;
                let left = jwt_expiry(&access).map(|e| e - self.now_s());
                if !force && left.is_some_and(|l| l > USABLE_MARGIN_S) {
                    (self.log)(&format!("[gpt] {lock}: using the unexpired token without refreshing"));
                    return Ok(access);
                }
                Err(Error::new(ErrorKind::Store, format!("{lock}, so the token was not refreshed (nothing was sent); fix the sign-in folder and try again")))
            }
        }
    }

    fn token_locked(&self, force: bool) -> Result<String, Error> {
        let mut v = self.read_auth()?;
        let access = access_of(&v).ok_or_else(|| Error::new(ErrorKind::SignIn, format!("auth.json has no access token; {}", self.login_hint)))?;
        let left = jwt_expiry(&access).map(|e| e - self.now_s());
        let still_usable = left.map(|l| l > USABLE_MARGIN_S).unwrap_or(false) && !force;
        if !force && left.map(|l| l > REFRESH_MARGIN_S).unwrap_or(false) {
            return Ok(access);
        }
        let refresh = v["tokens"]["refresh_token"].as_str().unwrap_or("").to_string();
        if refresh.is_empty() {
            return if still_usable { Ok(access) } else { Err(Error::new(ErrorKind::SignIn, format!("the token expired and there is no refresh token; {}", self.login_hint))) };
        }
        let body = json!({"grant_type": "refresh_token", "client_id": CODEX_OAUTH_CLIENT_ID, "refresh_token": refresh}).to_string();
        let headers = [("Content-Type", "application/json".to_string()), ("User-Agent", self.user_agent.to_string())];
        // Never aborted (crate::abort::shielded): once sent, the server spends the old refresh token.
        let (status, resp) = match crate::abort::shielded(|| self.http.post(&self.endpoints.refresh_url, &headers, Body::Bytes(body.as_bytes()), 45)) {
            Ok(r) => r,
            Err(e) => {
                return if still_usable { Ok(access) } else { Err(Error::new(ErrorKind::Provider, format!("token refresh failed: {e}"))) };
            }
        };
        let parsed: Option<Value> = serde_json::from_slice(&resp).ok();
        let new_access = parsed.as_ref().and_then(|b| b.get("access_token")).and_then(Value::as_str).map(str::to_string);
        let Some(new_access) = new_access.filter(|_| status == 200) else {
            // The identity provider may echo credential material: keep only its error code.
            let code = parsed
                .as_ref()
                .and_then(|b| b.get("error"))
                .map(|e| e.get("code").and_then(Value::as_str).or(e.as_str()).unwrap_or("?").to_string())
                .unwrap_or_else(|| "?".into());
            let spent = status == 400 || status == 401 || code.starts_with("refresh_token_") || code == "invalid_grant";
            if !spent && still_usable {
                return Ok(access);
            }
            let hint = if spent { format!("; {}", self.login_hint) } else { String::new() };
            return Err(Error::new(if spent { ErrorKind::SignIn } else { ErrorKind::Provider }, format!("token refresh refused (HTTP {status}, {code}){hint}")));
        };
        let b = parsed.expect("a new access token came from a parsed answer");
        let Some(tokens) = v.get_mut("tokens").and_then(Value::as_object_mut) else {
            return Err(Error::new(ErrorKind::SignIn, format!("auth.json has no tokens object; {}", self.login_hint)));
        };
        tokens.insert("access_token".into(), Value::String(new_access.clone()));
        for k in ["refresh_token", "id_token"] {
            if let Some(s) = b.get(k).and_then(Value::as_str) {
                tokens.insert(k.into(), Value::String(s.to_string()));
            }
        }
        v["last_refresh"] = Value::String(rfc3339_utc(self.clock.now_unix_ms()));
        match self.store.write(Item::Auth, &to_bytes(&v)) {
            Ok(()) => (self.log)(&format!("[gpt] token refreshed (expires {:?})", jwt_expiry(&new_access))),
            // The new refresh token may already have replaced the old one: say so loudly.
            Err(e) => (self.log)(&format!("[gpt] *** refreshed token could NOT be saved ({e}); the next refresh will need a sign-in")),
        }
        Ok(new_access)
    }
}

impl ChatGpt<'_> {
    /// Proxy mode's transcription: the key read now, the same multipart POST with it as the
    /// Bearer, one attempt. No sign-in is read and nothing is refreshed.
    fn transcribe_via_proxy(&self, upload: &Upload, url: &str, key_file: &Path, boundary: &str, header: &str, trailer: &str) -> Result<String, Error> {
        let key = proxy::read_key(key_file)?;
        let shown = proxy::shown_url(url);
        let headers = [
            ("Authorization", format!("Bearer {key}")),
            ("Content-Type", format!("multipart/form-data; boundary={boundary}")),
            ("User-Agent", self.user_agent.to_string()),
        ];
        let timeout = 30 + upload.bytes / 140_000;
        let body = Body::Stream { header: header.as_bytes(), file: upload.file, trailer: trailer.as_bytes() };
        let (status, resp) = self.http.post(url, &headers, body, timeout).map_err(|e| {
            let cause = if e.starts_with(TIMED_OUT) { crate::transcriber::Cause::Timeout } else { crate::transcriber::Cause::Unreachable };
            Error::new(ErrorKind::Provider, format!("no answer from the transcription proxy {shown}: {}", e.replace(&key, "[key]"))).with_cause(cause)
        })?;
        if status != 200 {
            // The answer may echo what it was sent: never the key.
            let snippet: String = String::from_utf8_lossy(&resp[..resp.len().min(160)]).replace('\n', " ").replace(&key, "[key]");
            let why = if status == 401 { " (the key was refused; nothing is refreshed in proxy mode)" } else { "" };
            return Err(Error::new(ErrorKind::Provider, format!("the transcription proxy {shown} answered HTTP {status}{why}: {snippet}")).with_cause(crate::transcriber::Cause::Http(status)));
        }
        serde_json::from_slice::<Value>(&resp)
            .ok()
            .and_then(|v| v.get("text").and_then(Value::as_str).map(str::to_string))
            .ok_or_else(|| Error::new(ErrorKind::Provider, format!("the transcription proxy {shown}'s answer had no text field")))
    }
}

impl Transcriber for ChatGpt<'_> {
    fn transcribe(&self, upload: &Upload) -> Result<String, Error> {
        let boundary = format!(concat!(crate::identity_name!(), "-{:x}{:x}"), self.clock.now_unix_ms(), std::process::id());
        let (name, mime) = upload_type(upload.file);
        let (header, trailer) = multipart_parts(&boundary, &name, mime);
        if let Some(target) = self.endpoints.proxy.target() {
            let (url, key_file) = target?;
            return self.transcribe_via_proxy(upload, url, key_file, &boundary, &header, &trailer);
        }
        let mut force = false;
        for attempt in 1..=2 {
            let tok = self.token(force)?;
            let headers = [
                ("Authorization", format!("Bearer {tok}")),
                ("Content-Type", format!("multipart/form-data; boundary={boundary}")),
                ("User-Agent", self.user_agent.to_string()),
            ];
            // About 32 KB per second of 16 kHz speech; a minute of upload per 8 MB on top of 30 s.
            let timeout = 30 + upload.bytes / 140_000;
            let body = Body::Stream { header: header.as_bytes(), file: upload.file, trailer: trailer.as_bytes() };
            let (status, resp) = self
                .http
                .post(&self.endpoints.transcribe_url, &headers, body, timeout)
                .map_err(|e| Error::new(ErrorKind::Provider, format!("no answer from ChatGPT: {e}")))?;
            if status == 401 && attempt == 1 {
                (self.log)("[gpt] ChatGPT refused the token (401): refreshing once and retrying");
                force = true;
                continue;
            }
            if status != 200 {
                let snippet: String = String::from_utf8_lossy(&resp[..resp.len().min(160)]).replace('\n', " ");
                return Err(Error::new(if status == 401 { ErrorKind::SignIn } else { ErrorKind::Provider }, format!("ChatGPT answered HTTP {status}: {snippet}")));
            }
            return serde_json::from_slice::<Value>(&resp)
                .ok()
                .and_then(|v| v.get("text").and_then(Value::as_str).map(str::to_string))
                .ok_or_else(|| Error::new(ErrorKind::Provider, "ChatGPT's answer had no text field"));
        }
        Err(Error::new(ErrorKind::SignIn, format!("ChatGPT refused the refreshed token too; {}", self.login_hint)))
    }
}

// ── Wire helpers ────────────────────────────────────────────────────────────────

/// The multipart file name and type for an upload, from its extension: `audio.<ext>` and the
/// type the transcribe endpoint takes (the Mac's table since 2026-11-20: WAV recordings, its
/// long recordings' Ogg/Opus chunks, and whatever `gpt-dictate transcribe <file>` is given).
/// A file with no extension is a recorder's WAV.
pub fn upload_type(file: &Path) -> (String, &'static str) {
    let ext = file.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).unwrap_or_default();
    let mime = match ext.as_str() {
        "" | "wav" => return ("audio.wav".into(), "audio/wav"),
        "webm" => "audio/webm",
        "ogg" | "opus" => "audio/ogg",
        "m4a" | "mp4" => "audio/mp4",
        "mp3" => "audio/mpeg",
        _ => "application/octet-stream",
    };
    (format!("audio.{ext}"), mime)
}

/// multipart/form-data with one field "file": the bytes before and after the file.
pub fn multipart_parts(boundary: &str, filename: &str, mime: &str) -> (String, String) {
    let header = format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: {mime}\r\n\r\n");
    let trailer = format!("\r\n--{boundary}--\r\n");
    (header, trailer)
}

/// A JWT's claims (its middle part), unverified: only for reading our own token's expiry
/// and account, never to trust a token.
pub fn jwt_claims(token: &str) -> Option<Value> {
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// The access token's `exp`, seconds since the epoch.
pub fn jwt_expiry(token: &str) -> Option<i64> {
    jwt_claims(token)?.get("exp")?.as_i64()
}

/// application/x-www-form-urlencoded, as OAuth token endpoints take it.
pub fn form_encode(pairs: &[(&str, &str)]) -> String {
    fn enc(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        for b in s.bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(b as char),
                b' ' => out.push('+'),
                _ => out.push_str(&format!("%{b:02X}")),
            }
        }
        out
    }
    pairs.iter().map(|(k, v)| format!("{}={}", enc(k), enc(v))).collect::<Vec<_>>().join("&")
}

#[cfg(test)]
mod tests {
    use super::testkit::*;
    use super::*;

    fn now() -> i64 {
        NOW_MS / 1000
    }

    #[test]
    fn form_encoding_matches_rfc() {
        assert_eq!(form_encode(&[("a b", "x/y=z&1~._-")]), "a+b=x%2Fy%3Dz%261~._-");
        assert_eq!(form_encode(&[("k", "é")]), "k=%C3%A9");
    }

    #[test]
    fn multipart_framing() {
        let (h, t) = multipart_parts("B", "audio.wav", "audio/wav");
        assert!(h.starts_with("--B\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\""));
        assert!(h.ends_with("Content-Type: audio/wav\r\n\r\n"));
        assert_eq!(t, "\r\n--B--\r\n");
    }

    #[test]
    fn upload_types_follow_the_extension() {
        assert_eq!(upload_type(Path::new("/r/dictation-1.wav")), ("audio.wav".into(), "audio/wav"));
        assert_eq!(upload_type(Path::new("/r/chunk")), ("audio.wav".into(), "audio/wav"));
        assert_eq!(upload_type(Path::new("/r/03.OGG")), ("audio.ogg".into(), "audio/ogg"));
        assert_eq!(upload_type(Path::new("a.m4a")), ("audio.m4a".into(), "audio/mp4"));
        assert_eq!(upload_type(Path::new("a.mp3")), ("audio.mp3".into(), "audio/mpeg"));
        assert_eq!(upload_type(Path::new("a.flac")), ("audio.flac".into(), "application/octet-stream"));
    }

    #[test]
    fn jwt() {
        assert_eq!(jwt_expiry(&jwt_with_exp(1_795_000_000)), Some(1_795_000_000));
        assert_eq!(jwt_expiry("not-a-jwt"), None);
    }

    #[test]
    fn endpoints_default_to_openai() {
        let d = Endpoints::default();
        assert_eq!(d.transcribe_url, "https://chatgpt.com/backend-api/transcribe");
        assert_eq!(d.refresh_url, "https://auth.openai.com/oauth/token");
        assert_eq!(d.auth_issuer, "https://auth.openai.com");
    }

    #[test]
    fn fresh_token_is_used_without_refresh() {
        let t = Account::signed_in(now() + 5 * 86400, "r1");
        let fake = Fake::new(vec![]);
        assert!(t.client(&fake).token(false).is_ok());
        assert!(fake.seen.borrow().is_empty());
    }

    #[test]
    fn near_expiry_refreshes_and_keeps_other_fields() {
        let t = Account::signed_in(now() + 3600, "r1");
        let new = jwt_with_exp(now() + 10 * 86400);
        let fake = Fake::new(vec![Ok((200, json!({"access_token": new, "refresh_token": "r2"}).to_string().into_bytes()))]);
        assert_eq!(t.client(&fake).token(false).unwrap(), new);
        let saved = t.saved_auth();
        assert_eq!(saved["tokens"]["refresh_token"], "r2");
        assert_eq!(saved["tokens"]["account_id"], "a");
        assert_eq!(saved["tokens"]["id_token"], "i");
        assert_ne!(saved["last_refresh"], "x");
        let seen = fake.seen.borrow();
        assert_eq!(seen[0].0, "https://a/oauth/token");
        assert!(seen[0].1.iter().any(|(k, v)| k == "User-Agent" && v == "inkwire-test"));
        let sent: Value = serde_json::from_slice(&seen[0].2).unwrap();
        assert_eq!(sent["grant_type"], "refresh_token");
        assert_eq!(sent["client_id"], CODEX_OAUTH_CLIENT_ID);
        assert_eq!(sent["refresh_token"], "r1");
        assert!(t.logged().iter().any(|l| l.starts_with("[gpt] token refreshed")));
    }

    #[test]
    fn spent_refresh_token_needs_sign_in_but_offline_keeps_working() {
        let t = Account::signed_in(now() + 3600, "r1");
        let fake = Fake::new(vec![Ok((400, br#"{"error":{"code":"refresh_token_reused"}}"#.to_vec()))]);
        let e = t.client(&fake).token(true).unwrap_err();
        assert_eq!(e.kind, ErrorKind::SignIn);
        assert!(e.message.contains("refresh_token_reused") && e.message.ends_with(HINT), "{}", e.message);
        let fake = Fake::new(vec![Err("offline".into())]);
        assert!(t.client(&fake).token(false).is_ok(), "an unexpired token still works offline");
    }

    #[test]
    fn a_server_error_on_refresh_is_transient_once_the_token_is_spent() {
        let t = Account::signed_in(now() + 30, "r1");
        let fake = Fake::new(vec![Ok((503, b"busy".to_vec()))]);
        let e = t.client(&fake).token(false).unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Provider, "token refresh refused (HTTP 503, ?)"));
        let fake = Fake::new(vec![Err("offline".into())]);
        assert_eq!(t.client(&fake).token(false).unwrap_err().kind, ErrorKind::Provider);
    }

    #[test]
    fn a_refresh_that_cannot_be_saved_still_returns_the_token_and_says_so() {
        let t = Account::signed_in(now() + 3600, "r1");
        t.store.fail_writes.set(true);
        let new = jwt_with_exp(now() + 10 * 86400);
        let fake = Fake::new(vec![Ok((200, json!({"access_token": new}).to_string().into_bytes()))]);
        assert_eq!(t.client(&fake).token(false).unwrap(), new);
        assert!(t.logged().iter().any(|l| l.contains("could NOT be saved")));
    }

    #[test]
    fn transcribe_retries_once_on_401_and_trims() {
        let t = Account::signed_in(now() + 5 * 86400, "r1");
        let wav = t.dir.0.join("a.wav");
        std::fs::write(&wav, b"RIFFdata").unwrap();
        let fresh = jwt_with_exp(now() + 10 * 86400);
        let fake = Fake::new(vec![
            Ok((401, b"{}".to_vec())),
            Ok((200, json!({"access_token": fresh}).to_string().into_bytes())),
            Ok((200, br#"{"text":"  hello there \n"}"#.to_vec())),
        ]);
        assert_eq!(t.transcribe(&fake, &wav).unwrap(), "hello there");
        let seen = fake.seen.borrow();
        assert_eq!(seen.len(), 3);
        assert_eq!(seen[2].0, "https://t/transcribe");
        let body = String::from_utf8_lossy(&seen[2].2);
        assert!(body.contains("name=\"file\"; filename=\"audio.wav\"") && body.contains("RIFFdata"));
        assert!(seen[2].1.iter().any(|(k, v)| k == "Authorization" && v == &format!("Bearer {fresh}")));
        assert!(t.logged().iter().any(|l| l.contains("(401): refreshing once")));
    }

    #[test]
    fn a_second_401_needs_a_sign_in() {
        let t = Account::signed_in(now() + 5 * 86400, "r1");
        let wav = t.dir.0.join("a.wav");
        std::fs::write(&wav, b"x").unwrap();
        let fresh = jwt_with_exp(now() + 10 * 86400);
        let fake = Fake::new(vec![Ok((401, b"{}".to_vec())), Ok((200, json!({"access_token": fresh}).to_string().into_bytes())), Ok((401, b"no".to_vec()))]);
        let e = t.transcribe(&fake, &wav).unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::SignIn, "ChatGPT answered HTTP 401: no"));
        let fake = Fake::new(vec![Ok((500, b"oops\nmore".to_vec()))]);
        let e = t.transcribe(&fake, &wav).unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Provider, "ChatGPT answered HTTP 500: oops more"));
    }

    #[test]
    fn chatgpt_is_a_transcriber_behind_the_silence_gate() {
        let t = Account::empty();
        let wav = t.dir.0.join("silent.wav");
        // what the recorder writes: the 44-byte header and 2 s of a muted microphone
        std::fs::write(&wav, crate::audio::tests::wav(&[(2000, 0.0)], None)).unwrap();
        let fake = Fake::new(vec![]);
        let e = t.transcribe(&fake, &wav).unwrap_err();
        assert_eq!(e.kind, ErrorKind::NothingHeard);
        assert!(e.message.starts_with("nothing heard: the microphone was silent (2000 ms of audio, 0 ms above"), "{}", e.message);
        assert!(fake.seen.borrow().is_empty(), "no request, not even a token refresh");
    }

    #[test]
    fn an_empty_answer_and_a_missing_sign_in_are_their_own_kinds() {
        let t = Account::signed_in(now() + 5 * 86400, "r1");
        let wav = t.dir.0.join("a.wav");
        std::fs::write(&wav, b"x").unwrap();
        let fake = Fake::new(vec![Ok((200, br#"{"text":"  "}"#.to_vec()))]);
        assert_eq!(t.transcribe(&fake, &wav).unwrap_err().kind, ErrorKind::NothingHeard);
        t.store.remove(Item::Auth).unwrap();
        let e = t.transcribe(&Fake::new(vec![]), &wav).unwrap_err();
        assert_eq!(e.kind, ErrorKind::SignIn);
        assert_eq!(e.message, format!("no ChatGPT sign-in at memory:auth; {HINT}"));
    }

    #[test]
    fn token_status_reads_without_a_request() {
        let t = Account::signed_in(1_795_000_000, "r1");
        let s = t.client(&Fake::new(vec![])).token_status();
        assert!(s.present);
        assert_eq!(s.expires_unix, Some(1_795_000_000));
        assert_eq!(s.last_refresh.as_deref(), Some("x"));
        let s = Account::empty().client(&Fake::new(vec![])).token_status();
        assert!(!s.present && s.expires_unix.is_none());
    }

    #[test]
    fn the_file_store_carries_a_refresh_like_the_windows_layout() {
        // The store Windows uses: chatgpt/auth.json rewritten in place, other fields kept.
        let d = TempDir::new();
        let store = store::FileStore::new(d.0.join("chatgpt"));
        store.write(Item::Auth, &to_bytes(&auth_doc(now() + 3600, "r1"))).unwrap();
        let new = jwt_with_exp(now() + 10 * 86400);
        let fake = Fake::new(vec![Ok((200, json!({"access_token": new, "refresh_token": "r2"}).to_string().into_bytes()))]);
        let (ep, clock) = (endpoints(), crate::time::FakeClock::at(NOW_MS));
        let gpt = ChatGpt { endpoints: &ep, http: &fake, store: &store, clock: &clock, user_agent: "inkwire-test", login_hint: HINT, log: &|_| {} };
        assert_eq!(gpt.token(false).unwrap(), new);
        let saved: Value = serde_json::from_slice(&std::fs::read(d.0.join("chatgpt/auth.json")).unwrap()).unwrap();
        assert_eq!(saved["tokens"]["refresh_token"], "r2");
        assert_eq!(saved["OPENAI_API_KEY"], Value::Null);
        assert!(d.0.join("chatgpt/auth.json.lock").exists());
    }

    // ── Fail closed (owner's decision 5.5): no refresh without the lock ──

    #[test]
    fn without_the_lock_an_unexpired_token_is_used_and_nothing_is_sent() {
        let t = Account::signed_in(now() + 3600, "r1"); // due for a refresh, still valid
        t.store.lock_fails.set(true);
        let fake = Fake::new(vec![]);
        assert_eq!(t.client(&fake).token(false).unwrap(), jwt_with_exp(now() + 3600));
        assert!(fake.seen.borrow().is_empty(), "no refresh request without the lock");
        assert_eq!(t.saved_auth()["tokens"]["refresh_token"], "r1");
        assert!(t.logged().iter().any(|l| l.contains("using the unexpired token without refreshing")), "{:?}", t.logged());
    }

    #[test]
    fn without_the_lock_an_expired_token_is_a_store_error_not_a_sign_in() {
        let t = Account::signed_in(now() + 30, "r1");
        t.store.lock_fails.set(true);
        let fake = Fake::new(vec![]);
        let e = t.client(&fake).token(false).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Store);
        assert!(e.message.contains("lock") && e.message.contains("nothing was sent"), "{}", e.message);
        // A forced refresh (after a 401, or `dictation refresh`) is refused the same way.
        let t = Account::signed_in(now() + 5 * 86400, "r1");
        t.store.lock_fails.set(true);
        assert_eq!(t.client(&fake).token(true).unwrap_err().kind, ErrorKind::Store);
        assert!(fake.seen.borrow().is_empty());
    }

    #[test]
    fn a_401_without_the_lock_stops_without_a_refresh() {
        let t = Account::signed_in(now() + 5 * 86400, "r1");
        t.store.lock_fails.set(true);
        let wav = t.dir.0.join("a.wav");
        std::fs::write(&wav, b"x").unwrap();
        let fake = Fake::new(vec![Ok((401, b"{}".to_vec()))]);
        assert_eq!(t.transcribe(&fake, &wav).unwrap_err().kind, ErrorKind::Store);
        assert_eq!(fake.seen.borrow().len(), 1, "the upload only; no refresh request");
    }

    // ── Several processes refreshing one sign-in at once (at most 4) ──
    //
    // Each child is this test binary, run with DICTATION_CORE_RACE_DIR set, so the children
    // share a real FileStore and its lock file, as the resident and a shell command would.
    // Their "server" is a file: every refresh appends the refresh token it was sent, waits
    // 20 ms (to widen any race) and issues the next one. Without the lock, two children
    // would read the same refresh token and send it twice: the refresh_token_reused that
    // signs a device out.

    const RACE_DIR: &str = "DICTATION_CORE_RACE_DIR";

    struct FileServer(std::path::PathBuf);
    impl Http for FileServer {
        fn post(&self, _url: &str, _h: &[(&str, String)], body: Body, _t: u64) -> Result<(u16, Vec<u8>), String> {
            use std::io::Write;
            let Body::Bytes(b) = body else { return Err("a refresh has a plain body".into()) };
            let sent: Value = serde_json::from_slice(b).unwrap();
            let old = sent["refresh_token"].as_str().unwrap().to_string();
            let mut log = std::fs::OpenOptions::new().create(true).append(true).open(self.0.join("sent.log")).unwrap();
            writeln!(log, "{old}").unwrap();
            std::thread::sleep(std::time::Duration::from_millis(20));
            let next = format!("{old}+{}", std::process::id());
            Ok((200, json!({"access_token": jwt_with_exp(now() + 10 * 86400), "refresh_token": next}).to_string().into_bytes()))
        }
    }

    /// The child's half: run only when the parent sets RACE_DIR.
    #[test]
    fn refresh_race_child() {
        let Ok(dir) = crate::env::var(RACE_DIR) else { return };
        let dir = std::path::PathBuf::from(dir);
        let rounds: u32 = crate::env::var("DICTATION_CORE_RACE_ROUNDS").unwrap().parse().unwrap();
        let force = crate::env::var("DICTATION_CORE_RACE_FORCE").is_ok();
        let store = store::FileStore::new(dir.join("chatgpt"));
        let (ep, clock, http) = (endpoints(), crate::time::FakeClock::at(NOW_MS), FileServer(dir.clone()));
        let gpt = ChatGpt { endpoints: &ep, http: &http, store: &store, clock: &clock, user_agent: "inkwire-test", login_hint: HINT, log: &|_| {} };
        for _ in 0..rounds {
            gpt.token(force).unwrap();
        }
    }

    /// Start `n` children at once and return every refresh token the server was sent.
    fn race(n: usize, rounds: u32, force: bool, access_exp: i64) -> (Vec<String>, Value) {
        let d = TempDir::new();
        let store = store::FileStore::new(d.0.join("chatgpt"));
        store.write(Item::Auth, &to_bytes(&auth_doc(access_exp, "r0"))).unwrap();
        let exe = std::env::current_exe().unwrap();
        let children: Vec<_> = (0..n)
            .map(|_| {
                let mut c = std::process::Command::new(&exe);
                c.args(["--exact", "chatgpt::tests::refresh_race_child", "--test-threads=1", "-q"]).env(RACE_DIR, &d.0).env("DICTATION_CORE_RACE_ROUNDS", rounds.to_string());
                if force {
                    c.env("DICTATION_CORE_RACE_FORCE", "1");
                }
                c.stdout(std::process::Stdio::null()).spawn().unwrap()
            })
            .collect();
        for mut c in children {
            assert!(c.wait().unwrap().success(), "a child failed");
        }
        let sent = std::fs::read_to_string(d.0.join("sent.log")).unwrap_or_default().lines().map(str::to_string).collect();
        let saved = serde_json::from_slice(&store.read(Item::Auth).unwrap().unwrap()).unwrap();
        (sent, saved)
    }

    #[test]
    fn four_processes_forcing_refreshes_never_reuse_a_refresh_token() {
        let (sent, saved) = race(4, 3, true, now() + 3600);
        assert_eq!(sent.len(), 12, "every forced refresh went out: {sent:?}");
        let mut unique = sent.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), 12, "a refresh token was sent twice: {sent:?}");
        assert_eq!(sent[0], "r0");
        // A chain: each token sent after the first is the one the previous refresh issued.
        for w in sent.windows(2) {
            assert!(w[1].starts_with(&format!("{}+", w[0])), "{sent:?}");
        }
        assert!(saved["tokens"]["refresh_token"].as_str().unwrap().starts_with(&format!("{}+", sent[11])));
    }

    #[test]
    fn four_processes_due_for_a_refresh_send_exactly_one() {
        // The first child refreshes; the others take the lock after it, read again and find a
        // fresh token.
        let (sent, saved) = race(4, 1, false, now() + 3600);
        assert_eq!(sent, vec!["r0".to_string()]);
        assert!(saved["tokens"]["refresh_token"].as_str().unwrap().starts_with("r0+"));
    }

    #[test]
    fn the_first_refresh_after_an_upgrade_seals_the_old_plain_sign_in() {
        struct Flip;
        impl store::Seal for Flip {
            fn seal(&self, p: &[u8]) -> Result<Vec<u8>, String> {
                Ok(p.iter().map(|b| !b).collect())
            }
            fn open(&self, s: &[u8]) -> Result<Vec<u8>, String> {
                Ok(s.iter().map(|b| !b).collect())
            }
            fn extension(&self) -> &'static str {
                "flip"
            }
        }
        let d = TempDir::new();
        store::FileStore::new(d.0.join("chatgpt")).write(Item::Auth, &to_bytes(&auth_doc(now() + 3600, "r1"))).unwrap();
        let store = store::SealedFileStore::new(d.0.join("chatgpt"), Box::new(Flip), |_| {});
        let new = jwt_with_exp(now() + 10 * 86400);
        let fake = Fake::new(vec![Ok((200, json!({"access_token": new, "refresh_token": "r2"}).to_string().into_bytes()))]);
        let (ep, clock) = (endpoints(), crate::time::FakeClock::at(NOW_MS));
        let gpt = ChatGpt { endpoints: &ep, http: &fake, store: &store, clock: &clock, user_agent: "inkwire-test", login_hint: HINT, log: &|_| {} };
        assert_eq!(gpt.token(false).unwrap(), new, "the old sign-in carried over and refreshed");
        let sent: Value = serde_json::from_slice(&fake.seen.borrow()[0].2).unwrap();
        assert_eq!(sent["refresh_token"], "r1");
        assert!(!d.0.join("chatgpt/auth.json").exists(), "no plain sign-in left");
        let saved: Value = serde_json::from_slice(&store.read(Item::Auth).unwrap().unwrap()).unwrap();
        assert_eq!(saved["tokens"]["refresh_token"], "r2");
        assert!(serde_json::from_slice::<Value>(&std::fs::read(d.0.join("chatgpt/auth.json.flip")).unwrap()).is_err(), "sealed on disk");
    }
}
