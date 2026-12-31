//! The pill's probes, with the Swift bridge's output line for line (GPTRecordingPill.swift and
//! GPTDictationProbes.swift), for `tool/test-gpt-dictate.sh`:
//!
//! - `--probe-polish-pure`: Done's label, when a switch-file refresh rests the pill, the Polish and
//!   Keyterms views' URLs, the leading fillers the reply check ignores.
//! - `--probe-gpt-pill-model`: the clock, the meter's colours, the ambient tracker, where the pill
//!   opens (`DICTATION_GPT_PILL_STATE` points the remembered spot at a fixture), the transcribing model.
//! - `--probe-ambient-vector`: the ambient rule over dB vectors on stdin (tool/meter-ambient).
//! - `--probe-meter-replay FILE...`: the ambient rule over recorded meter traces.
//! - `--probe-gpt-pill-owner`: the real pill (a panel shows for about a second): a late step of an
//!   earlier dictation leaves the next one's pill, and the idle pill, alone.
//! - `--probe-gpt-pill-styles [--shots DIR] [--input NAME]`: the recording pill (its input named NAME, its text lines and height printed) with its polish styles, then the
//!   quick keys' path (`dictation::on_style_key`) picking, cycling and choosing Raw, the lit chip
//!   and the stop line printed after each (and a screenshot of the panel into DIR). Refuses to run
//!   unless `DICTATION_POLISH_SELECTION` names a scratch file: it saves the style it picks.
//! - `--probe-idle-style-keys --post [--shots DIR]`: a click on the idle strip's style chip and
//!   ⌃⌥2, ⌃⌥0 and ⌃⌥6 posted (tagged, only for chords this process holds) each pick the next style.
//! - `--probe-gpt-pill-placement [--hold S]` (item 184): for `front` then `behind`, config.toml's
//!   `[pill] placement` written into `DICTATION_CONFIG_DIR`, the idle pill rested as between
//!   dictations, a throwaway window at the normal level put over it (larger on every side), and S
//!   seconds held (default 3) after a `state` line with this pid, both window numbers and the
//!   pill's rectangle (y down from the primary screen's top), so `tool/test-pill-placement.sh`
//!   reads the stacking from CGWindowList and takes a screenshot meanwhile.
//! - `--probe-pill-click-routes` (item 567): where a press goes (cancel control, name, chip, free
//!   area) on the idle and the recording pill, through the pill's one hit test; a click on the free
//!   area of the idle pill opens the key-term panel (a helper, shown, never key: the probe sets
//!   `DICTATION_KEYTERM_PANEL_PROBE=1`) and a second closes it, a click just after a close does not
//!   reopen it, a recording closes it, and a free click on the recording pill opens nothing.
//!   Needs a scratch `DICTATION_CONFIG_DIR` (the panel reads its keyterm files). Prints this process's memory before the
//!   panel opened and after it closed; `--plant-leak KIB` is the control for that check.
//! - `--probe-gpt-pill [RECORD_S [AUDIO_S [WAIT_S [done|raw|fail [CHUNKS]]]]]`: the pill with a
//!   synthetic level, for eyeballing and measuring.

use super::pill;
use super::polish_call as pc;
use crate::pill_model as m;
use crate::polish;
use std::io::{BufRead, Write};
use std::time::Instant;

fn flush() {
    let _ = std::io::stdout().flush();
}

pub fn polish_pure() -> i32 {
    let long = "x".repeat(80);
    for why in [None, Some("no complete answer within 8.1 s"), Some(long.as_str())] {
        let (title, detail, hex, hold) = m::done_label(why);
        let what = match why {
            None => "polished".to_string(),
            Some(w) => format!("raw {}", w.chars().count()),
        };
        println!("done {what} -> {title} | {} | #{hex:06X} | {hold:?}", detail.as_deref().unwrap_or("-"));
    }
    for (changed, busy) in [(false, false), (true, false), (true, true), (false, true)] {
        println!("rest on refresh: changed={changed} busy={busy} -> {}", m::rests_on_refresh(changed, busy));
    }
    println!("polish view {}", pc::view_url("47621", "/polish", None, None));
    println!("polish history {}", pc::view_url("47621", "/polish", None, Some("history=structured")));
    let q = format!("add={}", pc::encode_alnum("Siobhan Nguyen"));
    println!("keyterms add {}", pc::view_url("47621", "/keyterms", Some(&q), None));
    for raw in ["um so here's the plan", "嗯，那个 here's it", "Okay, okay. Sure thing", "umbrella stand", "so's your old man", "like the plan", ""] {
        println!("fillers [{raw}] -> [{}]", polish::dropping_leading_fillers(raw));
    }
    0
}

