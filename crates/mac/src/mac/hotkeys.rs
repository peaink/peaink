//! Global hotkeys (Hotkeys.swift HotkeyRegistry, HotkeySteps.swift's chain runner,
//! HotkeyChooser.swift): hotkeys.toml's entries registered as Carbon system hotkeys
//! (RegisterEventHotKey; the app event loop on the main thread dispatches them), app-scoped
//! entries registered only while one of their apps is in front, the 250 ms debounce, multi-press
//! (each tap stops the last one's process group), chains on one serial thread of their own
//! (tagged keys from a private source, fail-closed app scope, the keeper's transient clipboard),
//! the chooser menu at the pointer, the registry snapshot FloatingClock reads, and the
//! `dictation hotkeys` CLI and `--probe-hotkeys`. The grammar is `src/hotkeys.rs`.
//!
//! Threads: the registry lives on the main thread (Carbon calls the handler there); a command
//! starts on a short-lived thread (a copy's Cmd+C, then the spawn); a chain runs on
//! `inkwire-hotkey-chain`, one at a time; each child's exit is reaped by a thread of its own.

use super::counters::{bump, log, Counter};
use super::deliver::{HidPoster, Poster, KC_V};
use super::keeper::Save;
use super::pasteboard::{self, SAVE_CAP_BYTES};
use super::sys;
use crate::hotkeys::{self as hk, Hotkey, Step};
use objc2::rc::Retained;
use objc2::runtime::NSObject;
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSEvent, NSMenu, NSMenuItem, NSWorkspace,
};
use objc2_core_graphics::CGEventFlags;
use objc2_foundation::{NSObjectProtocol, NSString};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::c_void;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const SIGNATURE: u32 = 0x5459_4C53; // 'TYLS'
const KEY_GAP_S: f64 = 0.02;
const PASTE_OUTPUT_TIMEOUT_S: f64 = 5.0;
const PASTE_SETTLE_S: f64 = 0.12;
const RESTORE_CLIPBOARD_S: f64 = 0.3;
const KC_C: u16 = 8;

#[repr(C)]
struct EventTypeSpec {
    class: u32,
    kind: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct EventHotKeyId {
    signature: u32,
    id: u32,
}

type Handler = extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32;

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    fn GetApplicationEventTarget() -> *mut c_void;
    fn GetEventDispatcherTarget() -> *mut c_void;
    fn InstallEventHandler(
        target: *mut c_void,
        handler: Handler,
        n: u32,
        list: *const EventTypeSpec,
        user: *mut c_void,
        out: *mut *mut c_void,
    ) -> i32;
    fn GetEventParameter(
        event: *mut c_void,
        name: u32,
        ty: u32,
        out_type: *mut u32,
        size: usize,
        out_size: *mut usize,
        data: *mut c_void,
    ) -> i32;
    fn RegisterEventHotKey(
        code: u32,
        mods: u32,
        id: EventHotKeyId,
        target: *mut c_void,
        options: u32,
        out: *mut *mut c_void,
    ) -> i32;
    fn UnregisterEventHotKey(r: *mut c_void) -> i32;
}

// The Darwin notifications that press an entry without the keyboard (`hk::trigger_name`): libnotify
// calls the block on the main dispatch queue, which the app event loop drains on the main thread.
extern "C" {
    fn notify_register_dispatch(name: *const libc::c_char, out_token: *mut i32, queue: *const c_void, handler: &block2::Block<dyn Fn(i32)>) -> u32;
    fn notify_cancel(token: i32) -> u32;
    static _dispatch_main_q: c_void;
}

const K_EVENT_CLASS_KEYBOARD: u32 = 0x6B65_7962; // 'keyb'
const K_EVENT_HOT_KEY_PRESSED: u32 = 5;
const K_EVENT_PARAM_DIRECT_OBJECT: u32 = 0x2D2D_2D2D; // '----'
const TYPE_EVENT_HOT_KEY_ID: u32 = 0x686B_6964; // 'hkid'
const EVENT_NOT_HANDLED_ERR: i32 = -9874;

extern "C" fn on_hot_key(_call: *mut c_void, event: *mut c_void, _user: *mut c_void) -> i32 {
    let mut hk = EventHotKeyId::default();
    // SAFETY: Carbon hands a hot-key event; the parameter is an EventHotKeyID of that size.
    let st = unsafe {
        GetEventParameter(
            event,
            K_EVENT_PARAM_DIRECT_OBJECT,
            TYPE_EVENT_HOT_KEY_ID,
            std::ptr::null_mut(),
            std::mem::size_of::<EventHotKeyId>(),
            std::ptr::null_mut(),
            (&mut hk as *mut EventHotKeyId).cast(),
        )
    };
    if st != 0 || hk.signature != SIGNATURE {
        return EVENT_NOT_HANDLED_ERR;
    }
    pressed(hk.id);
    0
}

type OnFire = Box<dyn Fn(&Hotkey, usize)>;

#[derive(Default)]
struct Registry {
    handler: bool,
    observing: bool,
    global_refs: Vec<usize>,
    scoped_refs: Vec<usize>,
    all: Vec<Hotkey>,
    active: HashMap<u32, Hotkey>,
    last_fire: HashMap<String, f64>,
    tap_count: HashMap<String, usize>,
    tap_pid: HashMap<String, i32>,
    chain_running: HashSet<String>,
    registered: Vec<String>,
    failed: Vec<String>,
    /// The libnotify tokens of the entries' trigger notifications, cancelled on every apply.
    triggers: Vec<i32>,
    registry_out: Option<PathBuf>,
    on_fire: Option<OnFire>,
    auto_pick: Option<usize>,
}

thread_local! {
    static REG: RefCell<Registry> = RefCell::new(Registry::default());
}

fn front_app() -> (Option<i32>, String) {
    let app = NSWorkspace::sharedWorkspace().frontmostApplication();
    (
        app.as_ref().map(|a| a.processIdentifier()),
        app.and_then(|a| a.bundleIdentifier())
            .map(|b| b.to_string())
            .unwrap_or_default(),
    )
}

