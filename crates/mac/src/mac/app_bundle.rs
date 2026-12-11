//! The app bundle (inkwire/packaging/mac/bundle.sh builds it; the Homebrew cask installs it): the same binary as
//! the bare install, as the bundle's main executable `Contents/MacOS/dictation`, in one of two roles.
//!
//! - **The agent**: launchd starts it from the bundle's `Contents/Library/LaunchAgents/<rdns>.plist`, registered
//!   through SMAppService (Apple: "The property list name must correspond to a property list in the calling app's
//!   Contents/Library/LaunchAgents directory"). That plist sets `DICTATION_APP_AGENT=1`; the agent is the resident
//!   bridge, its log appended to the same `~/Library/Logs/dictation.log` the bare install writes (a bundled plist
//!   cannot name a per-user log path, so the agent opens it itself), its settings the same folders.
//! - **The setup**: opened from Finder or `open` (no `DICTATION_APP_AGENT`), it asks for the three grants in turn
//!   (Microphone, Accessibility, Automation of System Events), retires the bare install's LaunchAgent (its plist
//!   kept as `.retired-by-app`, the bare binary and its grants untouched, so `dictation app rollback` can go back),
//!   registers the agent, and says what is left. Every grant is the bundle's: TCC keys a bundle by its identifier
//!   and designated requirement, and the agent and the setup are one code identity.
//!
//! `dictation app status|register|unregister|restart|rollback` are the same steps for a shell, and
//! `--permissions-report FILE` (run through `open -n`, so the app is its own responsible process) writes the
//! grants as TCC answers them to this bundle, for the rehearsal and the doctor.
use super::counters::log;
use super::run::run_process;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2::msg_send;
use objc2_foundation::{NSError, NSString};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use dictation_core::brand::{identity, DISPLAY_NAME};

/// Set by the bundled LaunchAgent plist: this process is the resident agent, not the setup.
pub const AGENT_ENV: &str = "DICTATION_APP_AGENT";

/// The bundle a main executable at `<x>.app/Contents/MacOS/<identity name>` belongs to.
pub fn bundle_of(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let app = contents.parent()?;
    let ok = exe.file_name()? == identity::NAME && macos.file_name()? == "MacOS" && contents.file_name()? == "Contents" && app.extension()? == "app";
    ok.then(|| app.to_path_buf())
}

/// This process's bundle, when it runs as one.
pub fn bundle_root() -> Option<PathBuf> {
    bundle_of(&std::env::current_exe().ok()?.canonicalize().ok()?)
}

/// Whether this process is the bundle's resident agent (decided once: after an uninstall the executable's path
/// no longer resolves, and the agent must still know what it was).
pub fn is_agent() -> bool {
    agent_bundle().is_some()
}

fn agent_bundle() -> Option<&'static PathBuf> {
    static B: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    B.get_or_init(|| if std::env::var(AGENT_ENV).as_deref() == Ok("1") { bundle_root() } else { None }).as_ref()
}

/// The bundle executable's inode when this agent started: a different one later means the app was replaced.
fn start_inode() -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    static I: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *I.get_or_init(|| std::fs::metadata(agent_bundle()?.join("Contents/MacOS").join(identity::NAME)).ok().map(|m| m.ino()))
}

/// Called once when the agent starts, so the inode is the one it was started from.
pub fn note_start() {
    let _ = start_inode();
}

/// Whether the person's Open Anyway applies to the bundle: no quarantine, or Homebrew's carried approval (the
/// quarantine flags' 0x40, set only when the new app satisfies the old one's designated requirement).
fn approved(app: &Path) -> bool {
    let r = run_process("/usr/bin/xattr", &["-p", "com.apple.quarantine", &app.display().to_string()], None, Duration::from_secs(5), None);
    if !r.ok() {
        return true;
    }
    quarantine_approved(&String::from_utf8_lossy(&r.stdout))
}

/// A `com.apple.quarantine` value (`flags;time;agent;uuid`, flags in hex) carries the user-approved flag 0x40.
pub fn quarantine_approved(value: &str) -> bool {
    u32::from_str_radix(value.split(';').next().unwrap_or("").trim(), 16).is_ok_and(|f| f & 0x40 != 0)
}

