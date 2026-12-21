//! The polish request on the person's own ChatGPT account, for every shell (its HTTP is the core's port; the Mac's
//! own copy of the request in `polish_call.rs` was folded in here on 2026-12-08):
//! `POST chatgpt.com/backend-api/codex/responses` with the sign-in's token and account id,
//! streamed (server-sent events), one refresh-and-retry on a 401, the backstop that refuses an
//! answer that looks wrong, and the model fallback (a model this account is refused moves on to
//! the next model in polish.toml order). FAIL-OPEN is the caller's: every failure is an error,
//! and the shell delivers the raw transcript.

use super::{ChatGpt, Error, ErrorKind};
use crate::polish::{self, Model, Settings, Template};
use crate::polish_models;

/// The Codex responses endpoint the Mac's polish uses.
pub const DEFAULT_URL: &str = "https://chatgpt.com/backend-api/codex/responses";

/// Models this process was refused, per ChatGPT account (`model_not_found` and the like): skipped by every later
/// polish for the life of the process, so a free account's dictation goes straight to the model it may use.
static REFUSED: std::sync::Mutex<Option<std::collections::HashMap<String, std::collections::HashSet<String>>>> = std::sync::Mutex::new(None);

fn refused(account: &str, model: &str) -> bool {
    REFUSED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|r| r.get(account)).is_some_and(|s| s.contains(model))
}

fn remember_refused(account: &str, model: &str) {
    REFUSED.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).entry(account.to_string()).or_default().insert(model.to_string());
}

