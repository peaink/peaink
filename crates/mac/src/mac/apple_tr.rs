//! Apple's Text Replacements store (AppleTextReplacements.swift's I/O): the database read
//! read-only through the system libsqlite3, and the two writers, keyboardservicesd through the
//! private KeyboardServices framework (the real library) and SQL on a COPY (`--backend fixture`,
//! tests only). A write's reply is never evidence: `snippets_cli` reads the database back.

use crate::snippet_source::AppleRow;
use std::ffi::{c_char, c_int, c_void, CString};
use std::path::{Path, PathBuf};
use std::time::Duration;

// ── Apple's database, read-only (the system libsqlite3) ─────────────────────

#[link(name = "sqlite3")]
extern "C" {
    fn sqlite3_open_v2(filename: *const c_char, db: *mut *mut c_void, flags: c_int, vfs: *const c_char) -> c_int;
    fn sqlite3_close(db: *mut c_void) -> c_int;
    fn sqlite3_busy_timeout(db: *mut c_void, ms: c_int) -> c_int;
    fn sqlite3_prepare_v2(db: *mut c_void, sql: *const c_char, n: c_int, stmt: *mut *mut c_void, tail: *mut *const c_char) -> c_int;
    fn sqlite3_step(stmt: *mut c_void) -> c_int;
    fn sqlite3_column_text(stmt: *mut c_void, i: c_int) -> *const u8;
    fn sqlite3_column_bytes(stmt: *mut c_void, i: c_int) -> c_int;
    fn sqlite3_column_int(stmt: *mut c_void, i: c_int) -> c_int;
    fn sqlite3_bind_text(stmt: *mut c_void, i: c_int, text: *const c_char, n: c_int, destructor: isize) -> c_int;
    fn sqlite3_finalize(stmt: *mut c_void) -> c_int;
}

const SQLITE_OK: c_int = 0;
const SQLITE_ROW: c_int = 100;
const SQLITE_DONE: c_int = 101;
const OPEN_READONLY: c_int = 0x1;
const OPEN_READWRITE: c_int = 0x2;
const OPEN_FULLMUTEX: c_int = 0x10000;
const SQLITE_TRANSIENT: isize = -1;

/// An open database, closed on drop.
struct Db(*mut c_void);

impl Db {
    fn open(path: &Path, flags: c_int) -> Option<Db> {
        let c = CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
        let mut db = std::ptr::null_mut();
        // SAFETY: a NUL-terminated path; db receives the handle (closed even on failure).
        let rc = unsafe { sqlite3_open_v2(c.as_ptr(), &mut db, flags, std::ptr::null()) };
        let d = Db(db);
        (rc == SQLITE_OK).then_some(d)
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        // SAFETY: the handle sqlite3_open_v2 gave (NULL is a no-op).
        unsafe { sqlite3_close(self.0) };
    }
}

struct Stmt(*mut c_void);

impl Stmt {
    fn prepare(db: &Db, sql: &str) -> Option<Stmt> {
        let c = CString::new(sql).ok()?;
        let mut st = std::ptr::null_mut();
        // SAFETY: a valid handle and NUL-terminated SQL.
        let rc = unsafe { sqlite3_prepare_v2(db.0, c.as_ptr(), -1, &mut st, std::ptr::null_mut()) };
        let s = Stmt(st);
        (rc == SQLITE_OK).then_some(s)
    }

    fn text(&self, i: c_int) -> Option<String> {
        // SAFETY: a stepped row; the pointer lives until the next step, copied at once.
        unsafe {
            let p = sqlite3_column_text(self.0, i);
            if p.is_null() {
                return None;
            }
            let n = sqlite3_column_bytes(self.0, i).max(0) as usize;
            let b = std::slice::from_raw_parts(p, n);
            // String(cString:) stops at a NUL, as the Swift reader does.
            let b = b.split(|c| *c == 0).next().unwrap_or(b);
            Some(String::from_utf8_lossy(b).into_owned())
        }
    }
}

impl Drop for Stmt {
    fn drop(&mut self) {
        // SAFETY: a prepared statement (NULL is a no-op).
        unsafe { sqlite3_finalize(self.0) };
    }
}

