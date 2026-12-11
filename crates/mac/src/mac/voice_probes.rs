//! `--probe-voice-send-match` and `--probe-voice-send-budget` (main.swift), for
//! `tool/test-voice-send.sh` and `tool/test-memory-budget.sh`.

use super::voice;
use crate::voice_send::{self as vs, Mode, Verdict};
use std::io::Read;

fn arg<'a>(a: &'a [String], flag: &str) -> Option<&'a str> {
    let i = a.iter().position(|x| x == flag)?;
    a.get(i + 1).map(String::as_str)
}

/// The decision for one transcript on stdin. Line 1 `phrase=<form>|none verdict=would-send|none(<why>)`;
/// on would-send, `scrub=keep` or `scrub=yes` and the text to deliver. Exit 0 would send, 1 not.
pub fn send_match(a: &[String]) -> i32 {
    let mut text = String::new();
    let _ = std::io::stdin().read_to_string(&mut text);
    let mic = arg(a, "--mic").unwrap_or("yes") != "no";
    let mode = match arg(a, "--mode").unwrap_or("shadow") {
        "shadow" => Mode::Shadow,
        "live" => Mode::Live,
        _ => Mode::Off,
    };
    let phrase = vs::find(&text).map(|m| m.phrase).unwrap_or_else(|| "none".into());
    match vs::verdict(mode, mic, &text) {
        Verdict::WouldSend(m) => {
            println!("phrase={phrase} verdict=would-send");
            match m.scrubbed {
                Some(k) => {
                    println!("scrub=yes");
                    print!("{k}");
                }
                None => println!("scrub=keep"),
            }
            0
        }
        Verdict::None(why) => {
            println!("phrase={phrase} verdict=none({why})");
            1
        }
    }
}

/// After a warm-up, N verdicts over varied texts and N/10 takeovers started and cancelled (the
/// 50 ms timer and its invalidation); `before=<KiB> after=<KiB> delta=<KiB>`. Never touches the
/// pasteboard's contents or posts a key (every takeover is cancelled before its first tick).
pub fn budget(a: &[String]) -> i32 {
    let n: usize = arg(a, "--probe-voice-send-budget").and_then(|v| v.parse().ok()).unwrap_or(20000);
    super::pill::start_app_for_probe();
    let long = "A long dictation sentence. ".repeat(40) + "Thank you very much.";
    let texts = ["Please rerun the tests and push. Thank you.", "I checked the build and it works, thanks.", "He said \"thanks\" to everyone. Thank you.", "好的，我看看。谢谢。", "No thanks at all here", long.as_str()];
    let round = |k: usize| {
        for i in 0..k {
            objc2::rc::autoreleasepool(|_| {
                let t = texts[i % texts.len()];
                let _ = vs::verdict(Mode::Live, true, t);
                if i % 10 == 0 {
                    let id = format!("budget-{i}");
                    voice::schedule_takeover(t, &id, true, voice::At { pid: None, window: None });
                    voice::cancel(&id, "budget probe");
                }
            });
        }
        super::pill::spin(0.2);
    };
    round(2000);
    let kib = || super::counters::footprint(super::sys::getpid()).map(|f| f.0 / 1024).unwrap_or(0) as i64;
    let before = kib();
    round(n);
    let after = kib();
    println!("before={before} after={after} delta={}", after - before);
    0
}
