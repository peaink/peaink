//! The ChatGPT dictation engine on the Mac (ChatGPTDictation.swift §§ 2 and 5): Left or Right ⌥⌥
//! and the mic button start a recording, either ⌥⌥ stops it (Left polished, Right raw; the mic
//! button stops it polished), ChatGPT transcribes it, custom spelling and voice-send read the
//! words, the polish step rewrites them, and the text takes the route chosen when it arrived.
//!
//! The lifecycle is dictation-core's [`Dictation`] machine (owner's decision 5.1): this file turns
//! each Mac event into an `Input` and carries out each `Effect`. What the machine does not know is
//! the Mac's own: the recorder (recorder.rs, bounded, its own thread), the pill (pill.rs, which owns
//! its look and is driven from here with each dictation's id), the cues, the route, voice-send,
//! the corpus. Everything here runs on the main thread; anything that waits (the recorder,
//! ChatGPT, the polish, ssh) runs on a thread of its own and answers through `sys::on_main`.

use super::counters::{footprint_tag, log};
use super::opus_tail::{self, OpusTail};
use super::polish_call as pc;
use super::{cues, gpt, pill, recorder, route, sys, voice};
use crate::option_tap::Side;
use crate::pill_model;
use dictation_core::abort::Abort;
use dictation_core::actions::{Action, Step};
use dictation_core::dictation::{Cue, Dictation, Effect, Failure, Finish, Input, PolishFailure, Settings};
use dictation_core::polish_styles::{Quick, RAW_ID};
use dictation_core::transcriber::{Cause, ErrorKind};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A microphone refusal sooner than this after asking came with no question on screen (item 805: 0 s on the family Mac).
const MIC_QUICK_REFUSAL: Duration = Duration::from_millis(1500);
const CUE_START: &str = "Pop";
const CUE_STOP: &str = "Bottle";
const CUE_ERROR: &str = "Basso";
const NOTIFY_GROUP: &str = concat!(dictation_core::identity_name!(), "-gpt-dictate");
const KEEP_FAILED: Duration = Duration::from_secs(7 * 24 * 3600);

pub fn max_record_s() -> f64 {
    dictation_core::env::var("DICTATION_GPT_MAX_RECORD_S").ok().and_then(|v| v.parse().ok()).unwrap_or(7200.0)
}

/// True while a dictation records, starts, or waits for its transcript, polish or delivery: the
/// footprint watchdog never restarts the bridge then.
pub static BUSY: AtomicBool = AtomicBool::new(false);

struct Rec {
    id: String,
    path: PathBuf,
    handle: Option<recorder::Handle>,
    at: Option<voice::At>,
    side: Side,
    input: Option<String>,
    opus: Option<Arc<OpusTail>>,
    seconds: f64,
    input_changed: bool,
}

/// A finished recording's work, keyed by the machine's job number.
struct JobInfo {
    id: String,
    path: Option<PathBuf>,
    side: &'static str,
    at: Option<voice::At>,
    route: &'static str,
    send_return: bool,
    raw: String,
    template: Option<String>,
    model: Option<String>,
    /// The polish style when the recording stopped (a template id or `raw`): what the stop line
    /// said a polished stop would do, whatever is picked while it transcribes.
    style: Option<String>,
    raw_because: Option<String>,
    polish_ms: Option<u64>,
    /// The words before polish, after custom spelling and voice-send, already in the route's form.
    plain: String,
    opus: Option<Arc<OpusTail>>,
    seconds: f64,
    /// Aborts the transcription and polish requests in flight when the dictation is cancelled
    /// (dictation-core's `abort`; `Effect::Abort`).
    abort: Abort,
}

struct Engine {
    m: Dictation,
    rec: Option<Rec>,
    jobs: HashMap<u64, JobInfo>,
    ticks: Option<objc2_core_foundation::CFRetained<objc2_core_foundation::CFRunLoopTimer>>,
    asking_mic: bool,
    /// The dictation a failure belongs to, for the pill's owner rule (None: before any recording).
    failing: Option<String>,
}

thread_local! {
    static ENGINE: RefCell<Option<Engine>> = const { RefCell::new(None) };
    static LAST: RefCell<Option<(String, String)>> = const { RefCell::new(None) };
}

fn settings() -> Settings {
    Settings { max_seconds: max_record_s() as u32, min_seconds: 0.6, tell_too_short: false, warn_last_seconds: 60, polish: true, polish_fallback_raw: true, concurrent: true, error_shown: Duration::from_secs(4), done_shown: None }
}

