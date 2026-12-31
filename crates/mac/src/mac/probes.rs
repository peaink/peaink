//! The `--probe-*` flags the bridge's tests drive, with the Swift bridge's arguments, output
//! and exit codes (main.swift), so `tool/test-mic-tap.sh`, `test-tap-retain.sh`,
//! `test-clipboard-keeper.sh` and `test-snippet-delivery.sh` run unmodified apart from
//! `DICTATION_BIN`. Plus `--probe-mac-deliver` (the delivery tier, spike-only) and
//! `--probe-tap-bench` (callback cost). None arms a tap or posts a key unless asked to by name
//! (`--probe-mac-deliver --post`, which also needs the grant).

use crate::modes::Here as _;
use super::counters::{bump, log, Counter, Heartbeat};
use super::deliver::{self, Focus, HidPoster, Poster, Recorder, Start};
use super::keeper::{Keeper, Save};
use super::kq::{self, Kq};
use super::pasteboard::{self, SAVE_CAP_BYTES};
use super::watch::{ProcWatch, SwitchFiles, SynergyLog};
use super::{proc, run, sys, tap};
use crate::{config, modes, option_tap, pointer, snippets, sway};
use objc2_core_graphics::{CGEvent, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventType};
use objc2_core_foundation::CFRetained;
use std::io::{Read, Write};
use std::ptr::NonNull;
use std::time::{Duration, Instant};

type Args = [String];

fn arg<'a>(a: &'a Args, flag: &str) -> Option<&'a str> {
    let i = a.iter().position(|x| x == flag)?;
    a.get(i + 1).map(String::as_str)
}

fn after<'a>(a: &'a Args, flag: &str) -> &'a [String] {
    a.iter().position(|x| x == flag).map(|i| &a[i + 1..]).unwrap_or(&[])
}

/// The arguments after `flag`'s own value (the probes that take a list).
fn trailing<'a>(a: &'a Args, flag: &str) -> &'a [String] {
    a.iter().position(|x| x == flag).and_then(|i| a.get(i + 2..)).unwrap_or(&[])
}

fn fail(msg: &str, code: i32) -> i32 {
    eprintln!("{msg}");
    code
}

fn kib() -> u64 {
    sys::usage(sys::getpid()).map(|u| u.footprint >> 10).unwrap_or(0)
}

fn flush() {
    let _ = std::io::stdout().flush();
}

