//! The clipboard keeper: a single-use child process (this binary, `--clipboard-keeper`) holds
//! the user's clipboard during a delivery, so the shell never holds a copy (ClipboardKeeper.swift
//! says why: 263 MB left behind in the bridge by one 8K image, 2026-11-21). The same line
//! protocol over stdin / stdout:
//!   "save <cap>"            -> "saved <bytes> <type=bytes ...>" | "overcap <type=bytes ...>"
//!   "pasting <changeCount>" -> no reply: this delivery's own paste item
//!   "restore <changeCount>" -> restores iff the clipboard is still at it: "restored" | "kept: <why>"
//!   "keep"                  -> "kept": exits without restoring (a dictation whose text stays on the clipboard)
//!   end of input            -> restores iff still at the last "pasting" changeCount
//! A copy another program makes between the save and the write is kept (2026-12-27): the bridge reads the clipboard's
//! changeCount before a save and again just before it writes, and when the two differ it saves again ([`Keeper::write`]).
//! macOS has no compare-and-write, so a copy that lands between that last read and the write, two calls apart, is still
//! lost; Windows, X11 and GNOME Shell do both in one step.
//! Each keeper is the leader of its own process group, so launchd's kill of a dead shell's
//! group leaves it alive to put the clipboard back. Every keeper is reaped by a thread that
//! waits on it, so none is left a zombie however its hold ends.

use super::pasteboard::{self, Capture, Saved, SAVE_CAP_BYTES};
use objc2_app_kit::NSPasteboard;
use std::io::{BufRead, Write};
use std::os::unix::process::CommandExt;
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const SAVE_TIMEOUT: Duration = Duration::from_secs(5);
const RESTORE_TIMEOUT: Duration = Duration::from_secs(5);
/// How often a clipboard that keeps changing is saved again before the text is written all the same, the latest save
/// the one put back (the same number on every system).
const SAVE_TRIES: usize = 5;

/// The keeper's side. Never returns.
pub fn run_keeper(pb_name: Option<&str>) -> ! {
    if !super::sys::is_group_leader() {
        if let Err(e) = super::sys::new_session() {
            eprintln!("[clipboard-keeper] could not leave the bridge's process group ({e}): this keeper dies with the bridge");
        }
    }
    let pb = pasteboard::open(pb_name);
    let reply = |s: &str| {
        let mut o = std::io::stdout().lock();
        let _ = writeln!(o, "{s}");
        let _ = o.flush();
    };
    // Warm up while idle, not inside the first save: types only, never data.
    objc2::rc::autoreleasepool(|_| {
        let _ = pb.pasteboardItems().and_then(|a| a.firstObject()).map(|i| i.types());
    });
    let mut saved: Option<Saved> = None;
    let mut pasting: Option<isize> = None;
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let words: Vec<&str> = line.split(' ').filter(|w| !w.is_empty()).collect();
        match words.first().copied() {
            Some("save") => {
                let cap = words.get(1).and_then(|w| w.parse().ok()).unwrap_or(SAVE_CAP_BYTES);
                match Saved::capture(&pb, cap) {
                    Capture::Saved(s) => {
                        reply(&format!("saved {} {}", s.byte_count(), s.sizes()));
                        saved = Some(s);
                    }
                    Capture::OverCap(sizes) => {
                        reply(&format!("overcap {sizes}"));
                        std::process::exit(0);
                    }
                }
            }
            Some("pasting") => pasting = words.get(1).and_then(|w| w.parse().ok()),
            Some("restore") => {
                let want: Option<isize> = words.get(1).and_then(|w| w.parse().ok());
                match (&saved, want) {
                    (Some(s), Some(w)) if pb.changeCount() == w => {
                        s.restore(&pb);
                        reply("restored")
                    }
                    (Some(_), Some(_)) => reply("kept: the clipboard changed after the paste (the newer copy wins)"),
                    _ => reply("kept: nothing was saved"),
                }
                std::process::exit(0);
            }
            Some("keep") => {
                reply("kept");
                std::process::exit(0);
            }
            _ => {
                reply("error: unknown command");
                std::process::exit(2);
            }
        }
    }
    if let (Some(s), Some(p)) = (&saved, pasting) {
        if pb.changeCount() == p {
            s.restore(&pb);
        }
    }
    std::process::exit(0)
}

