//! `dictation signin start|finish`: a device's own ChatGPT sign-in, by the device-code flow
//! Codex uses (openai/codex codex-rs/login/src/device_code_auth.rs and server.rs, read
//! 2026-11-26), so the token is issued straight to the device and never travels:
//!
//!   start   POST {issuer}/api/accounts/deviceauth/usercode  {"client_id"}
//!           → device_auth_id, user_code, interval. The shell prints the link and the code;
//!           the person opens {issuer}/codex/device on any phone or browser, signs in to
//!           their own ChatGPT account and types the code. The pending ids go to the store's
//!           [`Item::PendingSignIn`] (no token in it).
//!   finish  POST {issuer}/api/accounts/deviceauth/token {"device_auth_id","user_code"},
//!           every `interval` s until it answers 200 (403/404 = not yet approved), then
//!           POST {issuer}/oauth/token as a form: grant_type=authorization_code, client_id,
//!           code, redirect_uri={issuer}/deviceauth/callback, code_verifier. The tokens are
//!           written to [`Item::Auth`] in Codex's own layout, under the store's lock.
//!
//! Two calls, not one blocking call, so each step fits one approved remote command on a
//! device reached through a relay; `finish` may be repeated while the code is valid (15
//! minutes, Codex's own limit). `expect_email` refuses (and saves nothing) when the person
//! signed in to a different account than the one the fleet file names: the wrong seat would
//! otherwise transcribe on someone else's account.

use super::store::{locked, Item};
use super::{form_encode, jwt_claims, to_bytes, ChatGpt, CODEX_OAUTH_CLIENT_ID};
use crate::time::rfc3339_utc;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

/// Codex gives up on a device code after 15 minutes.
pub const CODE_LIFETIME_S: i64 = 15 * 60;

/// What the person (or the harness driving them) does next; each shell maps it to its exit
/// code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// Run `finish` again: the network failed, or the code is not approved yet.
    TryAgain,
    /// Run `start` again: the code expired or was spent, or the wrong account signed in.
    StartAgain,
}

#[derive(Debug)]
pub struct Failure {
    pub next: Next,
    pub message: String,
    /// Printed as the JSON answer when set (e.g. {"pending": true}).
    pub json: Option<Value>,
}

pub(crate) fn fail(next: Next, message: impl Into<String>) -> Failure {
    Failure { next, message: message.into(), json: None }
}

/// The `interval` field arrives as a string ("5") in Codex's server; accept a number too.
fn interval_of(v: &Value) -> u64 {
    v.get("interval")
        .and_then(|i| i.as_u64().or_else(|| i.as_str().and_then(|s| s.trim().parse().ok())))
        .unwrap_or(5)
        .clamp(1, 30)
}

