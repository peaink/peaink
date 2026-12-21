//! Browser sign-in: OAuth for native apps through the loopback interface with PKCE (RFC 8252),
//! the owner's decision of 2026-11-28 (sign-in method study, PR #205, option 1). It is the
//! default for `dictation gpt-dictate login` and the setup window; the device code
//! ([`super::signin`]) stays for ssh and relayed sign-ins (`login --device`, `dictation signin
//! start|finish`, which `fleet.ts` uses).
//!
//! The request is Codex's own (`codex-rs/login/src/server.rs`, read 2026-11-28), because the
//! client id and its redirects are Codex's: `http://127.0.0.1:{port}/auth/callback` on the
//! registered port 1455, else the registered fallback 1457; the same scope and parameters.
//!
//! What it gets right (the study's § 4.1 list, which matches RFC 8252):
//! - the listener is bound before the browser opens, on the literal `127.0.0.1`, only on the
//!   two registered ports, and only the exact path counts. Both ports taken: a clear failure,
//!   and the process holding them is never touched (Codex sends it `/cancel`; we do not);
//! - a fresh random `state` (32 bytes) and PKCE verifier (64 bytes, S256) for every sign-in,
//!   from the shell's [`Entropy`];
//! - `state` matched exactly (allowing only the one suffix ChatGPT appends, as Codex does);
//!   one callback is accepted, and stray or forged requests are answered and ignored without
//!   ending the sign-in;
//! - each request is bounded in size and time, and so is the whole wait; the listener is
//!   closed on success, cancel or timeout (it is dropped before the code is exchanged);
//! - on Windows the listener is bound with `SO_EXCLUSIVEADDRUSE` (the shell's [`Loopback`]);
//! - nothing secret is logged: not the code, the tokens, the verifier, the state or the URL.
//!
//! [`BrowserSignIn`] is the pure part (decision 5.1): it builds the URL, judges each request
//! from its raw bytes and builds the exchange form; [`ChatGpt::signin_browser`] drives it with
//! the shell's ports. PKCE stops a stolen code being redeemed; it does not prove which local
//! program is listening, and nothing protects a machine that is already compromised.

use super::signin::{fail, signed_in_from, Failure, Next};
use super::{form_encode, ChatGpt, CODEX_OAUTH_CLIENT_ID};
use base64::Engine;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::time::Duration;

/// Codex's registered callback port, then its registered fallback.
pub const PORTS: [u16; 2] = [1455, 1457];
pub const CALLBACK_PATH: &str = "/auth/callback";
/// Codex's scope and extra parameters (`build_authorize_url`), so the request is the one the
/// client is registered for.
const SCOPE: &str = "openid profile email offline_access api.connectors.read api.connectors.invoke";
const ORIGINATOR: &str = "codex_cli_rs";
/// "ChatGPT may append onboarding metadata to the otherwise exact callback state" (Codex).
const STATE_SUFFIX: &str = ".onboarding_entrypoint=life_sciences";
/// A request head larger than this is refused (the browser's callback is well under 4 KB).
pub const MAX_REQUEST: usize = 8 * 1024;
/// How long one connection may take to send its request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// How often the driver looks for a connection while it waits.
const ACCEPT_POLL: Duration = Duration::from_millis(50);
const RESTART: &str = "`dictation gpt-dictate login`";

/// Random bytes from the operating system: `/dev/urandom` on Unix ([`DevUrandom`]),
/// `BCryptGenRandom` on Windows (the Windows adapters).
pub trait Entropy {
    fn fill(&self, buf: &mut [u8]) -> Result<(), String>;
}

/// The loopback listener on `127.0.0.1:port`. [`StdLoopback`] on Unix; on Windows the adapter
/// binds with `SO_EXCLUSIVEADDRUSE`, so no other program can bind the same port beside it.
pub trait Loopback {
    fn bind(&self, port: u16) -> std::io::Result<TcpListener>;
}

