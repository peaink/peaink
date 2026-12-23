//! Orca IDE's microphone through the ⌥⌥ chain: this Mac's side of dictation-core's speech endpoint
//! (`speech_server`, the one implementation the Linux binary runs too, since 2026-12-08). Here: what the endpoint
//! reads on this Mac (the settings folder, polish.toml and custom spelling through the bridge's layers, the key in the
//! state folder, the recordings folder) and the daemon's start; the server, its chain and `orca-speech url | key |
//! serve` are the core's.

use super::counters::log;
use super::{gpt, polish_call as pc};
use dictation_core::speech_server::{self as server, Host};
use std::path::PathBuf;

pub struct MacHost;
static HOST: MacHost = MacHost;

impl dictation_core::gpt_chain::Shell for MacHost {
    fn log(&self, line: &str) {
        log(line)
    }
    fn with_chatgpt(&self, f: &mut dyn FnMut(&dictation_core::chatgpt::ChatGpt)) {
        gpt::SHELL.with_chatgpt(f)
    }
    fn recordings_dir(&self) -> PathBuf {
        gpt::recordings_dir()
    }
    fn keyterms_for_polish(&self, text: &str) -> Vec<String> {
        gpt::SHELL.keyterms_for_polish(text)
    }
    fn models_cache(&self) -> PathBuf {
        pc::models_path()
    }
    fn run(&self, program: &str, args: &[&str], timeout: std::time::Duration) -> Option<Vec<u8>> {
        gpt::SHELL.run(program, args, timeout)
    }
}

impl Host for MacHost {
    fn settings_dir(&self) -> PathBuf {
        crate::config::get().config_dir.clone()
    }
    fn polish_settings(&self) -> Result<dictation_core::polish::Settings, Vec<String>> {
        pc::load_now()
    }
    fn polish_file(&self) -> PathBuf {
        pc::file_path()
    }
    fn custom_spelling(&self) -> std::sync::Arc<dictation_core::custom_spelling::CustomSpelling> {
        crate::spelling_tools::live(&|l| log(l))
    }
    fn key_file(&self) -> PathBuf {
        server::key_path(crate::config::get().state_dir.join("orca-speech-key"))
    }
    fn command(&self) -> String {
        dictation_core::brand::identity::NAME.into()
    }
    fn retry_command(&self) -> String {
        format!("{} transcribe", gpt::cli())
    }
    fn usage_note(&self) -> String {
        format!("\nThe daemon runs the same listener on DICTATION_ORCA_SPEECH_PORT, else config.toml [orca_speech] port (default {}; 0 = off).", server::DEFAULT_PORT)
    }
}

/// Daemon start: listen unless DICTATION_ORCA_SPEECH_PORT=0. A scratch copy listens only when the
/// port is named, by the variable or by its config.toml's `[orca_speech] port` (test-app-handover's
/// carry scenario, item 839): the live bridge already holds 47622.
pub fn start_in_daemon() {
    if super::cues::scratch() && dictation_core::env::var_os("DICTATION_ORCA_SPEECH_PORT").is_none() && !crate::config::orca_speech_port_named() {
        return log("[orca-speech] off in a scratch copy (the live bridge holds the default port; set DICTATION_ORCA_SPEECH_PORT or config.toml [orca_speech] port)");
    }
    let p = match crate::config::orca_speech_port() {
        Ok(Some(p)) => p,
        Ok(None) => return log("[orca-speech] off (DICTATION_ORCA_SPEECH_PORT=0 or config.toml [orca_speech] port = 0)"),
        Err(e) => return log(&format!("[orca-speech] *** off: {e} ***")),
    };
    let Some(k) = server::key(&HOST, true) else { return log(&format!("[orca-speech] *** cannot read or create {}; not listening", HOST.key_file().display())) };
    server::start(&HOST, p, k, false);
}

pub fn cli(args: &[String]) -> i32 {
    server::cli(&HOST, args)
}