/// The minute tick's check of the app the agent runs from.
///
/// - **Replaced** (an upgrade: Homebrew moves the new bundle in): launchd cannot respawn this agent from Background
///   Task Management's old record of the bundle ("copy_bundle_path ... Invalid or missing Program", exit 78), and a
///   plain restart fails the same way (rehearsal 2026-12-01). So the agent asks the new app to register its agent
///   again (`open -n -g -a <app> --args app restart`: launched as the app, outside Homebrew's sandbox; it waits for a
///   dictation being recorded to end) and keeps serving until that replaces it. Asked at most once in 10 minutes.
/// - **Gone** two ticks in a row (an uninstall): the agent boots itself out of launchd, so it neither runs on nor
///   is respawned against a missing file. The cask has no `launchctl:` directive because Homebrew runs it on every
///   upgrade too.
pub fn bundle_tick() {
    use std::os::unix::fs::MetadataExt;
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
    static MISSES: AtomicU32 = AtomicU32::new(0);
    static ASKED_AT: AtomicU64 = AtomicU64::new(0);
    let Some(app) = agent_bundle() else { return };
    let exe = app.join("Contents/MacOS").join(identity::NAME);
    match std::fs::metadata(&exe) {
        Ok(m) => {
            MISSES.store(0, Relaxed);
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            if start_inode().is_some_and(|i| i != m.ino()) && now.saturating_sub(ASKED_AT.load(Relaxed)) > 600 {
                ASKED_AT.store(now, Relaxed);
                if !approved(app) {
                    // Signed by another identity (the rehearsal's ad-hoc control): Homebrew did not carry the
                    // person's approval, and the grants do not apply to it either. The person opens it once.
                    log(&format!("[app] {} was replaced by an app not approved yet (another signature): it starts when the person opens it", app.display()));
                    return;
                }
                let app = app.display().to_string();
                log(&format!("[app] {app} was replaced (an upgrade): asking the new app to register its agent again"));
                let r = run_process("/usr/bin/open", &["-n", "-g", "-a", &app, "--args", "app", "restart", "--wait-seconds", "900"], None, Duration::from_secs(15), None);
                if !r.ok() {
                    log(&format!("[app] could not start the new app: {}", r.stderr_text()));
                }
            }
        }
        Err(_) => {
            let n = MISSES.fetch_add(1, Relaxed) + 1;
            log(&format!("[app] {} is missing ({n} minute tick(s) in a row)", exe.display()));
            if n >= 2 {
                log("[app] the app was removed: booting this agent out of launchd");
                let _ = launchctl(&["bootout", &target()]);
                std::process::exit(0);
            }
        }
    }
}

pub fn plist_name() -> String {
    format!("{}.plist", identity::RDNS)
}

/// The bare install's LaunchAgent and where the setup parks it.
pub fn legacy_plist() -> PathBuf {
    crate::config::live_home("Library/LaunchAgents").join(plist_name())
}
pub fn retired_plist() -> PathBuf {
    retired_of(&legacy_plist())
}
fn retired_of(plist: &Path) -> PathBuf {
    let mut p = plist.as_os_str().to_owned();
    p.push(".retired-by-app");
    PathBuf::from(p)
}

fn log_file() -> PathBuf {
    dictation_core::env::var_os("DICTATION_LOG_PATH").map(PathBuf::from).unwrap_or_else(|| crate::config::live_home("Library/Logs/dictation.log"))
}

/// The agent's stdout and stderr onto the log (as launchd's StandardErrorPath does for the bare install), before
/// the first line is logged; the log rotation keeps working because fd 2 is the file.
pub fn redirect_log() {
    use std::os::fd::AsRawFd;
    let path = log_file();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        // SAFETY: dup2 onto the process's own standard descriptors; `f` stays open until both are duplicated.
        unsafe {
            libc::dup2(f.as_raw_fd(), 1);
            libc::dup2(f.as_raw_fd(), 2);
        }
    }
}

// ── SMAppService ─────────────────────────────────────────────────────────────────────────────────────────────────
#[link(name = "ServiceManagement", kind = "framework")]
extern "C" {}

fn service() -> Option<Retained<AnyObject>> {
    let cls = AnyClass::get(c"SMAppService")?;
    let name = NSString::from_str(&plist_name());
    unsafe { msg_send![cls, agentServiceWithPlistName: &*name] }
}

/// SMAppServiceStatus: not-registered, enabled, requires-approval (the person switched it off in Login Items),
/// not-found (no such plist in this bundle).
pub fn agent_status() -> &'static str {
    let Some(s) = service() else { return "unavailable" };
    let v: isize = unsafe { msg_send![&*s, status] };
    match v {
        0 => "not-registered",
        1 => "enabled",
        2 => "requires-approval",
        3 => "not-found",
        _ => "unknown",
    }
}