pub fn model() -> i32 {
    for t in [0.0, 7.9, 83.2, 1380.0f64] {
        println!("clock {t:?} -> {}", m::clock(t));
    }
    for db in [-60.0, -50.0, -46.0, -34.0, -18.0, -4.0, 0.0f32] {
        println!("color {db:.0} -> #{:06X}", m::meter_hex(db));
    }
    println!("color ambient -> #{:06X} clip -> #{:06X}", m::recording_bar_hex(-20.0, -10.0, false), m::recording_bar_hex(-6.0, -0.5, true));
    let mut tr = m::Ambient::default();
    let mut v = Vec::new();
    for db in std::iter::repeat_n(-62.0f32, 40).chain(std::iter::repeat_n(-30.0, 20)).chain(std::iter::repeat_n(-62.0, 20)) {
        v.push(tr.add(db).0);
    }
    println!("tracker room -> {} speech -> {} room again -> {} floor {:.1}", v[39], v[59], v[79], tr.floor.unwrap_or(0.0));
    println!("height at floor {:.2}, floor+20 {:.2}, -6 dB {:.2}", tr.height(-62.0), tr.height(-42.0), tr.height(-6.0));
    let mut loud = m::Ambient::default();
    for _ in 0..200 {
        loud.add(-45.0);
    }
    let quiet = loud.add(-45.0).0;
    let room = loud.floor.unwrap_or(0.0);
    let (once, twice) = (loud.add(-28.0).0, loud.add(-28.0).0);
    println!("tracker loud room -45 -> {quiet} floor {room:.1}; speech at -28 -> {once} then {twice}");
    let mut first = m::Ambient::default();
    let s = first.add(-160.0).0;
    println!("tracker no buffer yet (-160) -> {s} floor {}", first.floor.map(|f| format!("{f:?}")).unwrap_or_else(|| "none".into()));
    let (screens, mouse) = pill::screens_and_mouse();
    let o = m::start_origin(m::PILL_H, &screens, mouse);
    println!("origin {},{}", o.0 as i64, o.1 as i64);
    let oi = m::start_origin(m::IDLE_H, &screens, mouse);
    println!("origin-idle {},{}", oi.0 as i64, oi.1 as i64);
    println!("presence {}", m::presence());
    let list: Vec<String> = screens.iter().map(|(_, v)| format!("{},{},{},{}", v.x as i64, v.y as i64, v.w as i64, v.h as i64)).collect();
    println!("screens {}", list.join(" "));
    // AppKit's y points up from the primary screen's bottom; pill_spot's points down from its top.
    println!("primary-height {}", screens.first().map(|(f, _)| (f.y + f.h) as i64).unwrap_or(0));
    for (a, c) in [(60.0, 1), (600.0, 1), (3000.0, 3), (7200.0, 7)] {
        println!("wait {}s/{c} -> {:.1}", a as i64, m::expected_wait(a, c));
    }
    for j in [1, 27, 28, 29, 30, 31, 32] {
        println!("light {j}/32 T=10 -> {}", m::light_time(j, 32, 10.0).map(|t| format!("{t:.2}")).unwrap_or_else(|| "result".into()));
    }
    for t in [0.0, 5.0, 10.0, 20.0, 100.0] {
        println!("progress {} T=10 -> {:.3}", t as i64, m::progress(t, 10.0));
    }
    println!("stall T=1 -> {:?} T=20 -> {:?}", m::stall_after(1.0), m::stall_after(20.0));
    let mut ov = m::Overview::default();
    for k in 0..1000 {
        ov.add(k as f64 / 999.0);
    }
    let b = ov.bars(28);
    println!("overview 1000 ticks -> {} bars, rising={} last={:.2} slots={}", b.len(), b.windows(2).all(|w| w[0] <= w[1]), b.last().copied().unwrap_or(0.0), ov.slots.len());
    let mut short = m::Overview::default();
    for k in 0..10 {
        short.add(if k == 4 { 1.0 } else { 0.1 });
    }
    println!("overview 10 ticks -> {} of 28 bars hold the peak", short.bars(28).iter().filter(|x| **x == 1.0).count());
    0
}

pub fn ambient_vector() -> i32 {
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        let xs = line.split(',').filter_map(|x| x.trim().parse::<f32>().ok());
        let (out, tr) = m::verdicts(xs, '1', '0');
        println!("{out}\t{:.2}", tr.floor.unwrap_or(-160.0));
    }
    0
}

pub fn meter_replay(files: &[String]) -> i32 {
    for f in files {
        let Some(ticks) = m::read_trace(std::path::Path::new(f)) else {
            eprintln!("not a meter trace: {f}");
            return 2;
        };
        let (verdicts, tr) = m::verdicts(ticks.iter().map(|t| t.0), 's', '.');
        let speech = verdicts.chars().filter(|c| *c == 's').count();
        let pct = if ticks.is_empty() { 0 } else { (1000 * speech / ticks.len()) / 10 };
        let floor = (tr.floor.unwrap_or(-160.0) * 10.0).round() / 10.0;
        let name = std::path::Path::new(f).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        // Sorted keys, as JSONSerialization's .sortedKeys.
        let j = serde_json::json!({"file": name, "floor": floor, "speech_pct": pct, "ticks": ticks.len(), "verdicts": verdicts});
        println!("{j}");
    }
    0
}