impl ChatGpt<'_> {
    /// Proxy mode switches the polish off (the proxy carries transcription only): nothing is sent.
    fn polish_allowed(&self) -> Result<(), Error> {
        if self.endpoints.proxy.asked() {
            return Err(Error::new(ErrorKind::Provider, super::proxy::POLISH_OFF).with_cause(crate::transcriber::Cause::Settings));
        }
        Ok(())
    }

    fn account_id(&self) -> Result<String, Error> {
        let v = self.read_auth()?;
        v["tokens"]["account_id"].as_str().filter(|a| !a.is_empty()).map(str::to_string).ok_or_else(|| Error::new(ErrorKind::SignIn, format!("no ChatGPT account id in the sign-in; {}", self.login_hint)))
    }

    /// One polish with one model: the polished text, or why not. Blocking. `keyterms` go to the
    /// model with the transcript (polish::input).
    pub fn polish_once(&self, url: &str, text: &str, instructions: &str, model: &Model, keyterms: &[String], timeout_s: f64) -> Result<String, Error> {
        self.polish_allowed()?;
        let n = text.chars().count();
        if n > polish::MAX_CHARS {
            return Err(Error::new(ErrorKind::Provider, format!("{n} characters is past the {}-character polish limit", polish::MAX_CHARS)));
        }
        let body = polish::request_body(model, instructions, &polish::input(text, keyterms)).to_string();
        // The whole answer is bounded: timeout_s plus a second per 120 characters (each chunk restarting an idle
        // timeout would let a trickled answer run on).
        let budget = timeout_s + n as f64 / 120.0;
        let account = self.account_id()?;
        let mut force = false;
        for attempt in 1..=2 {
            let tok = self.token(force)?;
            let headers = [
                ("Authorization", format!("Bearer {tok}")),
                ("chatgpt-account-id", account.clone()),
                ("User-Agent", self.user_agent.to_string()),
                ("Content-Type", "application/json".to_string()),
                ("Accept", "text/event-stream".to_string()),
            ];
            let (status, bytes) = self.http.post_within(url, &headers, super::Body::Bytes(body.as_bytes()), std::time::Duration::from_secs_f64(budget.max(0.001))).map_err(|e| {
                let why = if e.starts_with(super::TIMED_OUT) { format!("no complete answer within {budget:.1} s") } else { e };
                Error::new(ErrorKind::Provider, format!("no answer from ChatGPT: {why}"))
            })?;
            if status == 401 && attempt == 1 {
                (self.log)("[polish] ChatGPT refused the token (401): refreshing once and retrying");
                force = true;
                continue;
            }
            if status != 200 {
                let snippet: String = String::from_utf8_lossy(&bytes[..bytes.len().min(200)]).replace('\n', " ");
                return Err(Error::new(if status == 401 { ErrorKind::SignIn } else { ErrorKind::Provider }, format!("ChatGPT answered HTTP {status}: {snippet}")));
            }
            let Some(out) = polish::text_from_sse(&bytes) else { return Err(Error::new(ErrorKind::NothingHeard, "the model returned no text")) };
            if let Some(why) = polish::looks_wrong(text, &out) {
                return Err(Error::new(ErrorKind::Provider, format!("rejected the polished text: {why}")));
            }
            return Ok(out);
        }
        Err(Error::new(ErrorKind::SignIn, format!("ChatGPT refused the refreshed token too; {}", self.login_hint)))
    }

    /// `polish_once` with the template's instructions and the model fallback: the preferred style,
    /// then polish.toml's others in order, each first as `picker` picks it (the newest of its family,
    /// [`polish_models`]) and then with its configured name; a model this account is refused moves
    /// on, and a picked model that fails with a 4xx is avoided for the rest of the process. The
    /// model that answered (or failed last) comes back with the result, its `model` the one sent.
    #[allow(clippy::too_many_arguments)] // one call per dictation from each shell; a struct of borrowed pieces would only rename them
    pub fn polish_any(&self, url: &str, text: &str, settings: &Settings, template: &Template, preferred: &Model, keyterms: &[String], picker: &polish_models::Picker) -> (Result<String, Error>, Model) {
        if let Err(e) = self.polish_allowed() {
            return (Err(e), preferred.clone());
        }
        let instructions = settings.instructions(template);
        let account = self.account_and_plan().0.unwrap_or_default();
        let mut last = None;
        for t in polish_models::chain(settings, preferred, picker) {
            if refused(&account, &t.model.model) || (t.picked_from.is_some() && polish_models::failed(&t.model.model)) {
                continue;
            }
            if let Some(line) = polish_models::note_once(&t) {
                (self.log)(&line);
            }
            let r = self.polish_once(url, text, &instructions, &t.model, keyterms, settings.timeout_s);
            if let Err(e) = &r {
                if let Some(from) = t.picked_from.as_deref().filter(|_| polish_models::picked_failure(&e.message)) {
                    polish_models::mark_failed(&t.model.model);
                    (self.log)(&format!("[polish] {} failed ({}) -- using the configured {from}", t.model.model, e.message.chars().take(120).collect::<String>()));
                    last = Some((r, t.model));
                    continue;
                }
                if polish::model_refused(&e.message) {
                    remember_refused(&account, &t.model.model);
                    (self.log)(&format!("[polish] {} is not available to this ChatGPT account -- trying the next model", t.model.model));
                    last = Some((r, t.model));
                    continue;
                }
            }
            return (r, t.model);
        }
        last.unwrap_or_else(|| (Err(Error::new(ErrorKind::Provider, "no polish model in polish.toml is available to this ChatGPT account")), preferred.clone()))
    }

    /// The sign-in's account id and ChatGPT plan ("plus", "free"), for [`polish_models`]; reads
    /// the stored sign-in only, sends nothing.
    pub fn account_and_plan(&self) -> (Option<String>, Option<String>) {
        let Ok(v) = self.read_auth() else { return (None, None) };
        let account = v["tokens"]["account_id"].as_str().filter(|a| !a.is_empty()).map(str::to_string);
        let plan = v["tokens"]["access_token"].as_str().and_then(super::jwt_claims).and_then(|c| c["https://api.openai.com/auth"]["chatgpt_plan_type"].as_str().map(str::to_string));
        (account, plan)
    }

    /// The account's Codex model list (`GET url`, normally [`polish_models::LIST_URL`]) with the
    /// sign-in's token and account id; one refresh-and-retry on a 401, as every request here.
    pub fn model_list(&self, url: &str) -> Result<Vec<polish_models::Listed>, Error> {
        let account = self.account_id()?;
        let mut force = false;
        for attempt in 1..=2 {
            let tok = self.token(force)?;
            let headers = [("Authorization", format!("Bearer {tok}")), ("chatgpt-account-id", account.clone()), ("User-Agent", self.user_agent.to_string()), ("Accept", "application/json".to_string())];
            let (status, bytes) = self.http.get(url, &headers, 30).map_err(|e| Error::new(ErrorKind::Provider, format!("no model list from ChatGPT: {e}")))?;
            if status == 401 && attempt == 1 {
                force = true;
                continue;
            }
            if status != 200 {
                let snippet: String = String::from_utf8_lossy(&bytes[..bytes.len().min(200)]).replace('\n', " ");
                return Err(Error::new(if status == 401 { ErrorKind::SignIn } else { ErrorKind::Provider }, format!("the model list answered HTTP {status}: {snippet}")));
            }
            return polish_models::parse_list(&bytes).map_err(|e| Error::new(ErrorKind::Provider, e));
        }
        Err(Error::new(ErrorKind::SignIn, format!("ChatGPT refused the refreshed token too; {}", self.login_hint)))
    }

    /// Fetches the model list into the cache at `path` when one is due ([`polish_models::Cache::due`])
    /// or `force`; a failure keeps the last good list and is retried after an hour. The log line
    /// says what happened (None: nothing was due). Blocking: call it off the dictation's path.
    pub fn refresh_model_list(&self, url: &str, path: &std::path::Path, force: bool) -> Option<String> {
        let (Some(account), _) = self.account_and_plan() else { return None };
        let now = self.now_s();
        let old = polish_models::Cache::load(path);
        if !force && !polish_models::Cache::due(old.as_ref(), &account, now) {
            return None;
        }
        let got = self.model_list(url);
        let line = match &got {
            Ok(l) => format!("[polish] model list: {} models from ChatGPT", l.len()),
            Err(e) => format!("[polish] model list not fetched ({}); keeping the last one, next try in an hour", e.message.chars().take(160).collect::<String>()),
        };
        let cache = polish_models::Cache::after_fetch(old, &account, now, got.ok());
        if let Err(e) = cache.save(path) {
            return Some(format!("{line}; cache {} not written: {e}", path.display()));
        }
        Some(line)
    }

    /// The picker for this sign-in from the cache at `path` (no list: the configured names).
    pub fn model_picker(&self, path: &std::path::Path) -> polish_models::Picker {
        match self.account_and_plan() {
            (Some(account), plan) => polish_models::Picker::from_cache(path, &account, plan, self.now_s()),
            _ => polish_models::Picker::none(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testkit::*;
    use super::*;
    use serde_json::json;

    fn now() -> i64 {
        NOW_MS / 1000
    }

    fn settings() -> Settings {
        polish::parse(
            "schema = 1\ntimeout_s = 8\n[[template]]\nid = \"clean\"\nname = \"Clean\"\nprompt = \"Task: minimal cleanup of the words.\"\n[[model]]\nid = \"a\"\nmodel = \"gpt-a\"\nlabel = \"a\"\n[[model]]\nid = \"b\"\nmodel = \"gpt-b\"\nlabel = \"b\"\n",
        )
        .unwrap()
    }

    fn sse(text: &str) -> Vec<u8> {
        format!("data: {}\n", json!({"type": "response.output_text.delta", "delta": text})).into_bytes()
    }

    #[test]
    fn polishes_with_token_account_and_stream() {
        let t = Account::signed_in(now() + 5 * 86400, "r1");
        let s = settings();
        let fake = Fake::new(vec![Ok((200, sse("Hello, there.")))]);
        let (r, used) = t.client(&fake).polish_any(DEFAULT_URL, "hello there", &s, &s.templates[0], &s.models[0], &[], &polish_models::Picker::none());
        assert_eq!(r.unwrap(), "Hello, there.");
        assert_eq!(used.id, "a");
        let seen = fake.seen.borrow();
        assert_eq!(seen[0].0, DEFAULT_URL);
        assert!(seen[0].1.iter().any(|(k, v)| k == "chatgpt-account-id" && v == "a"));
        assert!(seen[0].1.iter().any(|(k, v)| k == "Accept" && v == "text/event-stream"));
        let body: serde_json::Value = serde_json::from_slice(&seen[0].2).unwrap();
        assert_eq!(body["model"], "gpt-a");
        assert!(body.to_string().contains("minimal cleanup"));
    }

    #[test]
    fn refused_model_falls_back_is_remembered_and_a_bad_answer_is_rejected() {
        let t = Account::signed_in(now() + 5 * 86400, "r1");
        // Model names of this test's own: a refusal is remembered for the whole test process.
        let s = polish::parse("schema = 1\ntimeout_s = 8\n[[template]]\nid = \"clean\"\nname = \"Clean\"\nprompt = \"Task: minimal cleanup of the words.\"\n[[model]]\nid = \"a\"\nmodel = \"gpt-refused-a\"\nlabel = \"a\"\n[[model]]\nid = \"b\"\nmodel = \"gpt-refused-b\"\nlabel = \"b\"\n").unwrap();
        let refused = br#"{"detail":"The 'gpt-refused-a' model is not supported when using Codex with a ChatGPT account.","code":"model_not_found"}"#.to_vec();
        let fake = Fake::new(vec![Ok((400, refused)), Ok((200, sse("Fine.")))]);
        let (r, used) = t.client(&fake).polish_any(DEFAULT_URL, "fine", &s, &s.templates[0], &s.models[0], &[], &polish_models::Picker::none());
        assert_eq!((r.unwrap().as_str(), used.id.as_str()), ("Fine.", "b"));
        let fake = Fake::new(vec![Ok((200, sse("Sure! Here is the fix")))]);
        let (r, used) = t.client(&fake).polish_any(DEFAULT_URL, "please fix the build", &s, &s.templates[0], &s.models[0], &[], &polish_models::Picker::none());
        assert!(r.unwrap_err().message.contains("rejected"));
        assert_eq!((used.id.as_str(), fake.seen.borrow().len()), ("b", 1), "the refused model is not asked again by this process");
    }

    #[test]
    fn a_polish_past_its_time_says_so_in_tenths() {
        struct Slow;
        impl super::super::Http for Slow {
            fn post(&self, _: &str, _: &[(&str, String)], _: super::super::Body, _: u64) -> Result<(u16, Vec<u8>), String> {
                unreachable!("post_within is the polish's call")
            }
            fn post_within(&self, _: &str, _: &[(&str, String)], _: super::super::Body, t: std::time::Duration) -> Result<(u16, Vec<u8>), String> {
                assert_eq!(t, std::time::Duration::from_secs_f64(1.0 + 12.0 / 120.0), "timeout_s plus a second per 120 characters, not rounded");
                Err(format!("{} after 2 s", super::super::TIMED_OUT))
            }
        }
        let t = Account::signed_in(now() + 5 * 86400, "r1");
        let m = polish::parse("schema = 1\ntimeout_s = 1\n[[template]]\nid = \"clean\"\nname = \"Clean\"\nprompt = \"Task: minimal cleanup of the words.\"\n[[model]]\nid = \"a\"\nmodel = \"gpt-slow\"\nlabel = \"a\"\n").unwrap();
        let fake = Fake::new(vec![]);
        let mut g = t.client(&fake);
        g.http = &Slow;
        let e = g.polish_once(DEFAULT_URL, "twelve chars", "x", &m.models[0], &[], 1.0).unwrap_err();
        assert_eq!(e.message, "no answer from ChatGPT: no complete answer within 1.1 s");
    }

    #[test]
    fn retries_once_on_401() {
        let t = Account::signed_in(now() + 5 * 86400, "r1");
        let s = settings();
        let fresh = jwt_with_exp(now() + 10 * 86400);
        let fake = Fake::new(vec![Ok((401, b"{}".to_vec())), Ok((200, json!({"access_token": fresh}).to_string().into_bytes())), Ok((200, sse("Ok.")))]);
        let (r, _) = t.client(&fake).polish_any(DEFAULT_URL, "ok", &s, &s.templates[0], &s.models[0], &[], &polish_models::Picker::none());
        assert_eq!(r.unwrap(), "Ok.");
        assert_eq!(fake.seen.borrow().len(), 3);
    }

    /// A list with an older and a newer terra (versions unique to each test: a failed pick is
    /// remembered for the whole test process).
    fn list(old: &str, new: &str) -> String {
        let one = |s: &str| format!(r#"{{"slug":"{s}","visibility":"list","supported_reasoning_levels":[{{"effort":"low"}}],"service_tiers":[{{"id":"priority"}}]}}"#);
        format!(r#"{{"models":[{},{}]}}"#, one(old), one(new))
    }

    fn pm_settings(configured: &str) -> Settings {
        polish::parse(&format!("schema = 1\ntimeout_s = 8\n[[template]]\nid = \"clean\"\nname = \"Clean\"\nprompt = \"Task: minimal cleanup of the words.\"\n[[model]]\nid = \"tf\"\nmodel = \"{configured}\"\nlabel = \"tf\"\neffort = \"low\"\n")).unwrap()
    }

    #[test]
    fn the_model_list_is_fetched_with_the_sign_in_and_cached() {
        let t = Account::signed_in(now() + 5 * 86400, "r1");
        let path = t.dir.0.join(polish_models::CACHE_FILE);
        let fake = Fake::new(vec![Ok((200, list("gpt-91-terra", "gpt-92-terra").into_bytes()))]);
        let line = t.client(&fake).refresh_model_list("https://c/backend-api/codex/models?client_version=999.0.0", &path, false).unwrap();
        assert!(line.contains("2 models"), "{line}");
        let seen = fake.seen.borrow();
        assert_eq!(seen[0].0, "https://c/backend-api/codex/models?client_version=999.0.0");
        assert!(seen[0].1.iter().any(|(k, v)| k == "chatgpt-account-id" && v == "a"));
        assert!(seen[0].1.iter().any(|(k, v)| k == "Authorization" && v.starts_with("Bearer ")));
        drop(seen);
        let c = polish_models::Cache::load(&path).unwrap();
        assert_eq!((c.account.as_str(), c.models.len(), c.fetched_at), ("a", 2, now()));
        // Not due again today: nothing is sent (the fake has no reply left and would panic).
        assert!(t.client(&fake).refresh_model_list("https://c/m", &path, false).is_none());
        let s = pm_settings("gpt-91-terra");
        assert_eq!(t.client(&fake).model_picker(&path).pick(&s.models[0]).model, "gpt-92-terra");
    }

    #[test]
    fn a_failed_fetch_keeps_the_last_list_and_says_so() {
        let t = Account::signed_in(now() + 5 * 86400, "r1");
        let path = t.dir.0.join(polish_models::CACHE_FILE);
        let fake = Fake::new(vec![Ok((503, b"busy".to_vec()))]);
        let line = t.client(&fake).refresh_model_list("https://c/m", &path, true).unwrap();
        assert!(line.contains("HTTP 503") && line.contains("next try in an hour"), "{line}");
        let c = polish_models::Cache::load(&path).unwrap();
        assert_eq!((c.fetched_at, c.attempted_at, c.models.len()), (0, now(), 0));
        let fake = Fake::new(vec![Ok((200, b"<html>".to_vec()))]);
        assert!(t.client(&fake).refresh_model_list("https://c/m", &path, true).unwrap().contains("not the expected JSON"));
        // No sign-in: nothing to fetch for.
        let none = Account::empty();
        assert!(none.client(&Fake::new(vec![])).refresh_model_list("https://c/m", &path, true).is_none());
    }

    #[test]
    fn a_newer_model_is_sent_and_its_failure_falls_back_to_the_configured_name() {
        let t = Account::signed_in(now() + 5 * 86400, "r1");
        let s = pm_settings("gpt-95-terra");
        let picker = polish_models::Picker { list: Some(polish_models::parse_list(list("gpt-95-terra", "gpt-96-terra").as_bytes()).unwrap()), plan: Some("plus".into()) };
        let fake = Fake::new(vec![Ok((200, sse("Fine.")))]);
        let (r, used) = t.client(&fake).polish_any(DEFAULT_URL, "fine", &s, &s.templates[0], &s.models[0], &[], &picker);
        assert_eq!((r.unwrap().as_str(), used.id.as_str(), used.model.as_str()), ("Fine.", "tf", "gpt-96-terra"));
        let body: serde_json::Value = serde_json::from_slice(&fake.seen.borrow()[0].2).unwrap();
        assert_eq!((body["model"].as_str(), body["reasoning"]["effort"].as_str()), (Some("gpt-96-terra"), Some("low")), "the effort is kept");
        assert!(t.logged().iter().any(|l| l.contains("gpt-95-terra -> gpt-96-terra")));
        // The newer model refuses a setting: the configured name answers, and the newer one is not tried again.
        let unsupported = br#"{"error":{"code":"unsupported_value","message":"reasoning.effort"}}"#.to_vec();
        let fake = Fake::new(vec![Ok((400, unsupported)), Ok((200, sse("Fine.")))]);
        let (r, used) = t.client(&fake).polish_any(DEFAULT_URL, "fine", &s, &s.templates[0], &s.models[0], &[], &picker);
        assert_eq!((r.unwrap().as_str(), used.model.as_str()), ("Fine.", "gpt-95-terra"));
        assert!(t.logged().iter().any(|l| l.contains("using the configured gpt-95-terra")));
        let fake = Fake::new(vec![Ok((200, sse("Again.")))]);
        let (_, used) = t.client(&fake).polish_any(DEFAULT_URL, "again", &s, &s.templates[0], &s.models[0], &[], &picker);
        assert_eq!(used.model, "gpt-95-terra");
        assert_eq!(fake.seen.borrow().len(), 1);
    }
}
