//! A value built from files, kept between calls and built again only when one of the files'
//! path, size or modification time changes (2026-11-29).
//!
//! Inkwire for Windows kept its compiled custom spelling and keyterms this way first (PR #216:
//! 3.8 ms and 38,244 allocations a dictation became 1.5 ms and 18,192 with the Mac's real
//! lists). The Mac's bridge calls the core through its C interface once per polish or raw
//! delivery, and every call used to read the three keyterm files and compile the whole list
//! again (`ffi::inkwire_keyterms_request`); this is the one implementation both use.
//!
//! The stamp is read before the files are, so an edit that lands while a value is being built
//! leaves an older stamp behind and the next call builds again. A file that does not exist is
//! part of the stamp too (as absent), so creating it rebuilds. A failed build is never kept:
//! the next call tries again (a permissions fix changes no modification time).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

/// One file's part of the stamp: its path and, when it exists, its size and modification time.
type FileStamp = (PathBuf, Option<(u64, SystemTime)>);

/// The kept value and the stamp it was built under. Hold it in a `static Mutex`.
pub struct Kept<T> {
    stamp: Vec<FileStamp>,
    value: Option<Arc<T>>,
    /// Whether the person's own file was there when `value` was built ([`get_or_keep_own`]).
    own: bool,
}

impl<T> Kept<T> {
    /// Nothing kept yet (usable in a `static`).
    pub const fn new() -> Self {
        Kept { stamp: Vec::new(), value: None, own: false }
    }
}

impl<T> Default for Kept<T> {
    fn default() -> Self {
        Self::new()
    }
}

fn file_stamp(p: &Path) -> Option<(u64, SystemTime)> {
    let m = std::fs::metadata(p).ok()?;
    Some((m.len(), m.modified().ok()?))
}

/// The value kept in `slot` when `paths` are unchanged since it was built; otherwise `build`'s,
/// kept for next time when it is `Ok`.
pub fn get_or_try<T, E>(slot: &Mutex<Kept<T>>, paths: &[PathBuf], build: impl FnOnce() -> Result<T, E>) -> Result<Arc<T>, E> {
    let stamp: Vec<FileStamp> = paths.iter().map(|p| (p.clone(), file_stamp(p))).collect();
    let mut k = slot.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(v) = &k.value {
        if k.stamp == stamp {
            return Ok(v.clone());
        }
    }
    let v = Arc::new(build()?);
    k.stamp = stamp;
    k.value = Some(v.clone());
    Ok(v)
}

/// The settings rule (2026-12-01, the settings folder): a build that fails keeps the last good
/// value. Returns the value in force (None when no build ever succeeded) and this call's error, if
/// it built and failed. A failed build's stamp is kept too, so the error is reported once per change
/// of the files, not on every call; the next edit builds again.
pub fn get_or_keep<T, E>(slot: &Mutex<Kept<T>>, paths: &[PathBuf], build: impl FnOnce() -> Result<T, E>) -> (Option<Arc<T>>, Option<E>) {
    get_or_keep_own(slot, paths, false, build, || ())
}

/// [`get_or_keep`] plus the last good set's first rule ([`crate::last_good`]): when the person's own
/// file was there when the kept value was built and is gone now (deleted, or a cloud drive or disk
/// that held the settings folder is not mounted), the kept value stays and `gone` is called, once
/// per change of the files. `own_now`: whether that file exists now.
pub fn get_or_keep_own<T, E>(slot: &Mutex<Kept<T>>, paths: &[PathBuf], own_now: bool, build: impl FnOnce() -> Result<T, E>, gone: impl FnOnce()) -> (Option<Arc<T>>, Option<E>) {
    let stamp: Vec<FileStamp> = paths.iter().map(|p| (p.clone(), file_stamp(p))).collect();
    let mut k = slot.lock().unwrap_or_else(|e| e.into_inner());
    if k.stamp == stamp && !k.stamp.is_empty() {
        return (k.value.clone(), None);
    }
    k.stamp = stamp;
    if k.value.is_some() && k.own && !own_now {
        gone();
        return (k.value.clone(), None);
    }
    match build() {
        Ok(v) => {
            let v = Arc::new(v);
            k.value = Some(v.clone());
            k.own = own_now;
            (Some(v), None)
        }
        Err(e) => (k.value.clone(), Some(e)),
    }
}

