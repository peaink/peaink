//! `<seat> orca-speech url | key | serve [--port N] [--auth FILE]`: the OpenAI-compatible speech endpoint Orca's
//! microphone uses, on Linux (item 375, 2026-12-08, for a headless hub: no display, no keyboard, no audio device, no
//! Secret Service). The server and its chain are dictation-core's `speech_server` and `gpt_chain`, the Mac's one
//! implementation; this is what they read on Linux:
//!
//! | What | Where (environment override first) |
//! | --- | --- |
//! | The ChatGPT sign-in | `--auth FILE` (0600; `gpt-dictate login --device --auth FILE` writes it), else `DICTATION_GPT_CODEX_HOME/auth.json`, else the seat's store (Secret Service, else `~/.local/share/dictation/chatgpt/auth.json`) |
//! | Proxy mode (transcription through a proxy with a static key; no sign-in; polish off) | `DICTATION_GPT_PROXY_URL` and `DICTATION_GPT_PROXY_KEY_FILE`, else config.toml's `[gpt_proxy]` `url` and `key_file` in the settings folder (dictation-core's `chatgpt::proxy`) |
//! | The API key | `DICTATION_ORCA_SPEECH_KEY_FILE`, else `~/.local/state/dictation/orca-speech-key` (0600, made on first start) |
//! | The `gpt-dictate` switch (`live` to serve) | `DICTATION_GPT_DICTATE`, else the first word of `gpt-dictate` in the settings folder |
//! | polish.toml, custom-spelling.toml, keyterms.toml | the settings folder's layers (`DICTATION_CONFIG_DIR`, else `~/.config/dictation`), each file's own override (`DICTATION_POLISH_FILE`, `DICTATION_CUSTOM_SPELLING_FILE`, `DICTATION_KEYTERMS_FILE`) |
//! | Staged uploads, kept clips, a long recording's chunks | `DICTATION_GPT_RECORDINGS_DIR`, else `~/.cache/<seat>/orca-speech` (0700) |
//! | The account's model list | `DICTATION_POLISH_MODELS_FILE`, else beside `--auth FILE`, else `~/.local/state/dictation/polish-models.json` |
//! | The log (never text) | stderr (the service manager's journal) |
//!
//! Nothing here opens the pill, X11, Wayland, a portal, evdev or the microphone; the sign-in store is opened once.

use super::engine;
use super::paths::{log, Paths};
use dictation_core::chatgpt::store::SecretStore;
use dictation_core::chatgpt::ChatGpt;
use dictation_core::speech_server::{self as server, Host};
use std::path::PathBuf;
use std::sync::OnceLock;

struct Linux {
    p: Paths,
    store: OnceLock<Box<dyn SecretStore + Send + Sync>>,
}

static HOST: OnceLock<Linux> = OnceLock::new();

impl Linux {
    fn store(&self) -> &(dyn SecretStore + Send + Sync) {
        &**self.store.get_or_init(|| engine::token_store(&self.p))
    }
}

impl dictation_core::gpt_chain::Shell for Linux {
    fn log(&self, line: &str) {
        log(line)
    }
    fn with_chatgpt(&self, f: &mut dyn FnMut(&ChatGpt)) {
        let http = dictation_linux::http::Ureq;
        let ep = engine::endpoints(&self.p);
        let hint = engine::login_hint();
        // Proxy mode opens no sign-in store at all.
        let store: &(dyn SecretStore + Send + Sync) = if ep.proxy.asked() { &dictation_core::chatgpt::proxy::NoStore } else { self.store() };
        f(&ChatGpt { endpoints: &ep, http: &http, store, clock: &dictation_core::time::SystemClock, user_agent: engine::USER_AGENT, login_hint: &hint, log: &log })
    }
    fn recordings_dir(&self) -> PathBuf {
        dictation_core::env::var_os("DICTATION_GPT_RECORDINGS_DIR").filter(|d| !d.is_empty()).map(PathBuf::from).unwrap_or_else(|| self.p.cache.join("orca-speech"))
    }
    fn keyterms_for_polish(&self, text: &str) -> Vec<String> {
        let Some((list, k)) = engine::keyterms(&self.p) else { return Vec::new() };
        k.for_polish(&list, text, dictation_core::env::var("DICTATION_KEYTERMS_POLISH").as_deref() == Ok("candidates"))
    }
    fn models_cache(&self) -> PathBuf {
        let file = dictation_core::polish_models::CACHE_FILE;
        if let Some(p) = dictation_core::env::var_os("DICTATION_POLISH_MODELS_FILE").filter(|p| !p.is_empty()) {
            return p.into();
        }
        if let Some(a) = engine::auth_file() {
            let mut n = a.as_os_str().to_owned();
            n.push(format!(".{file}"));
            return n.into();
        }
        if let Some(d) = dictation_core::env::var_os("DICTATION_GPT_CODEX_HOME").filter(|d| !d.is_empty()) {
            return PathBuf::from(d).join(file);
        }
        self.p.app_state.join(file)
    }
}

impl Host for Linux {
    fn settings_dir(&self) -> PathBuf {
        self.p.inkwire_conf.clone()
    }
    fn polish_settings(&self) -> Result<dictation_core::polish::Settings, Vec<String>> {
        match dictation_core::layers::polish(&engine::resolved(&self.p, dictation_core::layers::Kind::Polish)) {
            Ok(Some((s, _))) => Ok(s),
            Ok(None) => Err(vec!["no polish: the built-in styles are off ([builtin] polish = false) and there is no polish.toml".into()]),
            Err(p) => Err(vec![p.to_string()]),
        }
    }
    fn polish_file(&self) -> PathBuf {
        engine::resolved(&self.p, dictation_core::layers::Kind::Polish).own()
    }
    fn custom_spelling(&self) -> std::sync::Arc<dictation_core::custom_spelling::CustomSpelling> {
        engine::spelling(&self.p)
    }
    fn key_file(&self) -> PathBuf {
        server::key_path(self.p.app_state.join("orca-speech-key"))
    }
    fn command(&self) -> String {
        super::paths::seat_name().into()
    }
    fn retry_command(&self) -> String {
        format!("{}{} transcribe", super::paths::seat_name(), engine::auth_file().map(|a| format!(" --auth {}", a.display())).unwrap_or_default())
    }
    fn serve_options(&self) -> &'static str {
        " [--auth FILE]"
    }
    fn usage_note(&self) -> String {
        "\n--auth FILE: the ChatGPT sign-in file (`gpt-dictate login --device --auth FILE` writes it); without it the seat's own sign-in.\nIt serves only while the gpt-dictate switch is live (DICTATION_GPT_DICTATE=live, or `live` in gpt-dictate in the settings folder).".into()
    }
    fn serve_note(&self) -> Option<String> {
        let sign_in = if engine::proxy(&self.p).asked() { "none (proxy mode)".to_string() } else { self.store().location(dictation_core::chatgpt::store::Item::Auth) };
        Some(format!("ChatGPT sign-in: {sign_in}; settings folder {}; gpt-dictate {}", self.p.inkwire_conf.display(), dictation_core::switches::GPT_DICTATE.read_in(&self.p.inkwire_conf).1))
    }
}

/// `orca-speech …` with the seat's paths.
pub fn cli(p: Paths, args: &[String]) -> i32 {
    let h: &'static Linux = HOST.get_or_init(|| Linux { p, store: OnceLock::new() });
    server::cli(h, args)
}
