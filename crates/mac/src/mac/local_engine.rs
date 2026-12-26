//! The local speech engine on the Mac (feature `local-asr`, off in every public build): dictation-core's
//! `local_asr`, with this Mac's folders, HTTPS client and probes. The engine itself, its helper and every rule are
//! the core's (`crates/core/src/local_asr/`); this file only says where things are on a Mac.
//!
//! - models and the helper's log: `<state folder>/local-asr/` (~/Library/Application Support/dictation/local-asr);
//! - the helper: `DICTATION_LOCAL_ASR_HELPER`, else beside this binary, else the bundle's `Contents/Helpers`, else
//!   `local-asr/bin` (dictation-core's `choice::helper_path`);
//! - the choice: config.toml's `[engine]` (`speech = "local"`, `local_model`, `local_idle_s`), read at each dictation.

use super::counters::log;
use dictation_core::local_asr::catalog::Model;
use dictation_core::local_asr::setting::{self, Want};
use dictation_core::local_asr::{choice, cli, download::Fetch, engine::LocalEngine, helper, screen, sys};
use dictation_core::transcriber::Error;
use std::path::PathBuf;
use std::sync::Arc;

pub fn models_dir() -> PathBuf {
    crate::config::get().state_dir.join("local-asr")
}

pub fn helper() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok().and_then(|p| p.canonicalize().ok())?;
    choice::helper_path(dictation_core::env::var_os("DICTATION_LOCAL_ASR_HELPER").map(PathBuf::from), &exe, &models_dir())
}

/// The engine for the person's choice (dictation-core's `choice::resolve`), for `gpt_chain::Shell::local_engine`.
pub fn resolve() -> Option<Result<Arc<LocalEngine>, Error>> {
    choice::resolve(&crate::config::folder().extra, &models_dir(), helper(), Some(models_dir().join("helper.log")), log)
}

/// Whether a helper ships beside this binary (a developer's build, or forced): then none is downloaded.
fn helper_beside_app() -> bool {
    if dictation_core::env::var_os("DICTATION_LOCAL_ASR_HELPER").is_some() {
        return true;
    }
    let Some(exe) = std::env::current_exe().ok().and_then(|p| p.canonicalize().ok()) else { return false };
    let Some(dir) = exe.parent() else { return false };
    dir.join(choice::HELPER).is_file() || (dir.file_name().is_some_and(|n| n == "MacOS") && dir.parent().is_some_and(|c| c.join("Helpers").join(choice::HELPER).is_file()))
}

/// The screen's and the command line's host on this Mac.
pub struct Mac;

impl Mac {
    pub fn new() -> Mac {
        Mac
    }
}

impl screen::Host for Mac {
    fn models_dir(&self) -> PathBuf {
        models_dir()
    }
    fn fetch(&self) -> &(dyn Fetch + Sync) {
        &super::http::Ureq
    }
    fn free_bytes(&self, dir: &std::path::Path) -> Option<u64> {
        sys::free_bytes(dir)
    }
    fn total_memory_gib(&self) -> u64 {
        sys::total_memory_gib()
    }
    fn helper_pin(&self) -> Option<helper::Pin> {
        helper::pin(&std::env::current_exe().ok().and_then(|p| p.canonicalize().ok())?)
    }
    fn helper_beside_app(&self) -> bool {
        helper_beside_app()
    }
    fn in_use(&self) -> Option<&'static Model> {
        choice::from_extra(&crate::config::folder().extra).ok().flatten().map(|c| c.model)
    }
    fn idle_s(&self) -> u64 {
        choice::idle_s(&crate::config::folder().extra)
    }
    fn write_choice(&self, want: Want) -> Result<(), String> {
        setting::apply(&crate::config::get().config_dir.join(dictation_core::layers::CONFIG_FILE), want)
    }
    fn stop_helper(&self) {
        choice::stop_shared();
        sys::end_helper(&models_dir().join(choice::PID_FILE));
    }
}

impl cli::Host for Mac {
    fn helper(&self) -> Option<PathBuf> {
        helper()
    }
}

/// `dictation local-engine …` (dictation-core's `local_asr::cli`).
pub fn cli(args: &[String]) -> i32 {
    sys::on_interrupt();
    cli::run(Arc::new(Mac::new()), args, &mut std::io::stdout(), &mut std::io::stderr())
}