/// How long a compiled form stays after its last use (memory first, 2026-12-02): long enough for the custom
/// spelling, keyterms and polish of one dictation to share it, short enough that an idle resident holds only the
/// parsed lists.
pub const COMPILED_IDLE: std::time::Duration = std::time::Duration::from_secs(30);

/// A compiled form of a kept source (a matcher compiled from a parsed list), held while in use and for
/// [`COMPILED_IDLE`] after, then dropped ([`crate::idle_drop`]). The source stays kept ([`get_or_keep`]), so a
/// broken edit still falls back to the last good list; only the compiled form, the large part, is let go (with
/// 300 custom spellings and 90 keyterms: 650 KB compiled against a few tens of KB parsed). Hold it in a `static`:
/// `static C: Compiled<S, T> = IdleDrop::new(COMPILED_IDLE);`
pub type Compiled<S, T> = crate::idle_drop::IdleDrop<(std::sync::Weak<S>, Arc<T>)>;

/// The compiled form of `source` kept in `slot`, compiled again when `source` is not the one it was compiled from
/// or it was dropped while idle.
pub fn compiled<S: Send + Sync + 'static, T: Send + Sync + 'static>(slot: &'static Compiled<S, T>, source: &Arc<S>, compile: impl FnOnce(&S) -> T) -> Arc<T> {
    let lease = slot.get_valid(|(w, _)| w.upgrade().is_some_and(|s| Arc::ptr_eq(&s, source)), || (Arc::downgrade(source), Arc::new(compile(source))));
    lease.1.clone()
}

