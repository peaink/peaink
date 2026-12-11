//! Where the settings folder is, and how a settings folder kept in a cloud drive is read safely
//! (a person keeps their own files in the app's settings folder; to use them on several computers
//! they make that folder a private git clone or put it in a cloud drive and choose it in the app).
//!
//! WHERE (one precedence chain, every system):
//! 1. `DICTATION_CONFIG_DIR`, the one environment override (a scratch copy, a test, a launcher);
//! 2. the app's own setting: the file `settings-folder` in the **state folder** (one line, the
//!    folder's path; `~/` is the home folder), written by `dictation config folder set` and by the
//!    pill menu's "Settings folder…". It lives in the state folder because the settings folder
//!    cannot say where it is itself;
//! 3. the system's default (`~/.config/dictation` on the Mac and Linux, the app's data folder on
//!    Windows).
//!
//! A chosen folder that is missing (a cloud drive not mounted yet at login, a disconnected disk) is
//! still the settings folder: nothing falls back to the default, which would silently swap in other
//! settings. The app runs on what it last read (or the built-in defaults at a start), says why, and
//! reads the folder again once it appears.
//!
//! CLOUD DRIVES (iCloud Drive, OneDrive, Google Drive, Dropbox, Syncthing). Three things go wrong,
//! and none may crash the app or lose the last good set:
//! - **A file that is not on this computer yet.** iCloud Drive leaves a hidden stub
//!   `.<name>.icloud` in place of a file it has not downloaded; reading it is [`Read::Unavailable`],
//!   never "missing" (which would drop the person's entries). OneDrive, Google Drive and Dropbox show
//!   the real name and download on read; a read that fails (offline) is an I/O error, which every
//!   loader already turns into "keep the last good set". [`not_local`] says when a file is only a
//!   placeholder, for `config check`.
//! - **A sync-conflict copy.** Each service writes the losing side beside the file under another
//!   name ([`conflict_copy_of`]): Syncthing `x.sync-conflict-<date>-<time>-<id>.toml`, Dropbox and
//!   Nextcloud `x (… conflicted copy …).toml`, iCloud `x 2.toml`, Google Drive `x (1).toml`, OneDrive
//!   `x-<COMPUTER>.toml`. The app never reads a copy as a setting; it reports each one so the person
//!   can compare and delete one.
//! - **A half-written file.** A parse error, an emptied file or a vanished file already keeps the
//!   live set ([`crate::kept`], [`crate::last_good`]).

use std::path::{Path, PathBuf};

/// The one environment variable that moves the settings folder.
pub const ENV: &str = "DICTATION_CONFIG_DIR";
/// The app's setting, a file in the state folder.
pub const SETTING_FILE: &str = "settings-folder";
/// The pill menu's item that opens the system's folder picker, the same words on every system.
pub const MENU: &str = "Settings folder\u{2026}";

/// Who chose the settings folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Env,
    Setting,
    Default,
}

/// The settings folder in force.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsFolder {
    pub dir: PathBuf,
    pub source: Source,
    /// A setting that could not be used (unreadable, relative), already worded; the default applies.
    pub problem: Option<String>,
}

/// `~/x` under `home`; anything else as it is.
fn expand(p: &str, home: &Path) -> PathBuf {
    match p.strip_prefix("~/").or_else(|| p.strip_prefix("~\\")) {
        Some(rest) => home.join(rest),
        None if p == "~" => home.to_path_buf(),
        None => PathBuf::from(p),
    }
}

