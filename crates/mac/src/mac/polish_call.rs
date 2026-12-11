//! The polish step on this Mac and its CLI (PolishEngine.swift's polishInFlight and runPolishCLI), the dictation
//! corpus, and the Snippets.app view links.
//!
//! The request itself is dictation-core's since 2026-12-08 (`gpt_chain::polish_any`, the chatgpt module's
//! `polish_once`): POST chatgpt.com/backend-api/codex/responses with the bridge's own sign-in (the request the Codex
//! desktop app sends for its dictation clean-up), streamed; the whole answer bounded by timeout_s plus a second per
//! 120 characters; a refused token refreshed once and the request sent again; a model this account is refused
//! (`model_not_found`) moving on to the next model in polish.toml order, remembered per account for the life of the
//! process. FAIL-OPEN is the caller's: every failure is a reason, and the raw text is delivered.

use super::counters::log;
use super::gpt;
use crate::polish::{self, Model, Selection, Settings, Template};
use dictation_core::polish_models;
use dictation_core::polish_styles::{Lang, Styles};
use dictation_core::transcriber::{Error, ErrorKind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Polish requests sent and not answered: the dictation is busy until its text is delivered.
pub static POLISHING: AtomicUsize = AtomicUsize::new(0);

/// The person's polish.toml (the Polish view's file): `DICTATION_POLISH_FILE`, else config.toml's
/// `[files]`, else the settings folder's. What a dictation polishes with is [`current`]: the
/// built-in polish styles with this file over them.
pub fn file_path() -> PathBuf {
    crate::config::resolved(dictation_core::layers::Kind::Polish).own()
}

pub fn selection_path() -> PathBuf {
    dictation_core::env::var_os("DICTATION_POLISH_SELECTION").map(PathBuf::from).unwrap_or_else(|| crate::config::get().local_state_dir().join("gpt-polish.json"))
}

static LIVE: Mutex<dictation_core::kept::Kept<Option<std::sync::Arc<Settings>>>> = Mutex::new(dictation_core::kept::Kept::new());

/// The polish styles as they are now (built-in, the person's polish.toml over them), merged again
/// when a file changes; a broken edit is logged with its file:line:column and the last good styles
/// stay. None only when nothing good was ever loaded (the built-in styles turned off and no file).
pub fn current() -> Option<std::sync::Arc<Settings>> {
    let r = crate::config::resolved(dictation_core::layers::Kind::Polish);
    let (v, e) = dictation_core::layers::kept_load(&LIVE, &r, &crate::config::get().config_dir, &|l| log(&format!("[polish] *** {l} ***")), || {
        dictation_core::layers::polish(&r).map(|o| {
            o.map(|(s, m)| {
                for w in &m.warnings {
                    log(&format!("[polish] {w}"));
                }
                log(&format!("[polish] loaded {} templates, {} models from {}", s.templates.len(), s.models.len(), m.sources.join(" + ")));
                std::sync::Arc::new(s)
            })
        })
    });
    if let Some(p) = e {
        log(&format!("[polish] *** {p} -- {}", if v.as_ref().is_some_and(|x| x.is_some()) { "keeping the last good styles" } else { "no polish styles" }));
    }
    v.and_then(|x| (*x).clone())
}

/// The merged polish settings, read now (the CLI and the speech endpoint, which do not keep them).
pub fn load_now() -> Result<Settings, Vec<String>> {
    match dictation_core::layers::polish(&crate::config::resolved(dictation_core::layers::Kind::Polish)) {
        Ok(Some((s, _))) => Ok(s),
        Ok(None) => Err(vec!["no polish: the built-in styles are off ([builtin] polish = false) and there is no polish.toml".into()]),
        Err(p) => Err(vec![p.to_string()]),
    }
}

/// The pill's saved choice resolved against the file.
pub fn current_choice() -> Option<(std::sync::Arc<Settings>, Template, Model)> {
    let s = current()?;
    let saved: Option<Selection> = std::fs::read(selection_path()).ok().and_then(|d| serde_json::from_slice(&d).ok());
    let (t, m) = polish::choice(&s, saved.as_ref()).map(|(t, m)| (t.clone(), m.clone()))?;
    Some((s, t, m))
}

fn saved_selection() -> Option<Selection> {
    std::fs::read(selection_path()).ok().and_then(|d| serde_json::from_slice(&d).ok())
}

/// The polish styles (polish.toml's templates, then Raw), the saved one current, and the model a
/// polished stop uses.
pub fn current_styles() -> Option<(std::sync::Arc<Settings>, Styles, Model)> {
    let s = current()?;
    let saved = saved_selection();
    let styles = s.styles(saved.as_ref().map(|x| x.template.as_str()), Lang::En);
    let m = saved.as_ref().and_then(|x| s.model(&x.model)).or_else(|| s.model(&s.default_model))?.clone();
    Some((s, styles, m))
}

/// Saves `id` (a template id, or `raw`) as the current polish style, keeping the model.
pub fn save_style(id: &str) {
    let model = current_styles().map(|(_, _, m)| m.id).unwrap_or_default();
    save_selection(&Selection { template: id.to_string(), model });
}

pub fn save_selection(sel: &Selection) {
    let p = selection_path();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tmp = p.with_extension("json.tmp");
    if std::fs::write(&tmp, serde_json::to_vec(sel).unwrap_or_default()).is_ok() {
        let _ = std::fs::set_permissions(&tmp, std::os::unix::fs::PermissionsExt::from_mode(0o600));
        let _ = std::fs::rename(&tmp, &p);
    }
}

// ── The newest model of each family (dictation-core's polish_models) ──────────

/// The cache of the account's model list: `DICTATION_POLISH_MODELS_FILE`; else, for a read-only
/// scratch copy of the live sign-in, a temporary file; else beside a scratch sign-in named by
/// `DICTATION_GPT_CODEX_HOME` (the tests' fake accounts never write into the live state folder);
/// else the state folder (`~/.local/state/dictation/polish-models.json`), the live bridge's.
pub fn models_path() -> PathBuf {
    if let Some(p) = dictation_core::env::var_os("DICTATION_POLISH_MODELS_FILE") {
        return p.into();
    }
    if gpt::read_only() {
        return std::env::temp_dir().join(format!("inkwire-read-only-{}", polish_models::CACHE_FILE));
    }
    if dictation_core::env::var_os("DICTATION_GPT_CODEX_HOME").is_some() {
        return gpt::codex_home().join(polish_models::CACHE_FILE);
    }
    crate::config::get().local_state_dir().join(polish_models::CACHE_FILE)
}

/// Fetches the model list when one is due (at most daily; a failure retried hourly), here and now.
pub fn refresh_models(force: bool) {
    dictation_core::gpt_chain::refresh_models(&gpt::SHELL, force)
}

/// The polish with the model fallback (dictation-core's gpt_chain::polish_any). The model sent comes back with the text.
pub fn polish_any(text: &str, settings: &Settings, template: &Template, preferred: &Model) -> (Result<String, Error>, Model) {
    dictation_core::gpt_chain::polish_any(&gpt::SHELL, text, settings, template, preferred)
}

/// One dictation's polish, counted in [`POLISHING`] until `deliver` has run (on the calling
/// worker thread): the polished text, or the input and the failure's message.
pub fn polish_in_flight(id: &str, text: &str, settings: &Settings, t: &Template, m: &Model, deliver: impl FnOnce(String, Option<String>, u64)) {
    POLISHING.fetch_add(1, Ordering::SeqCst);
    let t0 = Instant::now();
    let (r, used) = polish_any(text, settings, t, m);
    let ms = t0.elapsed().as_millis() as u64;
    match r {
        Ok(p) => {
            log(&format!("[polish] id={id} {} with {}/{} in {ms} ms: {} -> {} chars", t.id, used.id, used.model, text.chars().count(), p.chars().count()));
            deliver(p, None, ms);
        }
        Err(e) => {
            log(&format!("[polish] id={id} {} with {}/{} FAILED after {ms} ms ({}) -- delivering the raw text", t.id, used.id, used.model, e.message));
            deliver(text.to_string(), Some(e.message), ms);
        }
    }
    POLISHING.fetch_sub(1, Ordering::SeqCst);
}

// ── The corpus (each dictation's raw and delivered text, kept locally, 0600) ─

#[derive(serde::Serialize)]
pub struct Record {
    pub id: String,
    pub at: String,
    pub side: String,
    pub raw: String,
    pub delivered: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub polish_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub polish_error: Option<String>,
}

pub const CORPUS_KEPT: usize = 200;

pub fn corpus_path() -> PathBuf {
    dictation_core::env::var_os("DICTATION_GPT_DICTATION_LOG").map(PathBuf::from).unwrap_or_else(|| crate::config::live(".local/share/dictation").join("gpt-dictations.jsonl"))
}

static CORPUS: Mutex<()> = Mutex::new(());

/// Appends one record and keeps the newest 200; serialised, so racing appends are all kept.
pub fn append(r: &Record) {
    let _g = CORPUS.lock().unwrap_or_else(|e| e.into_inner());
    let p = corpus_path();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
        let _ = std::fs::set_permissions(d, std::os::unix::fs::PermissionsExt::from_mode(0o700));
    }
    let Ok(line) = serde_json::to_value(r).map(|v| v.to_string()) else { return };
    let old = std::fs::read_to_string(&p).unwrap_or_default();
    let mut lines: Vec<&str> = old.split('\n').filter(|l| !l.is_empty()).collect();
    lines.push(&line);
    let kept = lines[lines.len().saturating_sub(CORPUS_KEPT)..].join("\n") + "\n";
    let tmp = p.with_extension("jsonl.tmp");
    if std::fs::write(&tmp, kept).is_ok() {
        let _ = std::fs::set_permissions(&tmp, std::os::unix::fs::PermissionsExt::from_mode(0o600));
        let _ = std::fs::rename(&tmp, &p);
    }
}