pub fn owner() -> i32 {
    pill::start_app_for_probe();
    super::tap::GPT_LIVE.store(true, std::sync::atomic::Ordering::SeqCst);
    let quiet = || Some((-60.0f32, -56.0f32, 1.0f64));
    let state = || {
        let (mode, owner, visible, _) = pill::snapshot();
        format!("mode={mode} owner={} visible={visible}", owner.as_deref().unwrap_or("-"))
    };
    pill::show_recording("A", Some("probe"), 60.0, quiet);
    pill::show_transcribing("A", 5.0, Some("probe"), 1);
    pill::show_recording("B", Some("probe"), 60.0, quiet);
    pill::chunk_done("A", 1, 2);
    pill::show_polishing("A", "x", "y");
    pill::show_done("A", None);
    pill::show_failure("A failed late (probe)", Some("A"));
    pill::spin(0.4);
    println!("late A while B records: {}", state());
    pill::show_transcribing("B", 5.0, Some("probe"), 1);
    pill::show_polishing("B", "x", "y");
    println!("B polishing: {} title={}", state(), pill::snapshot().3);
    pill::show_done("B", Some("no complete answer within 8.1 s"));
    println!("B raw: {} title={}", state(), pill::snapshot().3);
    pill::rest();
    pill::show_done("B", None);
    pill::spin(0.4);
    println!("late B on the idle pill: {}", state());
    pill::show_failure("not signed in (probe)", None);
    println!("a failure before any recording: {}", state());
    flush();
    0
}

/// stderr only (stdout stays the Swift probe's): the footprint and graphics ledger at each phase.
fn phase(name: &str) {
    let peak = super::counters::footprint(super::sys::getpid()).map(|f| f.1 >> 10).unwrap_or(0);
    let cpu = super::sys::usage(super::sys::getpid()).map(|u| u.cpu_ns as f64 / 1e9).unwrap_or(0.0);
    eprintln!("phase {name} {} peak={peak}KiB cpu={cpu:.3}s", super::counters::footprint_tag());
}

pub fn styles(a: &[String]) -> i32 {
    use dictation_core::polish_styles::Quick;
    if dictation_core::env::var_os("DICTATION_POLISH_SELECTION").is_none() || dictation_core::env::var_os("DICTATION_GPT_PILL_STATE").is_none() {
        eprintln!("--probe-gpt-pill-styles saves the styles it picks: set DICTATION_POLISH_SELECTION and DICTATION_GPT_PILL_STATE to scratch files");
        return 64;
    }
    let shots = a.iter().position(|x| x == "--shots").and_then(|i| a.get(i + 1)).map(std::path::PathBuf::from);
    let input = a.iter().position(|x| x == "--input").and_then(|i| a.get(i + 1)).cloned().unwrap_or_else(|| "USB Condenser Microphone".into());
    pill::start_app_for_probe();
    super::tap::GPT_LIVE.store(true, std::sync::atomic::Ordering::SeqCst);
    let began = Instant::now();
    pill::show_recording("probe", Some(&input), 1800.0, move || {
        let t = began.elapsed().as_secs_f64();
        let db = (-62.0 + 50.0 * (t * 7.3).sin().abs() * (0.55 + 0.45 * (t * 0.9).sin().abs())) as f32;
        Some((db, db + 4.0, t))
    });
    let shot = |name: &str| {
        let Some(dir) = &shots else { return };
        let _ = std::fs::create_dir_all(dir);
        let out = dir.join(format!("{name}.png"));
        let _ = std::process::Command::new("/usr/sbin/screencapture").args(["-x", "-o", "-l", &pill::window_number().to_string()]).arg(&out).status();
        println!("  shot {}", out.display());
    };
    let show = |step: &str| {
        let (chips, stop) = pill::styles_snapshot();
        let row: Vec<String> = chips.iter().map(|(id, on)| if *on { format!("[{id}]") } else { id.clone() }).collect();
        println!("{step}: {} | {stop}", row.join(" "));
        flush();
    };
    pill::spin(1.5);
    show("start");
    let (h, lines, widest, room) = pill::text_snapshot();
    println!("text: pill {h} pt tall; widest line {widest:.1} of {room:.1} pt; lines {lines:?}");
    shot("1-recording");
    for (step, q) in [("⌥6", Quick::Pick(6)), ("⌥Tab", Quick::Next), ("⌥Tab", Quick::Next), ("⌥←", Quick::Prev), ("⌥2", Quick::Pick(2)), ("⌥0", Quick::Pick(0))] {
        super::dictation::on_style_key(q);
        pill::spin(0.4);
        show(step);
        if step == "⌥6" {
            shot("2-picked-6");
        }
    }
    shot("3-raw");
    pill::rest();
    pill::spin(0.6);
    shot("4-idle");
    if let Some(dir) = &shots {
        let out = dir.join("5-menu.png");
        pill::probe_menu_shot(&out, 0.8);
        println!("  menu shot {} ({})", out.display(), if out.exists() { "written" } else { "MISSING" });
    }
    0
}