/// Runs the probe named in `a`, if any (the Swift bridge matches a probe anywhere in argv).
pub fn dispatch(a: &Args) -> Option<i32> {
    let has = |f: &str| a.iter().any(|x| x == f);
    Some(if has("--probe-devices") {
        super::devices::probe()
    } else if has("--probe-trackpad") {
        super::trackpad::probe(after(a, "--probe-trackpad"))
    } else if has("--probe-mic-button") {
        mic_button(after(a, "--probe-mic-button"))
    } else if has("--probe-option-double-tap") {
        let mut s = String::new();
        let _ = std::io::stdin().read_to_string(&mut s);
        let c = config::get();
        for l in option_tap::probe_option_double_tap(&s, c.tap_max_hold_s, c.tap_max_gap_s) {
            println!("{l}");
        }
        0
    } else if has("--probe-pointer-watch") {
        pointer_watch(arg(a, "--probe-pointer-watch").and_then(|s| s.parse().ok()).unwrap_or(5.0))
    } else if has("--probe-pointer") {
        let remote = pointer::is_remote(&pointer::log_path());
        println!("{}", if remote { "remote" } else { "local" });
        i32::from(!remote)
    } else if has("--probe-snippet-mode") {
        for (name, sw) in [("sway", &modes::SNIPPETS_SWAY), ("mac", &modes::SNIPPETS_MAC)] {
            let (m, src) = sw.read();
            println!("{name}={} ({src})", m.word());
        }
        0
    } else if has("--probe-tap-watchdog") {
        tap_watchdog()
    } else if has("--probe-run-process") {
        let t0 = Instant::now();
        let r = run::run_process("/bin/sh", &["-c", "sleep 20 & echo started"], None, Duration::from_secs(5), None);
        println!("elapsed={:.1}s timedOut={} status={}", t0.elapsed().as_secs_f64(), r.timed_out, r.status);
        0
    } else if has("--probe-vnc-deliver") {
        if dictation_core::env::var_os("DICTATION_WINDOWS_SSH_TARGET").is_none() {
            println!("--probe-vnc-deliver needs DICTATION_WINDOWS_SSH_TARGET");
            return Some(2);
        }
        let mut text = String::new();
        let _ = std::io::stdin().read_to_string(&mut text);
        let normalized = crate::text::normalize_smart_punctuation(&text);
        let t0 = Instant::now();
        let ok = super::vnc::send_to_windows_daemon(&normalized);
        let fallback = if ok { "none" } else { crate::text::VncFallback::for_text(&normalized).word() };
        println!("daemon={} elapsed={:.1}s fallback={fallback}", if ok { "ok" } else { "failed" }, t0.elapsed().as_secs_f64());
        0
    } else if has("--probe-opus-dictation") {
        opus_dictation(after(a, "--probe-opus-dictation"))
    } else if has("--probe-keyterm-hits") {
        let Some(t) = arg(a, "--probe-keyterm-hits") else { return Some(64) };
        crate::keyterms::record_hits(t);
        crate::keyterms::stats(true)
    } else if has("--probe-polish-busy") {
        polish_busy(after(a, "--probe-polish-busy").first().map(String::as_str).unwrap_or("hello there from the probe"))
    } else if has("--probe-corpus-append") {
        corpus_append(after(a, "--probe-corpus-append"))
    } else if has("--probe-snippets-editor") {
        match after(a, "--probe-snippets-editor").first().filter(|p| p.parse::<u16>().is_ok()) {
            Some(p) => {
                println!("up {}", super::polish_call::editor_is_up(p));
                0
            }
            None => fail("usage: --probe-snippets-editor PORT", 64),
        }
    } else if has("--probe-apple-writer") {
        super::snippets_cli::probe_writer()
    } else if has("--probe-hotkeys") {
        super::hotkeys::probe(a)
    } else if has("--probe-recognize") {
        super::snippet_probes::recognize(a)
    } else if has("--probe-mac-policy") {
        super::snippet_probes::mac_policy(a)
    } else if has("--probe-mac-actions") {
        super::snippet_probes::mac_actions(a)
    } else if has("--probe-layout") {
        super::snippet_probes::layout_probe()
    } else if has("--probe-recognizer-bench") {
        super::snippet_probes::bench(a)
    } else if has("--probe-snippets") {
        super::snippet_probes::summary(a)
    } else if has("--probe-recorder-gate") {
        super::dictation_probes::recorder_gate()
    } else if has("--probe-sway-deliver") {
        super::dictation_probes::sway_deliver()
    } else if has("--probe-gpt-memory") {
        super::dictation_probes::gpt_memory(a)
    } else if has("--probe-cancel") {
        super::dictation_probes::cancel(a)
    } else if has("--probe-dictation") {
        super::dictation_probes::dictation_dry(a)
    } else if has("--probe-voice-send-match") {
        super::voice_probes::send_match(a)
    } else if has("--probe-voice-send-budget") {
        super::voice_probes::budget(a)
    } else if has("--probe-polish-pure") {
        super::pill_probes::polish_pure()
    } else if has("--probe-gpt-pill-model") {
        super::pill_probes::model()
    } else if has("--probe-gpt-pill-owner") {
        super::pill_probes::owner()
    } else if has("--probe-idle-style-keys") {
        super::pill_probes::idle_keys(after(a, "--probe-idle-style-keys"))
    } else if has("--probe-gpt-pill-name") {
        super::pill_probes::name(after(a, "--probe-gpt-pill-name"))
    } else if has("--probe-gpt-pill-placement") {
        super::pill_probes::placement(after(a, "--probe-gpt-pill-placement"))
    } else if has("--probe-pill-click-routes") {
        super::pill_probes::click_routes(after(a, "--probe-pill-click-routes"))
    } else if has("--probe-gpt-pill-styles") {
        super::pill_probes::styles(after(a, "--probe-gpt-pill-styles"))
    } else if has("--probe-gpt-pill") {
        super::pill_probes::visual(after(a, "--probe-gpt-pill"))
    } else if has("--probe-ambient-vector") {
        super::pill_probes::ambient_vector()
    } else if has("--probe-mic-keepalive") {
        super::recorder::probe_keepalive(arg(a, "--probe-mic-keepalive").and_then(|v| v.parse().ok()).unwrap_or(2.0))
    } else if has("--probe-meter-replay") {
        super::pill_probes::meter_replay(after(a, "--probe-meter-replay"))
    } else if has("--probe-chunk-join") {
        chunk_join(after(a, "--probe-chunk-join"))
    } else if has("--probe-footprint") {
        let pid = arg(a, "--probe-footprint").and_then(|p| p.parse().ok()).unwrap_or(sys::getpid());
        match sys::usage(pid) {
            Some(u) => {
                println!("pid {pid}: phys_footprint {} KiB, peak {} KiB", u.footprint / 1024, u.peak_footprint / 1024);
                0
            }
            None => {
                println!("cannot read the footprint of pid {pid}");
                2
            }
        }
    } else if has("--probe-proc-events") {
        proc_events(arg(a, "--probe-proc-events").and_then(|s| s.parse().ok()).unwrap_or(5.0), trailing(a, "--probe-proc-events"))
    } else if has("--probe-proc") {
        probe_proc(arg(a, "--probe-proc"))
    } else if has("--probe-heartbeat") {
        let hb = Heartbeat::default();
        let _ = hb.line();
        bump(Counter::Spawn);
        bump(Counter::LogEvent);
        bump(Counter::LogEvent);
        std::thread::sleep(Duration::from_millis(100));
        println!("{}", hb.line());
        0
    } else if has("--probe-switch-watch") {
        switch_watch(arg(a, "--probe-switch-watch").and_then(|s| s.parse().ok()).unwrap_or(5.0), trailing(a, "--probe-switch-watch"))
    } else if has("--probe-main-queue") {
        main_queue()
    } else if has("--probe-access") {
        let (listen, post) = sys::preflight();
        println!("accessibility={} listen-event={listen} post-event={post} (preflight only: nothing requested)", sys::ax_trusted());
        0
    } else if has("--probe-style-keys") {
        style_keys()
    } else if has("--probe-tap-retain") {
        tap_retain(arg(a, "--probe-tap-retain").and_then(|n| n.parse().ok()).unwrap_or(50_000))
    } else if has("--probe-tap-bench") {
        tap_bench(arg(a, "--probe-tap-bench").and_then(|n| n.parse().ok()).unwrap_or(10_000_000))
    } else if has("--probe-pasteboard-helper") {
        pasteboard_helper(a)
    } else if has("--probe-clipboard-memory") {
        clipboard_memory(a)
    } else if has("--probe-remote-script") || has("--probe-snippet-deliver") {
        snippet_probe(a, has("--probe-snippet-deliver"))
    } else if has("--probe-mac-deliver") {
        mac_deliver(a)
    } else if has("--probe-dictation-paste") {
        dictation_paste(a)
    } else {
        return None;
    })
}

/// --probe-proc NAME: what `pgrep -x NAME` lists, with each start time, then the newest.
fn probe_proc(name: Option<&str>) -> i32 {
    let Some(name) = name.filter(|n| !n.starts_with('-')) else {
        println!("usage: --probe-proc NAME");
        return 2;
    };
    for p in proc::processes(name) {
        let start = p.start.map(|(s, u)| format!("{s}.{u:06}")).unwrap_or_else(|| "unknown".into());
        println!("pid {} uid {} start {start}", p.pid, p.uid);
    }
    println!("newest {}", proc::newest(name).map(|e| e.pid.to_string()).unwrap_or_else(|| "none".into()));
    let t0 = Instant::now();
    for _ in 0..200 {
        let _ = proc::newest(name);
    }
    eprintln!("scan {:.0} us per lookup", t0.elapsed().as_secs_f64() * 1e6 / 200.0);
    0
}

/// Runs a kqueue loop for `seconds`, with `setup` registering the watchers under test.
fn run_loop_for(seconds: f64, setup: impl FnOnce(&mut Kq)) -> i32 {
    let Ok(mut kq) = Kq::new() else { return fail("kqueue failed", 2) };
    setup(&mut kq);
    kq.timer(kq::timer_id(), (seconds * 1000.0) as u64, false, 0, |kq, _| kq.stop());
    kq.run();
    0
}

fn switch_watch(seconds: f64, paths: &[String]) -> i32 {
    if paths.is_empty() {
        println!("usage: --probe-switch-watch SECONDS PATH...");
        return 2;
    }
    run_loop_for(seconds, |kq| {
        let w = SwitchFiles::start(kq, paths, |_| {
            println!("changed");
            flush();
        });
        std::mem::forget(w);
    })
}

