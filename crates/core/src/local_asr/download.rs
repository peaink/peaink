//! Downloading a model, only when the person chooses it: every file over HTTPS from the pinned revision
//! ([`super::catalog`]), written to `<name>.part` and hashed as it is written, then checked against the pinned size
//! and SHA-256, synced and renamed into place. A file under its final name has passed that check, so nothing ever
//! maps a half-written or wrong model; a file is never rewritten in place (transcribe.cpp maps the weights, and a
//! mapped file must not change under it).
//!
//! What can go wrong, and what the person keeps:
//! - **Cancelled** (the person's choice) or **interrupted** (the network, a sleep, the app quitting): the `.part` stays,
//!   and the next download resumes it with an HTTP range request after hashing what is there. A server that ignores
//!   the range sends the whole file, which starts it again.
//! - **Not enough room**: checked before anything is fetched (what is left to fetch, plus a margin), and again when a
//!   write fails because the disk filled meanwhile. The message says how much room is needed.
//! - **A wrong file** (size or SHA-256): deleted at once and never used; the message says the download was damaged
//!   and can be tried again.
//!
//! Before each use, [`check`] compares the file with the stamp written when it was verified (its size and
//! modification time); a file changed since is hashed again in full, and a file that no longer matches its pin is
//! refused. Nothing here reads the environment: the shell passes the folder, its HTTPS client ([`Fetch`]) and how it
//! measures free space.

use super::catalog::{File, Model};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Room kept free beyond the files themselves.
pub const MARGIN_BYTES: u64 = 64 * 1024 * 1024;
const CHUNK: usize = 64 * 1024;

/// The shell's HTTPS client: a GET of `url` from byte `from` (a range request when `from` is above 0), answering the
/// status and a reader of the body. Err when there was no answer.
pub trait Fetch {
    fn get(&self, url: &str, from: u64) -> Result<(u16, Box<dyn Read + '_>), String>;
}

/// How a download ended, when it did not finish. Each [`Failure::message`] is what the person reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    Cancelled,
    /// No answer, or the connection broke: the part is kept and the next download resumes it.
    Network(String),
    /// The server answered with this status.
    Server(u16),
    /// The disk has `free` bytes (when known) and the download needs `need`.
    DiskFull { need: u64, free: Option<u64> },
    /// Another write or rename failure.
    Disk(String),
    /// The file did not match its pin: deleted, never used.
    Damaged(&'static str),
}

impl Failure {
    pub fn message(&self) -> String {
        use super::catalog::human_bytes;
        match self {
            Failure::Cancelled => "The download was cancelled. What was fetched is kept, so the next download continues from there.".into(),
            Failure::Network(why) => format!("The download stopped ({why}). What was fetched is kept; try again to continue."),
            Failure::Server(status) => format!("The download server answered HTTP {status}. Try again later."),
            Failure::DiskFull { need, free: Some(free) } => format!("Not enough room on the disk: the download needs {} and {} is free. Make room and try again.", human_bytes(*need), human_bytes(*free)),
            Failure::DiskFull { need, free: None } => format!("The disk is full: the download needs {}. Make room and try again.", human_bytes(*need)),
            Failure::Disk(why) => format!("The download could not be saved ({why})."),
            Failure::Damaged(name) => format!("The downloaded file {name} was damaged and has been deleted. Try the download again."),
        }
    }
}

/// Where a model is: `<models dir>/<model id>/`.
pub fn model_dir(models: &Path, model: &Model) -> PathBuf {
    models.join(model.id)
}

/// The weights' path once downloaded.
pub fn weights_path(models: &Path, model: &Model) -> PathBuf {
    model_dir(models, model).join(model.weights.name)
}

fn part_of(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}

fn stamp_of(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".verified");
    PathBuf::from(s)
}

/// What is on disk for a model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Missing,
    /// Some bytes fetched (of the whole model), not finished.
    Partial { done: u64, total: u64 },
    Ready,
}