/// Opens the sign-in page in the person's default browser: `ShellExecuteW` on Windows; `open`
/// on the Mac and the OpenURI portal or `xdg-open` on Linux, in those shells.
pub trait OpenUrl {
    fn open(&self, url: &str) -> Result<(), String>;
}

/// The shell's three ports for a browser sign-in.
pub struct BrowserPorts<'a> {
    pub loopback: &'a dyn Loopback,
    pub open: &'a dyn OpenUrl,
    pub entropy: &'a dyn Entropy,
}

pub struct StdLoopback;

impl Loopback for StdLoopback {
    fn bind(&self, port: u16) -> std::io::Result<TcpListener> {
        TcpListener::bind((Ipv4Addr::LOCALHOST, port))
    }
}

#[cfg(unix)]
pub struct DevUrandom;

#[cfg(unix)]
impl Entropy for DevUrandom {
    fn fill(&self, buf: &mut [u8]) -> Result<(), String> {
        std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(buf)).map_err(|e| format!("/dev/urandom: {e}"))
    }
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// What one request to the listener meant.
#[derive(Debug, PartialEq, Eq)]
pub enum Callback {
    /// Not the callback, or not ours (another path, a wrong `state`, too large): answered and
    /// ignored; the sign-in goes on waiting.
    Ignored(&'static str),
    /// The callback with our `state` and a code.
    Approved,
    /// The callback with our `state` and an error from the sign-in server.
    Refused(String),
}

/// The name the browser's answer page calls the app: the person's display name (plan § 3), set by
/// the shell before a sign-in; the default name until then.
static APP_NAME: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Sets the display name the sign-in's browser page shows.
pub fn set_app_name(name: &str) {
    *APP_NAME.lock().unwrap_or_else(|e| e.into_inner()) = Some(name.to_string());
}

fn app_name() -> String {
    let name = APP_NAME.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_else(|| crate::display_name::DEFAULT.to_string());
    // The page is HTML: a display name is plain text.
    name.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// The pure half of a browser sign-in: no sockets, no clock, no randomness of its own.
pub struct BrowserSignIn {
    issuer: String,
    port: u16,
    state: String,
    verifier: String,
    code: Option<String>,
}

impl BrowserSignIn {
    /// `random` is 96 fresh bytes: 32 for `state`, 64 for the PKCE verifier. `port` is the one
    /// the shell bound.
    pub fn new(issuer: &str, port: u16, random: &[u8; 96]) -> Self {
        BrowserSignIn { issuer: issuer.to_string(), port, state: b64(&random[..32]), verifier: b64(&random[32..]), code: None }
    }

    pub fn redirect_uri(&self) -> String {
        format!("http://127.0.0.1:{}{CALLBACK_PATH}", self.port)
    }

    /// The sign-in page: Codex's authorize request with our state and S256 challenge.
    pub fn authorize_url(&self) -> String {
        let challenge = b64(&Sha256::digest(self.verifier.as_bytes()));
        let redirect = self.redirect_uri();
        let query = form_encode(&[
            ("response_type", "code"),
            ("client_id", CODEX_OAUTH_CLIENT_ID),
            ("redirect_uri", &redirect),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("state", &self.state),
            ("scope", SCOPE),
            ("id_token_add_organizations", "true"),
            ("codex_cli_simplified_flow", "true"),
            ("originator", ORIGINATOR),
        ]);
        format!("{}/oauth/authorize?{query}", self.issuer)
    }

    /// Judge one request from its raw head, and give the bytes to answer it with. Only the
    /// first approved callback counts. The page names the app by its display name ([`set_app_name`]).
    pub fn handle_request(&mut self, head: &[u8]) -> (Callback, Vec<u8>) {
        let app = app_name();
        let page = |status: &str, text: &str| format!("HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n<!doctype html><meta charset=utf-8><title>{app}</title><p>{text}</p>").into_bytes();
        if head.len() > MAX_REQUEST || !head.ends_with(b"\r\n\r\n") {
            return (Callback::Ignored("an incomplete or oversized request"), page("400 Bad Request", "Bad request."));
        }
        let line = String::from_utf8_lossy(head.split(|&b| b == b'\r').next().unwrap_or_default()).into_owned();
        let mut parts = line.split(' ');
        let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        if method != "GET" || path != CALLBACK_PATH || self.code.is_some() {
            return (Callback::Ignored("a request that is not the callback"), page("404 Not Found", "Not found."));
        }
        let param = |name: &str| query.split('&').filter_map(|kv| kv.split_once('=')).find(|(k, _)| *k == name).and_then(|(_, v)| percent_decode(v));
        let state = param("state").unwrap_or_default();
        if state.strip_suffix(STATE_SUFFIX).unwrap_or(&state) != self.state {
            return (Callback::Ignored("a callback with the wrong state"), page("400 Bad Request", &format!("This sign-in link is not the one {app} is waiting for.")));
        }
        if let Some(error) = param("error") {
            // The description comes through the browser: keep it short and plain.
            let description: String = param("error_description").unwrap_or_default().chars().filter(|c| !c.is_control()).take(200).collect();
            let message = if description.is_empty() { format!("the sign-in was refused ({error})") } else { format!("the sign-in was refused ({error}: {description})") };
            return (Callback::Refused(message), page("200 OK", &format!("{app}'s sign-in did not complete. You can close this tab and look at the terminal.")));
        }
        match param("code").filter(|c| !c.is_empty()) {
            Some(code) => {
                self.code = Some(code);
                (Callback::Approved, page("200 OK", &format!("Signed in to ChatGPT for {app}. You can close this tab.")))
            }
            None => (Callback::Refused("the callback carried no code".into()), page("200 OK", &format!("{app}'s sign-in did not complete. You can close this tab."))),
        }
    }

    /// The form that exchanges the approved code for tokens (spends it: sent once).
    pub fn exchange_form(&self) -> Option<String> {
        let code = self.code.as_deref()?;
        let redirect = self.redirect_uri();
        Some(form_encode(&[("grant_type", "authorization_code"), ("client_id", CODEX_OAUTH_CLIENT_ID), ("code", code), ("redirect_uri", &redirect), ("code_verifier", &self.verifier)]))
    }
}

/// `%XX` and `+` decoded; None for a broken escape or text that is not UTF-8.
fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// Read one request head: up to the blank line, at most MAX_REQUEST + 1 bytes.
fn read_head(stream: &mut std::net::TcpStream) -> Vec<u8> {
    let mut head = Vec::new();
    let mut buf = [0u8; 1024];
    while head.len() <= MAX_REQUEST && !head.ends_with(b"\r\n\r\n") {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => head.extend_from_slice(&buf[..n]),
        }
    }
    head
}

impl ChatGpt<'_> {
    /// Sign in through the browser: bind 127.0.0.1:1455 (else 1457), show and open the sign-in
    /// page, wait up to `wait` for the one callback, close the listener, exchange the code and
    /// save under the lock. `show` receives the URL so the person can open it by hand (in a
    /// particular browser profile, say). JSON {ok, email, plan, replaced}.
    pub fn signin_browser(&self, ports: &BrowserPorts, expect_email: Option<&str>, wait: Duration, show: &dyn Fn(&str)) -> Result<Value, Failure> {
        self.no_sign_in_in_proxy_mode().map_err(|e| fail(Next::StartAgain, e.message))?;
        // 1. Bind first, before anything opens.
        let mut bound = None;
        for port in PORTS {
            match ports.loopback.bind(port) {
                Ok(listener) => {
                    bound = Some((port, listener));
                    break;
                }
                // Busy (Windows reports a port held exclusively as access denied): try the next.
                Err(e) if matches!(e.kind(), std::io::ErrorKind::AddrInUse | std::io::ErrorKind::PermissionDenied) => continue,
                Err(e) => return Err(fail(Next::TryAgain, format!("could not listen on 127.0.0.1:{port}: {e}"))),
            }
        }
        let Some((port, listener)) = bound else {
            return Err(fail(Next::TryAgain, "127.0.0.1:1455 and 127.0.0.1:1457 are both in use (a `codex login` waiting for its browser holds them): finish or close it and try again, or sign in with `--device`; nothing was sent to the program holding them"));
        };
        listener.set_nonblocking(true).map_err(|e| fail(Next::TryAgain, format!("could not listen on 127.0.0.1:{port}: {e}")))?;
        let mut random = [0u8; 96];
        ports.entropy.fill(&mut random).map_err(|e| fail(Next::TryAgain, format!("no random numbers for the sign-in: {e}")))?;
        let mut flow = BrowserSignIn::new(&self.endpoints.auth_issuer, port, &random);
        random.fill(0);

        // 2. Show and open the page.
        let url = flow.authorize_url();
        show(&url);
        if let Err(e) = ports.open.open(&url) {
            (self.log)(&format!("[signin] the browser did not open ({e}): the page has to be opened by hand"));
        }
        (self.log)(&format!("[signin] browser sign-in: waiting on 127.0.0.1:{port} for up to {} s", wait.as_secs()));

        // 3. Wait for the one callback, bounded in time; every other request is ignored.
        let deadline = self.clock.monotonic() + wait;
        let refused = loop {
            if self.clock.monotonic() >= deadline {
                return Err(fail(Next::TryAgain, format!("no sign-in came back within {} s; run {RESTART} again", wait.as_secs())));
            }
            let mut stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    self.clock.sleep(ACCEPT_POLL);
                    continue;
                }
                Err(e) => return Err(fail(Next::TryAgain, format!("the sign-in listener failed: {e}"))),
            };
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(REQUEST_TIMEOUT));
            let _ = stream.set_write_timeout(Some(REQUEST_TIMEOUT));
            let head = read_head(&mut stream);
            let (verdict, reply) = flow.handle_request(&head);
            let _ = stream.write_all(&reply);
            drop(stream);
            match verdict {
                Callback::Ignored(what) => (self.log)(&format!("[signin] ignored {what}")),
                Callback::Approved => break None,
                Callback::Refused(message) => break Some(message),
            }
        };
        // 4. Close the listener before anything else.
        drop(listener);
        if let Some(message) = refused {
            return Err(fail(Next::StartAgain, format!("{message}; run {RESTART} again")));
        }

        // 5. Exchange the code (once) and save.
        let form = flow.exchange_form().expect("an approved callback carries a code");
        let headers = vec![("Content-Type", "application/x-www-form-urlencoded".to_string()), ("User-Agent", self.user_agent.to_string())];
        let answer = self.http.post(&format!("{}/oauth/token", self.endpoints.auth_issuer), &headers, super::Body::Bytes(form.as_bytes()), 30);
        let (auth, email, plan) = signed_in_from(answer, expect_email, self.clock.now_unix_ms(), RESTART)?;
        self.save_signin(&auth, &email, plan.as_deref(), RESTART)
    }
}

