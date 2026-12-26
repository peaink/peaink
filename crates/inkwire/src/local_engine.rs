//! The local speech engine on Windows (feature `local-asr`, off in every public build): dictation-core's
//! `local_asr` with this PC's folders, WinHTTP and probes. Every rule is the core's (`crates/core/src/local_asr/`).
//!
//! - models and the helper's log: `%LOCALAPPDATA%\dictation\local-asr\` (the state folder; local, never roaming);
//! - the helper: `DICTATION_LOCAL_ASR_HELPER`, else `dictation-local-asr.exe` beside this binary, else `local-asr\bin`;
//! - the choice: config.toml's `[engine]` (read with the rest of config.toml), in the dictation path before ChatGPT.
//!   When it is chosen and cannot run, the dictation fails with its message rather than go to ChatGPT.

use crate::config::Config;
use dictation_core::local_asr::catalog::Model;
use dictation_core::local_asr::setting::{self, Want};
use dictation_core::local_asr::{choice, cli, download::Fetch, engine::LocalEngine, helper, screen};
use dictation_core::transcriber::Error;
use std::path::PathBuf;
use std::sync::Arc;

pub fn models_dir(cfg: &Config) -> PathBuf {
    cfg.state_dir.join("local-asr")
}

pub fn helper(cfg: &Config) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    choice::helper_path(dictation_core::env::var_os("DICTATION_LOCAL_ASR_HELPER").map(PathBuf::from), &exe, &models_dir(cfg))
}

/// The engine for the person's choice, or why it cannot run, or None for ChatGPT.
pub fn resolve(cfg: &Config) -> Option<Result<Arc<LocalEngine>, Error>> {
    let dir = models_dir(cfg);
    choice::resolve(&cfg.folder.extra, &dir, helper(cfg), Some(dir.join("helper.log")), crate::log::line)
}

/// Whether a helper ships beside this binary (a developer's build, or forced): then none is downloaded.
fn helper_beside_app() -> bool {
    dictation_core::env::var_os("DICTATION_LOCAL_ASR_HELPER").is_some() || std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join(choice::HELPER).is_file())).unwrap_or(false)
}

/// Why the engine cannot run while Smart App Control is on (read after "This computer cannot run it: ").
pub const SMART_APP_CONTROL: &str = "Windows' Smart App Control is on, and it blocks programs that are not signed by a publisher Windows recognises, which the engine's helper is not";

/// The screen's and the command line's host on this PC.
pub struct Win {
    cfg: Config,
}

impl Win {
    pub fn new(cfg: Config) -> Win {
        Win { cfg }
    }
}

impl screen::Host for Win {
    fn models_dir(&self) -> PathBuf {
        models_dir(&self.cfg)
    }
    fn fetch(&self) -> &(dyn Fetch + Sync) {
        &dictation_win::http::WinHttp
    }
    fn free_bytes(&self, dir: &std::path::Path) -> Option<u64> {
        dictation_win::http::free_bytes(dir)
    }
    fn total_memory_gib(&self) -> u64 {
        dictation_win::http::total_memory_gib()
    }
    /// The processor, unless Smart App Control is on: then the downloaded helper (unsigned) could never start, so the
    /// screen refuses plainly before any download, as it does for a processor without AVX2.
    fn cpu(&self) -> dictation_core::local_asr::fit::Cpu {
        if dictation_win::http::smart_app_control_on() && !helper_beside_app() {
            return dictation_core::local_asr::fit::Cpu::Unsupported(SMART_APP_CONTROL);
        }
        dictation_core::local_asr::fit::this_cpu()
    }
    fn helper_pin(&self) -> Option<helper::Pin> {
        helper::pin(&std::env::current_exe().ok()?)
    }
    fn helper_beside_app(&self) -> bool {
        helper_beside_app()
    }
    fn in_use(&self) -> Option<&'static Model> {
        choice::from_extra(&self.cfg.folder_now().extra).ok().flatten().map(|c| c.model)
    }
    fn idle_s(&self) -> u64 {
        choice::idle_s(&self.cfg.folder_now().extra)
    }
    fn write_choice(&self, want: Want) -> Result<(), String> {
        setting::apply(&self.cfg.settings_dir.join(dictation_core::layers::CONFIG_FILE), want)
    }
    fn stop_helper(&self) {
        choice::stop_shared();
        dictation_win::http::end_helper(&models_dir(&self.cfg).join(choice::PID_FILE));
    }
}

impl cli::Host for Win {
    fn helper(&self) -> Option<PathBuf> {
        helper(&self.cfg)
    }
}

/// The resident's side of the pill menu's "Speech on this computer…": starts `dictation.exe engine-window` and returns
/// at once (the window is a process of its own; a second start brings an open one forward). The child is reaped on a
/// small thread so it never lingers.
#[cfg(windows)]
pub fn open_window() {
    let Ok(exe) = std::env::current_exe() else { return };
    match std::process::Command::new(&exe).arg("engine-window").stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).spawn() {
        Ok(mut child) => {
            crate::log::line(&format!("[local-asr] engine window opened (pid {})", child.id()));
            let _ = std::thread::Builder::new().name("engine-window-reap".into()).stack_size(32 * 1024).spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => crate::log::line(&format!("[local-asr] engine window could not start: {e}")),
    }
}

/// `dictation engine-window [--demo NAME] [--appearance light|dark] [--shot FILE.bmp] [--dump]` (dictation-win's
/// `engine_window`).
#[cfg(windows)]
pub fn window(cfg: &Config, args: &[String]) -> i32 {
    let name = crate::name::current(cfg);
    let host: Arc<dyn screen::Host> = Arc::new(Win::new(cfg.clone()));
    dictation_win::engine_window::run(Some(host), &name, args)
}

/// `dictation local-engine …` (dictation-core's `local_asr::cli`).
pub fn cli(cfg: &Config, args: &[String]) -> i32 {
    dictation_win::http::on_ctrl_c(&cli::CANCEL);
    cli::run(Arc::new(Win::new(cfg.clone())), args, &mut std::io::stdout(), &mut std::io::stderr())
}