/// What is on disk now (by size and the verification stamps; [`check`] is the full test before use).
pub fn state(models: &Path, model: &Model) -> State {
    let dir = model_dir(models, model);
    let mut done = 0;
    let mut all = true;
    for f in model.files() {
        let p = dir.join(f.name);
        if size(&p) == Some(f.bytes) && stamp_of(&p).exists() {
            done += f.bytes;
        } else {
            all = false;
            done += size(&part_of(&p)).unwrap_or(0).min(f.bytes);
        }
    }
    if all {
        State::Ready
    } else if done > 0 {
        State::Partial { done, total: model.download_bytes() }
    } else {
        State::Missing
    }
}

fn size(p: &Path) -> Option<u64> {
    std::fs::metadata(p).ok().filter(|m| m.is_file()).map(|m| m.len())
}

/// Progress across the whole model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
}

/// How the shell measures the disk and opens a part file (the tests give a disk that fills up).
pub struct Disk<'a> {
    /// The free bytes on the volume holding the folder, when the system says.
    pub free_bytes: &'a dyn Fn(&Path) -> Option<u64>,
    /// Opens `<name>.part` to append (`append`) or anew.
    pub open_part: &'a dyn Fn(&Path, bool) -> std::io::Result<Box<dyn Write>>,
}

/// The real disk: free space as the shell measures it, parts opened as files.
pub fn open_part_file(p: &Path, append: bool) -> std::io::Result<Box<dyn Write>> {
    let f = if append { std::fs::OpenOptions::new().append(true).open(p)? } else { std::fs::File::create(p)? };
    Ok(Box::new(f))
}

/// Whether `p` is already the pinned file: verified before (its stamp), or a file of the right size put there another
/// way (copied in by hand, restored from a backup) whose SHA-256 matches, which is then stamped.
fn in_place(p: &Path, f: &File) -> bool {
    if size(p) != Some(f.bytes) {
        return false;
    }
    if stamp_of(p).exists() {
        return true;
    }
    hash_file(p).as_deref() == Some(f.sha256) && write_stamp(p, f).is_ok()
}

/// Fetches every missing file of `model` into its folder under `models`. `progress` is called as bytes arrive;
/// `cancel` is read between chunks.
pub fn download(model: &Model, models: &Path, fetch: &dyn Fetch, disk: &Disk, cancel: &AtomicBool, progress: &mut dyn FnMut(Progress)) -> Result<(), Failure> {
    let dir = model_dir(models, model);
    std::fs::create_dir_all(&dir).map_err(|e| disk_failure(e, 0, None))?;
    let total = model.download_bytes();
    // What is already there counts as done; the room needed is what is left.
    let mut have = 0;
    let mut left = 0;
    for f in model.files() {
        let p = dir.join(f.name);
        if in_place(&p, &f) {
            have += f.bytes;
        } else {
            let part = size(&part_of(&p)).unwrap_or(0).min(f.bytes);
            have += part;
            left += f.bytes - part;
        }
    }
    let need = left + MARGIN_BYTES;
    let free = (disk.free_bytes)(&dir);
    if left > 0 && free.is_some_and(|free| free < need) {
        return Err(Failure::DiskFull { need, free });
    }
    let mut done = have;
    progress(Progress { done, total });
    for f in model.files() {
        let p = dir.join(f.name);
        if in_place(&p, &f) {
            continue;
        }
        let before = size(&part_of(&p)).unwrap_or(0).min(f.bytes);
        done -= before;
        fetch_one(&model.url(&f), &f, &p, fetch, disk, cancel, &mut |n| progress(Progress { done: done + n, total }), need, free)?;
        done += f.bytes;
    }
    progress(Progress { done: total, total });
    Ok(())
}

