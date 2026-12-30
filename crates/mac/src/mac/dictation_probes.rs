//! The dictation engine's probes:
//!
//! - `--probe-recorder-gate` (RecorderGateProbe.swift, for `tool/test-recorder-gate.sh`): a
//!   recorder start whose thread hangs 2 s against a 0.5 s bound answers "timed out" on time while
//!   the main thread ticks every 20 ms; one stuck start is counted and the count drops once the
//!   late start returns. CoreAudio is never opened.
//! - `--probe-sway-deliver` (main.swift): stdin typed into sway through the shipped wtype path.
//! - `--probe-dictation SECONDS[,SECONDS...] [--side left|right] [--deliver-file F] [--from-wav FILE]
//!   [--settle S] [--menu [--menus N] [--menu-offscreen]] [--menu-roundtrip] [--hold-idle S] [--no-ticker]`: whole dictations
//!   through the engine in this process, one after another, delivered DRY into a file (nothing typed or pasted anywhere).
//!   Refuses unless ChatGPT is the local fake (DICTATION_GPT_TRANSCRIBE_URL on 127.0.0.1, a scratch
//!   DICTATION_GPT_CODEX_HOME) and the input is an override (DICTATION_INPUT_DEVICE) or a WAV file played
//!   through the recorder's test seam (`--from-wav`, no CoreAudio): it never records
//!   from the default input and never talks to OpenAI. Prints one JSON line: the delivered rows,
//!   the main thread's longest gap, and at each phase (idle pill, every 20 s recording, done, each
//!   5 s of --settle) the footprint, graphics ledger, CPU seconds and wakeups so far.

use super::{dictation, pill, recorder, route, sys};
use crate::option_tap::Side;
use std::cell::Cell;
use std::io::Read;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::Instant;

fn arg<'a>(a: &'a [String], flag: &str) -> Option<&'a str> {
    let i = a.iter().position(|x| x == flag)?;
    a.get(i + 1).map(String::as_str)
}

/// A 20 ms ticker on the main run loop: the longest gap between its ticks, in ms.
struct Ticker {
    gap: Rc<Cell<f64>>,
    _t: Option<objc2_core_foundation::CFRetained<objc2_core_foundation::CFRunLoopTimer>>,
}

impl Ticker {
    fn start() -> Ticker {
        let gap = Rc::new(Cell::new(0.0f64));
        let last = Rc::new(Cell::new(Instant::now()));
        let (g, l) = (gap.clone(), last.clone());
        let t = sys::add_timer_tolerance(0.02, 0.02, 0.0, move || {
            let now = Instant::now();
            g.set(g.get().max(now.duration_since(l.get()).as_secs_f64() * 1000.0));
            l.set(now);
        });
        Ticker { gap, _t: t }
    }
    fn ms(&self) -> i64 {
        self.gap.get() as i64
    }
}

pub fn recorder_gate() -> i32 {
    pill::start_app_for_probe();
    let ticks = Ticker::start();
    recorder::TEST_DELAY_MS.store(2000, Ordering::SeqCst);
    let path = std::path::PathBuf::from(format!("/nonexistent-inkwire-probe-{}/probe.wav", sys::getpid()));
    let began = Instant::now();
    let answer: Rc<Cell<Option<(bool, f64)>>> = Rc::new(Cell::new(None));
    let a = answer.clone();
    recorder::start_bounded(&path, 0.5, move |r| a.set(Some((matches!(r, recorder::Start::TimedOut), began.elapsed().as_secs_f64()))));
    recorder::TEST_DELAY_MS.store(0, Ordering::SeqCst);
    while answer.get().is_none() && began.elapsed().as_secs_f64() < 5.0 {
        pill::spin(0.02);
    }
    let (timed_out, answered) = answer.get().unwrap_or((false, 0.0));
    let stuck_after = recorder::STUCK.load(Ordering::SeqCst);
    while recorder::STUCK.load(Ordering::SeqCst) > 0 && began.elapsed().as_secs_f64() < 6.0 {
        pill::spin(0.02);
    }
    let stuck_end = recorder::STUCK.load(Ordering::SeqCst);
    let gap = ticks.ms();
    let pass = timed_out && answered > 0.4 && answered < 1.0 && stuck_after == 1 && stuck_end == 0 && gap < 100;
    let r2 = |x: f64| (x * 100.0).floor() / 100.0;
    println!(
        "{}",
        serde_json::json!({"answered_after_s": r2(answered), "late_answer_after_s": r2(began.elapsed().as_secs_f64()), "max_main_gap_ms": gap, "pass": pass, "stuck_after_timeout": stuck_after, "stuck_at_end": stuck_end, "timed_out": timed_out})
    );
    i32::from(!pass)
}