/// `--probe-idle-style-keys --post [--shots DIR]`: the idle strip picks the next dictation's
/// style by a click and by ⌃⌥digit (2026-11-29). Holds the idle style keys, shows the idle strip,
/// clicks the style chip and a style through the menu's own action, then posts ⌃⌥2 and ⌃⌥0 at the
/// HID point, carrying Inkwire's event tag (the live bridge ignores tagged keys), and only for a
/// chord this process holds, so the hot key takes it and no app ever sees it. After each step the
/// saved style; then a recording starts in it. Scratch files only.
pub fn idle_keys(a: &[String]) -> i32 {
    use super::deliver::{HidPoster, Poster};
    use objc2_core_graphics::CGEventFlags;
    if dictation_core::env::var_os("DICTATION_POLISH_SELECTION").is_none() || dictation_core::env::var_os("DICTATION_GPT_PILL_STATE").is_none() || !a.iter().any(|x| x == "--post") {
        eprintln!("--probe-idle-style-keys posts ⌃⌥2 and ⌃⌥0 and saves the styles it picks: pass --post and set DICTATION_POLISH_SELECTION and DICTATION_GPT_PILL_STATE to scratch files");
        return 64;
    }
    let shots = a.iter().position(|x| x == "--shots").and_then(|i| a.get(i + 1)).map(std::path::PathBuf::from);
    let shot = |name: &str| {
        let Some(dir) = &shots else { return };
        let _ = std::fs::create_dir_all(dir);
        let out = dir.join(format!("{name}.png"));
        let _ = std::process::Command::new("/usr/sbin/screencapture").args(["-x", "-o", "-l", &pill::window_number().to_string()]).arg(&out).status();
        println!("  shot {}", out.display());
    };
    let saved = || pc::current_styles().map(|(_, st, _)| st.current().id.clone()).unwrap_or_default();
    pill::start_app_for_probe();
    super::tap::GPT_LIVE.store(true, std::sync::atomic::Ordering::SeqCst);
    let held = super::idle_keys::set(true);
    println!("idle style keys held: {held} of 10");
    pill::rest();
    pill::spin(0.8);
    let (h, hint) = pill::idle_snapshot();
    println!("idle strip: {h} pt tall, hint {hint:?}, style {}", saved());
    shot("1-idle");
    let mut ok = held == 10 && hint.starts_with("⌃⌥1–9");
    match pill::probe_click_style("message") {
        Some(titles) => {
            pill::spin(0.4);
            let s = saved();
            println!("click on the style chip, then Message: style {s}");
            println!("  the menu: {}", titles.join(" | "));
            ok &= s == "message" && titles.iter().any(|t| t.ends_with("⌃⌥3"));
        }
        None => {
            println!("click: no style chip on the idle strip");
            ok = false;
        }
    }
    shot("2-after-click");
    for (d, want) in [(2u8, "clean"), (0u8, "raw")] {
        if !super::idle_keys::holds(d) {
            println!("⌃⌥{d}: not held by this process, not posted");
            ok = false;
            continue;
        }
        HidPoster.press(super::idle_keys::DIGIT_KEYS[d as usize] as u16, CGEventFlags::MaskControl | CGEventFlags::MaskAlternate);
        pill::spin_events(0.6);
        let s = saved();
        println!("⌃⌥{d} at idle: style {s}");
        ok &= s == want;
    }
    shot("3-after-keys");
    // The menus a person sees are rebuilt by the menu helper from their description: the ⌃⌥
    // equivalents must come through it exactly.
    let rt = pill::probe_menu_roundtrip();
    println!("menu helper rebuilds the chip menu and the pill menu exactly: {rt:?}");
    ok &= rt == Some((true, true));
    HidPoster.press(super::idle_keys::DIGIT_KEYS[6] as u16, CGEventFlags::MaskControl | CGEventFlags::MaskAlternate);
    pill::spin_events(0.6);
    let began = Instant::now();
    pill::show_recording("probe", Some("BlackHole 2ch"), 1800.0, move || {
        let t = began.elapsed().as_secs_f64();
        let db = (-62.0 + 50.0 * (t * 7.3).sin().abs()) as f32;
        Some((db, db + 4.0, t))
    });
    pill::spin(1.0);
    let (chips, stop) = pill::styles_snapshot();
    let lit: Vec<&str> = chips.iter().filter(|(_, on)| *on).map(|(id, _)| id.as_str()).collect();
    println!("⌃⌥6 at idle, then a recording: lit {lit:?} | {stop}");
    ok &= lit == ["prompt"];
    shot("4-recording");
    pill::rest();
    super::idle_keys::set(false);
    println!("idle style keys: {}", if ok { "PASS" } else { "FAIL" });
    flush();
    if ok { 0 } else { 1 }
}