fn error_text(e: &NSError) -> String {
    format!("{} ({})", e.localizedDescription(), e.code())
}

pub fn register() -> Result<(), String> {
    let s = service().ok_or("SMAppService is not available")?;
    let r: Result<(), Retained<NSError>> = unsafe { msg_send![&*s, registerAndReturnError: _] };
    r.map_err(|e| error_text(&e))
}

pub fn unregister() -> Result<(), String> {
    let s = service().ok_or("SMAppService is not available")?;
    let r: Result<(), Retained<NSError>> = unsafe { msg_send![&*s, unregisterAndReturnError: _] };
    r.map_err(|e| error_text(&e))
}

fn open_login_items() {
    if let Some(cls) = AnyClass::get(c"SMAppService") {
        let _: () = unsafe { msg_send![cls, openSystemSettingsLoginItems] };
    }
}

// ── launchd ──────────────────────────────────────────────────────────────────────────────────────────────────────
fn uid() -> u32 {
    unsafe { libc::getuid() }
}
fn target() -> String {
    format!("gui/{}/{}", uid(), identity::RDNS)
}
fn launchctl(args: &[&str]) -> (bool, String) {
    let r = run_process("/bin/launchctl", args, None, Duration::from_secs(15), None);
    (r.status == 0, format!("{}{}", String::from_utf8_lossy(&r.stdout), String::from_utf8_lossy(&r.stderr)))
}

/// What holds the label in launchd. SMAppService's job has no `program =` line: it names `program identifier =
/// Contents/MacOS/...` and `parent bundle identifier =`, resolved through Background Task Management at each spawn;
/// the bare install's has `program = <path>`.
#[derive(Debug, PartialEq)]
pub enum Job {
    None,
    App { running: bool },
    Bare(String),
}

pub fn parse_job(print: &str) -> Job {
    let mut program = None;
    let mut app = false;
    let mut running = false;
    for l in print.lines().map(str::trim) {
        if let Some(p) = l.strip_prefix("program = ") {
            program.get_or_insert_with(|| p.to_string());
        }
        if l.starts_with("parent bundle identifier = ") || l == "managed_by = com.apple.xpc.ServiceManagement" {
            app = true;
        }
        if l == "state = running" {
            running = true;
        }
    }
    match (app, program) {
        (true, _) => Job::App { running },
        (false, Some(p)) => Job::Bare(p),
        (false, None) => Job::None,
    }
}

pub fn job() -> Job {
    let (ok, out) = launchctl(&["print", &target()]);
    if ok {
        parse_job(&out)
    } else {
        Job::None
    }
}

/// The bare install's agent booted out and its plist parked, so the label is free for the bundle's agent. The
/// bare binary, its folder and its grants are left as they are (the rollback). None when there was none.
pub fn retire_legacy() -> Result<Option<String>, String> {
    let legacy = legacy_plist();
    if !legacy.exists() {
        return Ok(None);
    }
    if matches!(job(), Job::Bare(_)) {
        let (ok, out) = launchctl(&["bootout", &target()]);
        if !ok && matches!(job(), Job::Bare(_)) {
            return Err(format!("launchctl bootout {} failed: {}", target(), out.trim()));
        }
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while matches!(job(), Job::Bare(_)) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
    }
    std::fs::rename(&legacy, retired_plist()).map_err(|e| format!("could not park {}: {e}", legacy.display()))?;
    Ok(Some(format!("the bare install's agent was stopped; its plist is kept as {}", retired_plist().display())))
}

/// How long a registration keeps trying (see register_and_start).
pub const REGISTER_BUDGET: Duration = Duration::from_secs(300);