/// The settings folder: `env` (the value of [`ENV`], if set and not empty), else the setting in
/// `state_dir`, else `default`.
pub fn resolve(env: Option<PathBuf>, state_dir: &Path, default: PathBuf, home: &Path) -> SettingsFolder {
    if let Some(d) = env.filter(|d| !d.as_os_str().is_empty()) {
        return SettingsFolder { dir: d, source: Source::Env, problem: None };
    }
    let file = state_dir.join(SETTING_FILE);
    match std::fs::read_to_string(&file) {
        Ok(t) => {
            let line = t.lines().next().unwrap_or("").trim();
            if line.is_empty() {
                return SettingsFolder { dir: default, source: Source::Default, problem: None };
            }
            let dir = expand(line, home);
            if dir.is_relative() {
                let problem = Some(format!("{}: `{line}` is not a full path (the default settings folder applies)", file.display()));
                return SettingsFolder { dir: default, source: Source::Default, problem };
            }
            SettingsFolder { dir, source: Source::Setting, problem: None }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => SettingsFolder { dir: default, source: Source::Default, problem: None },
        Err(e) => SettingsFolder { dir: default, source: Source::Default, problem: Some(format!("{}: {e} (the default settings folder applies)", file.display())) },
    }
}

/// Writes the setting: `dir` (an existing folder) becomes the settings folder at the app's next
/// start. Stored with `~/` when under `home`, so a home folder that moves keeps it. Returns the
/// folder as stored.
pub fn set(state_dir: &Path, dir: &Path, home: &Path) -> Result<String, String> {
    if !dir.is_absolute() {
        return Err(format!("{}: give the full path of a folder", dir.display()));
    }
    if !dir.is_dir() {
        return Err(format!("{}: no such folder (make it first: a git clone or a folder in your cloud drive)", dir.display()));
    }
    if dir.starts_with(state_dir) {
        return Err(format!("{}: the settings folder cannot be inside the app's state folder {}", dir.display(), state_dir.display()));
    }
    let stored = match dir.strip_prefix(home) {
        Ok(rest) if !rest.as_os_str().is_empty() => format!("~/{}", rest.to_string_lossy().replace('\\', "/")),
        _ => dir.display().to_string(),
    };
    write_atomic(&state_dir.join(SETTING_FILE), format!("{stored}\n").as_bytes()).map_err(|e| format!("{}: {e}", state_dir.join(SETTING_FILE).display()))?;
    Ok(stored)
}

/// Removes the setting (the default settings folder applies at the next start). Whether there was one.
pub fn reset(state_dir: &Path) -> Result<bool, String> {
    match std::fs::remove_file(state_dir.join(SETTING_FILE)) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("{}: {e}", state_dir.join(SETTING_FILE).display())),
    }
}

/// Writes `bytes` to `p` through a temporary file in the same folder and a rename, so a reader (or
/// a sync client) never sees half a file.
pub fn write_atomic(p: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = p.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, p).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

// ── the app's own files, out of the settings folder ──────────────────────────

/// What [`move_state`] did, item by item (names relative to the two folders).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct StateMove {
    pub moved: Vec<String>,
    /// Already in the state folder and absent from the settings folder: nothing to do.
    pub in_place: Vec<String>,
    /// In both folders with different contents: left alone, for a person to decide.
    pub refused: Vec<String>,
}

/// The adopt record (`dictation config adopt`), kept in the state folder on every system.
pub const ADOPT_RECORD: &str = "adopted.json";

/// Moves the app's own files `names` (files or folders the app wrote: the sign-in, keys, records)
/// from `settings` into `state` (a settings folder that is a git clone
/// or a cloud-drive folder holds only the person's files). Only these names are ever touched; a name
/// already in the state folder is never overwritten (identical bytes: the settings copy is removed;
/// different: refused). `revert` moves them back (for a rollback to a build that reads them from the
/// settings folder). `apply` false: the report only. Never fails as a whole: each item is reported.
pub fn move_state(settings: &Path, state: &Path, names: &[&str], apply: bool, revert: bool) -> StateMove {
    let mut r = StateMove::default();
    if same_folder(settings, state) {
        return r;
    }
    let (from, to) = if revert { (state, settings) } else { (settings, state) };
    for name in names {
        let (src, dst) = (from.join(name), to.join(name));
        if std::fs::symlink_metadata(&src).is_err() {
            if std::fs::symlink_metadata(&dst).is_ok() {
                r.in_place.push(name.to_string());
            }
            continue;
        }
        if std::fs::symlink_metadata(&dst).is_ok() {
            if src.is_file() && dst.is_file() && std::fs::read(&src).ok() == std::fs::read(&dst).ok() {
                if apply {
                    let _ = std::fs::remove_file(&src);
                }
                r.moved.push(name.to_string());
            } else {
                r.refused.push(format!("{name}: in both {} and {} with different contents (keep one, remove the other)", from.display(), to.display()));
            }
            continue;
        }
        if apply {
            if let Err(e) = make_private_dir(to).and_then(|_| move_path(&src, &dst)) {
                r.refused.push(format!("{name}: {e}"));
                continue;
            }
        }
        r.moved.push(name.to_string());
    }
    r
}

