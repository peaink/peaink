//! Where a device keeps its ChatGPT sign-in: the one platform seam of [`super`] besides HTTP.
//!
//! The store holds opaque bytes (UTF-8 JSON written by this crate) in two items, so any
//! secret store can hold them: the files below (Windows today, a `chatgpt` folder in the
//! app's state folder under `%LOCALAPPDATA%`), the Secret Service on Linux (`oo7`, PR #197's daemon), or the macOS
//! Keychain. Each shell picks one and passes it in; this crate never chooses a platform's
//! store itself.
//!
//! `with_lock` serialises every read-refresh-write across processes: each refresh rotates
//! the refresh token, so two refreshes of one token family racing would sign the device
//! out (`refresh_token_reused`). It fails closed (owner's decision 5.5, 2026-11-28): when the
//! lock cannot be taken, `with_lock` returns an error and never runs the closure, so nothing
//! refreshes or saves without it. A store that is not a file still needs a lock that every
//! process on the device sees; [`file_lock`] is one any store can use.

use std::path::{Path, PathBuf};

/// The two things a sign-in keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Item {
    /// The tokens, in Codex's `auth.json` layout (`tokens.access_token`, `refresh_token`,
    /// `id_token`, `account_id`; `last_refresh`).
    Auth,
    /// A device-code sign-in between `start` and `finish` (ids and the user code, no token).
    PendingSignIn,
}

/// What went wrong in a store, so a shell can say which (a locked keyring, a refused file,
/// a full disk) and the core can tell a store problem from a missing sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    /// The cross-process lock could not be taken: nothing ran.
    Lock(String),
    /// The item exists but could not be read (or decrypted).
    Read(String),
    /// The item could not be written or removed.
    Write(String),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreError::Lock(m) => write!(f, "the sign-in lock cannot be taken: {m}"),
            StoreError::Read(m) => write!(f, "the sign-in cannot be read: {m}"),
            StoreError::Write(m) => write!(f, "the sign-in cannot be saved: {m}"),
        }
    }
}

pub trait SecretStore {
    /// Ok(None) when the item does not exist; Err when it exists but cannot be read.
    fn read(&self, item: Item) -> Result<Option<Vec<u8>>, StoreError>;
    /// Replace the item as one step: a reader sees the old bytes or the new, never a mix.
    fn write(&self, item: Item, bytes: &[u8]) -> Result<(), StoreError>;
    /// Remove the item; removing one that does not exist is not an error.
    fn remove(&self, item: Item) -> Result<(), StoreError>;
    /// Call `f` exactly once while holding a lock every process on this device respects, or
    /// return [`StoreError::Lock`] without calling it.
    fn with_lock(&self, f: &mut dyn FnMut()) -> Result<(), StoreError>;
    /// Where the item lives, for messages ("no ChatGPT sign-in at …").
    fn location(&self, item: Item) -> String;
}

/// `with_lock` with a result: runs `f` once under the store's lock, or returns the lock's
/// error without running it.
pub fn locked<T>(store: &dyn SecretStore, f: impl FnOnce() -> T) -> Result<T, StoreError> {
    let mut f = Some(f);
    let mut out = None;
    store.with_lock(&mut || {
        if let Some(f) = f.take() {
            out = Some(f());
        }
    })?;
    Ok(out.expect("SecretStore::with_lock must call its closure once when it returns Ok"))
}

/// Run `f` holding an exclusive lock on the file at `path` (created when missing):
/// `LockFileEx` on Windows, `flock` on Unix (std's `File::lock`). It serialises processes in
/// every session, which a Windows `Local\` mutex does not (ssh is session 0, the resident is
/// in session 1). Fails closed: when the lock file cannot be opened or locked, `f` does not
/// run.
pub fn file_lock<T>(path: &Path, f: impl FnOnce() -> T) -> Result<T, StoreError> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| StoreError::Lock(format!("{}: {e}", d.display())))?;
    }
    let file = std::fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(path).map_err(|e| StoreError::Lock(format!("{}: {e}", path.display())))?;
    file.lock().map_err(|e| StoreError::Lock(format!("{}: {e}", path.display())))?;
    let out = f();
    let _ = file.unlock();
    Ok(out)
}

/// The sign-in as files in one folder: `auth.json`, `signin-pending.json` and the lock file
/// `auth.json.lock`, each JSON file replaced by a write to `<name>.tmp` and a rename. On Unix
/// the files are created mode 0600. [`FileStore::for_file`] names the sign-in's file itself (a server's
/// `--auth FILE`): the pending device code is `FILE.pending` beside it and the lock `FILE.lock`.
#[derive(Debug, Clone)]
pub struct FileStore {
    dir: PathBuf,
    auth: Option<PathBuf>,
}