/// Fetches one pinned file from `url` into `dir` (the helper: [`super::helper`]), with the same rules as a model's:
/// the room checked first, `<name>.part` hashed as it is written and resumed after an interruption, the pin checked
/// before the rename, a stamp written after. A file already in place and matching its pin is not fetched again.
pub fn download_file(dir: &Path, f: &File, url: &str, fetch: &dyn Fetch, disk: &Disk, cancel: &AtomicBool, progress: &mut dyn FnMut(Progress)) -> Result<(), Failure> {
    std::fs::create_dir_all(dir).map_err(|e| disk_failure(e, 0, None))?;
    let p = dir.join(f.name);
    let total = f.bytes;
    if in_place(&p, f) {
        progress(Progress { done: total, total });
        return Ok(());
    }
    let part = size(&part_of(&p)).unwrap_or(0).min(f.bytes);
    let need = f.bytes - part + MARGIN_BYTES;
    let free = (disk.free_bytes)(dir);
    if free.is_some_and(|free| free < need) {
        return Err(Failure::DiskFull { need, free });
    }
    fetch_one(url, f, &p, fetch, disk, cancel, &mut |n| progress(Progress { done: n, total }), need, free)?;
    progress(Progress { done: total, total });
    Ok(())
}

/// The test before each use of one pinned file (the helper), as [`check`] does for a model's files.
pub fn check_file(p: &Path, f: &File) -> Result<(), Unusable> {
    if size(p) != Some(f.bytes) {
        return Err(Unusable::Missing);
    }
    let stamp = std::fs::read_to_string(stamp_of(p)).ok();
    if stamp.is_some() && stamp == stamp_text(p, f) {
        return Ok(());
    }
    if hash_file(p).as_deref() != Some(f.sha256) {
        return Err(Unusable::Changed(f.name));
    }
    let _ = write_stamp(p, f);
    Ok(())
}

/// The SHA-256 a file was verified with when it was stamped (its `.verified`), if it has a stamp.
pub fn stamped_sha256(p: &Path) -> Option<String> {
    std::fs::read_to_string(stamp_of(p)).ok()?.split_whitespace().next().map(str::to_string)
}

