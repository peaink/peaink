//! Inkwire's Linux adapters: [`http`] (ureq), [`evdev`] (the keyboards, hot-plug by inotify) and
//! [`taps`] (its events into the core's double tap),
//! [`x11`] (clipboard, focused window, the paste chord), [`pill`] and [`menu`] (drawn with
//! [`draw`]), [`audio`] (the microphone), [`sys`] (cues, notifications, the session), and the
//! ChatGPT sign-in store below. The resident that drives them is the binary's `linux` module.
//!
//! The sign-in store: where the ChatGPT sign-in is kept (the owner's decision
//! 5.3, 2026-11-28): "Secret Service on Linux with a logged file fallback". On GNOME that is
//! GNOME Keyring, encrypted with the login password and unlocked at login; on a desktop with
//! no keyring daemon (XFCE may have none), the 0600 file, and the log says so. Next: the rest of
//! PR #197's daemon (capture, the D-Bus service the Shell extension calls).
//!
//! [`KeyringStore`] holds the rule that keeps both places consistent, and is tested on any
//! host with a fake keyring: while the keyring is away, writes go to the file (a refreshed token
//! must never be lost: the server has already retired the old one), so a file that exists is
//! always the newer copy. Reads prefer it, and the next lock moves it into the keyring (written,
//! read back and compared, then the file removed). The D-Bus client is
//! [`secret_service::SecretService`] (Linux only).

use dictation_core::chatgpt::store::{file_lock, FileStore, Item, SecretStore, StoreError};
use std::path::PathBuf;

#[cfg(target_os = "linux")]
pub mod secret_service;
#[cfg(target_os = "linux")]
pub mod audio;
#[cfg(all(target_os = "linux", feature = "audio-pipewire"))]
pub mod audio_pipewire;
#[cfg(all(target_os = "linux", feature = "audio-cpal"))]
pub mod audio_cpal;
pub mod atspi;
#[cfg(target_os = "linux")]
pub mod dbus;
#[cfg(target_os = "linux")]
pub mod draw;
#[cfg(feature = "local-asr")]
pub mod engine_screen;
#[cfg(all(target_os = "linux", feature = "local-asr"))]
pub mod engine_window;
pub mod evdev;
#[cfg(all(target_os = "linux", feature = "http"))]
pub mod http;
#[cfg(target_os = "linux")]
pub mod menu;
#[cfg(target_os = "linux")]
pub mod sni;
pub mod name_field;
pub mod keyterm_panel;
#[cfg(target_os = "linux")]
pub mod keyterm_panel_window;
#[cfg(target_os = "linux")]
pub mod pill;
#[cfg(target_os = "linux")]
pub mod portal;
pub mod taps;
#[cfg(target_os = "linux")]
pub mod sys;
#[cfg(target_os = "linux")]
pub mod x11;
#[cfg(target_os = "linux")]
pub use x11rb;

/// The device's sign-in store: the Secret Service when it answers, else the 0600 file in `dir`,
/// with one log line saying which and why.
#[cfg(target_os = "linux")]
pub fn open_store(dir: impl Into<PathBuf>, log: fn(&str)) -> Box<dyn SecretStore + Send + Sync> {
    let dir = dir.into();
    match secret_service::SecretService::connect() {
        Ok(keyring) => Box::new(KeyringStore::new(keyring, dir, log)),
        Err(e) => {
            log(&format!("[store] the Secret Service is not available ({e}): the ChatGPT sign-in is kept in the 0600 file {}", FileStore::new(&dir).path(Item::Auth).display()));
            Box::new(FileStore::new(dir))
        }
    }
}

/// A keyring with the 0600 file beside it as the fallback (see the module header).
pub struct KeyringStore<K: SecretStore> {
    keyring: K,
    file: FileStore,
    log: fn(&str),
}

impl<K: SecretStore> KeyringStore<K> {
    pub fn new(keyring: K, dir: impl Into<PathBuf>, log: fn(&str)) -> Self {
        KeyringStore { keyring, file: FileStore::new(dir), log }
    }

    /// Move a file item into the keyring. Under the lock only.
    fn adopt(&self, item: Item) {
        let Ok(Some(bytes)) = self.file.read(item) else { return };
        let moved = self.keyring.write(item, &bytes).and_then(|()| match self.keyring.read(item)? {
            Some(back) if back == bytes => self.file.remove(item),
            _ => Err(StoreError::Write("the keyring did not give the same bytes back".into())),
        });
        let name = self.file.path(item).display().to_string();
        match moved {
            Ok(()) => (self.log)(&format!("[store] {name} moved into the Secret Service, the file removed")),
            Err(e) => (self.log)(&format!("[store] *** {name} stays a file: {e}")),
        }
    }
}

impl<K: SecretStore> SecretStore for KeyringStore<K> {
    fn read(&self, item: Item) -> Result<Option<Vec<u8>>, StoreError> {
        match self.file.read(item)? {
            Some(newer) => Ok(Some(newer)),
            None => self.keyring.read(item),
        }
    }

    fn write(&self, item: Item, bytes: &[u8]) -> Result<(), StoreError> {
        match self.keyring.write(item, bytes) {
            Ok(()) => self.file.remove(item),
            Err(e) => {
                (self.log)(&format!("[store] *** the Secret Service refused the write ({e}): saving {} as the 0600 file", self.file.path(item).display()));
                self.file.write(item, bytes)
            }
        }
    }

