//! The app bundle (inkwire/packaging/mac/bundle.sh builds it; the Homebrew cask installs it): the same binary as
//! the bare install, as the bundle's main executable `Contents/MacOS/dictation`, in one of two roles.
//!
//! - **The agent**: launchd starts it from the bundle's `Contents/Library/LaunchAgents/<rdns>.agent.plist`,
//!   registered through SMAppService (Apple: "The property list name must correspond to a property list in the
//!   calling app's Contents/Library/LaunchAgents directory"). Its label is its own, never the bare install's `<rdns>`
//!   (see `agent_label`). That plist sets `DICTATION_APP_AGENT=1`; the agent is the resident bridge, its log appended
//!   to the same `~/Library/Logs/dictation.log` the bare install writes (a bundled plist cannot name a per-user log
//!   path, so the agent opens it itself), its settings the same folders. Started while the install it replaces still
//!   runs, it waits in `standby` until that one exits.
//! - **The setup**: opened from Finder or `open` (no `DICTATION_APP_AGENT`), it asks for the three grants in turn
//!   (Microphone, Accessibility, Automation of System Events), then hands the dictation over to the agent
//!   (`hand_over`: make before break; the bare install's plist is kept as `.retired-by-app`, the bare binary and its
//!   grants untouched, so `dictation app rollback` can go back), and says what is left. Every grant is the bundle's:
//!   TCC keys a bundle by its identifier and designated requirement, and the agent and the setup are one code identity.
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

/// Called once when the agent starts, so the inode is the one it was started from, and the labels are the ones of the
/// bundle it was started from (after an uninstall the bundle no longer resolves).
pub fn note_start() {
    let _ = start_inode();
    let _ = bundle_id();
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

// ── Labels ───────────────────────────────────────────────────────────────────────────────────────────────────────
/// The bundle's own identifier (CFBundleIdentifier), read once (`note_start` reads it at the agent's start, before an
/// upgrade or an uninstall can take the bundle away), from the bundle the agent role was decided from. The product's
/// is brand.toml's rdns; a scratch copy of the bundle under another identifier gets labels, plists and a handover lock
/// of its own (tool/test-app-handover.sh), never the product's. brand.toml's rdns stands in only outside any bundle (a
/// test, the bare binary): inside one whose identifier cannot be read (its path gone mid-replace) the process exits 70
/// (launchd starts the agent again 10 s later) rather than guess, since a guess could name another install's labels.
fn bundle_id() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        let Some(app) = agent_bundle().cloned().or_else(bundle_root) else { return identity::RDNS.to_string() };
        // The file itself, not NSBundle: when the running executable is not the bundle's CFBundleExecutable,
        // CoreFoundation answers for the path from the executable's embedded Info.plist, which names no identifier.
        let info = app.join("Contents/Info.plist").display().to_string();
        let r = run_process("/usr/bin/plutil", &["-extract", "CFBundleIdentifier", "raw", "-o", "-", &info], None, Duration::from_secs(5), None);
        let id = String::from_utf8_lossy(&r.stdout).trim().to_string();
        match (r.ok() && !id.is_empty()).then_some(id) {
            Some(id) => id,
            None => {
                log(&format!("[app] cannot read the bundle identifier of {}: exiting 70", app.display()));
                std::process::exit(70);
            }
        }
    })
}

/// What the app agent's label adds to the bundle identifier.
pub const AGENT_SUFFIX: &str = ".agent";

/// The bare install's label (`~/Library/LaunchAgents/<bundle id>.plist`), which the app agents of 6.13.x held too.
pub fn bare_label() -> String {
    bundle_id().to_string()
}

/// The app agent's own label, never the bare install's. Background Task Management keeps a record per label
/// (`identifier=8.<label>`), and a register binds to an existing record: with one label for both, the app's register
/// was bound to the bare plist's legacy-agent record and launchd never spawned the agent until BTM's garbage
/// collection dropped that record (a developer's Mac, 2026-12-12: 62 s, four attempts). With its own label the agent registers
/// and runs at once, beside the bare job, so the bare job is stopped only after the agent is seen running (hand_over).
pub fn agent_label() -> String {
    format!("{}{AGENT_SUFFIX}", bundle_id())
}

/// The agent's plist in the bundle, `Contents/Library/LaunchAgents/<agent label>.plist`.
pub fn plist_name() -> String {
    format!("{}.plist", agent_label())
}