/// The bytes a folder's files take (parts and stamps included), for the room a removal gives back.
pub fn dir_bytes(dir: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    rd.flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => dir_bytes(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

fn disk_failure(e: std::io::Error, need: u64, free: Option<u64>) -> Failure {
    if e.kind() == std::io::ErrorKind::StorageFull {
        Failure::DiskFull { need, free }
    } else {
        Failure::Disk(e.to_string())
    }
}

#[allow(clippy::too_many_arguments)]
fn fetch_one(url: &str, f: &File, path: &Path, fetch: &dyn Fetch, disk: &Disk, cancel: &AtomicBool, progress: &mut dyn FnMut(u64), need: u64, free: Option<u64>) -> Result<(), Failure> {
    let part = part_of(path);
    let mut hasher = Sha256::new();
    let mut have = size(&part).unwrap_or(0);
    if have > f.bytes {
        let _ = std::fs::remove_file(&part);
        have = 0;
    }
    if have > 0 {
        // Resume: hash what is there first, so the whole file is checked at the end.
        let mut r = std::fs::File::open(&part).map_err(|e| Failure::Disk(e.to_string()))?;
        let mut buf = vec![0u8; CHUNK];
        loop {
            let n = r.read(&mut buf).map_err(|e| Failure::Disk(e.to_string()))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
    }
    if have < f.bytes {
        if cancel.load(Ordering::Relaxed) {
            return Err(Failure::Cancelled);
        }
        let (status, mut body) = fetch.get(url, have).map_err(Failure::Network)?;
        let append = match status {
            206 if have > 0 => true,
            200 => {
                // The whole file: start again.
                hasher = Sha256::new();
                have = 0;
                false
            }
            s => return Err(Failure::Server(s)),
        };
        let mut out = (disk.open_part)(&part, append).map_err(|e| disk_failure(e, need, free))?;
        let mut buf = vec![0u8; CHUNK];
        progress(have);
        loop {
            if cancel.load(Ordering::Relaxed) {
                let _ = out.flush();
                return Err(Failure::Cancelled);
            }
            let n = match body.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    let _ = out.flush();
                    return Err(Failure::Network(e.to_string()));
                }
            };
            if have + n as u64 > f.bytes {
                drop(out);
                let _ = std::fs::remove_file(&part);
                return Err(Failure::Damaged(f.name));
            }
            out.write_all(&buf[..n]).map_err(|e| disk_failure(e, need, free))?;
            hasher.update(&buf[..n]);
            have += n as u64;
            progress(have);
        }
        out.flush().map_err(|e| disk_failure(e, need, free))?;
        drop(out);
        if have < f.bytes {
            return Err(Failure::Network(format!("the connection closed after {have} of {} bytes", f.bytes)));
        }
    }
    if hex(&hasher.finalize()) != f.sha256 {
        let _ = std::fs::remove_file(&part);
        return Err(Failure::Damaged(f.name));
    }
    // Synced before the rename, so a crash never leaves the final name on unwritten blocks. Opened for writing: Windows
    // refuses FlushFileBuffers on a handle without write access ("Access denied", found under Wine).
    std::fs::OpenOptions::new().write(true).open(&part).and_then(|h| h.sync_all()).map_err(|e| Failure::Disk(e.to_string()))?;
    std::fs::rename(&part, path).map_err(|e| Failure::Disk(e.to_string()))?;
    write_stamp(path, f)?;
    Ok(())
}

fn hex(d: &[u8]) -> String {
    d.iter().map(|b| format!("{b:02x}")).collect()
}

fn stamp_text(path: &Path, f: &File) -> Option<String> {
    let m = std::fs::metadata(path).ok()?;
    let mtime = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
    Some(format!("{} {} {}\n", f.sha256, m.len(), mtime))
}

fn write_stamp(path: &Path, f: &File) -> Result<(), Failure> {
    let text = stamp_text(path, f).ok_or_else(|| Failure::Disk("the file's time could not be read".into()))?;
    std::fs::write(stamp_of(path), text).map_err(|e| Failure::Disk(e.to_string()))
}

/// Why a model may not be used now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unusable {
    /// Not downloaded (or not finished).
    Missing,
    /// Changed since it was verified, and no longer the pinned file.
    Changed(&'static str),
}

impl Unusable {
    pub fn message(&self, model: &Model) -> String {
        match self {
            Unusable::Missing => format!("{} is not downloaded yet. Download it first ({}).", model.label, model.describe()),
            Unusable::Changed(name) => format!("The file {name} of {} has changed since it was downloaded and will not be used. Remove the model and download it again.", model.label),
        }
    }
}

/// The test before each use: every file present, its size and time as when it was verified, else hashed again in
/// full (a stamp written again when it still matches its pin).
pub fn check(models: &Path, model: &Model) -> Result<PathBuf, Unusable> {
    let dir = model_dir(models, model);
    for f in model.files() {
        let p = dir.join(f.name);
        if size(&p) != Some(f.bytes) {
            return Err(Unusable::Missing);
        }
        let stamp = std::fs::read_to_string(stamp_of(&p)).ok();
        if stamp.is_some() && stamp == stamp_text(&p, &f) {
            continue;
        }
        if hash_file(&p).as_deref() != Some(f.sha256) {
            return Err(Unusable::Changed(f.name));
        }
        let _ = write_stamp(&p, &f);
    }
    Ok(dir.join(model.weights.name))
}

fn hash_file(p: &Path) -> Option<String> {
    let mut r = std::fs::File::open(p).ok()?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; CHUNK];
    loop {
        let n = r.read(&mut buf).ok()?;
        if n == 0 {
            return Some(hex(&h.finalize()));
        }
        h.update(&buf[..n]);
    }
}