impl FileStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        FileStore { dir: dir.into(), auth: None }
    }

    /// The sign-in in `file` (any name), the other items beside it.
    pub fn for_file(file: impl Into<PathBuf>) -> Self {
        let file = file.into();
        let dir = file.parent().map(PathBuf::from).unwrap_or_default();
        FileStore { dir, auth: Some(file) }
    }

    fn sibling(&self, suffix: &str) -> Option<PathBuf> {
        self.auth.as_ref().map(|a| {
            let mut n = a.as_os_str().to_owned();
            n.push(suffix);
            PathBuf::from(n)
        })
    }

    pub fn path(&self, item: Item) -> PathBuf {
        match item {
            Item::Auth => self.auth.clone().unwrap_or_else(|| self.dir.join("auth.json")),
            Item::PendingSignIn => self.sibling(".pending").unwrap_or_else(|| self.dir.join("signin-pending.json")),
        }
    }

    pub fn lock_path(&self) -> PathBuf {
        self.sibling(".lock").unwrap_or_else(|| self.dir.join("auth.json.lock"))
    }
}

impl SecretStore for FileStore {
    fn read(&self, item: Item) -> Result<Option<Vec<u8>>, StoreError> {
        read_file(&self.path(item))
    }

    fn write(&self, item: Item, bytes: &[u8]) -> Result<(), StoreError> {
        write_file(&self.path(item), bytes)
    }

    fn remove(&self, item: Item) -> Result<(), StoreError> {
        remove_file(&self.path(item))
    }

    fn with_lock(&self, f: &mut dyn FnMut()) -> Result<(), StoreError> {
        file_lock(&self.lock_path(), f)
    }

    fn location(&self, item: Item) -> String {
        self.path(item).display().to_string()
    }
}

/// Encrypts a store's bytes at rest: DPAPI on Windows (`inkwire/crates/windows/src/dpapi.rs`).
pub trait Seal {
    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, String>;
    fn open(&self, sealed: &[u8]) -> Result<Vec<u8>, String>;
    /// The sealed file's extension after `.json`, e.g. "dpapi" for `auth.json.dpapi`.
    fn extension(&self) -> &'static str;
}

/// A [`FileStore`] whose items are sealed at rest (owner's decision 5.3, 2026-11-28: the
/// sign-in is protected per system, FileVault or not). `auth.json.<ext>` holds the sealed
/// bytes. A plain `auth.json` from an older build is migrated once, under the lock, so nobody
/// is signed out: sealed, written, opened again and compared, and only then removed.
///
/// - **read** prefers the sealed file, else the plain one (an older build's, or one written
///   when sealing failed), and never migrates: a read without the lock must not write.
/// - **write** seals, writes the sealed file and removes the plain one. When sealing fails it
///   writes the plain file instead and says so in the log: a refreshed token is never lost,
///   since the server has already retired the old one.
/// - **with_lock** first migrates whatever plain items are left, then runs the closure.
pub struct SealedFileStore {
    files: FileStore,
    seal: Box<dyn Seal + Send + Sync>,
    log: fn(&str),
}

impl SealedFileStore {
    pub fn new(dir: impl Into<PathBuf>, seal: Box<dyn Seal + Send + Sync>, log: fn(&str)) -> Self {
        SealedFileStore { files: FileStore::new(dir), seal, log }
    }

    pub fn sealed_path(&self, item: Item) -> PathBuf {
        let mut p = self.files.path(item).into_os_string();
        p.push(".");
        p.push(self.seal.extension());
        PathBuf::from(p)
    }

    pub fn plain_path(&self, item: Item) -> PathBuf {
        self.files.path(item)
    }

    /// Seal a plain item left by an older build (or by a failed seal). Under the lock only.
    fn migrate(&self, item: Item) {
        let (plain, sealed) = (self.plain_path(item), self.sealed_path(item));
        let Ok(Some(bytes)) = read_file(&plain) else { return };
        if sealed.exists() {
            // The sealed file is the newer one (it is always written first): drop the stale copy.
            if let Err(e) = remove_file(&plain) {
                (self.log)(&format!("[store] {e}"));
            }
            return;
        }
        let checked = self.seal.seal(&bytes).and_then(|s| self.seal.open(&s).and_then(|back| if back == bytes { Ok(s) } else { Err("it did not open to the same bytes".into()) }));
        let result = match checked {
            Ok(s) => write_file(&sealed, &s).and_then(|()| remove_file(&plain)).map_err(|e| e.to_string()),
            Err(e) => Err(format!("sealing failed: {e}")),
        };
        let name = plain.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        match result {
            Ok(()) => (self.log)(&format!("[store] {name} sealed ({}), the plain file removed", self.seal.extension())),
            Err(e) => (self.log)(&format!("[store] *** {name} stays plain: {e}")),
        }
    }
}