fn pointer_watch(seconds: f64) -> i32 {
    run_loop_for(seconds, |kq| {
        let w = SynergyLog::start(
            kq,
            pointer::log_path(),
            |remote| {
                println!("{}", if remote { "pointer remote" } else { "pointer local" });
                flush();
            },
            |_| {
                println!("server-started");
                flush();
            },
        );
        // The Swift watcher's own 60 s backstop (the daemon drives it from the minute tick).
        let w2 = w.clone();
        kq.timer(kq::timer_id(), 60_000, true, 5000, move |kq, _| SynergyLog::backstop(&w2, kq));
        std::mem::forget(w);
    })
}

fn proc_events(seconds: f64, names: &[String]) -> i32 {
    if names.is_empty() {
        println!("usage: --probe-proc-events SECONDS NAME...");
        return 2;
    }
    let start = Instant::now();
    run_loop_for(seconds, |kq| {
        let w = ProcWatch::start(kq, names.to_vec(), move |_, _, event| {
            println!("{:5.2} {event}", start.elapsed().as_secs_f64());
            flush();
        });
        for n in names {
            println!("armed {n} newest={}", proc::newest(n).map(|e| e.pid.to_string()).unwrap_or_else(|| "none".into()));
        }
        flush();
        std::mem::forget(w);
    })
}

/// The tap watchdog's probe (main.swift --probe-tap-watchdog): a listen-only tap for an unused
/// mouse button stands in for each of the three taps, is disabled the way a timed-out tap is,
/// and one tick must re-enable it with one log line; a tick over a healthy tap logs nothing.
fn tap_watchdog() -> i32 {
    let mask = 1u64 << CGEventType::OtherMouseDown.0;
    let Some(port) = (unsafe {
        CGEvent::tap_create(
            objc2_core_graphics::CGEventTapLocation::SessionEventTap,
            objc2_core_graphics::CGEventTapPlacement::TailAppendEventTap,
            objc2_core_graphics::CGEventTapOptions::ListenOnly,
            mask,
            Some(tap::local_evidence_cb),
            std::ptr::null_mut(),
        )
    }) else {
        println!("{{\"error\":\"no tap\"}}");
        return 2;
    };
    let mut results = Vec::new();
    for name in ["firewall", "snippet", "local-evidence"] {
        tap::set_slot_for_probe(name, Some(port.clone()));
        CGEvent::tap_enable(&port, false);
        let off = !CGEvent::tap_is_enabled(&port);
        tap::health_tick(&log);
        let ok = off && CGEvent::tap_is_enabled(&port);
        tap::health_tick(&log);
        tap::set_slot_for_probe(name, None);
        results.push((name, ok));
    }
    let pass = results.iter().all(|r| r.1);
    let map: serde_json::Map<String, serde_json::Value> = results.iter().map(|(n, ok)| (n.to_string(), (*ok).into())).collect();
    println!("{}", serde_json::json!({"pass": pass, "reenabled": map}));
    i32::from(!pass)
}

/// The entry's run loop drains work sent to the main thread (main.swift --probe-main-queue):
/// a block from a timer on the main run loop and one from another thread must both run within
/// 2 s, inside the daemon's own app event loop.
fn main_queue() -> i32 {
    use std::sync::atomic::{AtomicU32, Ordering};
    static SEEN: AtomicU32 = AtomicU32::new(0);
    fn mark(name: &str) {
        println!("{name} ran");
        flush();
        if SEEN.fetch_add(1, Ordering::SeqCst) + 1 == 2 {
            std::process::exit(0);
        }
    }
    let _t = sys::add_timer(0.05, 0.0, || sys::on_main(|| mark("main-run-loop block")));
    std::thread::spawn(|| sys::on_main(|| mark("block from another thread")));
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(2));
        println!("timed out: {} of 2 ran", SEEN.load(Ordering::SeqCst));
        std::process::exit(1);
    });
    super::app::park_main_thread()
}

fn mic_button(a: &[String]) -> i32 {
    match (a.len(), a.first().and_then(|k| k.parse::<i64>().ok()), a.get(1).map(String::as_str)) {
        (2, Some(kc), Some(ar @ ("0" | "1"))) => {
            println!("{}", if option_tap::mic_button_toggles(kc, ar == "1") { "toggle" } else { "ignore" });
            0
        }
        _ => fail("usage: --probe-mic-button <keycode> <autorepeat 0|1>", 2),
    }
}

/// The three callbacks fed fresh key events the way the system does: the retain count one
/// event gains (+0, exact) and resident growth over `n` events (bound 2 MB).
/// The polish styles' quick keys through the real firewall callback: consumed (the callback
/// returns no event) only while a recording is on, each with the note the shell acts on; every
/// other key, and the same keys outside a recording, pass. Hermetic: synthetic events, no tap.
fn style_keys() -> i32 {
    use objc2_core_graphics::CGEventField;
    use std::sync::atomic::Ordering::SeqCst;
    tap::GPT_LIVE.store(true, SeqCst);
    let rx = tap::notes();
    let Some(src) = CGEventSource::new(CGEventSourceStateID::Private) else { return fail("cannot create an event source", 2) };
    let proxy = NonNull::<std::ffi::c_void>::dangling().as_ptr().cast();
    let (alt, shift, cmd) = (CGEventFlags::MaskAlternate, CGEventFlags::MaskShift, CGEventFlags::MaskCommand);
    let mut failures = 0;
    let mut case = |name: &str, capture: bool, code: u16, down: bool, flags: CGEventFlags, repeat: bool, want_consumed: bool, want_note: Option<&str>| {
        tap::CAPTURE.store(capture, SeqCst);
        let Some(e) = CGEvent::new_keyboard_event(Some(&src), code, down) else { return };
        CGEvent::set_flags(Some(&e), flags);
        if repeat {
            CGEvent::set_integer_value_field(Some(&e), CGEventField::KeyboardEventAutorepeat, 1);
        }
        let ty = if down { CGEventType::KeyDown } else { CGEventType::KeyUp };
        // A live event for the length of the call, as the tap would pass it.
        let consumed = tap::firewall_cb(proxy, ty, NonNull::from(&*e), std::ptr::null_mut()).is_null();
        let mut got = None;
        while let Ok(n) = rx.try_recv() {
            if let tap::Note::Style(q) = n {
                got = Some(format!("{q:?}"));
            }
        }
        let ok = consumed == want_consumed && got.as_deref() == want_note;
        if !ok {
            failures += 1;
        }
        println!("{name}: {} note={}  {}", if consumed { "consumed" } else { "passed" }, got.as_deref().unwrap_or("-"), if ok { "OK" } else { "FAIL" });
    };
    case("not recording, ⌥1 down", false, 18, true, alt, false, false, None);
    case("not recording, ⌥1 up", false, 18, false, alt, false, false, None);
    case("recording, ⌥1 down", true, 18, true, alt, false, true, Some("Pick(1)"));
    case("recording, ⌥1 auto-repeat", true, 18, true, alt, true, true, None);
    case("recording, ⌥1 up", true, 18, false, alt, false, true, None);
    case("recording, ⌥0 down (Raw)", true, 29, true, alt, false, true, Some("Pick(0)"));
    case("recording stopped, ⌥0 up still consumed", false, 29, false, alt, false, true, None);
    case("recording stopped, next ⌥0 down passes", false, 29, true, alt, false, false, None);
    case("not recording, ⌥0 up passes", false, 29, false, alt, false, false, None);
    case("recording, ⌥Tab", true, 48, true, alt, false, true, Some("Next"));
    case("recording, ⌥Tab up", true, 48, false, alt, false, true, None);
    case("recording, ⌥⇧Tab", true, 48, true, alt | shift, false, true, Some("Prev"));
    case("recording, ⌥⇧Tab up", true, 48, false, alt | shift, false, true, None);
    case("recording, ⌥→", true, 124, true, alt, false, true, Some("Next"));
    case("recording, ⌥→ up", true, 124, false, alt, false, true, None);
    case("recording, ⌥←", true, 123, true, alt, false, true, Some("Prev"));
    case("recording, ⌥← up", true, 123, false, alt, false, true, None);
    case("recording, ⌥3 down (its key-up will be lost)", true, 20, true, alt, false, true, Some("Pick(3)"));
    case("key-up lost, recording stopped: a fresh 3 down passes", false, 20, true, CGEventFlags(0), false, false, None);
    case("and its key-up passes", false, 20, false, CGEventFlags(0), false, false, None);
    case("recording, plain 1", true, 18, true, CGEventFlags(0), false, false, None);
    case("recording, ⇧⌥1", true, 18, true, alt | shift, false, false, None);
    case("recording, ⌘⌥1", true, 18, true, alt | cmd, false, false, None);
    case("recording, ⌥A", true, 0, true, alt, false, false, None);
    case("recording, plain Tab", true, 48, true, CGEventFlags(0), false, false, None);
    tap::CAPTURE.store(false, SeqCst);
    println!("style keys: {failures} failure(s)");
    i32::from(failures != 0)
}

