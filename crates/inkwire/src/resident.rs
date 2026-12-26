//! The Windows half: the resident (`run`) and its message loop. The dictation lifecycle is
//! dictation-core's `dictation::Dictation` (a pure state machine, the same on every system): each
//! window message becomes an `Input`, and `carry_out` does what each `Effect` asks (open the
//! microphone, show the pill, transcribe or paste on a worker thread, set a timer).
//!
//! Threads: the main thread owns the hidden window and the pill (the low-level keyboard hook has a
//! thread of its own, keys.rs);
//! the receiver thread blocks in ReadDirectoryChangesW; the delivery thread owns the
//! clipboard; a recorder thread exists only while recording, a worker only while a
//! transcription or polish is outstanding. Idle, nothing wakes: no timer, no poll (the pill's
//! 10 Hz meter timer runs only while recording).


use crate::config::Config;
use crate::logf;
use dictation_win::window::{main_hwnd, wide, WM_DEVICE, WM_STYLE, WM_TOGGLE};
use dictation_core::abort::Abort;
use dictation_core::actions::{Action, Step};
use dictation_core::dictation::{self, Cue, Dictation, Effect, Input, Job, Pill};
use dictation_win::{audio, deliver, keys, pill, receiver};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::OnceLock;
use std::time::Instant;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// Let `println!` reach the console of a shell that started this GUI-subsystem binary.
/// (Over ssh the standard handles are already pipes and this is a no-op.)
pub fn attach_parent_console() {
    unsafe {
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

/// The single-instance mutex: two residents never run side by side in a session (each would paste every dictation).
const RESIDENT_MUTEXES: [&str; 1] = [concat!("Local\\", dictation_core::identity_name!())];
/// A scratch resident's own mutexes and message window (the test hook, config.rs): never the
/// live resident's, so it neither stops at "already running" nor takes `dictation rehook`.
const TEST_MUTEXES: [&str; 1] = [concat!("Local\\", dictation_core::identity_name!(), "-validate-live")];
/// The resident's executable names, before and after the rename.
const RESIDENT_EXES: [&str; 1] = [concat!(dictation_core::identity_name!(), ".exe")];
const TEST_CLASS: &str = concat!(dictation_core::identity_name!(), "-validate-live");

/// Whether a resident runs in any session: another dictation.exe process exists.
/// (The single-instance mutex is per session, and a shell over ssh is in session 0.)
pub fn resident_running() -> bool {
    use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return false;
        }
        let me = std::process::id();
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut found = false;
        if Process32FirstW(snap, &mut e) != 0 {
            loop {
                let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                let exe = String::from_utf16_lossy(&e.szExeFile[..n]);
                if e.th32ProcessID != me && RESIDENT_EXES.iter().any(|x| exe.eq_ignore_ascii_case(x)) {
                    found = true;
                    break;
                }
                if Process32NextW(snap, &mut e) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
        found
    }
}

// ── Messages to the main thread ──────────────────────────────────────────────────

pub const WM_EVENT: u32 = WM_APP + 2;
/// `dictation rehook` asks the resident to install its key hook again.
pub const WM_REHOOK_REQUEST: u32 = WM_APP + 3;
/// `dictation display-name set|reset` changed the name: the strip shows it now.
pub const WM_NAME_CHANGED: u32 = WM_APP + 10;
/// `dictation action <name>`: a named action (wParam: its index in `Action::ALL`), the Windows
/// twin of the Linux control socket's verbs (item 473).
pub const WM_ACTION: u32 = WM_APP + 14;
const RESIDENT_CLASS: &str = dictation_core::identity_name!();
// Session and power notifications (winuser.h / WtsApi32.h).
const WTS_CONSOLE_CONNECT: usize = 0x1;
const WTS_REMOTE_CONNECT: usize = 0x3;
const WTS_SESSION_UNLOCK: usize = 0x8;
const PBT_APMRESUMESUSPEND: usize = 0x7;
const PBT_APMRESUMEAUTOMATIC: usize = 0x12;
const TIMER_ELAPSED: usize = 1;
const TIMER_HIDE: usize = 2;
/// 10 Hz while recording only: the pill's level bars.
const TIMER_METER: usize = 3;
/// One shot: a refused rename's message gives way to the strip.
const TIMER_RENAME_MSG: usize = 4;

/// A worker thread's answer, back on the main thread as the lifecycle's next input.
pub enum Event {
    Input(Input),
}

static EVENTS: OnceLock<std::sync::Mutex<mpsc::Sender<Event>>> = OnceLock::new();

/// `dictation rehook`: find this session's resident and ask it to install its key hook
/// again. False if no resident runs in this session.
pub fn request_rehook() -> bool {
    unsafe {
        let class = wide(RESIDENT_CLASS);
        let h = FindWindowExW(HWND_MESSAGE, std::ptr::null_mut(), class.as_ptr(), std::ptr::null());
        !h.is_null() && PostMessageW(h, WM_REHOOK_REQUEST, 0, 0) != 0
    }
}

/// `dictation action <name>`: run a named action in this session's resident (a scratch resident's under the test
/// hook, which has a window class of its own). False if none runs.
pub fn request_action(a: Action, test: bool) -> bool {
    let Some(i) = Action::ALL.iter().position(|x| *x == a) else { return false };
    unsafe {
        let class = wide(if test { TEST_CLASS } else { RESIDENT_CLASS });
        let h = FindWindowExW(HWND_MESSAGE, std::ptr::null_mut(), class.as_ptr(), std::ptr::null());
        !h.is_null() && PostMessageW(h, WM_ACTION, i, 0) != 0
    }
}

/// `dictation display-name set|reset`: tell this session's resident, if one runs, to show the
/// new name (it would also read it at its next redraw).
pub fn notify_name_changed() -> bool {
    unsafe {
        let class = wide(RESIDENT_CLASS);
        let h = FindWindowExW(HWND_MESSAGE, std::ptr::null_mut(), class.as_ptr(), std::ptr::null());
        !h.is_null() && PostMessageW(h, WM_NAME_CHANGED, 0, 0) != 0
    }
}

fn send_event(e: Event) {
    if let Some(tx) = EVENTS.get() {
        let _ = tx.lock().map(|t| t.send(e));
        unsafe {
            PostMessageW(main_hwnd(), WM_EVENT, 0, 0);
        }
    }
}

// ── Sounds: Windows' own speech cues ─────────────────────────────────────────────

fn play(name: &str) {
    use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_FILENAME, SND_NODEFAULT};
    let path = wide(&format!(r"C:\Windows\Media\{name}.wav"));
    unsafe {
        PlaySoundW(path.as_ptr(), std::ptr::null_mut(), SND_FILENAME | SND_ASYNC | SND_NODEFAULT);
    }
}

// ── Dictation (main thread only): dictation-core's lifecycle machine, carried out here ──

struct App {
    cfg: Config,
    /// Where the pill lives (`[pill] placement`, item 184), as this PC can do it.
    placement: dictation_core::placement::Placement,
    dictation: Dictation,
    /// The recorder while a recording runs.
    recording: Option<audio::Recording>,
    /// The file of the recording just stopped, until the machine makes it a job or discards it.
    stopped: Option<PathBuf>,
    /// Each job's recording file (one or two at a time).
    jobs: Vec<(Job, PathBuf)>,
    /// Each job's polish style, fixed when its recording stopped (a template id or `raw`).
    job_styles: Vec<(Job, String)>,
    /// Each job's abort handle (dictation-core's `abort`): a cancel closes its transcription or polish request.
    job_aborts: Vec<(Job, Abort)>,
    /// The recording pill's last clock, for a redraw after a quick key.
    rec_clock: Option<(u32, bool)>,
    /// The stop key as the pill names it ("Copilot / Right Ctrl ×2").
    stop_key: String,
    /// A refused rename's message while it shows (its one-shot timer restores the strip only
    /// if this is still what the pill shows).
    rename_msg: Option<pill::View>,
    rx: mpsc::Receiver<Event>,
}

static mut APP: Option<App> = None;

#[allow(static_mut_refs)]
fn app() -> &'static mut App {
    // Only the main thread touches APP (window procedure and message loop).
    unsafe { APP.as_mut().expect("app") }
}