// ── Snippets.app's views ─────────────────────────────────────────────────────

pub fn editor_port() -> String {
    let plist = "/Applications/Snippets.app/Contents/Info.plist";
    let r = super::run::run_process("/usr/bin/plutil", &["-extract", "SnippetsPort", "raw", "-o", "-", plist], None, Duration::from_secs(5), None);
    let p = String::from_utf8_lossy(&r.stdout).trim().to_string();
    if r.ok() && !p.is_empty() { p } else { "47621".into() }
}

/// URL-encode everything but ASCII letters and digits (Swift's .alphanumerics, for a query).
pub fn encode_alnum(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

pub fn view_url(port: &str, path: &str, query: Option<&str>, fragment: Option<&str>) -> String {
    format!("http://snippets.localhost:{port}{path}{}{}", query.map(|q| format!("?{q}")).unwrap_or_default(), fragment.map(|f| format!("#{f}")).unwrap_or_default())
}

pub fn editor_is_up(port: &str) -> bool {
    let agent: ureq::Agent = ureq::Agent::config_builder().proxy(None).http_status_as_error(false).timeout_global(Some(Duration::from_millis(1500))).build().into();
    match agent.get(&format!("http://127.0.0.1:{port}/health")).call() {
        Ok(mut r) => r.status().as_u16() == 200 && r.body_mut().read_to_string().map(|b| b.trim() == "snippets-editor").unwrap_or(false),
        Err(_) => false,
    }
}

/// Opens a Snippets.app view, starting its server first when it is not up (PolishViewLink.swift
/// openEditorView): off the main thread, each open on the main run loop.
pub fn open_editor_view(path: &str, query: Option<String>, fragment: Option<String>) {
    let path = path.to_string();
    let _ = std::thread::Builder::new().name("inkwire-editor-open".into()).spawn(move || {
        open_editor_view_blocking(&path, query, fragment, super::sys::open_url_on_main);
    });
}

/// The same on the calling thread (the CLI): `open` is how each URL is opened.
pub fn open_editor_view_blocking(path: &str, query: Option<String>, fragment: Option<String>, open: impl Fn(&str)) {
    {
        let port = editor_port();
        if !editor_is_up(&port) {
            open("snippets-editor://open?from=page");
            let mut up = false;
            for _ in 0..40 {
                std::thread::sleep(Duration::from_millis(250));
                up = editor_is_up(&port);
                if up {
                    break;
                }
            }
            if !up {
                super::counters::log(&format!("[editor] Snippets.app did not start its server on port {port} within 10 s; opening {path} anyway"));
            }
        }
        open(&view_url(&port, path, query.as_deref(), fragment.as_deref()));
    }
}

/// The Keyterms view with `add` prefilled as a new keyterm (one Cmd+S there saves it).
pub fn open_keyterms_view(add: Option<&str>) {
    let q = add.map(str::trim).filter(|a| !a.is_empty()).map(|a| format!("add={}", encode_alnum(a)));
    open_editor_view("/keyterms", q, None);
}

// ── `dictation polish` ─────────────────────────────────────────────────────────

const USAGE: &str = "usage: dictation polish lint [--file F]
       dictation polish export | check | write [--file F]   the Polish view's JSON channel (Snippets.app)
       dictation polish list [--file F]               templates and models, as JSON
       dictation polish try [--file F] [--template ID] [--model ID] [TEXT | -]
       dictation polish models [--file F] [--refresh]   each model entry, configured and sent (the newest of its family in the account's model list), as JSON
exit: 0 ok, 1 the request failed (stderr says why), 2 invalid file, 64 usage";

fn emit<T: serde::Serialize>(v: &T) {
    println!("{}", serde_json::to_value(v).map(|v| v.to_string()).unwrap_or_default());
}

pub fn cli(args: &[String]) -> i32 {
    let (mut path, mut verb, mut template, mut model, mut text) = (file_path(), None::<String>, None::<String>, None::<String>, None::<String>);
    let mut refresh = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--file" => match it.next() {
                Some(f) => path = f.into(),
                None => return usage(),
            },
            "--template" => template = it.next().cloned(),
            "--model" => model = it.next().cloned(),
            "--refresh" if verb.as_deref() == Some("models") => refresh = true,
            v if verb.is_none() && ["lint", "list", "try", "models", "export", "check", "write"].contains(&v) => verb = Some(v.into()),
            t if verb.as_deref() == Some("try") && text.is_none() => text = Some(t.into()),
            _ => return usage(),
        }
    }
    let Some(verb) = verb else { return usage() };
    match verb.as_str() {
        "export" => {
            return match polish::export(&path) {
                Ok(d) => {
                    emit(&d);
                    0
                }
                Err(e) => {
                    emit(&polish::WriteResult { ok: false, errors: e, ..Default::default() });
                    2
                }
            }
        }
        "check" | "write" => {
            let mut input = Vec::new();
            let _ = std::io::Read::read_to_end(&mut std::io::stdin(), &mut input);
            let Ok(doc) = serde_json::from_slice::<polish::Document>(&input) else {
                emit(&polish::WriteResult { ok: false, errors: vec!["stdin is not a polish document".into()], ..Default::default() });
                return 2;
            };
            if verb == "check" {
                let p = polish::problems(&doc);
                let ok = p.is_empty();
                emit(&polish::WriteResult { ok, errors: p, ..Default::default() });
                return if ok { 0 } else { 2 };
            }
            let r = polish::write(&doc, &path);
            emit(&r);
            return if r.ok { 0 } else if r.conflict { 3 } else { 2 };
        }
        _ => {}
    }
    let loaded = if path == file_path() { load_now() } else { polish::load(&path).map_err(|e| e.into_iter().map(|m| format!("{}: {m}", path.display())).collect()) };
    let settings = match loaded {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{}", e.join("\n"));
            return 2;
        }
    };
    match verb.as_str() {
        "lint" => {
            println!("ok: {} templates, {} models; default {} with {}", settings.templates.len(), settings.models.len(), settings.default_template, settings.default_model);
            0
        }
        "models" => {
            refresh_models(refresh);
            let cache = polish_models::Cache::load(&models_path());
            let fetched = cache.as_ref().filter(|c| c.fetched_at > 0).map(|c| dictation_core::time::rfc3339_utc(c.fetched_at * 1000));
            let v = serde_json::json!({"list_fetched": fetched, "listed": cache.map(|c| c.models.len()).unwrap_or(0), "models": polish_models::table(&settings, &dictation_core::gpt_chain::picker(&gpt::SHELL))});
            println!("{v}");
            0
        }
        "list" => {
            let v = serde_json::json!({
                "default_template": settings.default_template, "default_model": settings.default_model,
                "templates": settings.templates.iter().map(|t| serde_json::json!({"id": t.id, "name": t.name, "note": t.note.clone().unwrap_or_default()})).collect::<Vec<_>>(),
                "models": settings.models.iter().map(|m| serde_json::json!({"id": m.id, "model": m.model, "label": m.label, "effort": m.effort.clone().unwrap_or_default(), "service_tier": m.service_tier.clone().unwrap_or_default()})).collect::<Vec<_>>(),
            });
            println!("{v}");
            0
        }
        _ => {
            let tid = template.unwrap_or_else(|| settings.default_template.clone());
            let Some(t) = settings.template(&tid).cloned() else {
                eprintln!("no template '{tid}'");
                return 64;
            };
            let mid = model.unwrap_or_else(|| settings.default_model.clone());
            let Some(m) = settings.model(&mid).cloned() else {
                eprintln!("no model '{mid}'");
                return 64;
            };
            let mut input = text.unwrap_or_else(|| "-".into());
            if input == "-" {
                input.clear();
                let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut input);
            }
            let input = input.trim().to_string();
            if input.is_empty() {
                eprintln!("nothing to polish");
                return 64;
            }
            refresh_models(false);
            let t0 = Instant::now();
            let (r, used) = polish_any(&input, &settings, &t, &m);
            match r {
                Ok(out) => {
                    println!("{out}");
                    eprintln!("{{\"template\":\"{}\",\"model\":\"{}\",\"sent\":\"{}\",\"ms\":{}}}", t.id, used.id, used.model, t0.elapsed().as_millis());
                    0
                }
                Err(e) => {
                    eprintln!("polish failed: {}", e.message);
                    if e.kind == ErrorKind::SignIn { 2 } else { 1 }
                }
            }
        }
    }
}

fn usage() -> i32 {
    eprintln!("{USAGE}");
    64
}