pub fn visual(a: &[String]) -> i32 {
    let num = |i: usize, d: f64| a.get(i).and_then(|s| s.parse::<f64>().ok()).unwrap_or(d);
    let rec = num(0, 6.0);
    let audio = num(1, rec);
    let wait = num(2, 3.0);
    let end = a.get(3).map(String::as_str).unwrap_or("done").to_string();
    let chunks = a.get(4).and_then(|s| s.parse::<usize>().ok()).unwrap_or(1);
    pill::start_app_for_probe();
    super::tap::GPT_LIVE.store(true, std::sync::atomic::Ordering::SeqCst);
    pill::rest();
    println!("idle window {}", pill::window_number());
    flush();
    pill::spin(2.0);
    phase("idle");
    let began = Instant::now();
    pill::show_recording("probe", Some("probe input"), 1800.0, move || {
        let t = began.elapsed().as_secs_f64();
        let syllables = (t * 7.3).sin().abs() * (0.55 + 0.45 * (t * 0.9).sin().abs());
        let pause = if (t * 0.7).sin() > 0.85 { 0.05 } else { 1.0 };
        let db = (-62.0 + 50.0 * syllables * pause) as f32;
        Some((db, db + 4.0, t))
    });
    println!("window {}", pill::window_number());
    flush();
    pill::spin(rec);
    phase("recording");
    pill::show_transcribing("probe", audio, Some("probe input"), chunks);
    println!("transcribing");
    flush();
    if chunks > 3 {
        for k in 1..chunks {
            pill::spin(wait / chunks as f64);
            pill::chunk_done("probe", k, chunks);
        }
        pill::spin(wait / chunks as f64);
    } else {
        pill::spin(wait);
    }
    phase("transcribing");
    println!("{end}");
    flush();
    if end == "fail" {
        pill::show_failure("ChatGPT answered HTTP 500: Error in ASR API (probe)", Some("probe"));
        pill::spin(m::FAIL_S + 0.6);
    } else {
        pill::show_done("probe", (end == "raw").then_some("the polish timed out (probe)"));
        pill::spin(if end == "raw" { 4.0 } else { 2.5 });
    }
    phase("end");
    let (_, _, visible, _) = pill::snapshot();
    println!("pill probe done; visible={visible} policy={}", pill::activation_policy());
    flush();
    0
}