fn now() -> f64 {
    super::tap::now()
}

/// The hotkeys' stderr log, beside the bridge's own (~/Library/Logs/dictation-hotkeys.log).
fn stderr_log() -> PathBuf {
    crate::config::get()
        .log_file()
        .with_file_name(concat!(dictation_core::identity_name!(), "-hotkeys.log"))
}

/// What a hotkey's command gets (hotkeyEnvironment): no inherited environment.
fn environment(extra: &std::collections::BTreeMap<String, String>) -> Vec<(String, String)> {
    let home = crate::config::home().display().to_string();
    let mut env: std::collections::BTreeMap<String, String> = [
        ("HOME".to_string(), home.clone()),
        ("USER".to_string(), sys::user_name()),
        ("LANG".to_string(), "en_US.UTF-8".to_string()),
        (
            "PATH".to_string(),
            format!(
                "{home}/.local/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
            ),
        ),
    ]
    .into_iter()
    .collect();
    if let Some(t) = sys::user_temp_dir() {
        env.insert("TMPDIR".into(), t);
    }
    for (k, v) in extra {
        env.insert(k.clone(), v.clone());
    }
    env.into_iter().collect()
}

fn how(status: std::process::ExitStatus) -> String {
    match status.signal() {
        Some(s) => format!("signal {s}"),
        None => format!("exit {}", status.code().unwrap_or(-1)),
    }
}

/// Starts `argv` in a process group of its own, stdin and stdout /dev/null, stderr appended to the
/// hotkeys log, exactly `env` (spawnDetached); `on_exit(status, seconds)` runs on a reaper thread.
fn spawn_detached(
    argv: &[String],
    env: &[(String, String)],
    on_exit: impl FnOnce(std::process::ExitStatus, f64) + Send + 'static,
) -> Option<i32> {
    bump(Counter::Spawn);
    let err = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(stderr_log())
        .map(Stdio::from)
        .unwrap_or_else(|_| Stdio::null());
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(err)
        .process_group(0);
    let start = Instant::now();
    let mut child = match super::run::spawn(&mut cmd) {
        Ok(c) => c,
        Err(e) => {
            log(&format!(
                "[proc] spawn {} failed: {e}",
                argv[0].rsplit('/').next().unwrap_or("?")
            ));
            return None;
        }
    };
    let pid = child.id() as i32;
    std::thread::Builder::new()
        .name("inkwire-hotkey-reap".into())
        .spawn(move || {
            if let Ok(st) = child.wait() {
                on_exit(st, start.elapsed().as_secs_f64());
            }
        })
        .ok()?;
    Some(pid)
}

fn post(code: u16, flags: u64) -> bool {
    HidPoster.press(code, CGEventFlags(flags))
}

// ── Registration (main thread) ──────────────────────────────────────────────