/// The agent (re)registered and seen running. Background Task Management keeps one record per app and resolves the
/// agent's program through it at every spawn. Learned in the 2026-12-01 rehearsal, each the cause of an agent that
/// was registered and never started ("copy_bundle_path ... Invalid or missing Program" or "Unable to get updated
/// LWCR", exit 78):
/// - once Homebrew has replaced the bundle (an upgrade, or an uninstall and a reinstall) the record points at the old
///   one, and registering again reuses it, so the agent is unregistered first, which drops it;
/// - within one process the framework keeps the record it first saw (through a status read, an unregister or a
///   register), and so do its child processes, so an unregister and a register reuse the stale record even 5 s
///   apart: each runs in a separate launch of the app (`open -n`), and this process makes no SMAppService call;
/// - SMAppService's status is not evidence: it said `enabled` for an agent never registered while the bare
///   install's plist held the label; only launchd's `state = running` is.
///
/// - and the failure is transient: right after Homebrew moves a bundle in, the same sequence fails for a minute or
///   two and then succeeds (rehearsal: failures 40 s and 90 s after an install or upgrade, successes after 2 min),
///   so attempts repeat, 10 s apart, until `budget` is spent.
///
/// Each attempt is logged to the bridge's log (an instance launched through `open` has no terminal).
pub fn register_and_start(budget: Duration) -> Result<String, String> {
    let started = Instant::now();
    let mut last = String::new();
    let mut attempt = 0;
    while attempt == 0 || started.elapsed() < budget {
        if attempt > 0 {
            std::thread::sleep(Duration::from_secs(10));
        }
        attempt += 1;
        if attempt > 1 || matches!(job(), Job::App { .. }) {
            if let Err(e) = in_child("unregister") {
                last = format!("could not unregister the old background agent: {e}");
                append_log(&format!("[app] attempt {attempt}: {last}"));
            }
            let _ = launchctl(&["bootout", &target()]);
            let deadline = Instant::now() + Duration::from_secs(5);
            while job() != Job::None && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(200));
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        if let Err(e) = in_child("register-now") {
            last = format!("could not register the background agent: {e}");
            append_log(&format!("[app] attempt {attempt}: {last}"));
            continue;
        }
        let deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < deadline {
            if job() == (Job::App { running: true }) {
                let m = format!("background agent running ({}) after {attempt} attempt(s), {} s", target(), started.elapsed().as_secs());
                append_log(&format!("[app] {m}"));
                return Ok(m);
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        last = format!("the background agent was registered but did not start ({:?})", job());
        append_log(&format!("[app] attempt {attempt}: {last}"));
    }
    Err(last)
}

/// One line appended to the bridge's log, from a process whose stderr is not that file.
fn append_log(msg: &str) {
    use std::io::Write;
    let stamp = std::process::Command::new("/bin/date").arg("+%Y-%m-%d %H:%M:%S").output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(log_file()) {
        let _ = writeln!(f, "{stamp}  {msg}");
    }
}

/// `dictation app <verb>` (unregister or register-now) in a fresh instance of the app, launched through `open -n`,
/// then launchd watched for the result. Only that worked in the rehearsal: an unregister and a register made by this
/// process, or by child processes of it, kept handing launchd the stale record, while two separate launches of the
/// app (one to unregister, one to register) made a fresh record every time; and a child of a shell is refused.
fn in_child(verb: &str) -> Result<(), String> {
    let app = bundle_root().ok_or("this binary is not inside an app bundle")?.display().to_string();
    let o = run_process("/usr/bin/open", &["-n", "-g", "-a", &app, "--args", "app", verb], None, Duration::from_secs(30), None);
    if !o.ok() {
        return Err(format!("open -n {app} failed: {}", o.stderr_text()));
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let done = match verb {
            "unregister" => job() == Job::None,
            _ => matches!(job(), Job::App { .. }),
        };
        if done {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!("app {verb}: launchd shows {:?} after 10 s", job()));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Restart the agent on the binary now in the bundle (after an upgrade replaced it), waiting first for a
/// dictation being recorded to end (at most `wait`). Only the app's own agent is touched.
pub fn restart(wait: Duration) -> Result<String, String> {
    match job() {
        Job::None => return Ok("the agent is not loaded: nothing to restart (open the app once to set it up)".into()),
        Job::Bare(p) => return Ok(format!("the label runs the bare install ({p}): left alone")),
        Job::App { .. } => {}
    }
    let dir = crate::config::live_home("Library/Caches").join(identity::RDNS).join("gpt-dictate");
    let deadline = Instant::now() + wait;
    while recording_now(&dir) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_secs(2));
    }
    if recording_now(&dir) {
        return Err(format!("a dictation is still recording after {} s: not restarting", wait.as_secs()));
    }
    register_and_start(REGISTER_BUDGET)
}

/// A WAV written in the last 30 s (a dictation is being recorded).
fn recording_now(dir: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else { return false };
    rd.flatten().any(|e| {
        e.path().extension().is_some_and(|x| x == "wav") && e.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).is_some_and(|d| d < Duration::from_secs(30))
    })
}

/// Back to the bare install: the bundle's agent unregistered, the parked plist put back and bootstrapped.
pub fn rollback() -> Result<String, String> {
    if let Err(e) = in_child("unregister") {
        if matches!(job(), Job::App { .. }) {
            return Err(format!("could not unregister the background agent ({e}); open the app once and run this again"));
        }
    }
    if matches!(job(), Job::App { .. }) {
        let _ = launchctl(&["bootout", &target()]);
    }
    let retired = retired_plist();
    if !retired.exists() {
        return Ok(format!("the bundle's agent is unregistered; no parked plist at {} to put back", retired.display()));
    }
    std::fs::rename(&retired, legacy_plist()).map_err(|e| format!("could not restore {}: {e}", legacy_plist().display()))?;
    let domain = format!("gui/{}", uid());
    let legacy = legacy_plist();
    let (ok, out) = launchctl(&["bootstrap", &domain, &legacy.display().to_string()]);
    if !ok {
        return Err(format!("restored {} but launchctl bootstrap failed: {}", legacy.display(), out.trim()));
    }
    Ok(format!("back on the bare install ({}); the bundle can be removed", legacy.display()))
}

// ── The grants, as TCC answers them for this process ─────────────────────────────────────────────────────────────
#[repr(C)]
struct AEDesc {
    descriptor_type: u32,
    data_handle: *mut c_void,
}
#[link(name = "CoreServices", kind = "framework")]
extern "C" {
    fn AECreateDesc(type_code: u32, data: *const c_void, size: isize, result: *mut AEDesc) -> i16;
    fn AEDisposeDesc(desc: *mut AEDesc) -> i16;
    fn AEDeterminePermissionToAutomateTarget(target: *const AEDesc, class: u32, id: u32, ask: u8) -> i32;
}
#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    static kAXTrustedCheckOptionPrompt: *const c_void;
    static kCFBooleanTrue: *const c_void;
    static kCFTypeDictionaryKeyCallBacks: u8;
    static kCFTypeDictionaryValueCallBacks: u8;
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> u8;
    fn CFDictionaryCreate(alloc: *const c_void, keys: *const *const c_void, values: *const *const c_void, n: isize, kcb: *const u8, vcb: *const u8) -> *const c_void;
    fn CFRelease(p: *const c_void);
}

