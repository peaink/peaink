//! The Linux resident (`<seat> --pill`): one process, one thread for everything that touches
//! X11 and the keyboards, and a worker thread only while a request is outstanding. It owns the
//! key reader, the recorder, the pill and the state, and answers the control socket; every other
//! command talks to it there (the Python client's shape, `engine.py`).
//!
//! The dictation lifecycle is dictation-core's `Dictation`, as on Windows; this file turns X11,
//! evdev, socket, timer and worker events into its inputs and carries out its effects, with the
//! seat's settings: the ending double tap decides the polish, one dictation at a time, a too
//! short recording is said, a failed polish types nothing and keeps the transcript, the done
//! message stays 2.5 s and a failure 10 s.
//!
//! Idle it waits in `poll(2)` on the X connection, the keyboards, inotify on `/dev/input`, the
//! socket, a signalfd and an eventfd from the workers, with one timer: `GET /info` every 30
//! minutes. Timers run only while something shows (recording 100 ms, busy dots 120 ms).
//!
//! The display name (2026-11-29, `dictation_core::display_name`): read from `~/.config/dictation/
//! display-name` at start and again when the same inotify that watches `/dev/input` sees the file
//! change (no poll, no restart); shown by the idle strip, the recording header, the menu, the
//! tooltip and the window's title. A click on the name (or the menu's 改名…) turns it into a
//! text field that holds the keyboard and the pointer until Enter or a click outside (saved), Esc
//! (cancelled), 30 s without a key (saved), or a dictation's double tap or Win+V (cancelled, and
//! the tap or toggle goes on as usual).

use super::control;
use super::engine::{transcribe, with_endpoint, EngineKind};
use super::paths::{self, log, save_state, Client, Paths};
use super::words;
use dictation_core::abort::Abort;
use dictation_core::actions::{Action, Step};
use dictation_core::dictation::{self, Cue, Dictation, Effect, Failure, Finish, Input, Job, Pill, PolishFailure};
use dictation_core::polish_styles::{Lang, Quick, Styles, RAW_ID};
use dictation_core::speech_endpoint::{self, Info, Template};
use dictation_core::transcriber::{Error, ErrorKind};
use dictation_linux::audio::{self, Backend, Recording};
use dictation_linux::draw::Fonts;
use dictation_linux::evdev::{key_name, Hotplug, KeyReader};
use dictation_linux::taps::{self, Keys, Taps};
use dictation_linux::menu::{Item, Menu};
use dictation_linux::name_field::{self, Field, Outcome};
use dictation_linux::pill::{self, Pill as PillWin, PillEvent, View};
use dictation_linux::sys;
use dictation_linux::x11::X;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::os::fd::{AsRawFd, RawFd};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub const MAX_SECONDS: u32 = 600;

fn env(k: &str) -> Option<String> {
    dictation_core::env::var(k).ok().filter(|v| !v.is_empty())
}
const START_DELAY: Duration = Duration::from_millis(250);
const INFO_EVERY: Duration = Duration::from_secs(30 * 60);
const INFO_RETRY: Duration = Duration::from_secs(60);
pub fn settings() -> dictation::Settings {
    dictation::Settings { max_seconds: MAX_SECONDS, min_seconds: 0.6, tell_too_short: true, polish: true, polish_fallback_raw: false, concurrent: false, error_shown: Duration::from_secs(10), done_shown: Some(Duration::from_millis(2500)), ..Default::default() }
}

enum Msg {
    Input(Input),
    TranscribeFailed(Job, Error),
    InfoOk(Info, bool),
    InfoFailed(String),
}

#[derive(Debug, Clone, PartialEq)]
enum Timer {
    BeginMic,
    Tick,
    Anim,
    Hide,
    Info,
    Tooltip,
    Quit,
    Redo(String),
    Rescan,
    /// The rename field saves itself after this long without a key (one shot, re-armed per key).
    RenameIdle,
}

const RENAME_IDLE: Duration = Duration::from_secs(30);

struct JobFile {
    path: Option<PathBuf>,
    template: String,
    raw: Option<String>,
    keep_on_fail: bool,
    polish: bool,
    /// Closes the job's transcription or polish request when it is cancelled (dictation-core's `abort`, item 473).
    abort: Abort,
    /// Cancelled: its deletion is no success, so an older failed clip stays for a resend.
    cancelled: bool,
}

pub struct Resident {
    p: Paths,
    cfg: Client,
    kind: EngineKind,
    backend: Backend,
    x: Option<X>,
    fonts: Fonts,
    pill: Option<PillWin>,
    /// Screen readers (item 912): the pill and its menu over AT-SPI. With X only; connected to the accessibility bus
    /// only while a screen reader is on (until then one session-bus connection that listens, and nothing is built).
    a11y: Option<dictation_linux::atspi::Bridge>,
    d: Dictation,
    templates: Vec<Template>,
    default_template: String,
    template: String,
    api: Option<i64>,
    refused: bool,
    state: &'static str,
    message: String,
    mode: &'static str,
    rec: Option<Recording>,
    rec_input: String,
    rec_started: Option<Instant>,
    stopped: Option<PathBuf>,
    submit_meta: Option<(bool, String)>,
    jobs: HashMap<Job, JobFile>,
    errors: HashMap<Job, Error>,
    redo: Option<(String, String)>,
    last: Value,
    reader: KeyReader,
    /// The device profiles (item 474; dictation-core `devices`) and the buttons of the enabled ones' devices, read
    /// from the settings folder at the start and on every change there.
    profiles: Vec<dictation_core::devices::Profile>,
    buttons: Vec<dictation_core::devices::Buttons>,
    hotplug: Option<Hotplug>,
    taps: Taps,
    listener: std::os::unix::net::UnixListener,
    timers: Vec<(Instant, Timer)>,
    tx: mpsc::Sender<Msg>,
    rx: mpsc::Receiver<Msg>,
    wake: RawFd,
    sig: RawFd,
    quit: bool,
    /// The settings folder was changed from the menu: `cmd_pill` starts the pill again once it has quit.
    pub restart: bool,
    phase: u32,
    quiet: bool,
    rec_opts: audio::Options,
    view: Option<View>,
    /// Whether the last failed transcription's clip was kept (it decides the pill's words).
    kept_clip_last: bool,
    /// GNOME on Wayland: the Shell extension's service (hotkey in, paste out), else None.
    gnome: Option<dictation_linux::portal::Service>,
    gnome_rx: Option<mpsc::Receiver<dictation_linux::portal::Request>>,
    /// Alt + 1-9 / 0 / ← → are grabbed on the root window (X11, only while recording).
    style_grab: bool,
    /// The idle style keys held (Ctrl+Alt+digit, X11; 2026-11-29).
    idle_keys: Vec<u8>,
    /// The display name in force (2026-11-29).
    name: String,
    /// The rename field, while the name is being edited.
    editing: Option<Field>,
    /// `[pill] placement` (item 184) as this desktop can do it.
    placement: dictation_core::placement::Resolved,
    /// A wrong `[pill] placement`, logged at the start.
    placement_problem: Option<String>,
    /// `[pill] placement = "tray"` on X11: the StatusNotifierItem, its clicks, and whether a
    /// watcher shows it now (while none does, the idle strip stays on screen).
    tray: Option<dictation_linux::sni::Item>,
    tray_rx: Option<mpsc::Receiver<dictation_linux::sni::Event>>,
    tray_host: bool,
    /// The key-term panel's helper while it is open (item 572): its input, its pid and a pidfd that
    /// becomes readable when it exits (polled; no thread). Nothing of it is held once it is reaped.
    panel: Option<PanelChild>,
}

/// The key-term panel's helper process (`<seat> --keyterms-panel`, dictation-linux `keyterm_panel_window`).
struct PanelChild {
    child: std::process::Child,
    stdin: Option<std::process::ChildStdin>,
    /// Ends when the helper's window and grabs are gone (item 644).
    stdout: Option<std::process::ChildStdout>,
    /// Readable once the helper has exited; -1 where the kernel has no pidfd_open (before 5.3, or an emulator such
    /// as Rosetta): then the pill looks every 250 ms while the helper is there (`wait`).
    pidfd: RawFd,
    /// The pill's place and size the panel was last told.
    frame: (i32, i32, i32, i32),
    /// `close` was sent.
    closing: bool,
}

/// How the resident meets the desktop.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Desktop {
    /// X11 (an XFCE seat): the pill, the clipboard and the paste are ours.
    X11,
    /// No desktop at all (tests): nothing is shown or pasted.
    Headless,
    /// GNOME on Wayland: the Shell extension draws and pastes; the portal may give the hotkey.
    Gnome { portal_keys: bool },
}

/// What the exit's "clipboard at exit:" line says: the hand-over's own words, else why there was
/// nothing to hand over. `None` = no X connection; `Some(None)` = the pill held no clipboard.
fn exit_clipboard(handed: Option<Option<String>>) -> String {
    match handed {
        Some(Some(said)) => said,
        Some(None) => "none held, nothing to hand over (no dictation since the pill started, or another app took the clipboard since)".into(),
        None => "no X connection, nothing to hand over".into(),
    }
}

fn eventfd() -> RawFd {
    unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) }
}

fn signalfd() -> RawFd {
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for s in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::sigaddset(&mut set, s);
        }
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        libc::signalfd(-1, &set, libc::SFD_NONBLOCK | libc::SFD_CLOEXEC)
    }
}

fn drain(fd: RawFd) {
    let mut b = [0u8; 128];
    while unsafe { libc::read(fd, b.as_mut_ptr().cast(), b.len()) } > 0 {}
}

fn wake_now(fd: RawFd) {
    let one: u64 = 1;
    unsafe { libc::write(fd, (&one as *const u64).cast(), 8) };
}

/// A worker's answer: queued, and the main loop woken.
fn post(tx: &mpsc::Sender<Msg>, wake: RawFd, m: Msg) {
    let _ = tx.send(m);
    let one: u64 = 1;
    unsafe { libc::write(wake, (&one as *const u64).cast(), 8) };
}

/// What this desktop can do with `[pill] placement` (item 184): X11 in front or behind (EWMH's
/// below state); GNOME on Wayland never lets an app put itself behind (the extension's top-bar label).
fn placement_caps(desktop: Desktop) -> dictation_core::placement::Caps {
    use dictation_core::placement::{why, Caps};
    match desktop {
        // The extension's indicator in the top bar is GNOME's tray (it stays there between dictations).
        Desktop::Gnome { .. } => Caps { behind: Err(why::GNOME_BEHIND.into()), tray: Ok(()) },
        // The tray needs a StatusNotifierWatcher on the session bus: Resident::new looks, only when asked.
        Desktop::X11 => Caps { behind: Ok(()), tray: Err(why::NO_TRAY_HOST.into()) },
        Desktop::Headless => Caps::front_only("there is no desktop"),
    }
}

/// What the tray item shows for a state (dictation-core's five).
fn tray_status(state: &str) -> dictation_core::tray::Status {
    use dictation_core::tray::Status;
    match state {
        "recording" => Status::Recording,
        "transcribing" | "polishing" => Status::Busy,
        "done" => Status::Done,
        "failed" | "refused" => Status::Failed,
        _ => Status::Idle,
    }
}

