//! One commit at a time in the settings repository, and none forgotten.
//!
//! The app's writers there (the key-term panel's saves, `dictation add`, `dictation commit`, with which Snippets.app commits its saves) each run git on a
//! thread or in a process of their own. Git does not wait: a second `git add` or `git commit` while
//! `index.lock` exists fails at once, and the change stayed uncommitted until something else touched the file.
//!
//! WHAT IT DOES
//! - [`when_free`] runs one writer's git work under a file lock in the repository's git folder (threads and
//!   processes of ours alike), and tries again while another program holds git, up to [`WAIT`].
//! - [`owe`] first writes down what is to be committed, one small file per change in `<git folder>/dictation-owed/`
//!   (never in the work tree, never pushed); [`settle`] commits every change written down and removes its file.
//!   So a change whose commit could not be made (git held too long, a rebase under way, the process ended) is
//!   committed by the next writer, or when the key-term panel opens next.
//! - [`settle`] commits only the named files, and an earlier change's file only while it still holds what that
//!   change saved: someone's edit since then is theirs to commit.
//!
//! Nothing here runs or stays in memory unless a change is being committed.

use crate::add::{commit, git, EDIT_TRAILER};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long a commit waits for git held by another program. Below the 30 s a closing panel waits.
pub(crate) const WAIT: Duration = Duration::from_secs(20);
const STEP: Duration = Duration::from_millis(100);
const FOLDER: &str = "dictation-owed";

/// The git folder of the work tree that holds `dir`, read from the disk without starting git.
pub(crate) fn git_folder(dir: &Path) -> Option<PathBuf> {
    let dot = dir.ancestors().map(|a| a.join(".git")).find(|g| g.exists())?;
    if dot.is_dir() {
        return Some(dot);
    }
    // A linked worktree's or submodule's `.git` is a file naming the folder.
    let text = std::fs::read_to_string(&dot).ok()?;
    Some(dot.parent()?.join(text.strip_prefix("gitdir:")?.trim()))
}

/// The rebase or merge under way in `top`, if any.
pub(crate) fn in_progress(top: &Path) -> Option<&'static str> {
    let g = git_folder(top)?;
    ["rebase-merge", "rebase-apply", "MERGE_HEAD"].into_iter().find(|b| g.join(b).exists())
}

/// The lock every writer of ours holds while it changes the repository; None: one of ours holds it now.
/// Where it cannot be made (a read-only folder, a file system without locks), work goes on without it.
fn try_lock(top: &Path) -> Option<Option<std::fs::File>> {
    let Some(g) = git_folder(top) else { return Some(None) };
    let dir = g.join(FOLDER);
    let _ = std::fs::create_dir_all(&dir);
    let Ok(f) = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("lock")) else { return Some(None) };
    match f.try_lock() {
        Ok(()) => Some(Some(f)),
        Err(std::fs::TryLockError::WouldBlock) => None,
        Err(std::fs::TryLockError::Error(_)) => Some(None),
    }
}

/// [`in_progress`], asked once our own writers are done: a rebase of theirs is not someone's.
pub(crate) fn foreign_in_progress(top: &Path) -> Option<&'static str> {
    let end = Instant::now() + WAIT;
    loop {
        match try_lock(top) {
            None if Instant::now() < end => std::thread::sleep(STEP),
            _ => return in_progress(top),
        }
    }
}

/// Runs `f` while no other writer of ours runs and no rebase or merge is under way; when git is held by
/// another program (one of its `.lock` files exists, or the branch moved meanwhile), again, for at most `wait`.
pub(crate) fn when_free<T>(top: &Path, wait: Duration, mut f: impl FnMut() -> Result<T, String>) -> Result<T, String> {
    let end = Instant::now() + wait;
    loop {
        let held = git_folder(top).map(|g| g.join("index.lock")).filter(|l| l.exists());
        let r = match (try_lock(top), in_progress(top)) {
            (None, _) => Err("another change is still being committed".to_string()),
            (_, Some(b)) => Err(format!("a git {b} is under way in {}", top.display())),
            // Seen before git is started, so a long wait starts no process.
            _ if held.is_some() => Err(format!("another program is using git ({})", held.unwrap_or_default().display())),
            (Some(_lock), None) => match f() {
                Err(e) if e.contains(".lock") || e.contains("cannot lock ref") => Err(format!("another program is using git ({})", e.lines().next().unwrap_or_default())),
                done => return done,
            },
        };
        if Instant::now() >= end {
            return r;
        }
        std::thread::sleep(STEP);
    }
}