fn tap_retain(n: usize) -> i32 {
    let Some(src) = CGEventSource::new(CGEventSourceStateID::Private) else { return fail("cannot create an event source", 2) };
    let key = || CGEvent::new_keyboard_event(Some(&src), 0, true);
    let resident = || sys::usage(sys::getpid()).map(|u| u.resident as i64).unwrap_or(-1);
    let proxy = NonNull::<std::ffi::c_void>::dangling().as_ptr().cast();
    let callbacks: [(&str, tap::Cb); 3] = [("firewall", tap::firewall_cb), ("snippet", tap::snippet_cb), ("local-evidence", tap::local_evidence_cb)];
    let mut failures = 0;
    for (name, cb) in callbacks {
        let Some(probe) = key() else { return fail("cannot create a key event", 2) };
        let call = |e: &CFRetained<CGEvent>| unsafe { cb(proxy, CGEventType::KeyDown, NonNull::from(&**e), std::ptr::null_mut()) };
        let before = probe.retain_count();
        call(&probe);
        let delta = probe.retain_count() as i64 - before as i64;
        for _ in 0..1000 {
            objc2::rc::autoreleasepool(|_| key().map(|e| call(&e)));
        }
        let r0 = resident();
        for _ in 0..n {
            objc2::rc::autoreleasepool(|_| key().map(|e| call(&e)));
        }
        let grew = (resident() - r0) / 1024;
        let ok = delta == 0 && r0 >= 0 && grew < 2048;
        if !ok {
            failures += 1;
        }
        println!("{name}: retain +{delta} per event, resident +{grew} KiB over {n} fresh events  {}", if ok { "OK" } else { "LEAK" });
    }
    i32::from(failures != 0)
}

/// ns per callback on one event, with every rule live (the worst case), and the instructions
/// the kernel counted for the loop: the "tap callback cost" pass criterion.
fn tap_bench(n: u64) -> i32 {
    tap::GPT_LIVE.store(true, std::sync::atomic::Ordering::Relaxed);
    super::snippets_live::MAC_MODE.store(2, std::sync::atomic::Ordering::Relaxed);
    let Some(src) = CGEventSource::new(CGEventSourceStateID::Private) else { return 2 };
    let events = [
        (CGEventType::KeyDown, CGEvent::new_keyboard_event(Some(&src), 0, true)),
        (CGEventType::FlagsChanged, CGEvent::new_keyboard_event(Some(&src), 58, true)),
    ];
    let proxy = NonNull::<std::ffi::c_void>::dangling().as_ptr().cast();
    for (name, cb) in [("firewall", tap::firewall_cb as tap::Cb), ("snippet", tap::snippet_cb as tap::Cb)] {
        for (ty, e) in &events {
            let Some(e) = e else { return 2 };
            let p = NonNull::from(&**e);
            let u0 = sys::usage(sys::getpid()).unwrap_or_default();
            let t0 = Instant::now();
            for _ in 0..n {
                std::hint::black_box(unsafe { cb(proxy, std::hint::black_box(*ty), p, std::ptr::null_mut()) });
            }
            let ns = t0.elapsed().as_nanos() as f64 / n as f64;
            let u1 = sys::usage(sys::getpid()).unwrap_or_default();
            println!("{{\"callback\":\"{name}\",\"event\":{},\"ns_per_event\":{ns:.2},\"instructions_per_event\":{:.1}}}", ty.0, (u1.instructions - u0.instructions) as f64 / n as f64);
        }
    }
    0
}