pub fn sway_deliver() -> i32 {
    let mut text = String::new();
    let _ = std::io::stdin().read_to_string(&mut text);
    let ok = route::send_to_sway(&text, false);
    eprintln!("probe-sway-deliver: ok={ok} len={}", text.chars().count());
    i32::from(!ok)
}

thread_local! {
    static PROBE_T0: Instant = Instant::now();
}

fn phase(name: &str, out: &mut Vec<serde_json::Value>) {
    let fp = super::counters::footprint(sys::getpid()).map(|f| (f.0 >> 10, f.1 >> 10)).unwrap_or((0, 0));
    let gfx = super::counters::ledgers().map(|l| l.0 >> 10).unwrap_or(0);
    let (cpu, wakeups) = super::counters::cpu_and_wakeups().unwrap_or((0.0, 0));
    let (reusable, compressed) = super::counters::reusable_and_compressed().unwrap_or((0, 0));
    let (held_heap, held_other) = sys::held();
    out.push(serde_json::json!({"phase": name, "footprint_kib": fp.0, "peak_kib": fp.1, "gfx_kib": gfx,
        "held_kib": ((held_heap + held_other) >> 10) + gfx, "held_heap_kib": held_heap >> 10, "live_kib": sys::heap_in_use() >> 10, "reusable_kib": reusable >> 10, "compressed_kib": compressed >> 10,
        "cpu_s": (cpu * 1000.0).round() / 1000.0, "wakeups": wakeups, "at_s": PROBE_T0.with(|t| t.elapsed().as_secs_f64() * 10.0).round() / 10.0}));
}

/// `--plant-leak KIB`: a control for a test's memory check, that much leaked by the probe (half from malloc, half mapped).
fn plant(a: &[String]) -> usize {
    arg(a, "--plant-leak").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0) * 1024
}

/// The most memory this process held (`sys::held`) since `start`, read every 20 ms on a thread of its own. The kernel's
/// lifetime peak cannot stand in for it: the system's page scan lifts that one too, by megabytes, with nothing allocated.
struct HeldPeak(std::sync::Arc<(std::sync::atomic::AtomicU64, std::sync::atomic::AtomicBool)>);