fn install_handler(r: &mut Registry) {
    if r.handler {
        return;
    }
    let spec = EventTypeSpec {
        class: K_EVENT_CLASS_KEYBOARD,
        kind: K_EVENT_HOT_KEY_PRESSED,
    };
    // SAFETY: main thread; the handler is a plain function for the process's life.
    let st = unsafe {
        InstallEventHandler(
            GetApplicationEventTarget(),
            on_hot_key,
            1,
            &spec,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if st == 0 {
        r.handler = true;
    } else {
        log(&format!(
            "[hotkey] *** InstallEventHandler failed ({st}) ***"
        ));
    }
}

fn register(r: &mut Registry, h: &Hotkey, id: u32) -> Option<usize> {
    let mut out: *mut c_void = std::ptr::null_mut();
    // SAFETY: main thread; `out` receives the EventHotKeyRef.
    let st = unsafe {
        RegisterEventHotKey(
            h.chord.key_code as u32,
            h.chord.carbon_modifiers,
            EventHotKeyId {
                signature: SIGNATURE,
                id,
            },
            GetEventDispatcherTarget(),
            0,
            &mut out,
        )
    };
    if st == 0 && !out.is_null() {
        r.active.insert(id, h.clone());
        return Some(out as usize);
    }
    r.failed
        .push(format!("{}={} ({st})", h.id, h.chord.canonical));
    None
}

fn unregister(refs: &mut Vec<usize>) {
    for p in refs.drain(..) {
        // SAFETY: a ref RegisterEventHotKey returned, unregistered once.
        unsafe { UnregisterEventHotKey(p as *mut c_void) };
    }
}

/// Registers `hotkeys` in place of the current set (main thread).
pub fn apply(hotkeys: Vec<Hotkey>, reason: &str) {
    let scoped_any = REG.with(|cell| {
        let r = &mut *cell.borrow_mut();
        install_handler(r);
        unregister(&mut r.global_refs);
        unregister(&mut r.scoped_refs);
        r.active.clear();
        r.registered.clear();
        r.failed.clear();
        r.all = hotkeys.clone();
        let mut published = Vec::new();
        for (n, h) in hotkeys.iter().enumerate().filter(|(_, h)| h.enabled) {
            if !h.apps.is_empty() {
                r.registered.push(format!(
                    "{}={}@{}",
                    h.id,
                    h.chord.canonical,
                    h.apps.iter().cloned().collect::<Vec<_>>().join(",")
                ));
                published.push(h);
                continue;
            }
            if let Some(p) = register(r, h, n as u32 + 1) {
                r.global_refs.push(p);
                r.registered.push(format!("{}={}", h.id, h.chord.canonical));
                published.push(h);
            }
        }
        register_triggers(r);
        if let Some(out) = &r.registry_out {
            publish_registry(&published, &r.failed, out);
        }
        let scoped = hotkeys.iter().any(|h| h.enabled && !h.apps.is_empty());
        if scoped && !r.observing {
            r.observing = true;
            sys::on_app_activated(front_app_changed);
        }
        scoped
    });
    if scoped_any {
        front_app_changed(front_app().1);
    }
    REG.with(|cell| {
        let r = cell.borrow();
        log(&format!(
            "[hotkey] registered ({reason}): {}{}",
            if r.registered.is_empty() {
                "none".to_string()
            } else {
                r.registered.join(", ")
            },
            if r.failed.is_empty() {
                String::new()
            } else {
                format!(" *** FAILED: {} ***", r.failed.join(", "))
            }
        ));
    });
    APPLIED.store(true, Ordering::Relaxed);
    // The trackpad's three-finger click may press one of these by id.
    super::trackpad::hotkeys_changed();
}

/// Whether a set of hotkeys has been applied in this process.
static APPLIED: AtomicBool = AtomicBool::new(false);

pub fn applied() -> bool {
    APPLIED.load(Ordering::Relaxed)
}


/// One trigger notification per enabled entry (`hk::trigger_name`), in place of the last set's.
/// A post presses the entry exactly as its chord does (debounce, multi-press, copy, app scope).
fn register_triggers(r: &mut Registry) {
    for t in r.triggers.drain(..) {
        // SAFETY: a token notify_register_dispatch returned, cancelled once.
        unsafe { notify_cancel(t) };
    }
    let ids: Vec<String> = r.all.iter().filter(|h| h.enabled).map(|h| h.id.clone()).collect();
    for id in ids {
        let name = hk::trigger_name(&id);
        let Ok(c) = std::ffi::CString::new(name.clone()) else { continue };
        let block = block2::RcBlock::new(move |_token: i32| triggered(&id));
        let mut token = 0;
        // SAFETY: a C string and a block notify copies; the main queue lives for the process.
        let st = unsafe { notify_register_dispatch(c.as_ptr(), &mut token, &raw const _dispatch_main_q, &block) };
        if st == 0 {
            r.triggers.push(token);
        } else {
            r.failed.push(format!("{name} (notify {st})"));
        }
    }
}

/// A trigger notification arrived (main thread): the entry is pressed as by its chord.
fn triggered(id: &str) {
    trigger(id, "notification");
}

/// Presses the enabled entry `id` exactly as its chord and its trigger notification do (the copy,
/// multi-press, debounce and app scope all apply), from the main thread; `by` names what pressed it
/// in the log. False when no enabled entry has that id, or it is outside its apps.
pub fn trigger(id: &str, by: &str) -> bool {
    let key = REG.with(|c| {
        let r = c.borrow();
        let n = r.all.iter().position(|h| h.enabled && h.id == id)? as u32 + 1;
        Some((n, r.active.contains_key(&n)))
    });
    match key {
        None => {
            log(&format!("[hotkey] {by} names {id}, but no enabled entry has that id -- ignored (trigger {})", hk::trigger_name(id)));
            false
        }
        Some((_, false)) => {
            log(&format!("[hotkey] {id} triggered by {by} outside its apps -- ignored"));
            false
        }
        Some((n, true)) => {
            log(&format!("[hotkey] {id} triggered by {by}"));
            pressed(n);
            true
        }
    }
}

/// Presses tap `tap` of the enabled entry `id` at once, as if its chord had been pressed that many times, but
/// without running the earlier taps' commands (the trackpad's three-finger click with `presses = N`; main thread).
/// When the entry copies the selection, this press makes that copy itself (a chord's later taps reuse the first
/// tap's copy; here there is none). A reading still running from an earlier tap is stopped as a later tap stops
/// it, and the press counts as tap `tap` for a chord pressed right after it. False when no enabled entry has that id, it is outside
/// its apps, or it has no command for that tap.
pub fn trigger_press(id: &str, by: &str, tap: usize) -> bool {
    if tap <= 1 {
        return trigger(id, by);
    }
    let plan = REG.with(|cell| {
        let r = &mut *cell.borrow_mut();
        let Some(n) = r.all.iter().position(|h| h.enabled && h.id == id).map(|n| n as u32 + 1) else {
            return Err(format!("[hotkey] {by} names {id}, but no enabled entry has that id -- ignored"));
        };
        let Some(h) = r.active.get(&n).cloned() else {
            return Err(format!("[hotkey] {id} press {tap} by {by} outside its apps -- ignored"));
        };
        if h.command(tap).is_none() {
            return Err(format!("[hotkey] {id} has no command for press {tap} (by {by}) -- ignored"));
        }
        r.last_fire.insert(h.id.clone(), now());
        r.tap_count.insert(h.id.clone(), tap);
        bump(Counter::Hotkey);
        if r.on_fire.is_some() {
            return Ok((h, true));
        }
        if let Some(&pid) = r.tap_pid.get(&h.id) {
            // Whatever an earlier tap still runs, as a later tap of the chord stops it.
            unsafe { libc::kill(-pid, libc::SIGTERM) };
            log(&format!("[hotkey] {} press {tap}: stopped the earlier tap (pid {pid})", h.id));
        }
        Ok((h, false))
    });
    match plan {
        Err(m) => {
            log(&m);
            false
        }
        Ok((h, probe)) => {
            log(&format!("[hotkey] {} press {tap} by {by}", h.id));
            if probe {
                REG.with(|cell| {
                    if let Some(f) = cell.borrow().on_fire.as_ref() {
                        f(&h, tap)
                    }
                });
            } else {
                let copy = h.copy_selection;
                run(h, tap, copy);
            }
            true
        }
    }
}

/// Whether an enabled entry `id` has a command for tap `tap` (main thread): what the trackpad's profile can run.
pub fn has_press(id: &str, tap: usize) -> bool {
    REG.with(|c| c.borrow().all.iter().any(|h| h.enabled && h.id == id && h.command(tap.max(1)).is_some()))
}

/// The registry another app reads (FloatingClock's tips, hotkey-health's live check): what is
/// registered now, and every chord macOS refused (another app holds it), as "id=chord (status)".
fn publish_registry(hotkeys: &[&Hotkey], failed: &[String], path: &std::path::Path) {
    #[derive(serde::Serialize)]
    struct Entry<'a> {
        apps: Vec<&'a String>,
        id: &'a str,
        keys: &'a str,
        run: &'a [String],
    }
    #[derive(serde::Serialize)]
    struct Root<'a> {
        failed: &'a [String],
        hotkeys: Vec<Entry<'a>>,
        updated: i64,
        v: i64,
    }
    let root = Root {
        failed,
        hotkeys: hotkeys
            .iter()
            .map(|h| Entry {
                apps: h.apps.iter().collect(),
                id: &h.id,
                keys: &h.chord.canonical,
                run: &h.run,
            })
            .collect(),
        updated: super::tap::unix_now() as i64,
        v: 1,
    };
    let result = (|| -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension(format!("json.{}", std::process::id()));
        std::fs::write(&tmp, serde_json::to_vec(&root).unwrap_or_default())?;
        std::fs::rename(&tmp, path)
    })();
    if let Err(e) = result {
        log(&format!(
            "[hotkey] *** could not publish the registry to {}: {e} ***",
            path.display()
        ));
    }
}