/// Live (not soft-deleted) rows, in Apple's order.
pub fn read_rows(path: &Path) -> Result<Vec<AppleRow>, String> {
    let Some(db) = Db::open(path, OPEN_READONLY | OPEN_FULLMUTEX) else { return Err(format!("cannot open {} read-only", path.display())) };
    // SAFETY: a valid handle.
    unsafe { sqlite3_busy_timeout(db.0, 2000) };
    let sql = "SELECT ZSHORTCUT, ZPHRASE, COALESCE(ZNEEDSSAVETOCLOUD,0), ZREMOTERECORDINFO IS NOT NULL\n    FROM ZTEXTREPLACEMENTENTRY WHERE COALESCE(ZWASDELETED,0)=0 ORDER BY Z_PK";
    let Some(st) = Stmt::prepare(&db, sql) else {
        return Err(format!("{}: ZTEXTREPLACEMENTENTRY schema not recognised -- Apple changed the store; writes stay disabled", path.display()));
    };
    let mut rows = Vec::new();
    loop {
        // SAFETY: a prepared statement.
        let rc = unsafe { sqlite3_step(st.0) };
        if rc == SQLITE_DONE {
            return Ok(rows);
        }
        if rc != SQLITE_ROW {
            return Err(format!("{}: read did not complete (sqlite {rc})", path.display()));
        }
        let Some(phrase) = st.text(1) else { return Err(format!("{}: a row has no phrase -- refusing to plan on a partial read", path.display())) };
        // SAFETY: a stepped row.
        let (save, record) = unsafe { (sqlite3_column_int(st.0, 2), sqlite3_column_int(st.0, 3)) };
        rows.push(AppleRow { shortcut: st.text(0).unwrap_or_default(), phrase, needs_save_to_cloud: save != 0, has_cloud_record: record != 0 });
    }
}

// ── Writers ─────────────────────────────────────────────────────────────────

/// A write's transport; success is decided by the read-back. Some(why) = not sent or no reply.
pub trait Writer {
    fn add(&self, shortcut: &str, phrase: &str) -> Option<String>;
    fn remove(&self, shortcut: &str, phrase: &str) -> Option<String>;
    fn modify(&self, shortcut: &str, old: &str, new: &str) -> Option<String>;
}

/// Tests only: the same operations as SQL on a COPY of the database.
pub struct FixtureWriter(pub PathBuf);

impl FixtureWriter {
    fn exec(&self, sql: &str, binds: &[&str]) -> Option<String> {
        let Some(db) = Db::open(&self.0, OPEN_READWRITE | 0x4) else { return Some("fixture open failed".into()) };
        let Some(st) = Stmt::prepare(&db, sql) else { return Some("fixture prepare failed".into()) };
        let owned: Vec<CString> = binds.iter().map(|b| CString::new(*b).unwrap_or_default()).collect();
        for (i, b) in owned.iter().enumerate() {
            // SAFETY: SQLITE_TRANSIENT makes SQLite copy the text before this returns.
            unsafe { sqlite3_bind_text(st.0, i as c_int + 1, b.as_ptr(), -1, SQLITE_TRANSIENT) };
        }
        // SAFETY: a bound statement.
        (unsafe { sqlite3_step(st.0) } != SQLITE_DONE).then(|| "fixture step failed".into())
    }
}

impl Writer for FixtureWriter {
    fn add(&self, s: &str, p: &str) -> Option<String> {
        let unique = super::sys::random_bytes(16).iter().map(|b| format!("{b:02X}")).collect::<String>();
        self.exec("INSERT INTO ZTEXTREPLACEMENTENTRY (ZSHORTCUT,ZPHRASE,ZWASDELETED,ZNEEDSSAVETOCLOUD,ZUNIQUENAME) VALUES (?,?,0,1,?)", &[s, p, &unique])
    }
    fn remove(&self, s: &str, p: &str) -> Option<String> {
        self.exec("DELETE FROM ZTEXTREPLACEMENTENTRY WHERE ZSHORTCUT=? AND ZPHRASE=?", &[s, p])
    }
    fn modify(&self, s: &str, old: &str, new: &str) -> Option<String> {
        self.exec("UPDATE ZTEXTREPLACEMENTENTRY SET ZPHRASE=?, ZNEEDSSAVETOCLOUD=1 WHERE ZSHORTCUT=? AND ZPHRASE=?", &[new, s, old])
    }
}

/// The real path: keyboardservicesd through the private client store (KeyboardServicesWriter).
pub struct KsWriter {
    store: objc2::rc::Retained<objc2::runtime::AnyObject>,
    entry_class: &'static objc2::runtime::AnyClass,
}