/// Where the pill goes at the start: the spot it was dragged to (dictation-core `pill_spot`, one
/// schema on every system since item 184), else an older seat's centre x and top, else the default.
fn spot_anchor(st: &serde_json::Map<String, Value>) -> dictation_linux::pill::Anchor {
    use dictation_linux::pill::Anchor;
    if let Some(s) = dictation_core::pill_spot::read(st) {
        return Anchor::Spot(s.x.round() as i32, s.top.round() as i32);
    }
    let n = |k: &str| st.get(k).and_then(Value::as_i64).map(|v| v as i32);
    match (n("pill_cx"), n("pill_top")) {
        (Some(c), Some(t)) => Anchor::LegacyCentre(c, t),
        _ => Anchor::Default,
    }
}

impl Resident {
    pub fn new(p: Paths, desktop: Desktop, listener: std::os::unix::net::UnixListener) -> Result<Resident, String> {
        // Block the exit signals before any thread exists (the D-Bus service, workers), so they reach the
        // signalfd and the clean shutdown, never another thread's default action.
        let sig = signalfd();
        let cfg = Client::load(&p);
        let kind = EngineKind::choose(&cfg, &p);
        let backend = Backend::named(&cfg.audio).unwrap_or_else(|e| {
            log(&format!("audio: {e}; using pw-record"));
            Backend::PwRecord
        });
        let st = paths::load_state(&p);
        let templates: Vec<Template> = st.get("templates").map(|t| Info::parse(&json!({"templates": t})).templates).unwrap_or_default();
        let s = |k: &str, d: &str| st.get(k).and_then(Value::as_str).filter(|v| !v.is_empty()).unwrap_or(d).to_string();
        let x = if desktop == Desktop::X11 { Some(X::connect()?) } else { None };
        let fonts = Fonts::load();
        let name = load_name(&p);
        let asked = dictation_core::layers::FolderConfig::load_for(&p.inkwire_conf, paths::KNOWN, &paths::computer()).map(|c| dictation_core::placement::from_extra(&c.extra)).unwrap_or(Ok(None));
        let wants = asked.clone().ok().flatten();
        let mut caps = placement_caps(desktop);
        // The tray on X11: only with a watcher on the session bus (the panel's tray); that
        // connection becomes the item's.
        let mut tray_conn = None;
        if desktop == Desktop::X11 && wants == Some(dictation_core::placement::Placement::Tray) {
            caps.tray = match dictation_linux::dbus::Conn::session() {
                Ok(mut c) => {
                    if dictation_linux::sni::watcher_present(&mut c) {
                        tray_conn = Some(c);
                        Ok(())
                    } else {
                        Err(dictation_core::placement::why::NO_TRAY_HOST.into())
                    }
                }
                Err(e) => Err(format!("no session bus for the tray ({e})")),
            };
        }
        let mut placement = dictation_core::placement::resolve(wants, &caps);
        let placement_problem = asked.err();
        let pill = match &x {
            Some(x) => Some(PillWin::new(x, spot_anchor(&st), placement.effective == dictation_core::placement::Placement::Behind)?),
            None => None,
        };
        let (tray_tx, tray_rx) = mpsc::channel();
        let wake = eventfd();
        let tray = match tray_conn.filter(|_| placement.effective == dictation_core::placement::Placement::Tray) {
            Some(c) => {
                let look = dictation_linux::sni::Look { name: name.clone(), status: dictation_core::tray::Status::Idle, words: words::tray("idle", "") };
                match dictation_linux::sni::Item::start(c, dictation_core::brand::identity::NAME, look, tray_tx, move || wake_now(wake)) {
                    Ok(i) => Some(i),
                    Err(e) => {
                        // The watcher was there a moment ago: say why, and stay in front.
                        caps.tray = Err(format!("the tray item could not start ({e})"));
                        placement = dictation_core::placement::resolve(wants, &caps);
                        None
                    }
                }
            }
            None => None,
        };
        let last = std::fs::read(&p.last_json).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(json!({}));
        let (tx, rx) = mpsc::channel();
        let (gnome, gnome_rx) = match desktop {
            Desktop::Gnome { portal_keys } => {
                let (gtx, grx) = mpsc::channel();
                let wake_fd = wake;
                let svc = dictation_linux::portal::Service::start_placed(dictation_linux::dbus::Conn::session()?, placement.effective.name(), gtx.clone(), move || wake_now(wake_fd))?;
                if portal_keys {
                    // The hotkey from the desktop portal instead of the extension (no Shell code).
                    let conn = dictation_linux::dbus::Conn::session()?;
                    // The polish styles (2026-11-29): the portal binds once per session, so these two
                    // act at any time (between dictations they choose the next one's style).
                    let keys = [
                        ("dictate", "Start a dictation, or end it polished", "SHIFT+LOGO+F23"),
                        ("dictate-raw", "End a dictation as spoken", "LOGO+ALT+r"),
                        ("style-next", "Next polish style", "LOGO+ALT+Right"),
                        ("style-prev", "Previous polish style", "LOGO+ALT+Left"),
                    ];
                    dictation_linux::portal::global_shortcuts(conn, &keys, move |s| {
                        if let dictation_linux::portal::Shortcut::Activated(id) = s {
                            let side = match id.as_str() {
                                "dictate-raw" => "raw",
                                "style-next" | "style-prev" => id.as_str(),
                                _ => "polished",
                            };
                            let _ = gtx.send(dictation_linux::portal::Request::Tap(side.into()));
                            wake_now(wake_fd);
                        }
                    })?;
                }
                (Some(svc), Some(grx))
            }
            _ => (None, None),
        };
        let quiet = super::paths::seat_env("QUIET").as_deref() == Some("1") || super::paths::seat_env("NO_SOUND").as_deref() == Some("1");
        let rec_opts = audio::Options { target: super::paths::seat_env("TARGET"), capture_sink: super::paths::seat_env("CAPTURE_SINK").as_deref() == Some("1") };
        Ok(Resident {
            reader: KeyReader::new(cfg.ignore_devices.clone()),
            profiles: Vec::new(),
            buttons: Vec::new(),
            // On GNOME only the display name's folder is watched: no keyboard is read (rescan), so a
            // keyboard plugged in or out must not wake the daemon either.
            // No /dev/input yet (a machine with no input device: the scratch machine after a restart, 2026-12-15) still
            // gets the settings watch, so a rename from the command line shows at once.
            hotplug: if matches!(desktop, Desktop::Gnome { .. }) {
                Hotplug::config_only()
            } else {
                Hotplug::new().or_else(|e| {
                    log(&format!("no hot-plug watch on /dev/input: {e}; the settings folder is still watched"));
                    Hotplug::config_only()
                })
            }
            .map_err(|e| log(&format!("no settings watch: {e}")))
            .ok()
            .map(|mut h| {
                // The display name's folder on the same watch; made if missing, so a rename from
                // the command line shows at once.
                let _ = std::fs::create_dir_all(&p.inkwire_conf);
                if let Err(e) = h.watch_config(&p.inkwire_conf, dictation_core::display_name::FILE_NAME) {
                    log(&format!("no watch on {}: {e}; a rename made elsewhere shows after a restart", p.inkwire_conf.display()));
                }
                h
            }),
            cfg,
            kind,
            backend,
            a11y: pill.as_ref().map(|_| dictation_linux::atspi::Bridge::new(dictation_core::brand::DISPLAY_NAME, log)),
            x,
            fonts,
            pill,
            d: Dictation::new(settings()),
            templates,
            default_template: s("default_template", "structured"),
            template: s("template", "structured"),
            api: None,
            refused: false,
            state: "idle",
            message: String::new(),
            mode: "polished",
            rec: None,
            rec_input: String::new(),
            rec_started: None,
            stopped: None,
            submit_meta: None,
            jobs: HashMap::new(),
            errors: HashMap::new(),
            redo: None,
            last,
            taps: Default::default(),
            listener,
            timers: Vec::new(),
            tx,
            rx,
            wake,
            sig,
            quit: false,
            restart: false,
            phase: 0,
            quiet,
            rec_opts,
            view: None,
            kept_clip_last: false,
            gnome,
            gnome_rx,
            style_grab: false,
            idle_keys: Vec::new(),
            name,
            editing: None,
            placement,
            placement_problem,
            tray_host: tray.is_some(),
            panel: None,
            tray_rx: tray.as_ref().map(|_| tray_rx),
            tray,
            p,
        })
    }

    // ── Timers ────────────────────────────────────────────────────────────────────────

    fn set_timer(&mut self, t: Timer, after: Duration) {
        self.timers.retain(|(_, x)| *x != t);
        self.timers.push((Instant::now() + after, t));
    }

    fn cancel_timer(&mut self, t: &Timer) {
        self.timers.retain(|(_, x)| x != t);
    }

    fn has_timer(&self, t: &Timer) -> bool {
        self.timers.iter().any(|(_, x)| x == t)
    }

    fn fire(&mut self, t: Timer) {
        match t {
            Timer::BeginMic => self.begin_mic(),
            Timer::Tick => self.tick(),
            Timer::Anim => self.animate(),
            Timer::Hide => self.feed(Input::HideTimer),
            Timer::Info => self.fetch_info(false),
            Timer::Tooltip => {
                if let (Some(x), Some(pl)) = (self.x.as_mut(), self.pill.as_mut()) {
                    pl.show_tooltip(x, &mut self.fonts);
                }
            }
            Timer::Quit => self.quit = true,
            Timer::Redo(t) => self.redo_now(&t),
            Timer::Rescan => self.rescan(),
            Timer::RenameIdle => self.end_rename(true, "30 s without a key"),
        }
    }

    // ── Start and the loop ────────────────────────────────────────────────────────────

    pub fn run(&mut self) -> i32 {
        self.load_devices();
        self.rescan();
        if self.cfg.idle_style_keys && self.kind != EngineKind::ChatGpt {
            if let Some(x) = &self.x {
                self.idle_keys = x.grab_idle_style_keys();
                log(&format!("idle style keys Ctrl+Alt+digit: {} of 10 held {:?}", self.idle_keys.len(), self.idle_keys));
            }
        }
        let tooltip = self.tooltip();
        let idle = self.idle_view();
        if let (Some(x), Some(pl)) = (self.x.as_mut(), self.pill.as_mut()) {
            pl.tooltip_text = tooltip;
            pl.name_tip = words::RENAME_HINT.into();
            pl.chip_tip = words::CHIP_HINT.into();
            pl.terms_tip = words::TERMS_HINT.into();
            pl.set_title(x, &self.name);
            pl.show(x, &mut self.fonts, idle);
        }
        self.sync_shown();
        if self.kind == EngineKind::Endpoint {
            self.fetch_info(true);
        }
        log(&match &self.placement_problem {
            Some(e) => format!("{} ({e}; front applies)", self.placement.line()),
            None => self.placement.line(),
        });
        log(&format!(
            "pill {} started (Rust, {}); engine {:?}, audio {:?}; keys polished={} raw={}; keyboards={:?}; fonts {:?}; {}",
            crate::VERSION,
            if self.x.is_some() { "X11" } else { "headless" },
            self.kind,
            self.backend,
            self.cfg.polished_key,
            self.cfg.raw_key,
            self.reader.names(),
            self.fonts.names.first(),
            sys::self_counters()
        ));
        while !self.quit {
            if let Err(e) = self.drain_x() {
                log(&format!("X connection lost: {e}; exiting"));
                return 70;
            }
            let now = Instant::now();
            let due: Vec<Timer> = self.timers.iter().filter(|(t, _)| *t <= now).map(|(_, t)| t.clone()).collect();
            if !due.is_empty() {
                self.timers.retain(|(t, _)| *t > now);
                for t in due {
                    self.fire(t);
                }
                continue;
            }
            self.wait();
        }
        self.shutdown();
        0
    }