/// The front app changed: the app-scoped entries for it are registered, the others not.
fn front_app_changed(bundle: String) {
    REG.with(|cell| {
        let r = &mut *cell.borrow_mut();
        unregister(&mut r.scoped_refs);
        let all = r.all.clone();
        for (n, h) in all.iter().enumerate() {
            if !h.apps.is_empty() {
                r.active.remove(&(n as u32 + 1));
            }
        }
        for (n, h) in all
            .iter()
            .enumerate()
            .filter(|(_, h)| h.enabled && h.apps.contains(&bundle))
        {
            if let Some(p) = register(r, h, n as u32 + 1) {
                r.scoped_refs.push(p);
            }
        }
    });
}

enum Action {
    Fire(OnFireCall),
    Choose(Hotkey),
    Run(Hotkey, usize),
    Chain(Hotkey),
}

struct OnFireCall(Hotkey, usize);

fn pressed(id: u32) {
    let action = REG.with(|cell| {
        let r = &mut *cell.borrow_mut();
        let h = r.active.get(&id)?.clone();
        if !h.apps.is_empty() {
            let front = front_app().1;
            if !h.apps.contains(&front) {
                log(&format!("[hotkey] {} pressed with {front} in front, outside its apps -- ignored (registration lagged an app switch)", h.id));
                return None;
            }
        }
        let t = now();
        let last = r.last_fire.get(&h.id).copied();
        if h.repeat_runs.is_empty() {
            if last.is_some_and(|l| t - l < hk::DEBOUNCE_S) {
                log(&format!("[hotkey] {} pressed again within {} ms -- ignored", h.id, (hk::DEBOUNCE_S * 1000.0) as i64));
                return None;
            }
            if r.chain_running.contains(&h.id) {
                log(&format!("[hotkey] {} pressed while its chain is still running -- ignored", h.id));
                return None;
            }
            r.last_fire.insert(h.id.clone(), t);
            bump(Counter::Hotkey);
            if r.on_fire.is_some() {
                return Some(Action::Fire(OnFireCall(h, 1)));
            }
            return Some(if !h.choices.is_empty() {
                Action::Choose(h)
            } else if h.steps.is_empty() {
                Action::Run(h, 1)
            } else {
                r.chain_running.insert(h.id.clone());
                Action::Chain(h)
            });
        }
        let tap = if last.is_some_and(|l| t - l <= h.repeat_window_s) { r.tap_count.get(&h.id).copied().unwrap_or(1) + 1 } else { 1 };
        r.last_fire.insert(h.id.clone(), t);
        if h.command(tap).is_none() {
            log(&format!("[hotkey] {} tap {tap}: no command for it -- ignored", h.id));
            return None;
        }
        r.tap_count.insert(h.id.clone(), tap);
        bump(Counter::Hotkey);
        if r.on_fire.is_some() {
            return Some(Action::Fire(OnFireCall(h, tap)));
        }
        if tap > 1 {
            if let Some(&pid) = r.tap_pid.get(&h.id) {
                // The previous tap's whole process group.
                unsafe { libc::kill(-pid, libc::SIGTERM) };
                log(&format!("[hotkey] {} tap {tap}: stopped tap {} (pid {pid})", h.id, tap - 1));
            }
        }
        Some(Action::Run(h, tap))
    });
    match action {
        None => {}
        Some(Action::Fire(OnFireCall(h, tap))) => REG.with(|cell| {
            if let Some(f) = cell.borrow().on_fire.as_ref() {
                f(&h, tap)
            }
        }),
        Some(Action::Choose(h)) => show_chooser(&h),
        Some(Action::Run(h, tap)) => {
            let copy = h.copy_selection && tap == 1;
            run(h, tap, copy)
        }
        Some(Action::Chain(h)) => run_chain(h),
    }
}

/// Runs tap `tap`'s command; `copy`: copy the selection first (a first tap, or a direct press of a later one).
fn run(h: Hotkey, tap: usize, copy: bool) {
    let Some(cmd) = h.command(tap).map(<[String]>::to_vec) else {
        return;
    };
    let front = front_app().1;
    let front = if front.is_empty() {
        "?".to_string()
    } else {
        front
    };
    std::thread::spawn(move || {
        if copy {
            post(KC_C, hk::FLAG_COMMAND);
        }
        let (id, t) = (h.id.clone(), tap);
        let pid = spawn_detached(&cmd, &environment(&h.env), move |st, secs| {
            log(&format!(
                "[hotkey] {id} tap {t} done: {} after {secs:.1} s",
                how(st)
            ))
        });
        if let Some(pid) = pid {
            let id = h.id.clone();
            sys::on_main(move || {
                REG.with(|c| {
                    c.borrow_mut().tap_pid.insert(id.clone(), pid);
                })
            });
        }
        log(&format!(
            "[hotkey] {} ({}) tap {tap} front={front}{} -> {}",
            h.id,
            h.chord.canonical,
            if copy { " copied" } else { "" },
            pid.map(|p| format!("pid {p}"))
                .unwrap_or_else(|| "*** spawn failed ***".into())
        ));
    });
}