fn same_folder(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(x), Ok(y)) if x == y)
}

/// The state folder, made readable by this user only (it holds the sign-in).
fn make_private_dir(d: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(d)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut p = std::fs::metadata(d)?.permissions();
        if p.mode() & 0o077 != 0 {
            p.set_mode(0o700);
            std::fs::set_permissions(d, p)?;
        }
    }
    Ok(())
}

/// A rename, or a copy then a removal across volumes (a settings folder on another disk).
fn move_path(src: &Path, dst: &Path) -> std::io::Result<()> {
    match std::fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(_) => {
            copy_all(src, dst)?;
            if src.is_dir() {
                std::fs::remove_dir_all(src)
            } else {
                std::fs::remove_file(src)
            }
        }
    }
}

fn copy_all(src: &Path, dst: &Path) -> std::io::Result<()> {
    if src.is_dir() {
        std::fs::create_dir_all(dst)?;
        std::fs::set_permissions(dst, std::fs::metadata(src)?.permissions())?;
        for e in std::fs::read_dir(src)? {
            let e = e?;
            copy_all(&e.path(), &dst.join(e.file_name()))?;
        }
        Ok(())
    } else {
        std::fs::copy(src, dst).map(|_| ())
    }
}

// ── reading a settings file in a folder a cloud drive may hold ───────────────

/// One settings file, read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Read {
    Text(String),
    /// No such file (the built-in defaults, or nothing, apply).
    Missing,
    /// The file is there but not on this computer yet (iCloud Drive's stub), or could not be read.
    /// Never "missing": the caller keeps what it has.
    Unavailable(String),
}

/// The iCloud Drive stub that stands for `name` while it is not downloaded.
pub fn icloud_stub(name: &str) -> String {
    format!(".{name}.icloud")
}

/// Reads `p` as a settings file (see [`Read`]).
pub fn read(p: &Path) -> Read {
    match std::fs::read(p) {
        Ok(b) => match String::from_utf8(b) {
            Ok(t) => Read::Text(t),
            Err(_) => Read::Unavailable(format!("{}: not UTF-8 text", p.display())),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let stub = p.file_name().map(|n| p.with_file_name(icloud_stub(&n.to_string_lossy())));
            if stub.as_deref().is_some_and(Path::exists) {
                Read::Unavailable(format!("{}: in iCloud Drive but not downloaded to this computer yet (keep the folder downloaded: Finder > Keep Downloaded)", p.display()))
            } else {
                Read::Missing
            }
        }
        Err(e) => Read::Unavailable(format!("{}: {e}", p.display())),
    }
}

/// Whether `p` is a cloud placeholder whose bytes are not on this computer (macOS: the dataless flag
/// File Provider sets for iCloud Drive, Dropbox and Google Drive "online-only" files; Windows: the
/// recall-on-access attributes OneDrive and other cloud files set). A read of such a file waits for
/// the download and fails offline; `config check` warns, so the person can keep the folder on the
/// computer.
pub fn not_local(p: &Path) -> bool {
    let Ok(m) = std::fs::symlink_metadata(p) else { return false };
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        const SF_DATALESS: u32 = 0x4000_0000;
        m.st_flags() & SF_DATALESS != 0
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const OFFLINE: u32 = 0x1000;
        const RECALL_ON_OPEN: u32 = 0x4_0000;
        const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
        m.file_attributes() & (OFFLINE | RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS) != 0
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = m;
        false
    }
}