/// `--probe-gpt-pill-name --shots DIR [--name N]... [--save TEXT]`: the display name on every
/// surface of the pill, for the self-editorial rounds (2026-11-29). For each name (the default
/// first, then each --name): the idle strip, the pointer on the name, the rename field open over
/// it (the helper's own window, captured by the helper), the recording pill in two polish styles,
/// transcribing, polishing, Done and failed, each a screenshot of this process's own window (or the
/// helper's), never the screen. With --save, the field is filled with TEXT and Return pressed
/// through the helper's test hook, and the name it saved is printed. Needs scratch folders: it
/// writes the display-name file, the polish selection and the pill state.
pub fn name(a: &[String]) -> i32 {
    use dictation_core::display_name as dn;
    use dictation_core::polish_styles::Quick;
    if dictation_core::env::var_os("DICTATION_CONFIG_DIR").is_none() || dictation_core::env::var_os("DICTATION_POLISH_SELECTION").is_none() || dictation_core::env::var_os("DICTATION_GPT_PILL_STATE").is_none() {
        eprintln!("--probe-gpt-pill-name writes the display name and the styles it picks: set DICTATION_CONFIG_DIR, DICTATION_POLISH_SELECTION and DICTATION_GPT_PILL_STATE to scratch paths");
        return 64;
    }
    let Some(dir) = a.iter().position(|x| x == "--shots").and_then(|i| a.get(i + 1)).map(std::path::PathBuf::from) else {
        eprintln!("usage: --probe-gpt-pill-name --shots DIR [--name N]... [--save TEXT]");
        return 64;
    };
    let _ = std::fs::create_dir_all(&dir);
    let mut names = vec![String::new()];
    names.extend(a.windows(2).filter(|w| w[0] == "--name").map(|w| w[1].clone()));
    let save = a.iter().position(|x| x == "--save").and_then(|i| a.get(i + 1)).cloned();
    let cfg = crate::config::get().config_dir.clone();
    pill::start_app_for_probe();
    super::tap::GPT_LIVE.store(true, std::sync::atomic::Ordering::SeqCst);
    let shot = |file: &str| {
        let out = dir.join(format!("{file}.png"));
        let _ = std::process::Command::new("/usr/sbin/screencapture").args(["-x", "-o", "-l", &pill::window_number().to_string()]).arg(&out).status();
        println!("  shot {}", out.display());
        flush();
    };
    let fp = |step: &str| {
        let f = super::counters::footprint(super::sys::getpid()).map(|f| f.0 >> 10).unwrap_or(0);
        println!("footprint {step}: {f} KiB");
        flush();
    };
    let header = |step: &str| {
        let (n, w, sec, click, menu) = pill::header_snapshot();
        println!("{step}: name {n:?} {w:.0} pt, secondary {sec:?}, clickable {click}, menu {menu:?}");
        flush();
    };
    for (i, n) in names.iter().enumerate() {
        let tag = format!("n{i}");
        match dn::save(&cfg, n) {
            Ok(saved) => println!("name {i}: {saved:?} ({} visible characters)", dn::chars(&saved)),
            Err(e) => {
                println!("name {i}: {n:?} refused: {e}");
                continue;
            }
        }
        super::name::reload();
        pill::name_changed();
        pill::rest();
        pill::spin(0.5);
        header("idle");
        fp("idle");
        shot(&format!("{tag}-1-idle"));
        pill::spin(0.5);
        fp("idle after its shot");
        pill::probe_hover(true);
        pill::spin(0.3);
        fp("hover");
        println!("hover hint: {:?}", pill::hint_shown());
        shot(&format!("{tag}-2-idle-hover"));
        pill::probe_hover(false);
        pill::spin(0.3);
        fp("hover off");
        // The rename field: the helper captures its own window.
        let field = dir.join(format!("{tag}-3-rename-field.png"));
        std::env::set_var("DICTATION_RENAME_SHOT", &field);
        if i == 0 {
            if let Some(t) = &save {
                std::env::set_var("DICTATION_RENAME_TYPE", t);
            }
        } else {
            std::env::set_var("DICTATION_RENAME_PIN", "1");
        }
        pill::probe_rename();
        // The pill as it is under the open field (its chips and lines faded), for the composite.
        pill::spin(0.9);
        let f = pill::frame();
        let _ = std::fs::write(dir.join(format!("{tag}-3-pill.frame")), format!("{} {} {} {}\n", f.0, f.1, f.2, f.3));
        shot(&format!("{tag}-3-pill"));
        pill::spin(1.3);
        if i > 0 && !super::rename::editing() {
            println!("a dictation start with the field open: the field closed before it (it did not open)");
        }
        if super::rename::editing() {
            // What Left ⌥⌥ does next: a recording starts, and it must close the field unsaved.
            let quiet = || Some((-60.0f32, -56.0f32, 1.0f64));
            pill::show_recording("probe-cancel", Some("probe"), 60.0, quiet);
            pill::spin(0.6);
            println!("a dictation start with the field open: field open after it {} (name {:?})", super::rename::editing(), super::name::current());
            pill::rest();
            pill::spin(0.2);
        }
        std::env::remove_var("DICTATION_RENAME_TYPE");
        std::env::remove_var("DICTATION_RENAME_PIN");
        fp("after the rename field");
        println!("  field shot {} ({})", field.display(), if field.exists() { "written" } else { "MISSING" });
        if i == 0 && save.is_some() {
            println!("saved by the field: {:?} (file {:?})", super::name::current(), std::fs::read_to_string(dn::path_in(&cfg)).ok());
            let _ = dn::save(&cfg, n);
            super::name::reload();
            pill::name_changed();
        }
        let began = Instant::now();
        pill::show_recording("probe", Some("USB Condenser Microphone"), 1800.0, move || {
            let t = began.elapsed().as_secs_f64();
            let db = (-62.0 + 50.0 * (t * 7.3).sin().abs() * (0.55 + 0.45 * (t * 0.9).sin().abs())) as f32;
            Some((db, db + 4.0, t))
        });
        pill::spin(1.6);
        header("recording");
        shot(&format!("{tag}-4-recording"));
        pill::probe_hover(true);
        pill::spin(0.3);
        shot(&format!("{tag}-5-recording-hover"));
        pill::probe_hover(false);
        super::dictation::on_style_key(Quick::Pick(0));
        pill::spin(0.4);
        shot(&format!("{tag}-6-recording-raw"));
        super::dictation::on_style_key(Quick::Pick(2));
        pill::show_transcribing("probe", 42.0, Some("USB Condenser Microphone"), 1);
        pill::spin(1.0);
        header("transcribing");
        shot(&format!("{tag}-7-transcribing"));
        pill::show_polishing("probe", "Clean", "terra fast");
        pill::spin(0.4);
        shot(&format!("{tag}-8-polishing"));
        pill::show_done("probe", None);
        pill::spin(0.15);
        shot(&format!("{tag}-9-done"));
        pill::spin(1.0);
        pill::show_failure("ChatGPT answered HTTP 500: Error in ASR API (probe)", None);
        pill::spin(1.0);
        shot(&format!("{tag}-10-failed"));
        pill::rest();
        pill::spin(0.3);
    }
    let _ = dn::save(&cfg, "");
    0
}