impl ChatGpt<'_> {
    fn json_headers(&self) -> Vec<(&'static str, String)> {
        vec![("Content-Type", "application/json".into()), ("User-Agent", self.user_agent.into())]
    }

    /// Begin a sign-in: JSON {verification_url, user_code, expires_unix, next}.
    pub fn signin_start(&self) -> Result<Value, Failure> {
        self.no_sign_in_in_proxy_mode().map_err(|e| fail(Next::StartAgain, e.message))?;
        let issuer = &self.endpoints.auth_issuer;
        let url = format!("{issuer}/api/accounts/deviceauth/usercode");
        let body = json!({"client_id": CODEX_OAUTH_CLIENT_ID}).to_string();
        let (status, bytes) = self.http.post(&url, &self.json_headers(), super::Body::Bytes(body.as_bytes()), 30).map_err(|e| fail(Next::TryAgain, format!("could not reach the sign-in server: {e}")))?;
        if status == 404 {
            return Err(fail(Next::TryAgain, "the sign-in server does not offer device sign-in (404)"));
        }
        if !(200..300).contains(&status) {
            return Err(fail(Next::TryAgain, format!("device sign-in request failed: HTTP {status}")));
        }
        let v: Value = serde_json::from_slice(&bytes).map_err(|e| fail(Next::TryAgain, format!("unreadable answer from the sign-in server: {e}")))?;
        let id = v.get("device_auth_id").and_then(Value::as_str).ok_or_else(|| fail(Next::TryAgain, "the answer has no device_auth_id"))?;
        let code = v.get("user_code").or_else(|| v.get("usercode")).and_then(Value::as_str).ok_or_else(|| fail(Next::TryAgain, "the answer has no user_code"))?;
        let started = self.now_s();
        let pending = json!({"device_auth_id": id, "user_code": code, "interval": interval_of(&v), "started_unix": started});
        self.store.write(Item::PendingSignIn, &to_bytes(&pending)).map_err(|e| fail(Next::TryAgain, format!("could not save the pending sign-in: {e}")))?;
        Ok(json!({
            "verification_url": format!("{issuer}/codex/device"),
            "user_code": code,
            "expires_unix": started + CODE_LIFETIME_S,
            "next": "the person opens the link, signs in to their own ChatGPT account and types the code; then run `dictation signin finish`"
        }))
    }

    /// Wait up to `wait` (monotonic time; the clock's `sleep` between polls) for the code to
    /// be approved, then save the tokens: JSON {ok, email, plan, replaced}. A blocking driver
    /// over [`SignInFlow`], for the CLI; a first-run window drives the flow itself.
    pub fn signin_finish(&self, expect_email: Option<&str>, wait: Duration) -> Result<Value, Failure> {
        self.no_sign_in_in_proxy_mode().map_err(|e| fail(Next::StartAgain, e.message))?;
        let no_pending = || fail(Next::StartAgain, "no sign-in is pending: run `dictation signin start` first");
        let pending: Value = self.store.read(Item::PendingSignIn).ok().flatten().and_then(|b| serde_json::from_slice(&b).ok()).ok_or_else(no_pending)?;
        let mut flow = SignInFlow::new(&pending, &self.endpoints.auth_issuer, expect_email, wait, self.clock.monotonic());
        loop {
            match flow.next(self.clock.now_unix_ms(), self.clock.monotonic()) {
                Step::Poll { url, body } => {
                    let answer = self.http.post(&url, &self.json_headers(), super::Body::Bytes(body.as_bytes()), 30);
                    flow.polled(answer, self.clock.monotonic());
                }
                Step::WaitUntil(at) => self.clock.sleep(at.saturating_duration_since(self.clock.monotonic())),
                Step::Exchange { url, form } => {
                    let _ = self.store.remove(Item::PendingSignIn); // the code is spent whatever happens next
                    let headers = vec![("Content-Type", "application/x-www-form-urlencoded".to_string()), ("User-Agent", self.user_agent.to_string())];
                    let answer = self.http.post(&url, &headers, super::Body::Bytes(form.as_bytes()), 30);
                    flow.exchanged(answer, self.clock.now_unix_ms());
                }
                Step::Save { auth, email, plan } => return self.save_signin(&auth, &email, plan.as_deref(), "`dictation signin start`"),
                Step::Fail { failure, forget_pending } => {
                    if forget_pending {
                        let _ = self.store.remove(Item::PendingSignIn);
                    }
                    return Err(failure);
                }
            }
        }
    }
}

// ── The device-code sign-in as a pure state machine (owner's decision 5.1) ──

/// What the flow wants done next. The flow does no I/O and reads no clock: whoever drives it
/// sends the request, waits, saves, and reports the answer back.
#[derive(Debug)]
pub enum Step {
    /// POST `body` (JSON) to `url` now, then call [`SignInFlow::polled`].
    Poll { url: String, body: String },
    /// Nothing to do until this monotonic instant.
    WaitUntil(Instant),
    /// POST `form` to `url`, then call [`SignInFlow::exchanged`]. This spends the code: drop
    /// the pending sign-in first, and never send it twice.
    Exchange { url: String, form: String },
    /// Signed in: save `auth` (Codex's layout) under the lock.
    Save { auth: Value, email: String, plan: Option<String> },
    /// Finished without a sign-in. `forget_pending`: the code is dead, remove the pending item.
    Fail { failure: Failure, forget_pending: bool },
}

/// What a first-run window would draw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// The code is shown and polled for (`user_code`, valid until `expires_unix`).
    Waiting { user_code: String, expires_unix: i64 },
    /// Approved; the code is being exchanged for tokens.
    Exchanging,
    Done,
}