/// The 6.13.x agent's plist (its label the bundle identifier), kept in the bundle only so this version can unregister
/// that agent: SMAppService refuses to unregister a plist the bundle no longer has ("Invalid argument", 22; spike
/// 2026-12-12). Never registered.
pub fn retired_agent_plist_name() -> String {
    format!("{}.plist", bundle_id())
}

/// The bare install's LaunchAgent and where the handover parks it.
pub fn legacy_plist() -> PathBuf {
    crate::config::live_home("Library/LaunchAgents").join(format!("{}.plist", bare_label()))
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

fn service(plist: &str) -> Option<Retained<AnyObject>> {
    let cls = AnyClass::get(c"SMAppService")?;
    let name = NSString::from_str(plist);
    unsafe { msg_send![cls, agentServiceWithPlistName: &*name] }
}

/// SMAppServiceStatus of the agent: not-registered, enabled, requires-approval (the person switched it off in Login
/// Items), not-found (no such plist in this bundle).
pub fn agent_status() -> &'static str {
    let Some(s) = service(&plist_name()) else { return "unavailable" };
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

pub fn register(plist: &str) -> Result<(), String> {
    let s = service(plist).ok_or("SMAppService is not available")?;
    let r: Result<(), Retained<NSError>> = unsafe { msg_send![&*s, registerAndReturnError: _] };
    r.map_err(|e| error_text(&e))
}

pub fn unregister(plist: &str) -> Result<(), String> {
    let s = service(plist).ok_or("SMAppService is not available")?;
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
fn domain() -> String {
    format!("gui/{}", uid())
}
fn target_of(label: &str) -> String {
    format!("{}/{label}", domain())
}
/// The app agent's launchd target.
fn target() -> String {
    target_of(&agent_label())
}
fn launchctl(args: &[&str]) -> (bool, String) {
    let r = run_process("/bin/launchctl", args, None, Duration::from_secs(15), None);
    (r.status == 0, format!("{}{}", String::from_utf8_lossy(&r.stdout), String::from_utf8_lossy(&r.stderr)))
}

/// What holds a label in launchd. SMAppService's job has no `program =` line: it names `program identifier =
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

/// The job's process (`pid = N`, printed only while it runs).
pub fn parse_pid(print: &str) -> Option<i32> {
    print.lines().map(str::trim).find_map(|l| l.strip_prefix("pid = ")).and_then(|p| p.trim().parse().ok())
}

fn print_of(label: &str) -> Option<String> {
    let (ok, out) = launchctl(&["print", &target_of(label)]);
    ok.then_some(out)
}
pub fn job_of(label: &str) -> Job {
    print_of(label).map(|p| parse_job(&p)).unwrap_or(Job::None)
}
fn pid_of(label: &str) -> Option<i32> {
    print_of(label).and_then(|p| parse_pid(&p))
}
/// The app agent's job.
pub fn job() -> Job {
    job_of(&agent_label())
}

/// What held the dictation before this version's agent: nothing, the bare install, or a 6.13.x app agent (both on
/// the bare label).
#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Earlier {
    None,
    Bare,
    OldAgent,
}

pub fn earlier_of(bare: &Job) -> Earlier {
    match bare {
        Job::None => Earlier::None,
        Job::Bare(_) => Earlier::Bare,
        Job::App { .. } => Earlier::OldAgent,
    }
}

fn earlier_name(e: Earlier) -> &'static str {
    match e {
        Earlier::None => "nothing",
        Earlier::Bare => "the bare install",
        Earlier::OldAgent => "the earlier app's agent",
    }
}

/// The parked plist of the bare install moved aside once this app's agent serves. None when there is none.
fn park_legacy() -> Option<String> {
    let legacy = legacy_plist();
    if !legacy.exists() {
        return None;
    }
    Some(match std::fs::rename(&legacy, retired_plist()) {
        Ok(()) => format!("the bare install's plist is kept as {}", retired_plist().display()),
        Err(e) => format!("could not park {}: {e} (it would start the bare install again at the next login, beside the agent, which then waits)", legacy.display()),
    })
}