/// `--probe-gpt-pill-placement [--hold S]`: see the header.
pub fn placement(a: &[String]) -> i32 {
    use objc2::rc::Retained;
    use objc2::{msg_send, MainThreadMarker, MainThreadOnly};
    use objc2_app_kit::{NSBackingStoreType, NSColor, NSWindow, NSWindowStyleMask};
    use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
    let Some(cfg) = dictation_core::env::var_os("DICTATION_CONFIG_DIR").map(std::path::PathBuf::from) else {
        eprintln!("--probe-gpt-pill-placement writes config.toml: set DICTATION_CONFIG_DIR (and DICTATION_GPT_PILL_STATE) to scratch paths");
        return 64;
    };
    if dictation_core::env::var_os("DICTATION_GPT_PILL_STATE").is_none() {
        eprintln!("--probe-gpt-pill-placement: set DICTATION_GPT_PILL_STATE to a scratch path");
        return 64;
    }
    let hold = a.iter().position(|x| x == "--hold").and_then(|i| a.get(i + 1)).and_then(|v| v.parse::<f64>().ok()).unwrap_or(3.0);
    let Some(mtm) = MainThreadMarker::new() else { return 70 };
    let _ = std::fs::create_dir_all(&cfg);
    pill::start_app_for_probe();
    super::tap::GPT_LIVE.store(true, std::sync::atomic::Ordering::SeqCst);
    for want in ["front", "behind"] {
        let _ = std::fs::write(cfg.join("config.toml"), format!("version = 1\n[pill]\nplacement = \"{want}\"\n"));
        let now = pill::placement();
        pill::rest();
        pill::spin(0.4);
        let (x, y, w, h) = pill::frame();
        let r = NSRect::new(NSPoint::new(x - 40.0, y - 40.0), NSSize::new(w + 80.0, h + 80.0));
        // SAFETY: the designated initializer, with a valid style mask and backing.
        let cover: Retained<NSWindow> = unsafe { msg_send![NSWindow::alloc(mtm), initWithContentRect: r, styleMask: NSWindowStyleMask::Titled, backing: NSBackingStoreType::Buffered, defer: false] };
        // SAFETY: we keep our own reference until it is closed below.
        unsafe { cover.setReleasedWhenClosed(false) };
        cover.setTitle(&NSString::from_str("pill placement probe"));
        cover.setBackgroundColor(Some(&NSColor::systemTealColor()));
        cover.orderFrontRegardless();
        pill::spin(0.4);
        let h0 = pill::screens_and_mouse().0.first().map(|(f, _)| f.y + f.h).unwrap_or(0.0);
        println!("state {want} effective={} pid={} pill={} cover={} rect={},{},{},{}", now.name(), std::process::id(), pill::window_number(), cover.windowNumber(), x as i64, (h0 - y - h) as i64, w as i64, h as i64);
        flush();
        pill::spin(hold);
        cover.close();
        pill::spin(0.2);
    }
    // The menu bar: the item at idle with no pill, a small pill only while recording, gone after.
    let _ = std::fs::write(cfg.join("config.toml"), "version = 1\n[pill]\nplacement = \"tray\"\n");
    let now = pill::placement();
    pill::placement_changed();
    pill::spin_events(0.6);
    let line = |step: &str| {
        let (x, y, w, h) = pill::frame();
        let h0 = pill::screens_and_mouse().0.first().map(|(f, _)| f.y + f.h).unwrap_or(0.0);
        println!("tray {step} effective={} pid={} pill={} visible={} rect={},{},{},{} item={}", now.name(), std::process::id(), pill::window_number(), pill::visible(), x as i64, (h0 - y - h) as i64, w as i64, h as i64, pill::tray_snapshot());
    };
    line("idle");
    flush();
    pill::spin_events(hold);
    pill::show_recording("probe-tray", None, 60.0, || Some((-28.0, -18.0, 0.0)));
    pill::spin_events(0.6);
    line("recording");
    flush();
    pill::spin_events(hold);
    pill::rest();
    pill::spin_events(0.6);
    line("rested");
    flush();
    pill::spin_events(hold);
    // A click on the item: the pill's menu opens in the menu helper (never in this process) at the
    // item, and closes by itself.
    pill::set_probe_menu_cancel(hold);
    let clicked = super::tray::click_for_probe();
    pill::spin_events(1.0);
    println!("tray menu clicked={clicked} pid={} visible={} item={}", std::process::id(), pill::visible(), pill::tray_snapshot());
    flush();
    pill::spin_events(hold + 0.5);
    0
}