/// [`get_or_try`] for a build that cannot fail.
pub fn get<T>(slot: &Mutex<Kept<T>>, paths: &[PathBuf], build: impl FnOnce() -> T) -> Arc<T> {
    match get_or_try(slot, paths, || Ok::<T, std::convert::Infallible>(build())) {
        Ok(v) => v,
        Err(never) => match never {},
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("inkwire-kept-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn builds_once_until_a_file_changes_size_or_time_or_appears() {
        let d = scratch("change");
        let (a, b) = (d.join("a.toml"), d.join("b.toml"));
        std::fs::write(&a, "one").unwrap();
        let slot = Mutex::new(Kept::new());
        let builds = AtomicUsize::new(0);
        let read = || {
            builds.fetch_add(1, Ordering::SeqCst);
            std::fs::read_to_string(&a).unwrap() + "|" + &std::fs::read_to_string(&b).unwrap_or_default()
        };
        let paths = [a.clone(), b.clone()];
        assert_eq!(*get(&slot, &paths, read), "one|");
        assert_eq!(*get(&slot, &paths, read), "one|");
        assert_eq!(builds.load(Ordering::SeqCst), 1, "unchanged files: kept");
        // Same size, later time: an in-place edit.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&a, "two").unwrap();
        assert_eq!(*get(&slot, &paths, read), "two|");
        assert_eq!(builds.load(Ordering::SeqCst), 2, "an edit in place rebuilds");
        // A file that was absent appears.
        std::fs::write(&b, "x").unwrap();
        assert_eq!(*get(&slot, &paths, read), "two|x");
        assert_eq!(builds.load(Ordering::SeqCst), 3, "a new file rebuilds");
        // Removed again.
        std::fs::remove_file(&b).unwrap();
        assert_eq!(*get(&slot, &paths, read), "two|");
        assert_eq!(builds.load(Ordering::SeqCst), 4, "a removed file rebuilds");
        // Other paths, same contents: a different stamp.
        assert_eq!(*get(&slot, &[a.clone()], || std::fs::read_to_string(&a).unwrap()), "two");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_failed_build_is_not_kept() {
        let d = scratch("fail");
        let a = d.join("a.toml");
        std::fs::write(&a, "x").unwrap();
        let slot: Mutex<Kept<String>> = Mutex::new(Kept::new());
        let paths = [a.clone()];
        assert_eq!(get_or_try(&slot, &paths, || Err::<String, &str>("broken")).unwrap_err(), "broken");
        assert_eq!(*get_or_try(&slot, &paths, || Ok::<_, &str>("fixed".to_string())).unwrap(), "fixed");
        assert_eq!(*get_or_try(&slot, &paths, || Err::<String, &str>("not called")).unwrap(), "fixed");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_failed_build_keeps_the_last_good_value_and_reports_once() {
        let d = std::env::temp_dir().join(format!("kept-keep-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&d);
        let f = d.join("x");
        std::fs::write(&f, "1").unwrap();
        let slot: Mutex<Kept<String>> = Mutex::new(Kept::new());
        let read = || std::fs::read_to_string(&f).map_err(|e| e.to_string()).and_then(|t| if t.starts_with('!') { Err(format!("bad {t}")) } else { Ok(t) });
        assert_eq!(get_or_keep(&slot, std::slice::from_ref(&f), read).0.as_deref().map(String::as_str), Some("1"));
        std::fs::write(&f, "!broken").unwrap();
        std::fs::File::options().write(true).open(&f).unwrap().set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5)).unwrap();
        let (v, e) = get_or_keep(&slot, std::slice::from_ref(&f), read);
        assert_eq!((v.as_deref().map(String::as_str), e.is_some()), (Some("1"), true), "the last good value, and the error");
        let (v, e) = get_or_keep(&slot, std::slice::from_ref(&f), || -> Result<String, String> { panic!("not rebuilt while unchanged") });
        assert_eq!((v.as_deref().map(String::as_str), e), (Some("1"), None), "reported once");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_compiled_form_is_shared_rebuilt_for_a_new_source_and_dropped_when_idle() {
        static SLOT: Compiled<String, usize> = crate::idle_drop::IdleDrop::new(std::time::Duration::from_millis(150));
        static BUILDS: AtomicUsize = AtomicUsize::new(0);
        let compile = |s: &String| {
            BUILDS.fetch_add(1, Ordering::SeqCst);
            s.len()
        };
        let a = Arc::new("abc".to_string());
        assert_eq!(*compiled(&SLOT, &a, compile), 3);
        assert_eq!(*compiled(&SLOT, &a, compile), 3);
        assert_eq!(BUILDS.load(Ordering::SeqCst), 1, "the same source shares one compiled form");
        let b = Arc::new("abcdef".to_string());
        assert_eq!(*compiled(&SLOT, &b, compile), 6);
        assert_eq!(BUILDS.load(Ordering::SeqCst), 2, "a new source (a reload) compiles again");
        assert!(SLOT.is_kept());
        std::thread::sleep(std::time::Duration::from_millis(600));
        assert!(!SLOT.is_kept(), "dropped once idle; the source is still held by its owner");
        assert_eq!(*compiled(&SLOT, &b, compile), 6);
        assert_eq!(BUILDS.load(Ordering::SeqCst), 3, "compiled again on the next use");
    }

    #[test]
    fn a_vanished_own_file_keeps_the_value_until_the_file_is_back() {
        let d = scratch("own");
        let f = d.join("own.toml");
        std::fs::write(&f, "mine").unwrap();
        let slot: Mutex<Kept<String>> = Mutex::new(Kept::new());
        let gone = AtomicUsize::new(0);
        let load = || -> (Option<Arc<String>>, Option<String>) { get_or_keep_own(&slot, std::slice::from_ref(&f), f.exists(), || Ok::<_, String>(std::fs::read_to_string(&f).unwrap_or_else(|_| "built-in".into())), || { gone.fetch_add(1, Ordering::SeqCst); }) };
        assert_eq!(load().0.as_deref().map(String::as_str), Some("mine"));
        std::fs::remove_file(&f).unwrap();
        assert_eq!(load().0.as_deref().map(String::as_str), Some("mine"), "the folder unmounted: kept");
        assert_eq!(load().0.as_deref().map(String::as_str), Some("mine"));
        assert_eq!(gone.load(Ordering::SeqCst), 1, "said once");
        std::fs::write(&f, "back").unwrap();
        assert_eq!(load().0.as_deref().map(String::as_str), Some("back"), "back: read again");
        let _ = std::fs::remove_dir_all(&d);
    }
}