impl HeldPeak {
    fn start() -> HeldPeak {
        let shared = std::sync::Arc::new((std::sync::atomic::AtomicU64::new(0), std::sync::atomic::AtomicBool::new(false)));
        let s = shared.clone();
        let _ = std::thread::Builder::new().name("held-peak".into()).spawn(move || {
            while !s.1.load(Ordering::Relaxed) {
                let (heap, other) = sys::held();
                s.0.fetch_max(heap + other + super::counters::ledgers().map(|l| l.0).unwrap_or(0), Ordering::Relaxed);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        });
        HeldPeak(shared)
    }
    fn stop(self) -> u64 {
        self.0 .1.store(true, Ordering::Relaxed);
        self.0 .0.load(Ordering::Relaxed)
    }
}

pub fn dictation_dry(a: &[String]) -> i32 {
    let local = |k: &str| dictation_core::env::var(k).is_ok_and(|v| v.starts_with("http://127.0.0.1:"));
    let from_wav = arg(a, "--from-wav").map(std::path::PathBuf::from);
    if !local("DICTATION_GPT_TRANSCRIBE_URL") || dictation_core::env::var_os("DICTATION_GPT_CODEX_HOME").is_none() || (recorder::override_name().is_none() && from_wav.is_none()) {
        eprintln!("refusing: needs DICTATION_GPT_TRANSCRIBE_URL on 127.0.0.1 (the fake), a scratch DICTATION_GPT_CODEX_HOME, and DICTATION_INPUT_DEVICE or --from-wav FILE (never the default input)");
        return 64;
    }
    if let Some(w) = from_wav {
        let _ = recorder::TEST_SOURCE.set(w);
    }
    // SECONDS, or a sequence (10,60,360): one dictation after another in this process.
    let lengths: Vec<f64> = arg(a, "--probe-dictation").unwrap_or("3").split(',').filter_map(|v| v.parse().ok()).collect();
    let side = if arg(a, "--side") == Some("right") { Side::Right } else { Side::Left };
    let file = std::path::PathBuf::from(arg(a, "--deliver-file").map(String::from).unwrap_or_else(|| std::env::temp_dir().join(format!("inkwire-dry-{}.jsonl", sys::getpid())).display().to_string()));
    let _ = std::fs::remove_file(&file);
    let _ = route::DRY.set(file.clone());
    let delivered = || std::fs::read_to_string(&file).map(|t| t.lines().count()).unwrap_or(0);
    let flag = |f: &str| a.iter().any(|x| x == f);
    pill::start_app_for_probe();
    super::tap::GPT_LIVE.store(true, Ordering::SeqCst);
    // --no-ticker: no 20 ms gap ticker (its 50 wakeups a second would hide the recording's own).
    let ticks = if flag("--no-ticker") { Ticker { gap: Rc::new(Cell::new(0.0)), _t: None } } else { Ticker::start() };
    let mut phases = Vec::new();
    phase("start", &mut phases);
    // The idle pill, as the resident shows it between dictations (presence "always"): the
    // footprint each dictation is measured against. --hold-idle S stays there S seconds more.
    pill::rest();
    pill::spin(2.0 + arg(a, "--hold-idle").and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0));
    phase("idle", &mut phases);
    let settle: f64 = arg(a, "--settle").and_then(|v| v.parse().ok()).unwrap_or(0.0);
    let mut audio_driven = true;
    let mut roundtrip = None;
    for (n, &seconds) in lengths.iter().enumerate() {
        let d = format!("d{}", n + 1);
        dictation::toggle(side);
        // A reading every 20 s while recording (the recording-time rates); the last at the stop.
        let mut left = seconds;
        while left > 20.0 {
            pill::spin(20.0);
            left -= 20.0;
            phase(&format!("{d} rec+{:.0}s", seconds - left), &mut phases);
        }
        pill::spin(left);
        phase(&format!("{d} recording"), &mut phases);
        audio_driven &= pill::audio_driven();
        dictation::toggle(side);
        let began = Instant::now();
        while began.elapsed().as_secs_f64() < 30.0 && (dictation::busy() || delivered() <= n) {
            pill::spin(0.05);
        }
        pill::spin(0.5);
        phase(&format!("{d} done"), &mut phases);
        // --plant-leak: kept by every dictation but the first (the warm-up).
        if n > 0 && plant(a) > 0 {
            sys::plant_leak(plant(a));
        }
        // The pill back at rest (Done shows for a moment first): its chips are what --menu clicks.
        let rested = Instant::now();
        while pill::snapshot().0 != "idle" && rested.elapsed().as_secs_f64() < 10.0 {
            pill::spin(0.1);
        }
        // --menu [--menus N] [--menu-offscreen]: after the first dictation, the template chip's
        // menu opened N times, each cancelled after 0.8 s (off screen: laid out, never shown).
        if n == 0 && flag("--menu") {
            for i in 1..=arg(a, "--menus").and_then(|v| v.parse().ok()).unwrap_or(1usize) {
                let shown = pill::probe_chip_menu(if flag("--menu-offscreen") { 0.0 } else { 0.8 });
                // The helper's start, its 0.8 s on screen and its exit, before the next one.
                pill::spin(1.5);
                phase(&if shown { format!("menu{i}") } else { "menu-none".into() }, &mut phases);
            }
        }
        // --menu-roundtrip: after the first dictation (so "Reprocess" has text), the helper rebuilds
        // both pill menus exactly; nothing is shown.
        if n == 0 && flag("--menu-roundtrip") {
            roundtrip = pill::probe_menu_roundtrip();
        }
        // --settle S: the footprint every 5 s for S seconds after each delivery.
        let mut waited = 0.0;
        while waited < settle {
            pill::spin(5.0);
            waited += 5.0;
            phase(&format!("{d} settle+{waited:.0}s"), &mut phases);
        }
    }
    let rows: Vec<serde_json::Value> = std::fs::read_to_string(&file).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    println!("{}", serde_json::json!({"delivered": rows, "max_main_gap_ms": ticks.ms(), "phases": phases, "busy_at_end": dictation::busy(), "meter_audio_driven": audio_driven, "menu_roundtrip": roundtrip.map(|(chip, right)| serde_json::json!({"chip": chip, "right_click": right}))}));
    i32::from(rows.len() != lengths.len())
}

