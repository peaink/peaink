//! The local speech engine on Linux (feature `local-asr`, off in every public build): dictation-core's `local_asr`
//! with this seat's folders, HTTPS client and probes. Every rule is the core's (`crates/core/src/local_asr/`).
//!
//! - models and the helper's log: `~/.local/share/dictation/local-asr/` (beside the ChatGPT sign-in file);
//! - the helper: `DICTATION_LOCAL_ASR_HELPER`, else beside this binary, else `local-asr/bin`;
//! - the choice: config.toml's `[engine]` in the settings folder, read at each dictation. When it is chosen it wins
//!   over the seat's own `engine` key (the endpoint or ChatGPT), and when it cannot run the dictation fails with its
//!   message rather than go to another engine.

use super::paths::{log, Paths};
use dictation_core::local_asr::catalog::Model;
use dictation_core::local_asr::setting::{self, Want};
use dictation_core::local_asr::{choice, cli, download::Fetch, engine::LocalEngine, helper, screen, sys};
use dictation_core::transcriber::Error;
use std::path::PathBuf;
use std::sync::Arc;

pub fn models_dir(p: &Paths) -> PathBuf {
    p.chatgpt_dir.parent().map(|d| d.join("local-asr")).unwrap_or_else(|| p.chatgpt_dir.join("../local-asr"))
}

pub fn helper(p: &Paths) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok().and_then(|e| e.canonicalize().ok())?;
    choice::helper_path(dictation_core::env::var_os("DICTATION_LOCAL_ASR_HELPER").map(PathBuf::from), &exe, &models_dir(p))
}

/// The engine for the person's choice, or why it cannot run, or None for the seat's own engine.
pub fn resolve(p: &Paths) -> Option<Result<Arc<LocalEngine>, Error>> {
    let cfg = dictation_core::layers::FolderConfig::load_for(&p.inkwire_conf, super::paths::KNOWN, &super::paths::computer()).ok()?;
    let dir = models_dir(p);
    choice::resolve(&cfg.extra, &dir, helper(p), Some(dir.join("helper.log")), log)
}

/// Whether a helper ships beside this binary (a developer's build, or forced): then none is downloaded.
fn helper_beside_app() -> bool {
    dictation_core::env::var_os("DICTATION_LOCAL_ASR_HELPER").is_some() || std::env::current_exe().ok().and_then(|e| e.canonicalize().ok()).and_then(|e| e.parent().map(|d| d.join(choice::HELPER).is_file())).unwrap_or(false)
}

/// The screen's and the command line's host on this seat.
pub struct Linux {
    models: PathBuf,
    helper: Option<PathBuf>,
    conf: PathBuf,
    http: dictation_linux::http::Ureq,
}

impl Linux {
    pub fn new(p: &Paths) -> Linux {
        Linux { models: models_dir(p), helper: helper(p), conf: p.inkwire_conf.clone(), http: dictation_linux::http::Ureq }
    }
}

impl screen::Host for Linux {
    fn models_dir(&self) -> PathBuf {
        self.models.clone()
    }
    fn fetch(&self) -> &(dyn Fetch + Sync) {
        &self.http
    }
    fn free_bytes(&self, dir: &std::path::Path) -> Option<u64> {
        sys::free_bytes(dir)
    }
    fn total_memory_gib(&self) -> u64 {
        sys::total_memory_gib()
    }
    fn helper_pin(&self) -> Option<helper::Pin> {
        helper::pin(&std::env::current_exe().ok()?)
    }
    fn helper_beside_app(&self) -> bool {
        helper_beside_app()
    }
    fn in_use(&self) -> Option<&'static Model> {
        let cfg = dictation_core::layers::FolderConfig::load_for(&self.conf, super::paths::KNOWN, &super::paths::computer()).ok()?;
        choice::from_extra(&cfg.extra).ok().flatten().map(|c| c.model)
    }
    fn idle_s(&self) -> u64 {
        dictation_core::layers::FolderConfig::load_for(&self.conf, super::paths::KNOWN, &super::paths::computer()).map(|c| choice::idle_s(&c.extra)).unwrap_or(choice::DEFAULT_IDLE_S)
    }
    fn write_choice(&self, want: Want) -> Result<(), String> {
        setting::apply(&self.conf.join(dictation_core::layers::CONFIG_FILE), want)
    }
    fn stop_helper(&self) {
        choice::stop_shared();
        sys::end_helper(&self.models.join(choice::PID_FILE));
    }
}

impl cli::Host for Linux {
    fn helper(&self) -> Option<PathBuf> {
        self.helper.clone()
    }
}

/// The pill menu's local speech engine item: starts `<seat> engine-window` and returns at once (a process of its own;
/// a second start finds the window's lock held and leaves). The child is reaped on a small thread. `pick_time`, the
/// X server time of the menu pick, goes to the window as a startup notification ID (`…_TIME<time>`), so the window
/// manager focuses the window the person just asked for (xfwm4 does anyway; mutter's focus-stealing prevention
/// wants the time).
pub fn open_window(pick_time: Option<u32>) {
    let Ok(exe) = std::env::current_exe() else { return };
    let mut cmd = std::process::Command::new(&exe);
    cmd.arg("engine-window").stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null());
    // Never a launcher's ID this process was given at its own start (it is spent); only this pick's.
    cmd.env_remove("DESKTOP_STARTUP_ID").env_remove("XDG_ACTIVATION_TOKEN");
    if let Some(t) = pick_time.filter(|&t| t != 0) {
        cmd.env("DESKTOP_STARTUP_ID", format!("{}-engine-window-{}_TIME{t}", dictation_core::brand::identity::NAME, std::process::id()));
    }
    match cmd.spawn() {
        Ok(mut child) => {
            log(&format!("[local-asr] engine window opened (pid {})", child.id()));
            let _ = std::thread::Builder::new().name("engine-window-reap".into()).stack_size(32 * 1024).spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => log(&format!("[local-asr] engine window could not start: {e}")),
    }
}

/// `<seat> engine-window [--demo NAME] [--appearance light|dark] [--shot FILE.png] [--dump]` (dictation-linux's
/// `engine_window`).
pub fn window(p: &Paths, args: &[String]) -> i32 {
    let host: Arc<dyn screen::Host> = Arc::new(Linux::new(p));
    let name = dictation_core::display_name::load(&p.inkwire_conf).unwrap_or_else(|_| dictation_core::display_name::DEFAULT.to_string());
    dictation_linux::engine_window::run(Some((host, models_dir(p))), &name, args, log)
}

/// `dictation local-engine …` (dictation-core's `local_asr::cli`).
pub fn cli(p: &Paths, args: &[String]) -> i32 {
    sys::on_interrupt();
    cli::run(Arc::new(Linux::new(p)), args, &mut std::io::stdout(), &mut std::io::stderr())
}