/// The bare install started again from its plist, put back first when parked.
fn restore_bare() -> Result<String, String> {
    let legacy = legacy_plist();
    if !legacy.exists() {
        let retired = retired_plist();
        if !retired.exists() {
            return Err(format!("no bare install to go back to ({} is not there)", legacy.display()));
        }
        std::fs::rename(&retired, &legacy).map_err(|e| format!("could not restore {}: {e}", legacy.display()))?;
    }
    if matches!(job_of(&bare_label()), Job::Bare(_)) {
        return Ok(format!("the bare install runs ({})", legacy.display()));
    }
    let (ok, out) = launchctl(&["bootstrap", &domain(), &legacy.display().to_string()]);
    if !ok && !matches!(job_of(&bare_label()), Job::Bare(_)) {
        return Err(format!("launchctl bootstrap {} failed: {}", legacy.display(), out.trim()));
    }
    Ok(format!("back on the bare install ({})", legacy.display()))
}

/// A label booted out and seen gone.
fn stop_label(label: &str) -> Result<(), String> {
    let (_, out) = launchctl(&["bootout", &target_of(label)]);
    if spin_sleep(Duration::from_secs(10), || job_of(label) == Job::None) {
        Ok(())
    } else {
        Err(format!("launchctl bootout {} left it loaded: {}", target_of(label), out.trim()))
    }
}

/// The agent unregistered and booted out (a failed or rolled back handover), so nothing of it is left to start at
/// the next login.
fn undo_agent() {
    if let Err(e) = in_child("unregister", || job() == Job::None) {
        append_log(&format!("[app] could not unregister the new agent: {e}"));
    }
    let _ = launchctl(&["bootout", &target()]);
    spin_sleep(Duration::from_secs(5), || job() == Job::None);
}

/// Wait until `done`, up to `limit`, without a run loop (the handover runs in a process without a window).
fn spin_sleep(limit: Duration, done: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// How long a registration keeps trying (see start_agent).
pub const REGISTER_BUDGET: Duration = Duration::from_secs(300);

/// The agent registered and seen running, its pid steady for a second (a job launchd cannot spawn never reaches
/// `state = running`: it shows `spawn scheduled` and exit 78). Learned in the 2026-12-01 rehearsal and the 2026-12-12
/// spike, each the cause of an agent that was registered and never started:
/// - Background Task Management keeps one record per label after an unregister (disabled, not removed) with a launch
///   constraint taken from the code first registered under it; registering that label again after the code changed
///   (an upgrade) fails with "Launch Constraint Violation" (exit 78) until the record is replaced, while a label BTM
///   has no record of, or one recorded from the same code, starts at once (spike: 0.011 to 0.014 s after the register);
/// - within one process the framework keeps the record it first saw (through a status read, an unregister or a
///   register), and so do its child processes: each SMAppService call runs in a separate launch of the app (`open -n`),
///   and this process makes none;
/// - SMAppService's status is not evidence: it said `enabled` for an agent never registered; only launchd is.
///
/// Attempts repeat, 10 s apart, until `budget` is spent; whoever held the dictation before keeps it meanwhile.
fn start_agent(budget: Duration, started: Instant) -> Result<(i32, u32), String> {
    let mut last = String::new();
    let mut attempt = 0;
    while attempt == 0 || started.elapsed() < budget {
        if attempt > 0 {
            std::thread::sleep(Duration::from_secs(10));
        }
        attempt += 1;
        if attempt > 1 || job() != Job::None {
            if let Err(e) = in_child("unregister", || job() == Job::None) {
                append_log(&format!("[app] attempt {attempt}: could not unregister the agent first: {e}"));
            }
            let _ = launchctl(&["bootout", &target()]);
            spin_sleep(Duration::from_secs(5), || job() == Job::None);
            std::thread::sleep(Duration::from_secs(1));
        }
        if let Err(e) = in_child("register-now", || matches!(job(), Job::App { .. })) {
            last = format!("could not register the background agent: {e}");
            append_log(&format!("[app] attempt {attempt}: {last}"));
            continue;
        }
        if spin_sleep(Duration::from_secs(8), || job() == (Job::App { running: true })) {
            if let Some(pid) = pid_of(&agent_label()) {
                std::thread::sleep(Duration::from_secs(1));
                if job() == (Job::App { running: true }) && pid_of(&agent_label()) == Some(pid) {
                    return Ok((pid, attempt));
                }
            }
        }
        last = format!("the background agent was registered but did not start ({:?})", job());
        append_log(&format!("[app] attempt {attempt}: {last}"));
    }
    Err(last)
}

/// One handover at a time (the cask's postflight and the old agent's minute tick can both start one after an
/// upgrade): an exclusive lock on a file in the user's temporary folder, released when the process exits.
fn handover_lock() -> Result<std::fs::File, String> {
    let path = std::env::temp_dir().join(format!("{}.handover.lock", bundle_id()));
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path).map_err(|e| format!("could not open {}: {e}", path.display()))?;
    f.lock().map_err(|e| format!("could not lock {}: {e}", path.display()))?;
    Ok(f)
}