/// The other app in --probe-clipboard-memory: a separate process, so reads go to pasteboardd.
fn pasteboard_helper(a: &Args) -> i32 {
    let rest = after(a, "--probe-pasteboard-helper");
    let (Some(mode), Some(name)) = (rest.first(), rest.get(1)) else {
        return fail("usage: --probe-pasteboard-helper write|hash|copy|release|stash|unstash NAME [--tiff-bytes N]", 2);
    };
    let pb = pasteboard::open(Some(name));
    match mode.as_str() {
        "write" => pasteboard::write_noise(&pb, arg(a, "--tiff-bytes").and_then(|n| n.parse().ok()).unwrap_or(7680 * 4320 * 4)),
        "copy" => pasteboard::set_string(&pb, "copied elsewhere"),
        "hash" => {}
        "release" => {
            sys::pasteboard_release_globally(&pb);
            return 0;
        }
        "stash" | "unstash" => {
            let general = pasteboard::open(None);
            let (from, to) = if mode == "stash" { (&general, &pb) } else { (&pb, &general) };
            if mode == "unstash" {
                if let Some(mark) = arg(a, "--if-text") {
                    if pasteboard::string(&general).as_deref() != Some(mark) && !pasteboard::holds_inkwire_item(&general) {
                        sys::pasteboard_release_globally(&pb);
                        println!("kept: the clipboard changed during the test (the newer copy wins)");
                        return 4;
                    }
                }
            }
            let pasteboard::Capture::Saved(s) = pasteboard::Saved::capture(from, SAVE_CAP_BYTES) else { return fail("over the cap", 3) };
            s.restore(to);
            if mode == "unstash" {
                sys::pasteboard_release_globally(&pb);
            }
            println!("{}", pasteboard::hashes(to));
            return 0;
        }
        m => return fail(&format!("unknown mode {m}"), 2),
    }
    println!("{}", pasteboard::hashes(&pb));
    0
}