#[derive(Debug)]
enum State {
    PollAt(Instant),
    AwaitPoll,
    Exchange { code: String, verifier: String },
    AwaitExchange,
    Finished,
}

pub struct SignInFlow {
    issuer: String,
    device_auth_id: String,
    user_code: String,
    started_unix: i64,
    interval: Duration,
    deadline: Instant,
    expect_email: Option<String>,
    state: State,
    outcome: Option<Step>,
}

/// RFC 8628 § 3.5: "the interval MUST be increased by 5 seconds for this and all subsequent
/// requests".
const SLOW_DOWN: Duration = Duration::from_secs(5);

impl SignInFlow {
    /// From the pending item `signin_start` saved. Polls at once, then every `interval` until
    /// `wait` has passed (monotonic) or the code's 15 minutes are up (wall time).
    pub fn new(pending: &Value, issuer: &str, expect_email: Option<&str>, wait: Duration, now: Instant) -> Self {
        SignInFlow {
            issuer: issuer.to_string(),
            device_auth_id: pending["device_auth_id"].as_str().unwrap_or_default().to_string(),
            user_code: pending["user_code"].as_str().unwrap_or_default().to_string(),
            started_unix: pending["started_unix"].as_i64().unwrap_or(0),
            interval: Duration::from_secs(interval_of(pending)),
            deadline: now + wait,
            expect_email: expect_email.map(str::to_string),
            state: State::PollAt(now),
            outcome: None,
        }
    }

    pub fn expires_unix(&self) -> i64 {
        self.started_unix + CODE_LIFETIME_S
    }

    pub fn phase(&self) -> Phase {
        match self.state {
            State::PollAt(_) | State::AwaitPoll => Phase::Waiting { user_code: self.user_code.clone(), expires_unix: self.expires_unix() },
            State::Exchange { .. } | State::AwaitExchange => Phase::Exchanging,
            State::Finished => Phase::Done,
        }
    }

    fn finish(&mut self, step: Step) {
        self.state = State::Finished;
        self.outcome = Some(step);
    }

    fn fail(&mut self, next: Next, message: impl Into<String>, forget_pending: bool) {
        self.finish(Step::Fail { failure: fail(next, message), forget_pending });
    }

    pub fn next(&mut self, now_unix_ms: i64, now: Instant) -> Step {
        if matches!(self.state, State::PollAt(_) | State::AwaitPoll) && now_unix_ms / 1000 - self.started_unix > CODE_LIFETIME_S {
            self.fail(Next::StartAgain, "the sign-in code has expired (15 minutes): run `dictation signin start` again", true);
        }
        match std::mem::replace(&mut self.state, State::Finished) {
            State::PollAt(at) if now < at => {
                self.state = State::PollAt(at);
                Step::WaitUntil(at)
            }
            State::PollAt(_) => {
                self.state = State::AwaitPoll;
                Step::Poll { url: format!("{}/api/accounts/deviceauth/token", self.issuer), body: json!({"device_auth_id": self.device_auth_id, "user_code": self.user_code}).to_string() }
            }
            State::Exchange { code, verifier } => {
                self.state = State::AwaitExchange;
                let redirect = format!("{}/deviceauth/callback", self.issuer);
                let form = form_encode(&[("grant_type", "authorization_code"), ("client_id", CODEX_OAUTH_CLIENT_ID), ("code", &code), ("redirect_uri", &redirect), ("code_verifier", &verifier)]);
                Step::Exchange { url: format!("{}/oauth/token", self.issuer), form }
            }
            State::AwaitPoll | State::AwaitExchange => {
                // Asked again before the answer came: nothing to do but wait for it.
                self.fail(Next::TryAgain, "the sign-in flow was asked for its next step before the last answer", false);
                self.outcome.take().expect("just set")
            }
            State::Finished => self.outcome.take().unwrap_or_else(|| Step::Fail { failure: fail(Next::StartAgain, "this sign-in has finished"), forget_pending: false }),
        }
    }

