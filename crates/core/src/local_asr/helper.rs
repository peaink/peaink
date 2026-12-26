//! The engine's helper program, downloaded with the model when the person chooses the engine, never part of the app's
//! own download (the engine plan's answer 5: engines "will not be part of the installation or running runtime at all"
//! unless chosen; stage 2, 2026-12-25).
//!
//! WHERE FROM. Our own public release's assets: `https://github.com/<org>/<repo>/releases/download/v<version>/<asset>`,
//! the release of exactly this app's version. The asset is the helper itself (not an archive), so the pin is the file
//! that runs.
//!
//! THE PIN. The asset's name, size and SHA-256, written into the app by its release ([`Pin`]): on Windows and Linux
//! at compile time (`DICTATION_LOCAL_ASR_HELPER_PIN`, the release builds the helper first); on the Mac in the bundle's
//! `Contents/Resources/local-asr-helper.pin`, written by the release's sign job after it signed the helper and before
//! it signs the bundle, so the bundle's seal covers it (the signed helper's SHA-256 exists only after signing, after
//! the app binary is built). Either way the pin is as trustworthy as the app itself. A build without a pin (every
//! build but a release that offers the engine) cannot download a helper: it uses one beside the app, if any
//! ([`super::choice::helper_path`]).
//!
//! IN STEP ACROSS APP UPDATES. The downloaded helper is `<state folder>/local-asr/bin/<helper>`, its `.verified` stamp
//! holding the SHA-256 it was checked against, and `bin/version` the app version it came with. [`status`] compares
//! the stamp with this app's pin:
//! - the same SHA-256: [`Status::Current`];
//! - another (the app was updated since): [`Status::Stale`]. It is still used while it speaks this app's protocol
//!   (the engine checks the helper's first line and refuses another protocol with a sentence that says how to update
//!   it), and the engine's screen offers the update (a few MB), so an app update never breaks dictation silently and
//!   never downloads anything the person did not ask for;
//! - the file changed since it was checked: [`Status::Changed`], never run.
//!
//! The download is the model's ([`super::download::download_file`]): the room checked first, a `.part` hashed as it is
//! written and resumed after an interruption, the pin checked before the rename. Each pin downloads into a folder of
//! its own (`bin/dl-<sha256 prefix>/`), so a part left by an older pin is never resumed into a newer file.

use super::catalog::File;
use super::choice::HELPER;
use super::download::{self, Disk, Failure, Fetch, Progress, Unusable};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// The build-time variable a release sets (Windows and Linux).
pub const PIN_VAR: &str = "DICTATION_LOCAL_ASR_HELPER_PIN";
const COMPILED: Option<&str> = option_env!("DICTATION_LOCAL_ASR_HELPER_PIN");
/// The pin's file in the Mac bundle's `Contents/Resources`.
pub const BUNDLE_PIN: &str = "local-asr-helper.pin";
/// This app's version, the release the helper is fetched from.
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The helper this app takes: the release asset's name, its size and SHA-256 (lowercase hex).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pin {
    pub asset: String,
    pub bytes: u64,
    pub sha256: String,
}

/// Reads a pin: one line `<asset> <bytes> <sha256>`; blank lines and `#` comments are skipped.
pub fn parse(text: &str) -> Result<Pin, String> {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#')).ok_or("the pin is empty")?;
    let f: Vec<&str> = line.split_whitespace().collect();
    let [asset, bytes, sha256] = f[..] else { return Err(format!("the pin needs `<asset> <bytes> <sha256>`, found {} fields", f.len())) };
    if asset.contains('/') || asset.contains('\\') || asset.starts_with('.') {
        return Err(format!("the pin's asset name {asset:?} is not a plain file name"));
    }
    let bytes: u64 = bytes.parse().map_err(|_| format!("the pin's size {bytes:?} is not a number"))?;
    if bytes == 0 {
        return Err("the pin's size is 0".into());
    }
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) {
        return Err("the pin's SHA-256 is not 64 lowercase hex digits".into());
    }
    Ok(Pin { asset: asset.into(), bytes, sha256: sha256.into() })
}

/// This app's pin: the compiled one, else (the Mac) the bundle's file beside `exe`'s `Contents/MacOS`. None for a
/// build without one, or a pin that does not read (logged by the caller as "no helper to download").
pub fn pin(exe: &Path) -> Option<Pin> {
    if let Some(text) = COMPILED {
        return parse(text).ok();
    }
    let dir = exe.parent()?;
    if dir.file_name()? != "MacOS" {
        return None;
    }
    parse(&std::fs::read_to_string(dir.parent()?.join("Resources").join(BUNDLE_PIN)).ok()?).ok()
}