/// Feeds one input and carries out its effects (main thread). Effects that need the engine again
/// are queued, never re-entered.
fn feed(input: Input) {
    let effects = ENGINE.with(|e| {
        let mut g = e.borrow_mut();
        let eng = g.get_or_insert_with(|| Engine { m: Dictation::new(settings()), rec: None, jobs: HashMap::new(), ticks: None, asking_mic: false, failing: None });
        let out = eng.m.handle(input, Instant::now());
        BUSY.store(eng.m.busy(), Ordering::Relaxed);
        // The capture's quick keys are taken only while this is set (tap.rs).
        super::tap::CAPTURE.store(eng.m.is_recording(), Ordering::Relaxed);
        out
    });
    for fx in effects {
        apply(fx);
    }
}

fn with<R>(f: impl FnOnce(&mut Engine) -> R) -> Option<R> {
    ENGINE.with(|e| e.borrow_mut().as_mut().map(f))
}

pub fn busy() -> bool {
    BUSY.load(Ordering::Relaxed) || pc::POLISHING.load(Ordering::SeqCst) > 0 || voice::in_flight() > 0
}

/// A named action (dictation-core's `actions`), from any trigger: ⌥⌥ and the mic button
/// (`toggle`), the pill's ✕ (`cancel`). `side` says how a stop ends: Left polished, Right raw.
/// A new dictation may start whenever none records (jobs still transcribing run on beside it).
pub fn act(action: Action, side: Side) {
    let recording = with(|e| e.m.is_recording()).unwrap_or(false);
    let finish = if side == Side::Left { Finish::Polished } else { Finish::Raw };
    match action.step(recording, !recording) {
        Step::End => feed(Input::Tap(finish)),
        Step::Begin => begin(side),
        Step::Cancel => {
            CANCELLING.with(|c| c.set(true));
            feed(Input::Cancel);
            CANCELLING.with(|c| c.set(false));
        }
        Step::Busy => log(&format!("[gpt-dictate] {}: a dictation is under way, refused", action.name())),
        Step::Nothing => {}
    }
}

/// The pill's cancel control: the `cancel` action.
pub fn cancel() {
    act(Action::Cancel, Side::Left)
}

/// A double tap of either Option, or the mic button (Left): start, or stop the recording.
pub fn toggle(side: Side) {
    act(Action::Toggle, side)
}

/// Starts a dictation once the Mac's own checks pass: the switch, sign-in, the microphone.
fn begin(side: Side) {
    let finish = if side == Side::Left { Finish::Polished } else { Finish::Raw };
    if !super::tap::GPT_LIVE.load(Ordering::Relaxed) || with(|e| e.asking_mic).unwrap_or(false) {
        return;
    }
    // Proxy mode needs no sign-in, but a half-set proxy or an unreadable key stops here, never falling back to ChatGPT.
    let proxy = gpt::proxy().ready();
    if let Err(e) = &proxy {
        return fail_early(&e.message, &format!("proxy mode: {}", e.message));
    }
    if proxy == Ok(false) && !gpt::summary().present {
        return fail_early(&format!("Not signed in to ChatGPT. In a terminal: {} login", gpt::cli()), &format!("no sign-in at {}", gpt::codex_home().join("auth.json").display()));
    }
    match sys::microphone_status() {
        "authorized" => {
            with(|e| e.failing = None);
            START_SIDE.with(|s| s.set(Some(side)));
            feed(Input::Tap(finish));
        }
        "not-determined" => {
            with(|e| e.asking_mic = true);
            log("[gpt-dictate] asking macOS for the microphone (first use)");
            let asked = Instant::now();
            sys::request_microphone(move |granted| {
                with(|e| e.asking_mic = false);
                log(&format!("[gpt-dictate] microphone {}", if granted { "granted" } else { "DENIED" }));
                if granted {
                    toggle(side);
                } else {
                    // Item 805: an answer faster than anyone can click means macOS showed no question; the usual cause
                    // is this program's own code signature, which the message then names in plain words.
                    let quick = asked.elapsed() < MIC_QUICK_REFUSAL;
                    let v = super::signature::known();
                    let words = super::signature::refusal_words(v, quick, dictation_core::brand::identity::NAME);
                    let line = match (v.and_then(|v| v.problem.as_ref()), quick) {
                        (Some(_), _) => format!("microphone denied without a question: the code signature of {} does not hold", v.map(|v| v.path.as_str()).unwrap_or("this program")),
                        (None, true) => format!("microphone denied without a question ({} ms after asking)", asked.elapsed().as_millis()),
                        (None, false) => "microphone denied".to_string(),
                    };
                    fail_early(&words, &line);
                }
            });
        }
        _ => {
            match super::signature::known().filter(|v| v.problem.is_some()) {
                Some(v) => fail_early(v.problem.as_deref().unwrap_or_default(), &format!("microphone not authorized: the code signature of {} does not hold", v.path)),
                None => fail_early(&format!("Microphone access is off for {}. System Settings > Privacy & Security > Microphone", dictation_core::brand::identity::NAME), "microphone not authorized"),
            }
        }
    }
}