/// One change to commit, as written down.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct Owed {
    trailer: String,
    source: String,
    message: String,
    /// Path in the work tree → the SHA-256 of what was saved.
    paths: BTreeMap<String, String>,
    #[serde(skip)]
    file: PathBuf,
    /// `file` was written, so when it is gone another writer has committed this change.
    #[serde(skip)]
    written: bool,
    /// It differed from the last commit when it was written down, so when it no longer does, another commit took it.
    #[serde(skip)]
    differed: bool,
}

fn digest(p: &Path) -> Option<String> {
    std::fs::read(p).ok().map(|b| crate::custom_spelling::sha256_hex(&b))
}

/// Writes down that `paths` are to be committed with `message` and `trailer: source`.
pub(crate) fn owe(top: &Path, paths: &[String], message: &str, trailer: &str, source: &str) -> Owed {
    let differed = paths.iter().any(|p| changed(top, p));
    let paths = paths.iter().map(|p| (p.clone(), digest(&top.join(p)).unwrap_or_default())).collect();
    let mut o = Owed { trailer: trailer.into(), source: source.into(), message: message.into(), paths, file: PathBuf::new(), written: false, differed };
    if let Some(g) = git_folder(top) {
        let now = crate::time::Clock::now_unix_ms(&crate::time::SystemClock).max(0) as u64;
        o.file = g.join(FOLDER).join(format!("{}.json", crate::add::ulid(now)));
        o.written = serde_json::to_vec(&o).is_ok_and(|b| crate::folders::write_atomic(&o.file, &b).is_ok());
    }
    o
}

/// The changes written down for the work tree that holds `dir`, oldest first.
fn written_down(dir: &Path) -> Vec<Owed> {
    let Some(files) = git_folder(dir).and_then(|g| std::fs::read_dir(g.join(FOLDER)).ok()) else { return Vec::new() };
    let mut files: Vec<PathBuf> = files.filter_map(|e| Some(e.ok()?.path())).filter(|p| p.extension().is_some_and(|x| x == "json")).collect();
    files.sort();
    files.into_iter().filter_map(|file| Some(Owed { written: true, differed: true, file: file.clone(), ..serde_json::from_slice(&std::fs::read(&file).ok()?).ok()? })).collect()
}

/// Whether a change is written down for the work tree that holds `dir`.
pub(crate) fn owes(dir: &Path) -> bool {
    !written_down(dir).is_empty()
}

/// Whether `path` differs from the last commit (an edit undone does not).
fn changed(top: &Path, path: &str) -> bool {
    top.join(path).exists() && (git(top, &["diff", "--quiet", "HEAD", "--", path]).is_err() || git(top, &["ls-files", "--error-unmatch", "--", path]).is_err())
}

/// The last commit that touched a change's files.
fn last_commit(top: &Path, o: &Owed) -> Result<Option<String>, String> {
    let mut log = vec!["log", "-1", "--format=%h", "--"];
    log.extend(o.paths.keys().map(String::as_str));
    git(top, &log).map(|h| (!h.is_empty()).then_some(h))
}