/// Move the dictation onto this version's agent, make before break, and never leave the Mac with neither:
/// 1. the agent is registered while whoever held the dictation keeps running (its own label makes that possible;
///    the agent waits in `standby` until that process exits);
/// 2. only once launchd shows the agent running is the earlier one stopped: the bare install booted out, or a 6.13.x
///    agent unregistered (through the retired plist) and booted out;
/// 3. the agent must still run, the same process, 3 s after that: then the bare install's plist is parked, so it
///    stays as the rollback (`app rollback`).
///
/// A failure before 2 unregisters the new agent and leaves the earlier one running; a failure at 3 starts the bare
/// install again from its plist (a 6.13.x agent cannot be registered again from this bundle: its launch constraint
/// names the old code) and then unregisters the new agent. Each step is logged to the bridge's log.
pub fn hand_over(budget: Duration) -> Result<String, String> {
    let _lock = handover_lock()?;
    let started = Instant::now();
    if job() != Job::None {
        // This version's agent is loaded already (an upgrade replaced the bundle, or the setup was opened again):
        // one label, so it is registered again in place; if that never succeeds, back to the bare install.
        return match start_agent(budget, started) {
            Ok((_, n)) => Ok(say_log(format!("background agent running ({}) after {n} attempt(s), {} s", target(), started.elapsed().as_secs()))),
            Err(e) => {
                // Back to the bare install where there is one (then the agent is unregistered, so the next login does not
                // start both); otherwise the agent stays registered and launchd keeps trying it.
                let fallback = match restore_bare() {
                    Ok(m) => {
                        undo_agent();
                        m
                    }
                    Err(f) => format!("and {f}: the agent stays registered"),
                };
                Err(say_log(format!("{e}; {fallback}")))
            }
        };
    }
    let earlier = earlier_of(&job_of(&bare_label()));
    append_log(&format!("[app] handover to {}: {} keeps running until the agent is seen running", target(), earlier_name(earlier)));
    let (pid, n) = match start_agent(budget, started) {
        Ok(v) => v,
        Err(e) => {
            undo_agent();
            return Err(say_log(format!("{e}; {} keeps running (the new agent was unregistered)", earlier_name(earlier))));
        }
    };
    let ran = started.elapsed();
    if earlier != Earlier::None {
        // Never cut a dictation short: the earlier install finishes one being recorded first (the agent waits meanwhile).
        let deadline = Instant::now() + RECORDING_WAIT;
        while recording_now(&super::gpt::recordings_dir()) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_secs(2));
        }
        let stopped_at = Instant::now();
        let stop = match earlier {
            Earlier::OldAgent => {
                if let Err(e) = in_child("unregister-retired", || job_of(&bare_label()) == Job::None) {
                    append_log(&format!("[app] the earlier app's agent: unregister through the retired plist: {e}"));
                }
                stop_label(&bare_label())
            }
            _ => stop_label(&bare_label()),
        };
        if let Err(e) = stop {
            if earlier_of(&job_of(&bare_label())) != Earlier::None {
                undo_agent();
                return Err(say_log(format!("could not stop {}: {e}; it keeps running (the new agent was unregistered)", earlier_name(earlier))));
            }
        }
        let stop_ms = stopped_at.elapsed().as_millis();
        let held = spin_sleep(Duration::from_secs(3), || job() != (Job::App { running: true }) || pid_of(&agent_label()) != Some(pid));
        if held || job() != (Job::App { running: true }) || pid_of(&agent_label()) != Some(pid) {
            // Back to the bare install, and only then is the agent unregistered; with no bare install to go back to,
            // the agent stays registered, so launchd keeps starting it (KeepAlive): never neither.
            return Err(say_log(match restore_bare() {
                Ok(m) => {
                    undo_agent();
                    format!("the agent did not keep running after {} stopped ({:?}); {m}", earlier_name(earlier), job())
                }
                Err(f) => format!("the agent did not keep running after {} stopped ({:?}), and {f}: the agent stays registered, so launchd keeps starting it; open the app again", earlier_name(earlier), job()),
            }));
        }
        append_log(&format!("[app] {} stopped in {stop_ms} ms; the agent (pid {pid}) left its standby and still runs 3 s later", earlier_name(earlier)));
    }
    let parked = park_legacy().map(|p| format!("; {p}")).unwrap_or_default();
    Ok(say_log(format!("background agent running ({}, pid {pid}) after {n} attempt(s), {} ms; it replaced {}{parked}", target(), ran.as_millis(), earlier_name(earlier))))
}