#[cfg(test)]
mod tests {
    use super::super::store::{Item, SecretStore};
    use super::super::testkit::*;
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    fn flow() -> BrowserSignIn {
        BrowserSignIn::new("https://a", 1455, &[7u8; 96])
    }

    fn get(target: &str) -> Vec<u8> {
        format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1:1455\r\n\r\n").into_bytes()
    }

    fn query_param(url: &str, name: &str) -> String {
        let q = url.split_once('?').unwrap().1;
        percent_decode(q.split('&').find_map(|kv| kv.strip_prefix(&format!("{name}="))).unwrap()).unwrap()
    }

    #[test]
    fn the_authorize_url_is_codexs_request_with_s256() {
        let f = flow();
        let url = f.authorize_url();
        assert!(url.starts_with("https://a/oauth/authorize?response_type=code&client_id=app_EMoamEEZ73f0CkXaXp7hrann&redirect_uri=http%3A%2F%2F127.0.0.1%3A1455%2Fauth%2Fcallback&"), "{url}");
        assert_eq!(query_param(&url, "code_challenge_method"), "S256");
        assert_eq!(query_param(&url, "code_challenge"), b64(&Sha256::digest(b64(&[7u8; 64]).as_bytes())));
        assert_eq!(query_param(&url, "state"), b64(&[7u8; 32]));
        assert_eq!(query_param(&url, "scope"), SCOPE);
        assert_eq!(query_param(&url, "originator"), "codex_cli_rs");
        assert!(!url.contains("localhost"), "the literal 127.0.0.1, never localhost");
        // Fresh randomness, a fresh state and verifier.
        let other = BrowserSignIn::new("https://a", 1457, &[9u8; 96]);
        assert_ne!(query_param(&other.authorize_url(), "state"), query_param(&url, "state"));
        assert!(other.redirect_uri().ends_with(":1457/auth/callback"));
    }