fn lifecycle_settings(cfg: &Config) -> dictation::Settings {
    // The polish step since 2026-11-29 (the polish styles); a failed polish delivers the raw text.
    dictation::Settings { max_seconds: cfg.settings.max_seconds, min_seconds: cfg.settings.min_seconds, polish: true, polish_fallback_raw: true, ..Default::default() }
}

/// The engine, as the recording pill's header names it beside the display name.
const ENGINE: &str = "ChatGPT";

/// The recording pill for `seconds`: the name and engine, the clock, the styles, the stop line,
/// the quick keys.
fn show_recording(seconds: u32, warning: bool) {
    let a = app();
    tray_status(dictation_core::tray::Status::Recording, "");
    a.rec_clock = Some((seconds, warning));
    let (chips, stop, hint) = crate::styles::recording_lines(&a.cfg, &a.stop_key);
    let left = a.cfg.settings.max_seconds.saturating_sub(seconds);
    pill::show_view(pill::View::Recording { name: crate::name::current(&a.cfg), engine: ENGINE.into(), seconds, warning, left, chips, stop, hint });
}

/// A one-line message on the pill ("Transcribing…", what went wrong), after the display name.
fn message(text: &str, tone: pill::Tone) {
    tray_status(if tone == pill::Tone::Error { dictation_core::tray::Status::Failed } else { dictation_core::tray::Status::Busy }, if tone == pill::Tone::Error { text } else { "" });
    pill::show_view(pill::View::Message { name: crate::name::current(&app().cfg), text: text.to_string(), tone });
}

/// What picks the next dictation's style at idle, as the strip and the menu say it: never a key
/// that does nothing now (the idle keys may be off, or refused for an AltGr layout).
fn idle_hint(cfg: &Config) -> String {
    if crate::styles::current(cfg).is_none() {
        "Dictations are delivered as spoken".into()
    } else if keys::IDLE_HELD.load(std::sync::atomic::Ordering::Relaxed) != 0 {
        "Ctrl+Alt+1–9 or click: next dictation's style".into()
    } else {
        // The Mac's words for the same state (crates/mac pill.rs).
        "Click the style: next dictation's style".into()
    }
}

/// What this PC can do with `[pill] placement`: in front, behind every window, or in the
/// notification area.
fn placement_caps() -> dictation_core::placement::Caps {
    dictation_core::placement::Caps { behind: Ok(()), tray: Ok(()) }
}

/// The notification-area icon follows the dictation (nothing when the placement is not the tray).
fn tray_status(status: dictation_core::tray::Status, detail: &str) {
    if app().placement == dictation_core::placement::Placement::Tray {
        dictation_win::tray::set(status, &dictation_core::tray::tooltip(&crate::name::current(&app().cfg), status, detail));
    }
}