/// `--probe-gpt-memory N`: N dictations' layers in this one process, the footprint (KiB) after each
/// (GPTDictationProbes.swift's lines): cue (the cue layer registered, never played), full and
/// fullgfx (the full pill on screen), pill (recording -> transcribing -> done -> rest), http (a
/// transcription and a polish against the local fake), pool; then what says whether anything grows: gfx (the graphics
/// ledger at rest), reusable and compressed (why `pool` can jump by megabytes with nothing allocated: the system's page
/// scan moves malloc's returned pages back into the footprint), heap (bytes allocated and not freed), heldheap and
/// heldother (`sys::held`: pages written and still held, which the scan does not move). `--plant-leak KIB`: a control
/// for the test, that much leaked by every dictation from the third on, half from malloc and half mapped. Refuses unless both endpoints are the
/// local fake and DICTATION_GPT_CODEX_HOME is a scratch sign-in.
pub fn gpt_memory(a: &[String]) -> i32 {
    use super::polish_call as pc;
    let n: usize = arg(a, "--probe-gpt-memory").and_then(|v| v.parse().ok()).unwrap_or(10);
    let local = |k: &str| dictation_core::env::var(k).is_ok_and(|v| v.starts_with("http://127.0.0.1:"));
    if !local("DICTATION_GPT_TRANSCRIBE_URL") || !local("DICTATION_GPT_POLISH_URL") || dictation_core::env::var_os("DICTATION_GPT_CODEX_HOME").is_none() {
        println!("refusing: DICTATION_GPT_TRANSCRIBE_URL and DICTATION_GPT_POLISH_URL must be the local fake (http://127.0.0.1:...) and DICTATION_GPT_CODEX_HOME a scratch sign-in");
        return 2;
    }
    let Some((settings, template, model)) = pc::current_choice() else {
        println!("no usable polish.toml at {}", pc::file_path().display());
        return 2;
    };
    let plant = arg(a, "--plant-leak").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0) * 1024;
    pill::start_app_for_probe();
    super::tap::GPT_LIVE.store(true, Ordering::SeqCst);
    let kib = || super::counters::footprint(sys::getpid()).map(|f| f.0 >> 10).unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("inkwire-gpt-memory-{}", sys::getpid()));
    let _ = std::fs::create_dir_all(&dir);
    // 1 s of a quiet 440 Hz tone (-23 dBFS RMS), the shape the recorder writes; silence would stop at the gate.
    let mut clip = dictation_core::audio::wav_header(32000).to_vec();
    for i in 0..16000 {
        let v = (0.1 * 32767.0 * (2.0 * std::f64::consts::PI * 440.0 * i as f64 / 16000.0).sin()) as i16;
        clip.extend_from_slice(&v.to_le_bytes());
    }
    let wav = dir.join("clip.wav");
    let _ = std::fs::write(&wav, &clip);
    // The cue layer's file: 0.3 s of 48 kHz stereo silence, registered and never played.
    let bytes = 48_000 * 2 * 2 * 3 / 10;
    let mut cue = b"RIFF".to_vec();
    cue.extend_from_slice(&(36u32 + bytes).to_le_bytes());
    cue.extend_from_slice(b"WAVEfmt ");
    for v in [16u32.to_le_bytes().to_vec(), 1u16.to_le_bytes().to_vec(), 2u16.to_le_bytes().to_vec(), 48_000u32.to_le_bytes().to_vec(), (48_000u32 * 4).to_le_bytes().to_vec(), 4u16.to_le_bytes().to_vec(), 16u16.to_le_bytes().to_vec()] {
        cue.extend_from_slice(&v);
    }
    cue.extend_from_slice(b"data");
    cue.extend_from_slice(&bytes.to_le_bytes());
    cue.resize(cue.len() + bytes as usize, 0);
    let cue_file = dir.join("silent-cue.wav");
    let _ = std::fs::write(&cue_file, &cue);
    let mut cue_ms: Vec<f64> = Vec::new();
    let quiet = || Some((-60.0f32, -56.0f32, 1.0f64));
    println!("start={}", kib());
    for c in 1..=n {
        let mut row: Vec<(String, u64)> = Vec::new();
        objc2::rc::autoreleasepool(|_| {
            for name in ["probe-cue-start", "probe-cue-stop"] {
                let t0 = Instant::now();
                super::cues::register_only(&cue_file.display().to_string(), name);
                cue_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
                pill::spin(0.3);
            }
            row.push(("cue".into(), kib()));
            let id = format!("m{c}");
            pill::show_recording(&id, Some("probe"), 60.0, quiet);
            pill::spin(1.0);
            row.push(("full".into(), kib()));
            if let Some((g, _)) = super::counters::ledgers() {
                row.push(("fullgfx".into(), g >> 10));
            }
            pill::show_transcribing(&id, 1.0, Some("probe"), 1);
            pill::spin(0.4);
            pill::show_done(&id, None);
            pill::spin(1.2);
            pill::rest();
            pill::spin(0.2);
            row.push(("pill".into(), kib()));
            let _ = super::gpt::transcribe_any(&wav, None, &|_, _| {});
            let (s, t, m) = (settings.clone(), template.clone(), model.clone());
            let text = format!("probe dictation number {c}");
            let h = std::thread::spawn(move || pc::polish_in_flight(&format!("m{c}"), &text, &s, &t, &m, |_, _, _| {}));
            while !h.is_finished() {
                pill::spin(0.05);
            }
            let _ = h.join();
            row.push(("http".into(), kib()));
        });
        if plant > 0 && c > 2 {
            sys::plant_leak(plant);
        }
        pill::spin(0.2);
        row.push(("pool".into(), kib()));
        row.push(("gfx".into(), super::counters::ledgers().map(|l| l.0 >> 10).unwrap_or(0)));
        let (reusable, compressed) = super::counters::reusable_and_compressed().unwrap_or((0, 0));
        row.push(("reusable".into(), reusable >> 10));
        row.push(("compressed".into(), compressed >> 10));
        row.push(("heap".into(), sys::heap_in_use() >> 10));
        let (held_heap, held_other) = sys::held();
        row.push(("heldheap".into(), held_heap >> 10));
        row.push(("heldother".into(), held_other >> 10));
        println!("cycle {c}: {}", row.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(" "));
    }
    cue_ms.sort_by(|a, b| a.total_cmp(b));
    println!("cue play call ms: median {:.2} max {:.2}", cue_ms.get(cue_ms.len() / 2).copied().unwrap_or(0.0), cue_ms.last().copied().unwrap_or(0.0));
    println!("peak={}", super::counters::footprint(sys::getpid()).map(|f| f.1 >> 10).unwrap_or(0));
    let _ = std::fs::remove_dir_all(&dir);
    0
}