thread_local! {
    static START_SIDE: std::cell::Cell<Option<Side>> = const { std::cell::Cell::new(None) };
    /// Set while a cancel's effects are carried out: a recording discarded then was cancelled,
    /// not too short.
    static CANCELLING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A failure before any recording: the pill always shows it.
fn fail_early(message: &str, line: &str) {
    log(&format!("[gpt-dictate] {line}"));
    cues::play(CUE_ERROR, None);
    pill::show_failure(message, None);
    cues::notify("ChatGPT dictation", message, NOTIFY_GROUP, None);
}

/// The default input changed: a start in progress is aborted when its recorder answers, a
/// recording is stopped and what was recorded is transcribed.
pub fn default_input_changed() {
    if recorder::override_name().is_some() {
        return;
    }
    let (starting, recording) = with(|e| match &mut e.rec {
        Some(r) if r.handle.is_none() => {
            r.input_changed = true;
            (Some(r.id.clone()), None)
        }
        Some(r) => (None, Some((r.id.clone(), r.side))),
        None => (None, None),
    })
    .unwrap_or((None, None));
    if let Some(id) = starting {
        log(&format!("[gpt-dictate] the default input changed while id={id} was starting: that start will be aborted"));
    }
    if let Some((id, side)) = recording {
        log(&format!("[gpt-dictate] the default input changed during id={id}: stopping it and transcribing what was recorded"));
        feed(Input::Tap(if side == Side::Left { Finish::Polished } else { Finish::Raw }));
    }
}

fn new_id() -> String {
    let b = sys::random_bytes(4);
    format!("gpt-{}", b.iter().map(|x| format!("{x:02x}")).collect::<String>())
}

fn prune_old_recordings() {
    let dir = gpt::recordings_dir();
    for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        let p = e.path();
        let ext = p.extension().and_then(|x| x.to_str()).unwrap_or("");
        if !(ext == "wav" || ext == "ogg") {
            continue;
        }
        let old = e.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).is_some_and(|a| a > KEEP_FAILED);
        if old && std::fs::remove_file(&p).is_ok() {
            log(&format!("[gpt-dictate] deleted a kept recording older than 7 days: {}", p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
        }
    }
}

fn start_mic() {
    // The default-input watcher loads CoreAudio's client into the process (about 1.4 MB, measured
    // 2026-11-29), so it is registered at the first dictation, not at start: an idle shell that
    // never dictates never pays it.
    static WATCH: std::sync::Once = std::sync::Once::new();
    WATCH.call_once(|| recorder::watch_default_input(default_input_changed));
    let fp_before = footprint_tag();
    prune_old_recordings();
    let dir = gpt::recordings_dir();
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700));
    let id = new_id();
    let path = dir.join(format!("{id}.wav"));
    let side = START_SIDE.with(|s| s.take()).unwrap_or(Side::Left);
    let at = voice::At::now();
    let front = objc2_app_kit::NSWorkspace::sharedWorkspace().frontmostApplication().and_then(|a| a.bundleIdentifier()).map(|b| b.to_string()).unwrap_or_else(|| "?".into());
    with(|e| e.rec = Some(Rec { id: id.clone(), path: path.clone(), handle: None, at: Some(at), side, input: None, opus: None, seconds: 0.0, input_changed: false }));
    let trigger = if side == Side::Left { "left ⌥⌥" } else { "right ⌥⌥" };
    let wav = path.clone();
    recorder::start(&wav, move |r| match r {
        // A start cancelled meanwhile: nothing of this recording is left to fail (a new one may be starting).
        recorder::Start::TimedOut | recorder::Start::Failed(_) if !is_current(&id) => log(&format!("[gpt-dictate] id={id}: the microphone failed to open after a cancel; nothing to do")),
        recorder::Start::TimedOut => {
            let changed = with(|e| e.rec.as_ref().is_some_and(|r| r.input_changed)).unwrap_or(false);
            log(&format!(
                "[gpt] recorder start timed out after {:.1} s (id={id}, the input changed during the start: {}, recorders still stuck: {}); abandoned, nothing recorded",
                dictation_core::env::var("DICTATION_GPT_RECORDER_START_TIMEOUT_S").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(3.0),
                if changed { "yes" } else { "no" },
                recorder::STUCK.load(Ordering::SeqCst)
            ));
            with(|e| e.rec = None);
            feed(Input::MicFailed("The microphone did not start in time (the input may be changing). Double-tap again.".into()));
        }
        recorder::Start::Failed(why) => {
            log(&format!("[gpt-dictate] {why}"));
            with(|e| e.rec = None);
            feed(Input::MicFailed("Could not start recording (is an input device connected?)".into()));
        }
        recorder::Start::Ready(h, input) => {
            // Cancelled while the microphone opened: the recording is no longer this one (or none), so no recording
            // pill, no Opus copy; the recorder discards its file and releases the microphone.
            if !is_current(&id) {
                h.discard();
                // Not fed to the machine: a dictation started since would take it for its own microphone.
                return log(&format!("[gpt-dictate] id={id}: the microphone opened after a cancel; that recorder is stopped and discarded"));
            }
            let changed = with(|e| e.rec.as_ref().is_some_and(|r| r.input_changed)).unwrap_or(false);
            if changed {
                h.discard();
                log(&format!("[gpt-dictate] id={id}: the default input changed during the start; that recorder is stopped and discarded"));
                with(|e| e.rec = None);
                return feed(Input::MicFailed("The input changed while the recording started. Double-tap again.".into()));
            }
            let opus = if opus_tail::uploads_opus() { OpusTail::start(&path).map(Arc::new) } else { None };
            let note = h.note().map(str::to_string);
            with(|e| {
                if let Some(r) = e.rec.as_mut() {
                    r.handle = Some(h);
                    r.input = input.clone();
                    r.opus = opus;
                }
            });
            feed(Input::MicStarted);
            let sampler_id = id.clone();
            pill::show_recording(&id, input.as_deref(), max_record_s(), move || {
                ENGINE.with(|e| e.try_borrow().ok().and_then(|g| g.as_ref().and_then(|e| e.rec.as_ref().filter(|r| r.id == sampler_id).and_then(|r| r.handle.as_ref()?.meters()))))
            });
            log(&format!("[gpt-dictate] recording id={id} ({trigger}) front={front} cap={}s {fp_before}->{}", max_record_s() as i64, super::counters::footprint_bare()));
            if let Some(n) = note {
                log(&format!("[gpt-dictate] id={id}: {n}"));
            }
        }
    });
}