/// The app the bridge automates: the VNC tier's fallback types through System Events (vnc.rs).
pub const AUTOMATION_TARGET: &str = "com.apple.systemevents";

/// AEDeterminePermissionToAutomateTarget for System Events, any event: granted, denied, not-determined (asking
/// would prompt), not-running (the target must run for TCC to answer), or the OSStatus.
pub fn automation_status(ask: bool) -> String {
    let id = AUTOMATION_TARGET.as_bytes();
    let mut desc = AEDesc { descriptor_type: 0, data_handle: std::ptr::null_mut() };
    // SAFETY: AECreateDesc copies `id` into a descriptor we dispose of below.
    let err = unsafe { AECreateDesc(u32::from_be_bytes(*b"bund"), id.as_ptr().cast(), id.len() as isize, &mut desc) };
    if err != 0 {
        return format!("error:{err}");
    }
    let wild = u32::from_be_bytes(*b"****");
    let s = unsafe { AEDeterminePermissionToAutomateTarget(&desc, wild, wild, ask as u8) };
    unsafe { AEDisposeDesc(&mut desc) };
    match s {
        0 => "granted".into(),
        -1743 => "denied".into(),
        -1744 => "not-determined".into(),
        -600 => "not-running".into(),
        n => format!("error:{n}"),
    }
}