// ── Chains (one at a time, on their own thread) ─────────────────────────────

/// One queued chain.
type Chain = Box<dyn FnOnce() + Send>;

fn chain_queue() -> &'static Mutex<mpsc::Sender<Chain>> {
    static Q: OnceLock<Mutex<mpsc::Sender<Chain>>> = OnceLock::new();
    Q.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Chain>();
        std::thread::Builder::new()
            .name("inkwire-hotkey-chain".into())
            .spawn(move || {
                for job in rx {
                    job();
                }
            })
            .expect("hotkey chain thread");
        Mutex::new(tx)
    })
}

fn run_chain(h: Hotkey) {
    let (front_pid, front) = front_app();
    log(&format!(
        "[hotkey] {} ({}) front={} chain: {}",
        h.id,
        h.chord.canonical,
        if front.is_empty() { "?" } else { &front },
        h.steps
            .iter()
            .map(Step::summary)
            .collect::<Vec<_>>()
            .join(" > ")
    ));
    let job = move || {
        let started = Instant::now();
        let (ok, reason) = chain(&h.id, &h.steps, &h.env, &h.apps, front_pid);
        let ms = started.elapsed().as_millis();
        log(&format!(
            "[hotkey] {} chain {}",
            h.id,
            if ok {
                format!("done: {reason} in {ms} ms")
            } else {
                format!("*** FAILED after {ms} ms: {reason} ***")
            }
        ));
        let id = h.id.clone();
        sys::on_main(move || {
            REG.with(|c| {
                c.borrow_mut().chain_running.remove(&id);
            })
        });
    };
    let sent = chain_queue()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .send(Box::new(job));
    if sent.is_err() {
        log("[hotkey] *** the chain thread is gone ***");
    }
}

/// Runs `steps` (blocking, the chain thread). `scope` = the app scope (empty = global);
/// `front_pid` = the front app at the press.
fn chain(
    id: &str,
    steps: &[Step],
    env: &std::collections::BTreeMap<String, String>,
    scope: &BTreeSet<String>,
    front_pid: Option<i32>,
) -> (bool, String) {
    let mut hold = None;
    let mut ours = -1isize;
    let mut failure: Option<String> = None;
    let pb = pasteboard::open(None);
    // The front app now, and why the chain must stop if an app-scoped chain's app has left.
    let moved = |at: &str, when: &str| -> (Option<i32>, Option<String>) {
        let (pid, bundle) = front_app();
        (
            pid,
            (!scope.is_empty() && (pid != front_pid || !scope.contains(&bundle))).then(|| {
                format!(
                    "{when} {at}: the front app changed to {}",
                    if bundle.is_empty() { "?" } else { &bundle }
                )
            }),
        )
    };
    'steps: for (n, step) in steps.iter().enumerate() {
        let at = format!("step #{} ({})", n + 1, step.summary());
        let mut current_pid = front_pid;
        if step.touches_front_app() {
            let (pid, why) = moved(&at, "aborted before");
            if let Some(why) = why {
                failure = Some(why);
                break;
            }
            current_pid = pid;
        }
        match step {
            Step::Key { key, times, gap_ms } => {
                for t in 0..*times {
                    if !post(key.key_code, key.flags) {
                        failure = Some(format!("{at}: could not post the key"));
                        break 'steps;
                    }
                    if t < times - 1 {
                        std::thread::sleep(Duration::from_millis(*gap_ms as u64));
                    }
                }
                std::thread::sleep(Duration::from_secs_f64(KEY_GAP_S));
            }
            Step::Delay(d) => std::thread::sleep(Duration::from_secs_f64(*d)),
            Step::Run { argv, timeout } => {
                let (tx, rx) = mpsc::channel();
                let Some(pid) = spawn_detached(argv, &environment(env), move |st, _| {
                    let _ = tx.send(st);
                }) else {
                    failure = Some(format!("{at}: spawn failed"));
                    break;
                };
                match rx.recv_timeout(Duration::from_secs_f64(*timeout)) {
                    Err(_) => {
                        unsafe { libc::kill(-pid, libc::SIGTERM) };
                        failure = Some(format!(
                            "{at}: still running after {} s -- stopped, rest of the chain dropped",
                            hk::swift_double(*timeout)
                        ));
                        break;
                    }
                    Ok(st) if !st.success() => {
                        failure = Some(format!("{at}: {} -- rest of the chain dropped", how(st)));
                        break;
                    }
                    Ok(_) => {}
                }
            }
            Step::Paste(_) | Step::PasteOutput(_) => {
                let text = match step {
                    Step::Paste(t) => t.clone(),
                    Step::PasteOutput(argv) => {
                        let e = environment(env);
                        let pairs: Vec<(&str, &str)> =
                            e.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
                        let args: Vec<&str> = argv[1..].iter().map(String::as_str).collect();
                        let r = super::run::run_process(
                            &argv[0],
                            &args,
                            None,
                            Duration::from_secs_f64(PASTE_OUTPUT_TIMEOUT_S),
                            Some(&pairs),
                        );
                        let text = String::from_utf8_lossy(&r.stdout).into_owned();
                        if r.status != 0 || r.timed_out || text.is_empty() {
                            failure = Some(format!(
                                "{at}: the command {}{} -- nothing pasted",
                                if r.timed_out {
                                    "timed out".to_string()
                                } else {
                                    format!("exited {}", r.status)
                                },
                                if text.is_empty() {
                                    " with no output"
                                } else {
                                    ""
                                }
                            ));
                            break;
                        }
                        if let (_, Some(why)) = moved(&at, "aborted at") {
                            failure = Some(why);
                            break;
                        }
                        text
                    }
                    _ => unreachable!(),
                };
                if hold.is_none() {
                    match super::snippets_live::keeper().save(SAVE_CAP_BYTES) {
                        Save::Held(h) => {
                            if h.bytes > 8 << 20 {
                                log(&format!(
                                    "[hotkey] {id} clipboard of {} MB held by the keeper [{}]",
                                    h.bytes >> 20,
                                    h.sizes
                                ));
                            }
                            hold = Some(h);
                        }
                        Save::OverCap(sizes) => {
                            failure = Some(format!("{at}: the clipboard is over {} MB -- not pasted rather than lose it [{sizes}]", SAVE_CAP_BYTES >> 20));
                            break;
                        }
                        Save::Failed(why) => {
                            failure = Some(format!(
                                "{at}: {why} -- not pasted rather than lose the clipboard"
                            ));
                            break;
                        }
                    }
                }
                let Some(h) = hold.as_mut() else { break };
                ours = match super::snippets_live::keeper().write(h, &text, &pb, SAVE_CAP_BYTES) {
                    Ok(cc) => cc,
                    Err(why) => {
                        failure = Some(format!("{at}: {why} -- not pasted rather than lose it"));
                        break;
                    }
                };
                if !post(KC_V, hk::FLAG_COMMAND) {
                    failure = Some(format!("{at}: could not post Cmd+V"));
                    break;
                }
                std::thread::sleep(Duration::from_secs_f64(PASTE_SETTLE_S));
            }
            Step::Menu(path) => {
                let Some(pid) = current_pid else {
                    failure = Some(format!("{at}: no front app"));
                    break;
                };
                if let Some(why) = sys::press_menu_item(pid, path) {
                    failure = Some(format!("{at}: {why}"));
                    break;
                }
            }
        }
    }
    if let (true, Some(h)) = (ours != -1, hold.as_ref()) {
        std::thread::sleep(Duration::from_secs_f64(RESTORE_CLIPBOARD_S));
        if let Some(why) = h.restore(ours) {
            log(&format!("[hotkey] {id} clipboard not restored: {why}"));
        }
    }
    match failure {
        Some(f) => (false, f),
        None => (true, format!("{} steps", steps.len())),
    }
}