    #[test]
    fn only_the_exact_path_with_our_state_counts_and_only_once() {
        let mut f = flow();
        let state = b64(&[7u8; 32]);
        assert_eq!(f.handle_request(&get("/favicon.ico")).0, Callback::Ignored("a request that is not the callback"));
        assert_eq!(f.handle_request(&get("/auth/callback/../x?code=c")).0, Callback::Ignored("a request that is not the callback"));
        assert_eq!(f.handle_request(&get(&format!("/auth/callback?code=c&state={state}x"))).0, Callback::Ignored("a callback with the wrong state"));
        assert_eq!(f.handle_request(&get("/auth/callback?code=c")).0, Callback::Ignored("a callback with the wrong state"));
        let (verdict, reply) = f.handle_request(&get(&format!("/auth/callback?code=the%2Bcode&state={state}{STATE_SUFFIX}")));
        assert_eq!(verdict, Callback::Approved, "ChatGPT's onboarding suffix is allowed, as in Codex");
        assert!(String::from_utf8_lossy(&reply).starts_with("HTTP/1.1 200 OK"));
        assert!(f.exchange_form().unwrap().contains("code=the%2Bcode&"));
        assert_eq!(f.handle_request(&get(&format!("/auth/callback?code=second&state={state}"))).0, Callback::Ignored("a request that is not the callback"), "one callback");
        assert!(f.exchange_form().unwrap().contains("code=the%2Bcode&"));
    }