/// AXIsProcessTrustedWithOptions with the prompt: macOS shows its own Accessibility dialog and lists the app
/// (switched off) in System Settings.
fn ax_prompt() -> bool {
    unsafe {
        let keys = [kAXTrustedCheckOptionPrompt];
        let values = [kCFBooleanTrue];
        let d = CFDictionaryCreate(std::ptr::null(), keys.as_ptr(), values.as_ptr(), 1, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
        let t = AXIsProcessTrustedWithOptions(d);
        if !d.is_null() {
            CFRelease(d);
        }
        t != 0
    }
}

fn start_system_events() {
    let _ = run_process("/usr/bin/open", &["-g", "-j", "-b", AUTOMATION_TARGET], None, Duration::from_secs(10), None);
    let deadline = Instant::now() + Duration::from_secs(5);
    while automation_status(false) == "not-running" && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// One line for the log and the doctor.
pub fn permissions_line() -> String {
    format!(
        "[app] bundle {} agent={} accessibility={} microphone={} automation={}",
        bundle_root().map(|p| p.display().to_string()).unwrap_or_else(|| "-".into()),
        agent_status(),
        if super::sys::ax_trusted() { "granted" } else { "not-granted" },
        super::sys::microphone_status(),
        automation_status(false)
    )
}

fn report_json() -> serde_json::Value {
    serde_json::json!({
        "bundle": bundle_root().map(|p| p.display().to_string()),
        "version": super::daemon::version(),
        "agent": agent_status(),
        "agent_job": format!("{:?}", job()),
        "accessibility": super::sys::ax_trusted(),
        "microphone": super::sys::microphone_status(),
        "automation": automation_status(false),
    })
}

// ── The setup's dialogs ──────────────────────────────────────────────────────────────────────────────────────────
fn alert(title: &str, text: &str, buttons: &[&str]) -> usize {
    let Some(cls) = AnyClass::get(c"NSAlert") else { return 0 };
    let a: Retained<AnyObject> = unsafe { msg_send![cls, new] };
    unsafe {
        let _: () = msg_send![&*a, setMessageText: &*NSString::from_str(title)];
        let _: () = msg_send![&*a, setInformativeText: &*NSString::from_str(text)];
        for b in buttons {
            let _: *mut AnyObject = msg_send![&*a, addButtonWithTitle: &*NSString::from_str(b)];
        }
    }
    activate();
    let r: isize = unsafe { msg_send![&*a, runModal] };
    (r - 1000).max(0) as usize
}

fn activate() {
    if let Some(mtm) = objc2::MainThreadMarker::new() {
        #[allow(deprecated)]
        objc2_app_kit::NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    }
}

/// Runs the main run loop in short slices until `done` or `limit`: the system's prompts answer asynchronously.
fn spin_until(limit: Duration, done: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    while !done() {
        if Instant::now() >= deadline {
            return false;
        }
        unsafe { objc2_core_foundation::CFRunLoop::run_in_mode(objc2_core_foundation::kCFRunLoopDefaultMode, 0.2, false) };
    }
    true
}

fn open_settings(pane: &str) {
    let url = format!("x-apple.systempreferences:com.apple.preference.security?{pane}");
    let _ = run_process("/usr/bin/open", &[&url], None, Duration::from_secs(10), None);
}

/// How long the setup waits, with no window of its own on screen, for a person working in System Settings.
const SETTINGS_WAIT: Duration = Duration::from_secs(300);

/// Our explanation only when the system's own prompt did not end in a grant, and never on top of System Settings:
/// "Open settings" opens the pane and the setup waits there without a window (an app-modal alert floats above
/// every window, so a re-shown alert covered the very switch it asked for: rehearsal, 2026-12-01).
fn until_granted(granted: &dyn Fn() -> bool, title: &str, text: &str, pane: &str) {
    while !granted() {
        match alert(title, text, &["Open settings", "Check again", "Skip"]) {
            0 => {
                open_settings(pane);
                spin_until(SETTINGS_WAIT, granted);
            }
            2 => return,
            _ => {}
        }
    }
}

fn microphone_step() {
    if super::sys::microphone_status() == "not-determined" {
        super::sys::request_microphone(|_| {});
        spin_until(Duration::from_secs(180), || super::sys::microphone_status() != "not-determined");
    }
    until_granted(
        &|| super::sys::microphone_status() == "authorized",
        &format!("{DISPLAY_NAME} needs the microphone"),
        &format!("{DISPLAY_NAME} records only while you dictate (double-tap Left Option). Turn {DISPLAY_NAME} on under Privacy & Security > Microphone."),
        "Privacy_Microphone",
    );
}

fn accessibility_step() {
    if super::sys::ax_trusted() {
        return;
    }
    // The system's dialog (Open System Settings / Deny) lists the app, switched off; the person switches it on.
    ax_prompt();
    spin_until(SETTINGS_WAIT, super::sys::ax_trusted);
    until_granted(
        &super::sys::ax_trusted,
        &format!("Turn on {DISPLAY_NAME} in Accessibility"),
        &format!("{DISPLAY_NAME} listens for the double tap of Left Option and types your text where you are working, which macOS allows only to apps switched on in Privacy & Security > Accessibility (macOS may ask for your password)."),
        "Privacy_Accessibility",
    );
}

fn automation_step() {
    start_system_events();
    if automation_status(false) == "granted" {
        return;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(automation_status(true));
    });
    spin_until(Duration::from_secs(180), || rx.try_recv().is_ok());
    until_granted(
        &|| automation_status(false) == "granted",
        &format!("Allow {DISPLAY_NAME} to control System Events"),
        &format!("When a remote screen cannot take typed text, {DISPLAY_NAME} types it through System Events. Switch System Events on under {DISPLAY_NAME} in Privacy & Security > Automation."),
        "Privacy_Automation",
    );
}

fn agent_step() -> String {
    let mut notes = Vec::new();
    match retire_legacy() {
        Ok(Some(n)) => notes.push(n),
        Ok(None) => {}
        Err(e) => return format!("could not stop the earlier install: {e}"),
    }
    // Registered fresh, or (reopened, perhaps after a grant changed) registered again so the agent starts with the
    // grants it has now. By a separate launch of the app, which keeps trying for REGISTER_BUDGET while this window
    // closes: right after an install the registration can take a minute or two (register_and_start).
    if let Some(app) = bundle_root() {
        let app = app.display().to_string();
        let r = run_process("/usr/bin/open", &["-n", "-g", "-a", &app, "--args", "app", "register"], None, Duration::from_secs(15), None);
        if !r.ok() {
            notes.push(format!("could not start the background agent's registration: {}", r.stderr_text()));
        }
    }
    if spin_until(Duration::from_secs(25), || job() == (Job::App { running: true })) {
        notes.push("background agent: running".into());
    } else {
        notes.push("background agent: starting (right after an install this can take a minute or two)".into());
    }
    if agent_status() == "requires-approval" {
        let r = alert(
            &format!("Allow {DISPLAY_NAME} in Login Items"),
            &format!("{DISPLAY_NAME}'s background agent is switched off in System Settings > General > Login Items & Extensions. Switch it on there so dictation works now and after every login."),
            &["Open Login Items", "Later"],
        );
        if r == 0 {
            open_login_items();
            spin_until(Duration::from_secs(120), || agent_status() == "enabled");
        }
    }
    notes.join("\n")
}

fn mark(ok: bool) -> &'static str {
    if ok {
        "on"
    } else {
        "OFF"
    }
}