/// The asset's URL in this app's own release.
pub fn url(pin: &Pin) -> String {
    use crate::brand::{GITHUB_ORG, GITHUB_REPO, TAG_PREFIX};
    format!("https://github.com/{GITHUB_ORG}/{GITHUB_REPO}/releases/download/{TAG_PREFIX}{APP_VERSION}/{}", pin.asset)
}

/// `<models>/bin`.
pub fn bin_dir(models: &Path) -> PathBuf {
    models.join("bin")
}

/// Where the downloaded helper is.
pub fn path(models: &Path) -> PathBuf {
    bin_dir(models).join(HELPER)
}

fn version_file(models: &Path) -> PathBuf {
    bin_dir(models).join("version")
}

fn file_of(pin: &Pin) -> File {
    File { name: HELPER, bytes: pin.bytes, sha256: Box::leak(pin.sha256.clone().into_boxed_str()) }
}

/// The downloaded helper, against this app's pin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// None is downloaded.
    Missing,
    /// The one this app's pin names.
    Current,
    /// One checked by another version of the app (`from`, when it says): used while it speaks this app's protocol.
    Stale { from: Option<String> },
    /// The file changed since it was checked: never run.
    Changed,
}

/// The helper as it is on disk now, against `pin` (None: this build has no pin, so an intact helper counts as stale).
pub fn status(models: &Path, pin: Option<&Pin>) -> Status {
    let p = path(models);
    let Some(stamped) = download::stamped_sha256(&p) else {
        return if p.exists() { Status::Changed } else { Status::Missing };
    };
    let bytes = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
    let own = File { name: HELPER, bytes, sha256: Box::leak(stamped.clone().into_boxed_str()) };
    match download::check_file(&p, &own) {
        Err(Unusable::Missing) => return Status::Missing,
        Err(Unusable::Changed(_)) => return Status::Changed,
        Ok(()) => {}
    }
    match pin {
        Some(pin) if pin.sha256 == stamped && pin.bytes == bytes => Status::Current,
        _ => Status::Stale { from: std::fs::read_to_string(version_file(models)).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) },
    }
}

/// The downloaded helper's path when it may run (current or stale but intact), else None.
pub fn usable(models: &Path, pin: Option<&Pin>) -> Option<PathBuf> {
    matches!(status(models, pin), Status::Current | Status::Stale { .. }).then(|| path(models))
}

/// The bytes still to fetch for the helper (0 when the current one is in place), counting a part already fetched.
pub fn to_fetch(models: &Path, pin: &Pin) -> u64 {
    if status(models, Some(pin)) == Status::Current {
        return 0;
    }
    let part = dl_dir(models, pin).join(format!("{HELPER}.part"));
    pin.bytes - std::fs::metadata(part).map(|m| m.len()).unwrap_or(0).min(pin.bytes)
}

fn dl_dir(models: &Path, pin: &Pin) -> PathBuf {
    bin_dir(models).join(format!("dl-{}", &pin.sha256[..16]))
}

/// Fetches this app's helper from its release into `bin/` (replacing a stale or changed one), with progress across the
/// helper's bytes. The caller stops a running helper first (Windows cannot replace a running program).
pub fn download(models: &Path, pin: &Pin, fetch: &dyn Fetch, disk: &Disk, cancel: &AtomicBool, progress: &mut dyn FnMut(Progress)) -> Result<(), Failure> {
    if status(models, Some(pin)) == Status::Current {
        progress(Progress { done: pin.bytes, total: pin.bytes });
        return Ok(());
    }
    let f = file_of(pin);
    let dl = dl_dir(models, pin);
    download::download_file(&dl, &f, &url(pin), fetch, disk, cancel, progress)?;
    let fresh = dl.join(HELPER);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fresh, std::fs::Permissions::from_mode(0o755)).map_err(|e| Failure::Disk(e.to_string()))?;
    }
    let dst = path(models);
    let stamp = |p: &Path| {
        let mut s = p.as_os_str().to_owned();
        s.push(".verified");
        PathBuf::from(s)
    };
    let _ = std::fs::remove_file(&dst);
    let _ = std::fs::remove_file(stamp(&dst));
    std::fs::rename(&fresh, &dst).map_err(|e| Failure::Disk(e.to_string()))?;
    std::fs::rename(stamp(&fresh), stamp(&dst)).map_err(|e| Failure::Disk(e.to_string()))?;
    std::fs::write(version_file(models), format!("{APP_VERSION}\n")).map_err(|e| Failure::Disk(e.to_string()))?;
    let _ = std::fs::remove_dir_all(&dl);
    Ok(())
}