/// Commits `mine` and every change written down, inside [`when_free`]. Changes of one source share a commit:
/// the first one's message, the others' below it. Returns the commit that holds `mine` (any commit
/// made when `mine` is None); None: nothing differed from the last commit.
pub(crate) fn settle(top: &Path, mine: Option<&Owed>) -> Result<Option<String>, String> {
    let mut all = written_down(top);
    if let Some(m) = mine {
        if m.written && !m.file.exists() {
            // Another writer committed it while this one waited.
            return last_commit(top, m);
        }
        if !m.written {
            all.push(m.clone());
        }
    }
    struct Group {
        trailer: String,
        source: String,
        messages: Vec<String>,
        paths: Vec<String>,
        files: Vec<PathBuf>,
        mine: bool,
    }
    let mut groups: Vec<Group> = Vec::new();
    let mut hash = None;
    for o in &all {
        let is_mine = mine.is_some_and(|m| m.file == o.file);
        let differs: Vec<&String> = o.paths.keys().filter(|p| changed(top, p)).collect();
        if differs.is_empty() {
            // An edit undone, or a commit made since took it with the file (someone's, or ours just before).
            if let (true, Some(m)) = (is_mine && mine.is_some_and(|m| m.differed), mine) {
                hash = last_commit(top, m)?;
            }
            let _ = std::fs::remove_file(&o.file);
            continue;
        }
        let ours = |p: &String| {
            let now = digest(&top.join(p)).unwrap_or_default();
            mine.is_some_and(|m| m.paths.contains_key(p)) || all.iter().any(|x| x.paths.get(p) == Some(&now))
        };
        let due: Vec<String> = differs.into_iter().filter(|p| ours(p)).cloned().collect();
        if due.is_empty() {
            continue; // edited by someone since: theirs, until the next change of ours to that file
        }
        let shares = |g: &Group| g.trailer == EDIT_TRAILER && g.trailer == o.trailer && g.source == o.source;
        let at = groups.iter().position(shares).unwrap_or_else(|| {
            groups.push(Group { trailer: o.trailer.clone(), source: o.source.clone(), messages: Vec::new(), paths: Vec::new(), files: Vec::new(), mine: false });
            groups.len() - 1
        });
        let taken: Vec<String> = groups.iter().flat_map(|g| g.paths.clone()).collect();
        let g = &mut groups[at];
        g.paths.extend(due.into_iter().filter(|p| !taken.contains(p)));
        if !g.messages.contains(&o.message) {
            g.messages.push(o.message.clone());
        }
        g.files.push(o.file.clone());
        g.mine |= is_mine;
    }
    for g in groups {
        if g.paths.is_empty() {
            if let (true, Some(m)) = (g.mine, mine) {
                hash = last_commit(top, m)?; // another source's commit above took its files
            }
        } else {
            let mut message = g.messages[0].clone();
            if g.messages.len() > 1 {
                message.push_str(&format!("\n\n{}", g.messages[1..].iter().take(50).cloned().collect::<Vec<_>>().join("\n")));
            }
            let paths: Vec<&str> = g.paths.iter().map(String::as_str).collect();
            let h = commit(top, &paths, &message, &g.trailer, &g.source)?;
            if g.mine || mine.is_none() {
                hash = h;
            }
        }
        for f in &g.files {
            let _ = std::fs::remove_file(f);
        }
    }
    Ok(hash)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::add::{commit_edited_files, owes_commit, TRAILER};

    const SHORT: Duration = Duration::from_millis(150);

    /// A scratch settings repository with `a.toml`, `b.toml` and `notes.txt` committed.
    fn repo(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("commit-queue-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        git(&d, &["init", "-q"]).unwrap();
        for (k, v) in [("user.name", "t"), ("user.email", "t@example.com"), ("core.hooksPath", ".git/hooks"), ("commit.gpgsign", "false")] {
            git(&d, &["config", k, v]).unwrap();
        }
        for f in ["a.toml", "b.toml", "notes.txt"] {
            std::fs::write(d.join(f), "0\n").unwrap();
        }
        git(&d, &["add", "-A"]).unwrap();
        git(&d, &["commit", "-qnm", "init"]).unwrap(); // -n: this machine's own commit checks are not the subject
        d
    }

    fn save(d: &Path, f: &str, text: &str, message: &str) -> Owed {
        std::fs::write(d.join(f), text).unwrap();
        owe(d, &[f.to_string()], message, EDIT_TRAILER, "panel")
    }

    fn commit_now(d: &Path, o: &Owed) -> Result<Option<String>, String> {
        when_free(d, SHORT, || settle(d, Some(o)))
    }

    fn status(d: &Path) -> String {
        git(d, &["status", "--porcelain"]).unwrap()
    }

    #[test]
    fn a_commit_waits_for_another_program_to_leave_git() {
        let d = repo("wait");
        std::fs::write(d.join(".git/index.lock"), "").unwrap();
        std::fs::write(d.join("a.toml"), "1\n").unwrap();
        let (dir, files) = (d.clone(), vec![d.join("a.toml")]);
        let t = std::thread::spawn(move || commit_edited_files(&files, "chore(a): one", "panel", 1, &|_| {}));
        std::thread::sleep(Duration::from_millis(600));
        assert!(!t.is_finished() && owes_commit(&[dir.join("a.toml")]), "waiting, and written down");
        std::fs::remove_file(d.join(".git/index.lock")).unwrap();
        let r = t.join().unwrap();
        assert!(r[0].committed, "{r:?}");
        assert_eq!((status(&d).as_str(), owes_commit(&[d.join("a.toml")])), ("", false));
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn what_git_had_no_room_for_is_committed_next_time_and_nobody_elses_change_is() {
        let d = repo("owed");
        std::fs::write(d.join(".git/index.lock"), "").unwrap();
        let e = commit_now(&d, &save(&d, "a.toml", "1\n", "chore(a): one")).unwrap_err();
        assert!(e.starts_with("another program is using git"), "{e}");
        assert!(commit_now(&d, &save(&d, "a.toml", "2\n", "chore(a): two")).is_err());
        assert!(commit_now(&d, &save(&d, "b.toml", "1\n", "chore(b): one")).is_err());
        std::fs::remove_file(d.join(".git/index.lock")).unwrap();
        // Someone's own changes: b.toml edited by hand since the save, notes.txt edited, new.txt staged.
        std::fs::write(d.join("b.toml"), "by hand\n").unwrap();
        std::fs::write(d.join("notes.txt"), "mine\n").unwrap();
        std::fs::write(d.join("new.txt"), "mine\n").unwrap();
        git(&d, &["add", "new.txt"]).unwrap();
        // The panel opens: an empty subject, only what is owed.
        let r = commit_edited_files(&[d.join("a.toml")], "", "panel", 1, &|_| {});
        assert!(r.len() == 1 && r[0].committed, "{r:?}");
        assert_eq!(git(&d, &["log", "-1", "--format=%B"]).unwrap(), "chore(a): one\n\nchore(a): two\n\nEdited-By: panel");
        assert_eq!(git(&d, &["show", "--name-only", "--format=", "HEAD"]).unwrap(), "a.toml");
        let left: Vec<String> = status(&d).lines().map(|l| l.trim().to_string()).collect();
        assert_eq!(left, ["M b.toml", "A  new.txt", "M notes.txt"], "theirs stay as they were");
        // The next save of b.toml commits that file, as every save commits its whole file.
        assert!(commit_now(&d, &save(&d, "b.toml", "2\n", "chore(b): two")).unwrap().is_some());
        assert!(!owes(&d));
        assert_eq!(commit_edited_files(&[d.join("a.toml")], "", "panel", 1, &|_| {}).len(), 0, "nothing owed: nothing done");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_rebase_under_way_is_left_alone_and_each_writer_keeps_its_own_commit() {
        let d = repo("rebase");
        std::fs::create_dir_all(d.join(".git/rebase-merge")).unwrap();
        let mut ran = false;
        let e = when_free(&d, SHORT, || {
            ran = true;
            Ok(())
        });
        assert!(!ran && e.as_ref().unwrap_err().contains("rebase-merge is under way"), "{e:?}");
        let _panel = save(&d, "a.toml", "1\n", "chore(a): one");
        std::fs::write(d.join("entry.toml"), "1\n").unwrap();
        let add = owe(&d, &["entry.toml".into()], "add(keyterm): x", TRAILER, "bot");
        std::fs::remove_dir_all(d.join(".git/rebase-merge")).unwrap();
        assert!(commit_now(&d, &add).unwrap().is_some());
        let log = git(&d, &["log", "--format=%s|%(trailers:separator=)", "--name-only", "-2"]).unwrap();
        assert!(log.contains("add(keyterm): x|Added-By: bot\n\nentry.toml") && log.contains("chore(a): one|Edited-By: panel\n\na.toml"), "{log}");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn many_saves_at_once_leave_nothing_uncommitted() {
        let d = repo("many");
        let threads: Vec<_> = (1..=12)
            .map(|i| {
                std::fs::write(d.join("a.toml"), format!("{i}\n")).unwrap();
                let files = vec![d.join("a.toml")];
                std::thread::spawn(move || commit_edited_files(&files, &format!("chore(a): save {i}."), "panel", 1, &|_| {}))
            })
            .collect();
        for t in threads {
            let r = t.join().unwrap();
            assert!(r[0].committed, "{r:?}");
        }
        assert_eq!((status(&d).as_str(), owes(&d)), ("", false));
        assert_eq!(git(&d, &["show", "HEAD:a.toml"]).unwrap(), "12");
        std::fs::remove_dir_all(&d).ok();
    }
}