/// A child with line I/O: lines from its stdout arrive on a channel, its exit is reaped by a
/// thread, and closing its stdin is its end of input.
pub struct PipedChild {
    stdin: Mutex<Option<ChildStdin>>,
    lines: Mutex<Receiver<String>>,
    exited: Arc<AtomicBool>,
    pid: u32,
}

impl PipedChild {
    pub fn spawn(args: &[&str]) -> Option<PipedChild> {
        let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
        let mut cmd = Command::new(exe);
        cmd.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).process_group(0);
        let mut child = super::run::spawn(&mut cmd).ok()?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take()?;
        let pid = child.id();
        let (tx, rx) = channel();
        let exited = Arc::new(AtomicBool::new(false));
        let ex = exited.clone();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
            ex.store(true, Ordering::SeqCst);
            let _ = child.wait();
        });
        Some(PipedChild { stdin: Mutex::new(stdin), lines: Mutex::new(rx), exited, pid })
    }

    pub fn send(&self, line: &str) -> bool {
        let mut g = self.stdin.lock().unwrap_or_else(|e| e.into_inner());
        match g.as_mut() {
            Some(w) => w.write_all(format!("{line}\n").as_bytes()).and_then(|_| w.flush()).is_ok(),
            None => false,
        }
    }

    /// The next line, or None when the child does not answer within `timeout` or has exited.
    pub fn read_line(&self, timeout: Duration) -> Option<String> {
        match self.lines.lock().unwrap_or_else(|e| e.into_inner()).recv_timeout(timeout) {
            Ok(l) => Some(l),
            Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => None,
        }
    }

    pub fn exited(&self) -> bool {
        self.exited.load(Ordering::SeqCst)
    }

    pub fn close_input(&self) {
        self.stdin.lock().unwrap_or_else(|e| e.into_inner()).take();
    }

    pub fn kill(&self) {
        self.close_input();
        if !self.exited() {
            unsafe { libc::kill(self.pid as i32, libc::SIGKILL) };
        }
    }
}

/// The user's clipboard, saved in a keeper until `restore` or until this is dropped.
pub struct Hold {
    child: PipedChild,
    /// The clipboard's changeCount this delivery knows: before the save, then after its own latest write.
    at: isize,
    pub bytes: usize,
    pub sizes: String,
}

impl Hold {
    /// Puts `text` on the clipboard as this delivery's paste item and tells the keeper.
    fn put(&mut self, text: &str, pb: &NSPasteboard) -> isize {
        self.at = pasteboard::set_transient(text, pb);
        self.child.send(&format!("pasting {}", self.at));
        self.at
    }

    /// Restores iff the clipboard is still at `cc`. None = restored; else why not.
    pub fn restore(&self, cc: isize) -> Option<String> {
        if !self.child.send(&format!("restore {cc}")) {
            return Some("the clipboard keeper is gone".into());
        }
        match self.child.read_line(RESTORE_TIMEOUT) {
            Some(r) if r == "restored" => None,
            Some(r) => Some(r.split_once(' ').map(|(_, w)| w.to_string()).unwrap_or(r)),
            None if self.child.exited() => Some("the clipboard keeper exited without restoring".into()),
            None => {
                // Never killed here: it may have cleared the clipboard already.
                self.child.close_input();
                Some("the clipboard keeper did not answer within 5 s (left to finish)".into())
            }
        }
    }
}

impl Hold {
    /// Leaves this delivery's paste item on the clipboard: the keeper exits without restoring.
    /// None = kept; else why the keeper may still restore at its end of input.
    pub fn keep(self) -> Option<String> {
        if !self.child.send("keep") {
            return Some("the clipboard keeper is gone".into());
        }
        match self.child.read_line(RESTORE_TIMEOUT) {
            Some(r) if r == "kept" => None,
            Some(r) => Some(format!("the clipboard keeper answered {}", r.chars().take(80).collect::<String>())),
            None => Some("the clipboard keeper did not answer within 5 s".into()),
        }
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.child.close_input();
    }
}

pub enum Save {
    Held(Hold),
    OverCap(String),
    Failed(String),
}

/// Starts keepers ahead (one idle) and hands one to each save.
pub struct Keeper {
    args: Vec<String>,
    pasteboard: Option<String>,
    idle: Arc<Mutex<Option<PipedChild>>>,
    /// The probes' seam: runs after each save is answered, before anything is written. None in the app.
    pub on_saved: Option<Box<dyn Fn() + Send + Sync>>,
}