fn clipboard_memory(a: &Args) -> i32 {
    if a.iter().any(|x| x == "--live") {
        let cap = arg(a, "--cap").and_then(|c| c.parse().ok()).unwrap_or(SAVE_CAP_BYTES);
        return match Keeper::new(None).save(cap) {
            Save::Held(h) => {
                println!("saved cap={cap} total={} [{}]", h.bytes, h.sizes);
                0
            }
            Save::OverCap(s) => {
                println!("overCap cap={cap} [{s}]");
                3
            }
            Save::Failed(w) => fail(&w, 2),
        };
    }
    let scenario = arg(a, "--scenario").unwrap_or("delivered");
    if !["delivered", "bridge-died", "user-copied", "bridge-killed", "other-paste"].contains(&scenario) {
        return fail(&format!("unknown scenario {scenario}"), 2);
    }
    if scenario == "bridge-killed" && !sys::is_group_leader() {
        return fail("bridge-killed kills its process group: run it as the group leader", 2);
    }
    let name = format!("com.vanjobber.dictation.probe-memory-{}", sys::getpid());
    let Ok(me) = std::env::current_exe().and_then(|p| p.canonicalize()) else { return 2 };
    let helper = |args: &[&str]| -> Result<String, i32> {
        let out = run::output(std::process::Command::new(&me).arg("--probe-pasteboard-helper").args(args)).map_err(|_| 2)?;
        if !out.status.success() {
            return Err(fail(&format!("helper {} exited {:?}: {}", args[0], out.status.code(), String::from_utf8_lossy(&out.stderr)), 2));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    let pb = pasteboard::open(Some(&name));
    let keeper = Keeper::new(Some(&name));
    if let Err(c) = helper(&["copy", &name]) {
        return c;
    }
    let mut save_ms = Vec::new();
    for _ in 0..5 {
        keeper.prepare();
        std::thread::sleep(Duration::from_millis(300));
        let t0 = Instant::now();
        let Save::Held(_) = keeper.save(SAVE_CAP_BYTES) else { return fail("the text clipboard was not saved", 2) };
        save_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    let tiff = arg(a, "--tiff-bytes").map(str::to_string);
    let mut wargs = vec!["write", name.as_str()];
    if let Some(t) = &tiff {
        wargs.extend(["--tiff-bytes", t.as_str()]);
    }
    let wrote = match helper(&wargs) {
        Ok(w) => w,
        Err(c) => return c,
    };
    keeper.prepare();
    std::thread::sleep(Duration::from_millis(300));
    let mut stages = vec![("start", kib())];
    let mut copied = String::new();
    let outcome = objc2::rc::autoreleasepool(|_| -> Result<(), i32> {
        let Save::Held(mut hold) = keeper.save(SAVE_CAP_BYTES) else { return Err(fail("the image was not saved", 2)) };
        stages.push(("saved", kib()));
        let ours = keeper.write(&mut hold, "x", &pb, SAVE_CAP_BYTES).map_err(|why| fail(&why, 2))?;
        stages.push(("pasting", kib()));
        match scenario {
            "bridge-died" => {}
            "other-paste" => {
                pasteboard::set_transient("other delivery", &pb);
            }
            "bridge-killed" => {
                println!("wrote {wrote} pasteboard {name}");
                use std::io::Write;
                let _ = std::io::stdout().flush();
                sys::kill_own_group();
            }
            "user-copied" => {
                copied = helper(&["copy", &name])?;
                if hold.restore(ours).is_none() {
                    return Err(fail("restored over a newer copy", 1));
                }
            }
            _ => {
                if let Some(why) = hold.restore(ours) {
                    return Err(fail(&format!("not restored: {why}"), 1));
                }
            }
        }
        stages.push(("restored", kib()));
        Ok(())
    });
    if let Err(c) = outcome {
        return c;
    }
    std::thread::sleep(Duration::from_millis(500));
    stages.push(("delivered", kib()));
    let zombies = run::output(std::process::Command::new("/bin/ps").args(["-axo", "ppid=,stat="])).map(|o| {
        String::from_utf8_lossy(&o.stdout)
            .lines()
            .filter(|l| {
                let f: Vec<&str> = l.split_whitespace().collect();
                f.len() == 2 && f[0] == sys::getpid().to_string() && f[1].starts_with('Z')
            })
            .count() as i64
    });
    let now = match helper(&["hash", &name]) {
        Ok(h) => h,
        Err(c) => return c,
    };
    let right = match scenario {
        "user-copied" => now == copied,
        "other-paste" => pasteboard::holds_inkwire_item(&pb) && pasteboard::string(&pb).as_deref() == Some("other delivery"),
        _ => now == wrote,
    };
    sys::pasteboard_release_globally(&pb);
    let peak = sys::usage(sys::getpid()).map(|u| u.peak_footprint >> 10).unwrap_or(0);
    println!("{} peak={peak}", stages.iter().map(|(s, k)| format!("{s}={k}")).collect::<Vec<_>>().join(" "));
    let best = save_ms.iter().cloned().fold(f64::INFINITY, f64::min);
    println!("text-save-ms best={best:.2} all={}", save_ms.iter().map(|m| format!("{m:.2}")).collect::<Vec<_>>().join(","));
    println!("zombie children: {}", zombies.unwrap_or(-1));
    let want = match scenario {
        "user-copied" => "the newer copy",
        "other-paste" => "the other delivery's paste item",
        _ => "the image, byte-identical",
    };
    println!("scenario {scenario}: clipboard {} ({want})", if right { "right" } else { "WRONG" });
    i32::from(!right)
}

/// --probe-remote-script / --probe-snippet-deliver --trigger T [--from F] [--boundary C]
/// [--erase none|remote] [--tier T] [--tmux-socket-name N] [--no-screen-state-check]
fn snippet_probe(a: &Args, deliver: bool) -> i32 {
    let path = arg(a, "--from").map(std::path::PathBuf::from).unwrap_or_else(|| config::get().snippets_file());
    let Ok(text) = std::fs::read_to_string(&path) else { return fail(&format!("cannot read {}", path.display()), 2) };
    let entries = match snippets::parse(&text) {
        Ok(e) => e,
        Err(e) => return fail(&format!("{} is invalid:\n{}", path.display(), e.join("\n")), 2),
    };
    let Some(trigger) = arg(a, "--trigger") else { return fail("--trigger <trigger> is required", 2) };
    let Some(f) = snippets::fire(&entries, trigger, arg(a, "--boundary").and_then(|b| b.chars().next())) else {
        return fail(&format!("no expandable snippet with trigger {trigger}"), 2);
    };
    let mut o = sway::Options::default();
    if let Some(t) = arg(a, "--tier") {
        let Some(tier) = sway::Tier::parse(t) else { return fail("--tier must be one of tmux|primary|clip", 2) };
        o.tier_override = Some(tier);
    }
    o.tmux_socket_name = arg(a, "--tmux-socket-name").map(str::to_string);
    o.check_screen_state = !a.iter().any(|x| x == "--no-screen-state-check");
    match arg(a, "--erase").unwrap_or("none") {
        "none" => {}
        "remote" => o.remote_erase = f.erase,
        // The script is the same as none's; only a delivery would post the Deletes.
        "inband" if !deliver => {}
        "inband" => return fail("--erase inband posts Deletes at the HID point: not in the spike (phase 2)", 3),
        _ => return fail("--erase must be one of none|inband|remote", 2),
    }
    let (script, payloads) = sway::build(&f.steps, &o);
    if !deliver {
        print!("{script}");
        return fail(&format!("payloads={} bytes={}", payloads.len(), payloads.iter().map(|p| p.len()).sum::<usize>()), 0);
    }
    let r = match config::sway_host() {
        Some(h) => sway::run_remote(&h, &script, &payloads, Duration::from_secs(15)),
        None => sway::RemoteResult::not_configured(),
    };
    eprintln!("[snippet] {} delivery {} erase=x{}", f.id, if r.ok() { "OK" } else { "FAILED" }, o.remote_erase);
    fail(&format!("probe-snippet-deliver: {}", r.summary()), if r.ok() { 0 } else { 1 })
}

/// Focus for the dry run: the real frontmost app, or one that changes after the first read.
struct ScriptedFocus {
    real: deliver::SystemFocus,
    change_after_start: bool,
    reads: std::cell::Cell<u32>,
}

impl Focus for ScriptedFocus {
    fn front_pid(&self) -> Option<i32> {
        let n = self.reads.get();
        self.reads.set(n + 1);
        let p = self.real.front_pid();
        if self.change_after_start && n > 0 {
            p.map(|p| p + 1)
        } else {
            p
        }
    }
    fn window(&self, pid: Option<i32>) -> Option<CFRetained<objc2_application_services::AXUIElement>> {
        self.real.window(pid)
    }
}

/// --probe-mac-deliver --text T [--return] [--scenario same-app|app-changed]
///   Dry (default): the whole tier on a private pasteboard holding a marker string; the events
///   are built and recorded, never posted. Checks the paste item, Cmd+V's fields, the Return
///   rule and that the keeper put the marker back. Exit 0 when all hold.
/// --probe-mac-deliver --post --text T [--return] [--wait S]
///   The operator's checklist only: real keys into the frontmost app after S s (default 3),
///   on the real clipboard. Refuses without the Accessibility grant.
fn mac_deliver(a: &Args) -> i32 {
    let text = arg(a, "--text").unwrap_or("inkwire-mac-spike delivery test");
    let send_return = a.iter().any(|x| x == "--return");
    let delay = Duration::from_secs_f64(config::get().return_delay_s);
    if a.iter().any(|x| x == "--post") {
        if !sys::ax_trusted() {
            return fail("refusing --post: this binary has no Accessibility grant (nothing was requested)", 77);
        }
        let wait = arg(a, "--wait").and_then(|w| w.parse().ok()).unwrap_or(3.0);
        eprintln!("posting into the frontmost app in {wait} s ...");
        std::thread::sleep(Duration::from_secs_f64(wait));
        let focus = deliver::SystemFocus;
        let start = deliver::start_of(&focus);
        let pb = pasteboard::open(None);
        let keeper = Keeper::new(None);
        keeper.prepare();
        std::thread::sleep(Duration::from_millis(300));
        let req = deliver::Request { text, send_return, return_delay: delay };
        let r = deliver::deliver(&req, &pb, &keeper, &mut HidPoster, &focus, &start);
        r.lines.iter().for_each(|l| println!("{l}"));
        return i32::from(!r.pasted);
    }
    let scenario = arg(a, "--scenario").unwrap_or("same-app");
    let name = format!("com.vanjobber.dictation.probe-deliver-{}", sys::getpid());
    let pb = pasteboard::open(Some(&name));
    let marker = format!("the user's clipboard {}", sys::getpid());
    pasteboard::set_string(&pb, &marker);
    let keeper = Keeper::new(Some(&name));
    keeper.prepare();
    std::thread::sleep(Duration::from_millis(300));
    let focus = ScriptedFocus { real: deliver::SystemFocus, change_after_start: scenario == "app-changed", reads: Default::default() };
    let start: Start = deliver::start_of(&focus);
    let mut rec = Recorder::default();
    let req = deliver::Request { text, send_return, return_delay: delay };
    let r = deliver::deliver(&req, &pb, &keeper, &mut rec, &focus, &start);
    let after = pasteboard::string(&pb);
    sys::pasteboard_release_globally(&pb);
    println!("ax: {}", if sys::ax_trusted() { "trusted" } else { "not trusted (window rule unknown; app rule decides)" });
    rec.0.iter().for_each(|l| println!("event {l}"));
    r.lines.iter().for_each(|l| println!("{l}"));
    let cmd_v = rec.0.first().is_some_and(|l| l == "key=9 down flags=0x100000 tag=inkwire source=private");
    let want_return = send_return && scenario == "same-app" && start.pid.is_some();
    let ok = r.pasted && cmd_v && r.returned == want_return && after.as_deref() == Some(marker.as_str()) && rec.0.len() == if want_return { 4 } else { 2 };
    println!("verdict: {}", if ok { "OK" } else { "FAILED" });
    i32::from(!ok)
}

/// A poster that cannot post (no event source): the dictation's text must stay on the clipboard.
struct NoPost;

impl Poster for NoPost {
    fn press(&mut self, _: u16, _: CGEventFlags) -> bool {
        false
    }
}

/// --probe-dictation-paste --scenario S: a dictation's paste through the keeper (voice-send's
/// takeover, item 525) on a private pasteboard, Cmd+V built and recorded, never posted. One line,
/// `scenario S: clipboard right|WRONG (...)`, exit 0 when right. Scenarios:
///   text        the person's text comes back after the paste, byte for byte
///   empty       an empty clipboard comes back empty
///   image       a 1 MB image comes back byte-identical
///   user-copied another app copies after the paste: the newer copy stays
///   copied-while-saving  another app copies once the clipboard is saved, before the text is on it: the newer copy
///               comes back, not the saved one
///   copied-between-pastes  the same between two pastes of one delivery (a snippet's or a hotkey chain's)
///   not-posted  the Cmd+V cannot be posted: the dictation stays on the clipboard
///   orca-unseen the paste is kept on purpose (Orca never showed it): the dictation stays
///   over-cap    the person's clipboard is over the cap: pasted all the same, the dictation stays
fn dictation_paste(a: &Args) -> i32 {
    /// Two pastes of one delivery with another app's copy between them.
    fn copied_between_pastes(pb: &objc2_app_kit::NSPasteboard, keeper: &Keeper, copy: &dyn Fn() -> Result<String, i32>, hash: &dyn Fn() -> Result<String, i32>) -> i32 {
        let Save::Held(mut hold) = keeper.save(SAVE_CAP_BYTES) else { return fail("the clipboard was not saved", 2) };
        if let Err(why) = keeper.write(&mut hold, "the first paste", pb, SAVE_CAP_BYTES) {
            return fail(&why, 2);
        }
        let copied = match copy() {
            Ok(h) => h,
            Err(c) => return c,
        };
        let ours = match keeper.write(&mut hold, "the second paste", pb, SAVE_CAP_BYTES) {
            Ok(cc) => cc,
            Err(why) => return fail(&why, 2),
        };
        let pasted = pasteboard::string(pb).as_deref() == Some("the second paste");
        let line = hold.restore(ours).map_or("clipboard restored by the keeper".into(), |w| format!("clipboard not restored: {w}"));
        std::thread::sleep(Duration::from_millis(300));
        let right = pasted && hash() == Ok(copied);
        sys::pasteboard_release_globally(pb);
        println!("after: {line}");
        println!("scenario copied-between-pastes: clipboard {} (the newer copy, back after the second paste)", if right { "right" } else { "WRONG" });
        i32::from(!right)
    }

    let scenario = arg(a, "--scenario").unwrap_or("text");
    if !["text", "empty", "image", "user-copied", "copied-while-saving", "copied-between-pastes", "not-posted", "orca-unseen", "over-cap"].contains(&scenario) {
        return fail(&format!("unknown scenario {scenario}"), 2);
    }
    let name = format!("com.vanjobber.dictation.probe-dictation-paste-{}", sys::getpid());
    let Ok(me) = std::env::current_exe().and_then(|p| p.canonicalize()) else { return 2 };
    let helper = |args: &[&str]| -> Result<String, i32> {
        let out = run::output(std::process::Command::new(&me).arg("--probe-pasteboard-helper").args(args)).map_err(|_| 2)?;
        if !out.status.success() {
            return Err(fail(&format!("helper {} exited {:?}: {}", args[0], out.status.code(), String::from_utf8_lossy(&out.stderr)), 2));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    let pb = pasteboard::open(Some(&name));
    match scenario {
        "empty" => {
            pb.clearContents();
        }
        "image" => {
            if let Err(c) = helper(&["write", &name, "--tiff-bytes", "1048576"]) {
                return c;
            }
        }
        _ => pasteboard::set_string(&pb, &format!("the person's clipboard {}", sys::getpid())),
    }
    let before = match helper(&["hash", &name]) {
        Ok(h) => h,
        Err(c) => return c,
    };
    let mut keeper = Keeper::new(Some(&name));
    if scenario == "copied-while-saving" {
        // The other app: a process of its own, once, as soon as the first save is answered.
        let (me, name, once) = (me.clone(), name.clone(), std::sync::Once::new());
        keeper.on_saved = Some(Box::new(move || {
            once.call_once(|| {
                let _ = run::output(std::process::Command::new(&me).args(["--probe-pasteboard-helper", "copy", &name]));
            })
        }));
    }
    keeper.prepare();
    std::thread::sleep(Duration::from_millis(300));
    if scenario == "copied-between-pastes" {
        return copied_between_pastes(&pb, &keeper, &|| helper(&["copy", &name]), &|| helper(&["hash", &name]));
    }
    let text = "This is the dictation 你好";
    let cap = if scenario == "over-cap" { 1 } else { SAVE_CAP_BYTES };
    let mut rec = Recorder::default();
    let p = if scenario == "not-posted" { deliver::paste_dictation(text, &pb, &keeper, cap, &mut NoPost) } else { deliver::paste_dictation(text, &pb, &keeper, cap, &mut rec) };
    let pasted_item = pasteboard::string(&pb).as_deref() == Some(text);
    let (posted, saved) = (p.posted, p.saved.clone());
    let mut copied = String::new();
    if scenario == "user-copied" {
        copied = match helper(&["copy", &name]) {
            Ok(h) => h,
            Err(c) => return c,
        };
    }
    std::thread::sleep(deliver::DICTATION_RESTORE_AFTER);
    let line = if matches!(scenario, "not-posted" | "orca-unseen") { p.keep() } else { p.put_back() };
    // A keeper told to keep has exited; one left to its end of input would restore by now.
    std::thread::sleep(Duration::from_millis(500));
    let now = match helper(&["hash", &name]) {
        Ok(h) => h,
        Err(c) => return c,
    };
    let still_text = pasteboard::string(&pb).as_deref() == Some(text);
    let newer_copy = pasteboard::string(&pb).as_deref() == Some("copied elsewhere"); // what the helper's "copy" writes
    sys::pasteboard_release_globally(&pb);
    let cmd_v = rec.0.first().is_some_and(|l| l == "key=9 down flags=0x100000 tag=inkwire source=private");
    println!("saved: {saved}");
    println!("after: {line}");
    let (right, want) = match scenario {
        "user-copied" => (posted && now == copied && line.starts_with("clipboard not restored"), "the newer copy"),
        "copied-while-saving" => (posted && pasted_item && newer_copy, "the newer copy, back after the paste"),
        "not-posted" => (!posted && still_text, "the dictation, nothing posted"),
        "orca-unseen" => (posted && still_text, "the dictation, kept"),
        "over-cap" => (posted && still_text && saved.starts_with("not saved"), "the dictation, the clipboard over the cap"),
        _ => (posted && cmd_v && now == before && line == "clipboard restored by the keeper", "the person's clipboard, byte for byte"),
    };
    let right = right && pasted_item;
    println!("scenario {scenario}: clipboard {} ({want})", if right { "right" } else { "WRONG" });
    i32::from(!right)
}

/// --probe-chunk-join FILE...: join {start, end, text} chunk files, print {"join_ms", "seams", "text"}.
fn chunk_join(files: &[String]) -> i32 {
    #[derive(serde::Deserialize)]
    struct F {
        start: f64,
        end: f64,
        text: String,
    }
    let mut chunks = Vec::new();
    for f in files {
        let Some(c) = std::fs::read(f).ok().and_then(|d| serde_json::from_slice::<F>(&d).ok()) else { return fail(&format!("cannot read chunk {f}"), 2) };
        chunks.push(dictation_core::chunk_join::Chunk { start: c.start, end: c.end, text: c.text });
    }
    chunks.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap_or(std::cmp::Ordering::Equal));
    let t0 = Instant::now();
    let (text, seams) = dictation_core::chunk_join::join(&chunks);
    let ms = (t0.elapsed().as_secs_f64() * 1e5).round() / 100.0;
    println!("{}", serde_json::json!({"join_ms": ms, "seams": seams, "text": text}));
    0
}

/// --probe-opus-dictation SRC.wav DIR: a recorder's growing WAV simulated (SRC written into
/// DIR/gpt-probe.wav in eight pieces 0.3 s apart while the Ogg copy polls), then sent as a ⌥⌥
/// dictation sends it, to the local fake only. One JSON line.
fn opus_dictation(a: &[String]) -> i32 {
    use super::opus_tail::{self, OpusTail};
    if a.len() < 2 || !dictation_core::env::var("DICTATION_GPT_TRANSCRIBE_URL").is_ok_and(|u| u.starts_with("http://127.0.0.1:")) {
        println!("usage: --probe-opus-dictation SRC.wav DIR (DICTATION_GPT_TRANSCRIBE_URL must be the local fake)");
        return 64;
    }
    let Ok(src) = std::fs::read(&a[0]) else {
        println!("cannot read {}", a[0]);
        return 66;
    };
    let dir = std::path::Path::new(&a[1]);
    let wav = dir.join("gpt-probe.wav");
    let Ok(mut out) = std::fs::File::create(&wav) else {
        println!("cannot write {}", wav.display());
        return 73;
    };
    let mut tail = if opus_tail::uploads_opus() { OpusTail::start(&wav) } else { None };
    let piece = src.len().div_ceil(8);
    for i in 0..8 {
        let (lo, hi) = (i * piece, (i * piece + piece).min(src.len()));
        if lo < hi {
            let _ = out.write_all(&src[lo..hi]);
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    drop(out);
    let reference = dir.join("reference.ogg");
    let _ = dictation_core::opus::wav_file_to_ogg_opus(&wav, &reference);
    let sent = dir.join("sent.ogg.copy");
    if let Some(t) = tail.as_mut() {
        t.probe_copy = Some(sent.clone());
    }
    let r = opus_tail::transcribe_dictation(&wav, tail.as_ref(), &|_, _| {});
    let bytes = std::fs::metadata(&sent).ok().map(|m| m.len());
    let same = bytes.map(|_| std::fs::read(&sent).ok() == std::fs::read(&reference).ok());
    let mut line = serde_json::json!({"ogg_bytes": bytes, "same_as_whole": same, "ogg_left": wav.with_extension("ogg").exists()});
    let ok = match r {
        Ok(l) => {
            line["text"] = l.text.into();
            line["chunks"] = l.chunks.into();
            true
        }
        Err(e) => {
            line["error"] = e.message.into();
            false
        }
    };
    println!("{line}");
    i32::from(!ok)
}

/// --probe-polish-busy TEXT: a dictation counts as busy until its polished text is delivered.
fn polish_busy(text: &str) -> i32 {
    use super::polish_call::{self as pc, POLISHING};
    use std::sync::atomic::Ordering;
    let Some((settings, t, m)) = pc::current_choice() else {
        println!("no usable polish.toml at {}", pc::file_path().display());
        return 2;
    };
    let busy = || POLISHING.load(Ordering::SeqCst) > 0;
    println!("busy before: {}", busy());
    let text = text.to_string();
    let h = std::thread::spawn(move || {
        pc::polish_in_flight("probe", &text, &settings, &t, &m, |out, failure, _| {
            println!("busy at delivery: {}", POLISHING.load(Ordering::SeqCst) > 0);
            println!("delivered: {out}");
            println!("failure: {}", failure.as_deref().unwrap_or("-"));
        })
    });
    // The worker counts itself busy at once; wait for that, as the Swift's main thread saw it.
    let t0 = Instant::now();
    while !busy() && !h.is_finished() && t0.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(1));
    }
    println!("busy during: {}", busy() || !h.is_finished());
    let _ = h.join();
    println!("busy after: {}", busy());
    flush();
    0
}

/// --probe-corpus-append N: N records appended from N threads at once; all must be kept.
fn corpus_append(a: &[String]) -> i32 {
    use super::polish_call as pc;
    let Some(n) = a.first().and_then(|n| n.parse::<usize>().ok()).filter(|n| (1..=pc::CORPUS_KEPT).contains(n)) else {
        return fail(&format!("usage: --probe-corpus-append N (1-{}); writes DICTATION_GPT_DICTATION_LOG", pc::CORPUS_KEPT), 64);
    };
    if dictation_core::env::var_os("DICTATION_GPT_DICTATION_LOG").is_none() {
        return fail("refusing: set DICTATION_GPT_DICTATION_LOG to a scratch file (this would write the real corpus)", 64);
    }
    std::thread::scope(|s| {
        for i in 0..n {
            s.spawn(move || pc::append(&pc::Record { id: format!("probe-{i}"), at: crate::spelling_tools::stamp_now(), side: "left".into(), raw: format!("raw {i}"), delivered: format!("out {i}"), template: None, model: None, polish_ms: None, polish_error: None }));
        }
    });
    let lines = std::fs::read_to_string(pc::corpus_path()).map(|t| t.lines().count()).unwrap_or(0);
    println!("records {lines} of {n}");
    0
}