impl SecretStore for SealedFileStore {
    fn read(&self, item: Item) -> Result<Option<Vec<u8>>, StoreError> {
        match read_file(&self.sealed_path(item))? {
            Some(sealed) => self.seal.open(&sealed).map(Some).map_err(|e| StoreError::Read(format!("{}: cannot be opened ({e})", self.sealed_path(item).display()))),
            None => read_file(&self.plain_path(item)),
        }
    }

    fn write(&self, item: Item, bytes: &[u8]) -> Result<(), StoreError> {
        match self.seal.seal(bytes) {
            Ok(sealed) => {
                write_file(&self.sealed_path(item), &sealed)?;
                remove_file(&self.plain_path(item))
            }
            Err(e) => {
                (self.log)(&format!("[store] *** sealing failed ({e}): saving {} unsealed", self.plain_path(item).display()));
                write_file(&self.plain_path(item), bytes)?;
                remove_file(&self.sealed_path(item))
            }
        }
    }

    fn remove(&self, item: Item) -> Result<(), StoreError> {
        remove_file(&self.sealed_path(item))?;
        remove_file(&self.plain_path(item))
    }

    fn with_lock(&self, f: &mut dyn FnMut()) -> Result<(), StoreError> {
        file_lock(&self.files.lock_path(), || {
            self.migrate(Item::Auth);
            self.migrate(Item::PendingSignIn);
            f()
        })
    }

    fn location(&self, item: Item) -> String {
        self.sealed_path(item).display().to_string()
    }
}

/// Ok(None) when the file does not exist.
pub fn read_file(path: &Path) -> Result<Option<Vec<u8>>, StoreError> {
    match std::fs::read(path) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(StoreError::Read(format!("{}: {e}", path.display()))),
    }
}

/// Replace `path` by writing `<path>.tmp` and renaming it over (mode 0600 on Unix).
pub fn write_file(path: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    use std::io::Write;
    let err = |e: std::io::Error| StoreError::Write(format!("{}: {e}", path.display()));
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(err)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let mut open = std::fs::OpenOptions::new();
    open.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
    let mut f = open.open(&tmp).map_err(err)?;
    f.write_all(bytes).map_err(err)?;
    drop(f);
    std::fs::rename(&tmp, path).map_err(err)
}

/// Remove `path`; a file that does not exist is not an error.
pub fn remove_file(path: &Path) -> Result<(), StoreError> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(StoreError::Write(format!("{}: {e}", path.display()))),
        _ => Ok(()),
    }
}