/// The setup, as opened from Finder: the grants in turn, the agent, then what is left.
pub fn setup() -> i32 {
    let Some(mtm) = objc2::MainThreadMarker::new() else { return 70 };
    let app = objc2_app_kit::NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(objc2_app_kit::NSApplicationActivationPolicy::Accessory);
    app.finishLaunching();
    // No SMAppService call here: this process must not see the agent's record before its children change it.
    let first = !super::sys::ax_trusted() || super::sys::microphone_status() != "authorized" || job() != (Job::App { running: true });
    if first {
        let r = alert(
            &format!("Set up {DISPLAY_NAME}"),
            &format!(
                "{DISPLAY_NAME} needs three permissions, asked in turn: Microphone (to record while you dictate), Accessibility (to hear the double tap of Left Option and type the text) and Automation of System Events (a typing fallback). Then it starts in the background and at every login.\n\nmacOS warned the first time you opened {DISPLAY_NAME} because it is signed by its makers but not notarised by Apple; you allowed it with Open Anyway in System Settings > Privacy & Security. Updates signed the same way keep that approval and these permissions."
            ),
            &["Continue", "Quit"],
        );
        if r != 0 {
            return 0;
        }
    }
    microphone_step();
    accessibility_step();
    automation_step();
    let agent = agent_step();
    let signed_in = super::gpt::codex_home().join("auth.json").exists();
    let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
    let mut text = format!(
        "Microphone: {}\nAccessibility: {}\nAutomation (System Events): {}\n{agent}",
        mark(super::sys::microphone_status() == "authorized"),
        mark(super::sys::ax_trusted()),
        mark(automation_status(false) == "granted")
    );
    if !signed_in {
        text.push_str(&format!("\n\nSign in to your ChatGPT account once, in Terminal:\n\"{exe}\" gpt-dictate login"));
    }
    text.push_str("\n\nDouble-tap Left Option to dictate; double-tap again to stop.");
    alert(&format!("{DISPLAY_NAME} is set up"), &text, &["Done"]);
    log(&permissions_line());
    0
}

const USAGE: &str = "usage: dictation app status [--json] | register | unregister | register-now | restart [--wait-seconds N] | rollback";

