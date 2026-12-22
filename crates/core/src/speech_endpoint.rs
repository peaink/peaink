//! A self-hosted speech endpoint (the Mac's `OrcaSpeechEndpoint.swift`, served on a home server), API 2:
//! the second [`Transcriber`] backend after ChatGPT, and the one the first Linux seat uses.
//! Ported from the Python client's `api.py` (2026-11-25), request for request:
//!
//! - `GET /info` → `{api, templates: [{id, name, note}], default_template}`; a server below
//!   [`MIN_API`] is refused ([`check_api`]).
//! - `POST /audio/transcriptions`, multipart `model=raw`, `language` (default `zh`: without it
//!   2 of 12 Chinese clips came back translated into English, 2026-11-24) and `file`.
//! - `POST /polish` `{"text", "template"}`. Template ids the server did not list are refused by
//!   the caller, because the server returned unknown ones unchanged (it answers 400 since
//!   2026-11-25).
//!
//! The key is sent as `Authorization: Bearer`, read by the shell from the device's settings
//! (`~/.config/dictation-stt/key` on the seat). Every error carries its [`Cause`] (the HTTP
//! status, a timeout, no connection, missing settings), so the shell can word it; the server's
//! `{"error": {"message"}}` goes to the log only.

use crate::chatgpt::{multipart_parts, Body, Http, TIMED_OUT};
use crate::transcriber::{Cause, Error, ErrorKind, Transcriber, Upload};
use serde_json::{json, Value};

pub const MIN_API: i64 = 2;
/// The Python client's limit for a transcription or a polish (curl `-m 90`).
pub const TIMEOUT_S: u64 = 90;
pub const INFO_TIMEOUT_S: u64 = 15;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template {
    pub id: String,
    pub name: String,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Info {
    pub api: Option<i64>,
    pub templates: Vec<Template>,
    pub default_template: Option<String>,
}

impl Info {
    pub fn parse(v: &Value) -> Info {
        let templates = v
            .get("templates")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|t| {
                        let id = t.get("id")?.as_str().filter(|s| !s.is_empty())?.to_string();
                        let s = |k: &str| t.get(k).and_then(Value::as_str).unwrap_or("").to_string();
                        Some(Template { id, name: s("name"), note: s("note") })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Info { api: v.get("api").and_then(Value::as_i64), templates, default_template: v.get("default_template").and_then(Value::as_str).map(str::to_string) }
    }

    pub fn to_json(&self) -> Value {
        json!({"api": self.api, "default_template": self.default_template, "templates": self.templates.iter().map(|t| json!({"id": t.id, "name": t.name, "note": t.note})).collect::<Vec<_>>()})
    }

    pub fn ids(&self) -> Vec<String> {
        self.templates.iter().map(|t| t.id.clone()).collect()
    }
}

/// Some(the api the server reports) when it is older than [`MIN_API`] (or reports none).
pub fn check_api(info: &Info) -> Option<Option<i64>> {
    match info.api {
        Some(a) if a >= MIN_API => None,
        other => Some(other),
    }
}

/// The endpoint: its base URL (no trailing `/`), its key, the shell's HTTP and log.
pub struct SpeechEndpoint<'a> {
    pub base: String,
    pub key: String,
    pub language: Option<String>,
    pub http: &'a dyn Http,
    pub user_agent: &'a str,
    /// Lifecycle lines (status codes, timings): never a key, never text.
    pub log: &'a dyn Fn(&str),
}

fn wire_error(what: &str, e: String) -> Error {
    let timed_out = e.starts_with(TIMED_OUT);
    Error::new(ErrorKind::Provider, format!("{what}: no answer from the speech endpoint: {e}")).with_cause(if timed_out { Cause::Timeout } else { Cause::Unreachable })
}

/// The error for an HTTP status the endpoint answered with.
pub fn status_error(what: &str, status: u16, body: &[u8]) -> Error {
    let msg = serde_json::from_slice::<Value>(body).ok().and_then(|v| v.get("error")?.get("message")?.as_str().map(str::to_string)).unwrap_or_default();
    let kind = if status == 401 { ErrorKind::SignIn } else { ErrorKind::Provider };
    Error::new(kind, format!("{what}: the speech endpoint answered HTTP {status}: {}", msg.chars().take(200).collect::<String>())).with_cause(Cause::Http(status))
}

fn text_of(body: &[u8]) -> Option<String> {
    serde_json::from_slice::<Value>(body).ok()?.get("text")?.as_str().map(|s| s.trim().to_string())
}

impl SpeechEndpoint<'_> {
    fn auth(&self) -> (&'static str, String) {
        ("Authorization", format!("Bearer {}", self.key))
    }

    pub fn info(&self) -> Result<Info, Error> {
        let headers = [self.auth(), ("User-Agent", self.user_agent.to_string())];
        let (status, body) = self.http.get(&format!("{}/info", self.base), &headers, INFO_TIMEOUT_S).map_err(|e| wire_error("info", e))?;
        (self.log)(&format!("info: HTTP {status}"));
        match (status, serde_json::from_slice::<Value>(&body)) {
            (200, Ok(v)) if v.is_object() => Ok(Info::parse(&v)),
            _ => Err(status_error("info", status, &body)),
        }
    }

    /// The polished text, or an error. `template` is an id from [`Info`] (or `raw`).
    pub fn polish(&self, text: &str, template: &str) -> Result<String, Error> {
        let body = serde_json::to_vec(&json!({"text": text, "template": template})).expect("JSON");
        let headers = [self.auth(), ("Content-Type", "application/json".to_string()), ("User-Agent", self.user_agent.to_string())];
        let (status, resp) = self.http.post(&format!("{}/polish", self.base), &headers, Body::Bytes(&body), TIMEOUT_S).map_err(|e| wire_error("polish", e))?;
        (self.log)(&format!("polish template={template}: HTTP {status}"));
        match (status, text_of(&resp)) {
            (200, Some(t)) => Ok(t),
            _ => Err(status_error("polish", status, &resp)),
        }
    }

    /// The multipart form: `model`, then `language`, then the file (the Python client's order).
    pub fn form_parts(&self, boundary: &str) -> (String, String) {
        let field = |name: &str, value: &str| format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n");
        let mut head = field("model", "raw");
        if let Some(l) = self.language.as_deref().filter(|l| !l.is_empty()) {
            head.push_str(&field("language", l));
        }
        let (file_head, trailer) = multipart_parts(boundary, "dictation.wav", "audio/wav");
        head.push_str(&file_head);
        (head, trailer)
    }
}

