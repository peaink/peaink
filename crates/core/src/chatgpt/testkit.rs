//! Test doubles for [`super`]: a scripted HTTP server, a temporary folder, and an in-memory
//! secret store (standing for a store that is not a file: the Secret Service, the Keychain).

use super::store::{Item, SecretStore, StoreError};
use super::{to_bytes, Body, ChatGpt, Endpoints, Http};
use base64::Engine;
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

pub const HINT: &str = "sign in again (test hint)";
/// The tests' wall time (2027-01-15), so no test depends on today's date.
pub const NOW_MS: i64 = 1_800_000_000_000;

/// An Http that answers from a script and records every request.
pub struct Fake {
    replies: RefCell<Vec<Result<(u16, Vec<u8>), String>>>,
    pub seen: RefCell<Vec<(String, Vec<(String, String)>, Vec<u8>)>>,
}

impl Fake {
    pub fn new(mut r: Vec<Result<(u16, Vec<u8>), String>>) -> Self {
        r.reverse();
        Fake { replies: RefCell::new(r), seen: RefCell::new(vec![]) }
    }
}

impl Http for Fake {
    fn post(&self, url: &str, headers: &[(&str, String)], body: Body, _t: u64) -> Result<(u16, Vec<u8>), String> {
        let bytes = match body {
            Body::Bytes(b) => b.to_vec(),
            Body::Stream { header, file, trailer } => [header, &std::fs::read(file).unwrap(), trailer].concat(),
        };
        self.seen.borrow_mut().push((url.into(), headers.iter().map(|(k, v)| (k.to_string(), v.clone())).collect(), bytes));
        self.replies.borrow_mut().pop().expect("unexpected request")
    }
    fn get(&self, url: &str, headers: &[(&str, String)], _t: u64) -> Result<(u16, Vec<u8>), String> {
        self.seen.borrow_mut().push((url.into(), headers.iter().map(|(k, v)| (k.to_string(), v.clone())).collect(), vec![]));
        self.replies.borrow_mut().pop().expect("unexpected request")
    }
}

/// A fresh temporary folder, removed on drop.
pub struct TempDir(pub std::path::PathBuf);

impl TempDir {
    pub fn new() -> Self {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let p = std::env::temp_dir().join(format!("inkwire-core-test-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
        std::fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A store with no files at all; `fail_writes` makes every write fail, `lock_fails` the lock.
#[derive(Default)]
pub struct MemoryStore {
    items: RefCell<HashMap<&'static str, Vec<u8>>>,
    pub fail_writes: Cell<bool>,
    pub lock_fails: Cell<bool>,
    pub locks: Cell<u32>,
}

fn key(item: Item) -> &'static str {
    match item {
        Item::Auth => "auth",
        Item::PendingSignIn => "pending",
    }
}

impl SecretStore for MemoryStore {
    fn read(&self, item: Item) -> Result<Option<Vec<u8>>, StoreError> {
        Ok(self.items.borrow().get(key(item)).cloned())
    }
    fn write(&self, item: Item, bytes: &[u8]) -> Result<(), StoreError> {
        if self.fail_writes.get() {
            return Err(StoreError::Write("the store refused the write".into()));
        }
        self.items.borrow_mut().insert(key(item), bytes.to_vec());
        Ok(())
    }
    fn remove(&self, item: Item) -> Result<(), StoreError> {
        self.items.borrow_mut().remove(key(item));
        Ok(())
    }
    fn with_lock(&self, f: &mut dyn FnMut()) -> Result<(), StoreError> {
        if self.lock_fails.get() {
            return Err(StoreError::Lock("memory lock refused (test)".into()));
        }
        self.locks.set(self.locks.get() + 1);
        f();
        Ok(())
    }
    fn location(&self, item: Item) -> String {
        format!("memory:{}", key(item))
    }
}

pub fn jwt_with_exp(exp: i64) -> String {
    format!("h.{}.s", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(format!("{{\"exp\":{exp}}}")))
}

pub fn auth_doc(access_exp: i64, refresh: &str) -> Value {
    json!({"OPENAI_API_KEY": null, "tokens": {"access_token": jwt_with_exp(access_exp), "refresh_token": refresh, "id_token": "i", "account_id": "a"}, "last_refresh": "x"})
}

pub fn endpoints() -> Endpoints {
    Endpoints { transcribe_url: "https://t/transcribe".into(), refresh_url: "https://a/oauth/token".into(), auth_issuer: "https://a".into(), proxy: super::proxy::Proxy::Off }
}

/// One device's account in a test: an in-memory store, the test endpoints, a log that
/// keeps its lines, and a temporary folder for recordings.
pub struct Account {
    pub store: MemoryStore,
    pub endpoints: Endpoints,
    pub clock: crate::time::FakeClock,
    pub dir: TempDir,
    log: std::rc::Rc<RefCell<Vec<String>>>,
    sink: Box<dyn Fn(&str)>,
}

impl Account {
    pub fn empty() -> Self {
        let log = std::rc::Rc::new(RefCell::new(Vec::new()));
        let keep = log.clone();
        let sink = Box::new(move |line: &str| keep.borrow_mut().push(line.to_string()));
        Account { store: MemoryStore::default(), endpoints: endpoints(), clock: crate::time::FakeClock::at(NOW_MS), dir: TempDir::new(), log, sink }
    }

    pub fn signed_in(access_exp: i64, refresh: &str) -> Self {
        let a = Account::empty();
        a.store.write(Item::Auth, &to_bytes(&auth_doc(access_exp, refresh))).unwrap();
        a
    }

    pub fn client<'a>(&'a self, http: &'a dyn Http) -> ChatGpt<'a> {
        ChatGpt { endpoints: &self.endpoints, http, store: &self.store, clock: &self.clock, user_agent: "inkwire-test", login_hint: HINT, log: &*self.sink }
    }

    /// What a shell does: measure the WAV, then transcribe through the shared rules.
    pub fn transcribe(&self, http: &dyn Http, wav: &std::path::Path) -> Result<String, crate::transcriber::Error> {
        let levels = crate::audio::wav_file_levels(wav).ok();
        let upload = crate::transcriber::Upload { file: wav, bytes: std::fs::metadata(wav).unwrap().len(), levels: levels.as_ref() };
        crate::transcriber::transcribe(&self.client(http), &upload)
    }

    pub fn saved_auth(&self) -> Value {
        serde_json::from_slice(&self.store.read(Item::Auth).unwrap().expect("signed in")).unwrap()
    }

    pub fn logged(&self) -> Vec<String> {
        self.log.borrow().clone()
    }
}