/// The line logged to the bridge's log, and returned.
fn say_log(m: String) -> String {
    append_log(&format!("[app] {m}"));
    m
}

/// The agent's standby (hand_over, step 1): while the bare label still has a running process (the bare install, or
/// a 6.13.x agent), wait for it to exit, blocked in one `kevent` call (no CPU, no polling), then go on and serve.
/// The handover stops that job only once this agent is seen running; if it rolls back instead, it unregisters this
/// agent and launchd ends it here. If launchd starts the earlier job again (KeepAlive after a crash), the wait repeats.
pub fn standby() {
    let label = bare_label();
    let me = unsafe { libc::getpid() };
    let mut waited = false;
    // Never wait for itself: an agent started under the bare label (as a 6.13.x app's was) is the earlier install.
    while let Some(pid) = pid_of(&label).filter(|&p| p != me) {
        if !waited {
            log(&format!("[app] standby: {} still runs ({}, pid {pid}); this agent serves once it exits", earlier_name(earlier_of(&job_of(&label))), target_of(&label)));
            waited = true;
        }
        wait_exit(pid);
    }
    if waited {
        log("[app] standby over: the earlier install exited; serving now");
    }
}

/// Block until `pid` exits (EVFILT_PROC, NOTE_EXIT). Returns at once when it is already gone.
fn wait_exit(pid: i32) {
    // SAFETY: a kqueue of our own, one change and one event buffer on the stack, closed before returning.
    unsafe {
        let kq = libc::kqueue();
        if kq < 0 {
            std::thread::sleep(Duration::from_secs(1));
            return;
        }
        let change = libc::kevent { ident: pid as usize, filter: libc::EVFILT_PROC, flags: libc::EV_ADD | libc::EV_ONESHOT, fflags: libc::NOTE_EXIT, data: 0, udata: std::ptr::null_mut() };
        let mut out: libc::kevent = std::mem::zeroed();
        let r = libc::kevent(kq, &change, 1, &mut out, 1, std::ptr::null());
        let err = std::io::Error::last_os_error().raw_os_error();
        libc::close(kq);
        if r < 0 && err != Some(libc::ESRCH) {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

/// One line appended to the bridge's log, from a process whose stderr is not that file.
fn append_log(msg: &str) {
    use std::io::Write;
    let stamp = std::process::Command::new("/bin/date").arg("+%Y-%m-%d %H:%M:%S").output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(log_file()) {
        let _ = writeln!(f, "{stamp}  {msg}");
    }
}

/// `dictation app <verb>` (an SMAppService call) in a fresh instance of the app, launched through `open -n`, then
/// launchd watched until `done`. Only that worked in the rehearsal: an unregister and a register made by this process,
/// or by child processes of it, kept handing launchd the stale record, while separate launches of the app made a fresh
/// one every time; and a child of a shell is refused. The `DICTATION_*` variables go along (`open --env`), so the
/// instance logs and locks where this one does.
fn in_child(verb: &str, done: impl Fn() -> bool) -> Result<(), String> {
    let app = bundle_root().ok_or("this binary is not inside an app bundle")?.display().to_string();
    let env: Vec<String> = std::env::vars().filter(|(k, _)| k.starts_with(identity::ENV_PREFIX) && k != AGENT_ENV).map(|(k, v)| format!("{k}={v}")).collect();
    let mut args: Vec<&str> = vec!["-n", "-g"];
    for e in &env {
        args.extend(["--env", e.as_str()]);
    }
    args.extend(["-a", &app, "--args", "app", verb]);
    let o = run_process("/usr/bin/open", &args, None, Duration::from_secs(30), None);
    if !o.ok() {
        return Err(format!("open -n {app} failed: {}", o.stderr_text()));
    }
    if spin_sleep(Duration::from_secs(10), done) {
        Ok(())
    } else {
        Err(format!("app {verb}: launchd shows {:?} (agent) and {:?} (bare label) after 10 s", job(), job_of(&bare_label())))
    }
}

/// What `app restart` does, from the agent's label and the bare label.
#[derive(Debug, PartialEq)]
pub enum RestartPlan {
    /// This version's agent is loaded: register it again on the binary now in the bundle.
    Reregister,
    /// A 6.13.x agent holds the bare label: hand over to this version's agent.
    HandOver,
    /// The bare install runs and the app was never set up: left alone.
    LeaveBare(String),
    Nothing,
}

pub fn restart_plan(agent: &Job, bare: &Job) -> RestartPlan {
    match (agent, bare) {
        (Job::App { .. }, _) => RestartPlan::Reregister,
        (_, Job::App { .. }) => RestartPlan::HandOver,
        (_, Job::Bare(p)) => RestartPlan::LeaveBare(p.clone()),
        _ => RestartPlan::Nothing,
    }
}

/// Restart the agent on the binary now in the bundle (after an upgrade replaced it), waiting first for a
/// dictation being recorded to end (at most `wait`).
pub fn restart(wait: Duration) -> Result<String, String> {
    let plan = restart_plan(&job(), &job_of(&bare_label()));
    match plan {
        RestartPlan::Nothing => return Ok("the agent is not loaded: nothing to restart (open the app once to set it up)".into()),
        RestartPlan::LeaveBare(p) => return Ok(format!("the bare install runs ({p}): left alone")),
        RestartPlan::Reregister | RestartPlan::HandOver => {}
    }
    // The cask's postflight and the old agent's minute tick can both ask after one upgrade: the second, once the first
    // is done, finds the agent already running the binary now in the bundle and leaves it.
    if plan == RestartPlan::Reregister && agent_runs_current_binary() {
        return Ok(format!("the agent ({}) already runs the binary in the bundle: nothing to restart", target()));
    }
    let dir = super::gpt::recordings_dir();
    let deadline = Instant::now() + wait;
    while recording_now(&dir) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_secs(2));
    }
    if recording_now(&dir) {
        return Err(format!("a dictation is still recording after {} s: not restarting", wait.as_secs()));
    }
    hand_over(REGISTER_BUDGET)
}

/// How long a handover waits for a dictation being recorded before it stops the earlier install.
const RECORDING_WAIT: Duration = Duration::from_secs(300);

/// The agent runs, and its process started after the bundle's executable was created (so not an old process left
/// running from a replaced bundle). Creation, not modification: a release sets every file's mtime to
/// SOURCE_DATE_EPOCH, while Homebrew's extraction creates the file at install time.
fn agent_runs_current_binary() -> bool {
    let Some(pid) = pid_of(&agent_label()) else { return false };
    let Some(exe) = bundle_root().map(|a| a.join("Contents/MacOS").join(identity::NAME)) else { return false };
    let written = std::fs::metadata(&exe).ok().and_then(|m| m.created().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs_f64());
    let started = super::proc::processes(identity::NAME).into_iter().find(|e| e.pid == pid).and_then(|e| e.start_epoch());
    matches!((written, started), (Some(w), Some(s)) if s > w)
}

/// A WAV written in the last 30 s (a dictation is being recorded).
fn recording_now(dir: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else { return false };
    rd.flatten().any(|e| {
        e.path().extension().is_some_and(|x| x == "wav") && e.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).is_some_and(|d| d < Duration::from_secs(30))
    })
}

