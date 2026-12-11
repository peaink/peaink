//! The sway snippet delivery (SwaySnippetDelivery.swift's RemoteInsertScript v2 and
//! runRemoteInsert): one generated bash script over ssh to the sway host (config.toml `[delivery] sway_host`), payloads NUL-framed on
//! stdin, never in argv. The script's text is the Swift's byte for byte: its header is
//! `sway-insert-header.sh`, captured from the Swift build's `--probe-remote-script`, and
//! `tool/test-spike.sh` diffs the two binaries' scripts for every fixture snippet and option.
//! Only std: the sway tier needs no Apple framework.

use crate::snippets::{Step, SwayKey, MAX_ERASE};
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const VERSION: u32 = 2;
/// Below the Mac side's 15 s watchdog, so a killed ssh never leaves a script typing.
pub const REMOTE_TIMEOUT_S: u32 = 13;
const HEADER: &str = include_str!("sway-insert-header.sh");

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tier {
    Tmux,
    Primary,
    Clip,
}

impl Tier {
    pub fn parse(s: &str) -> Option<Tier> {
        Some(match s {
            "tmux" => Tier::Tmux,
            "primary" => Tier::Primary,
            "clip" => Tier::Clip,
            _ => return None,
        })
    }
    fn name(self) -> &'static str {
        match self {
            Tier::Tmux => "tmux",
            Tier::Primary => "primary",
            Tier::Clip => "clip",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Options {
    pub tier_override: Option<Tier>,
    pub remote_erase: usize,
    pub tmux_socket_name: Option<String>,
    pub check_screen_state: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options { tier_override: None, remote_erase: 0, tmux_socket_name: None, check_screen_state: true }
    }
}

enum Op {
    Paste(usize),
    Type(usize),
    Delay(f64),
    Key(SwayKey, usize),
}

/// A run of identical keys becomes one wtype / tmux call.
fn coalesce(steps: &[Step]) -> (Vec<Op>, Vec<String>) {
    let mut ops: Vec<Op> = Vec::new();
    let mut payloads = Vec::new();
    for step in steps {
        match step {
            Step::Paste(t) => {
                payloads.push(t.clone());
                ops.push(Op::Paste(payloads.len() - 1))
            }
            Step::Type(t) => {
                payloads.push(t.clone());
                ops.push(Op::Type(payloads.len() - 1))
            }
            Step::Delay(d) => ops.push(Op::Delay(*d)),
            Step::Key(k) => match ops.last_mut() {
                Some(Op::Key(prev, n)) if prev == k => *n += 1,
                _ => ops.push(Op::Key(k.clone(), 1)),
            },
        }
    }
    (ops, payloads)
}

/// The script and its payloads (Swift: `RemoteInsertScript.build`).
pub fn build(steps: &[Step], o: &Options) -> (String, Vec<String>) {
    let (ops, payloads) = coalesce(steps);
    let tmux_args = match &o.tmux_socket_name {
        Some(n) if !n.is_empty() && n.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_') => format!("-L {n}"),
        _ => String::new(),
    };
    let header = HEADER
        .strip_suffix('\n')
        .unwrap_or(HEADER)
        .replace("@VERSION@", &VERSION.to_string())
        .replace("@NTEXT@", &payloads.len().to_string())
        .replace("@ERASE@", &o.remote_erase.min(MAX_ERASE).to_string())
        .replace("@TIER@", o.tier_override.map(Tier::name).unwrap_or(""))
        .replace("@CHECK@", if o.check_screen_state { "1" } else { "0" })
        .replace("@TMUXARGS@", &tmux_args);
    let mut lines = vec![header];
    for op in ops {
        lines.push(match op {
            Op::Paste(i) => format!("do_paste \"${{T[{i}]}}\" || fail 21 paste"),
            Op::Type(i) => format!("do_type \"${{T[{i}]}}\" || fail 22 type"),
            Op::Delay(d) => format!("sleep {d:.3}"),
            Op::Key(k, n) => format!("do_key {} {} {} {n} || fail 23 key", k.wtype, k.tmux, k.shift as u8),
        });
    }
    lines.push("say \"done rc=0\"\nexit 0".into());
    (lines.join("\n") + "\n", payloads)
}

/// POSIX single-quote.
pub fn shell_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

pub fn ssh_command(script: &str) -> String {
    format!("timeout -k 1 {REMOTE_TIMEOUT_S} bash -c {}", shell_single_quote(script))
}

pub struct RemoteResult {
    pub exit_code: i32,
    pub tier: Option<String>,
    pub abort: Option<String>,
    pub timed_out: bool,
    pub elapsed_ms: u128,
    pub stderr_tail: String,
}

impl RemoteResult {
    pub fn ok(&self) -> bool {
        self.exit_code == 0 && !self.timed_out
    }
    /// The Swift's `RemoteInsertResult.summary`, which the live test reads.
    pub fn summary(&self) -> String {
        let mut s = format!("rc={} tier={} ms={}", self.exit_code, self.tier.as_deref().unwrap_or("-"), self.elapsed_ms);
        if let Some(a) = &self.abort {
            s += &format!(" abort={a}");
        }
        if self.timed_out {
            s += " TIMEOUT";
        }
        if !self.ok() && !self.stderr_tail.is_empty() {
            s += &format!(" stderr={}", self.stderr_tail.chars().take(160).collect::<String>());
        }
        s
    }
}

/// Runs the script on `target` with the payloads on stdin. Blocking; `timeout` kills ssh.
impl RemoteResult {
    /// No sway host in config.toml (`[delivery] sway_host`): nothing was sent.
    pub fn not_configured() -> RemoteResult {
        RemoteResult { exit_code: -1, tier: None, abort: None, timed_out: false, elapsed_ms: 0, stderr_tail: "no sway host configured (config.toml [delivery] sway_host)".into() }
    }
}

pub fn run_remote(target: &str, script: &str, payloads: &[String], timeout: Duration) -> RemoteResult {
    let mut stdin = Vec::new();
    for p in payloads {
        stdin.extend_from_slice(p.as_bytes());
        stdin.push(0);
    }
    let started = Instant::now();
    let fail = |why: String| RemoteResult { exit_code: -1, tier: None, abort: None, timed_out: false, elapsed_ms: started.elapsed().as_millis(), stderr_tail: why };
    let child = Command::new("/usr/bin/ssh")
        .args(["-o", "ConnectTimeout=5", "-o", "BatchMode=yes", "-o", "ServerAliveInterval=5", target, &ssh_command(script)])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => return fail(format!("ssh did not start: {e}")),
    };
    let mut cin = child.stdin.take();
    let writer = std::thread::spawn(move || {
        if let Some(c) = cin.as_mut() {
            let _ = c.write_all(&stdin);
        }
    });
    let read_all = |r: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut b = Vec::new();
            if let Some(mut r) = r {
                let _ = r.read_to_end(&mut b);
            }
            b
        })
    };
    let out = read_all(child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let err = read_all(child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if started.elapsed() >= timeout => {
                timed_out = true;
                let _ = child.kill();
                break child.wait().ok();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => break None,
        }
    };
    let _ = writer.join();
    let out = String::from_utf8_lossy(&out.join().unwrap_or_default()).into_owned();
    let err = String::from_utf8_lossy(&err.join().unwrap_or_default()).into_owned();
    let mut tier = None;
    let mut abort = None;
    for line in out.split('\n') {
        if let Some(t) = line.strip_prefix("tier:") {
            tier = t.split(' ').next().map(str::to_string);
        }
        if let Some(a) = line.strip_prefix("abort:") {
            abort = Some(a.to_string());
        }
    }
    RemoteResult {
        exit_code: status.and_then(|s| s.code()).unwrap_or(-1),
        tier,
        abort,
        timed_out,
        elapsed_ms: started.elapsed().as_millis(),
        stderr_tail: err.split('\n').rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snippets;

    #[test]
    fn coalesces_and_never_puts_text_in_the_script() {
        let e = snippets::parse(include_str!("../../../tool/fixtures/snippets-synthetic.toml")).unwrap();
        let f = snippets::fire(&e, "tqc", None).unwrap();
        let (s, p) = build(&f.steps, &Options { tmux_socket_name: Some("inkwire-probe".into()), ..Default::default() });
        assert_eq!(p, vec!["SYNTH-CHARLIE".to_string()]);
        assert!(!s.contains("SYNTH-CHARLIE"));
        assert!(s.contains("TM=(tmux -L inkwire-probe)\n"));
        assert!(s.ends_with("do_key Left Left 0 3 || fail 23 key\nsay \"done rc=0\"\nexit 0\n"));
        let (s, _) = build(&f.steps, &Options { tmux_socket_name: Some("bad;name".into()), ..Default::default() });
        assert!(s.contains("TM=(tmux )\n"));
        assert_eq!(shell_single_quote("a'b"), "'a'\\''b'");
    }
}