/// Of two copies of one sign-in (a store that keeps it under two names across the rename to
/// the new names), the current one: the later `last_refresh` (RFC 3339 UTC, so the strings compare as
/// times), else `first`. A refresh replaces the refresh token, so a build that wrote only one
/// copy (an old build after a rollback) leaves the other stale; reading the stale one would sign
/// the person out.
pub fn current_copy(first: Vec<u8>, second: Vec<u8>) -> Vec<u8> {
    let stamp = |b: &[u8]| serde_json::from_slice::<serde_json::Value>(b).ok().and_then(|v| v.get("last_refresh").and_then(|t| t.as_str()).map(str::to_string));
    match (stamp(&first), stamp(&second)) {
        (Some(a), Some(b)) if b > a => second,
        (None, Some(_)) => second,
        _ => first,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chatgpt::testkit::TempDir;

    #[test]
    fn file_store_round_trip_and_missing_items() {
        let d = TempDir::new();
        let s = FileStore::new(d.0.join("chatgpt"));
        assert_eq!(s.read(Item::Auth).unwrap(), None, "a missing folder is no sign-in, not an error");
        s.remove(Item::Auth).unwrap();
        s.write(Item::Auth, b"{\"a\":1}").unwrap();
        s.write(Item::Auth, b"{\"a\":2}").unwrap();
        assert_eq!(s.read(Item::Auth).unwrap().unwrap(), b"{\"a\":2}");
        assert_eq!(s.read(Item::PendingSignIn).unwrap(), None);
        assert!(!d.0.join("chatgpt/auth.json.tmp").exists());
        assert!(s.location(Item::Auth).ends_with("auth.json"));
        s.remove(Item::Auth).unwrap();
        assert_eq!(s.read(Item::Auth).unwrap(), None);
    }

    #[cfg(unix)]
    #[test]
    fn file_store_files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let d = TempDir::new();
        let s = FileStore::new(&d.0);
        s.write(Item::Auth, b"{}").unwrap();
        assert_eq!(std::fs::metadata(s.path(Item::Auth)).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn file_lock_excludes_a_second_holder() {
        // Two threads open the lock file separately, as two processes would; the second
        // must wait until the first lets go.
        let d = TempDir::new();
        let path = d.0.join("auth.json.lock");
        let inside = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let overlap = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let (path, inside, overlap) = (path.clone(), inside.clone(), overlap.clone());
                std::thread::spawn(move || {
                    for _ in 0..5 {
                        file_lock(&path, || {
                            if inside.fetch_add(1, std::sync::atomic::Ordering::SeqCst) != 0 {
                                overlap.store(true, std::sync::atomic::Ordering::SeqCst);
                            }
                            std::thread::sleep(std::time::Duration::from_millis(2));
                            inside.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                        })
                        .unwrap();
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert!(!overlap.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn a_named_file_keeps_its_items_beside_it() {
        let s = FileStore::for_file("/srv/hub/chatgpt-auth.json");
        assert_eq!(s.path(Item::Auth), PathBuf::from("/srv/hub/chatgpt-auth.json"));
        assert_eq!(s.path(Item::PendingSignIn), PathBuf::from("/srv/hub/chatgpt-auth.json.pending"));
        assert_eq!(s.lock_path(), PathBuf::from("/srv/hub/chatgpt-auth.json.lock"));
        let d = FileStore::new("/srv/hub");
        assert_eq!((d.path(Item::Auth), d.lock_path()), (PathBuf::from("/srv/hub/auth.json"), PathBuf::from("/srv/hub/auth.json.lock")));
    }

    #[test]
    fn locked_returns_the_closures_value() {
        let d = TempDir::new();
        let s = FileStore::new(&d.0);
        assert_eq!(locked(&s, || 7), Ok(7));
        assert!(s.lock_path().exists());
    }

    #[test]
    fn a_lock_that_cannot_be_taken_runs_nothing() {
        // The folder the lock belongs in is a file: the lock cannot be opened.
        let d = TempDir::new();
        std::fs::write(d.0.join("chatgpt"), b"not a folder").unwrap();
        let s = FileStore::new(d.0.join("chatgpt"));
        let ran = std::cell::Cell::new(false);
        let e = locked(&s, || ran.set(true)).unwrap_err();
        assert!(matches!(e, StoreError::Lock(_)), "{e:?}");
        assert!(!ran.get(), "fails closed: the closure never ran");
    }

    // ── The sealed store (DPAPI on Windows; a reversible test seal here) ──

    static LOG: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    fn log_line(l: &str) {
        LOG.lock().unwrap().push(l.to_string());
    }
    fn logged(needle: &str) -> bool {
        LOG.lock().unwrap().iter().any(|l| l.contains(needle))
    }

    /// Reverses and flips the bytes; `fail` makes sealing fail, `garble` makes opening lie.
    struct TestSeal {
        fail: bool,
        garble: bool,
    }
    impl Seal for TestSeal {
        fn seal(&self, p: &[u8]) -> Result<Vec<u8>, String> {
            if self.fail {
                return Err("no key (test)".into());
            }
            Ok(p.iter().rev().map(|b| b ^ 0xA5).collect())
        }
        fn open(&self, s: &[u8]) -> Result<Vec<u8>, String> {
            let mut out: Vec<u8> = s.iter().rev().map(|b| b ^ 0xA5).collect();
            if self.garble {
                out.push(b'!');
            }
            Ok(out)
        }
        fn extension(&self) -> &'static str {
            "test"
        }
    }

    fn sealed(dir: &Path, fail: bool, garble: bool) -> SealedFileStore {
        SealedFileStore::new(dir.join("chatgpt"), Box::new(TestSeal { fail, garble }), log_line)
    }

    #[test]
    fn a_plain_sign_in_is_migrated_once_under_the_lock_and_nobody_is_signed_out() {
        let d = TempDir::new();
        // What an older build left: chatgpt/auth.json in plain text.
        FileStore::new(d.0.join("chatgpt")).write(Item::Auth, b"{\"tokens\":1}").unwrap();
        let s = sealed(&d.0, false, false);
        // A read without the lock returns the plain bytes and writes nothing.
        assert_eq!(s.read(Item::Auth).unwrap().unwrap(), b"{\"tokens\":1}");
        assert!(s.plain_path(Item::Auth).exists() && !s.sealed_path(Item::Auth).exists());
        // The first lock migrates.
        locked(&s, || ()).unwrap();
        assert!(!s.plain_path(Item::Auth).exists(), "the plain copy is gone");
        let on_disk = std::fs::read(s.sealed_path(Item::Auth)).unwrap();
        assert_ne!(on_disk, b"{\"tokens\":1}", "the file on disk is sealed");
        assert_eq!(s.read(Item::Auth).unwrap().unwrap(), b"{\"tokens\":1}", "and opens to the same sign-in");
        assert!(logged("auth.json sealed (test)"));
        assert!(s.location(Item::Auth).ends_with("auth.json.test"));
    }

    #[test]
    fn a_seal_that_does_not_round_trip_leaves_the_plain_file_alone() {
        let d = TempDir::new();
        FileStore::new(d.0.join("chatgpt")).write(Item::Auth, b"{}").unwrap();
        let s = sealed(&d.0, false, true);
        locked(&s, || ()).unwrap();
        assert!(s.plain_path(Item::Auth).exists() && !s.sealed_path(Item::Auth).exists());
        assert!(logged("stays plain: sealing failed: it did not open to the same bytes"));
    }

    #[test]
    fn writes_are_sealed_and_a_failing_seal_still_saves_the_token() {
        let d = TempDir::new();
        let s = sealed(&d.0, false, false);
        s.write(Item::Auth, b"new").unwrap();
        assert!(s.sealed_path(Item::Auth).exists() && !s.plain_path(Item::Auth).exists());
        // Sealing breaks: the rotated token is kept, plain, and the log says so.
        let broken = sealed(&d.0, true, false);
        broken.write(Item::Auth, b"newer").unwrap();
        assert_eq!(std::fs::read(broken.plain_path(Item::Auth)).unwrap(), b"newer");
        assert!(!broken.sealed_path(Item::Auth).exists(), "no older sealed copy left to win a read");
        assert_eq!(broken.read(Item::Auth).unwrap().unwrap(), b"newer");
        assert!(logged("sealing failed (no key (test)): saving"));
        // Sealing works again: the next lock seals it.
        locked(&s, || ()).unwrap();
        assert_eq!(s.read(Item::Auth).unwrap().unwrap(), b"newer");
        assert!(!s.plain_path(Item::Auth).exists());
    }

    #[test]
    fn a_stale_plain_copy_beside_a_sealed_one_is_dropped_and_never_read() {
        let d = TempDir::new();
        let s = sealed(&d.0, false, false);
        s.write(Item::Auth, b"sealed-newer").unwrap();
        std::fs::write(s.plain_path(Item::Auth), b"plain-older").unwrap();
        assert_eq!(s.read(Item::Auth).unwrap().unwrap(), b"sealed-newer");
        locked(&s, || ()).unwrap();
        assert!(!s.plain_path(Item::Auth).exists());
        s.remove(Item::Auth).unwrap();
        assert_eq!(s.read(Item::Auth).unwrap(), None);
    }

    #[test]
    fn a_sealed_file_that_cannot_be_opened_is_a_read_error_not_a_missing_sign_in() {
        struct Refuses;
        impl Seal for Refuses {
            fn seal(&self, p: &[u8]) -> Result<Vec<u8>, String> {
                Ok(p.to_vec())
            }
            fn open(&self, _: &[u8]) -> Result<Vec<u8>, String> {
                Err("another user's key (test)".into())
            }
            fn extension(&self) -> &'static str {
                "test"
            }
        }
        let d = TempDir::new();
        let s = SealedFileStore::new(d.0.join("chatgpt"), Box::new(Refuses), log_line);
        s.write(Item::Auth, b"x").unwrap();
        assert!(matches!(s.read(Item::Auth), Err(StoreError::Read(m)) if m.contains("another user's key")));
    }

    #[test]
    fn the_later_refreshed_copy_is_current() {
        let a = br#"{"last_refresh":"2026-11-29T10:00:00Z","tokens":{"refresh_token":"old"}}"#.to_vec();
        let b = br#"{"last_refresh":"2026-11-29T12:00:00Z","tokens":{"refresh_token":"new"}}"#.to_vec();
        assert_eq!(current_copy(a.clone(), b.clone()), b);
        assert_eq!(current_copy(b.clone(), a.clone()), b);
        assert_eq!(current_copy(a.clone(), a.clone()), a, "a tie keeps the first");
        assert_eq!(current_copy(b"{}".to_vec(), a.clone()), a, "a stamped copy beats an unstamped one");
        assert_eq!(current_copy(a.clone(), b"not json".to_vec()), a);
    }
}