/// When `name` is a sync service's conflict copy of another file, that file's name. `siblings` are
/// the other names in the same folder (`x 2.toml` and `x (1).toml` count only beside `x.toml`);
/// `computer` is this computer's name (OneDrive's `x-<COMPUTER>.toml`).
pub fn conflict_copy_of(name: &str, siblings: &dyn Fn(&str) -> bool, computer: &str) -> Option<String> {
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    // Syncthing: x.sync-conflict-20261202-101010-ABCDEFG.toml
    if let Some(i) = stem.find(".sync-conflict-") {
        return Some(format!("{}{ext}", &stem[..i]));
    }
    // Dropbox and Nextcloud: x (conflicted copy 2026-12-02).toml, x (Alex's conflicted copy …).toml
    if let Some(open) = stem.rfind(" (") {
        let inner = &stem[open + 2..];
        if inner.ends_with(')') && inner.to_lowercase().contains("conflicted copy") {
            return Some(format!("{}{ext}", &stem[..open]));
        }
        // Google Drive and others: x (1).toml beside x.toml
        let n = inner.trim_end_matches(')');
        if inner.ends_with(')') && !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) {
            let orig = format!("{}{ext}", &stem[..open]);
            if siblings(&orig) {
                return Some(orig);
            }
        }
    }
    // iCloud Drive: x 2.toml beside x.toml
    if let Some(sp) = stem.rfind(' ') {
        let n = &stem[sp + 1..];
        if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) && n != "0" && n != "1" {
            let orig = format!("{}{ext}", &stem[..sp]);
            if siblings(&orig) {
                return Some(orig);
            }
        }
    }
    // OneDrive: x-COMPUTER.toml, the computer's own name
    if !computer.is_empty() {
        let suffix = format!("-{computer}");
        if stem.len() > suffix.len() && stem.is_char_boundary(stem.len() - suffix.len()) && stem[stem.len() - suffix.len()..].eq_ignore_ascii_case(&suffix) {
            let orig = format!("{}{ext}", &stem[..stem.len() - suffix.len()]);
            if siblings(&orig) {
                return Some(orig);
            }
        }
    }
    None
}

/// Conflict copies and placeholders in `dir` (one level), as warnings: a conflict copy of a file the
/// app reads is never read, and the person decides which side to keep.
pub fn sync_warnings(dir: &Path, computer: &str) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let names: std::collections::BTreeSet<String> = rd.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    let mut out = Vec::new();
    for n in &names {
        if let Some(orig) = conflict_copy_of(n, &|o| names.contains(o), computer) {
            out.push(format!("{}: a sync-conflict copy of {orig} (not read): compare the two, keep one, delete the other", dir.join(n).display()));
        } else if let Some(real) = n.strip_prefix('.').and_then(|r| r.strip_suffix(".icloud")) {
            if !names.contains(real) {
                out.push(format!("{}: in iCloud Drive but not downloaded yet (keep the folder downloaded)", dir.join(real).display()));
            }
        } else if not_local(&dir.join(n)) {
            out.push(format!("{}: only a cloud placeholder on this computer (it downloads when read; offline the last good settings stay): keep the folder on this computer", dir.join(n).display()));
        }
    }
    out
}

/// This computer's short name, lowercased (the host overlays' file name, OneDrive's conflict copies):
/// the name the shell passes (`DICTATION_HOST`, else Windows' `COMPUTERNAME`; the core reads no
/// environment), else the Unix host name, up to its first dot.
pub fn computer_name(given: Option<String>) -> String {
    let env_host = given;
    let raw = env_host.filter(|h| !h.trim().is_empty()).unwrap_or_else(system_host_name);
    raw.trim().split('.').next().unwrap_or("").to_ascii_lowercase()
}