impl Transcriber for SpeechEndpoint<'_> {
    fn transcribe(&self, upload: &Upload) -> Result<String, Error> {
        let boundary = format!(concat!(crate::identity_name!(), "-{:x}-{:x}"), upload.bytes, std::process::id());
        let (head, trailer) = self.form_parts(&boundary);
        let headers = [self.auth(), ("Content-Type", format!("multipart/form-data; boundary={boundary}")), ("User-Agent", self.user_agent.to_string())];
        let body = Body::Stream { header: head.as_bytes(), file: upload.file, trailer: trailer.as_bytes() };
        let (status, resp) = self.http.post(&format!("{}/audio/transcriptions", self.base), &headers, body, TIMEOUT_S).map_err(|e| wire_error("transcribe", e))?;
        (self.log)(&format!("transcribe model=raw: HTTP {status}, {} bytes sent", upload.bytes));
        match (status, text_of(&resp)) {
            (200, Some(t)) => Ok(t),
            _ => Err(status_error("transcribe", status, &resp)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// Records each request; answers from a script.
    struct Fake {
        answers: RefCell<Vec<Result<(u16, Vec<u8>), String>>>,
        seen: RefCell<Vec<(String, String, Vec<String>, Vec<u8>)>>,
    }
    impl Fake {
        fn new(a: Vec<Result<(u16, &str), &str>>) -> Self {
            Fake { answers: RefCell::new(a.into_iter().map(|r| r.map(|(s, b)| (s, b.as_bytes().to_vec())).map_err(str::to_string)).rev().collect()), seen: RefCell::new(Vec::new()) }
        }
        fn next(&self) -> Result<(u16, Vec<u8>), String> {
            self.answers.borrow_mut().pop().expect("an answer")
        }
    }
    impl Http for Fake {
        fn post(&self, url: &str, headers: &[(&str, String)], body: Body, _: u64) -> Result<(u16, Vec<u8>), String> {
            let bytes = match body {
                Body::Bytes(b) => b.to_vec(),
                Body::Stream { header, file, trailer } => [header, &std::fs::read(file).unwrap(), trailer].concat(),
            };
            self.seen.borrow_mut().push(("POST".into(), url.into(), headers.iter().map(|(k, v)| format!("{k}: {v}")).collect(), bytes));
            self.next()
        }
        fn get(&self, url: &str, headers: &[(&str, String)], _: u64) -> Result<(u16, Vec<u8>), String> {
            self.seen.borrow_mut().push(("GET".into(), url.into(), headers.iter().map(|(k, v)| format!("{k}: {v}")).collect(), vec![]));
            self.next()
        }
    }

    fn ep(f: &Fake) -> SpeechEndpoint<'_> {
        SpeechEndpoint { base: "http://x".into(), key: "k1".into(), language: Some("zh".into()), http: f, user_agent: "t", log: &|_| {} }
    }

    #[test]
    fn info_parses_and_refuses_an_old_server() {
        let f = Fake::new(vec![Ok((200, r#"{"api":2,"default_template":"structured","templates":[{"id":"structured","name":"Structured"},{"id":"","name":"x"},{"name":"no id"}]}"#)), Ok((200, r#"{"api":1,"templates":[]}"#))]);
        let i = ep(&f).info().unwrap();
        assert_eq!(i.ids(), vec!["structured"]);
        assert_eq!(check_api(&i), None);
        assert_eq!(f.seen.borrow()[0].1, "http://x/info");
        assert!(f.seen.borrow()[0].2.contains(&"Authorization: Bearer k1".to_string()));
        assert_eq!(check_api(&ep(&f).info().unwrap()), Some(Some(1)));
        assert_eq!(check_api(&Info::parse(&json!({}))), Some(None));
    }

    #[test]
    fn transcribe_sends_the_python_clients_form() {
        let d = std::env::temp_dir().join(format!("inkwire-se-{}.wav", std::process::id()));
        std::fs::write(&d, b"RIFFdata").unwrap();
        let f = Fake::new(vec![Ok((200, r#"{"text":"  你好 \n"}"#))]);
        let t = ep(&f).transcribe(&Upload { file: &d, bytes: 8, levels: None }).unwrap();
        assert_eq!(t, "你好");
        let seen = f.seen.borrow();
        let body = String::from_utf8_lossy(&seen[0].3);
        assert_eq!(seen[0].1, "http://x/audio/transcriptions");
        let (m, l, file) = (body.find("name=\"model\"\r\n\r\nraw").unwrap(), body.find("name=\"language\"\r\n\r\nzh").unwrap(), body.find("filename=\"dictation.wav\"").unwrap());
        assert!(m < l && l < file && body.contains("RIFFdata"));
        let _ = std::fs::remove_file(d);
    }

    #[test]
    fn every_failure_carries_its_cause() {
        let f = Fake::new(vec![Ok((401, r#"{"error":{"message":"bad key"}}"#)), Ok((503, "")), Err("timed out after 90 s"), Err("connection refused"), Ok((200, "{}"))]);
        let e = ep(&f).polish("x", "clean").unwrap_err();
        assert_eq!((e.kind, e.cause), (ErrorKind::SignIn, Cause::Http(401)));
        assert!(e.message.contains("bad key"));
        assert_eq!(ep(&f).polish("x", "clean").unwrap_err().cause, Cause::Http(503));
        assert_eq!(ep(&f).polish("x", "clean").unwrap_err().cause, Cause::Timeout);
        assert_eq!(ep(&f).polish("x", "clean").unwrap_err().cause, Cause::Unreachable);
        assert_eq!(ep(&f).polish("x", "clean").unwrap_err().cause, Cause::Http(200), "a 200 without text is an error too");
        let sent: Value = serde_json::from_slice(&f.seen.borrow()[0].3).unwrap();
        assert_eq!(sent, json!({"text": "x", "template": "clean"}));
    }
}