/// True while `id` is the recording being made (not cancelled, not replaced).
fn is_current(id: &str) -> bool {
    with(|e| e.rec.as_ref().is_some_and(|r| r.id == id)).unwrap_or(false)
}

fn stop_mic() {
    let Some((id, seconds)) = with(|e| e.rec.as_mut().map(|r| {
        r.seconds = r.handle.as_ref().map(|h| h.elapsed()).unwrap_or(0.0);
        (r.id.clone(), r.seconds)
    }))
    .flatten() else {
        return;
    };
    let stopped = with(|e| e.rec.as_ref().and_then(|r| r.handle.as_ref().map(|h| {
        let id2 = id.clone();
        h.stop(move |ok| stopped(&id2, ok, seconds));
    })))
    .flatten();
    if stopped.is_none() {
        feed(Input::RecordingFailed("the recorder was gone".into()));
    }
}

fn stopped(id: &str, ok: bool, seconds: f64) {
    if !ok {
        let r = with(|e| e.rec.take()).flatten();
        let path = r.as_ref().map(|r| r.path.display().to_string()).unwrap_or_default();
        if let Some(o) = r.and_then(|r| r.opus) {
            o.cancel();
        }
        log(&format!("[gpt] recorder stop timed out after {} s (id={id})", recorder::stop_timeout() as i64));
        with(|e| e.failing = Some(id.to_string()));
        return feed(Input::RecordingFailed(format!("The recording did not stop in time; it is kept: {} transcribe {path}", gpt::cli())));
    }
    feed(Input::RecordingStopped { seconds: seconds as f32 });
}