// ── The chooser ([[hotkey.choice]]) ─────────────────────────────────────────

define_class!(
    /// The chooser menu's target: records which item was picked (its tag).
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "InkwireHotkeyChooserTarget"]
    #[ivars = Cell<isize>]
    struct ChooserTarget;

    impl ChooserTarget {
        #[unsafe(method(pick:))]
        fn pick(&self, item: &NSMenuItem) {
            self.ivars().set(item.tag());
        }
    }

    unsafe impl NSObjectProtocol for ChooserTarget {}
);

fn show_chooser(h: &Hotkey) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let auto = REG.with(|c| c.borrow().auto_pick);
    let picked = if let Some(n) = auto {
        (1..=h.choices.len()).contains(&n).then(|| n - 1)
    } else {
        let previous = NSWorkspace::sharedWorkspace().frontmostApplication();
        let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(&h.name));
        menu.setAutoenablesItems(false);
        let target: Retained<ChooserTarget> = {
            let t = ChooserTarget::alloc(mtm).set_ivars(Cell::new(-1));
            unsafe { msg_send![super(t), init] }
        };
        for (n, c) in h.choices.iter().enumerate() {
            let item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(mtm),
                    &NSString::from_str(&c.label),
                    Some(sel!(pick:)),
                    &NSString::from_str(""),
                )
            };
            unsafe { item.setTarget(Some(&target)) };
            item.setTag(n as isize);
            menu.addItem(&item);
        }
        let app = NSApplication::sharedApplication(mtm);
        // Restored to what it was: the pill may hold .accessory while it is visible.
        let before = app.activationPolicy();
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);
        let _ =
            menu.popUpMenuPositioningItem_atLocation_inView(None, NSEvent::mouseLocation(), None);
        let n = target.ivars().get();
        app.setActivationPolicy(before);
        let picked = (n >= 0).then_some(n as usize);
        if picked.is_none() {
            if let Some(p) = previous {
                #[allow(deprecated)]
                let _ =
                    p.activateWithOptions(objc2_app_kit::NSApplicationActivationOptions::empty());
            }
        }
        picked
    };
    let Some(n) = picked else {
        log(&format!(
            "[hotkey] {} ({}) chooser closed, nothing chosen",
            h.id, h.chord.canonical
        ));
        return;
    };
    let choice = h.choices[n].clone();
    let (id, chord, env) = (h.id.clone(), h.chord.canonical.clone(), environment(&h.env));
    std::thread::spawn(move || {
        let (i2, l2) = (id.clone(), choice.label.clone());
        let pid = spawn_detached(&choice.run, &env, move |st, secs| {
            log(&format!(
                "[hotkey] {i2} choice '{l2}' done: {} after {secs:.1} s",
                how(st)
            ))
        });
        log(&format!(
            "[hotkey] {id} ({chord}) chose '{}' -> {}",
            choice.label,
            pid.map(|p| format!("pid {p}"))
                .unwrap_or_else(|| "*** spawn failed ***".into())
        ));
    });
}

// ── The daemon's hotkeys (startHotkeys) ─────────────────────────────────────

static LAST_DIGEST: Mutex<String> = Mutex::new(String::new());
/// What the last applied set held (dictation-core's last-good rule; None until the first apply).
static LIVE: Mutex<Option<dictation_core::last_good::Snapshot>> = Mutex::new(None);
static ON: AtomicBool = AtomicBool::new(false);

/// Whether the daemon registers hotkeys: always in the real bridge; in a scratch copy only when
/// DICTATION_HOTKEYS_FILE names a file (the live bridge holds the real chords).
pub fn enabled_in_daemon() -> bool {
    !super::cues::scratch() || dictation_core::env::var_os(hk::FILE_ENV).is_some()
}