/// `dictation app <verb>`: the setup's steps from a shell (Homebrew's postflight runs `restart`).
pub fn cli(args: &[String]) -> i32 {
    let say = |r: Result<String, String>| match r {
        Ok(m) => {
            println!("{m}");
            0
        }
        Err(e) => {
            eprintln!("dictation app: {e}");
            1
        }
    };
    if bundle_root().is_none() && args.first().map(String::as_str) != Some("status") {
        eprintln!("dictation app: this binary is not inside an app bundle");
        return 2;
    }
    match args.first().map(String::as_str) {
        Some("status") if args.len() == 1 => {
            println!("{}", permissions_line());
            0
        }
        Some("status") if args.len() == 2 && args[1] == "--json" => {
            println!("{}", report_json());
            0
        }
        Some("register") if args.len() == 1 => say(retire_legacy().and_then(|n| register_and_start(REGISTER_BUDGET).map(|m| format!("{}{m}", n.map(|n| n + "\n").unwrap_or_default())))),
        Some("unregister") if args.len() == 1 => say(unregister().map(|()| "unregistered".to_string())),
        // The raw register, for register_and_start's child process; a person uses `register`.
        Some("register-now") if args.len() == 1 => say(register().map(|()| "registered".to_string())),
        Some("restart") => {
            let wait = match args.get(1..) {
                Some([]) => 900,
                Some([f, n]) if f == "--wait-seconds" => match n.parse() {
                    Ok(n) => n,
                    Err(_) => return super::usage(USAGE),
                },
                _ => return super::usage(USAGE),
            };
            say(restart(Duration::from_secs(wait)))
        }
        Some("rollback") if args.len() == 1 => say(rollback()),
        _ => super::usage(USAGE),
    }
}

/// `--permissions-report FILE`: the grants as TCC answers them to this process, as JSON, no dialog. Run it with
/// `open -n -a <bundle> --args --permissions-report FILE` so the bundle is its own responsible process (from a
/// shell, TCC would answer for the shell). System Events is started first so Automation can be answered.
pub fn permissions_report(file: &str) -> i32 {
    start_system_events();
    let text = format!("{}\n", report_json());
    match std::fs::write(file, text) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("--permissions-report: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_of_main_executable_only() {
        let name = identity::NAME;
        assert_eq!(bundle_of(Path::new(&format!("/Applications/X.app/Contents/MacOS/{name}"))), Some(PathBuf::from("/Applications/X.app")));
        assert_eq!(bundle_of(Path::new(&format!("/Users/example/Applications/Y Z.app/Contents/MacOS/{name}"))), Some(PathBuf::from("/Users/example/Applications/Y Z.app")));
        assert_eq!(bundle_of(Path::new(&format!("/Users/example/Library/Application Support/{name}/{name}"))), None);
        assert_eq!(bundle_of(Path::new("/Applications/X.app/Contents/MacOS/other")), None);
        assert_eq!(bundle_of(Path::new(&format!("/Applications/X/Contents/MacOS/{name}"))), None);
        assert_eq!(bundle_of(Path::new(&format!("/Applications/X.app/Contents/Resources/{name}"))), None);
    }

    #[test]
    fn launchctl_print_parsed() {
        let app = "gui/501/x = {\n\tactive count = 0\n\tmanaged_by = com.apple.xpc.ServiceManagement\n\tstate = spawn scheduled\n\tprogram identifier = Contents/MacOS/dictation (mode: 2)\n\tparent bundle identifier = com.vanjobber.dictation\n\tresource coalition = {\n\t\tstate = active\n\t}\n}";
        assert_eq!(parse_job(app), Job::App { running: false });
        assert_eq!(parse_job(&app.replace("spawn scheduled", "running")), Job::App { running: true });
        let bare = "gui/501/x = {\n\tstate = running\n\tprogram = /Users/example/Library/Application Support/dictation/dictation\n\targuments = {\n\t}\n}";
        assert_eq!(parse_job(bare), Job::Bare("/Users/example/Library/Application Support/dictation/dictation".into()));
        assert_eq!(parse_job(""), Job::None);
    }

    #[test]
    fn quarantine_flags() {
        // Seen in the rehearsal: 0181 after a fresh install or a signer change, 01c1 after Homebrew carried the approval.
        assert!(!quarantine_approved("0181;6b0f7c03;Homebrew Cask;D06EEC38"));
        assert!(quarantine_approved("01c1;6b0f88fc;Homebrew Cask;2A20939B"));
        assert!(!quarantine_approved("garbage"));
    }

    #[test]
    fn plist_names() {
        assert_eq!(plist_name(), format!("{}.plist", identity::RDNS));
        // retired_plist() itself names the live LaunchAgents folder, which the test tripwire refuses.
        assert_eq!(retired_of(Path::new("/x/LaunchAgents/a.plist")), PathBuf::from("/x/LaunchAgents/a.plist.retired-by-app"));
    }
}