fn new_job(job: u64) {
    let Some(r) = with(|e| e.rec.take()).flatten() else { return };
    let chunks = dictation_core::chunk_join::plan_default(r.seconds).len().max(1);
    pill::show_transcribing(&r.id, r.seconds, r.input.as_deref(), chunks);
    log(&format!("[gpt-dictate] id={} stopped after {:.1}s ({}); meter: {}; transcribing {}", r.id, r.seconds, if r.side == Side::Left { "left ⌥⌥" } else { "right ⌥⌥" }, pill::meter_summary(), footprint_tag()));
    if let Some(z) = r.handle.as_ref().and_then(|h| h.digital_silence()) {
        // Exact zeros never come from a live microphone: the input was muted under the recording, and the transcript
        // holds only what was heard before (2026-12-25: macOS's voice trigger muted the built-in microphone).
        let mark = if z.cut_off() { "*** " } else { "" };
        log(&format!("[gpt-dictate] {mark}id={}: {}{}", r.id, z.sentence(), if z.cut_off() { "; the microphone was muted under the recording, so the transcript holds only what came before" } else { "" }));
    }
    let ticks = pill::take_meter_trace();
    let trace_id = r.id.clone();
    let _ = std::thread::Builder::new().name("inkwire-meter-trace".into()).spawn(move || pill_model::write_trace(&gpt::recordings_dir().join("meter"), &trace_id, &ticks));
    let info = JobInfo { id: r.id, path: Some(r.path), side: if r.side == Side::Left { "left" } else { "right" }, at: r.at, route: "pasteboard", send_return: false, raw: String::new(), template: None, model: None, style: pc::current_styles().map(|(_, st, _)| st.current().id.clone()), raw_because: None, polish_ms: None, plain: String::new(), opus: r.opus, seconds: r.seconds, abort: Abort::new() };
    with(|e| e.jobs.insert(job, info));
}

fn discard_recording() {
    let Some(r) = with(|e| e.rec.take()).flatten() else { return };
    if let Some(o) = &r.opus {
        o.cancel();
    }
    let _ = std::fs::remove_file(&r.path);
    if CANCELLING.with(|c| c.get()) {
        let opened = if r.handle.is_some() { format!("after {:.2}s", r.handle.as_ref().map(|h| h.elapsed()).unwrap_or(r.seconds)) } else { "while the microphone opened".into() };
        log(&format!("[gpt-dictate] id={} cancelled {opened} -- discarded, nothing uploaded", r.id));
    } else {
        log(&format!("[gpt-dictate] id={} stopped after {:.2}s -- too short, discarded", r.id, r.seconds));
    }
    pill::rest();
}

fn transcribe(job: u64) {
    let Some((id, path, opus, abort)) = with(|e| e.jobs.get(&job).map(|j| (j.id.clone(), j.path.clone(), j.opus.clone(), j.abort.clone()))).flatten() else { return };
    let Some(path) = path else { return };
    let began = Instant::now();
    let _ = std::thread::Builder::new().name("inkwire-transcribe".into()).spawn(move || {
        let pid = id.clone();
        let progress = move |done: usize, total: usize| {
            let pid = pid.clone();
            sys::on_main(move || pill::chunk_done(&pid, done, total));
        };
        let r = abort.run(|| opus_tail::transcribe_dictation(&path, opus.as_deref(), &progress)).map(|l| l.text);
        let took = began.elapsed().as_secs_f64();
        let slot = std::sync::Mutex::new(Some(r));
        sys::on_main(move || {
            let Some(r) = slot.lock().ok().and_then(|mut s| s.take()) else { return };
            transcribed(job, r, took)
        });
    });
}

/// A transcript arrived (main thread): custom spelling, the route, voice-send, then the machine.
fn transcribed(job: u64, r: Result<String, dictation_core::transcriber::Error>, took: f64) {
    let Some(id) = with(|e| e.jobs.get(&job).map(|j| j.id.clone())).flatten() else { return };
    let text = match r {
        Err(e) => {
            with(|g| g.failing = Some(id.clone()));
            if e.kind != ErrorKind::NothingHeard {
                let path = with(|g| g.jobs.get(&job).and_then(|j| j.path.clone())).flatten().map(|p| p.display().to_string()).unwrap_or_default();
                log(&format!("[gpt-dictate] id={id} FAILED after {took:.2}s: {}; kept {path}", e.message));
            } else {
                log(&format!("[gpt-dictate] id={id}: {} -- nothing delivered", e.message));
            }
            return feed(Input::Transcribed { job, result: Err(e) });
        }
        Ok(t) => t,
    };
    log(&format!("[gpt-dictate] id={id} transcribed in {took:.2}s, {} chars {}", text.chars().count(), footprint_tag()));
    let table = crate::spelling_tools::live(&|l| log(l));
    let (spelled, hits) = table.apply_hits(&text);
    if !hits.is_empty() {
        let mut tally: HashMap<String, usize> = HashMap::new();
        for h in &hits {
            *tally.entry(h.replace.chars().take(40).collect()).or_default() += 1;
        }
        let mut t: Vec<String> = tally.into_iter().map(|(k, v)| format!("{k} x{v}")).collect();
        t.sort();
        log(&format!("[custom-spelling] id={id}: {} replacement(s): {}", hits.len(), t.join(", ")));
        let targets: Vec<String> = hits.iter().map(|h| h.replace.chars().take(40).collect()).collect();
        let _ = std::thread::Builder::new().name("inkwire-spelling-hits".into()).spawn(move || {
            let c = crate::config::get();
            crate::spelling_tools::record_hits(&targets, &c.custom_spelling_hits_file(), Some(&c.log_file()));
        });
    }
    let way = route::now();
    let normalized = crate::text::normalize_smart_punctuation(&spelled);
    let plan = voice::plan(&id, way, if way == "pasteboard" { &spelled } else { &normalized }, true);
    LAST.with(|l| *l.borrow_mut() = Some((id.clone(), plan.text.clone())));
    pill::set_last_text(&plan.text);
    with(|e| {
        if let Some(j) = e.jobs.get_mut(&job) {
            j.route = way;
            j.send_return = plan.send_return;
            j.raw = spelled.clone();
            j.plain = plan.text.clone();
        }
    });
    feed(Input::Transcribed { job, result: Ok(plan.text) });
}