/// Called at the daemon's start; reloads come from the file watcher (`reload`).
pub fn start_in_daemon() -> Option<String> {
    if !enabled_in_daemon() {
        log("[hotkey] off in a scratch copy (DICTATION_HOTKEYS_FILE names a file to register)");
        return None;
    }
    ON.store(true, Ordering::Relaxed);
    let out = crate::config::get()
        .local_state_dir()
        .join("hotkeys-registered.json");
    sys::on_main(move || REG.with(|c| c.borrow_mut().registry_out = Some(out.clone())));
    reload("start");
    sys::on_main(|| super::secure_input::watch(dropped_under_secure_input));
    Some(hk::file_path())
}

/// The registered chords macOS ignores from the keyboard while Secure Event Input is on, as "id=chord".
fn dropped_under_secure_input() -> Vec<String> {
    REG.with(|c| {
        let r = c.borrow();
        let mut v: Vec<String> = r.active.values().filter(|h| h.chord.dropped_under_secure_input()).map(|h| format!("{}={}", h.id, h.chord.canonical)).collect();
        v.sort();
        v
    })
}

/// Re-reads hotkeys.toml; a valid change is registered on the main thread, an invalid one logged
/// and the current registrations kept. So is a valid one that would leave nothing: the file gone
/// (a deleted file or folder) or no entries where some are live (dictation-core's `last_good`,
/// 2026-12-02: a removed worktree once registered "none" and every hotkey stayed dead for two hours).
/// At the start nothing is live, so missing programs alone do not refuse the file (`parse_for_apply`).
pub fn reload(reason: &str) {
    if !ON.load(Ordering::Relaxed) {
        return;
    }
    let m = match hk::load_merged() {
        Ok(m) => m,
        Err(p) => {
            log(&format!("[hotkey] *** {p} ({reason}) -- keeping the current registrations ***"));
            return;
        }
    };
    let digest = m.digest();
    let mut last = LAST_DIGEST.lock().unwrap_or_else(|e| e.into_inner());
    if *last == digest {
        return;
    }
    for w in &m.warnings {
        log(&format!("[hotkey] {w}"));
    }
    let nothing_live = LIVE.lock().unwrap_or_else(|e| e.into_inner()).is_none();
    match parse_for_apply(&m.text, nothing_live) {
        Err(e) => log(&format!("[hotkey] *** {} is invalid ({reason}) -- keeping the current registrations: {} ***", m.sources.join(" + "), e.join("; "))),
        Ok((hotkeys, missing)) => {
            if !missing.is_empty() {
                let what = missing.join("; ");
                log(&format!("[hotkey] *** {} names programs that are not there ({reason}); nothing was registered yet, so every hotkey is registered and those fail when pressed: {what} ***", m.sources.join(" + ")));
                super::cues::notify("Some hotkeys point at a missing program", &format!("They will fail when pressed; every other hotkey works. Fix hotkeys.toml: {what}"), MISSING_GROUP, None);
                MISSING_SHOWN.store(true, Ordering::Relaxed);
            } else if MISSING_SHOWN.swap(false, Ordering::Relaxed) {
                super::cues::clear_notification(MISSING_GROUP);
            }
            let next = dictation_core::last_good::Snapshot {
                entries: hotkeys.iter().filter(|h| h.enabled).count(),
                own_file: dictation_core::layers::own_file_exists(&crate::config::resolved(dictation_core::layers::Kind::Hotkeys)),
            };
            let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
            if let dictation_core::last_good::Verdict::Keep(why) = dictation_core::last_good::decide(*live, next, &hk::file_path()) {
                log(&format!("[hotkey] *** {why} ({reason}) ***"));
                return;
            }
            if next.entries == 0 {
                log(&format!("[hotkey] *** {} yields no hotkeys ({reason}): none registered ***", hk::file_path()));
            }
            *live = Some(next);
            *last = digest;
            let reason = reason.to_string();
            sys::on_main(move || apply(hotkeys.clone(), &reason));
        }
    }
}

/// The set to register, and the "not an executable file" problems it was registered despite.
///
/// A file with any problem is refused whole and the current registrations are kept. But at the
/// start there is nothing to keep, so a program that is missing (an environment fact, not a typing
/// mistake) would leave every hotkey dead: on 2026-12-04 a removed `~/.local/bin/bun` made three
/// time-stamp entries invalid, and the bridge restarted then registered no hotkey for 48 minutes,
/// Option+S included. So with `nothing_live`, a file whose only problems are missing programs is
/// registered whole and the problems returned; any other problem still refuses it.
const MISSING_GROUP: &str = "dictation-hotkeys-missing";
static MISSING_SHOWN: AtomicBool = AtomicBool::new(false);

fn parse_for_apply(text: &str, nothing_live: bool) -> Result<(Vec<Hotkey>, Vec<String>), Vec<String>> {
    match hk::parse(text, true) {
        Ok(h) => Ok((h, Vec::new())),
        Err(e) if nothing_live && e.iter().all(|p| p.ends_with(" is not an executable file")) => hk::parse(text, false).map(|h| (h, e)),
        Err(e) => Err(e),
    }
}

// ── CLI and probe ───────────────────────────────────────────────────────────

const USAGE: &str = "usage: dictation hotkeys lint|list|export|check|write [--file F]";

/// `path`'s hotkeys; the person's own file (no `--file`) is read merged over the built-in ones,
/// as the daemon registers them.
fn load(path: &str) -> Result<Vec<Hotkey>, Vec<String>> {
    if path == hk::file_path() {
        let m = hk::load_merged().map_err(|p| vec![p.to_string()])?;
        return hk::parse(&m.text, true);
    }
    let text = std::fs::read(path).map_err(|_| vec![format!("{path} unreadable")])?;
    hk::parse(&String::from_utf8_lossy(&text), true)
}

fn emit<T: serde::Serialize>(v: &T) {
    if let Ok(s) = serde_json::to_string(v) {
        println!("{s}");
    }
}