/// `--probe-cancel STAGE [--from-wav FILE] [--record S] [--after S] [--deliver-file F] [--real-click]` (item 473): one
/// dictation through the engine in this process, cancelled at STAGE through the pill's cancel control, then watched
/// for `--after` seconds (default 3). STAGE: `starting` (the `cancel` action while the microphone opens: no control
/// shows yet), `recording` (after `--record` seconds, default 2), `transcribing` (1 s after the stop), `polishing`
/// (once the pill says Polishing), or `none` (not cancelled: the baseline whose peak a cancelled run must not pass).
/// The same refusals as `--probe-dictation` (the local fake, a scratch sign-in, never the default input). The click
/// is the pill's own hit test (`pill::probe_click_cancel`); with `--real-click` it is a left click posted at the
/// control's place on screen, only when the pill's window is the topmost one there, and the frontmost app's pid is
/// read before and after it. Prints one JSON line: whether the control was hit, how long until the recording or
/// transcribing pill left the screen, whether a recording pill showed after the cancel, the delivered rows, the
/// recorder threads still running, the audio files left in the recordings folder, and the footprint phases.
pub fn cancel(a: &[String]) -> i32 {
    use dictation_core::actions::Action;
    let local = |k: &str| dictation_core::env::var(k).is_ok_and(|v| v.starts_with("http://127.0.0.1:"));
    let from_wav = arg(a, "--from-wav").map(std::path::PathBuf::from);
    if !local("DICTATION_GPT_TRANSCRIBE_URL") || dictation_core::env::var_os("DICTATION_GPT_CODEX_HOME").is_none() || (recorder::override_name().is_none() && from_wav.is_none()) {
        eprintln!("refusing: needs DICTATION_GPT_TRANSCRIBE_URL on 127.0.0.1 (the fake), a scratch DICTATION_GPT_CODEX_HOME, and DICTATION_INPUT_DEVICE or --from-wav FILE (never the default input)");
        return 64;
    }
    let stage = arg(a, "--probe-cancel").unwrap_or("recording").to_string();
    if !["starting", "recording", "transcribing", "polishing", "none"].contains(&stage.as_str()) {
        eprintln!("--probe-cancel starting|recording|transcribing|polishing|none");
        return 64;
    }
    if let Some(w) = from_wav {
        let _ = recorder::TEST_SOURCE.set(w);
    }
    let num = |f: &str, d: f64| arg(a, f).and_then(|v| v.parse::<f64>().ok()).unwrap_or(d);
    let (record_s, after_s) = (num("--record", 2.0), num("--after", 3.0));
    let real = a.iter().any(|x| x == "--real-click");
    let file = std::path::PathBuf::from(arg(a, "--deliver-file").map(String::from).unwrap_or_else(|| std::env::temp_dir().join(format!("inkwire-cancel-{}.jsonl", sys::getpid())).display().to_string()));
    let _ = std::fs::remove_file(&file);
    let _ = route::DRY.set(file.clone());
    pill::start_app_for_probe();
    pill::on_cancel(dictation::cancel);
    super::tap::GPT_LIVE.store(true, Ordering::SeqCst);
    let mut phases = Vec::new();
    phase("start", &mut phases);
    pill::rest();
    pill::spin(2.0);
    phase("idle", &mut phases);
    let held_peak = HeldPeak::start();
    let mode = || pill::snapshot().0;
    let wait_for = |what: &dyn Fn() -> bool, limit: f64| {
        let t = Instant::now();
        while !what() && t.elapsed().as_secs_f64() < limit {
            pill::spin(0.02);
        }
        what()
    };
    dictation::toggle(Side::Left);
    let mut reached = true;
    match stage.as_str() {
        "starting" => {}
        "recording" => {
            reached = wait_for(&|| mode() == "recording", 5.0);
            pill::spin(record_s);
        }
        _ => {
            reached = wait_for(&|| mode() == "recording", 5.0);
            pill::spin(record_s);
            phase("recording", &mut phases);
            dictation::toggle(Side::Left);
            reached &= wait_for(&|| mode() == "transcribing", 5.0);
            if stage == "transcribing" {
                pill::spin(1.0);
            } else if stage == "polishing" {
                reached &= wait_for(&|| pill::snapshot().3 == "Polishing", 15.0);
                pill::spin(0.5);
            }
        }
    }
    phase("before-cancel", &mut phases);
    let (mut hit, mut front_before, mut front_after, mut topmost) = (false, None, None, None);
    let front = || objc2_app_kit::NSWorkspace::sharedWorkspace().frontmostApplication().map(|a| a.processIdentifier());
    let front_name = || objc2_app_kit::NSWorkspace::sharedWorkspace().frontmostApplication().and_then(|a| a.localizedName()).map(|n| n.to_string());
    let (mut name_before, mut name_after) = (None, None);
    let mut cancelled_at = Instant::now();
    match stage.as_str() {
        "none" => {}
        // No control shows while the microphone opens (the pill appears once it is live): the action itself.
        "starting" => {
            dictation::act(Action::Cancel, Side::Left);
            hit = true;
        }
        _ if real => {
            if let Some((x, y, ours)) = pill::cancel_point() {
                topmost = Some(ours);
                if ours {
                    // The app's own event loop first, with nothing posted: what it does by itself is not the click's.
                    let idle_front = front_name();
                    pill::spin_events(0.5);
                    front_before = front();
                    name_before = front_name();
                    if idle_front != name_before {
                        eprintln!("probe-cancel: the frontmost app changed from {idle_front:?} to {name_before:?} before any click (the event loop alone)");
                    }
                    cancelled_at = Instant::now();
                    hit = post_click(x, y);
                    // A real click is an event: the app's loop must fetch and send it (the daemon's NSApplication.run).
                    pill::spin_events(0.5);
                    front_after = front();
                    name_after = front_name();
                }
            }
        }
        _ => hit = pill::probe_click_cancel(),
    }
    if plant(a) > 0 {
        sys::plant_leak(plant(a));
    }
    // The pill leaves its recording or transcribing state; a recording pill must never come back after the cancel.
    let mut gone_ms = None;
    let mut recording_after = false;
    while cancelled_at.elapsed().as_secs_f64() < after_s.max(1.5) || (stage == "none" && dictation::busy() && cancelled_at.elapsed().as_secs_f64() < 30.0) {
        let m = mode();
        if gone_ms.is_none() && m != "recording" && m != "transcribing" {
            gone_ms = Some(cancelled_at.elapsed().as_millis() as u64);
        }
        if gone_ms.is_some() && m == "recording" && stage != "none" {
            recording_after = true;
        }
        if real {
            pill::spin_events(0.02);
        } else {
            pill::spin(0.02);
        }
    }
    phase("after", &mut phases);
    let held_peak = held_peak.stop();
    let rows = std::fs::read_to_string(&file).map(|t| t.lines().count()).unwrap_or(0);
    let dir = super::gpt::recordings_dir();
    let left: Vec<String> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().and_then(|x| x.to_str()).is_some_and(|x| x == "wav" || x == "ogg"))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    println!(
        "{}",
        serde_json::json!({
            "stage": stage, "reached": reached, "hit": hit, "real_click": real, "topmost_is_pill": topmost,
            "front_pid_before": front_before, "front_pid_after": front_after, "front_before": name_before, "front_after": name_after, "probe_pid": sys::getpid(),
            "gone_ms": gone_ms, "recording_pill_after_cancel": recording_after, "delivered": rows,
            "busy_at_end": dictation::busy(), "recorder_threads": recorder::LIVE.load(Ordering::SeqCst),
            "audio_files_left": left, "mode_at_end": mode(), "held_peak_kib": held_peak >> 10, "phases": phases,
        })
    );
    0
}

/// A left click posted at HID at `(x, y)` in AppKit's screen coordinates (CoreGraphics counts y down from the main
/// screen's top), the pointer put back where it was after.
fn post_click(x: f64, y: f64) -> bool {
    use objc2_core_graphics::{CGEvent, CGEventTapLocation, CGEventType, CGMouseButton};
    let Some(mtm) = objc2::MainThreadMarker::new() else { return false };
    let main_h = objc2_app_kit::NSScreen::screens(mtm).firstObject().map(|s| s.frame().size.height).unwrap_or(0.0);
    let back = objc2_app_kit::NSEvent::mouseLocation();
    let at = objc2_core_foundation::CGPoint::new(x, main_h - y);
    for t in [CGEventType::LeftMouseDown, CGEventType::LeftMouseUp] {
        let Some(e) = CGEvent::new_mouse_event(None, t, at, CGMouseButton::Left) else { return false };
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&e));
        pill::spin_events(0.05);
    }
    let _ = objc2_core_graphics::CGWarpMouseCursorPosition(objc2_core_foundation::CGPoint::new(back.x, main_h - back.y));
    true
}