    /// The answer to a `Poll`: approved, still pending (403, 404), told to slow down, or failed.
    pub fn polled(&mut self, answer: Result<(u16, Vec<u8>), String>, now: Instant) {
        let (status, bytes) = match answer {
            Ok(a) => a,
            Err(e) => return self.fail(Next::TryAgain, format!("could not reach the sign-in server: {e}"), false),
        };
        if (200..300).contains(&status) {
            let granted: Value = match serde_json::from_slice(&bytes) {
                Ok(v) => v,
                Err(e) => return self.fail(Next::TryAgain, format!("unreadable approval: {e}"), false),
            };
            let (Some(code), Some(verifier)) = (granted["authorization_code"].as_str(), granted["code_verifier"].as_str()) else {
                let missing = if granted["authorization_code"].is_string() { "code_verifier" } else { "authorization_code" };
                return self.fail(Next::TryAgain, format!("the approval has no {missing}"), false);
            };
            self.state = State::Exchange { code: code.to_string(), verifier: verifier.to_string() };
            return;
        }
        let error = serde_json::from_slice::<Value>(&bytes).ok().and_then(|v| v.get("error").map(|e| e.get("code").and_then(Value::as_str).or(e.as_str()).unwrap_or("").to_string())).unwrap_or_default();
        let slow_down = status == 429 || error == "slow_down";
        if slow_down {
            self.interval += SLOW_DOWN;
        } else if status != 403 && status != 404 {
            return self.fail(Next::TryAgain, format!("device sign-in failed: HTTP {status}"), false);
        }
        if now >= self.deadline {
            let expires = self.expires_unix();
            return self.finish(Step::Fail {
                failure: Failure {
                    next: Next::TryAgain,
                    message: format!("not approved yet; run `dictation signin finish` again (the code works until {})", rfc3339_utc(expires * 1000)),
                    json: Some(json!({"ok": false, "pending": true, "user_code": self.user_code, "expires_unix": expires})),
                },
                forget_pending: false,
            });
        }
        self.state = State::PollAt(now + self.interval);
    }

    /// The answer to the `Exchange`. Never retried: a lost answer may have consumed the code
    /// (Codex's own rule), so every failure here means start again.
    pub fn exchanged(&mut self, answer: Result<(u16, Vec<u8>), String>, now_unix_ms: i64) {
        match signed_in_from(answer, self.expect_email.as_deref(), now_unix_ms, "`dictation signin start`") {
            Ok((auth, email, plan)) => self.finish(Step::Save { auth, email, plan }),
            Err(failure) => self.finish(Step::Fail { failure, forget_pending: false }),
        }
    }
}

/// The token endpoint's answer to an authorization-code exchange (either sign-in method), as
/// the `auth.json` to save in Codex's layout, the email and the plan. Every failure means start
/// again (`restart` names the command): a lost answer may have consumed the code.
pub(crate) fn signed_in_from(answer: Result<(u16, Vec<u8>), String>, expect_email: Option<&str>, now_unix_ms: i64, restart: &str) -> Result<(Value, String, Option<String>), Failure> {
    let (status, bytes) = answer.map_err(|e| fail(Next::StartAgain, format!("token exchange did not complete ({e}): run {restart} again")))?;
    if !(200..300).contains(&status) {
        return Err(fail(Next::StartAgain, format!("token exchange refused: HTTP {status}; run {restart} again")));
    }
    let t: Value = serde_json::from_slice(&bytes).map_err(|e| fail(Next::StartAgain, format!("unreadable tokens: {e}")))?;
    let (Some(id_token), Some(access), Some(refresh)) = (t["id_token"].as_str(), t["access_token"].as_str(), t["refresh_token"].as_str()) else {
        return Err(fail(Next::StartAgain, "the token answer is missing id_token, access_token or refresh_token"));
    };
    let claims = jwt_claims(id_token).unwrap_or(Value::Null);
    let email = claims["email"].as_str().unwrap_or("").to_string();
    let auth_claims = &claims["https://api.openai.com/auth"];
    let plan = auth_claims["chatgpt_plan_type"].as_str().map(str::to_string);
    let account_id = auth_claims["chatgpt_account_id"].as_str().map(str::to_string);
    if let Some(want) = expect_email {
        if !email.eq_ignore_ascii_case(want) {
            return Err(fail(Next::StartAgain, format!("signed in as {email}, but this device should use {want}: nothing was saved; start again with the right account")));
        }
    }
    let auth = json!({
        "auth_mode": "chatgpt",
        "OPENAI_API_KEY": null,
        "tokens": {"id_token": id_token, "access_token": access, "refresh_token": refresh, "account_id": account_id},
        "last_refresh": rfc3339_utc(now_unix_ms),
    });
    Ok((auth, email, plan))
}