/// In the notification area: the icon, and once per PC a notification saying where it is (Windows
/// puts a new icon among the hidden ones; only the person can bring it to the taskbar).
fn start_tray(cfg: &Config, hwnd: HWND) {
    dictation_win::tray::taskbar_created();
    let name = crate::name::current(cfg);
    // A scratch resident (the test hook) never takes the installed resident's GUID.
    let how = dictation_win::tray::add(hwnd, !cfg.test.tagged_triggers, &dictation_core::tray::tooltip(&name, dictation_core::tray::Status::Idle, ""));
    logf!("[tray] notification-area icon {how}");
    let path = cfg.pill_state_path();
    let mut st = dictation_core::pill_spot::load_state(&path);
    // A scratch resident (validate-live, pill-check) never shows the person a notification.
    if !cfg.test.tagged_triggers && st.get("tray_hint_shown").and_then(|v| v.as_bool()) != Some(true) {
        dictation_win::tray::hint(&name, &format!("{name} is in the notification area. If you do not see it on the taskbar, it is among the hidden icons (^): drag it onto the taskbar, or turn it on in Settings > Personalization > Taskbar > Other system tray icons."));
        st.insert("tray_hint_shown".into(), true.into());
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, serde_json::Value::Object(st).to_string()).and_then(|_| std::fs::rename(&tmp, &path)).is_err() {
            logf!("[tray] could not record that the hint was shown ({})", path.display());
        }
    }
}

/// Between dictations: the idle strip naming the polish style, or nothing (`pill_idle = false`;
/// in the notification area the pill shows only while a dictation runs).
fn rest() {
    let a = app();
    a.rec_clock = None;
    tray_status(dictation_core::tray::Status::Idle, "");
    if a.cfg.settings.pill && dictation_core::placement::idle_pill(a.placement, a.cfg.settings.pill_idle) {
        pill::show_view(pill::View::Idle { name: crate::name::current(&a.cfg), style: crate::styles::current_name(&a.cfg), hint: idle_hint(&a.cfg) });
    } else {
        pill::hide();
    }
}

/// A quick key during a recording (Alt + digit, Alt + ← →): pick, save, redraw.
fn on_style(code: usize) {
    let Some(q) = keys::quick_from_code(code) else { return };
    let a = app();
    let Some((_, mut st, _)) = crate::styles::current(&a.cfg) else {
        logf!("[polish] style key: no polish.toml on this PC");
        return;
    };
    let before = st.current().id.clone();
    if st.apply(q) {
        crate::styles::save(&a.cfg, &st.current().id);
    }
    logf!("[polish] style key {q:?} during a recording={}: {before} -> {}", a.rec_clock.is_some(), st.current().id);
    match a.rec_clock {
        Some((s, w)) => show_recording(s, w),
        // An idle key (Ctrl+Alt+digit): the strip names the new style. Not while a job is busy:
        // its own view stays, and the next rest() shows the strip.
        None if matches!(pill::current_view(), pill::View::Idle { .. }) => rest(),
        None => {}
    }
}

/// A click on the idle pill's style, or a right click: the menu (the styles, "Rename…", "Settings
/// folder…", "Key terms…").
fn on_pill_click(x: i32, y: i32) {
    let a = app();
    let name = crate::name::current(&a.cfg);
    let now = if crate::styles::current(&a.cfg).is_some() { format!("Now: {} · stop key: {} · while recording: Alt+1–9, Alt+0 Raw, Alt+← →", idle_hint(&a.cfg), a.stop_key) } else { String::new() };
    let items = crate::styles::menu(&a.cfg, &name, keys::idle_holds, &now);
    let id = pill::popup_menu(&items, x, y);
    if id == crate::styles::MENU_RENAME {
        rest();
        // In the notification area no strip rests on screen: show it for the field (the next rest hides it).
        if !matches!(pill::current_view(), pill::View::Idle { .. }) && a.cfg.settings.pill {
            pill::show_view(pill::View::Idle { name: name.clone(), style: crate::styles::current_name(&a.cfg), hint: idle_hint(&a.cfg) });
        }
        pill::begin_rename(&name);
        return;
    }
    if id == crate::styles::MENU_SETTINGS_FOLDER {
        rest();
        crate::folder_pick::choose(&a.cfg);
        return;
    }
    if id == crate::styles::MENU_KEYTERMS {
        rest();
        pill::open_keyterm_panel(x, y);
        return;
    }
    #[cfg(feature = "local-asr")]
    if id == crate::styles::MENU_ENGINE {
        rest();
        crate::local_engine::open_window();
        return;
    }
    if let Some(s) = id.checked_sub(crate::styles::MENU_STYLE).and_then(|i| crate::styles::current(&a.cfg).and_then(|(_, st, _)| st.list().get(i as usize).cloned())) {
        crate::styles::save(&a.cfg, &s.id);
        logf!("[polish] style picked from the menu: {}", s.id);
    }
    rest();
}

/// The rename field closed: save what was typed (refused names never close it with a save), then
/// the strip shows the name in force. Only over the strip: when the field closed because a
/// dictation started (the key cancels it), the dictation's own view stays.
fn on_renamed(saved: bool) {
    let a = app();
    if !matches!(pill::current_view(), pill::View::Idle { .. }) {
        if let (true, Some(typed)) = (saved, pill::take_renamed()) {
            let _ = crate::name::save(&a.cfg, &typed);
        }
        return;
    }
    if let (true, Some(typed)) = (saved, pill::take_renamed()) {
        if let Err(why) = crate::name::save(&a.cfg, &typed) {
            message(&format!("Not renamed: {why}"), pill::Tone::Error);
            a.rename_msg = Some(pill::current_view());
            unsafe {
                SetTimer(main_hwnd(), TIMER_RENAME_MSG, 4000, None);
            }
            return;
        }
    }
    rest();
}