    #[test]
    fn oversized_or_unfinished_requests_and_refusals() {
        let mut f = flow();
        let big = format!("GET /auth/callback?code={} HTTP/1.1\r\n\r\n", "x".repeat(MAX_REQUEST));
        assert_eq!(f.handle_request(big.as_bytes()).0, Callback::Ignored("an incomplete or oversized request"));
        assert_eq!(f.handle_request(b"GET /auth/callback HTTP/1.1\r\n").0, Callback::Ignored("an incomplete or oversized request"));
        let state = b64(&[7u8; 32]);
        let (v, _) = f.handle_request(&get(&format!("/auth/callback?error=access_denied&error_description=no%0Athanks&state={state}")));
        assert_eq!(v, Callback::Refused("the sign-in was refused (access_denied: nothanks)".into()));
    }

    // ── The driver, on real loopback sockets ──

    /// Binds an ephemeral port in place of each registered one (so tests never take 1455),
    /// or refuses ports listed as busy; records every call.
    #[derive(Default)]
    struct TestLoopback {
        busy: Vec<u16>,
        events: Arc<Mutex<Vec<String>>>,
        actual: Arc<Mutex<HashMap<u16, u16>>>,
    }
    impl Loopback for TestLoopback {
        fn bind(&self, port: u16) -> std::io::Result<TcpListener> {
            self.events.lock().unwrap().push(format!("bind {port}"));
            if self.busy.contains(&port) {
                return Err(std::io::Error::from(std::io::ErrorKind::AddrInUse));
            }
            let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
            self.actual.lock().unwrap().insert(port, l.local_addr()?.port());
            Ok(l)
        }
    }