/// `dictation hotkeys lint|list|export|check|write [--file F]`.
pub fn cli(args: &[String]) -> i32 {
    let (mut path, mut verb) = (hk::file_path(), String::new());
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--file" if i + 1 < args.len() => {
                path = args[i + 1].clone();
                i += 1;
            }
            v @ ("lint" | "list" | "export" | "check" | "write") => verb = v.to_string(),
            _ => {
                eprintln!("{USAGE}");
                return 64;
            }
        }
        i += 1;
    }
    match verb.as_str() {
        "" => {
            eprintln!("{USAGE}");
            64
        }
        "export" => match hk::export(&path) {
            Ok(doc) => {
                emit(&doc);
                0
            }
            Err(e) => {
                emit(&hk::WriteResult {
                    errors: e,
                    ..Default::default()
                });
                2
            }
        },
        "check" | "write" => {
            let mut input = String::new();
            let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut input);
            let Ok(doc) = serde_json::from_str::<hk::EditorDocument>(&input) else {
                emit(&hk::WriteResult {
                    errors: vec!["stdin is not an editor document".into()],
                    ..Default::default()
                });
                return 2;
            };
            if verb == "check" {
                let text = std::fs::read_to_string(&path).unwrap_or_else(|_| "schema = 1".into());
                let r = hk::check(&doc, &hk::notes(&text).0);
                emit(&r);
                return if r.ok { 0 } else { 2 };
            }
            let r = hk::write(&doc, &path);
            emit(&r);
            if r.ok {
                0
            } else {
                2
            }
        }
        _ => match load(&path) {
            Err(e) => {
                for m in e {
                    eprintln!("{path}: {m}");
                }
                2
            }
            Ok(hotkeys) => {
                if verb == "lint" {
                    println!(
                        "ok: {} hotkeys enabled, {} disabled ({path})",
                        hotkeys.iter().filter(|h| h.enabled).count(),
                        hotkeys.iter().filter(|h| !h.enabled).count()
                    );
                } else {
                    for h in &hotkeys {
                        println!("{}", h.list_line());
                    }
                }
                0
            }
        },
    }
}

/// `--probe-hotkeys [--file F] [--seconds N] [--run] [--choose N] [--registry-out P]`: registers
/// F's hotkeys as the daemon does, in the app event loop; prints `registered ...`, then `fired <id>
/// <chord> tap=<n>` per press (nothing runs without --run). Exit 0 after N seconds (default 10), 1
/// if a registration failed, 2 if the file is invalid.
pub fn probe(a: &[String]) -> i32 {
    let value = |flag: &str| {
        a.iter()
            .position(|x| x == flag)
            .and_then(|i| a.get(i + 1))
            .cloned()
    };
    let path = value("--file").unwrap_or_else(hk::file_path);
    let seconds = value("--seconds")
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(10.0);
    let run_for_real = a.iter().any(|x| x == "--run");
    let hotkeys = match load(&path) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("invalid: {}", e.join("; "));
            return 2;
        }
    };
    let choose = value("--choose").and_then(|s| s.parse::<usize>().ok());
    let presses = value("--press").unwrap_or_default();
    let registry_out = value("--registry-out").map(PathBuf::from);
    sys::on_main(move || {
        REG.with(|c| {
            let mut r = c.borrow_mut();
            if !run_for_real {
                r.on_fire = Some(Box::new(|h: &Hotkey, tap: usize| {
                    println!("fired {} {} tap={tap}", h.id, h.chord.canonical);
                    let _ = std::io::Write::flush(&mut std::io::stdout());
                }));
            }
            r.auto_pick = choose;
            r.registry_out = registry_out.clone();
        });
        apply(hotkeys.clone(), "probe");
        let failed = REG.with(|c| {
            let r = c.borrow();
            println!(
                "registered {}{}",
                r.registered.join(" "),
                if r.failed.is_empty() {
                    String::new()
                } else {
                    format!(" FAILED {}", r.failed.join(" "))
                }
            );
            !r.failed.is_empty()
        });
        let _ = std::io::Write::flush(&mut std::io::stdout());
        // `--press ID:N,...`: each entry pressed as the trackpad's `presses = N` presses it, in order.
        for p in presses.split(',').filter(|p| !p.is_empty()) {
            let (id, n) = p.rsplit_once(':').unwrap_or((p, "1"));
            let ok = trigger_press(id, "probe", n.parse().unwrap_or(1));
            println!("press {id}:{n} {}", if ok { "ran" } else { "ignored" });
            let _ = std::io::Write::flush(&mut std::io::stdout());
        }
        let _ = sys::add_timer(seconds, 0.0, move || {
            std::process::exit(if failed { 1 } else { 0 })
        });
    });
    super::app::park_main_thread()
}

#[cfg(test)]
mod tests {
    use super::parse_for_apply;

    const OK: &str = "schema = 1\n[[hotkey]]\nid = \"a\"\nkeys = \"opt+s\"\nrun = [\"/bin/echo\"]\n";
    const MISSING: &str = "schema = 1\n[[hotkey]]\nid = \"a\"\nkeys = \"opt+s\"\nrun = [\"/bin/echo\"]\n[[hotkey]]\nid = \"b\"\nkeys = \"opt+d\"\nrun = [\"/nonexistent/item-175/bun\"]\n";

    #[test]
    fn a_missing_program_refuses_a_change_but_not_the_first_set() {
        assert_eq!(parse_for_apply(OK, false).map(|(h, m)| (h.len(), m.len())), Ok((1, 0)));
        // Something is live: refused whole, the current registrations are kept.
        assert!(parse_for_apply(MISSING, false).is_err());
        // Nothing live (the start): every hotkey registered, the missing program reported.
        let (h, m) = parse_for_apply(MISSING, true).expect("registered despite the missing program");
        assert_eq!(h.len(), 2);
        assert_eq!(m.len(), 1);
        assert!(m[0].contains("/nonexistent/item-175/bun"), "{m:?}");
        // Any other problem still refuses the file, even at the start.
        let typo = MISSING.replace("opt+d", "opt+nosuchkey");
        assert!(parse_for_apply(&typo, true).is_err());
    }
}
