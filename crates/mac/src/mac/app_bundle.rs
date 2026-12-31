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

/// What the check of the agent's own app found.
#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Replaced {
    /// The executable is the one this agent started from.
    Same,
    /// The executable is not there (mid-replace, or an uninstall).
    Missing,
    /// A new app: the new app was asked to hand over to its own agent.
    Asked,
    /// A new app not approved yet (Homebrew carries the approval only after its install steps; another signature
    /// never gets it): asked again on a later check.
    NotApproved,
    /// A new app, asked already within the last 10 minutes.
    AskedRecently,
}

/// The new app is asked at most once in 10 minutes per new executable (the inode); its `app restart` waits for a
/// dictation being recorded to end and hands over, make before break, to the agent slot this one does not hold.
const ASK_EVERY_S: u64 = 600;

/// Check the app this agent runs from, and when an upgrade replaced it, ask the new app to take over
/// (`open -n -g -a <app> --args app restart`: launched as the app, outside Homebrew's sandbox, after Homebrew carried
/// the person's approval). Called by the bundle watch (at once) and the minute tick (the backstop).
pub fn check_replaced(trigger: &str) -> Replaced {
    use std::os::unix::fs::MetadataExt;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static ASKED_AT: AtomicU64 = AtomicU64::new(0);
    static ASKED_INODE: AtomicU64 = AtomicU64::new(0);
    static UNAPPROVED_LOGGED: AtomicU64 = AtomicU64::new(0);
    let Some(app) = agent_bundle() else { return Replaced::Same };
    let exe = app.join("Contents/MacOS").join(identity::NAME);
    let Ok(m) = std::fs::metadata(&exe) else { return Replaced::Missing };
    let ino = m.ino();
    if start_inode().is_none_or(|i| i == ino) {
        return Replaced::Same;
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    if ASKED_INODE.load(Relaxed) == ino && now.saturating_sub(ASKED_AT.load(Relaxed)) <= ASK_EVERY_S {
        return Replaced::AskedRecently;
    }
    if !approved(app) {
        // Homebrew writes the carried approval (quarantine flag 0x40) after the cask's install steps, so the first
        // look right after the move can see it missing; an app signed by another identity never gets it, and the
        // person opens that one (the grants would not apply to it either). Logged once per new executable.
        if UNAPPROVED_LOGGED.swap(ino, Relaxed) != ino {
            log(&format!("[app] {} was replaced by an app not approved yet ({trigger}): waiting for Homebrew to carry the approval; another signature starts when the person opens it", app.display()));
        }
        return Replaced::NotApproved;
    }
    ASKED_INODE.store(ino, Relaxed);
    ASKED_AT.store(now, Relaxed);
    let app = app.display().to_string();
    log(&format!("[app] {app} was replaced (an upgrade, seen by {trigger}): asking the new app to hand over to its agent"));
    if let Err(e) = open_app(&app, &["app", "restart", "--wait-seconds", "900"]) {
        log(&format!("[app] could not start the new app: {e}"));
    }
    Replaced::Asked
}

/// The minute tick's check of the app the agent runs from.
///
/// - **Replaced** (an upgrade: Homebrew moves the new bundle in): `check_replaced`, the backstop of the bundle watch.
///   Homebrew's own postflight cannot do this: Homebrew 7 runs a cask's install steps in its sandbox, where `open`
///   fails (LaunchServices refused, -10810), and it carries the approval only after them (item 132, 2026-12-12).
/// - **Gone** two ticks in a row (an uninstall): the agent boots itself out of launchd, so it neither runs on nor
///   is respawned against a missing file. The cask has no `launchctl:` directive because Homebrew runs it on every
///   upgrade too.
pub fn bundle_tick() {
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
    static MISSES: AtomicU32 = AtomicU32::new(0);
    let Some(app) = agent_bundle() else { return };
    if check_replaced("the minute tick") != Replaced::Missing {
        MISSES.store(0, Relaxed);
        return;
    }
    let exe = app.join("Contents/MacOS").join(identity::NAME);
    let n = MISSES.fetch_add(1, Relaxed) + 1;
    log(&format!("[app] {} is missing ({n} minute tick(s) in a row)", exe.display()));
    if n >= 2 {
        log("[app] the app was removed: booting this agent out of launchd");
        if let Some(l) = own_label() {
            let _ = launchctl(&["bootout", &target_of(&l)]);
        }
        std::process::exit(0);
    }
}

/// The bundle watch: the agent sees its app replaced as it happens, not at the next minute tick. Two vnode watches
/// on the shell's one kqueue (no thread, no timer while nothing changes): the executable it started from (Homebrew's
/// upgrade deletes the old bundle before moving the new one in) and the folder holding the bundle (the new bundle
/// arriving, or a replacement that moves the old one aside). Any event starts a 2 s debounce, then `check_replaced`;
/// a missing executable or an approval not carried yet is looked at again every 3 s for up to 2 minutes, after which
/// the minute tick is the backstop.
pub fn watch_bundle(kq: &mut super::kq::Kq) {
    use super::kq;
    let Some(app) = agent_bundle() else { return };
    let timer = kq::timer_id();
    let mut armed = 0;
    let exe = app.join("Contents/MacOS").join(identity::NAME).display().to_string();
    if let Some(fd) = kq::open_evtonly(&exe) {
        let ok = kq.watch_vnode(fd, libc::NOTE_DELETE | libc::NOTE_RENAME | libc::NOTE_REVOKE, move |kq, _| {
            // The file this agent started from is gone or moved: nothing more to see on it.
            kq.cancel_vnode(fd);
            kq::close(fd);
            bundle_changed(kq, timer, 0);
        });
        if ok {
            armed += 1;
        } else {
            kq::close(fd);
        }
    }
    if let Some(dir) = app.parent().map(|d| d.display().to_string()) {
        if let Some(fd) = kq::open_evtonly(&dir) {
            if kq.watch_vnode(fd, libc::NOTE_WRITE | libc::NOTE_DELETE | libc::NOTE_RENAME, move |kq, _| bundle_changed(kq, timer, 0)) {
                armed += 1;
            } else {
                kq::close(fd);
            }
        }
    }
    if armed < 2 {
        log(&format!("[app] bundle watch: {armed} of 2 watches armed on {}; the minute tick checks for upgrades", app.display()));
    }
}

fn bundle_changed(kq: &mut super::kq::Kq, timer: u64, round: u32) {
    // Re-armed by every event, so the check runs 2 s after the last one (Homebrew's move and xattr writes settle).
    kq.cancel_timer(timer);
    let delay = if round == 0 { 2000 } else { 3000 };
    kq.timer(timer, delay, false, 250, move |kq, _| match check_replaced("the bundle watch") {
        Replaced::Missing | Replaced::NotApproved if round < 40 => bundle_changed(kq, timer, round + 1),
        _ => {}
    });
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

/// What the app agent's labels add to the bundle identifier: two slots, A and B.
pub const AGENT_SUFFIX: &str = ".agent";
pub const AGENT_B_SUFFIX: &str = ".agent.b";

/// The bare install's label (`~/Library/LaunchAgents/<bundle id>.plist`), which the app agents of 6.13.x held too.
pub fn bare_label() -> String {
    bundle_id().to_string()
}

/// The app agent's two labels (slots A and B), never the bare install's. Background Task Management keeps a record
/// per label (`identifier=8.<label>`), and a register binds to an existing record:
/// - with one label for the bare install and the agent, the app's register was bound to the bare plist's
///   legacy-agent record and launchd never spawned the agent until BTM's garbage collection dropped that record (a
///   developer's Mac, 2026-12-12: 62 s, four attempts), hence labels of the app's own;
/// - with one label for every version, an upgrade had to unregister the running agent (stopping it) before
///   registering the same label with the new code, and the first spawn of that label then meets the record's launch
///   constraint, taken from the old code ("Launch Constraint Violation", exit 78), until a later attempt replaces it:
///   about 21 s without dictation on that Mac the same day (item 132), hence two slots. An upgrade registers the
///   slot the running agent does not hold, while that agent keeps serving, and stops the old one only once the new
///   one runs (`hand_over`): make before break. A slot's own stale record only costs retries, never a gap.
///
/// Slot A is the label 6.13.5 and 6.13.6 registered, so the first upgrade from those lands on slot B, which has no
/// record yet and starts at once (0.011 to 0.014 s in the spike).
pub fn agent_labels() -> [String; 2] {
    [format!("{}{AGENT_SUFFIX}", bundle_id()), format!("{}{AGENT_B_SUFFIX}", bundle_id())]
}

/// Slot A's label (a Mac's first agent, and the one a 6.13.5/6.13.6 app registered).
pub fn agent_label() -> String {
    agent_labels()[0].clone()
}

/// A slot's plist in the bundle, `Contents/Library/LaunchAgents/<label>.plist`.
pub fn plist_of(label: &str) -> String {
    format!("{label}.plist")
}

/// Slot A's plist.
pub fn plist_name() -> String {
    plist_of(&agent_label())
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
    let plist = plist_of(&serving_label().unwrap_or_else(agent_label));
    let Some(s) = service(&plist) else { return "unavailable" };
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
/// The slot whose agent serves: the one running (when both run, the earlier process: the other waits or yields in
/// `standby`), else the one loaded. None when neither slot is loaded.
pub fn serving_label() -> Option<String> {
    let jobs: Vec<(String, Job)> = agent_labels().into_iter().map(|l| (job_of(&l), l)).map(|(j, l)| (l, j)).collect();
    let running: Vec<&String> = jobs.iter().filter(|(_, j)| *j == Job::App { running: true }).map(|(l, _)| l).collect();
    match running.as_slice() {
        [one] => return Some((*one).clone()),
        [_, _] => {
            let start = |l: &String| pid_of(l).and_then(start_of).unwrap_or(f64::MAX);
            return running.into_iter().min_by(|a, b| start(a).total_cmp(&start(b))).cloned();
        }
        _ => {}
    }
    jobs.into_iter().find(|(_, j)| matches!(j, Job::App { .. })).map(|(l, _)| l)
}

/// The app agent's job (the serving slot's), Job::None when neither slot is loaded.
pub fn job() -> Job {
    serving_label().map(|l| job_of(&l)).unwrap_or(Job::None)
}

/// The slot this agent process runs under (launchd shows its pid there).
fn own_label() -> Option<String> {
    let me = unsafe { libc::getpid() };
    agent_labels().into_iter().find(|l| pid_of(l) == Some(me))
}

/// A process's start, seconds since the epoch.
fn start_of(pid: i32) -> Option<f64> {
    super::proc::processes(identity::NAME).into_iter().find(|e| e.pid == pid).and_then(|e| e.start_epoch())
}

/// What held the dictation before the agent being started: nothing, the bare install, a 6.13.x app agent (both on
/// the bare label), or this app's agent in its other slot (an upgrade, or the setup opened again).
#[derive(Debug, PartialEq, Clone)]
pub enum Earlier {
    None,
    Bare,
    OldAgent,
    Slot(String),
}

pub fn earlier_of(bare: &Job) -> Earlier {
    match bare {
        Job::None => Earlier::None,
        Job::Bare(_) => Earlier::Bare,
        Job::App { .. } => Earlier::OldAgent,
    }
}

fn earlier_name(e: &Earlier) -> String {
    match e {
        Earlier::None => "nothing".into(),
        Earlier::Bare => "the bare install".into(),
        Earlier::OldAgent => "the earlier app's agent".into(),
        Earlier::Slot(l) => format!("the agent on {l}"),
    }
}

/// Where a handover goes: which slot it starts, and what it replaces. A loaded slot (an upgrade, or the setup opened
/// again) is replaced by the other slot; with no slot loaded, slot A replaces whatever the bare label holds.
pub fn handover_plan(slots: &[(String, Job); 2], bare: &Job) -> (String, Earlier) {
    let running = slots.iter().find(|(_, j)| *j == Job::App { running: true });
    let loaded = running.or_else(|| slots.iter().find(|(_, j)| matches!(j, Job::App { .. })));
    match loaded {
        Some((l, _)) => {
            let other = slots.iter().find(|(o, _)| o != l).map(|(o, _)| o.clone()).unwrap_or_default();
            (other, Earlier::Slot(l.clone()))
        }
        None => (slots[0].0.clone(), earlier_of(bare)),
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

/// A slot's agent unregistered and booted out (a failed or rolled back handover, or the old slot after an upgrade),
/// so nothing of it is left to start at the next login.
fn undo_slot(label: &str) {
    if let Err(e) = in_child(&format!("unregister-slot:{label}"), || job_of(label) == Job::None) {
        append_log(&format!("[app] could not unregister {label}: {e}"));
    }
    let _ = launchctl(&["bootout", &target_of(label)]);
    spin_sleep(Duration::from_secs(5), || job_of(label) == Job::None);
}

/// Wait until `done`, up to `limit`, without a run loop (the handover runs in a process without a window).
fn spin_sleep(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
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

/// The agent on `label` registered and seen running, its pid steady for a second (a job launchd cannot spawn never
/// reaches `state = running`: it shows `spawn scheduled` and exit 78). Learned in the 2026-12-01 rehearsal and the
/// 2026-12-12 spike, each the cause of an agent that was registered and never started:
/// - Background Task Management keeps one record per label after an unregister (disabled, not removed) with a launch
///   constraint taken from the code first registered under it; registering that label again after the code changed
///   (an upgrade) fails with "Launch Constraint Violation" (exit 78, `OS_REASON_CODESIGNING`) until the record is
///   replaced, which an unregister and a second register do (a developer's Mac, 2026-12-12: attempt 2, 21 s), while a label BTM
///   has no record of, or one recorded from the same code, starts at once (spike: 0.011 to 0.014 s after the register);
/// - within one process the framework keeps the record it first saw (through a status read, an unregister or a
///   register), and so do its child processes: each SMAppService call runs in a separate launch of the app (`open -n`),
///   and this process makes none;
/// - SMAppService's status is not evidence: it said `enabled` for an agent never registered; only launchd is.
///
/// Attempts repeat, 10 s apart, until `budget` is spent; whoever held the dictation before keeps it meanwhile (the
/// other slot or the bare label: this never touches them). A spawn refused for its code signature is first left to
/// launchd's own respawn, which updates the constraint (see the wait below).
fn start_agent(label: &str, budget: Duration, started: Instant) -> Result<(i32, u32), String> {
    let mut last = String::new();
    let mut attempt = 0;
    let mut pause = Duration::ZERO;
    while attempt == 0 || started.elapsed() < budget {
        std::thread::sleep(pause);
        pause = Duration::from_secs(10);
        attempt += 1;
        if attempt > 1 || job_of(label) != Job::None {
            if let Err(e) = in_child(&format!("unregister-slot:{label}"), || job_of(label) == Job::None) {
                append_log(&format!("[app] attempt {attempt}: could not unregister {label} first: {e}"));
            }
            let _ = launchctl(&["bootout", &target_of(label)]);
            spin_sleep(Duration::from_secs(5), || job_of(label) == Job::None);
            std::thread::sleep(Duration::from_secs(1));
        }
        if let Err(e) = in_child(&format!("register-slot:{label}"), || matches!(job_of(label), Job::App { .. })) {
            last = format!("could not register the background agent on {label}: {e}");
            append_log(&format!("[app] attempt {attempt}: {last}"));
            continue;
        }
        // A spawn refused for its code signature is left to launchd: it keeps the job, logs "Requesting LWCR update on
        // next spawn" and spawns it again after the throttle (10 s), and that spawn carries the new code's constraint.
        // Registering again before then would start over with the stale one (a scratch test, 2026-12-12: 50 attempts
        // 3 s apart, all refused). So the wait grows from 8 s to 25 s once a refusal is seen.
        let wait_from = Instant::now();
        let mut refused = false;
        let up = spin_sleep(Duration::from_secs(25), || {
            let p = print_of(label).unwrap_or_default();
            refused |= codesigning_refused(&p);
            parse_job(&p) == (Job::App { running: true }) || (!refused && wait_from.elapsed() >= Duration::from_secs(8))
        });
        if up && job_of(label) == (Job::App { running: true }) {
            if let Some(pid) = pid_of(label) {
                std::thread::sleep(Duration::from_secs(1));
                if job_of(label) == (Job::App { running: true }) && pid_of(label) == Some(pid) {
                    return Ok((pid, attempt));
                }
            }
        }
        last = if refused {
            format!("launchd refused the agent on {label} for its code signature (the label's record names earlier code), also on its own respawn")
        } else {
            format!("the background agent on {label} was registered but did not start ({:?})", job_of(label))
        };
        append_log(&format!("[app] attempt {attempt}: {last}"));
    }
    Err(last)
}

/// launchd's print of a job whose spawn was refused for its code signature: the launch constraint of the label's
/// Background Task Management record names other code (`last exit reason = OS_REASON_CODESIGNING`).
pub fn codesigning_refused(print: &str) -> bool {
    print.lines().map(str::trim).any(|l| l.starts_with("last exit reason = ") && l.contains("OS_REASON_CODESIGNING")) && !print.lines().any(|l| l.trim() == "state = running")
}

/// The handover lock's file, in the user's own temporary folder as the system names it (confstr), not `$TMPDIR`: a
/// launchd agent and a launch of the app may not see the same environment.
fn handover_lock_path() -> PathBuf {
    let mut buf = [0u8; 1024];
    let n = unsafe { libc::confstr(libc::_CS_DARWIN_USER_TEMP_DIR, buf.as_mut_ptr().cast(), buf.len()) };
    let dir = if n > 0 && (n as usize) <= buf.len() { PathBuf::from(String::from_utf8_lossy(&buf[..n as usize - 1]).into_owned()) } else { std::env::temp_dir() };
    dir.join(format!("{}.handover.lock", bundle_id()))
}

/// One handover at a time (a launch of the new app from the old agent's bundle watch and one from its minute tick, or
/// the setup, can each start one after an upgrade): an exclusive lock on a file in the user's temporary folder,
/// released when the process exits.
fn handover_lock() -> Result<std::fs::File, String> {
    let path = handover_lock_path();
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path).map_err(|e| format!("could not open {}: {e}", path.display()))?;
    f.lock().map_err(|e| format!("could not lock {}: {e}", path.display()))?;
    Ok(f)
}

/// Whether a handover holds the lock now (the agent's standby asks: only then does it wait for the other slot).
fn handover_running() -> bool {
    let Ok(f) = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(handover_lock_path()) else { return false };
    match f.try_lock() {
        Ok(()) => false,
        Err(std::fs::TryLockError::WouldBlock) => true,
        Err(_) => false,
    }
}

/// The `DICTATION_*` variables a bare install's LaunchAgent plist sets (`EnvironmentVariables`), read through plutil.
pub fn plist_env(plist: &Path) -> Result<Vec<(String, String)>, String> {
    let r = run_process("/usr/bin/plutil", &["-convert", "json", "-o", "-", &plist.display().to_string()], None, Duration::from_secs(5), None);
    if !r.ok() {
        return Err(format!("could not read {}: {}", plist.display(), r.stderr_text()));
    }
    let v: serde_json::Value = serde_json::from_slice(&r.stdout).map_err(|e| format!("could not read {}: {e}", plist.display()))?;
    Ok(v.get("EnvironmentVariables").and_then(|e| e.as_object()).map(|o| o.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect()).unwrap_or_default())
}

/// Carries the bare install's settings into the settings folder before its agent is replaced (item 805): the app's
/// agent starts from the bundle's own plist and never sees the bare plist's `DICTATION_*` variables, so a family Mac
/// moving to the app lost its snippets and key terms (they lived in files those variables named) and its speech
/// listener came back on. The variables become config.toml (`dictation config adopt`'s record, `[files]` pointing at
/// the same files, `[orca_speech] port`) through dictation-core's `AdoptPlan::from_env`. The sign-in needs nothing:
/// both installs keep it in the same state folder. `Err` (a variable it cannot carry, a file that is gone, a
/// config.toml the person wrote) means the move must stop before the switch; nothing has been changed then.
pub fn carry_bare_settings(plist: &Path, apply: bool) -> Result<String, String> {
    if !plist.exists() {
        return Ok(format!("no bare install plist at {}: nothing to carry", plist.display()));
    }
    let env = plist_env(plist)?;
    // A variable the bundle's own agent plist sets is the agent's already, and the environment wins over config.toml:
    // carrying the bare install's value would change nothing (a release's plist sets only the agent's role;
    // test-app-handover's scratch bundle sets its scratch folders in both plists).
    let own = bundle_root().map(|a| plist_env(&a.join("Contents/Library/LaunchAgents").join(plist_name())).unwrap_or_default()).unwrap_or_default();
    let env: Vec<(String, String)> = env.into_iter().filter(|(k, _)| !own.iter().any(|(o, _)| o == k)).collect();
    let cfg = crate::config::get();
    let Some(mut plan) = dictation_core::layers::AdoptPlan::from_env(&cfg.config_dir, &cfg.state_dir, &env)? else {
        let not_ours: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).filter(|k| *k != "PATH").collect();
        let left = if not_ours.is_empty() { String::new() } else { format!(" (left alone, not the app's: {})", not_ours.join(", ")) };
        return Ok(format!("{} sets nothing of the app's: nothing to carry{left}", plist.display()));
    };
    plan.from = plist.to_path_buf(); // adopt's record names where the settings came from
    let now = dictation_core::time::rfc3339_utc(dictation_core::time::Clock::now_unix_ms(&dictation_core::time::SystemClock));
    let r = dictation_core::layers::adopt(&plan, apply, &now);
    let actions = r.actions.join("; ");
    if !r.ok {
        return Err(format!("the bare install's settings cannot be carried into {}: {} (nothing changed{})", cfg.config_dir.display(), r.refused.join("; "), if actions.is_empty() { String::new() } else { format!("; it would: {actions}") }));
    }
    Ok(format!("{} the bare install's settings from {} into {}: {actions}", if apply { "carried" } else { "would carry" }, plist.display(), cfg.config_dir.display()))
}

/// Move the dictation onto an agent of this version, make before break, and never leave the Mac with neither:
/// 1. the agent is registered on the slot nobody holds (`handover_plan`) while whoever held the dictation keeps
///    running (the bare install, a 6.13.x agent, or this app's agent in the other slot, still running the old code
///    after an upgrade); the new agent waits in `standby` until that process exits;
/// 2. only once launchd shows the new agent running is the earlier one stopped: the bare install booted out, a 6.13.x
///    agent unregistered (through the retired plist) and booted out, the other slot unregistered and booted out;
/// 3. the new agent must still run, the same process, 3 s after that: then the bare install's plist, if any, is
///    parked, so it stays as the rollback (`app rollback`).
///
/// A failure before 2 unregisters the new agent and leaves the earlier one running. A failure at 3 starts the bare
/// install again from its plist where there is one, then unregisters the new agent; otherwise (an earlier agent
/// cannot be registered again from this bundle: its record names the old code) the new agent stays registered, so
/// launchd keeps starting it. Each step is logged to the bridge's log.
pub fn hand_over(budget: Duration) -> Result<String, String> {
    let _lock = handover_lock()?;
    let started = Instant::now();
    let [a, b] = agent_labels();
    let slots = [(a.clone(), job_of(&a)), (b.clone(), job_of(&b))];
    let (target, earlier) = handover_plan(&slots, &job_of(&bare_label()));
    // From the bare install (its plist still in place): its settings first, or no switch at all (item 805).
    if earlier == Earlier::Bare || (earlier == Earlier::None && legacy_plist().exists()) {
        match carry_bare_settings(&legacy_plist(), true) {
            Ok(m) => append_log(&format!("[app] {m}")),
            Err(e) => return Err(say_log(format!("{e}; the bare install keeps running, nothing was switched"))),
        }
    }
    append_log(&format!("[app] handover to {}: {} keeps running until the agent is seen running", target_of(&target), earlier_name(&earlier)));
    let (pid, n) = match start_agent(&target, budget, started) {
        Ok(v) => v,
        Err(e) => {
            undo_slot(&target);
            return Err(say_log(format!("{e}; {} keeps running (the new agent was unregistered)", earlier_name(&earlier))));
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
        let (stop, still) = match &earlier {
            Earlier::OldAgent => {
                if let Err(e) = in_child("unregister-retired", || job_of(&bare_label()) == Job::None) {
                    append_log(&format!("[app] the earlier app's agent: unregister through the retired plist: {e}"));
                }
                (stop_label(&bare_label()), earlier_of(&job_of(&bare_label())) != Earlier::None)
            }
            Earlier::Slot(old) => {
                if let Err(e) = in_child(&format!("unregister-slot:{old}"), || job_of(old) == Job::None) {
                    append_log(&format!("[app] {}: unregister: {e}", earlier_name(&earlier)));
                }
                (stop_label(old), job_of(old) != Job::None)
            }
            _ => (stop_label(&bare_label()), earlier_of(&job_of(&bare_label())) != Earlier::None),
        };
        if let Err(e) = stop {
            if still {
                undo_slot(&target);
                return Err(say_log(format!("could not stop {}: {e}; it keeps running (the new agent was unregistered)", earlier_name(&earlier))));
            }
        }
        let stop_ms = stopped_at.elapsed().as_millis();
        let held = spin_sleep(Duration::from_secs(3), || job_of(&target) != (Job::App { running: true }) || pid_of(&target) != Some(pid));
        if held || job_of(&target) != (Job::App { running: true }) || pid_of(&target) != Some(pid) {
            // Back to the bare install where there is one, and only then is the agent unregistered; with none to go
            // back to, the agent stays registered, so launchd keeps starting it (KeepAlive): never neither.
            return Err(say_log(match restore_bare() {
                Ok(m) => {
                    undo_slot(&target);
                    format!("the agent did not keep running after {} stopped ({:?}); {m}", earlier_name(&earlier), job_of(&target))
                }
                Err(f) => format!("the agent did not keep running after {} stopped ({:?}), and {f}: the agent stays registered, so launchd keeps starting it; open the app again", earlier_name(&earlier), job_of(&target)),
            }));
        }
        append_log(&format!("[app] {} stopped in {stop_ms} ms; the agent (pid {pid}) left its standby and still runs 3 s later", earlier_name(&earlier)));
    }
    let parked = park_legacy().map(|p| format!("; {p}")).unwrap_or_default();
    Ok(say_log(format!("background agent running ({}, pid {pid}) after {n} attempt(s), {} ms; it replaced {}{parked}", target_of(&target), ran.as_millis(), earlier_name(&earlier))))
}

/// The line logged to the bridge's log, and returned.
fn say_log(m: String) -> String {
    append_log(&format!("[app] {m}"));
    m
}

/// The agent's standby (hand_over, step 1): while the earlier install still has a running process, wait for it to
/// exit, blocked in one `kevent` call (no CPU, no polling), then go on and serve. The earlier install is the bare
/// label's process (the bare install, or a 6.13.x agent), or this app's agent in the other slot while a handover holds
/// its lock (an upgrade). The handover stops that job only once this agent is seen running; if it rolls back instead,
/// it unregisters this agent and launchd ends it here. If launchd starts the earlier job again (KeepAlive after a
/// crash), the wait repeats.
///
/// Both slots running with no handover under way (a handover that died half way, or a login with both registered):
/// two agents would deliver everything twice, so the later started of the two (then the higher pid) boots itself out
/// and the earlier keeps serving.
pub fn standby() {
    let bare = bare_label();
    let me = unsafe { libc::getpid() };
    let mut waited = false;
    loop {
        // Never wait for itself: an agent started under the bare label (as a 6.13.x app's was) is the earlier install.
        if let Some(pid) = pid_of(&bare).filter(|&p| p != me) {
            if !waited {
                log(&format!("[app] standby: {} still runs ({}, pid {pid}); this agent serves once it exits", earlier_name(&earlier_of(&job_of(&bare))), target_of(&bare)));
                waited = true;
            }
            wait_exit(pid);
            continue;
        }
        let other = agent_labels().into_iter().find_map(|l| pid_of(&l).filter(|&p| p != me).map(|p| (l, p)));
        let Some((label, pid)) = other else { break };
        if handover_running() {
            if !waited {
                log(&format!("[app] standby: the agent on {} still runs (pid {pid}, the version being replaced); this agent serves once the handover stops it", target_of(&label)));
                waited = true;
            }
            wait_exit(pid);
            continue;
        }
        if yields_to(me, pid) {
            let own = own_label();
            log(&format!("[app] the agent on {} (pid {pid}) serves already and no handover is under way: this one ({}) boots itself out", target_of(&label), own.as_deref().map(target_of).unwrap_or_else(|| "its label unknown".into())));
            if let Some(l) = own {
                let _ = launchctl(&["bootout", &target_of(&l)]);
            }
            std::process::exit(0);
        }
        // The other one started later: it yields (a 6.13.5/6.13.6 agent in slot A never does; then both run until
        // the next handover).
        break;
    }
    if waited {
        log("[app] standby over: the earlier install exited; serving now");
        // test-app-handover's failed takeover: an agent that dies right after its standby, once the earlier install
        // has stopped. Only that test's scratch agent plist sets the variable.
        if dictation_core::env::var_os("DICTATION_TEST_EXIT_AFTER_STANDBY").is_some() {
            log("[app] DICTATION_TEST_EXIT_AFTER_STANDBY: exiting 78");
            std::process::exit(78);
        }
    }
}

/// Of two agents running at once with no handover, the later started (then the higher pid) yields.
fn yields_to(me: i32, other: i32) -> bool {
    match (start_of(me), start_of(other)) {
        (Some(mine), Some(theirs)) if mine != theirs => mine > theirs,
        _ => me > other,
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
    open_app(&app, &["app", verb])?;
    if spin_sleep(Duration::from_secs(10), done) {
        Ok(())
    } else {
        Err(format!("app {verb}: launchd shows {:?} (agent) and {:?} (bare label) after 10 s", job(), job_of(&bare_label())))
    }
}

/// A fresh launch of the app at `app` (`open -n -g`) with `args`, this process's `DICTATION_*` variables along (`open
/// --env`, the agent role's own left out), so the launch logs, locks and refuses live folders where this one does.
fn open_app(app: &str, verb_args: &[&str]) -> Result<(), String> {
    let env: Vec<String> = std::env::vars().filter(|(k, _)| k.starts_with(identity::ENV_PREFIX) && k != AGENT_ENV).map(|(k, v)| format!("{k}={v}")).collect();
    let mut args: Vec<&str> = vec!["-n", "-g"];
    for e in &env {
        args.extend(["--env", e.as_str()]);
    }
    args.extend(["-a", app, "--args"]);
    args.extend(verb_args);
    let o = run_process("/usr/bin/open", &args, None, Duration::from_secs(30), None);
    if o.ok() {
        Ok(())
    } else {
        Err(format!("open -n {app} failed: {}", o.stderr_text()))
    }
}

/// What `app restart` does, from the agent's slots and the bare label.
#[derive(Debug, PartialEq)]
pub enum RestartPlan {
    /// This app's agent is loaded (either slot): hand over to the other slot, on the binary now in the bundle.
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

/// Restart the agent when it is stale (`Stale`): on the binary now in the bundle after an upgrade replaced it (a
/// handover to the other slot), or in place when only the settings it reads at its start were written after it
/// started (item 839: a carried `[orca_speech] port = 0` left the listener open until a manual `launchctl kickstart
/// -k`). It waits first for a dictation being recorded to end (at most `wait`).
pub fn restart(wait: Duration) -> Result<String, String> {
    let plan = restart_plan(&job(), &job_of(&bare_label()));
    match plan {
        RestartPlan::Nothing => return Ok("the agent is not loaded: nothing to restart (open the app once to set it up)".into()),
        RestartPlan::LeaveBare(p) => return Ok(format!("the bare install runs ({p}): left alone")),
        RestartPlan::Reregister | RestartPlan::HandOver => {}
    }
    // The old agent's bundle watch and its minute tick (or a person) can each ask after one upgrade: the second, once
    // the first is done, finds the agent already running the binary now in the bundle and leaves it.
    let stale = if plan == RestartPlan::Reregister { agent_stale() } else { Stale::Program };
    if stale == Stale::No {
        return Ok(format!("the agent ({}) already runs the binary in the bundle and started after its settings were last written: nothing to restart", serving_label().map(|l| target_of(&l)).unwrap_or_default()));
    }
    let dir = super::gpt::recordings_dir();
    let deadline = Instant::now() + wait;
    while recording_now(&dir) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_secs(2));
    }
    if recording_now(&dir) {
        return Err(format!("a dictation is still recording after {} s: not restarting", wait.as_secs()));
    }
    match stale {
        Stale::Settings(f) => restart_in_place(&f),
        _ => hand_over(REGISTER_BUDGET),
    }
}

/// Why the serving agent must start again.
#[derive(Debug, PartialEq)]
pub enum Stale {
    /// It runs the binary now in the bundle and started after every settings layer it reads was last written.
    No,
    /// Only a settings layer (this file) was written after it started: the same binary, started again in place.
    Settings(PathBuf),
    /// The bundle holds a newer binary, or the agent's start or the binary's creation is unknown: a handover.
    Program,
}

/// `Stale` from the agent's start, the bundle binary's creation and each settings layer's modification (seconds since
/// the epoch; `None` where unknown or the file is absent). Creation for the binary, not modification: a release sets
/// every file's mtime to SOURCE_DATE_EPOCH, while Homebrew's extraction creates the file at install time. Both clocks
/// are finer than a millisecond (the start a timeval, the mtime nanoseconds), so a carry written just before the
/// agent started is not stale and one written just after is.
pub fn stale(started: Option<f64>, binary_created: Option<f64>, layers: &[(PathBuf, Option<f64>)]) -> Stale {
    let Some(s) = started else { return Stale::Program };
    if !binary_created.is_some_and(|w| s > w) {
        return Stale::Program;
    }
    match layers.iter().find(|(_, m)| m.is_some_and(|m| m > s)) {
        Some((f, _)) => Stale::Settings(f.clone()),
        None => Stale::No,
    }
}

/// The settings files the agent reads once at its start, which nothing but a new process picks up: config.toml's
/// layers (dictation-core `FolderConfig::layer_paths`, the host overlay's folder among them: a drop-in added or
/// removed changes it), and the settings-folder setting in the state folder.
fn start_settings() -> Vec<PathBuf> {
    let cfg = crate::config::get();
    let mut v = dictation_core::layers::FolderConfig::layer_paths(&cfg.config_dir, &crate::config::computer());
    v.push(cfg.state_dir.join(dictation_core::folders::SETTING_FILE));
    v
}

/// The serving agent's `Stale`, read from launchd, the process table and the files.
fn agent_stale() -> Stale {
    let started = serving_label().and_then(|l| pid_of(&l)).and_then(start_of);
    let epoch = |t: std::io::Result<std::time::SystemTime>| t.ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs_f64());
    let created = bundle_root().map(|a| a.join("Contents/MacOS").join(identity::NAME)).and_then(|exe| std::fs::metadata(exe).ok()).and_then(|m| epoch(m.created()));
    let layers: Vec<(PathBuf, Option<f64>)> = start_settings().into_iter().map(|f| {
        let m = std::fs::metadata(&f).ok().and_then(|m| epoch(m.modified()));
        (f, m)
    }).collect();
    stale(started, created, &layers)
}

/// The serving agent started again on its own label (`launchctl kickstart -k`), the same binary: what a settings-only
/// change needs. No second agent is started, so the peak is one agent's memory, and there is no Background Task
/// Management record to register. Done when launchd shows the label running under a new pid.
fn restart_in_place(changed: &Path) -> Result<String, String> {
    let Some(label) = serving_label() else { return Err("no agent serves: nothing to restart in place".into()) };
    let before = pid_of(&label);
    append_log(&format!("[app] {} was written after the agent on {} started (pid {}): starting it again in place", changed.display(), target_of(&label), before.map(|p| p.to_string()).unwrap_or_else(|| "?".into())));
    let (ok, out) = launchctl(&["kickstart", "-k", &target_of(&label)]);
    if !ok {
        return Err(say_log(format!("launchctl kickstart -k {} failed: {}", target_of(&label), out.trim())));
    }
    let mut now = None;
    if !spin_sleep(KICKSTART_WAIT, || {
        now = pid_of(&label).filter(|p| Some(*p) != before);
        now.is_some()
    }) {
        return Err(say_log(format!("the agent on {} did not run again within {} s after kickstart -k ({:?})", target_of(&label), KICKSTART_WAIT.as_secs(), job_of(&label))));
    }
    Ok(say_log(format!("the agent on {} started again in place (pid {} -> {}): it reads the settings as {} has them now", target_of(&label), before.map(|p| p.to_string()).unwrap_or_else(|| "?".into()), now.unwrap_or_default(), changed.display())))
}

/// How long a restart in place waits for launchd to show the agent running again (KeepAlive starts it at once).
const KICKSTART_WAIT: Duration = Duration::from_secs(30);

/// How long a handover waits for a dictation being recorded before it stops the earlier install.
const RECORDING_WAIT: Duration = Duration::from_secs(300);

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
    for l in agent_labels() {
        if job_of(&l) != Job::None {
            undo_slot(&l);
            if job_of(&l) != Job::None {
                return Err(format!("could not unregister the background agent on {l} ({:?}); open the app once and run this again", job_of(&l)));
            }
        }
    }
    if matches!(job_of(&bare_label()), Job::App { .. }) {
        let _ = in_child("unregister-retired", || job_of(&bare_label()) == Job::None);
        let _ = stop_label(&bare_label());
    }
    match restore_bare() {
        Ok(m) => Ok(format!("{m}; the bundle can be removed")),
        Err(e) => {
            let again = match start_agent(&agent_label(), REGISTER_BUDGET, Instant::now()) {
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

/// What the agent running as `pid` said about its own grants since it started, from its log (item 805: run over
/// ssh or from a terminal, `app status` asks macOS about the calling process, which is not the agent: on a family Mac
/// it said accessibility false while the agent's tap was armed). The start line (`pid=N host=…`), then the agent's
/// `[app] bundle …` line (accessibility, microphone, automation as the agent saw them), the tap's verdict, the
/// microphone's last answer and a broken signature. None when the log has no start of that pid.
pub fn agent_state_from_log(log: &str, pid: i32) -> Option<serde_json::Value> {
    let start = format!("pid={pid} host=");
    let lines: Vec<&str> = log.lines().collect();
    let from = lines.iter().rposition(|l| l.contains(&start))?;
    let mut o = serde_json::json!({"pid": pid, "started": lines[from].get(..19).unwrap_or("")});
    let field = |l: &str, k: &str| l.split_whitespace().find_map(|w| w.strip_prefix(k)).map(str::to_string);
    for l in &lines[from + 1..] {
        if l.contains("=== inkwire starting ===") {
            break; // a later start of another process: what follows is not this agent's
        }
        if l.contains("[app] bundle ") && o.get("accessibility").is_none() {
            for k in ["accessibility", "microphone", "automation"] {
                if let Some(v) = field(l, &format!("{k}=")) {
                    o[k] = v.into();
                }
            }
        } else if l.contains("[firewall] armed") {
            o["tap"] = "armed".into();
        } else if l.contains("[firewall] not creating a tap") || l.contains("Accessibility permission required") {
            o["tap"] = "refused: no Accessibility".into();
        } else if let Some(i) = l.find("[gpt-dictate] microphone ") {
            o["microphone_last_answer"] = l[i + "[gpt-dictate] ".len()..].to_string().into();
        } else if let Some(i) = l.find("[signature] ") {
            o["code_signature"] = l[i + "[signature] ".len()..].trim_matches(|c| c == '*' || c == ' ').to_string().into();
        }
    }
    Some(o)
}

/// The agent's state from the end of the log (the last 4 MB).
fn agent_reported(pid: Option<i32>) -> Option<serde_json::Value> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(log_file()).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(4 << 20))).ok()?;
    let mut b = Vec::new();
    f.read_to_end(&mut b).ok()?;
    agent_state_from_log(&String::from_utf8_lossy(&b), pid?)
}

/// `app status --json`. `agent_label`, `agent_pid` and `agent_slots` are what a tool reads to find the agent that
/// serves, so a slot added here needs no label list in any tool: `agent_label` is the serving slot (`serving_label`),
/// null when neither slot is loaded; `agent_pid` its process, null when it is not running; `agent_slots` both labels.
fn report_json() -> serde_json::Value {
    let serving = serving_label();
    serde_json::json!({
        "bundle": bundle_root().map(|p| p.display().to_string()),
        "version": super::daemon::version(),
        "agent": agent_status(),
        "agent_job": format!("{:?}", serving.as_deref().map(job_of).unwrap_or(Job::None)),
        "agent_label": serving,
        "agent_pid": serving.as_deref().and_then(pid_of),
        "agent_slots": agent_labels(),
        "accessibility": super::sys::ax_trusted(),
        "microphone": super::sys::microphone_status(),
        "automation": automation_status(false),
        "permissions_of": "the calling process (over ssh or from a terminal that is not the agent: TCC answers for the process asking); the agent's own are agent_reported",
        "agent_reported": agent_reported(serving.as_deref().and_then(pid_of)),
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
    let signed_in = super::gpt::codex_home().join("auth.json").exists() || super::gpt::proxy().asked();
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

const USAGE: &str = "usage: dictation app status [--json] | register [--budget-seconds N] | unregister | register-now | register-slot:LABEL | unregister-slot:LABEL | unregister-retired | restart [--wait-seconds N] | rollback | carry [--plist FILE] (--dry-run | --apply: then restarts a running agent)";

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
    if bundle_root().is_none() && !matches!(args.first().map(String::as_str), Some("status" | "carry")) {
        eprintln!("dictation app: this binary is not inside an app bundle");
        return 2;
    }
    match args.first().map(String::as_str) {
        Some("status") if args.len() == 1 => {
            println!("{}   (these grants are the calling process's)", permissions_line());
            let pid = serving_label().as_deref().and_then(pid_of);
            match agent_reported(pid) {
                Some(a) => println!("[app] the running agent (pid {}), from its own log since {}: tap={} accessibility={} microphone={}{}", a["pid"], a["started"].as_str().unwrap_or("?"),
                    a["tap"].as_str().unwrap_or("not logged"), a["accessibility"].as_str().unwrap_or("not logged"), a["microphone"].as_str().unwrap_or("not logged"),
                    a["code_signature"].as_str().map(|c| format!(" signature: {c}")).unwrap_or_default()),
                None => println!("[app] the running agent: {}", pid.map(|p| format!("pid {p}, no start of it in {}", log_file().display())).unwrap_or_else(|| "none running".into())),
            }
            0
        }
        // The bare install's settings into the settings folder (what a handover does first; item 805).
        Some("carry") => {
            let rest = &args[1..];
            let plist = rest.iter().position(|a| a == "--plist").and_then(|i| rest.get(i + 1)).map(PathBuf::from).unwrap_or_else(legacy_plist);
            let (dry, apply) = (rest.iter().any(|a| a == "--dry-run"), rest.iter().any(|a| a == "--apply"));
            if dry == apply {
                return super::usage(USAGE);
            }
            match carry_bare_settings(&plist, apply) {
                Ok(m) if !apply => {
                    println!("{m}");
                    0
                }
                // The agent reads config.toml's start-only settings ([orca_speech] port) once: a carry onto a
                // running agent restarts it (item 839), or says it must be restarted.
                Ok(m) => {
                    println!("{m}");
                    if bundle_root().is_none() {
                        println!("an agent already running reads these settings only when it starts: run `app restart` with the app's own binary");
                        return 0;
                    }
                    match restart(Duration::from_secs(900)) {
                        Ok(r) => {
                            println!("{r}");
                            0
                        }
                        Err(e) => {
                            eprintln!("dictation app carry: carried, but the agent was not restarted: {e}; it reads the settings when it starts again (`app restart`)");
                            1
                        }
                    }
                }
                Err(e) => {
                    eprintln!("dictation app carry: {e}");
                    2
                }
            }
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
        // Both slots; a slot that was not registered is not an error unless neither unregisters.
        Some("unregister") if args.len() == 1 => {
            let results: Vec<(String, Result<(), String>)> = agent_labels().into_iter().map(|l| (unregister(&plist_of(&l)), l)).map(|(r, l)| (l, r)).collect();
            let text = results.iter().map(|(l, r)| format!("{l}: {}", r.as_ref().map(|()| "unregistered".to_string()).unwrap_or_else(|e| e.clone()))).collect::<Vec<_>>().join("; ");
            say(if results.iter().any(|(_, r)| r.is_ok()) { Ok(text) } else { Err(text) })
        }
        // The raw calls, each run by hand_over in a launch of its own; a person uses `register` and `rollback`.
        // `register-slot:<label>` / `unregister-slot:<label>` name one of this bundle's two slot labels in full.
        Some(v) if args.len() == 1 && (v.starts_with("register-slot:") || v.starts_with("unregister-slot:")) => {
            let (verb, label) = v.split_once(':').unwrap_or_default();
            if !agent_labels().iter().any(|l| l == label) {
                eprintln!("dictation app: {label} is not one of this app's agent labels ({})", agent_labels().join(", "));
                return 64;
            }
            if verb == "register-slot" {
                say(register(&plist_of(label)).map(|()| format!("registered {label}")))
            } else {
                say(unregister(&plist_of(label)).map(|()| format!("unregistered {label}")))
            }
        }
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
        // This app's agent loaded (either slot): handed over to the other slot, whatever the bare label holds.
        assert_eq!(restart_plan(&Job::App { running: true }, &Job::None), RestartPlan::Reregister);
        assert_eq!(restart_plan(&Job::App { running: false }, &bare), RestartPlan::Reregister);
        // A 6.13.x agent on the bare label (the first Mac on the cask, 2026-12-12): handed over to this version's agent.
        assert_eq!(restart_plan(&Job::None, &Job::App { running: true }), RestartPlan::HandOver);
        // The bare install, never set up as the app: left alone; nothing at all: nothing.
        assert!(matches!(restart_plan(&Job::None, &bare), RestartPlan::LeaveBare(_)));
        assert_eq!(restart_plan(&Job::None, &Job::None), RestartPlan::Nothing);
    }

    /// Item 839: a carry onto an agent already running the new binary must still restart it, in place.
    #[test]
    fn a_settings_layer_written_after_the_agent_started_makes_it_stale() {
        let cfg = PathBuf::from("/s/config.toml");
        let host = PathBuf::from("/s/hosts/mac.d");
        let at = |m: Option<f64>| vec![(cfg.clone(), m), (host.clone(), None)];
        // Started at 100 on a binary created at 50.
        assert_eq!(stale(Some(100.0), Some(50.0), &at(Some(90.0))), Stale::No, "read at its start");
        assert_eq!(stale(Some(100.0), Some(50.0), &at(None)), Stale::No, "an absent layer");
        assert_eq!(stale(Some(100.0), Some(50.0), &at(Some(130.0))), Stale::Settings(cfg.clone()), "the carry after the upgrade");
        assert_eq!(stale(Some(100.0), Some(50.0), &at(Some(100.001))), Stale::Settings(cfg.clone()), "a millisecond after its start");
        assert_eq!(stale(Some(100.0), Some(50.0), &at(Some(99.999))), Stale::No, "a millisecond before: the handover's own carry");
        assert_eq!(stale(Some(100.0), Some(50.0), &[(cfg.clone(), Some(10.0)), (host.clone(), Some(120.0))]), Stale::Settings(host.clone()), "a drop-in added");
        // The binary decides first: a newer one (or anything unknown) is a handover, which reads the settings too.
        assert_eq!(stale(Some(100.0), Some(150.0), &at(Some(130.0))), Stale::Program);
        assert_eq!(stale(None, Some(50.0), &at(None)), Stale::Program);
        assert_eq!(stale(Some(100.0), None, &at(None)), Stale::Program);
    }

    #[test]
    fn handover_goes_to_the_slot_nobody_holds() {
        let (a, b) = ("x.agent".to_string(), "x.agent.b".to_string());
        let bare = Job::Bare("/b".into());
        let none = [(a.clone(), Job::None), (b.clone(), Job::None)];
        // No slot loaded: slot A replaces whatever the bare label holds.
        assert_eq!(handover_plan(&none, &Job::None), (a.clone(), Earlier::None));
        assert_eq!(handover_plan(&none, &bare), (a.clone(), Earlier::Bare));
        assert_eq!(handover_plan(&none, &Job::App { running: true }), (a.clone(), Earlier::OldAgent));
        // An upgrade from 6.13.5/6.13.6 (slot A runs the old code): slot B, while A keeps serving.
        let on_a = [(a.clone(), Job::App { running: true }), (b.clone(), Job::None)];
        assert_eq!(handover_plan(&on_a, &Job::None), (b.clone(), Earlier::Slot(a.clone())));
        // The next upgrade goes back to A; a bare install parked meanwhile changes nothing.
        let on_b = [(a.clone(), Job::None), (b.clone(), Job::App { running: true })];
        assert_eq!(handover_plan(&on_b, &bare), (a.clone(), Earlier::Slot(b.clone())));
        // A slot loaded but not running (spawn refused) is still the one being replaced, never the target.
        let stuck_a = [(a.clone(), Job::App { running: false }), (b.clone(), Job::None)];
        assert_eq!(handover_plan(&stuck_a, &Job::None), (b.clone(), Earlier::Slot(a.clone())));
        // Both loaded: the running one is replaced; the other (left over) is the target, re-registered fresh.
        let both = [(a.clone(), Job::App { running: false }), (b.clone(), Job::App { running: true })];
        assert_eq!(handover_plan(&both, &Job::None), (a, Earlier::Slot(b)));
    }

    #[test]
    fn codesigning_refusal_read_from_launchd() {
        // A developer's Mac, 2026-12-12: the first spawn of the re-registered label.
        let refused = "gui/501/x = {\n\tmanaged_by = com.apple.xpc.ServiceManagement\n\tstate = spawn scheduled\n\tlast exit reason = OS_REASON_CODESIGNING\n\tjob state = spawn failed\n}";
        assert!(codesigning_refused(refused));
        assert!(!codesigning_refused(&refused.replace("spawn scheduled", "running")));
        assert!(!codesigning_refused("gui/501/x = {\n\tstate = spawn scheduled\n\tlast exit code = 78: EX_CONFIG\n}"));
        assert!(!codesigning_refused(""));
    }

    #[test]
    fn plist_names() {
        // Outside a bundle (a test) the identifier is brand.toml's; the agent's label is never the bare install's.
        assert_eq!(bare_label(), identity::RDNS);
        assert_eq!(agent_label(), format!("{}.agent", identity::RDNS));
        assert_ne!(agent_label(), bare_label());
        assert_eq!(plist_name(), format!("{}.agent.plist", identity::RDNS));
        // Two slots, A the label 6.13.5/6.13.6 registered, B beside it; neither is the bare install's.
        assert_eq!(agent_labels(), [format!("{}.agent", identity::RDNS), format!("{}.agent.b", identity::RDNS)]);
        assert_eq!(plist_of(&agent_labels()[1]), format!("{}.agent.b.plist", identity::RDNS));
        assert!(!agent_labels().contains(&bare_label()));
        assert_eq!(retired_agent_plist_name(), format!("{}.plist", identity::RDNS));
        // retired_plist() itself names the live LaunchAgents folder, which the test tripwire refuses.
        assert_eq!(retired_of(Path::new("/x/LaunchAgents/a.plist")), PathBuf::from("/x/LaunchAgents/a.plist.retired-by-app"));
    }

    #[test]
    fn the_agents_own_state_comes_from_its_log() {
        let log = "2026-12-21 16:00:00  === inkwire starting ===\n2026-12-21 16:00:00  pid=41 host=a shell=rust\n2026-12-21 16:00:00  [firewall] not creating a tap: accessibility=false\n\
2026-12-21 16:57:00  === inkwire starting ===\n2026-12-21 16:57:00  version=6.21.0\n2026-12-21 16:57:00  pid=962 host=a shell=rust\n\
2026-12-21 16:57:00  [app] bundle /Applications/X.app agent=enabled accessibility=granted microphone=not-determined automation=granted\n\
2026-12-21 16:57:01  [firewall] armed at HID point, head of chain\n2026-12-21 16:57:06  [gpt-dictate] microphone DENIED\n";
        let a = agent_state_from_log(log, 962).expect("pid 962 started");
        assert_eq!(a["started"], "2026-12-21 16:57:00");
        assert_eq!(a["accessibility"], "granted");
        assert_eq!(a["tap"], "armed");
        assert_eq!(a["microphone"], "not-determined");
        assert_eq!(a["microphone_last_answer"], "microphone DENIED");
        // The earlier process's refusal is not this one's, and a pid with no start is None.
        assert_eq!(agent_state_from_log(log, 41).unwrap()["tap"], "refused: no Accessibility");
        assert!(agent_state_from_log(log, 7).is_none());
    }
}