    fn drain_x(&mut self) -> Result<(), String> {
        loop {
            let Some(x) = self.x.as_mut() else { return Ok(()) };
            let Some(ev) = x.next_event()? else { break };
            if x.handle_selection(&ev) {
                continue;
            }
            self.on_x(ev);
        }
        if let Some(x) = &self.x {
            x.flush()?;
        }
        Ok(())
    }

    fn wait(&mut self) {
        let mut base: Vec<RawFd> = Vec::new();
        if let Some(x) = &self.x {
            base.push(x.fd());
        }
        base.extend([self.listener.as_raw_fd(), self.wake, self.sig]);
        if let Some(h) = &self.hotplug {
            base.push(h.fd);
        }
        // The panel's helper: its pidfd wakes the loop when it exits; without one (no pidfd_open: an old kernel, or
        // an emulator), it is looked for every 250 ms while it is there, and never once it is gone.
        self.reap_panel();
        let panel_fd = self.panel.as_ref().map(|c| c.pidfd).filter(|fd| *fd >= 0);
        let panel_poll = self.panel.as_ref().is_some_and(|c| c.pidfd < 0);
        base.extend(panel_fd);
        let a11y_fds: Vec<RawFd> = self.a11y.as_ref().map(|b| b.fds()).unwrap_or_default();
        base.extend(&a11y_fds);
        if self.a11y.as_ref().is_some_and(|b| b.pending()) {
            self.a11y_requests();
        }
        let first_key = base.len();
        base.extend(self.reader.fds());
        let mut fds: Vec<libc::pollfd> = base.into_iter().map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }).collect();
        let mut timeout = self.timers.iter().map(|(t, _)| t.saturating_duration_since(Instant::now())).min().map(|d| d.as_millis().min(i32::MAX as u128) as i32 + 1).unwrap_or(-1);
        if panel_poll && !(0..=250).contains(&timeout) {
            timeout = 250;
        }
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, timeout) };
        if n <= 0 {
            return;
        }
        for (i, f) in fds.iter().enumerate() {
            if f.revents == 0 {
                continue;
            }
            if f.fd == self.sig {
                drain(self.sig);
                log("signal: exiting");
                self.quit = true;
            } else if f.fd == self.wake {
                drain(self.wake);
                while let Ok(m) = self.rx.try_recv() {
                    self.on_msg(m);
                }
                let gnome: Vec<_> = self.gnome_rx.as_ref().map(|r| r.try_iter().collect()).unwrap_or_default();
                for r in gnome {
                    self.on_gnome(r);
                }
                let tray: Vec<_> = self.tray_rx.as_ref().map(|r| r.try_iter().collect()).unwrap_or_default();
                for e in tray {
                    self.on_tray(e);
                }
            } else if f.fd == self.listener.as_raw_fd() {
                while let Ok((s, _)) = self.listener.accept() {
                    if let Some(line) = control::read_request(&s) {
                        let r = self.command(&line);
                        control::reply(&s, &r);
                    }
                }
            } else if Some(f.fd) == panel_fd {
                self.reap_panel();
            } else if a11y_fds.contains(&f.fd) {
                self.a11y_requests();
            } else if self.hotplug.as_ref().is_some_and(|h| h.fd == f.fd) {
                let ch = self.hotplug.as_ref().unwrap().drain();
                if ch.input && self.gnome.is_none() {
                    // udev sets the node's group just after it appears: look again shortly.
                    self.set_timer(Timer::Rescan, Duration::from_millis(300));
                }
                if ch.config {
                    self.reload_name();
                }
                if ch.settings && self.load_devices() && self.gnome.is_none() {
                    self.set_timer(Timer::Rescan, Duration::from_millis(300));
                }
            } else if i >= first_key {
                self.on_keys(f.fd);
            }
        }
    }

    fn shutdown(&mut self) {
        log("pill exiting");
        // The panel sees its input end too, and closes after a commit in flight.
        self.close_panel("the pill exits");
        if let Some(r) = self.rec.take() {
            let path = r.path.clone();
            let _ = r.stop();
            let _ = std::fs::remove_file(path);
        }
        self.reader.close_all();
        // The person's clipboard is ours when their last action was a dictation (we put their
        // text back by owning it); X drops it with us unless the clipboard manager keeps it.
        // One line at every exit, so a missing line means the exit never got here (ALE,
        // 2026-11-30: six 6.4.0 exits, none after a dictation, logged nothing and read as lost).
        log(&format!("clipboard at exit: {}", exit_clipboard(self.x.as_mut().map(|x| x.hand_over_clipboard()))));
        let _ = std::fs::remove_file(&self.p.socket);
    }

    // ── Keys ──────────────────────────────────────────────────────────────────────────

    fn rescan(&mut self) {
        // On GNOME the Shell extension (or the portal) owns the hotkey: the daemon opens no keyboard. Reading
        // /dev/input there would make a double Alt tap start a dictation behind the extension's back for anyone
        // in the `input` group, and it did in the GNOME test machine (2026-11-30): OrbStack machines share one
        // kernel, so another machine's uinput test keyboard appeared as event0 and its Alt double taps
        // started recordings here.
        if self.gnome.is_some() {
            return;
        }
        let (added, removed) = self.reader.rescan();
        for p in &removed {
            log(&format!("keyboard gone: {p}"));
        }
        if !removed.is_empty() {
            self.taps = Default::default();
        }
        for (p, n) in &added {
            log(&format!("keyboard: {p} {n}"));
        }
    }

    fn on_keys(&mut self, fd: RawFd) {
        let profile = self.reader.profile_of(fd);
        let Some(evs) = self.reader.read(fd) else {
            if let Some((v, p)) = profile {
                log(&format!("device profile's device 0x{v:04X}:0x{p:04X} gone"));
            } else {
                self.taps = Default::default();
            }
            return;
        };
        if let Some(id) = profile {
            // A device profile's device (item 474): its remapped key runs the profile's action, never the double tap.
            let mut actions = Vec::new();
            if let Some(b) = self.buttons.iter_mut().find(|b| b.device() == id) {
                actions.extend(evs.iter().filter_map(|ev| b.linux_key(ev.code, ev.value)));
            }
            for a in actions {
                log(&format!("device 0x{:04X}:0x{:04X}: press -> {}", id.0, id.1, a.name()));
                self.act(a, "polished");
            }
            return;
        }
        let keys = Keys::These { polished: self.cfg.polished_key, raw: self.cfg.raw_key };
        for ev in evs {
            if ev.value == taps::PRESS && [self.cfg.polished_key, self.cfg.raw_key].contains(&ev.code) && self.taps.has_held() {
                let down = self.reader.pressed();
                self.taps.forget_released(|k| down.contains(&k));
            }
            if let Some(k) = self.taps.event(keys, ev.t, ev.code, ev.value) {
                let side = if k == self.cfg.polished_key { "polished" } else { "raw" };
                log(&format!("double tap {} -> {side}", key_name(k)));
                self.act(Action::Toggle, side);
            }
        }
    }

    /// Reads the device profiles from the settings folder (a problem keeps the ones in force) and the devices the
    /// reader opens for them. True when that set of devices changed (the caller rescans).
    fn load_devices(&mut self) -> bool {
        use dictation_core::{devices, layers};
        let r = super::engine::resolved(&self.p, layers::Kind::Devices);
        let parsed = layers::load(&r).map_err(|p| p.to_string()).and_then(|m| devices::parse(&m.text).map_err(|e| layers::parser_problem(&m, &e).to_string()));
        let profiles = match parsed {
            Ok(p) => p,
            Err(e) => {
                log(&format!("device profiles: {e} -- keeping the ones in force"));
                return false;
            }
        };
        let wanted = devices::wanted(&profiles);
        self.buttons = wanted.iter().filter_map(|(v, p)| devices::Buttons::for_device(&profiles, *v, *p)).collect();
        let changed = wanted != self.reader.wanted;
        if changed || self.profiles != profiles {
            let on: Vec<String> = profiles.iter().filter(|p| p.enabled).map(|p| format!("{} ({} -> {})", p.id, p.linux_key.map(|k| k.name()).unwrap_or("no linux_key"), p.action.name())).collect();
            log(&format!("device profiles: {}", if on.is_empty() { "none enabled: no device opened".to_string() } else { on.join(", ") }));
        }
        // GNOME binds a device profile's spare key only while an enabled profile uses it (none by default).
        let mut keys: Vec<String> = profiles.iter().filter(|p| p.enabled).filter_map(|p| p.linux_key).map(|k| k.name().to_string()).collect();
        keys.sort();
        keys.dedup();
        if let Some(g) = &self.gnome {
            if g.set_device_keys(&keys) {
                log(&format!("device keys for GNOME: {}", if keys.is_empty() { "none".to_string() } else { keys.join(", ") }));
            }
        }
        self.profiles = profiles;
        self.reader.wanted = wanted;
        changed
    }

    /// A device profile's spare key from GNOME (the Shell extension's keybinding of its keysym, `device:<key>`): the
    /// enabled profile that remaps to it runs its action. The hwdb file makes the key on that device only.
    fn on_device_key(&mut self, key: &str) {
        let hit = self.profiles.iter().find(|p| p.enabled && p.linux_key.is_some_and(|k| k.name() == key)).map(|p| (p.id.clone(), p.action));
        match hit {
            Some((id, a)) => {
                log(&format!("device key {key} from GNOME ({id}) -> {}", a.name()));
                self.act(a, "polished");
            }
            None => log(&format!("device key {key} from GNOME: no enabled device profile uses it")),
        }
    }

    /// A named action (dictation-core's `actions`) from any trigger: the Alt double tap, the
    /// pill's menu, the control socket's verbs, the GNOME extension's D-Bus calls. A new
    /// dictation starts only once the last one is delivered (this seat's rule); `side` says how
    /// a stop ends. The control socket's answer: "ok", or "busy" for a refused `start`.
    fn act(&mut self, action: Action, side: &str) -> &'static str {
        let free = matches!(self.state, "idle" | "done" | "failed") && !self.refused;
        match action.step(self.state == "recording", free) {
            Step::Begin | Step::End => self.tap(side),
            Step::Cancel => self.cancel(),
            Step::Busy => return "busy",
            Step::Nothing => {}
        }
        "ok"
    }

    fn tap(&mut self, side: &str) {
        // A dictation's double tap (or Win+V, or the socket) while the name is being typed: the
        // edit is cancelled and the tap does what it always does.
        if self.editing.is_some() {
            self.end_rename(false, "a dictation key");
        }
        if self.refused {
            return;
        }
        let finish = if side == "raw" || self.kind == EngineKind::ChatGpt { Finish::Raw } else { Finish::Polished };
        if self.state == "recording" {
            self.mode = if finish == Finish::Raw { "raw" } else { "polished" };
        }
        if self.d.is_recording() || !self.d.busy() {
            self.feed(Input::Tap(finish));
        }
    }

    // ── The lifecycle ─────────────────────────────────────────────────────────────────

    fn feed(&mut self, first: Input) {
        let mut q = std::collections::VecDeque::from([first]);
        while let Some(i) = q.pop_front() {
            for e in self.d.handle(i, Instant::now()) {
                if let Some(next) = self.carry_out(e) {
                    q.push_back(next);
                }
            }
        }
    }

    fn new_wav(&self, prefix: &str) -> PathBuf {
        let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
        self.p.run.join(format!("{prefix}-{ms}.wav"))
    }

    fn begin_mic(&mut self) {
        if self.state != "recording" {
            return;
        }
        let path = self.new_wav("rec");
        let r = match Recording::start(self.backend, &path, &self.rec_opts) {
            Ok(r) => {
                log(&format!("recording from {} ({:?})", self.rec_input, self.backend));
                self.rec = Some(r);
                self.rec_started = Some(Instant::now());
                Input::MicStarted
            }
            Err(e) => {
                log(&format!("microphone: {e}"));
                Input::MicFailed(e)
            }
        };
        self.feed(r);
    }

    fn tick(&mut self) {
        if let Some(r) = self.rec.as_mut() {
            if !r.alive() {
                log(&format!("pw-record died: {}", r.error().unwrap_or_default()));
                self.feed(Input::Press); // stop: the recorder answers with what it has, or fails
                return;
            }
        }
        self.feed(Input::Tick);
        if self.state == "recording" {
            self.render_recording();
            self.set_timer(Timer::Tick, Duration::from_millis(100));
        }
    }

    fn animate(&mut self) {
        if !matches!(self.state, "transcribing" | "polishing" | "recording") {
            return;
        }
        self.phase += 1;
        if self.state == "recording" {
            self.render_recording();
        } else {
            self.render_busy();
        }
        self.set_timer(Timer::Anim, Duration::from_millis(120));
    }

    fn carry_out(&mut self, e: Effect) -> Option<Input> {
        match e {
            Effect::StartMic => {
                // The start sound first, then the microphone 250 ms later (kept out of the clip).
                sys::sound("message", self.quiet);
                let name = audio::input_name(self.rec_opts.target.as_deref());
                self.rec_input = if name.is_empty() { words::DEFAULT_MIC.into() } else { name };
                self.set_timer(Timer::BeginMic, START_DELAY);
            }
            Effect::StopMic => {
                let r = self.rec.take()?;
                return Some(match r.stop() {
                    Ok((path, seconds)) => {
                        log(&format!("stopped after {seconds:.1}s audio, mode={}", self.mode));
                        self.stopped = Some(path);
                        Input::RecordingStopped { seconds }
                    }
                    Err(e) => Input::RecordingFailed(e),
                });
            }
            Effect::DiscardRecording => {
                self.cancel_timer(&Timer::BeginMic);
                if let Some(r) = self.rec.take() {
                    if let Ok((p, _)) = r.stop() {
                        let _ = std::fs::remove_file(p);
                    }
                }
                if let Some(p) = self.stopped.take() {
                    if p != self.p.failed_wav {
                        let _ = std::fs::remove_file(p);
                    }
                }
                self.submit_meta = None;
            }
            Effect::RefuseSubmitted => {
                // The handed-in file: a copy for --file is deleted, the kept clip stays.
                if let Some(p) = self.stopped.take() {
                    if p != self.p.failed_wav {
                        let _ = std::fs::remove_file(p);
                    }
                }
                self.submit_meta = None;
            }
            Effect::NewJob(job) => {
                let (keep, template) = self.submit_meta.take().unwrap_or((true, self.template.clone()));
                let path = self.stopped.take();
                self.jobs.insert(job, JobFile { path, template, raw: None, keep_on_fail: keep, polish: true, abort: Abort::new(), cancelled: false });
            }
            Effect::Transcribe(job) => {
                let path = self.jobs.get(&job)?.path.clone()?;
                let abort = self.jobs.get(&job)?.abort.clone();
                let (p, kind, lang, tx, wake) = (Paths::resolve(), self.kind, self.cfg.language.clone(), self.tx.clone(), self.wake);
                std::thread::spawn(move || {
                    let (r, dt) = abort.run(|| transcribe(&p, kind, &lang, &path));
                    match r {
                        Ok(text) => {
                            log(&format!("transcribe: {dt:.2}s, {} chars", text.chars().count()));
                            post(&tx, wake, Msg::Input(Input::Transcribed { job, result: Ok(text) }));
                        }
                        Err(e) => {
                            log(&format!("transcribe failed after {dt:.2}s ({:?}, {:?}): {}", e.kind, e.cause, e.message));
                            post(&tx, wake, Msg::TranscribeFailed(job, e));
                        }
                    }
                });
            }
            Effect::Polish { job, text } => {
                let template = match self.redo.take() {
                    Some((t, _)) => {
                        self.jobs.insert(job, JobFile { path: None, template: t.clone(), raw: Some(text.clone()), keep_on_fail: false, polish: true, abort: Abort::new(), cancelled: false });
                        t
                    }
                    None => {
                        let j = self.jobs.get_mut(&job)?;
                        j.raw = Some(text.clone());
                        j.template.clone()
                    }
                };
                self.save_last(&text, "raw", &text);
                if template == RAW_ID {
                    // The polish style 原话 was current when the recording stopped: as spoken.
                    log("polish style raw: typing the transcript as spoken");
                    self.mode = "raw";
                    return Some(Input::Polished { job, result: Ok(text) });
                }
                self.mode = "polished";
                let abort = self.jobs.get(&job).map(|j| j.abort.clone()).unwrap_or_default();
                let (p, lang, tx, wake) = (Paths::resolve(), self.cfg.language.clone(), self.tx.clone(), self.wake);
                std::thread::spawn(move || {
                    let t0 = Instant::now();
                    let r = abort.run(|| with_endpoint(&p, &lang, |ep| ep.polish(&text, &template)));
                    log(&format!("polish template={template}: {:.2}s{}", t0.elapsed().as_secs_f32(), if r.is_ok() { "" } else { " (failed)" }));
                    let result = r.map_err(|e| PolishFailure { raw: text, reason: words::api_reason(&e).0 });
                    post(&tx, wake, Msg::Input(Input::Polished { job, result }));
                });
            }
            Effect::Deliver { job, text } => {
                let (raw, template) = match self.redo.take() {
                    Some((t, raw)) => {
                        self.jobs.insert(job, JobFile { path: None, template: t.clone(), raw: Some(raw.clone()), keep_on_fail: false, polish: false, abort: Abort::new(), cancelled: false });
                        (raw, t)
                    }
                    None => {
                        let j = self.jobs.get_mut(&job)?;
                        let raw = j.raw.clone().unwrap_or_else(|| text.clone());
                        let t = if j.raw.is_some() { j.template.clone() } else { "raw".to_string() };
                        j.polish = j.raw.is_some();
                        (raw, t)
                    }
                };
                if self.gnome.is_some() {
                    // The extension pastes and answers Delivered; the transcript is saved now.
                    self.save_last(&raw, &template, &text);
                    if let Err(e) = self.gnome.as_ref().unwrap().deliver(job, &text) {
                        return Some(Input::Delivered { job, result: Err(e) });
                    }
                    return None;
                }
                let result = self.deliver(&text);
                if result.is_ok() {
                    self.save_last(&raw, &template, &text);
                }
                return Some(Input::Delivered { job, result });
            }
            Effect::Abort(job) => {
                if let Some(j) = self.jobs.get_mut(&job) {
                    j.cancelled = true;
                    if j.abort.abort() {
                        log(&format!("job {job} cancelled: its request in flight is aborted, nothing will be typed"));
                    }
                }
            }
            Effect::DeleteRecording(job) => {
                if let Some(j) = self.jobs.remove(&job) {
                    if let Some(p) = j.path {
                        let _ = std::fs::remove_file(&p);
                        if self.errors.remove(&job).is_none() && !j.cancelled {
                            // A success clears an older failed clip (the Python rule).
                            let _ = std::fs::remove_file(&self.p.failed_wav);
                            let _ = std::fs::remove_file(&self.p.failed_meta);
                        }
                    }
                }
            }
            Effect::KeepRecording(job) => {
                let err = self.errors.remove(&job);
                if let Some(j) = self.jobs.remove(&job) {
                    let keep = j.keep_on_fail && err.as_ref().map(|e| words::api_reason(e).1).unwrap_or(true);
                    if let Some(p) = j.path {
                        if keep && p.exists() {
                            let _ = std::fs::create_dir_all(&self.p.cache);
                            if p != self.p.failed_wav && std::fs::rename(&p, &self.p.failed_wav).is_err() {
                                let _ = std::fs::copy(&p, &self.p.failed_wav).map(|_| std::fs::remove_file(&p));
                            }
                            let meta = json!({"mode": if j.polish { "polished" } else { "raw" }, "template": j.template});
                            let _ = std::fs::write(&self.p.failed_meta, meta.to_string());
                            log("recording kept for a resend");
                        } else if p != self.p.failed_wav {
                            let _ = std::fs::remove_file(p);
                        }
                    }
                    self.kept_clip_last = keep;
                }
            }
            Effect::Cue(c) => match c {
                Cue::Start => {}
                Cue::Stop => sys::sound("bell", self.quiet),
                Cue::Error => sys::sound("dialog-error", self.quiet),
            },
            Effect::Pill(p) => self.pill_effect(p),
            Effect::StartTicks => self.set_timer(Timer::Tick, Duration::from_millis(100)),
            Effect::StopTicks => self.cancel_timer(&Timer::Tick),
            Effect::HideAfter(d) => self.set_timer(Timer::Hide, d),
            Effect::Log(l) => log(&l),
        }
        None
    }

    fn deliver(&mut self, text: &str) -> Result<(), String> {
        self.panel_gone_before_delivery();
        let Some(x) = self.x.as_mut() else {
            log(&format!("headless: {} chars not pasted", text.chars().count()));
            return Ok(());
        };
        match x.deliver(text) {
            Ok(d) => {
                log(&format!("pasted {} chars into class={} with {}; clipboard restored={}", text.chars().count(), if d.class.is_empty() { "?" } else { &d.class }, d.chord, d.restored));
                Ok(())
            }
            Err(e) => {
                log(&format!("paste failed: {e}"));
                Err(e)
            }
        }
    }

    fn save_last(&mut self, raw: &str, template: &str, text: &str) {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
        self.last = json!({"raw": raw, "template": template, "text": text, "t": t});
        let _ = std::fs::create_dir_all(&self.p.cache);
        let _ = std::fs::write(&self.p.last_json, self.last.to_string());
    }

    fn last_raw(&self) -> Option<String> {
        self.last.get("raw").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string)
    }

    // ── The pill ──────────────────────────────────────────────────────────────────────

    fn show(&mut self, v: View) {
        // The idle strip again while the name is being typed (a style picked, /info refreshed):
        // the field stays.
        if self.editing.is_some() && matches!(v, View::Idle { .. }) {
            self.render_rename();
            return;
        }
        // Anything else taking the pill (a failure from the network, say) ends a rename unsaved.
        if self.editing.is_some() && !matches!(v, View::Rename { .. }) {
            self.editing = None;
            self.cancel_timer(&Timer::RenameIdle);
            if let (Some(x), Some(pl)) = (self.x.as_ref(), self.pill.as_mut()) {
                pl.ungrab(x);
            }
            log("rename: ended by another view, not saved");
        }
        // A dictation's start, its transcribing and polishing, or the rename field close the key-term panel: its grab
        // never meets theirs. While recording a click may open it again (item 644); the end of the speech (Busy)
        // closes it, and a delivery waits until its window and grabs are gone (panel_gone_before_delivery).
        let starts = matches!(v, View::Recording { .. }) && !matches!(self.view, Some(View::Recording { .. }));
        if starts || !matches!(v, View::Idle { .. } | View::Done { .. } | View::Failed { .. } | View::Recording { .. }) {
            self.close_panel(match v {
                View::Recording { .. } => "a dictation starts",
                View::Busy { .. } => "a dictation is transcribed",
                _ => "the rename field opens",
            });
        }
        if let (Some(x), Some(pl)) = (self.x.as_mut(), self.pill.as_mut()) {
            pl.show(x, &mut self.fonts, v.clone());
        }
        self.follow_panel();
        if self.view.as_ref().map(std::mem::discriminant) != Some(std::mem::discriminant(&v)) {
            self.announce_view(&v);
            // A failure's reason, never a transcript (done shows the text).
            let why = if matches!(self.state, "failed" | "refused") { self.message.chars().take(60).collect::<String>() } else { String::new() };
            log(&format!("view: {} {why:?} template={}", self.state, self.template));
        }
        self.view = Some(v);
        self.sync_shown();
        self.sync_a11y();
    }

    /// The pill to the screen-reader bridge, as it is now (hidden: gone). Built only while a screen reader is on, so a
    /// recording's frames cost nothing without one.
    fn sync_a11y(&mut self) {
        let (Some(b), Some(pl)) = (self.a11y.as_mut(), self.pill.as_ref()) else { return };
        if !b.live() {
            return;
        }
        if pl.is_mapped() {
            let t = pl.accessible(&mut self.fonts, &self.name);
            b.set(dictation_linux::pill::A11Y_WIN, t, false);
        } else {
            b.remove(dictation_linux::pill::A11Y_WIN);
        }
    }

    /// What a screen reader hears when the pill's state changes: its own short words, never the dictated text.
    fn announce_view(&mut self, v: &View) {
        let Some(b) = self.a11y.as_mut().filter(|b| b.live()) else { return };
        let was_recording = matches!(self.view, Some(View::Recording { .. }));
        let pill = dictation_linux::pill::A11Y_WIN;
        match v {
            View::Recording { .. } => b.announce(pill, words::A11Y_RECORDING, false),
            View::Busy { label } => {
                if was_recording {
                    b.announce(pill, words::A11Y_STOPPED, false);
                }
                b.announce(pill, label.trim_end_matches([' ', '·']), false);
            }
            View::Done { .. } => b.announce(pill, words::A11Y_DONE, false),
            View::Failed { text } => b.announce(pill, text, true),
            View::Idle { .. } if was_recording => b.announce(pill, words::A11Y_STOPPED, false),
            _ => {}
        }
    }

    /// What a screen reader asked of the pill, done as the matching click would.
    fn a11y_requests(&mut self) {
        let Some(b) = self.a11y.as_mut() else { return };
        let pill = dictation_linux::pill::A11Y_WIN;
        for r in b.pump() {
            match r {
                dictation_linux::atspi::Request::Act { window, key, .. } if window == pill => match key.as_str() {
                    "name" => self.begin_rename(dictation_linux::x11rb::CURRENT_TIME),
                    "chip" | "terms" => {
                        let Some((fx, fy, _, fh)) = self.pill.as_ref().map(|p| p.frame()) else { continue };
                        if key == "chip" {
                            self.menu(fx as i16, (fy + fh) as i16, dictation_linux::x11rb::CURRENT_TIME, true);
                        } else {
                            self.toggle_panel(dictation_linux::x11rb::CURRENT_TIME);
                        }
                    }
                    "save" => self.end_rename(true, "a screen reader's press"),
                    "cancel" => self.end_rename(false, "a screen reader's press"),
                    "cancel-dictation" => {
                        log("the pill's cancel control was pressed through a screen reader");
                        self.act(Action::Cancel, "polished");
                    }
                    _ => {}
                },
                dictation_linux::atspi::Request::SetText { window, key, text, .. } if window == pill && key == "field" => {
                    if self.editing.is_some() {
                        let mut f = name_field::Field::new("");
                        f.insert(&text);
                        self.editing = Some(f);
                        self.set_timer(Timer::RenameIdle, RENAME_IDLE);
                        self.render_rename();
                    }
                }
                _ => {}
            }
        }
        self.sync_a11y();
    }

    /// The pill on screen or not: in the tray (item 184) only while something happens (a
    /// dictation, its result, the rename field), and between dictations only while no watcher
    /// shows the tray item; everywhere else always.
    fn sync_shown(&mut self) {
        let hide = self.tray.is_some() && self.tray_host && matches!(self.view, Some(View::Idle { .. }) | None);
        if hide {
            self.close_panel("the pill hides");
        }
        if let (Some(x), Some(pl)) = (self.x.as_mut(), self.pill.as_mut()) {
            if hide {
                pl.unmap(x);
            } else if !pl.is_mapped() {
                pl.map(x, &mut self.fonts);
            }
        }
    }

    /// The tray item says what the app is doing (nothing without one).
    fn sync_tray(&self) {
        if let Some(t) = &self.tray {
            t.set(dictation_linux::sni::Look { name: self.name.clone(), status: tray_status(self.state), words: words::tray(self.state, &self.message) });
        }
    }

    /// A click on the tray item: the pill's menu at that point. The watcher came or went: the
    /// idle strip stands in for the item while it is gone.
    fn on_tray(&mut self, e: dictation_linux::sni::Event) {
        match e {
            dictation_linux::sni::Event::Menu(x, y) => {
                let clamp = |v: i32| v.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
                self.menu(clamp(x), clamp(y), x11rb_current_time(), false);
            }
            dictation_linux::sni::Event::Host(on) => {
                log(&format!("[tray] {}", if on { "the tray (StatusNotifierWatcher) is back: the item is registered again" } else { "the tray (StatusNotifierWatcher) is gone: the idle strip shows until it is back" }));
                self.tray_host = on;
                self.sync_shown();
            }
        }
    }

    fn set_state(&mut self, state: &'static str, message: String) {
        self.state = state;
        self.message = message;
        // The polish styles' quick keys are grabbed only while recording (X11).
        let rec = state == "recording";
        if rec != self.style_grab {
            if let Some(x) = &self.x {
                if rec {
                    x.grab_style_keys();
                } else {
                    x.ungrab_style_keys();
                }
            }
            self.style_grab = rec;
        }
        if let Some(svc) = &self.gnome {
            let shown = if state == "done" { String::new() } else { self.message.clone() };
            let _ = svc.state(state, &shown);
        }
        self.sync_tray();
        if matches!(state, "transcribing" | "polishing" | "recording") && !self.has_timer(&Timer::Anim) {
            self.set_timer(Timer::Anim, Duration::from_millis(120));
        }
    }

    fn pill_effect(&mut self, p: Pill) {
        match p {
            Pill::Starting | Pill::Recording { .. } => {
                if self.state != "recording" {
                    self.set_state("recording", String::new());
                }
                self.render_recording();
            }
            Pill::Transcribing => {
                self.set_state("transcribing", String::new());
                self.render_busy();
            }
            Pill::Polishing => {
                self.set_state("polishing", String::new());
                self.render_busy();
            }
            Pill::Done(text) => {
                log(&format!("done: {} chars", text.chars().count()));
                self.set_state("done", text.clone());
                self.show(View::Done { text: pill::done_text(&text) });
            }
            Pill::Error(f) => {
                let mut msg = words::failure(&f, &self.keys_hint());
                if let Failure::Transcription(e) = &f {
                    if self.kept_clip_last && e.kind != ErrorKind::NothingHeard {
                        msg.push_str(words::KEPT_CLIP);
                    }
                }
                log(&format!("FAIL {msg}"));
                self.set_state("failed", msg.clone());
                self.show(View::Failed { text: msg });
            }
            Pill::Hide => {
                if self.refused {
                    return;
                }
                self.set_state("idle", String::new());
                self.show(self.idle_view());
            }
        }
    }

    /// The idle strip: the display name, then the next dictation's style.
    fn idle_view(&self) -> View {
        View::Idle { name: self.name.clone(), chip: words::short_label(&self.template) }
    }

    // ── The display name ──────────────────────────────────────────────────────────────

    /// The file changed (inotify): take the new name, or keep the one in force when the file is
    /// refused (logged, as a bad client.toml key is).
    fn reload_name(&mut self) {
        let name = match dictation_core::display_name::load(&self.p.inkwire_conf) {
            Ok(n) => n,
            Err(e) => {
                log(&format!("{e}; keeping the name in force"));
                return;
            }
        };
        if name != self.name {
            log(&format!("display name -> {} characters", dictation_core::display_name::chars(&name)));
            self.set_name(name);
        }
    }

    fn set_name(&mut self, name: String) {
        self.name = name;
        self.sync_tray();
        let tip = self.tooltip();
        if let (Some(x), Some(pl)) = (self.x.as_ref(), self.pill.as_mut()) {
            pl.tooltip_text = tip;
            pl.set_title(x, &self.name);
        }
        match self.state {
            "idle" => self.show(self.idle_view()),
            "recording" => self.render_recording(),
            _ => {}
        }
    }

    /// Turn the name into a text field (a click on it, or the menu's 改名…). Only between
    /// dictations; refused when another client holds the keyboard.
    fn begin_rename(&mut self, time: u32) {
        if self.editing.is_some() || self.state != "idle" || self.refused {
            return;
        }
        let (Some(x), Some(pl)) = (self.x.as_ref(), self.pill.as_mut()) else { return };
        if !pl.grab(x, time) {
            log("rename: the keyboard is held by another program; not started");
            return;
        }
        log("rename: started");
        self.editing = Some(Field::new(&self.name));
        self.set_timer(Timer::RenameIdle, RENAME_IDLE);
        self.render_rename();
    }

    fn render_rename(&mut self) {
        let Some(f) = &self.editing else { return };
        let v = View::Rename { text: f.text(), before: f.before_cursor(), all: f.all_selected(), placeholder: words::rename_placeholder(dictation_core::display_name::DEFAULT), hint: words::RENAME_KEYS.into() };
        if let (Some(x), Some(pl)) = (self.x.as_mut(), self.pill.as_mut()) {
            pl.show(x, &mut self.fonts, v.clone());
        }
        self.view = Some(v);
        self.sync_a11y();
    }

    /// End the rename: save the field (Enter, a click outside, the idle timeout) or not (Esc, a
    /// dictation key), then the idle strip again.
    fn end_rename(&mut self, save: bool, why: &str) {
        let Some(f) = self.editing.take() else { return };
        self.cancel_timer(&Timer::RenameIdle);
        if let (Some(x), Some(pl)) = (self.x.as_ref(), self.pill.as_mut()) {
            pl.ungrab(x);
        }
        if save {
            match dictation_core::display_name::save(&self.p.inkwire_conf, &f.text()) {
                Ok(name) => {
                    log(&format!("rename: saved ({why}), {} characters", dictation_core::display_name::chars(&name)));
                    self.set_name(name);
                }
                Err(e) => {
                    log(&format!("rename: not saved: {e}"));
                    self.show(self.idle_view());
                    self.fail_now(&words::rename_failed(&e.to_string()));
                    return;
                }
            }
        } else {
            log(&format!("rename: cancelled ({why})"));
        }
        self.show(self.idle_view());
    }

    /// A key while the field holds the keyboard.
    fn rename_key(&mut self, k: &dictation_linux::x11rb::protocol::xproto::KeyPressEvent) {
        let state = u16::from(k.state);
        let keysym = self.x.as_mut().map(|x| x.keysym(k.detail, state)).unwrap_or(0);
        let key = name_field::Key { keysym, ctrl: state & 4 != 0, alt: state & 8 != 0, sup: state & 64 != 0 };
        // Win+V (XFCE's shortcut, which our grab hides from it): cancel, then toggle as it would.
        if key.sup && (keysym | 0x20) == 0x76 {
            self.end_rename(false, "Win+V");
            self.command("toggle");
            return;
        }
        let Some(f) = self.editing.as_mut() else { return };
        let out = f.key(key);
        let out = if out == Outcome::Paste {
            let text = match self.x.as_mut().map(|x| x.clipboard_text()) {
                Some(Ok(dictation_linux::x11::OldClipboard::Text(b))) => String::from_utf8_lossy(&b).into_owned(),
                _ => String::new(),
            };
            self.editing.as_mut().map(|f| f.insert(&text)).unwrap_or(Outcome::Ignored)
        } else {
            out
        };
        self.set_timer(Timer::RenameIdle, RENAME_IDLE);
        match out {
            Outcome::Changed => self.render_rename(),
            Outcome::Save(_) => self.end_rename(true, "Enter"),
            Outcome::Cancel => self.end_rename(false, "Esc"),
            Outcome::Ignored | Outcome::Paste => {}
        }
    }

    fn keys_hint(&self) -> String {
        if self.cfg.polished_key == 56 && self.cfg.raw_key == 100 {
            "双击 Alt 开始，说完再双击 Alt。".into()
        } else {
            let k = key_name(self.cfg.polished_key);
            format!("双击{k}开始，说完再双击{k}。")
        }
    }

    fn render_recording(&mut self) {
        let (levels, secs) = match &self.rec {
            Some(r) => (r.levels(16), r.elapsed() as u32),
            None => (vec![0.0; 16], 0),
        };
        let (chips, stop, hint) = self.style_lines();
        let engine = words::engine_label(self.kind == EngineKind::ChatGpt).to_string();
        let v = View::Recording { levels, seconds: secs, name: self.name.clone(), engine, input: pill::input_text(&self.rec_input), blink_dim: self.phase / 4 % 2 == 1, chips, stop, hint };
        self.show(v);
    }

    /// The polish styles (润色风格): the server's templates in its order, in Chinese where the
    /// word is known, then 原话; the current one is the saved template.
    fn styles(&self) -> Styles {
        Styles::new(self.templates.iter().map(|t| (t.id.clone(), words::short_label_or(&t.id, &t.name), Some(t.note.clone()).filter(|n| !n.is_empty()))), Some(&self.template), Some(&self.default_template), Lang::Zh)
    }

    /// What the recording pill shows under its bars: the chips, the stop line, the quick keys.
    fn style_lines(&self) -> (Vec<(String, bool)>, String, String) {
        let (k1, k2) = (key_name(self.cfg.polished_key), key_name(self.cfg.raw_key));
        if self.kind == EngineKind::ChatGpt || self.templates.is_empty() {
            return (vec![], format!("双击{k1}或{k2} → 原话（没有润色风格可选）"), String::new());
        }
        let st = self.styles();
        let cur = st.current().id.clone();
        let chips = st.list().iter().map(|s| (s.label(), s.id == cur)).collect();
        let stop = dictation_core::polish_styles::stop_line(&st, &format!("双击{k1}"), Some(&format!("双击{k2}")), None);
        (chips, stop, dictation_core::polish_styles::keys_hint("Alt+", false, Lang::Zh))
    }

    /// A quick key (Alt + digit or ← → while recording; the GNOME portal's two keys any time).
    fn on_style(&mut self, q: Quick) {
        if self.kind == EngineKind::ChatGpt || self.templates.is_empty() {
            return;
        }
        let mut st = self.styles();
        let before = st.current().id.clone();
        if st.apply(q) {
            let id = st.current().id.clone();
            self.set_template(&id);
        }
        log(&format!("style key {q:?} during a recording={}: {before} -> {}", self.state == "recording", self.template));
        if self.state == "recording" {
            self.render_recording();
        }
    }

    fn render_busy(&mut self) {
        let dots = "·".repeat(1 + (self.phase / 3 % 3) as usize);
        let label = if self.state == "transcribing" {
            "识别中".to_string()
        } else if self.mode == "raw" {
            "处理中".to_string()
        } else {
            format!("润色中（{}）", words::short_label(&self.redo_template_shown()))
        };
        self.show(View::Busy { label: format!("{label}{dots:<3}") });
    }

    fn redo_template_shown(&self) -> String {
        self.jobs.values().find(|j| j.raw.is_some()).map(|j| j.template.clone()).unwrap_or_else(|| self.template.clone())
    }

    fn tooltip(&self) -> String {
        let (k1, k2) = (key_name(self.cfg.polished_key), key_name(self.cfg.raw_key));
        format!("{} {}\n双击{k1}：开始；说完双击{k1} = 润色（{}），双击{k2} = 原话\n也可以按 Win+V。录音时 Alt+数字 选润色风格（Alt+0 原话）。{}。点名字可以改名；右键：选润色风格、重新处理上一段。拖动可以换位置。", self.name, crate::VERSION, words::short_label(&self.template), self.idle_hint())
    }

    /// What picks the next dictation's style between dictations, said only as it is: the
    /// Ctrl+Alt keys only while they are held (2026-11-29).
    fn idle_hint(&self) -> String {
        if self.idle_keys.is_empty() { "不录音时：点这里选下一段的润色风格".into() } else { "不录音时：Ctrl+Alt+1–9 或点这里，选下一段的润色风格（Ctrl+Alt+0 原话）".into() }
    }

    fn on_x(&mut self, ev: dictation_linux::x11rb::protocol::Event) {
        if let dictation_linux::x11rb::protocol::Event::KeyPress(k) = &ev {
            if self.editing.is_some() {
                self.rename_key(k);
                return;
            }
            if let Some(d) = dictation_linux::x11::idle_style_digit(k.detail, u16::from(k.state)).filter(|d| self.idle_keys.contains(d)) {
                self.on_style(Quick::Pick(d));
                return;
            }
            if self.style_grab {
                if let Some(q) = dictation_linux::x11::style_quick(k.detail, u16::from(k.state)) {
                    self.on_style(q);
                }
            }
            return;
        }
        let (Some(x), Some(pl)) = (self.x.as_mut(), self.pill.as_mut()) else { return };
        let out = pl.handle(x, &mut self.fonts, &ev);
        let hovering = pl.hover_since.is_some();
        if hovering && !self.has_timer(&Timer::Tooltip) {
            self.set_timer(Timer::Tooltip, Duration::from_millis(600));
        } else if !hovering {
            self.cancel_timer(&Timer::Tooltip);
        }
        match out {
            Some(PillEvent::Cancel) => {
                log("the pill's cancel control was clicked");
                self.act(Action::Cancel, "polished");
            }
            Some(PillEvent::Dismiss) => {
                if matches!(self.state, "done" | "failed") {
                    self.cancel_timer(&Timer::Hide);
                    self.feed(Input::HideTimer);
                }
            }
            Some(PillEvent::Moved { x, top }) => {
                let mut o = serde_json::Map::new();
                dictation_core::pill_spot::write(&mut o, dictation_core::pill_spot::Spot { x: x as f64, top: top as f64 });
                save_state(&self.p, &[(dictation_core::pill_spot::KEY, o.remove(dictation_core::pill_spot::KEY).unwrap_or_default()), ("pill_cx", Value::Null), ("pill_top", Value::Null)]);
            }
            Some(PillEvent::Menu { x: mx, y: my, time, styles }) => self.menu(mx, my, time, styles),
            Some(PillEvent::Panel { time }) => self.toggle_panel(time),
            Some(PillEvent::Rename { time }) => self.begin_rename(time),
            Some(PillEvent::ClickOutside) => self.end_rename(true, "a click outside"),
            Some(PillEvent::RenameButton { save }) => self.end_rename(save, if save { "the ✓ button" } else { "the ✕ button" }),
            None => {}
        }
        self.follow_panel();
    }

    // ── The key-term panel (item 572) ─────────────────────────────────────────────────

    /// A click on the idle strip's free area: the panel opens beneath the pill in a helper process, or
    /// closes when it is open. Only between dictations (idle, done, failed), never while renaming.
    fn toggle_panel(&mut self, time: u32) {
        self.reap_panel();
        if self.panel.is_some() {
            return self.close_panel("a second click");
        }
        if !matches!(self.state, "idle" | "done" | "failed" | "recording") || self.editing.is_some() || self.refused {
            return;
        }
        let Some(frame) = self.pill.as_ref().filter(|p| p.is_mapped()).map(|p| p.frame()) else { return };
        let Ok(exe) = std::env::current_exe() else { return log("[keyterm-panel] no path to this binary") };
        let spawned = std::process::Command::new(&exe).arg("--keyterms-panel").stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).spawn();
        let mut child = match spawned {
            Ok(c) => c,
            Err(e) => return log(&format!("[keyterm-panel] the helper did not start: {e}")),
        };
        let spec = dictation_linux::keyterm_panel::Spec { x: frame.0, top: frame.1, w: frame.2, h: frame.3, time };
        let mut stdin = child.stdin.take();
        if let Some(s) = &stdin {
            // Never blocks the pill: a helper that stops reading loses a `frame` line, not the pill's loop.
            use std::os::fd::AsRawFd;
            let fd = s.as_raw_fd();
            unsafe { libc::fcntl(fd, libc::F_SETFL, libc::fcntl(fd, libc::F_GETFL) | libc::O_NONBLOCK) };
        }
        let wrote = stdin.as_mut().is_some_and(|s| {
            use std::io::Write;
            s.write_all(format!("{}\n", spec.line()).as_bytes()).and_then(|_| s.flush()).is_ok()
        });
        if !wrote {
            let _ = child.kill();
            let _ = child.wait();
            return log("[keyterm-panel] the helper did not take its input");
        }
        // SAFETY: pidfd_open(2) on our own child's pid; the fd is ours and closed in reap_panel.
        let pidfd = unsafe { libc::syscall(libc::SYS_pidfd_open, child.id() as libc::pid_t, 0) } as RawFd;
        log(&format!("[keyterm-panel] open (pid {}){}", child.id(), if pidfd < 0 { "; no pidfd_open here: looked for every 250 ms while it is open" } else { "" }));
        // Its standard output reaches its end when its window and grabs are gone (panel_gone_before_delivery).
        let stdout = child.stdout.take();
        self.panel = Some(PanelChild { child, stdin, stdout, pidfd, frame, closing: false });
    }

    /// Asks the panel to close (it saves an edit in a cell, waits for a commit in flight, exits).
    fn close_panel(&mut self, why: &str) {
        let Some(c) = self.panel.as_mut() else { return };
        if c.closing {
            return;
        }
        c.closing = true;
        log(&format!("[keyterm-panel] close: {why}"));
        if let Some(mut s) = c.stdin.take() {
            use std::io::Write;
            let _ = s.write_all(b"close\n");
            // Dropped: its end of the pipe closes, so even a helper that missed the line sees the end.
        }
        self.reap_panel();
    }

    /// Before a delivery pastes: an open panel (opened during the recording, item 644) is closed and its window and
    /// grabs are gone, so the paste lands in the window the person was in. The helper's standard output reaches its
    /// end then; this waits for that, bounded by HIDE_WAIT_MS.
    fn panel_gone_before_delivery(&mut self) {
        const HIDE_WAIT_MS: u128 = 1500;
        let Some(c) = self.panel.as_mut() else { return };
        let out = c.stdout.take();
        self.close_panel("a delivery");
        let Some(out) = out else { return };
        use std::os::fd::AsRawFd;
        let fd = out.as_raw_fd();
        let t0 = Instant::now();
        let mut buf = [0u8; 256];
        loop {
            let left = HIDE_WAIT_MS.saturating_sub(t0.elapsed().as_millis());
            let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            // SAFETY: poll(2) and read(2) on our own pipe's descriptor, into our own buffer.
            let ready = left > 0 && unsafe { libc::poll(&mut p, 1, left as i32) } > 0;
            if !ready {
                return log(&format!("[keyterm-panel] still on screen after {HIDE_WAIT_MS} ms; delivering anyway"));
            }
            if unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) } <= 0 {
                return log(&format!("[keyterm-panel] gone before the delivery ({} ms)", t0.elapsed().as_millis()));
            }
        }
    }

    /// The helper has exited: reaped, its descriptors closed, nothing kept.
    fn reap_panel(&mut self) {
        let Some(c) = self.panel.as_mut() else { return };
        match c.child.try_wait() {
            Ok(Some(status)) => {
                let pidfd = c.pidfd;
                if pidfd >= 0 {
                    unsafe { libc::close(pidfd) };
                }
                self.panel = None;
                log(&format!("[keyterm-panel] closed ({status})"));
            }
            Ok(None) => {}
            Err(e) => {
                if c.pidfd >= 0 {
                    unsafe { libc::close(c.pidfd) };
                }
                self.panel = None;
                log(&format!("[keyterm-panel] lost the helper: {e}"));
            }
        }
    }

    /// The pill moved or changed size: the panel follows.
    fn follow_panel(&mut self) {
        let Some(frame) = self.pill.as_ref().map(|p| p.frame()) else { return };
        let Some(c) = self.panel.as_mut().filter(|c| !c.closing && c.frame != frame) else { return };
        c.frame = frame;
        let line = dictation_linux::keyterm_panel::Spec { x: frame.0, top: frame.1, w: frame.2, h: frame.3, time: 0 }.frame_line();
        if let Some(s) = c.stdin.as_mut() {
            use std::io::Write;
            let _ = s.write_all(format!("{line}\n").as_bytes());
        }
    }

    // ── The menu ──────────────────────────────────────────────────────────────────────

    /// "Settings folder…": the folder picker in its own process (`pick-folder`: the desktop portal, else
    /// zenity or kdialog), then the app's setting (dictation-core folders) and a restart on the new
    /// folder. The pill waits for the picker (nothing records while it is open: the item is off then).
    fn choose_settings_folder(&mut self) {
        let Ok(exe) = std::env::current_exe() else { return log("[settings] folder picker: no path to this binary") };
        let start = self.p.inkwire_conf.clone();
        let out = match std::process::Command::new(&exe).arg("pick-folder").arg(&start).stdin(std::process::Stdio::null()).output() {
            Ok(o) => o,
            Err(e) => return log(&format!("[settings] folder picker failed: {e}")),
        };
        if !out.status.success() {
            return log(&format!("[settings] folder picker: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        let picked = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if picked.is_empty() || std::path::Path::new(&picked) == start {
            return;
        }
        let home = std::path::PathBuf::from(dictation_core::env::var("HOME").unwrap_or_else(|_| "/tmp".into()));
        match dictation_core::folders::set(&self.p.app_state, std::path::Path::new(&picked), &home) {
            Ok(stored) => {
                log(&format!("[settings] folder set to {stored} from the menu: starting again on it"));
                self.restart = true;
                self.quit = true;
            }
            Err(e) => log(&format!("[settings] *** folder not changed: {e} ***")),
        }
    }

    /// The menu at the pointer; `styles_only` (a click on the style chip) lists just the styles,
    /// the chip's one job.
    fn menu(&mut self, at_x: i16, at_y: i16, time: u32, styles_only: bool) {
        self.close_panel("the menu opens");
        const START: u32 = 1;
        const STOP_POLISHED: u32 = 2;
        const STOP_RAW: u32 = 3;
        const CANCEL: u32 = 4;
        const RETRY: u32 = 5;
        const GUIDE: u32 = 6;
        const QUIT: u32 = 7;
        const REDO_RAW: u32 = 8;
        const RAW_STYLE: u32 = 9;
        const RENAME: u32 = 10;
        const SETTINGS_FOLDER: u32 = 11;
        const KEYTERMS: u32 = 12;
        #[cfg(feature = "local-asr")]
        const ENGINE: u32 = 13;
        const TEMPLATE: u32 = 100;
        const REDO: u32 = 200;
        let (k1, k2) = (key_name(self.cfg.polished_key), key_name(self.cfg.raw_key));
        let busy = matches!(self.state, "transcribing" | "polishing") || self.refused;
        let recording = self.state == "recording";
        let mut items = vec![Item::action(format!("{} {}", self.name, crate::VERSION), 0, false), Item::Separator];
        if recording {
            items.push(Item::action(format!("停止并润色（同双击{k1}）"), STOP_POLISHED, true));
            items.push(Item::action(format!("停止，用原话（同双击{k2}）"), STOP_RAW, true));
            items.push(Item::action(words::CANCEL, CANCEL, true));
        } else {
            items.push(Item::action("开始录音（双击 Alt 或 Win+V）", START, !busy));
            if matches!(self.state, "transcribing" | "polishing") {
                items.push(Item::action(words::CANCEL, CANCEL, true));
            }
        }
        items.push(Item::Separator);
        // 润色风格 (the polish styles): each with the Alt+digit that picks it while recording, 原话 last.
        let st = self.styles();
        let mut sub: Vec<Item> = self
            .templates
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let d = st.list().iter().find(|s| s.id == t.id).and_then(|s| s.digit).map(|d| format!("{d}  ")).unwrap_or_default();
                Item::radio(format!("{d}{}", words::template_label(&t.id, Some(&t.name))), TEMPLATE + i as u32, t.id == self.template)
            })
            .collect();
        if sub.is_empty() {
            let why = if self.kind == EngineKind::ChatGpt { "（ChatGPT 账号直接识别，没有润色风格）" } else { "（连不上语音服务，风格列表稍后再取）" };
            sub.push(Item::action(why, 0, false));
        } else {
            sub.push(Item::Separator);
            sub.push(Item::radio("0  原话（不润色）", RAW_STYLE, self.template == RAW_ID));
            sub.push(Item::action("录音时：Alt+1–9 选择 · Alt+0 原话 · Alt+← → 切换", 0, false));
            sub.push(Item::action(self.idle_hint(), 0, false));
        }
        if styles_only {
            items = vec![Item::action(format!("下一段的润色风格（双击{k1}时用）"), 0, false), Item::Separator];
            items.extend(sub);
        } else {
            items.push(Item::Sub { label: format!("润色风格（双击{k1}时用）：{}", words::short_label(&self.template)), enabled: true, items: sub });
            let can = self.last_raw().is_some() && !busy && !recording;
            let mut redo = vec![Item::action("原话（不润色）", REDO_RAW, can), Item::Separator];
            redo.extend(self.templates.iter().enumerate().map(|(i, t)| Item::action(words::template_label(&t.id, Some(&t.name)), REDO + i as u32, can)));
            items.push(Item::Sub { label: "重新处理上一段（输入到现在的光标处）".into(), enabled: can, items: redo });
            if self.p.failed_wav.exists() {
                items.push(Item::action("重新发送录音（上次没发出去）", RETRY, !busy && !recording));
            }
            items.push(Item::Separator);
            items.push(Item::action(words::RENAME_MENU, RENAME, !busy && !recording));
            items.push(Item::action(words::SETTINGS_FOLDER_MENU, SETTINGS_FOLDER, !busy && !recording));
            let shown = self.pill.as_ref().is_some_and(|p| p.is_mapped());
            items.push(Item::action(words::KEYTERMS_MENU, KEYTERMS, !busy && !recording && shown));
            #[cfg(feature = "local-asr")]
            items.push(Item::action(words::ENGINE_MENU, ENGINE, true));
            if self.p.seat.guide.is_some() {
                items.push(Item::action("使用说明", GUIDE, true));
            }
            items.push(Item::action(format!("退出 {}", self.name), QUIT, true));
        }
        let Some(x) = self.x.as_mut() else { return };
        if let Some(pl) = self.pill.as_mut() {
            pl.hide_tooltip(x);
        }
        let picked = Menu::run(x, &mut self.fonts, items, (at_x, at_y), time, self.a11y.as_mut());
        #[cfg(feature = "local-asr")]
        let pick_time = picked.map(|(_, t)| t).unwrap_or(time);
        match picked.map(|(id, _)| id) {
            Some(START) => {
                self.act(Action::Start, "polished");
            }
            Some(STOP_POLISHED) => {
                self.act(Action::Stop, "polished");
            }
            Some(STOP_RAW) => {
                self.act(Action::Stop, "raw");
            }
            Some(CANCEL) => {
                self.act(Action::Cancel, "polished");
            }
            Some(RETRY) => {
                self.retry();
            }
            Some(GUIDE) => {
                if let Some(g) = &self.p.seat.guide {
                    let _ = dictation_core::chatgpt::browser::OpenUrl::open(&sys::XdgOpen, &g.to_string_lossy());
                }
            }
            Some(QUIT) => self.quit = true,
            Some(RENAME) => self.begin_rename(x11rb_current_time()),
            Some(SETTINGS_FOLDER) => self.choose_settings_folder(),
            Some(KEYTERMS) => self.toggle_panel(x11rb_current_time()),
            #[cfg(feature = "local-asr")]
            Some(ENGINE) => super::local_engine::open_window(Some(pick_time)),
            Some(REDO_RAW) => {
                self.reprocess("raw", Duration::from_millis(350));
            }
            Some(RAW_STYLE) => self.set_template(RAW_ID),
            Some(n) if (TEMPLATE..REDO).contains(&n) => {
                if let Some(t) = self.templates.get((n - TEMPLATE) as usize).map(|t| t.id.clone()) {
                    self.set_template(&t);
                }
            }
            Some(n) if n >= REDO => {
                if let Some(t) = self.templates.get((n - REDO) as usize).map(|t| t.id.clone()) {
                    self.reprocess(&t, Duration::from_millis(350));
                }
            }
            _ => {}
        }
    }

    fn set_template(&mut self, t: &str) {
        self.template = t.to_string();
        save_state(&self.p, &[("template", json!(t))]);
        log(&format!("template -> {t}"));
        if self.state == "idle" {
            self.show(self.idle_view());
        }
        let tip = self.tooltip();
        if let Some(pl) = self.pill.as_mut() {
            pl.tooltip_text = tip;
        }
    }

    /// The `cancel` action: while recording the audio is dropped and nothing is uploaded; while transcribing or
    /// polishing the request in flight is closed and nothing is typed (the owner's decisions, 2026-12-11). After
    /// that (typing, done, failed, idle) there is nothing to cancel.
    fn cancel(&mut self) {
        if matches!(self.state, "recording" | "transcribing" | "polishing") {
            log(&format!("cancelled while {}", self.state));
            sys::sound("bell", self.quiet);
            self.feed(Input::Cancel);
        }
    }

    fn busy(&self) -> bool {
        matches!(self.state, "recording" | "transcribing" | "polishing") || self.refused || self.d.busy()
    }

    /// Re-run the last dictation with a template (or raw), pasted where the cursor is now.
    fn reprocess(&mut self, template: &str, delay: Duration) -> &'static str {
        if self.busy() {
            return "busy";
        }
        if self.last_raw().is_none() {
            self.fail_now(words::NOTHING_TO_REDO);
            return "nothing";
        }
        let ids: Vec<String> = self.templates.iter().map(|t| t.id.clone()).collect();
        if template != "raw" && (self.kind == EngineKind::ChatGpt || (!ids.is_empty() && !ids.iter().any(|i| i == template))) {
            return "unknown template";
        }
        // Let the menu close and focus return to the person's window first.
        self.set_timer(Timer::Redo(template.to_string()), delay);
        "ok"
    }

    fn redo_now(&mut self, template: &str) {
        let Some(raw) = self.last_raw() else { return };
        self.mode = if template == "raw" { "raw" } else { "polished" };
        self.redo = Some((template.to_string(), raw.clone()));
        self.feed(Input::Redo { text: raw, polish: template != "raw" });
        self.redo = None;
    }

    fn fail_now(&mut self, msg: &str) {
        log(&format!("FAIL {msg}"));
        sys::sound("dialog-error", self.quiet);
        self.set_state("failed", msg.to_string());
        self.show(View::Failed { text: msg.to_string() });
        self.set_timer(Timer::Hide, Duration::from_secs(10));
    }

    fn retry(&mut self) -> &'static str {
        if self.busy() {
            return "busy";
        }
        if !self.p.failed_wav.exists() {
            return "nothing";
        }
        let meta: Value = std::fs::read(&self.p.failed_meta).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(json!({}));
        let raw = meta.get("mode").and_then(Value::as_str) == Some("raw");
        let template = meta.get("template").and_then(Value::as_str).unwrap_or(&self.template).to_string();
        self.mode = if raw { "raw" } else { "polished" };
        self.stopped = Some(self.p.failed_wav.clone());
        self.submit_meta = Some((true, template));
        self.feed(Input::Submit(if raw || self.kind == EngineKind::ChatGpt { Finish::Raw } else { Finish::Polished }));
        "ok"
    }

    fn run_file(&mut self, path: &str, mode: &str) -> String {
        if self.busy() {
            return "busy".into();
        }
        let tmp = self.new_wav("file");
        if let Err(e) = std::fs::copy(path, &tmp) {
            return format!("error {e}");
        }
        self.mode = if mode == "raw" { "raw" } else { "polished" };
        self.stopped = Some(tmp);
        self.submit_meta = Some((false, self.template.clone()));
        self.feed(Input::Submit(if mode == "raw" || self.kind == EngineKind::ChatGpt { Finish::Raw } else { Finish::Polished }));
        "ok".into()
    }

    fn on_gnome(&mut self, r: dictation_linux::portal::Request) {
        use dictation_linux::portal::Request;
        match r {
            Request::Tap(side) if side == "style-next" => self.on_style(Quick::Next),
            Request::Tap(side) if side == "style-prev" => self.on_style(Quick::Prev),
            Request::Tap(side) if side.starts_with("device:") => self.on_device_key(&side["device:".len()..]),
            Request::Tap(side) => {
                // The guide's "the key fires" step reads this line (linux/gnome/verify.sh key).
                log(&format!("tap {side} from GNOME: the Shell extension's key or the portal's (state {})", self.state));
                self.act(Action::Toggle, if side == "raw" { "raw" } else { "polished" });
            }
            Request::Cancel => {
                self.act(Action::Cancel, "polished");
            }
            Request::Delivered { job, ok, error } => {
                log(&format!("the Shell extension pasted job {job}: {}", if ok { "ok".to_string() } else { error.clone() }));
                self.feed(Input::Delivered { job, result: if ok { Ok(()) } else { Err(error) } });
            }
            Request::Status(back) => {
                let _ = back.send(self.status_line());
            }
        }
    }

    // ── Workers' answers ──────────────────────────────────────────────────────────────

    fn on_msg(&mut self, m: Msg) {
        match m {
            Msg::Input(i) => self.feed(i),
            Msg::TranscribeFailed(job, e) => {
                self.errors.insert(job, e.clone());
                self.feed(Input::Transcribed { job, result: Err(e) });
            }
            Msg::InfoOk(info, first) => self.info_ok(info, first),
            Msg::InfoFailed(reason) => {
                log(&format!("info failed: {reason}; retry in {}s", INFO_RETRY.as_secs()));
                self.set_timer(Timer::Info, INFO_RETRY);
            }
        }
    }

    fn fetch_info(&mut self, first: bool) {
        let (p, lang, tx, wake) = (Paths::resolve(), self.cfg.language.clone(), self.tx.clone(), self.wake);
        std::thread::spawn(move || match with_endpoint(&p, &lang, |ep| ep.info()) {
            Ok(i) => post(&tx, wake, Msg::InfoOk(i, first)),
            Err(e) => post(&tx, wake, Msg::InfoFailed(words::api_reason(&e).0)),
        });
    }

    fn info_ok(&mut self, info: Info, _first: bool) {
        self.api = info.api;
        if let Some(api) = speech_endpoint::check_api(&info) {
            log(&format!("refusing: server api {api:?}"));
            self.refused = true;
            let msg = words::refused(api, speech_endpoint::MIN_API);
            sys::sound("dialog-error", self.quiet);
            self.state = "refused";
            self.message = msg.clone();
            self.show(View::Failed { text: msg });
            self.set_timer(Timer::Quit, Duration::from_secs(20));
            return;
        }
        self.templates = info.templates.clone();
        if let Some(d) = info.default_template.clone() {
            self.default_template = d;
        }
        let ids = info.ids();
        if !ids.contains(&self.template) && self.template != RAW_ID {
            let t = if ids.iter().any(|i| i == "structured") { "structured".to_string() } else { ids.first().cloned().unwrap_or_else(|| self.template.clone()) };
            self.template = t;
        }
        save_state(&self.p, &[("templates", info.to_json()["templates"].clone()), ("default_template", json!(self.default_template)), ("template", json!(self.template))]);
        log(&format!("server api {:?}, templates {:?}", self.api, ids));
        if self.state == "idle" {
            self.show(self.idle_view());
        }
        self.set_timer(Timer::Info, INFO_EVERY);
    }

    // ── The control socket ────────────────────────────────────────────────────────────

    fn cancel_point(&self) -> Option<[i32; 2]> {
        self.pill.as_ref()?.cancel_point(self.x.as_ref()?, &self.fonts).map(|(x, y)| [x, y])
    }

    fn status_line(&self) -> String {
        json!({
            "state": self.state, "message": self.message.chars().take(200).collect::<String>(), "template": self.template, "mode": self.mode,
            "version": crate::VERSION, "api": self.api, "keyboards": self.reader.names(), "templates": self.templates.iter().map(|t| t.id.clone()).collect::<Vec<_>>(),
            "has_last": self.last_raw().is_some(), "name": self.name, "settings_folder": self.p.inkwire_conf.display().to_string(), "renaming": self.editing.is_some(), "keyterm_panel": self.panel.as_ref().map(|c| c.child.id()), "has_failed_clip": self.p.failed_wav.exists(),
            "engine": match self.kind { EngineKind::Endpoint => "endpoint", EngineKind::ChatGpt => "chatgpt" }, "audio": format!("{:?}", self.backend), "rust": true, "counters": sys::self_counters(),
            // The pill's cancel control on the screen while it shows (tests click it as a person would).
            "cancel_at": self.cancel_point(),
            // The cancel control's symbol and label, for the GNOME extension's button (item 473).
            "cancel_symbol": dictation_core::actions::CANCEL_SYMBOL, "cancel_label": words::CANCEL,
        })
        .to_string()
    }

    fn command(&mut self, line: &str) -> String {
        let mut parts = line.splitn(3, ' ');
        let cmd = parts.next().unwrap_or("");
        let args: Vec<&str> = parts.collect();
        let side = if args.first() == Some(&"raw") { "raw" } else { "polished" };
        if let Some(action) = Action::parse(cmd) {
            // `stop raw` ends as spoken; the other actions start (or end) polished.
            return self.act(action, if action == Action::Stop { side } else { "polished" }).into();
        }
        match cmd {
            // The double tap's own verb (tests): the `toggle` action, ended on the side named.
            "tap" => self.act(Action::Toggle, side).into(),
            "status" => self.status_line(),
            "reprocess" => self.reprocess(args.first().copied().unwrap_or("raw"), Duration::from_millis(150)).into(),
            "retry" => self.retry().into(),
            "template" if !args.is_empty() => {
                if args[0] != RAW_ID && !self.templates.iter().any(|t| t.id == args[0]) {
                    return "unknown template".into();
                }
                self.set_template(args[0]);
                "ok".into()
            }
            "file" if !args.is_empty() => self.run_file(args[0], args.get(1).copied().unwrap_or("polished")),
            "reload" => {
                self.cfg = Client::load(&self.p);
                self.reader.ignore = self.cfg.ignore_devices.clone();
                if self.load_devices() && self.gnome.is_none() {
                    self.rescan();
                }
                self.taps = Default::default();
                log(&format!("reloaded: polished={} raw={}", self.cfg.polished_key, self.cfg.raw_key));
                "ok".into()
            }
            // The rename field from the socket (tests): `rename` opens it as a click on the name.
            "rename" => {
                self.begin_rename(x11rb_current_time());
                if self.editing.is_some() { "ok".into() } else { "busy".into() }
            }
            // The key-term panel from the socket (tests), as the menu's 关键词… and a click on the key-terms mark open it.
            "keyterms" => {
                self.toggle_panel(x11rb_current_time());
                if self.panel.as_ref().is_some_and(|c| !c.closing) { "ok".into() } else { "closed".into() }
            }
            "quit" => {
                self.set_timer(Timer::Quit, Duration::from_millis(100));
                "ok".into()
            }
            _ => "unknown command".into(),
        }
    }
}

#[cfg(test)]
mod exit_clipboard_tests {
    use super::exit_clipboard;

    #[test]
    fn every_exit_says_what_became_of_the_clipboard() {
        assert_eq!(exit_clipboard(Some(Some("handed to the clipboard manager".into()))), "handed to the clipboard manager");
        assert!(exit_clipboard(Some(None)).starts_with("none held, nothing to hand over"));
        assert!(exit_clipboard(None).starts_with("no X connection"));
    }
}

fn x11rb_current_time() -> u32 {
    dictation_linux::x11rb::CURRENT_TIME
}

/// The display name in `~/.config/dictation/display-name`, or the default; a refused file is
/// logged and the default shown (at start there is no name in force to keep).
fn load_name(p: &Paths) -> String {
    dictation_core::display_name::load(&p.inkwire_conf).unwrap_or_else(|e| {
        log(&format!("{e}; showing {}", dictation_core::display_name::DEFAULT));
        dictation_core::display_name::DEFAULT.to_string()
    })
}