/// Removes a model: its folder with every file, part and stamp. The caller stops the helper first (Windows cannot
/// delete a mapped file).
pub fn remove(models: &Path, model: &Model) -> std::io::Result<bool> {
    let dir = model_dir(models, model);
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::local_asr::catalog::{File, Model, QWEN3_ASR_0_6B};
    use std::cell::RefCell;
    use std::collections::HashMap;

    /// A tiny model with real pins over in-memory files.
    pub fn tiny(files: &[(&'static str, &'static [u8])]) -> Model {
        let pin = |(name, body): &(&'static str, &'static [u8])| File { name, bytes: body.len() as u64, sha256: Box::leak(hex(&Sha256::digest(body)).into_boxed_str()) };
        Model { id: "tiny", weights: pin(&files[0]), notices: [pin(&files[1]), pin(&files[2])], ..QWEN3_ASR_0_6B }
    }

    /// A server over in-memory files: honours ranges unless `ignore_range`, breaks a body after `break_after` bytes.
    pub struct Server {
        pub files: HashMap<String, Vec<u8>>,
        pub ignore_range: bool,
        pub break_after: RefCell<Option<usize>>,
        pub status: Option<u16>,
        pub requests: RefCell<Vec<(String, u64)>>,
    }

    impl Server {
        pub fn new(model: &Model, bodies: &[&[u8]]) -> Server {
            let files = model.files().iter().zip(bodies).map(|(f, b)| (model.url(f), b.to_vec())).collect();
            Server { files, ignore_range: false, break_after: RefCell::new(None), status: None, requests: RefCell::new(vec![]) }
        }
    }

    struct Broken(std::io::Cursor<Vec<u8>>, usize);
    impl Read for Broken {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.1 == 0 {
                return Err(std::io::Error::new(std::io::ErrorKind::ConnectionReset, "connection reset"));
            }
            let n = buf.len().min(self.1).min(3);
            let n = self.0.read(&mut buf[..n])?;
            self.1 -= n;
            Ok(n)
        }
    }

    impl Fetch for Server {
        fn get(&self, url: &str, from: u64) -> Result<(u16, Box<dyn Read + '_>), String> {
            self.requests.borrow_mut().push((url.rsplit('/').next().unwrap().to_string(), from));
            if let Some(s) = self.status {
                return Ok((s, Box::new(std::io::empty())));
            }
            let body = self.files.get(url).ok_or("no such file")?.clone();
            let (status, body) = if from > 0 && !self.ignore_range { (206, body[from as usize..].to_vec()) } else { (200, body) };
            match self.break_after.borrow_mut().take() {
                Some(n) => Ok((status, Box::new(Broken(std::io::Cursor::new(body), n)))),
                None => Ok((status, Box::new(std::io::Cursor::new(body)))),
            }
        }
    }

    pub fn plenty(_: &Path) -> Option<u64> {
        Some(u64::MAX / 2)
    }

    pub const REAL: Disk = Disk { free_bytes: &plenty, open_part: &open_part_file };
    const W: &[u8] = b"the weights of a very small model";
    const L: &[u8] = b"licence";
    const N: &[u8] = b"notice";

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("dictation-local-asr-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn run(m: &Model, dir: &Path, s: &Server, disk: &Disk) -> (Result<(), Failure>, Vec<Progress>) {
        let mut seen = vec![];
        let r = download(m, dir, s, disk, &AtomicBool::new(false), &mut |p| seen.push(p));
        (r, seen)
    }

    #[test]
    fn a_download_is_verified_renamed_and_usable() {
        let m = tiny(&[("w.gguf", W), ("LICENSE", L), ("NOTICE", N)]);
        let dir = scratch("ok");
        assert_eq!(state(&dir, &m), State::Missing);
        assert_eq!(check(&dir, &m), Err(Unusable::Missing));
        let s = Server::new(&m, &[W, L, N]);
        let (r, seen) = run(&m, &dir, &s, &REAL);
        r.unwrap();
        assert_eq!(seen.first(), Some(&Progress { done: 0, total: m.download_bytes() }));
        assert_eq!(seen.last(), Some(&Progress { done: m.download_bytes(), total: m.download_bytes() }));
        assert!(seen.windows(2).all(|w| w[0].done <= w[1].done), "progress only grows");
        assert_eq!(state(&dir, &m), State::Ready);
        assert_eq!(check(&dir, &m).unwrap(), weights_path(&dir, &m));
        assert!(!part_of(&weights_path(&dir, &m)).exists());
        // A second download fetches nothing.
        let before = s.requests.borrow().len();
        run(&m, &dir, &s, &REAL).0.unwrap();
        assert_eq!(s.requests.borrow().len(), before);
        assert!(remove(&dir, &m).unwrap());
        assert_eq!(state(&dir, &m), State::Missing);
        assert!(!remove(&dir, &m).unwrap());
    }

    #[test]
    fn a_bad_checksum_is_deleted_and_never_used() {
        let m = tiny(&[("w.gguf", W), ("LICENSE", L), ("NOTICE", N)]);
        let dir = scratch("bad");
        // Same length, one byte different.
        let mut evil = W.to_vec();
        evil[3] ^= 1;
        let s = Server::new(&m, &[&evil, L, N]);
        assert_eq!(run(&m, &dir, &s, &REAL).0, Err(Failure::Damaged("w.gguf")));
        let w = weights_path(&dir, &m);
        assert!(!w.exists() && !part_of(&w).exists(), "neither the final name nor the part is left");
        assert_eq!(check(&dir, &m), Err(Unusable::Missing));
        // A server that sends more than the pinned size is refused as soon as it does.
        let s = Server::new(&m, &[&[W, b"!"].concat(), L, N]);
        assert_eq!(run(&m, &dir, &s, &REAL).0, Err(Failure::Damaged("w.gguf")));
        assert!(Failure::Damaged("w.gguf").message().contains("damaged and has been deleted"));
    }

    #[test]
    fn an_interrupted_download_resumes_with_a_range_and_is_checked_whole() {
        let m = tiny(&[("w.gguf", W), ("LICENSE", L), ("NOTICE", N)]);
        let dir = scratch("resume");
        let s = Server::new(&m, &[W, L, N]);
        *s.break_after.borrow_mut() = Some(10);
        let r = run(&m, &dir, &s, &REAL).0;
        assert!(matches!(r, Err(Failure::Network(ref why)) if why.contains("connection reset")), "{r:?}");
        assert_eq!(size(&part_of(&weights_path(&dir, &m))), Some(10));
        assert_eq!(state(&dir, &m), State::Partial { done: 10, total: m.download_bytes() });
        run(&m, &dir, &s, &REAL).0.unwrap();
        assert_eq!(s.requests.borrow()[1], ("w.gguf".into(), 10), "the second request asks for the rest");
        assert_eq!(check(&dir, &m).unwrap(), weights_path(&dir, &m));
        // A server that ignores the range sends the whole file: still right.
        let dir = scratch("norange");
        let mut s = Server::new(&m, &[W, L, N]);
        s.ignore_range = true;
        *s.break_after.borrow_mut() = Some(7);
        assert!(run(&m, &dir, &s, &REAL).0.is_err());
        run(&m, &dir, &s, &REAL).0.unwrap();
        assert_eq!(state(&dir, &m), State::Ready);
        // A body that just ends early keeps the part too.
        let dir = scratch("short");
        let mut short = Server::new(&m, &[W, L, N]);
        short.files.insert(m.url(&m.weights), W[..5].to_vec());
        assert!(matches!(run(&m, &dir, &short, &REAL).0, Err(Failure::Network(ref why)) if why.contains("after 5 of")));
    }

    #[test]
    fn a_full_disk_is_refused_before_and_during() {
        let m = tiny(&[("w.gguf", W), ("LICENSE", L), ("NOTICE", N)]);
        let dir = scratch("full");
        let s = Server::new(&m, &[W, L, N]);
        let little = |_: &Path| Some(1000);
        let before = Disk { free_bytes: &little, open_part: &open_part_file };
        let r = run(&m, &dir, &s, &before).0;
        assert_eq!(r, Err(Failure::DiskFull { need: m.download_bytes() + MARGIN_BYTES, free: Some(1000) }));
        assert!(s.requests.borrow().is_empty(), "nothing fetched");
        assert!(r.unwrap_err().message().starts_with("Not enough room on the disk: the download needs 67 MB and 0 MB is free."));
        // The disk fills while writing (the system said there was room).
        struct Fills(usize);
        impl Write for Fills {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                if self.0 < b.len() {
                    return Err(std::io::Error::from(std::io::ErrorKind::StorageFull));
                }
                self.0 -= b.len();
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let fills = |_: &Path, _: bool| -> std::io::Result<Box<dyn Write>> { Ok(Box::new(Fills(4))) };
        let during = Disk { free_bytes: &|_: &Path| None, open_part: &fills };
        let r = run(&m, &dir, &s, &during).0;
        assert!(matches!(r, Err(Failure::DiskFull { free: None, .. })), "{r:?}");
        assert!(r.unwrap_err().message().starts_with("The disk is full"));
        assert_ne!(state(&dir, &m), State::Ready);
    }

    #[test]
    fn cancel_keeps_the_part_and_server_errors_are_named() {
        let m = tiny(&[("w.gguf", W), ("LICENSE", L), ("NOTICE", N)]);
        let dir = scratch("cancel");
        let s = Server::new(&m, &[W, L, N]);
        let cancel = AtomicBool::new(false);
        let mut calls = 0;
        let r = download(&m, &dir, &s, &REAL, &cancel, &mut |_| {
            calls += 1;
            if calls == 2 {
                cancel.store(true, Ordering::Relaxed);
            }
        });
        assert_eq!(r, Err(Failure::Cancelled));
        assert!(Failure::Cancelled.message().contains("continues from there"));
        assert_ne!(state(&dir, &m), State::Ready);
        let mut down = Server::new(&m, &[W, L, N]);
        down.status = Some(503);
        assert_eq!(run(&m, &scratch("503"), &down, &REAL).0, Err(Failure::Server(503)));
    }

    #[test]
    fn a_model_copied_in_by_hand_is_checked_and_kept_not_fetched_again() {
        let m = tiny(&[("w.gguf", W), ("LICENSE", L), ("NOTICE", N)]);
        let dir = scratch("byhand");
        std::fs::create_dir_all(model_dir(&dir, &m)).unwrap();
        std::fs::write(weights_path(&dir, &m), W).unwrap();
        let s = Server::new(&m, &[W, L, N]);
        run(&m, &dir, &s, &REAL).0.unwrap();
        let asked: Vec<String> = s.requests.borrow().iter().map(|(n, _)| n.clone()).collect();
        assert_eq!(asked, ["LICENSE", "NOTICE"], "the weights in place were hashed, not fetched");
        // A wrong file of the right size in place is fetched again (through its part, then renamed over it).
        let dir = scratch("byhand-wrong");
        std::fs::create_dir_all(model_dir(&dir, &m)).unwrap();
        let mut evil = W.to_vec();
        evil[1] ^= 1;
        std::fs::write(weights_path(&dir, &m), &evil).unwrap();
        run(&m, &dir, &Server::new(&m, &[W, L, N]), &REAL).0.unwrap();
        assert_eq!(std::fs::read(weights_path(&dir, &m)).unwrap(), W);
    }

    #[test]
    fn a_file_changed_after_its_download_is_hashed_again_and_refused() {
        let m = tiny(&[("w.gguf", W), ("LICENSE", L), ("NOTICE", N)]);
        let dir = scratch("changed");
        run(&m, &dir, &Server::new(&m, &[W, L, N]), &REAL).0.unwrap();
        let w = weights_path(&dir, &m);
        // Same size, other bytes, a newer time: the stamp no longer matches, the hash decides.
        let mut evil = W.to_vec();
        evil[0] ^= 1;
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&w, &evil).unwrap();
        assert_eq!(check(&dir, &m), Err(Unusable::Changed("w.gguf")));
        assert!(Unusable::Changed("w.gguf").message(&m).contains("Remove the model and download it again"));
        // Put back (a restore from a backup): the hash matches again, so it is usable and stamped anew.
        std::fs::write(&w, W).unwrap();
        assert_eq!(check(&dir, &m).unwrap(), w);
    }
}