/// This process's memory, KiB, for a comparison of two moments: (held: the pages written and still held with the graphics
/// ledger, live allocations, footprint, reusable, compressed). Only the first two say whether something is kept: the
/// system's page scan lifts the footprint by megabytes with nothing allocated (`counters::reusable_and_compressed`).
fn memory_kib() -> [u64; 5] {
    let (heap, other) = super::sys::held();
    let gfx = super::counters::ledgers().map(|l| l.0).unwrap_or(0);
    let fp = super::counters::footprint(super::sys::getpid()).map(|f| f.0).unwrap_or(0);
    let (reusable, compressed) = super::counters::reusable_and_compressed().unwrap_or((0, 0));
    [heap + other + gfx, super::sys::heap_in_use(), fp, reusable, compressed].map(|b| b >> 10)
}

/// `--probe-pill-click-routes [--plant-leak KIB]` (the module's header; the leak: half from malloc, half mapped).
pub fn click_routes(a: &[String]) -> i32 {
    if dictation_core::env::var_os("DICTATION_CONFIG_DIR").is_none() || dictation_core::env::var_os("DICTATION_GPT_PILL_STATE").is_none() {
        eprintln!("--probe-pill-click-routes opens the key-term panel on the settings folder: set DICTATION_CONFIG_DIR and DICTATION_GPT_PILL_STATE to scratch paths");
        return 64;
    }
    // The helper the free click starts inherits this: shown, never key, its test hooks on.
    std::env::set_var("DICTATION_KEYTERM_PANEL_PROBE", "1");
    pill::start_app_for_probe();
    super::tap::GPT_LIVE.store(true, std::sync::atomic::Ordering::SeqCst);
    let routes = |state: &str| {
        for (what, at) in pill::probe_press_points() {
            match at {
                Some((x, y, p)) => println!("{state} {what} at ({x:.0}, {y:.0}): {p:?}"),
                None => println!("{state} {what}: none"),
            }
        }
        flush();
    };
    let open = super::keyterm_panel::is_open;
    let wait = |want: bool| {
        let t = Instant::now();
        while open() != want && t.elapsed().as_secs_f64() < 5.0 {
            pill::spin(0.05);
        }
        open()
    };
    let plant = a.iter().position(|x| x == "--plant-leak").and_then(|i| a.get(i + 1)).and_then(|v| v.parse::<usize>().ok()).unwrap_or(0) * 1024;
    pill::rest();
    pill::spin(0.3);
    routes("idle");
    let (fx, fy, fw, fh) = pill::frame();
    println!("pill frame ({fx:.0}, {fy:.0}) {fw:.0} x {fh:.0}");
    let before = memory_kib();
    pill::probe_free_click();
    println!("idle free click: panel open {}", wait(true));
    pill::spin(1.0);
    if plant > 0 {
        super::sys::plant_leak(plant);
    }
    pill::probe_free_click();
    println!("second free click: panel open {}", wait(false));
    pill::spin(0.3);
    let after = memory_kib();
    for (what, i) in [("held", 0), ("live allocations", 1), ("footprint", 2), ("reusable", 3), ("compressed", 4)] {
        println!("memory of this process (the pill's), {what}: before the panel {} KiB, after it closed {} KiB", before[i], after[i]);
    }
    pill::probe_free_click();
    pill::spin(0.2);
    println!("a click right after the close: panel open {}", open());
    pill::spin(0.5);
    pill::probe_free_click();
    println!("a click 0.7 s after: panel open {}", wait(true));
    pill::spin(0.5);
    let quiet = || Some((-60.0f32, -56.0f32, 1.0f64));
    pill::show_recording("probe-routes", Some("probe"), 60.0, quiet);
    println!("a dictation starts: panel open {}", wait(false));
    pill::spin(0.3);
    routes("recording");
    pill::spin(0.5);
    // Item 644: a free click while recording opens the panel beneath the pill; the recording goes on,
    // and the frontmost app (the one the text goes to) stays frontmost.
    let front = || objc2_app_kit::NSWorkspace::sharedWorkspace().frontmostApplication().map(|a| a.processIdentifier());
    let front_before = front();
    pill::probe_free_click();
    println!("recording free click: panel open {}", wait(true));
    pill::spin(0.5);
    println!("while the panel is open: pill {}", pill::mode_name());
    println!("while the panel is open: the frontmost app unchanged {}", front() == front_before);
    // The speech is finished: the pill closes the panel, and a delivery waits until its window is gone.
    pill::show_transcribing("probe-routes", 5.0, Some("probe"), 1);
    let waited = super::keyterm_panel::hide_before_delivery();
    // None: the helper had already exited by then (it closes on show_transcribing's `close`), so its window is gone too.
    println!("the speech is finished: the panel's window gone before the delivery {} ({} ms)", waited.is_none_or(|(gone, _)| gone), waited.map(|w| w.1).unwrap_or(0));
    println!("the speech is finished: panel open {}", wait(false));
    flush();
    0
}