/// Back to the bare install: the bundle's agent (and a 6.13.x agent) unregistered, the parked plist put back and
/// bootstrapped. If the bare install cannot start, the agent is registered again, so the Mac is never left with
/// neither.
pub fn rollback() -> Result<String, String> {
    let _lock = handover_lock()?;
    if job() != Job::None {
        undo_agent();
        if job() != Job::None {
            return Err(format!("could not unregister the background agent ({:?}); open the app once and run this again", job()));
        }
    }
    if matches!(job_of(&bare_label()), Job::App { .. }) {
        let _ = in_child("unregister-retired", || job_of(&bare_label()) == Job::None);
        let _ = stop_label(&bare_label());
    }
    match restore_bare() {
        Ok(m) => Ok(format!("{m}; the bundle can be removed")),
        Err(e) => {
            let again = match start_agent(REGISTER_BUDGET, Instant::now()) {
                Ok(_) => "the app's agent was registered again".to_string(),
                Err(f) => format!("the app's agent did not start again either ({f}): open the app"),
            };
            Err(format!("{e}; {again}"))
        }
    }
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
    // Registered fresh (the bare install, if any, keeps running until the agent is seen running: hand_over), or
    // (reopened, perhaps after a grant changed) registered again so the agent starts with the grants it has now. By a
    // separate launch of the app, which keeps trying for REGISTER_BUDGET while this window closes.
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
        notes.push("background agent: starting (the earlier install, if any, keeps dictation working until it does)".into());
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

const USAGE: &str = "usage: dictation app status [--json] | register [--budget-seconds N] | unregister | register-now | unregister-retired | restart [--wait-seconds N] | rollback";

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
        Some("register") => match args.get(1..) {
            Some([]) => say(hand_over(REGISTER_BUDGET)),
            Some([f, n]) if f == "--budget-seconds" => match n.parse() {
                Ok(n) => say(hand_over(Duration::from_secs(n))),
                Err(_) => super::usage(USAGE),
            },
            _ => super::usage(USAGE),
        },
        Some("unregister") if args.len() == 1 => say(unregister(&plist_name()).map(|()| "unregistered".to_string())),
        // The raw calls, each run by hand_over in a launch of its own; a person uses `register` and `rollback`.
        Some("register-now") if args.len() == 1 => say(register(&plist_name()).map(|()| "registered".to_string())),
        Some("unregister-retired") if args.len() == 1 => say(unregister(&retired_agent_plist_name()).map(|()| "the earlier app's agent is unregistered".to_string())),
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
    fn launchctl_pid_parsed() {
        assert_eq!(parse_pid("gui/501/x = {\n\tstate = running\n\tpid = 4242\n\tprogram = /x\n}"), Some(4242));
        assert_eq!(parse_pid("gui/501/x = {\n\tstate = spawn scheduled\n\tlast exit code = 78: EX_CONFIG\n}"), None);
        assert_eq!(parse_pid(""), None);
    }

    #[test]
    fn earlier_install_and_restart_routing() {
        let bare = Job::Bare("/Users/example/Library/Application Support/dictation/dictation".into());
        assert_eq!(earlier_of(&Job::None), Earlier::None);
        assert_eq!(earlier_of(&bare), Earlier::Bare);
        assert_eq!(earlier_of(&Job::App { running: true }), Earlier::OldAgent);
        // This version's agent loaded: registered again in place, whatever the bare label holds.
        assert_eq!(restart_plan(&Job::App { running: true }, &Job::None), RestartPlan::Reregister);
        assert_eq!(restart_plan(&Job::App { running: false }, &bare), RestartPlan::Reregister);
        // A 6.13.x agent on the bare label (the first Mac on the cask, 2026-12-12): handed over to this version's agent.
        assert_eq!(restart_plan(&Job::None, &Job::App { running: true }), RestartPlan::HandOver);
        // The bare install, never set up as the app: left alone; nothing at all: nothing.
        assert!(matches!(restart_plan(&Job::None, &bare), RestartPlan::LeaveBare(_)));
        assert_eq!(restart_plan(&Job::None, &Job::None), RestartPlan::Nothing);
    }

    #[test]
    fn plist_names() {
        // Outside a bundle (a test) the identifier is brand.toml's; the agent's label is never the bare install's.
        assert_eq!(bare_label(), identity::RDNS);
        assert_eq!(agent_label(), format!("{}.agent", identity::RDNS));
        assert_ne!(agent_label(), bare_label());
        assert_eq!(plist_name(), format!("{}.agent.plist", identity::RDNS));
        assert_eq!(retired_agent_plist_name(), format!("{}.plist", identity::RDNS));
        // retired_plist() itself names the live LaunchAgents folder, which the test tripwire refuses.
        assert_eq!(retired_of(Path::new("/x/LaunchAgents/a.plist")), PathBuf::from("/x/LaunchAgents/a.plist.retired-by-app"));
    }
}
