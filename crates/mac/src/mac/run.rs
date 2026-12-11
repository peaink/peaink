//! The one place the shell starts a child process with captured output (the port of
//! RunProcess.swift's `runProcess`): bounded by a timeout (SIGTERM, then SIGKILL 2 s later), its
//! stdin written then closed, and its output drained for at most 2 s after it exits, because a
//! grandchild that inherited the pipe (an ssh ControlMaster, `sleep 20 &`) must not hold the caller.
//! Every spawn is counted for the heartbeat; children still running when the shell stops are
//! terminated ([`stop_children`]).

use super::counters::{bump, log, Counter};
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::Mutex;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct ProcessResult {
    pub status: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub timed_out: bool,
}

impl ProcessResult {
    pub fn ok(&self) -> bool {
        self.status == 0 && !self.timed_out
    }
    pub fn stderr_text(&self) -> String {
        String::from_utf8_lossy(&self.stderr).trim().to_string()
    }
}

static RUNNING: Mutex<(Vec<u32>, bool)> = Mutex::new((Vec::new(), false));

/// Every child this binary starts is started through here, one at a time. On macOS, std makes a
/// child's pipes with pipe() and sets close-on-exec afterwards (there is no pipe2), so a child
/// forked by another thread in between inherits the pipe's write end and keeps it open: a
/// clipboard keeper started while a probe's helper ran held the helper's stdout, and the probe's
/// read never ended (found 2026-11-29 in this crate's gate). Serialising the spawns closes that window.
pub fn spawn(cmd: &mut Command) -> std::io::Result<std::process::Child> {
    static LOCK: Mutex<()> = Mutex::new(());
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    cmd.spawn()
}

/// `Command::output` through [`spawn`].
pub fn output(cmd: &mut Command) -> std::io::Result<std::process::Output> {
    let child = spawn(cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).stdin(Stdio::null()))?;
    child.wait_with_output()
}

const DRAIN: Duration = Duration::from_secs(2);

fn failed(why: String) -> ProcessResult {
    ProcessResult { status: -1, stdout: Vec::new(), stderr: why.into_bytes(), timed_out: false }
}

pub fn run_process(path: &str, args: &[&str], stdin: Option<&[u8]>, timeout: Duration, env: Option<&[(&str, &str)]>) -> ProcessResult {
    bump(Counter::Spawn);
    let mut cmd = Command::new(path);
    cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped()).stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() });
    if let Some(env) = env {
        cmd.env_clear();
        cmd.envs(env.iter().copied());
    }
    let mut child = match spawn(&mut cmd) {
        Ok(c) => c,
        Err(e) => return failed(format!("spawn failed: {e}")),
    };
    let pid = child.id();
    {
        let mut r = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
        if r.1 {
            let _ = child.kill();
            let _ = child.wait();
            return failed("spawn refused: this process is stopping".into());
        }
        r.0.push(pid);
    }
    let reader = |mut p: Box<dyn Read + Send>| {
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = p.read_to_end(&mut b);
            let _ = tx.send(b);
        });
        rx
    };
    let out = child.stdout.take().map(|p| reader(Box::new(p)));
    let err = child.stderr.take().map(|p| reader(Box::new(p)));
    let input = child.stdin.take();
    let (done_tx, done_rx) = channel();
    std::thread::spawn(move || {
        let _ = done_tx.send(child.wait().ok().and_then(|s| s.code().or_else(|| std::os::unix::process::ExitStatusExt::signal(&s).map(|n| 128 + n))).unwrap_or(-1));
    });
    // On a thread of its own, so a child that never reads cannot hold the caller past the timeout.
    if let (Some(mut w), Some(data)) = (input, stdin) {
        let (data, name) = (data.to_vec(), path.rsplit('/').next().unwrap_or(path).to_string());
        std::thread::spawn(move || {
            if let Err(e) = w.write_all(&data) {
                log(&format!("[proc] stdin write to {name} failed: {e}"));
            }
        });
    }
    let mut timed_out = false;
    let status = match done_rx.recv_timeout(timeout) {
        Ok(s) => s,
        Err(_) => {
            timed_out = true;
            unsafe { libc::kill(pid as i32, libc::SIGTERM) };
            match done_rx.recv_timeout(DRAIN) {
                Ok(s) => s,
                Err(_) => {
                    unsafe { libc::kill(pid as i32, libc::SIGKILL) };
                    done_rx.recv().unwrap_or(-1)
                }
            }
        }
    };
    RUNNING.lock().unwrap_or_else(|e| e.into_inner()).0.retain(|p| *p != pid);
    // One deadline for both pipes: a grandchild holding them gets 2 s in all, not 2 s each.
    let deadline = std::time::Instant::now() + DRAIN;
    let drain = |rx: Option<std::sync::mpsc::Receiver<Vec<u8>>>| match rx {
        None => Ok(Vec::new()),
        Some(rx) => rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())).map_err(|e| e == RecvTimeoutError::Timeout),
    };
    match (drain(out), drain(err)) {
        (Ok(stdout), Ok(stderr)) => ProcessResult { status, stdout, stderr, timed_out },
        _ => ProcessResult {
            status,
            stdout: Vec::new(),
            stderr: b"output drain timed out: a descendant still holds the pipe (e.g. an ssh ControlMaster)".to_vec(),
            timed_out: true,
        },
    }
}

/// On a signal: no new child, SIGTERM to the running ones, SIGKILL to any still there after
/// `grace`. Returns (running, killed).
pub fn stop_children(grace: Duration) -> (usize, usize) {
    let pids = {
        let mut r = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
        r.1 = true;
        r.0.clone()
    };
    for p in &pids {
        unsafe { libc::kill(*p as i32, libc::SIGTERM) };
    }
    let alive = |p: &u32| unsafe { libc::kill(*p as i32, 0) } == 0;
    let until = std::time::Instant::now() + grace;
    while pids.iter().any(alive) && std::time::Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    let left: Vec<u32> = pids.iter().copied().filter(alive).collect();
    for p in &left {
        unsafe { libc::kill(*p as i32, libc::SIGKILL) };
    }
    (pids.len(), left.len())
}