impl KsWriter {
    /// None when the framework, either class or any of the five selectors is missing (a future
    /// macOS changed the calling convention: fail closed).
    pub fn new() -> Option<KsWriter> {
        use objc2::runtime::{AnyClass, AnyObject, Bool};
        use objc2::{msg_send, sel};
        let path = c"/System/Library/PrivateFrameworks/KeyboardServices.framework/KeyboardServices";
        // SAFETY: dlopen of a system framework; the handle is kept for the process's life.
        if unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) }.is_null() {
            return None;
        }
        let store_class = AnyClass::get(c"_KSTextReplacementClientStore")?;
        let entry_class = AnyClass::get(c"_KSTextReplacementEntry")?;
        // SAFETY: NSObject subclasses; `new` is alloc+init; respondsToSelector: is NSObject's.
        unsafe {
            let store: objc2::rc::Retained<AnyObject> = msg_send![store_class, new];
            for s in [sel!(addEntries:removeEntries:withCompletionHandler:), sel!(modifyEntry:toEntry:withCompletionHandler:)] {
                let ok: Bool = msg_send![&*store, respondsToSelector: s];
                if !ok.as_bool() {
                    return None;
                }
            }
            for s in [sel!(setShortcut:), sel!(setPhrase:), sel!(setNeedsSaveToCloud:)] {
                let ok: Bool = msg_send![entry_class, instancesRespondToSelector: s];
                if !ok.as_bool() {
                    return None;
                }
            }
            Some(KsWriter { store, entry_class })
        }
    }

    fn entry(&self, s: &str, p: &str, cloud: bool) -> objc2::rc::Retained<objc2::runtime::AnyObject> {
        use objc2::msg_send;
        use objc2_foundation::{NSNumber, NSString};
        // SAFETY: KVC on the entry's three properties, checked in `new`.
        unsafe {
            let e: objc2::rc::Retained<objc2::runtime::AnyObject> = msg_send![self.entry_class, new];
            let _: () = msg_send![&*e, setValue: &*NSString::from_str(s), forKey: &*NSString::from_str("shortcut")];
            let _: () = msg_send![&*e, setValue: &*NSString::from_str(p), forKey: &*NSString::from_str("phrase")];
            if cloud {
                let _: () = msg_send![&*e, setValue: &*NSNumber::new_bool(true), forKey: &*NSString::from_str("needsSaveToCloud")];
            }
            e
        }
    }

    /// Sends one call and waits up to 8 s for its completion handler.
    fn call(&self, send: impl FnOnce(&block2::RcBlock<dyn Fn(*mut objc2::runtime::AnyObject)>)) -> Option<String> {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let block: block2::RcBlock<dyn Fn(*mut objc2::runtime::AnyObject)> = block2::RcBlock::new(move |_e: *mut objc2::runtime::AnyObject| {
            let _ = tx.send(());
        });
        send(&block);
        rx.recv_timeout(Duration::from_secs(8)).is_err().then(|| "no reply from keyboardservicesd within 8 s".into())
    }

    fn add_remove(&self, add: Vec<objc2::rc::Retained<objc2::runtime::AnyObject>>, remove: Vec<objc2::rc::Retained<objc2::runtime::AnyObject>>) -> Option<String> {
        use objc2_foundation::NSArray;
        let (a, r) = (NSArray::from_retained_slice(&add), NSArray::from_retained_slice(&remove));
        self.call(|b| {
            // SAFETY: the selector and its three object arguments were checked in `new`.
            let _: () = unsafe { objc2::msg_send![&*self.store, addEntries: &*a, removeEntries: &*r, withCompletionHandler: &**b] };
        })
    }
}

impl Writer for KsWriter {
    fn add(&self, s: &str, p: &str) -> Option<String> {
        self.add_remove(vec![self.entry(s, p, true)], vec![])
    }
    fn remove(&self, s: &str, p: &str) -> Option<String> {
        self.add_remove(vec![], vec![self.entry(s, p, false)])
    }
    fn modify(&self, s: &str, old: &str, new: &str) -> Option<String> {
        let (from, to) = (self.entry(s, old, false), self.entry(s, new, true));
        self.call(|b| {
            // SAFETY: as add_remove.
            let _: () = unsafe { objc2::msg_send![&*self.store, modifyEntry: &*from, toEntry: &*to, withCompletionHandler: &**b] };
        })
    }
}