    /// A browser: sends a stray request, a forged callback, then the real one.
    struct TestBrowser {
        events: Arc<Mutex<Vec<String>>>,
        actual: Arc<Mutex<HashMap<u16, u16>>>,
        answer: fn(&str) -> String,
    }
    impl OpenUrl for TestBrowser {
        fn open(&self, url: &str) -> Result<(), String> {
            self.events.lock().unwrap().push("open".into());
            let state = query_param(url, "state");
            let redirect = query_param(url, "redirect_uri");
            let registered: u16 = redirect.trim_start_matches("http://127.0.0.1:").trim_end_matches(CALLBACK_PATH).parse().unwrap();
            let port = self.actual.lock().unwrap()[&registered];
            let targets = ["/favicon.ico".to_string(), "/auth/callback?code=forged&state=not-ours".to_string(), (self.answer)(&state)];
            std::thread::spawn(move || {
                for t in targets {
                    let mut s = std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
                    s.write_all(format!("GET {t} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").as_bytes()).unwrap();
                    let mut reply = String::new();
                    let _ = s.read_to_string(&mut reply);
                }
            });
            Ok(())
        }
    }

    struct Fixed;
    impl Entropy for Fixed {
        fn fill(&self, buf: &mut [u8]) -> Result<(), String> {
            buf.iter_mut().enumerate().for_each(|(i, b)| *b = i as u8);
            Ok(())
        }
    }

    fn id_token(email: &str) -> String {
        format!("h.{}.s", b64(json!({"email": email, "https://api.openai.com/auth": {"chatgpt_plan_type": "plus"}}).to_string().as_bytes()))
    }

    fn run(busy: Vec<u16>, answer: fn(&str) -> String, token_reply: Vec<Result<(u16, Vec<u8>), String>>) -> (Result<Value, Failure>, Vec<String>, Account, Vec<(String, Vec<(String, String)>, Vec<u8>)>, Vec<String>) {
        let t = Account::empty();
        let events = Arc::new(Mutex::new(Vec::new()));
        let actual = Arc::new(Mutex::new(HashMap::new()));
        let loopback = TestLoopback { busy, events: events.clone(), actual: actual.clone() };
        let browser = TestBrowser { events: events.clone(), actual, answer };
        let fake = Fake::new(token_reply);
        let shown = RefCell::new(Vec::new());
        let ep = endpoints();
        let clock = crate::time::SystemClock;
        let gpt = ChatGpt { endpoints: &ep, http: &fake, store: &t.store, clock: &clock, user_agent: "inkwire-test", login_hint: HINT, log: &|_| {} };
        let r = gpt.signin_browser(&BrowserPorts { loopback: &loopback, open: &browser, entropy: &Fixed }, Some("p@example.com"), Duration::from_secs(10), &|u| shown.borrow_mut().push(u.to_string()));
        let ev = events.lock().unwrap().clone();
        let seen = fake.seen.borrow().clone();
        (r, ev, t, seen, shown.into_inner())
    }

    fn good(state: &str) -> String {
        format!("/auth/callback?code=real-code&state={state}")
    }