    fn remove(&self, item: Item) -> Result<(), StoreError> {
        self.file.remove(item)?;
        self.keyring.remove(item)
    }

    /// The file lock beside the fallback file: every process on the device sees it, whether
    /// the keyring answers or not.
    fn with_lock(&self, f: &mut dyn FnMut()) -> Result<(), StoreError> {
        file_lock(&self.file.lock_path(), || {
            self.adopt(Item::Auth);
            self.adopt(Item::PendingSignIn);
            f()
        })
    }

    fn location(&self, item: Item) -> String {
        match self.file.read(item) {
            Ok(Some(_)) => self.file.location(item),
            _ => self.keyring.location(item),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;

    /// A keyring that can be away (every call fails) or give wrong bytes back.
    #[derive(Default)]
    struct FakeKeyring {
        items: RefCell<HashMap<&'static str, Vec<u8>>>,
        away: Cell<bool>,
        garble: Cell<bool>,
    }
    fn key(i: Item) -> &'static str {
        match i {
            Item::Auth => "auth",
            Item::PendingSignIn => "pending",
        }
    }
    impl SecretStore for FakeKeyring {
        fn read(&self, i: Item) -> Result<Option<Vec<u8>>, StoreError> {
            if self.away.get() {
                return Err(StoreError::Read("no keyring (test)".into()));
            }
            Ok(self.items.borrow().get(key(i)).map(|b| if self.garble.get() { [b.as_slice(), b"!"].concat() } else { b.clone() }))
        }
        fn write(&self, i: Item, b: &[u8]) -> Result<(), StoreError> {
            if self.away.get() {
                return Err(StoreError::Write("no keyring (test)".into()));
            }
            self.items.borrow_mut().insert(key(i), b.to_vec());
            Ok(())
        }
        fn remove(&self, i: Item) -> Result<(), StoreError> {
            self.items.borrow_mut().remove(key(i));
            Ok(())
        }
        fn with_lock(&self, f: &mut dyn FnMut()) -> Result<(), StoreError> {
            f();
            Ok(())
        }
        fn location(&self, i: Item) -> String {
            format!("keyring:{}", key(i))
        }
    }

    static LOG: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    fn log(l: &str) {
        LOG.lock().unwrap().push(l.to_string());
    }
    fn logged(s: &str) -> bool {
        LOG.lock().unwrap().iter().any(|l| l.contains(s))
    }

    struct Dir(PathBuf);
    impl Dir {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!("inkwire-linux-test-{}-{tag}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Dir(p)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn with_the_keyring_up_nothing_is_left_in_a_file() {
        let d = Dir::new("up");
        let s = KeyringStore::new(FakeKeyring::default(), &d.0, log);
        s.write(Item::Auth, b"tokens").unwrap();
        assert_eq!(s.read(Item::Auth).unwrap().unwrap(), b"tokens");
        assert!(!s.file.path(Item::Auth).exists());
        assert_eq!(s.location(Item::Auth), "keyring:auth");
    }

    #[test]
    fn while_the_keyring_is_away_a_refresh_goes_to_the_file_and_wins_later() {
        let d = Dir::new("away");
        let s = KeyringStore::new(FakeKeyring::default(), &d.0, log);
        s.write(Item::Auth, b"old").unwrap();
        s.keyring.away.set(true);
        s.write(Item::Auth, b"rotated").unwrap();
        assert!(logged("refused the write (the sign-in cannot be saved: no keyring (test)): saving"));
        // The keyring comes back holding the old, retired token: the file is newer and wins.
        s.keyring.away.set(false);
        assert_eq!(s.read(Item::Auth).unwrap().unwrap(), b"rotated");
        // The next lock moves it into the keyring and removes the file.
        dictation_core::chatgpt::store::locked(&s, || ()).unwrap();
        assert!(!s.file.path(Item::Auth).exists());
        assert_eq!(s.keyring.read(Item::Auth).unwrap().unwrap(), b"rotated");
        assert!(logged("moved into the Secret Service"));
    }

    #[test]
    fn a_keyring_that_gives_other_bytes_back_leaves_the_file_in_place() {
        let d = Dir::new("garble");
        let s = KeyringStore::new(FakeKeyring::default(), &d.0, log);
        s.file.write(Item::Auth, b"only copy").unwrap();
        s.keyring.garble.set(true);
        dictation_core::chatgpt::store::locked(&s, || ()).unwrap();
        assert_eq!(std::fs::read(s.file.path(Item::Auth)).unwrap(), b"only copy");
        assert!(logged("stays a file: the sign-in cannot be saved: the keyring did not give the same bytes back"));
    }

    #[test]
    fn the_lock_is_the_file_lock_and_fails_closed() {
        let d = Dir::new("lock");
        std::fs::write(d.0.join("chatgpt"), b"a file where the folder should be").unwrap();
        let s = KeyringStore::new(FakeKeyring::default(), d.0.join("chatgpt"), log);
        let ran = Cell::new(false);
        assert!(matches!(dictation_core::chatgpt::store::locked(&s, || ran.set(true)), Err(StoreError::Lock(_))));
        assert!(!ran.get());
    }
}