fn polish(job: u64, text: String) {
    let Some((id, side, style, abort)) = with(|e| e.jobs.get(&job).map(|j| (j.id.clone(), j.side, j.style.clone(), j.abort.clone()))).flatten() else { return };
    if style.as_deref() == Some(RAW_ID) {
        // The polish style was Raw when the recording stopped: delivered as spoken, as a Right ⌥⌥ is.
        log(&format!("[polish] id={id}: polish style Raw -- delivering the transcript as spoken"));
        let out = crate::keyterms::corrected(&text, &id, &|l| log(l));
        return feed(Input::Polished { job, result: Ok(out) });
    }
    let choice = if text.is_empty() {
        None
    } else {
        // The style fixed at the stop, with today's model; the saved choice if that template is gone.
        pc::current_choice().map(|(settings, t, m)| {
            let t = style.as_deref().and_then(|sid| settings.template(sid).cloned()).unwrap_or(t);
            (settings, t, m)
        })
    };
    let Some((settings, t, m)) = choice else {
        if !text.is_empty() {
            log(&format!("[polish] id={id}: no usable polish.toml ({}) -- delivering the raw text", pc::file_path().display()));
        }
        // No model: keyterms' raw path writes only clear winners.
        let out = crate::keyterms::corrected(&text, &id, &|l| log(l));
        let _ = side;
        return feed(Input::Polished { job, result: Ok(out) });
    };
    pill::show_polishing(&id, &t.name, &m.label);
    with(|e| {
        if let Some(j) = e.jobs.get_mut(&job) {
            j.template = Some(t.id.clone());
            j.model = Some(m.id.clone());
        }
    });
    let _ = std::thread::Builder::new().name("inkwire-polish".into()).spawn(move || {
        let mut answer: Option<(String, Option<String>, u64)> = None;
        abort.run(|| pc::polish_in_flight(&id, &text, &settings, &t, &m, |out, failure, ms| answer = Some((out, failure, ms))));
        let slot = std::sync::Mutex::new(answer);
        sys::on_main(move || {
            let Some((out, failure, ms)) = slot.lock().ok().and_then(|mut s| s.take()) else { return };
            polished(job, out, failure, ms);
        });
    });
}

fn polished(job: u64, out: String, failure: Option<String>, ms: u64) {
    let Some((id, way)) = with(|e| e.jobs.get_mut(&job).map(|j| {
        j.polish_ms = Some(ms);
        j.raw_because = failure.clone();
        (j.id.clone(), j.route)
    }))
    .flatten() else {
        return;
    };
    match failure {
        // The raw fallback is already in the route's form and gets keyterms' raw path.
        Some(reason) => {
            let raw = crate::keyterms::corrected(&out, &id, &|l| log(l));
            feed(Input::Polished { job, result: Err(PolishFailure { raw, reason }) })
        }
        None => {
            let t = if way == "pasteboard" { out } else { crate::text::normalize_smart_punctuation(&out) };
            feed(Input::Polished { job, result: Ok(t) })
        }
    }
}