fn system_host_name() -> String {
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        // SAFETY: gethostname writes at most buf.len() bytes into buf.
        extern "C" {
            fn gethostname(name: *mut std::ffi::c_char, len: usize) -> i32;
        }
        if unsafe { gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0 {
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            return String::from_utf8_lossy(&buf[..end]).into_owned();
        }
        String::new()
    }
    #[cfg(not(unix))]
    {
        String::new() // Windows: the shell passes COMPUTERNAME
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("folders-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn env_wins_then_the_setting_then_the_default() {
        let d = scratch("resolve");
        let (state, home) = (d.join("state"), d.join("home"));
        std::fs::create_dir_all(home.join("clone")).unwrap();
        let def = home.join(".config/dictation");
        assert_eq!(resolve(None, &state, def.clone(), &home), SettingsFolder { dir: def.clone(), source: Source::Default, problem: None });
        assert_eq!(set(&state, &home.join("clone"), &home).unwrap(), "~/clone");
        let s = resolve(None, &state, def.clone(), &home);
        assert_eq!((s.dir, s.source), (home.join("clone"), Source::Setting));
        let e = resolve(Some(d.join("env")), &state, def.clone(), &home);
        assert_eq!((e.dir, e.source), (d.join("env"), Source::Env));
        assert_eq!(resolve(Some(PathBuf::new()), &state, def.clone(), &home).source, Source::Setting, "an empty variable is unset");
        assert!(reset(&state).unwrap());
        assert!(!reset(&state).unwrap());
        assert_eq!(resolve(None, &state, def.clone(), &home).source, Source::Default);
        std::fs::write(state.join(SETTING_FILE), "relative/dir\n").unwrap();
        let r = resolve(None, &state, def.clone(), &home);
        assert_eq!(r.source, Source::Default);
        assert!(r.problem.unwrap().contains("not a full path"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_chosen_folder_that_is_missing_stays_the_settings_folder() {
        let d = scratch("missing");
        std::fs::create_dir_all(d.join("state")).unwrap();
        std::fs::write(d.join("state").join(SETTING_FILE), "/Volumes/not-mounted/dictation\n").unwrap();
        let s = resolve(None, &d.join("state"), d.join("default"), &d);
        assert_eq!((s.dir, s.source), (PathBuf::from("/Volumes/not-mounted/dictation"), Source::Setting));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn set_refuses_a_missing_or_relative_folder_and_one_inside_the_state_folder() {
        let d = scratch("set");
        let state = d.join("state");
        std::fs::create_dir_all(state.join("inner")).unwrap();
        assert!(set(&state, Path::new("rel"), &d).unwrap_err().contains("full path"));
        assert!(set(&state, &d.join("nope"), &d).unwrap_err().contains("no such folder"));
        assert!(set(&state, &state.join("inner"), &d).unwrap_err().contains("state folder"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn an_icloud_stub_is_unavailable_never_missing() {
        let d = scratch("stub");
        assert_eq!(read(&d.join("snippets.toml")), Read::Missing);
        std::fs::write(d.join(".snippets.toml.icloud"), b"bplist").unwrap();
        assert!(matches!(read(&d.join("snippets.toml")), Read::Unavailable(m) if m.contains("not downloaded")));
        std::fs::write(d.join("snippets.toml"), "schema = 1\n").unwrap();
        assert_eq!(read(&d.join("snippets.toml")), Read::Text("schema = 1\n".into()));
        std::fs::write(d.join("bad.toml"), [0xff, 0xfe]).unwrap();
        assert!(matches!(read(&d.join("bad.toml")), Read::Unavailable(_)));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn every_services_conflict_copy_is_recognised_and_ordinary_names_are_not() {
        let have = |n: &str| ["snippets.toml", "keyterms.toml", "polish.toml"].contains(&n);
        let c = |n: &str| conflict_copy_of(n, &have, "alex-mbp");
        assert_eq!(c("snippets.sync-conflict-20261202-101010-ABCDEFG.toml").as_deref(), Some("snippets.toml"));
        assert_eq!(c("snippets (conflicted copy 2026-12-02).toml").as_deref(), Some("snippets.toml"));
        assert_eq!(c("snippets (Alex's conflicted copy 2026-12-02).toml").as_deref(), Some("snippets.toml"));
        assert_eq!(c("snippets 2.toml").as_deref(), Some("snippets.toml"));
        assert_eq!(c("snippets (1).toml").as_deref(), Some("snippets.toml"));
        assert_eq!(c("polish-ALEX-MBP.toml").as_deref(), Some("polish.toml"));
        for ordinary in ["keyterms-common.toml", "keyterms.toml", "notes 2.toml", "01JF3ZK6Q8-term-keeper.toml", "x (draft).toml", "snippets 1.toml", "hosts.toml"] {
            assert_eq!(c(ordinary), None, "{ordinary}");
        }
    }

    #[test]
    fn sync_warnings_name_each_copy_and_stub() {
        let d = scratch("warn");
        for n in ["snippets.toml", "snippets 2.toml", "polish.sync-conflict-20261202-101010-AAAAAAA.toml", ".keyterms.toml.icloud", "config.toml"] {
            std::fs::write(d.join(n), "").unwrap();
        }
        let w = sync_warnings(&d, "box");
        assert_eq!(w.len(), 3, "{w:?}");
        assert!(w.iter().any(|x| x.contains("snippets 2.toml") && x.contains("copy of snippets.toml")));
        assert!(w.iter().any(|x| x.contains("polish.sync-conflict")));
        assert!(w.iter().any(|x| x.contains("keyterms.toml") && x.contains("not downloaded")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn move_state_moves_only_the_named_app_files_and_never_overwrites() {
        let d = scratch("move");
        let (cfg, st) = (d.join("settings"), d.join("state"));
        std::fs::create_dir_all(cfg.join("chatgpt")).unwrap();
        std::fs::write(cfg.join("chatgpt/auth.json"), "token").unwrap();
        std::fs::write(cfg.join("snippets.toml"), "mine").unwrap();
        std::fs::write(cfg.join(ADOPT_RECORD), "{}").unwrap();
        std::fs::write(cfg.join("key"), "new").unwrap();
        std::fs::create_dir_all(&st).unwrap();
        std::fs::write(st.join("key"), "old").unwrap();
        let names = ["chatgpt", ADOPT_RECORD, "key", "absent"];
        let dry = move_state(&cfg, &st, &names, false, false);
        assert_eq!(dry.moved, vec!["chatgpt", ADOPT_RECORD]);
        assert!(cfg.join("chatgpt/auth.json").exists(), "a dry run moves nothing");
        let r = move_state(&cfg, &st, &names, true, false);
        assert_eq!((r.moved.len(), r.refused.len()), (2, 1), "{r:?}");
        assert_eq!(std::fs::read_to_string(st.join("chatgpt/auth.json")).unwrap(), "token");
        assert_eq!(std::fs::read_to_string(cfg.join("snippets.toml")).unwrap(), "mine", "the person's file stays");
        assert_eq!(std::fs::read_to_string(st.join("key")).unwrap(), "old", "never overwritten");
        assert!(cfg.join("key").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&st).unwrap().permissions().mode() & 0o777, 0o700);
        }
        let again = move_state(&cfg, &st, &names, true, false);
        assert_eq!(again.in_place, vec!["chatgpt", ADOPT_RECORD]);
        let back = move_state(&cfg, &st, &["chatgpt"], true, true);
        assert_eq!(back.moved, vec!["chatgpt"]);
        assert!(cfg.join("chatgpt/auth.json").exists() && !st.join("chatgpt").exists());
        assert_eq!(move_state(&cfg, &cfg, &names, true, false), StateMove::default(), "one folder: nothing to move");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_computer_name_is_the_short_lowercase_host_name() {
        assert_eq!(computer_name(Some("Alex-MBP.local".into())), "alex-mbp");
        assert!(!computer_name(None).contains('.'));
    }
}