/// A named action (dictation-core's `actions`) from any trigger: the dictation key and hot key
/// (`toggle`), the pill's cancel control (`cancel`). A start is the machine's own call (`Settings::concurrent`), so a stop ends the
/// settings' way and a start never waits for earlier jobs here.
fn act(action: Action) {
    let recording = app().dictation.is_recording();
    match action.step(recording, !recording) {
        Step::Begin | Step::End => feed(Input::Press),
        Step::Cancel => feed(Input::Cancel),
        Step::Busy => logf!("[dictate] {}: a dictation is under way, refused", action.name()),
        Step::Nothing => {}
    }
}

thread_local! {
    /// The device profiles (item 474), read at the start; the main thread's alone.
    static PROFILES: std::cell::RefCell<Vec<dictation_core::devices::Profile>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Reads the device profiles and, only while one is on, asks Raw Input for device arrivals and removals; arms the
/// keyboard hook for the connected ones (dictation_win::devices says what that costs a real keyboard).
fn devices_start(cfg: &Config) {
    use dictation_core::{devices, layers};
    let parsed = layers::load(&cfg.resolved(layers::Kind::Devices)).map_err(|p| p.to_string()).and_then(|m| devices::parse(&m.text).map_err(|e| layers::parser_problem(&m, &e).to_string()));
    let profiles = match parsed {
        Ok(p) => p,
        Err(e) => return logf!("[devices] {e} -- no device profile is used"),
    };
    let on = !devices::wanted(&profiles).is_empty();
    PROFILES.with(|p| *p.borrow_mut() = profiles);
    if !on {
        return logf!("[devices] no enabled device profile: nothing armed, no device notices");
    }
    if let Err(e) = dictation_win::devices::os::notices(main_hwnd(), true) {
        logf!("[devices] RegisterRawInputDevices failed ({e}): a device connected later is not seen until a restart");
    }
    devices_rearm("at start");
}

/// Arms the hook for the enabled profiles' devices that are connected now.
fn devices_rearm(why: &str) {
    let armed = PROFILES.with(|p| dictation_win::devices::Armed::new(&p.borrow(), &dictation_win::devices::os::connected()));
    let now = armed.devices();
    let before = dictation_win::devices::set_armed(armed);
    if now != before {
        let list = |d: &[(u16, u16)]| d.iter().map(|(v, p)| format!("0x{v:04X}:0x{p:04X}")).collect::<Vec<_>>().join(", ");
        if now.is_empty() {
            logf!("[devices] disarmed ({why}): no profile's device is connected; every key passes");
        } else {
            logf!("[devices] armed for {} ({why}): its button's key is swallowed from every keyboard while it is connected", list(&now));
        }
    }
}

/// Give the machine one input, carry out its effects, and feed it the answers that come back
/// at once (opening and closing the microphone answer on this thread).
fn feed(first: Input) {
    let mut inputs = VecDeque::from([first]);
    while let Some(input) = inputs.pop_front() {
        let effects = app().dictation.handle(input, Instant::now());
        for e in effects {
            if let Some(next) = carry_out(e) {
                inputs.push_back(next);
            }
        }
    }
}

fn carry_out(effect: Effect) -> Option<Input> {
    let a = app();
    let (sounds, show) = (a.cfg.settings.sounds, a.cfg.settings.pill);
    match effect {
        Effect::StartMic => {
            let opus = a.cfg.settings.upload == crate::config::Upload::Opus;
            return Some(match audio::Recording::start(&a.cfg.recordings_dir(), opus, a.cfg.test.input_wav.as_deref()) {
                Ok(rec) => {
                    a.recording = Some(rec);
                    Input::MicStarted
                }
                Err(e) => Input::MicFailed(e.to_string()),
            })
        }
        Effect::StopMic => {
            let rec = a.recording.take()?;
            return Some(match rec.stop() {
                Ok((path, seconds)) => {
                    a.stopped = Some(path);
                    Input::RecordingStopped { seconds }
                }
                Err(e) => Input::RecordingFailed(e.to_string()),
            });
        }
        Effect::DiscardRecording => {
            if let Some(rec) = a.recording.take() {
                if let Ok((path, _)) = rec.stop() {
                    remove_recording(&path);
                }
            }
            if let Some(path) = a.stopped.take() {
                remove_recording(&path);
            }
        }
        // Windows hands in no recordings (no Submit): nothing to forget.
        Effect::RefuseSubmitted => {}
        Effect::NewJob(job) => {
            if let Some(path) = a.stopped.take() {
                a.jobs.push((job, path));
            }
            // The style is fixed here, so the stop line said exactly what happens.
            let style = crate::styles::current(&a.cfg).map(|(_, st, _)| st.current().id.clone()).unwrap_or_else(|| "raw".into());
            logf!("[polish] job {job}: polish style {style}");
            a.job_styles.push((job, style));
            a.job_aborts.push((job, Abort::new()));
        }
        Effect::Transcribe(job) => {
            let (cfg, path) = (a.cfg.clone(), a.jobs.iter().find(|(j, _)| *j == job)?.1.clone());
            let abort = a.job_aborts.iter().find(|(j, _)| *j == job).map(|(_, h)| h.clone()).unwrap_or_default();
            std::thread::spawn(move || {
                let t0 = Instant::now();
                let result = abort.run(|| crate::transcribe_wav(&cfg, &path)).map(|text| {
                    let (text, replaced, keyterms) = crate::finish_transcript(&cfg, &text);
                    logf!("[dictate] transcript: {} chars in {:.1} s, {} custom spelling and {} keyterm replacements", text.chars().count(), t0.elapsed().as_secs_f32(), replaced, keyterms);
                    text
                });
                send_event(Event::Input(Input::Transcribed { job, result }));
            });
        }
        Effect::Polish { job, text } => {
            let style = a.job_styles.iter().find(|(j, _)| *j == job).map(|(_, s)| s.clone()).unwrap_or_else(|| "raw".into());
            if style == dictation_core::polish_styles::RAW_ID || text.is_empty() {
                return Some(Input::Polished { job, result: Ok(text) });
            }
            let cfg = a.cfg.clone();
            let abort = a.job_aborts.iter().find(|(j, _)| *j == job).map(|(_, h)| h.clone()).unwrap_or_default();
            std::thread::spawn(move || {
                let t0 = Instant::now();
                let result = match abort.run(|| crate::styles::polish(&cfg, &text, &style)) {
                    Ok((out, model)) => {
                        logf!("[polish] job {job}: {style} with {model} in {} ms: {} -> {} chars", t0.elapsed().as_millis(), text.chars().count(), out.chars().count());
                        Ok(out)
                    }
                    Err(reason) => {
                        logf!("[polish] job {job}: {style} FAILED after {} ms ({reason}); delivering the raw text", t0.elapsed().as_millis());
                        Err(dictation::PolishFailure { raw: text, reason })
                    }
                };
                send_event(Event::Input(Input::Polished { job, result }));
            });
        }
        Effect::Deliver { job, text } => {
            std::thread::spawn(move || {
                let result = deliver::deliver(text).map(|p| logf!("[dictate] pasted with {}; clipboard restored={}", p.chord, p.restored)).map_err(|e| e.to_string());
                send_event(Event::Input(Input::Delivered { job, result }));
            });
        }
        Effect::Abort(job) => {
            if let Some((_, h)) = a.job_aborts.iter().find(|(j, _)| *j == job) {
                if h.abort() {
                    logf!("[dictate] job {job} cancelled: its request in flight is aborted, nothing will be pasted");
                }
            }
        }
        Effect::DeleteRecording(job) => {
            a.job_aborts.retain(|(j, _)| *j != job);
            a.job_styles.retain(|(j, _)| *j != job);
            if let Some(path) = take_job(&mut a.jobs, job) {
                remove_recording(&path);
            }
        }
        Effect::KeepRecording(job) => {
            a.job_aborts.retain(|(j, _)| *j != job);
            a.job_styles.retain(|(j, _)| *j != job);
            if let Some(path) = take_job(&mut a.jobs, job) {
                logf!("[dictate] recording kept at {}", path.display());
            }
        }
        Effect::Cue(cue) if sounds => play(match cue {
            Cue::Start => "Speech On",
            Cue::Stop => "Speech Off",
            Cue::Error => "Speech Misrecognition",
        }),
        Effect::Cue(_) => {}
        Effect::Pill(Pill::Hide) => rest(),
        Effect::Pill(p) if show => match p {
            Pill::Starting => message("Starting…", pill::Tone::Busy),
            Pill::Recording { seconds, warning } => show_recording(seconds, warning),
            Pill::Transcribing => {
                a.rec_clock = None;
                message("Transcribing…", pill::Tone::Busy)
            }
            Pill::Polishing => {
                // The newest job's own style (fixed at its stop), by name.
                let id = a.job_styles.last().map(|(_, s)| s.clone()).unwrap_or_default();
                let name = crate::styles::current(&a.cfg).and_then(|(_, st, _)| st.list().iter().find(|s| s.id == id).map(|s| s.name.clone())).unwrap_or(id);
                message(&format!("Polishing · {name}…"), pill::Tone::Busy)
            }
            Pill::Done(_) => rest(),
            Pill::Error(f) => message(&f.text(), pill::Tone::Error),
            Pill::Hide => rest(),
        },
        Effect::Pill(_) => {}
        Effect::StartTicks => unsafe {
            SetTimer(main_hwnd(), TIMER_ELAPSED, 1000, None);
            if show {
                SetTimer(main_hwnd(), TIMER_METER, 100, None);
            }
            keys::CAPTURE.store(true, std::sync::atomic::Ordering::Relaxed);
        },
        Effect::StopTicks => unsafe {
            KillTimer(main_hwnd(), TIMER_ELAPSED);
            KillTimer(main_hwnd(), TIMER_METER);
            keys::CAPTURE.store(false, std::sync::atomic::Ordering::Relaxed);
            pill::clear_levels();
        },
        Effect::HideAfter(d) if show => unsafe {
            SetTimer(main_hwnd(), TIMER_HIDE, d.as_millis() as u32, None);
        },
        Effect::HideAfter(_) => {}
        Effect::Log(line) => logf!("{line}"),
    }
    None
}

fn take_job(jobs: &mut Vec<(Job, PathBuf)>, job: Job) -> Option<PathBuf> {
    let i = jobs.iter().position(|(j, _)| *j == job)?;
    Some(jobs.swap_remove(i).1)
}

fn on_events() {
    while let Ok(Event::Input(input)) = app().rx.try_recv() {
        feed(input);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        // The idle style keys' ids (Ctrl+Alt+digit) pick a style; every other hot key is the
        // dictation chord.
        WM_HOTKEY if (dictation_win::hotkey::IDLE_KEY_ID..dictation_win::hotkey::IDLE_KEY_ID + 10).contains(&(wparam as i32)) => {
            on_style(wparam - dictation_win::hotkey::IDLE_KEY_ID as usize);
            0
        }
        WM_TOGGLE | WM_HOTKEY => {
            // The dictation key never waits on the rename field: it closes it, unsaved, and the
            // keyboard goes back to the window that had it before the dictation starts.
            pill::cancel_rename();
            act(Action::Toggle);
            0
        }
        WM_EVENT => {
            on_events();
            0
        }
        WM_STYLE => {
            on_style(wparam);
            0
        }
        WM_DEVICE => {
            if let Some(a) = dictation_win::devices::action_from_code(wparam) {
                logf!("[devices] press -> {}", a.name());
                pill::cancel_rename();
                act(a);
            }
            0
        }
        windows_sys::Win32::UI::WindowsAndMessaging::WM_INPUT_DEVICE_CHANGE => {
            devices_rearm(if wparam as u32 == windows_sys::Win32::UI::WindowsAndMessaging::GIDC_ARRIVAL { "a device arrived" } else { "a device was removed" });
            0
        }
        WM_ACTION => {
            if let Some(a) = Action::ALL.get(wparam) {
                logf!("[dictate] action {} (dictation action)", a.name());
                pill::cancel_rename();
                act(*a);
            }
            0
        }
        // The pill's cancel control (item 473).
        pill::WM_PILL_CANCEL => {
            logf!("[pill] cancel clicked");
            act(Action::Cancel);
            0
        }
        pill::WM_PILL_CLICK => {
            on_pill_click(wparam as i32, lparam as i32);
            0
        }
        dictation_win::tray::WM_TRAY => {
            if let Some((x, y)) = dictation_win::tray::menu_request(wparam, lparam) {
                pill::cancel_rename();
                on_pill_click(x, y);
            }
            0
        }
        // Posted on by the pill's window (a message-only window gets no broadcast; tray.rs).
        m if dictation_win::tray::is_taskbar_created(m) => {
            if let Some(how) = dictation_win::tray::readd() {
                logf!("[tray] the taskbar came back: icon {how}");
            }
            0
        }
        pill::WM_PILL_MOVED => {
            let (x, top) = (wparam as isize as i32, lparam as i32);
            let path = app().cfg.pill_state_path();
            match dictation_core::pill_spot::save(&path, dictation_core::pill_spot::Spot { x: x as f64, top: top as f64 }) {
                Ok(()) => logf!("[pill] moved to {x},{top}"),
                Err(e) => logf!("[pill] moved to {x},{top}; could not save it to {}: {e}", path.display()),
            }
            0
        }
        pill::WM_PILL_RENAME => {
            pill::begin_rename(&crate::name::current(&app().cfg));
            0
        }
        pill::WM_PILL_RENAMED => {
            on_renamed(wparam == 1);
            0
        }
        // The pointer came onto the pill, or `dictation display-name` changed the name: the strip
        // again, with the name read anew (one stat when nothing changed).
        pill::WM_PILL_HOVER | WM_NAME_CHANGED => {
            if matches!(pill::current_view(), pill::View::Idle { .. }) {
                rest();
            }
            0
        }
        WM_REHOOK_REQUEST => {
            keys::rehook("requested by `dictation rehook`");
            0
        }
        WM_WTSSESSION_CHANGE => {
            match wparam {
                WTS_SESSION_UNLOCK => keys::rehook("session unlocked"),
                WTS_CONSOLE_CONNECT | WTS_REMOTE_CONNECT => keys::rehook("session reconnected"),
                _ => {}
            }
            0
        }
        WM_POWERBROADCAST => {
            if wparam == PBT_APMRESUMEAUTOMATIC || wparam == PBT_APMRESUMESUSPEND {
                keys::rehook("resumed from sleep");
            }
            1
        }
        WM_TIMER => {
            if wparam == TIMER_METER {
                pill::push_level(f32::from_bits(dictation_win::audio::LEVEL.load(std::sync::atomic::Ordering::Relaxed)));
            } else if wparam == TIMER_ELAPSED {
                feed(Input::Tick);
            } else if wparam == TIMER_RENAME_MSG {
                KillTimer(hwnd, TIMER_RENAME_MSG);
                if let Some(v) = app().rename_msg.take() {
                    if pill::current_view() == v {
                        rest();
                    }
                }
            } else if wparam == TIMER_HIDE {
                KillTimer(hwnd, TIMER_HIDE);
                feed(Input::HideTimer);
            }
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// A recording's WAV and its Ogg Opus copy, if one is left.
fn remove_recording(wav: &std::path::Path) {
    let _ = std::fs::remove_file(wav);
    let _ = std::fs::remove_file(crate::opus_path(wav));
}

fn cleanup_old_recordings(cfg: &Config) {
    let keep = std::time::Duration::from_secs(cfg.settings.keep_failed_days * 86_400);
    if let Ok(rd) = std::fs::read_dir(cfg.recordings_dir()) {
        for e in rd.flatten() {
            let old = e.metadata().and_then(|m| m.modified()).map(|t| t.elapsed().unwrap_or_default() > keep).unwrap_or(false);
            if old {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

pub fn run(cfg: Config) -> i32 {
    unsafe {
        // Both names, held for the process's life (never closed: Windows releases them at exit).
        for name in if cfg.test.tagged_triggers { TEST_MUTEXES } else { RESIDENT_MUTEXES } {
            let w = wide(name);
            let m = CreateMutexW(std::ptr::null(), 1, w.as_ptr());
            if m.is_null() || GetLastError() == ERROR_ALREADY_EXISTS {
                logf!("[run] another resident is running ({name} is taken): exiting");
                return 75;
            }
        }
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    if cfg.test.tagged_triggers {
        keys::TAGGED_TRIGGERS.store(true, std::sync::atomic::Ordering::Relaxed);
        logf!("[run] test hook: a scratch resident (validate-live): only keys tagged as inkwire's count, input {}, the sign-in read only, no receiver, no sounds", if cfg.test.input_wav.is_some() { "DICTATION_TEST_INPUT_WAV" } else { "the microphone" });
    }
    logf!("[run] inkwire {} starting (hotkey {} = {}, receiver {}, pill {}, idle pill {}, polish styles {})", crate::VERSION, cfg.settings.hotkey, cfg.hotkey.label(), cfg.settings.receiver, cfg.settings.pill, cfg.settings.pill_idle, if cfg.polish_path().exists() { "polish.toml over the built-in ones" } else { "built-in (no polish.toml)" });
    logf!("[settings] folder {} ({:?}){}", cfg.settings_dir.display(), cfg.settings_source, if cfg.settings_dir.is_dir() { "" } else { " -- not there yet: built-in defaults; each dictation reads it again" });
    for p in &cfg.problems {
        logf!("[config] {p}");
    }
    let moved = dictation_core::folders::move_state(&cfg.settings_dir, &cfg.state_dir, &[dictation_core::folders::ADOPT_RECORD], true, false);
    for m in &moved.moved {
        logf!("[settings] moved the app's own {m} out of the settings folder into the state folder");
    }
    for w in dictation_core::folders::sync_warnings(&cfg.settings_dir, &Config::computer()) {
        logf!("[settings] {w}");
    }
    let _ = std::fs::create_dir_all(cfg.recordings_dir());
    cleanup_old_recordings(&cfg);

    let (tx, rx) = mpsc::channel();
    let _ = EVENTS.set(std::sync::Mutex::new(tx));
    unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let class = wide(if cfg.test.tagged_triggers { TEST_CLASS } else { RESIDENT_CLASS });
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            lpszClassName: class.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(0, class.as_ptr(), class.as_ptr(), 0, 0, 0, 0, 0, HWND_MESSAGE, std::ptr::null_mut(), hinst, std::ptr::null());
        if hwnd.is_null() {
            logf!("[run] could not create the message window");
            return 70;
        }
        dictation_win::window::set_main_hwnd(hwnd);
        // Events after which the key hook is installed again (keys.rs): unlock and
        // reconnect, wake from sleep. Both are delivered to this window; no polling.
        let wts = windows_sys::Win32::System::RemoteDesktop::WTSRegisterSessionNotification(hwnd, 0 /* NOTIFY_FOR_THIS_SESSION */);
        let pwr = windows_sys::Win32::System::Power::RegisterSuspendResumeNotification(hwnd as _, 0 /* DEVICE_NOTIFY_WINDOW_HANDLE */);
        logf!("[run] unlock notifications {}, wake notifications {}", if wts != 0 { "on" } else { "OFF" }, if pwr == 0 { "OFF" } else { "on" });
        let placement = dictation_core::placement::resolve(cfg.placement(), &placement_caps());
        logf!("{}", placement.line());
        APP = Some(App { placement: placement.effective, cfg: cfg.clone(), dictation: Dictation::new(lifecycle_settings(&cfg)), recording: None, stopped: None, jobs: Vec::new(), job_styles: Vec::new(), job_aborts: Vec::new(), rec_clock: None, stop_key: cfg.hotkey.label(), rename_msg: None, rx });
    }
    if cfg.settings.pill {
        pill::init();
        pill::set_behind(app().placement == dictation_core::placement::Placement::Behind);
        pill::set_spot(dictation_core::pill_spot::load(&cfg.pill_state_path()).map(|s| (s.x.round() as i32, s.top.round() as i32)));
        if app().placement == dictation_core::placement::Placement::Tray {
            start_tray(&cfg, main_hwnd());
        }
        rest();
    }
    deliver::start(cfg.settings.paste_settle_ms);
    if let Err(e) = keys::install(&cfg.hotkey) {
        logf!("[run] hotkey: {e}");
        return 70;
    }
    devices_start(&cfg);
    if cfg.settings.idle_style_keys {
        if let Err(why) = keys::register_idle_keys(&cfg.hotkey) {
            logf!("[keys] {why}");
        }
        if cfg.settings.pill {
            rest();
        }
    }
    if cfg.settings.receiver {
        receiver::start(cfg.queue_dir.clone());
    }
    logf!("[run] ready");
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    dictation_win::tray::remove();
    0
}

/// `dictation --probe-pill-click-routes` (item 571, the Mac's probe of the same name): the pill made as
/// the resident makes it (no key hook, no microphone, no receiver), then where a press goes on the idle
/// and the recording pill, a free click opening the key-term panel (its helper shown without the
/// foreground: `DICTATION_KEYTERM_PANEL_PROBE=1`) and a second closing it, a click just after a close not
/// reopening it, a recording closing it, a free click on the recording pill opening nothing, and the
/// memory of this process (the pill's) before the panel opened and after it closed, with the helper's
/// while open. Refuses (64) unless the settings and state folders are scratch ones the caller set.
pub fn probe_pill_click_routes() -> i32 {
    use dictation_win::keyterm_panel as kt;
    if dictation_core::env::var_os("DICTATION_CONFIG_DIR").is_none() || dictation_core::env::var_os("DICTATION_STATE_DIR").is_none() {
        eprintln!("--probe-pill-click-routes opens the key-term panel on the settings folder: set DICTATION_CONFIG_DIR and DICTATION_STATE_DIR to scratch folders");
        return 64;
    }
    std::env::set_var("DICTATION_KEYTERM_PANEL_PROBE", "1");
    // SAFETY: the process's DPI mode, set before any window exists (as `run` does).
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let spin = |s: f64| {
        let t = Instant::now();
        while t.elapsed().as_secs_f64() < s {
            // SAFETY: the standard pump for this thread's windows (the pill's).
            unsafe {
                let mut msg: MSG = std::mem::zeroed();
                while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };
    let wait = |want: bool| {
        let t = Instant::now();
        while kt::is_open() != want && t.elapsed().as_secs_f64() < 8.0 {
            spin(0.05);
        }
        kt::is_open()
    };
    let routes = |state: &str| {
        for (what, at) in pill::probe_press_points() {
            match at {
                Some((x, y, p)) => println!("{state} {what} at ({x}, {y}): {p:?}"),
                None => println!("{state} {what}: none"),
            }
        }
    };
    let mem = |m: &kt::Memory| format!("private working set {}, private bytes {} KiB, working set {} KiB", m.private_ws.map(|k| format!("{k} KiB")).unwrap_or_else(|| "not reported".into()), m.private, m.working_set);
    pill::init();
    pill::show_view(pill::View::Idle { name: "Probe".into(), style: "Prompt".into(), hint: "Click the style: next dictation's style".into() });
    spin(0.5);
    routes("idle");
    let f = pill::probe_frame();
    println!("pill frame ({}, {}) {} x {}", f.left, f.top, f.width(), f.height());
    // A test reading this process from outside (Wine's own counters report no private figure) is given
    // time at each of the two moments: DICTATION_PROBE_MARK_S seconds after a `mark:` line.
    let hold = dictation_core::env::var("DICTATION_PROBE_MARK_S").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
    let before = kt::memory_kib(None);
    println!("mark: before the panel");
    spin(hold);
    pill::probe_free_click();
    println!("idle free click: panel open {}", wait(true));
    spin(1.5);
    match kt::helper_pid().and_then(|p| kt::memory_kib(Some(p))) {
        Some(m) => println!("the panel's helper while open: {} {} KiB ({})", m.headline().0, m.headline().1, mem(&m)),
        None => println!("the panel's helper while open: not measured"),
    }
    pill::probe_free_click();
    println!("second free click: panel open {}", wait(false));
    // A click inside the reopen grace (the helper's own close may see the same click first).
    pill::probe_free_click();
    spin(0.2);
    println!("a click right after the close: panel open {}", kt::is_open());
    spin(0.3);
    let after = kt::memory_kib(None);
    println!("mark: after it closed");
    spin(hold);
    match (before, after) {
        (Some(b), Some(a)) => println!("footprint of this process (the pill's) idle before the panel {} KiB, after it closed {} KiB ({}; before: {}; after: {})", b.headline().1, a.headline().1, b.headline().0, mem(&b), mem(&a)),
        _ => println!("footprint of this process: not measured"),
    }
    // Four more opens and closes on the idle pill: whatever the first left (one-time set-up) is not
    // left again by each.
    for _ in 0..4 {
        spin(0.5);
        pill::probe_free_click();
        wait(true);
        spin(0.8);
        pill::probe_free_click();
        wait(false);
    }
    spin(0.3);
    let again = kt::memory_kib(None);
    println!("mark: after five opens and closes");
    spin(hold);
    if let (Some(a), Some(b)) = (after, again) {
        println!("footprint of this process after the first close {} KiB, after the fifth {} KiB ({})", a.headline().1, b.headline().1, a.headline().0);
    }
    spin(0.5);
    pill::probe_free_click();
    println!("a click 0.7 s after the close: panel open {}", wait(true));
    spin(0.5);
    pill::show_view(pill::View::Recording { name: "Probe".into(), engine: ENGINE.into(), seconds: 1, warning: false, left: 60, chips: vec![("1 Prompt".into(), true)], stop: "stop".into(), hint: "keys".into() });
    println!("a dictation starts: panel open {}", wait(false));
    spin(0.3);
    routes("recording");
    // Item 644: a free click while recording opens the panel; the recording goes on (the next second's
    // view keeps it open); the end of the speech (the transcribing message) closes it, and a delivery
    // waits until its window is gone. (Past the reopen grace after the start's close, as a person's click is.)
    spin(0.6);
    pill::probe_free_click();
    println!("recording free click: panel open {}", wait(true));
    spin(0.5);
    pill::show_view(pill::View::Recording { name: "Probe".into(), engine: ENGINE.into(), seconds: 2, warning: false, left: 59, chips: vec![("1 Prompt".into(), true)], stop: "stop".into(), hint: "keys".into() });
    spin(0.3);
    println!("the recording's next second: panel open {}", kt::is_open());
    pill::show_view(pill::View::Message { name: "Probe".into(), text: "Transcribing".into(), tone: pill::Tone::Busy });
    let waited = kt::hide_before_delivery();
    println!("the speech is finished: the panel's window gone before the delivery {} ({} ms)", waited.is_some_and(|(gone, _)| gone), waited.map(|w| w.1).unwrap_or(0));
    println!("the speech is finished: panel open {}", wait(false));
    spin(0.5);
    let failed = pill::View::Message { name: "Probe".into(), text: "Nothing heard".into(), tone: pill::Tone::Error };
    pill::show_view(failed);
    spin(0.3);
    pill::probe_free_click();
    println!("failed free click: panel open {}", wait(true));
    pill::hide();
    println!("the pill hides: panel open {}", wait(false));
    0
}