fn deliver(job: u64, text: String) {
    let Some(j) = with(|e| e.jobs.get_mut(&job).map(|j| (j.id.clone(), j.route, j.send_return, j.at.take(), j.raw_because.clone()))).flatten() else { return };
    let (id, way, send_return, at, raw_because) = j;
    pill::show_done(&id, raw_because.as_deref());
    // A Right ⌥⌥ (raw) dictation gets keyterms' raw path here; a polished one already went through the model.
    let polished_path = with(|e| e.jobs.get(&job).map(|j| j.template.is_some())).flatten().unwrap_or(false);
    let text = if !polished_path && with(|e| e.jobs.get(&job).map(|j| j.side == "right")).flatten().unwrap_or(false) { crate::keyterms::corrected(&text, &id, &|l| log(l)) } else { text };
    route::deliver(&text, &id, way, send_return, at.unwrap_or(voice::At { pid: None, window: None }));
    if let Some(j) = with(|e| e.jobs.get(&job).map(|j| pc::Record { id: j.id.clone(), at: crate::spelling_tools::stamp_now(), side: j.side.into(), raw: j.raw.clone(), delivered: text.clone(), template: j.template.clone(), model: j.model.clone(), polish_ms: j.polish_ms, polish_error: j.raw_because.clone() })).flatten() {
        let _ = std::thread::Builder::new().name("inkwire-corpus".into()).spawn(move || pc::append(&j));
    }
    feed(Input::Delivered { job, result: Ok(()) });
}

/// The pill's "Reprocess last dictation": the same words, raw or through a template, where you
/// work now; never presses Return.
pub fn reprocess(template: Option<String>) {
    let Some((last_id, text)) = LAST.with(|l| l.borrow().clone()).filter(|(_, t)| !t.is_empty()) else {
        return pill::show_failure("Nothing to reprocess yet", None);
    };
    let id = format!("{last_id}-r{}", (sys::epoch_ms() / 1000.0) as u64 % 100000);
    let way = route::now();
    let words = if way == "pasteboard" { text.clone() } else { crate::text::normalize_smart_punctuation(&text) };
    log(&format!("[gpt-dictate] id={id} reprocess of {last_id} as {} on {way}", template.as_deref().unwrap_or("raw")));
    let Some(tid) = template else {
        pill::show_done(&id, None);
        route::deliver(&words, &id, way, false, voice::At { pid: None, window: None });
        let r = pc::Record { id, at: crate::spelling_tools::stamp_now(), side: "reprocess".into(), raw: text, delivered: words, template: None, model: None, polish_ms: None, polish_error: None };
        let _ = std::thread::Builder::new().name("inkwire-corpus".into()).spawn(move || pc::append(&r));
        return;
    };
    let Some((settings, _, m)) = pc::current_choice() else { return pill::show_failure(&format!("No template {tid} in polish.toml"), None) };
    let Some(t) = settings.template(&tid).cloned() else { return pill::show_failure(&format!("No template {tid} in polish.toml"), None) };
    let _ = std::thread::Builder::new().name("inkwire-polish".into()).spawn(move || {
        let mut answer = None;
        pc::polish_in_flight(&id, &words, &settings, &t, &m, |out, failure, ms| answer = Some((out, failure, ms)));
        let Some((out, failure, ms)) = answer else { return };
        let slot = std::sync::Mutex::new(Some((id, out, failure, ms, t.id.clone(), m.id.clone(), text)));
        sys::on_main(move || {
            let Some((id, out, failure, ms, tid, mid, raw)) = slot.lock().ok().and_then(|mut s| s.take()) else { return };
            let out = if failure.is_some() || way == "pasteboard" { out } else { crate::text::normalize_smart_punctuation(&out) };
            route::deliver(&out, &id, way, false, voice::At { pid: None, window: None });
            let r = pc::Record { id, at: crate::spelling_tools::stamp_now(), side: "reprocess".into(), raw, delivered: out, template: Some(tid), model: Some(mid), polish_ms: Some(ms), polish_error: failure };
            let _ = std::thread::Builder::new().name("inkwire-corpus".into()).spawn(move || pc::append(&r));
        });
    });
}

fn failure_message(f: &Failure, job_path: Option<String>) -> String {
    match f {
        Failure::Microphone(m) | Failure::Recording(m) => m.clone(),
        // The core's words alone; the log has the numbers.
        Failure::Transcription(e) if e.cause == Cause::VeryQuiet => f.text(),
        Failure::Transcription(e) if e.kind == ErrorKind::NothingHeard => e.message.clone(),
        Failure::Transcription(e) => format!("{}. The recording is kept; retry: {} transcribe {}", e.message, gpt::cli(), job_path.unwrap_or_default()),
        other => other.text(),
    }
}

thread_local! {
    static KEPT_PATH: RefCell<Option<String>> = const { RefCell::new(None) };
}