    #[test]
    fn a_browser_sign_in_binds_first_ignores_strays_and_saves() {
        let tokens = Ok((200, json!({"id_token": id_token("P@example.com"), "access_token": "a", "refresh_token": "r"}).to_string().into_bytes()));
        let (r, events, t, seen, shown) = run(vec![], good, vec![tokens]);
        let r = r.unwrap();
        assert_eq!((r["email"].as_str(), r["plan"].as_str()), (Some("P@example.com"), Some("plus")));
        assert_eq!(events, vec!["bind 1455", "open"], "bound before the browser opened");
        assert_eq!(shown.len(), 1);
        assert_eq!(seen.len(), 1, "one exchange, after the stray and the forged requests were ignored");
        assert_eq!(seen[0].0, "https://a/oauth/token");
        let form = String::from_utf8_lossy(&seen[0].2).to_string();
        assert!(form.contains("code=real-code") && form.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A1455%2Fauth%2Fcallback") && form.contains("code_verifier="), "{form}");
        let saved: Value = serde_json::from_slice(&t.store.read(Item::Auth).unwrap().unwrap()).unwrap();
        assert_eq!(saved["tokens"]["refresh_token"], "r");
    }

    #[test]
    fn a_busy_1455_falls_back_to_1457_and_both_busy_fails_without_touching_them() {
        let tokens = Ok((200, json!({"id_token": id_token("p@example.com"), "access_token": "a", "refresh_token": "r"}).to_string().into_bytes()));
        let (r, events, _, seen, _) = run(vec![1455], good, vec![tokens]);
        assert!(r.is_ok());
        assert_eq!(events, vec!["bind 1455", "bind 1457", "open"]);
        assert!(String::from_utf8_lossy(&seen[0].2).contains("127.0.0.1%3A1457"), "the redirect names the port bound");
        let (r, events, _, seen, shown) = run(vec![1455, 1457], good, vec![]);
        let e = r.unwrap_err();
        assert_eq!(e.next, Next::TryAgain);
        assert!(e.message.contains("both in use") && e.message.contains("--device"), "{}", e.message);
        assert_eq!(events, vec!["bind 1455", "bind 1457"], "no browser, nothing sent");
        assert!(seen.is_empty() && shown.is_empty());
    }

    #[test]
    fn a_refused_sign_in_and_the_wrong_account_save_nothing() {
        let (r, _, t, seen, _) = run(vec![], |s| format!("/auth/callback?error=access_denied&state={s}"), vec![]);
        assert_eq!(r.unwrap_err().next, Next::StartAgain);
        assert!(seen.is_empty(), "no exchange");
        assert_eq!(t.store.read(Item::Auth).unwrap(), None);
        let tokens = Ok((200, json!({"id_token": id_token("other@example.com"), "access_token": "a", "refresh_token": "r"}).to_string().into_bytes()));
        let (r, _, t, _, _) = run(vec![], good, vec![tokens]);
        assert!(r.unwrap_err().message.contains("other@example.com"));
        assert_eq!(t.store.read(Item::Auth).unwrap(), None);
    }

    #[test]
    fn nobody_signing_in_times_out_and_closes_the_listener() {
        struct Silent;
        impl OpenUrl for Silent {
            fn open(&self, _: &str) -> Result<(), String> {
                Err("no browser (test)".into())
            }
        }
        let t = Account::empty();
        let loopback = TestLoopback::default();
        let fake = Fake::new(vec![]);
        let gpt = t.client(&fake);
        let e = gpt.signin_browser(&BrowserPorts { loopback: &loopback, open: &Silent, entropy: &Fixed }, None, Duration::from_secs(2), &|_| {}).unwrap_err();
        assert!(e.message.starts_with("no sign-in came back within 2 s"), "{}", e.message);
        assert!(t.clock.slept() >= Duration::from_secs(2), "the fake clock bounds the wait");
        assert!(t.logged().iter().any(|l| l.contains("the browser did not open")));
        let port = loopback.actual.lock().unwrap()[&1455];
        assert!(std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err(), "the listener is closed");
        assert!(!t.logged().iter().any(|l| l.contains("state=") || l.contains("code_challenge")), "no URL in the log");
    }
}