/// Removes the downloaded helper and every part, giving back the bytes it took. The caller stops it first.
pub fn remove(models: &Path) -> std::io::Result<u64> {
    let dir = bin_dir(models);
    let freed = download::dir_bytes(&dir);
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => Ok(freed),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::local_asr::download::tests::{plenty, REAL};
    use sha2::{Digest, Sha256};
    use std::cell::RefCell;
    use std::io::Read;

    pub fn pin_of(body: &[u8]) -> Pin {
        Pin { asset: format!("helper-{}", body.len()), bytes: body.len() as u64, sha256: Sha256::digest(body).iter().map(|b| format!("{b:02x}")).collect() }
    }

    /// Our release's server: serves each pin's asset at its URL, ranges honoured, optionally broken after n bytes.
    pub struct Release {
        pub assets: Vec<(Pin, Vec<u8>)>,
        pub break_after: RefCell<Option<usize>>,
        pub requests: RefCell<Vec<(String, u64)>>,
    }

    impl Fetch for Release {
        fn get(&self, u: &str, from: u64) -> Result<(u16, Box<dyn Read + '_>), String> {
            self.requests.borrow_mut().push((u.to_string(), from));
            let Some((_, body)) = self.assets.iter().find(|(p, _)| url(p) == u) else { return Ok((404, Box::new(std::io::empty()))) };
            let mut b = if from > 0 { body[from as usize..].to_vec() } else { body.clone() };
            if let Some(n) = self.break_after.borrow_mut().take() {
                b.truncate(n);
                return Ok((if from > 0 { 206 } else { 200 }, Box::new(std::io::Cursor::new(b).chain(Failing))));
            }
            Ok((if from > 0 { 206 } else { 200 }, Box::new(std::io::Cursor::new(b))))
        }
    }

    struct Failing;
    impl Read for Failing {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::new(std::io::ErrorKind::ConnectionReset, "connection reset"))
        }
    }

    pub fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("dictation-helper-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn get(models: &Path, pin: &Pin, r: &Release) -> Result<(), Failure> {
        download(models, pin, r, &REAL, &AtomicBool::new(false), &mut |_| {})
    }

    #[test]
    fn a_pin_reads_one_line_and_refuses_anything_else() {
        let p = parse("# the helper\nvanspeak-1.0.0-helper 4900000 f081b2d5e23bd669d92cc331d722a8a0681943b8e6f34b48996fd5c319b5acd8\n").unwrap();
        assert_eq!((p.asset.as_str(), p.bytes), ("vanspeak-1.0.0-helper", 4_900_000));
        assert!(parse("").is_err());
        assert!(parse("a 1").unwrap_err().contains("found 2 fields"));
        assert!(parse("../a 1 f081b2d5e23bd669d92cc331d722a8a0681943b8e6f34b48996fd5c319b5acd8").unwrap_err().contains("plain file name"));
        assert!(parse("a x f081b2d5e23bd669d92cc331d722a8a0681943b8e6f34b48996fd5c319b5acd8").unwrap_err().contains("not a number"));
        assert!(parse("a 1 F081B2D5E23BD669D92CC331D722A8A0681943B8E6F34B48996FD5C319B5ACD8").unwrap_err().contains("lowercase hex"));
    }

    #[test]
    fn the_url_is_this_versions_release() {
        let p = pin_of(b"x");
        assert_eq!(url(&p), format!("https://github.com/{}/{}/releases/download/{}{APP_VERSION}/helper-1", crate::brand::GITHUB_ORG, crate::brand::GITHUB_REPO, crate::brand::TAG_PREFIX));
    }

    #[test]
    fn a_mac_bundles_pin_is_read_from_its_resources() {
        let d = scratch("bundle");
        let macos = d.join("A.app/Contents/MacOS");
        std::fs::create_dir_all(&macos).unwrap();
        std::fs::create_dir_all(d.join("A.app/Contents/Resources")).unwrap();
        if COMPILED.is_none() {
            assert_eq!(pin(&macos.join("dictation")), None);
            std::fs::write(d.join("A.app/Contents/Resources").join(BUNDLE_PIN), "h 3 f081b2d5e23bd669d92cc331d722a8a0681943b8e6f34b48996fd5c319b5acd8\n").unwrap();
            assert_eq!(pin(&macos.join("dictation")).unwrap().bytes, 3);
            assert_eq!(pin(&d.join("dictation")), None, "only a bundle's Contents/MacOS has Resources");
        }
    }

    #[test]
    fn the_helper_is_fetched_checked_made_runnable_and_current() {
        let models = scratch("fetch");
        let body = b"#!/bin/sh\necho a helper\n".to_vec();
        let p = pin_of(&body);
        let r = Release { assets: vec![(p.clone(), body.clone())], break_after: RefCell::new(None), requests: RefCell::new(vec![]) };
        assert_eq!(status(&models, Some(&p)), Status::Missing);
        assert_eq!(to_fetch(&models, &p), p.bytes);
        get(&models, &p, &r).unwrap();
        assert_eq!(std::fs::read(path(&models)).unwrap(), body);
        assert_eq!(status(&models, Some(&p)), Status::Current);
        assert_eq!(usable(&models, Some(&p)), Some(path(&models)));
        assert_eq!(to_fetch(&models, &p), 0);
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(path(&models)).unwrap().permissions()) & 0o111, 0o111);
        get(&models, &p, &r).unwrap();
        assert_eq!(r.requests.borrow().len(), 1, "a current helper is not fetched again");
    }

    #[test]
    fn a_wrong_helper_is_deleted_and_never_installed() {
        let models = scratch("wrong");
        let p = pin_of(b"the real helper");
        let r = Release { assets: vec![(p.clone(), b"a tampered body".to_vec())], break_after: RefCell::new(None), requests: RefCell::new(vec![]) };
        assert_eq!(get(&models, &p, &r), Err(Failure::Damaged(HELPER)));
        assert_eq!(status(&models, Some(&p)), Status::Missing);
        assert!(!path(&models).exists());
    }

    #[test]
    fn an_interrupted_helper_download_resumes() {
        let models = scratch("resume");
        let body = vec![7u8; 1000];
        let p = pin_of(&body);
        let r = Release { assets: vec![(p.clone(), body.clone())], break_after: RefCell::new(Some(400)), requests: RefCell::new(vec![]) };
        assert!(matches!(get(&models, &p, &r), Err(Failure::Network(_))));
        assert_eq!(to_fetch(&models, &p), 600);
        get(&models, &p, &r).unwrap();
        assert_eq!(r.requests.borrow()[1].1, 400, "the second request asks from where the first stopped");
        assert_eq!(status(&models, Some(&p)), Status::Current);
    }

    #[test]
    fn after_an_app_update_the_old_helper_is_stale_until_updated() {
        let models = scratch("update");
        let old = b"helper of the previous version".to_vec();
        let new = b"helper of this version".to_vec();
        let (po, pn) = (pin_of(&old), pin_of(&new));
        let r = Release { assets: vec![(po.clone(), old), (pn.clone(), new.clone())], break_after: RefCell::new(None), requests: RefCell::new(vec![]) };
        get(&models, &po, &r).unwrap();
        std::fs::write(version_file(&models), "1.0.0\n").unwrap();
        assert_eq!(status(&models, Some(&pn)), Status::Stale { from: Some("1.0.0".into()) });
        assert_eq!(usable(&models, Some(&pn)), Some(path(&models)), "a stale helper still runs (the engine checks its protocol)");
        assert_eq!(status(&models, None), Status::Stale { from: Some("1.0.0".into()) }, "a build without a pin cannot call any helper current");
        assert_eq!(to_fetch(&models, &pn), pn.bytes);
        get(&models, &pn, &r).unwrap();
        assert_eq!(std::fs::read(path(&models)).unwrap(), new);
        assert_eq!(status(&models, Some(&pn)), Status::Current);
        assert_eq!(std::fs::read_to_string(version_file(&models)).unwrap().trim(), APP_VERSION);
    }

    #[test]
    fn a_changed_helper_is_never_run_and_removal_gives_the_room_back() {
        let models = scratch("changed");
        let body = vec![1u8; 5000];
        let p = pin_of(&body);
        let r = Release { assets: vec![(p.clone(), body)], break_after: RefCell::new(None), requests: RefCell::new(vec![]) };
        get(&models, &p, &r).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let mut b = std::fs::read(path(&models)).unwrap();
        b[0] = 2;
        std::fs::write(path(&models), b).unwrap();
        assert_eq!(status(&models, Some(&p)), Status::Changed);
        assert_eq!(usable(&models, Some(&p)), None);
        let freed = remove(&models).unwrap();
        assert!(freed >= 5000, "{freed}");
        assert_eq!(status(&models, Some(&p)), Status::Missing);
        assert_eq!(remove(&models).unwrap(), 0);
        let _ = plenty;
    }

    #[test]
    fn a_full_disk_is_refused_before_the_helper_is_fetched() {
        let models = scratch("full");
        let p = pin_of(&[0u8; 100]);
        let r = Release { assets: vec![(p.clone(), vec![0u8; 100])], break_after: RefCell::new(None), requests: RefCell::new(vec![]) };
        let tiny = |_: &Path| Some(10u64);
        let disk = Disk { free_bytes: &tiny, open_part: &download::open_part_file };
        assert!(matches!(download(&models, &p, &r, &disk, &AtomicBool::new(false), &mut |_| {}), Err(Failure::DiskFull { .. })));
        assert!(r.requests.borrow().is_empty());
    }
}