fn apply(fx: Effect) {
    match fx {
        Effect::StartMic => start_mic(),
        Effect::StopMic => stop_mic(),
        Effect::DiscardRecording => discard_recording(),
        Effect::RefuseSubmitted => {}
        Effect::NewJob(job) => new_job(job),
        Effect::Abort(job) => {
            if let Some((id, abort)) = with(|e| e.jobs.get(&job).map(|j| (j.id.clone(), j.abort.clone()))).flatten() {
                if abort.abort() {
                    log(&format!("[gpt-dictate] id={id} cancelled: its request in flight is aborted, nothing will be pasted"));
                }
            }
        }
        Effect::Transcribe(job) => transcribe(job),
        Effect::Polish { job, text } => polish(job, text),
        Effect::Deliver { job, text } => deliver(job, text),
        Effect::DeleteRecording(job) => {
            if let Some(j) = with(|e| e.jobs.remove(&job)).flatten() {
                if let Some(p) = j.path {
                    let _ = std::fs::remove_file(p);
                }
                if let Some(o) = j.opus {
                    o.cancel();
                }
            }
        }
        Effect::KeepRecording(job) => {
            if let Some(j) = with(|e| e.jobs.remove(&job)).flatten() {
                KEPT_PATH.with(|k| *k.borrow_mut() = j.path.map(|p| p.display().to_string()));
                if let Some(o) = j.opus {
                    o.cancel();
                }
                let _ = j.seconds;
            }
        }
        Effect::Cue(c) => cues::play(
            match c {
                Cue::Start => CUE_START,
                Cue::Stop => CUE_STOP,
                Cue::Error => CUE_ERROR,
            },
            None,
        ),
        Effect::Pill(dictation_core::dictation::Pill::Error(f)) => {
            let id = with(|e| e.failing.take()).flatten();
            let msg = failure_message(&f, KEPT_PATH.with(|k| k.borrow_mut().take()));
            pill::show_failure(&msg, id.as_deref());
            let nothing_heard = matches!(&f, Failure::Transcription(e) if e.kind == ErrorKind::NothingHeard);
            if !nothing_heard {
                cues::notify("ChatGPT dictation", &msg, NOTIFY_GROUP, None);
            }
        }
        // A cancel hides the pill whatever it showed (a transcribing or polishing job's included).
        Effect::Pill(dictation_core::dictation::Pill::Hide) if CANCELLING.with(|c| c.get()) => pill::rest(),
        // The Mac's pill keeps its own rules (pill.rs); the rest of the machine's pill states are
        // shown at the moments above, with each dictation's id.
        Effect::Pill(_) => {}
        Effect::StartTicks => {
            let t = sys::add_timer_tolerance(1.0, 1.0, 0.5, || feed(Input::Tick));
            with(|e| e.ticks = t);
        }
        Effect::StopTicks => {
            if let Some(t) = with(|e| e.ticks.take()).flatten() {
                t.invalidate();
            }
        }
        Effect::HideAfter(_) => {}
        Effect::Log(l) => log(&l),
    }
}

/// The tap's notes (main thread): ⌥⌥ either side and the mic button (as Left) are the `toggle` action.
pub fn on_note(n: super::tap::Note) {
    match n {
        super::tap::Note::OptionDoubleTap(side) => act(Action::Toggle, side),
        super::tap::Note::MicButton => act(Action::Toggle, Side::Left),
        super::tap::Note::Style(q) => on_style_key(q),
        _ => {}
    }
}

/// A capture's quick key (main thread): pick, next or previous polish style, saved at once so
/// the pill, the stop line and the stop itself all say the same.
pub fn on_style_key(q: Quick) {
    let recording = with(|e| e.m.is_recording()).unwrap_or(false);
    let Some((_, mut styles, _)) = pc::current_styles() else {
        return log("[polish] style key: no usable polish.toml");
    };
    let before = styles.current().id.clone();
    let changed = styles.apply(q);
    let now = styles.current().id.clone();
    if changed {
        pc::save_style(&now);
    }
    log(&format!("[polish] style key {q:?} during a recording={recording}: {before} -> {now}{}", if changed { "" } else { " (unchanged)" }));
    pill::styles_changed();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The failed pill's words: a very quiet recording says what helps, without the numbers (the log has them); a
    /// silent one keeps today's line.
    #[test]
    fn the_pill_says_a_quiet_microphone_apart_from_a_silent_one() {
        let said = |db: f64| {
            let mut m = dictation_core::audio::Meter::new(1, 16_000);
            m.feed(&vec![if db <= -120.0 { 0 } else { (32768.0 * 10f64.powf(db / 20.0)) as i16 }; 32_000]);
            failure_message(&Failure::Transcription(dictation_core::transcriber::gate(&m.finish()).unwrap_err()), None)
        };
        assert_eq!(said(-52.0), "Microphone very quiet: move closer or raise its input volume");
        assert!(said(-120.0).starts_with("nothing heard: the microphone was silent (2000 ms of audio, 0 ms above -45 dBFS"), "{}", said(-120.0));
    }
}