impl ChatGpt<'_> {
    /// Save a new sign-in, under the lock (fail closed: a refresh in another process cannot
    /// overwrite it with the old family's tokens). JSON {ok, email, plan, replaced}.
    pub(crate) fn save_signin(&self, auth: &Value, email: &str, plan: Option<&str>, restart: &str) -> Result<Value, Failure> {
        let replaced = matches!(self.store.read(Item::Auth), Ok(Some(_)));
        locked(self.store, || self.store.write(Item::Auth, &to_bytes(auth)))
            .and_then(|r| r)
            .map_err(|e| fail(Next::StartAgain, format!("{e}: nothing was saved; fix the sign-in folder, then run {restart} again")))?;
        (self.log)(&format!("[signin] signed in ({} plan), auth.json {}", plan.unwrap_or("unknown"), if replaced { "replaced" } else { "created" }));
        Ok(json!({"ok": true, "email": email, "plan": plan, "replaced": replaced}))
    }
}

#[cfg(test)]
mod tests {
    use super::super::testkit::*;
    use super::super::{store::SecretStore, ChatGpt};
    use super::*;
    use base64::Engine;

    fn id_token(email: &str) -> String {
        let claims = json!({"email": email, "https://api.openai.com/auth": {"chatgpt_plan_type": "plus", "chatgpt_account_id": "acc-1"}});
        format!("h.{}.s", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string()))
    }

    fn ok(v: Value) -> Result<(u16, Vec<u8>), String> {
        Ok((200, v.to_string().into_bytes()))
    }

    #[test]
    fn start_then_finish_saves_codex_layout() {
        let t = Account::empty();
        let fake = Fake::new(vec![
            ok(json!({"device_auth_id": "dev-1", "usercode": "ABCD-1234", "interval": "5"})),
            Ok((403, b"{}".to_vec())),
            ok(json!({"authorization_code": "code-1", "code_challenge": "c", "code_verifier": "ver-1"})),
            ok(json!({"id_token": id_token("Person@Example.com"), "access_token": "acc", "refresh_token": "ref"})),
        ]);
        let gpt = t.client(&fake);
        let s = gpt.signin_start().unwrap();
        assert_eq!(s["user_code"], "ABCD-1234");
        assert_eq!(s["verification_url"], "https://a/codex/device");
        let r = gpt.signin_finish(Some("person@example.com"), Duration::from_secs(60)).unwrap();
        assert_eq!(r["email"], "Person@Example.com");
        assert_eq!(r["plan"], "plus");
        assert_eq!(r["replaced"], false);
        assert_eq!(t.clock.slept(), Duration::from_secs(5), "one poll interval on the fake clock");
        let saved = t.saved_auth();
        assert_eq!(saved["tokens"]["refresh_token"], "ref");
        assert_eq!(saved["tokens"]["account_id"], "acc-1");
        assert_eq!(saved["auth_mode"], "chatgpt");
        assert_eq!(t.store.read(Item::PendingSignIn).unwrap(), None);
        assert!(t.store.locks.get() >= 1, "the save holds the store's lock");
        assert!(t.logged().iter().any(|l| l == "[signin] signed in (plus plan), auth.json created"));
        let seen = fake.seen.borrow();
        assert_eq!(seen[0].0, "https://a/api/accounts/deviceauth/usercode");
        assert_eq!(String::from_utf8_lossy(&seen[0].2), json!({"client_id": CODEX_OAUTH_CLIENT_ID}).to_string());
        assert_eq!(seen[1].0, "https://a/api/accounts/deviceauth/token");
        assert_eq!(seen[3].0, "https://a/oauth/token");
        let form = String::from_utf8_lossy(&seen[3].2).to_string();
        assert!(form.starts_with("grant_type=authorization_code&client_id=app_EMoamEEZ73f0CkXaXp7hrann&code=code-1&redirect_uri=https%3A%2F%2Fa%2Fdeviceauth%2Fcallback&code_verifier=ver-1"), "{form}");
        assert!(seen[3].1.iter().any(|(k, v)| k == "Content-Type" && v == "application/x-www-form-urlencoded"));
    }

    #[test]
    fn wrong_account_saves_nothing() {
        let t = Account::empty();
        let fake = Fake::new(vec![
            ok(json!({"device_auth_id": "d", "user_code": "C", "interval": 5})),
            ok(json!({"authorization_code": "x", "code_verifier": "v"})),
            ok(json!({"id_token": id_token("other@example.com"), "access_token": "a", "refresh_token": "r"})),
        ]);
        let gpt = t.client(&fake);
        gpt.signin_start().unwrap();
        let e = gpt.signin_finish(Some("person@example.com"), Duration::ZERO).unwrap_err();
        assert_eq!(e.next, Next::StartAgain);
        assert!(e.message.contains("other@example.com"));
        assert_eq!(t.store.read(Item::Auth).unwrap(), None);
    }

    #[test]
    fn not_yet_approved_keeps_the_code_for_another_finish() {
        let t = Account::empty();
        let fake = Fake::new(vec![ok(json!({"device_auth_id": "d", "user_code": "C", "interval": "5"})), Ok((403, vec![])), Ok((404, vec![]))]);
        let gpt = t.client(&fake);
        gpt.signin_start().unwrap();
        let e = gpt.signin_finish(None, Duration::from_secs(5)).unwrap_err();
        assert_eq!(e.next, Next::TryAgain);
        assert_eq!(e.json.unwrap()["pending"], true);
        assert!(t.store.read(Item::PendingSignIn).unwrap().is_some());
    }

    #[test]
    fn finish_without_start_or_after_expiry_needs_a_new_start() {
        let t = Account::empty();
        let fake = Fake::new(vec![]);
        let gpt = t.client(&fake);
        assert_eq!(gpt.signin_finish(None, Duration::ZERO).unwrap_err().next, Next::StartAgain);
        t.store.write(Item::PendingSignIn, json!({"device_auth_id": "d", "user_code": "C", "interval": 5, "started_unix": NOW_MS / 1000 - CODE_LIFETIME_S - 1}).to_string().as_bytes()).unwrap();
        assert_eq!(gpt.signin_finish(None, Duration::ZERO).unwrap_err().next, Next::StartAgain);
        assert_eq!(t.store.read(Item::PendingSignIn).unwrap(), None);
    }

    #[test]
    fn a_refused_exchange_means_start_again_and_the_code_is_gone() {
        let t = Account::signed_in(1, "old");
        let fake = Fake::new(vec![ok(json!({"device_auth_id": "d", "user_code": "C"})), ok(json!({"authorization_code": "x", "code_verifier": "v"})), Ok((400, b"{}".to_vec()))]);
        let gpt = t.client(&fake);
        gpt.signin_start().unwrap();
        let e = gpt.signin_finish(None, Duration::ZERO).unwrap_err();
        assert_eq!((e.next, e.message.as_str()), (Next::StartAgain, "token exchange refused: HTTP 400; run `dictation signin start` again"));
        assert_eq!(t.store.read(Item::PendingSignIn).unwrap(), None);
        assert_eq!(t.saved_auth()["tokens"]["refresh_token"], "old", "the old sign-in is untouched");
    }

    #[test]
    fn a_new_sign_in_replaces_the_old_one_in_a_file_store() {
        // The Windows store end to end: chatgpt/signin-pending.json, then chatgpt/auth.json.
        let d = TempDir::new();
        let store = crate::chatgpt::store::FileStore::new(d.0.join("chatgpt"));
        store.write(Item::Auth, b"{}").unwrap();
        let fake = Fake::new(vec![
            ok(json!({"device_auth_id": "d", "user_code": "C", "interval": 1})),
            ok(json!({"authorization_code": "x", "code_verifier": "v"})),
            ok(json!({"id_token": id_token("p@example.com"), "access_token": "a", "refresh_token": "r"})),
        ]);
        let (ep, clock) = (endpoints(), crate::time::FakeClock::at(NOW_MS));
        let gpt = ChatGpt { endpoints: &ep, http: &fake, store: &store, clock: &clock, user_agent: "inkwire-test", login_hint: HINT, log: &|_| {} };
        gpt.signin_start().unwrap();
        assert!(d.0.join("chatgpt/signin-pending.json").exists());
        assert_eq!(gpt.signin_finish(None, Duration::ZERO).unwrap()["replaced"], true);
        assert!(!d.0.join("chatgpt/signin-pending.json").exists());
        let saved: Value = serde_json::from_slice(&std::fs::read(d.0.join("chatgpt/auth.json")).unwrap()).unwrap();
        assert_eq!(saved["tokens"]["refresh_token"], "r");
    }

    #[test]
    fn polling_stops_at_the_monotonic_deadline_whatever_the_wall_clock_does() {
        let t = Account::empty();
        let fake = Fake::new(vec![ok(json!({"device_auth_id": "d", "user_code": "C", "interval": 5})), Ok((403, vec![])), Ok((403, vec![])), Ok((403, vec![]))]);
        let gpt = t.client(&fake);
        gpt.signin_start().unwrap();
        // The wall clock jumps back an hour (a time-zone or NTP fix); the 10 s deadline holds.
        t.clock.set_wall(NOW_MS - 3_600_000);
        let e = gpt.signin_finish(None, Duration::from_secs(10)).unwrap_err();
        assert_eq!(e.next, Next::TryAgain);
        assert_eq!(t.clock.slept(), Duration::from_secs(10));
        assert_eq!(fake.seen.borrow().len(), 4, "start, then polls at 0, 5 and 10 s");
    }

    #[test]
    fn without_the_lock_a_new_sign_in_is_not_saved() {
        let t = Account::empty();
        let fake = Fake::new(vec![
            ok(json!({"device_auth_id": "d", "user_code": "C"})),
            ok(json!({"authorization_code": "x", "code_verifier": "v"})),
            ok(json!({"id_token": id_token("p@example.com"), "access_token": "a", "refresh_token": "r"})),
        ]);
        let gpt = t.client(&fake);
        gpt.signin_start().unwrap();
        t.store.lock_fails.set(true);
        let e = gpt.signin_finish(None, Duration::ZERO).unwrap_err();
        assert_eq!(e.next, Next::StartAgain);
        assert!(e.message.contains("lock") && e.message.contains("nothing was saved"), "{}", e.message);
        assert_eq!(t.store.read(Item::Auth).unwrap(), None);
    }

    // ── The flow on its own: no HTTP, a fake clock ──

    fn pending(interval: u64, started_unix: i64) -> Value {
        json!({"device_auth_id": "d", "user_code": "ABCD-1234", "interval": interval, "started_unix": started_unix})
    }

    fn approval() -> Result<(u16, Vec<u8>), String> {
        Ok((200, json!({"authorization_code": "c", "code_verifier": "v"}).to_string().into_bytes()))
    }

    #[test]
    fn the_flow_polls_waits_exchanges_and_saves_and_says_where_it_is() {
        let t0 = Instant::now();
        let started = NOW_MS / 1000;
        let mut f = SignInFlow::new(&pending(5, started), "https://a", None, Duration::from_secs(60), t0);
        assert_eq!(f.phase(), Phase::Waiting { user_code: "ABCD-1234".into(), expires_unix: started + CODE_LIFETIME_S });
        assert!(matches!(f.next(NOW_MS, t0), Step::Poll { ref url, .. } if url == "https://a/api/accounts/deviceauth/token"));
        f.polled(Ok((403, vec![])), t0);
        assert!(matches!(f.next(NOW_MS, t0), Step::WaitUntil(at) if at == t0 + Duration::from_secs(5)));
        let t5 = t0 + Duration::from_secs(5);
        assert!(matches!(f.next(NOW_MS + 5000, t5), Step::Poll { .. }));
        f.polled(approval(), t5);
        assert_eq!(f.phase(), Phase::Exchanging);
        assert!(matches!(f.next(NOW_MS + 5000, t5), Step::Exchange { ref url, ref form } if url == "https://a/oauth/token" && form.contains("code=c") && form.contains("code_verifier=v")));
        let id = format!("h.{}.s", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json!({"email": "p@example.com"}).to_string()));
        f.exchanged(Ok((200, json!({"id_token": id, "access_token": "a", "refresh_token": "r"}).to_string().into_bytes())), NOW_MS + 6000);
        assert!(matches!(f.next(NOW_MS + 6000, t5), Step::Save { ref email, .. } if email == "p@example.com"));
        assert_eq!(f.phase(), Phase::Done);
        assert!(matches!(f.next(NOW_MS + 6000, t5), Step::Fail { .. }), "a finished flow never asks for the exchange again");
    }

    #[test]
    fn slow_down_adds_five_seconds_to_this_and_every_later_poll() {
        let t0 = Instant::now();
        let mut f = SignInFlow::new(&pending(5, NOW_MS / 1000), "https://a", None, Duration::from_secs(600), t0);
        f.next(NOW_MS, t0);
        f.polled(Ok((400, br#"{"error":"slow_down"}"#.to_vec())), t0);
        assert!(matches!(f.next(NOW_MS, t0), Step::WaitUntil(at) if at == t0 + Duration::from_secs(10)));
        let t10 = t0 + Duration::from_secs(10);
        f.next(NOW_MS + 10_000, t10);
        f.polled(Ok((403, vec![])), t10);
        assert!(matches!(f.next(NOW_MS + 10_000, t10), Step::WaitUntil(at) if at == t10 + Duration::from_secs(10)), "the longer interval stays");
        f.next(NOW_MS + 20_000, t10 + Duration::from_secs(10));
        f.polled(Ok((429, vec![])), t10 + Duration::from_secs(10));
        assert!(matches!(f.next(NOW_MS + 20_000, t10 + Duration::from_secs(10)), Step::WaitUntil(at) if at == t10 + Duration::from_secs(25)), "429 slows down too");
    }

    #[test]
    fn the_code_expiring_while_polling_ends_the_flow_and_forgets_the_code() {
        let t0 = Instant::now();
        let started = NOW_MS / 1000 - CODE_LIFETIME_S + 3;
        let mut f = SignInFlow::new(&pending(5, started), "https://a", None, Duration::from_secs(600), t0);
        f.next(NOW_MS, t0);
        f.polled(Ok((403, vec![])), t0);
        let t5 = t0 + Duration::from_secs(5);
        match f.next(NOW_MS + 5000, t5) {
            Step::Fail { failure, forget_pending } => {
                assert_eq!(failure.next, Next::StartAgain);
                assert!(failure.message.contains("expired"));
                assert!(forget_pending);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn network_trouble_and_malformed_answers_end_the_flow_with_their_words() {
        let t0 = Instant::now();
        for (answer, words, next) in [
            (Err("offline".to_string()), "could not reach the sign-in server: offline", Next::TryAgain),
            (Ok((200, b"not json".to_vec())), "unreadable approval", Next::TryAgain),
            (Ok((200, br#"{"authorization_code":"c"}"#.to_vec())), "the approval has no code_verifier", Next::TryAgain),
            (Ok((500, vec![])), "device sign-in failed: HTTP 500", Next::TryAgain),
        ] {
            let mut f = SignInFlow::new(&pending(5, NOW_MS / 1000), "https://a", None, Duration::from_secs(60), t0);
            f.next(NOW_MS, t0);
            f.polled(answer, t0);
            match f.next(NOW_MS, t0) {
                Step::Fail { failure, forget_pending } => {
                    assert!(failure.message.starts_with(words), "{}", failure.message);
                    assert_eq!(failure.next, next);
                    assert!(!forget_pending, "the code may still be good: keep it for another finish");
                }
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn a_lost_exchange_answer_means_start_again() {
        let t0 = Instant::now();
        let mut f = SignInFlow::new(&pending(5, NOW_MS / 1000), "https://a", Some("p@example.com"), Duration::from_secs(60), t0);
        f.next(NOW_MS, t0);
        f.polled(approval(), t0);
        f.next(NOW_MS, t0);
        f.exchanged(Err("timed out".into()), NOW_MS);
        assert!(matches!(f.next(NOW_MS, t0), Step::Fail { failure: Failure { next: Next::StartAgain, .. }, .. }));
    }
}