impl Keeper {
    /// `pasteboard` = a private named pasteboard instead of the clipboard (the probes).
    pub fn new(pasteboard: Option<&str>) -> Keeper {
        let mut args = vec!["--clipboard-keeper".to_string()];
        if let Some(p) = pasteboard {
            args.extend(["--pasteboard".to_string(), p.to_string()]);
        }
        Keeper { args, pasteboard: pasteboard.map(str::to_string), idle: Arc::new(Mutex::new(None)), on_saved: None }
    }

    fn spawn(args: &[String]) -> Option<PipedChild> {
        PipedChild::spawn(&args.iter().map(String::as_str).collect::<Vec<_>>())
    }

    /// Start the next keeper now, so the next save pays a pipe round trip, not a launch.
    pub fn prepare(&self) {
        let mut g = self.idle.lock().unwrap_or_else(|e| e.into_inner());
        if g.as_ref().is_none_or(|c| c.exited()) {
            if let Some(old) = g.take() {
                old.kill();
            }
            *g = Self::spawn(&self.args);
        }
    }

    /// Puts `text` on the clipboard as this delivery's paste item; the changeCount to restore at. When another program
    /// has copied since `hold` saved (or since this delivery's last paste), that copy is the person's clipboard now, so
    /// it is saved in `hold`'s place first. Err = the newer copy could not be saved: nothing was written.
    pub fn write(&self, hold: &mut Hold, text: &str, pb: &NSPasteboard, cap: usize) -> Result<isize, String> {
        for _ in 1..SAVE_TRIES {
            if pasteboard::change_count(pb) == hold.at {
                break;
            }
            // The old keeper ends with its Hold and restores nothing: the clipboard is past every count it knows.
            match self.save(cap) {
                Save::Held(h) => *hold = h,
                Save::OverCap(sizes) => return Err(format!("another program copied meanwhile, and its copy is over the {} MB cap [{sizes}]", cap >> 20)),
                Save::Failed(why) => return Err(format!("another program copied meanwhile, and its copy was not saved: {why}")),
            }
        }
        Ok(hold.put(text, pb))
    }

    pub fn save(&self, cap: usize) -> Save {
        // Read before the keeper reads: a copy made while it does counts as newer.
        let at = pasteboard::change_count(&pasteboard::open(self.pasteboard.as_deref()));
        let ready = self.idle.lock().unwrap_or_else(|e| e.into_inner()).take().filter(|c| !c.exited());
        let child = ready.or_else(|| Self::spawn(&self.args));
        // The next keeper starts once this save is answered, off this thread.
        let (idle, args) = (self.idle.clone(), self.args.clone());
        let next = move || {
            let mut g = idle.lock().unwrap_or_else(|e| e.into_inner());
            if g.is_none() {
                *g = Self::spawn(&args);
            }
        };
        let Some(child) = child else {
            std::thread::spawn(next);
            return Save::Failed("the clipboard keeper did not start".into());
        };
        let result = if !child.send(&format!("save {cap}")) {
            child.kill();
            Save::Failed("the clipboard keeper is gone".into())
        } else {
            match child.read_line(SAVE_TIMEOUT) {
                None => {
                    let exited = child.exited();
                    child.kill(); // safe: a save only reads
                    Save::Failed(if exited { "the clipboard keeper exited before saving".into() } else { "the clipboard was not saved within 5 s".into() })
                }
                Some(r) => {
                    let mut w = r.splitn(3, ' ');
                    match w.next() {
                        Some("saved") => {
                            let bytes = w.next().and_then(|b| b.parse().ok()).unwrap_or(0);
                            Save::Held(Hold { child, at, bytes, sizes: w.next().unwrap_or("").to_string() })
                        }
                        Some("overcap") => Save::OverCap(r.trim_start_matches("overcap ").to_string()),
                        _ => {
                            child.kill();
                            Save::Failed(format!("the clipboard keeper answered {}", r.chars().take(80).collect::<String>()))
                        }
                    }
                }
            }
        };
        std::thread::spawn(next);
        if let (Save::Held(_), Some(f)) = (&result, &self.on_saved) {
            f();
        }
        result
    }
}
