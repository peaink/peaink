//! The dictation app for Windows: one native binary, resident in the
//! signed-in user's session, doing two things:
//!   1. dictation: the Copilot key starts and stops a recording of the default microphone;
//!      ChatGPT transcribes it (the Mac's endpoint and sign-in scheme), the custom spelling is
//!      applied, and the text is pasted where the user is typing;
//!   2. the receiver: dictations the Mac sends into C:\ProgramData\dictation\queue
//!      are pasted the same way (replacing the PowerShell typing daemon, retired 2026-11-26; git tag v5.6.0).
//!
//! Footprint: no polling and no timers while idle; the queue is watched with a blocking
//! ReadDirectoryChangesW and the key with a listen-only low-level hook.
//!
//! `dictation spec` prints every command as JSON. Exit codes: 0 ok · 1 network or server
//! (retry) · 2 sign-in needed · 3 nothing heard · 64 usage · 70 internal · 75 already running.

#![cfg_attr(windows, windows_subsystem = "windows")]
// The host build (Mac) compiles only the platform-free parts for tests and conformance;
// the Windows-only code they serve looks unused there.
#![cfg_attr(not(windows), allow(dead_code, unused_imports))]

mod config;
mod folder_pick;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(all(windows, feature = "local-asr"))]
mod local_engine;
mod log;
mod name;
#[cfg(windows)]
mod resident;
mod styles;

use config::Config;
use dictation_core::chatgpt::{self, signin::Next, ChatGpt, ErrorKind};
use dictation_core::transcriber::{self, Upload};
use dictation_core::custom_spelling;
use serde_json::json;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// This PC's ChatGPT account: dictation-core's sign-in, refresh and transcription over WinHTTP,
/// with the sign-in kept in `chatgpt\auth.json` (the core's FileStore, whose file lock
/// serialises the resident and a `transcribe` run in a shell, in any session).
pub fn with_chatgpt<T>(cfg: &Config, f: impl FnOnce(&ChatGpt) -> T) -> T {
    #[cfg(windows)]
    let http = dictation_win::http::WinHttp;
    #[cfg(not(windows))]
    let http = NoHttp;
    let store = cfg.token_store();
    f(&ChatGpt { endpoints: &cfg.endpoints, http: &http, store: &*store, clock: &dictation_core::time::SystemClock, user_agent: config::USER_AGENT, login_hint: config::LOGIN_HINT, log: &log::line })
}

/// Transcribe a recording on this PC's account: the WAV is measured here (the silence gate's
/// levels), then dictation-core's shared rules and its ChatGPT backend run.
pub fn transcribe_wav(cfg: &Config, wav: &std::path::Path) -> Result<String, chatgpt::Error> {
    #[cfg(windows)]
    let http = dictation_win::http::WinHttp;
    #[cfg(not(windows))]
    let http = NoHttp;
    transcribe_wav_with(cfg, wav, &http)
}

/// The file beside a recording that holds its Ogg Opus copy (the recorder writes it while
/// recording, `dictation_win::audio`).
pub fn opus_path(wav: &std::path::Path) -> std::path::PathBuf {
    wav.with_extension("ogg")
}

/// What is sent for `wav`: an Ogg Opus copy, or the WAV itself when the setting says so or
/// encoding fails. A recording of this resident's (in the recordings folder) uses the copy
/// its recorder wrote beside it; any other WAV, or a recording whose copy is missing, is
/// encoded now (about 6 ms per second of audio) into a file of the resident's own in the
/// recordings folder, never beside a WAV the person named. The core names the upload
/// `audio.ogg`, `audio/ogg`, from its extension. Only a copy made for this attempt or by the
/// recorder is removed afterwards; a retry encodes the kept WAV again.
pub fn transcribe_wav_with(cfg: &Config, wav: &std::path::Path, http: &dyn chatgpt::Http) -> Result<String, chatgpt::Error> {
    // The local engine when the person chose it in config.toml's [engine] (feature local-asr): the WAV itself, never
    // an Opus copy; a choice that cannot run fails with its message, never ChatGPT instead.
    #[cfg(all(windows, feature = "local-asr"))]
    if let Some(local) = local_engine::resolve(cfg) {
        let bytes = std::fs::metadata(wav).map(|m| m.len()).unwrap_or(0);
        let levels = measured(wav);
        return local.and_then(|e| transcriber::transcribe(&*e, &Upload { file: wav, bytes, levels: levels.as_ref() }));
    }
    let size = |p: &std::path::Path| std::fs::metadata(p).map(|m| m.len());
    let wav_bytes = size(wav).map_err(|e| chatgpt::Error::new(ErrorKind::Provider, format!("{}: {e}", wav.display())))?;
    // A file the gate cannot read gets no verdict and is sent as before.
    let levels = measured(wav);
    let mut upload = (wav.to_path_buf(), wav_bytes);
    let mut ours: Option<std::path::PathBuf> = None;
    if cfg.settings.upload == config::Upload::Opus {
        let recorders = wav.parent().is_some_and(|d| same_dir(d, &cfg.recordings_dir()));
        let beside = opus_path(wav);
        let ready = match size(&beside) {
            Ok(n) if recorders && n > 0 => Ok((beside, n)),
            _ => {
                let fresh = if recorders {
                    beside
                } else {
                    let _ = std::fs::create_dir_all(cfg.recordings_dir());
                    cfg.recordings_dir().join(format!("upload-{}-{}.ogg", std::process::id(), dictation_core::time::Clock::now_unix_ms(&dictation_core::time::SystemClock)))
                };
                dictation_core::opus::wav_file_to_ogg_opus(wav, &fresh).map(|e| (fresh, e.bytes))
            }
        };
        match ready {
            Ok((ogg, n)) => {
                logf!("[upload] Ogg Opus {n} bytes for a {wav_bytes}-byte WAV");
                ours = Some(ogg.clone());
                upload = (ogg, n);
            }
            Err(e) => logf!("[upload] no Opus copy ({e}): sending the WAV"),
        }
    }
    let store = cfg.token_store();
    let g = ChatGpt { endpoints: &cfg.endpoints, http, store: &*store, clock: &dictation_core::time::SystemClock, user_agent: config::USER_AGENT, login_hint: config::LOGIN_HINT, log: &log::line };
    let result = transcriber::transcribe(&g, &Upload { file: &upload.0, bytes: upload.1, levels: levels.as_ref() });
    if let Some(ogg) = ours {
        let _ = std::fs::remove_file(ogg);
    }
    result
}

/// The silence gate's measure of a recording, its numbers in the log whether it is sent or not.
fn measured(wav: &std::path::Path) -> Option<dictation_core::audio::Levels> {
    let levels = dictation_core::audio::wav_file_levels(wav).ok();
    if let Some(l) = &levels {
        logf!("[dictate] {}", l.log_line());
    }
    levels
}

fn same_dir(a: &std::path::Path, b: &std::path::Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

/// This CLI's exit codes for the core's error kinds (`spec` lists them).
pub fn exit_code(kind: ErrorKind) -> i32 {
    match kind {
        ErrorKind::Provider | ErrorKind::Store => 1,
        ErrorKind::SignIn => 2,
        ErrorKind::NothingHeard => 3,
    }
}

fn spec() -> serde_json::Value {
    #[allow(unused_mut)]
    let mut v = json!({
        "name": format!("{} (Windows)", dictation_core::brand::identity::NAME),
        "version": VERSION,
        "commands": [
            {"name": "run", "args": [], "about": "resident: Copilot-key dictation and the Mac receiver (the default with no arguments)"},
            {"name": "spec", "args": [], "about": "this JSON"},
            {"name": "version", "args": [], "about": "the version"},
            {"name": "status", "args": [], "about": "JSON: resident running, sign-in state, queue folder, custom spelling, settings"},
            {"name": "transcribe", "args": ["<audio.wav>", "[--raw]"], "about": "transcribe a 16 kHz mono WAV; JSON {text, replaced}; --raw skips the custom spelling"},
            {"name": "refresh", "args": [], "about": "force a token refresh; JSON {ok, expires_unix}"},
            {"name": "gpt-dictate login", "args": ["[--browser | --device]", "[--expect-email <address>]", "[--wait-seconds <n>]"], "about": "sign this PC in to ChatGPT: by default (and with --browser) the browser opens OpenAI's page and the answer comes back to 127.0.0.1:1455 (else 1457), up to 300 s; --device shows a code to type on any phone instead, up to 600 s. JSON {ok, email, plan, replaced}; exit 1 to try again (both ports busy, timed out, network), 2 to start again (refused, the wrong account: nothing saved)"},
            {"name": "signin start", "args": [], "about": "begin this PC's own ChatGPT sign-in; JSON {verification_url, user_code, expires_unix}: the person opens the link anywhere and types the code"},
            {"name": "signin finish", "args": ["[--expect-email <address>]", "[--wait-seconds <n>]"], "about": "wait (default 600 s) for the code to be approved, save auth.json; JSON {ok, email, plan}; exit 1 with {pending: true} to run it again, 2 to start again (expired, or the wrong account: nothing saved)"},
            {"name": "deliver", "args": ["<text-file>"], "about": "paste a UTF-8 file where the user is typing (run in the user's session)"},
            {"name": "custom-spelling lint", "args": ["[--file <path>]"], "about": "validate custom-spelling.toml; exit 2 with the problems (the Mac's command, same messages)"},
            {"name": "custom-spelling apply", "args": ["[--file <path>]"], "about": "print stdin with the custom spelling applied; hits as JSON lines on stderr"},
            {"name": "custom-spelling export|check|write", "args": ["[--file <path>]"], "about": "the Snippets app's Custom spelling view channel: export a JSON document with the file's digest; check or write one read from stdin (write refuses a changed file and renders the Mac's canonical TOML)"},
            {"name": "polish lint|styles|models", "args": ["[--file <path>]", "[--refresh]"], "about": "validate polish.toml (the fleet ships the Mac's file; install.ps1 runs lint on a bundle), print the polish styles as JSON: each style's number, id and name, the current one, the model, or (models) each model entry's configured name and the one sent, the newest of its family in the account's model list (fetched when due, or now with --refresh)"},
            {"name": "keyterms lint|list", "args": ["[--file <path>]"], "about": "validate the keyterms the app reads (the 300 cap, duplicates, sound-alike twins; lint refuses an unknown key the app would ignore) or list them as JSON: without --file the whole chain (built-in list, files, drop-ins, this computer's hosts/<computer>.toml [keyterms] table), with --file exactly those files; run by dictation-core"},
            {"name": "keyterms candidates|correct", "args": ["[--file <path>]"], "about": "read a transcript on stdin: the polish model's candidates as JSON, or the raw path's clear-winner correction (what each dictation gets here)"},
            {"name": "keyterms export|write|add|remove", "args": ["[--file <path>]", "[--target <path>]", "[--term <text>]"], "about": "the Snippets app's Keyterms view channel; edits the settings folder's keyterms.toml unless --target names another file, the other lists read as the app reads them"},
            {"name": "config folder", "args": ["[show | set <dir> | reset]"], "about": "the app's settings-folder setting (settings-folder in the state folder; DICTATION_CONFIG_DIR wins over it): print the settings folder and who chose it, choose an existing folder (a git clone of your settings or a folder in a cloud drive), or go back to the default (the state folder). Takes effect at the next start; the pill menu's Settings folder… picks one and restarts. Exit 2 refused, 64 usage"},
            {"name": "commit", "args": ["--source NAME", "[--no-push]", "[--retries N]"], "about": "the person's own edits in the settings folder's git clone (a hand edit; Snippets.app calls it after its own commit) as one edit(<kinds>) commit with an Edited-By trailer, refused while any customization does not load, then pushed with pull --rebase (uncommitted edits stashed and put back) and retries. Exit 0, 2 a customization does not load, 64 usage, 75 committed not pushed yet, 78 not a clone of its own or a rebase under way"},
            {"name": "--config-dir DIR", "args": ["(before any command)"], "about": "the settings folder for this one run, as DICTATION_CONFIG_DIR (a bot's clone; no running app needed)"},
            {"name": "add", "args": ["<snippet|spelling|keyterm|polish-style|hotkey>", "[entry flags | --entry JSON | --entry-file F|-]", "--source NAME", "[--host NAME|this]", "[--allow-override]", "[--dry-run]", "[--no-git]", "[--no-push]", "[--retries N]", "| <kind> --schema"], "about": "one entry, checked against the kind's schema and the app's own parser over every layer, refused when its key is already defined, written as <kind>.d/<ULID>-<source>.toml in the settings folder (hosts/<computer>.d/ with --host); in a git clone committed alone (trailer Added-By) and pushed, pulling with rebase and retrying with backoff. One JSON object on stdout. Exit 0 written (and pushed), 2 refused, 64 usage, 73 exists, 74 I/O, 75 committed but not pushed yet, 78 a rebase or merge under way"},
            {"name": "config show", "args": ["[--origin]", "[--json]", "[--kind custom_spelling|keyterms|polish]"], "about": "every effective value of config.toml (with this PC's hosts\\<computer>.toml and config.local.toml) and of each customization (the file, its drop-in folder <name>.d\\, this PC's overlay, <name>.local.toml), and with --origin the file each came from (built-in for a default); --json adds the precedence chain"},
            {"name": "config state", "args": ["--dry-run | --apply | --revert"], "about": "the app's own files an older build left in a chosen settings folder (adopt's record) moved to the state folder, as the resident does at its start; --revert puts them back. JSON report; exit 2 when a name is in both folders with different contents"},
            {"name": "pick-folder", "args": [], "about": "the folder picker the pill menu's Settings folder… runs in a process of its own: the chosen folder on stdout, nothing when cancelled"},
            {"name": "--keyterms-panel", "args": ["(stdin: pill L T R B, then pill … and close lines)"], "about": "the key-term panel a click on the idle pill's free area opens (item 571), in a process of its own: every keyterm of the settings folder, add, change and remove in place, each change committed with Edited-By: keyterm-panel and pushed; with DICTATION_KEYTERM_PANEL_PROBE=1 shown without the foreground, taking test commands and printing its state as JSON lines"},
            {"name": "--probe-pill-click-routes", "args": [], "about": "test (item 571): where a press on the idle and the recording pill goes, the key-term panel opened and closed by free clicks, and the pill's memory before the panel opened and after it closed (private working set, else private bytes); needs DICTATION_CONFIG_DIR and DICTATION_STATE_DIR set to scratch folders"},
            {"name": "config path|check|effective|init|adopt", "args": ["[--plain]", "[--kind custom_spelling|keyterms|polish]", "[--example snippets|custom-spelling|keyterms|polish|hotkeys|config]", "[--values-only]", "[--from <dir>]", "[--copy]", "[--dry-run | --apply | --revert]"], "about": "the settings folder (the state folder unless DICTATION_CONFIG_DIR or config folder set chose another; dictation-core layers and folders): custom spelling, keyterms and polish are the built-in defaults with this PC's files over them; config.toml's [builtin] turns the built-in entries off, [files] moves a file. path and check print JSON (check exits 2 on any problem, each with file:line:column); effective prints each customization's value as a dictation uses it; init writes the examples, never over a file; adopt makes this PC read only its own files (adopt --revert undoes it)"},
            {"name": "press-copilot", "args": [], "about": "test: inject the Copilot key (Left Win + Left Shift + F23) as a person would press it"},
            {"name": "rehook", "args": [], "about": "ask this session's resident to install its key hook again (it does so itself after every unlock and wake); exit 1 if none runs here"},
            {"name": "action", "args": ["toggle | start | stop | cancel"], "about": "run a named action in this session's resident, as its triggers do (dictation-core's actions: the dictation key is toggle, the pill's cancel control cancel): toggle starts or stops a dictation, start refuses while one records, stop ends the one recording, cancel drops a recording (nothing uploaded) or aborts its transcription or polish (nothing pasted); exit 1 if none runs here, 64 usage"},
            {"name": "display-name", "args": ["[get | set <name> | reset | check <name>]"], "about": concat!("the name the pill, the idle strip and the menu show (default ", dictation_core::brand_display_name!(), "; the file display-name in the settings folder): print it, set it, reset it, or check a name without saving; at most 32 visible characters, no control characters. The running resident shows a new name at once. Exit 2 when refused, 64 usage")}
        ],
        "exit_codes": {"0": "ok", "1": "network or server, or this PC's sign-in store or its lock: retry", "2": "sign-in needed", "3": "nothing heard", "64": "usage", "70": "internal", "75": "already running"},
        "env": ["DICTATION_STATE_DIR", "DICTATION_QUEUE_DIR", "DICTATION_CUSTOM_SPELLING_FILE", "DICTATION_KEYTERMS_FILE", "DICTATION_POLISH_FILE", "DICTATION_TRANSCRIBE_URL", "DICTATION_REFRESH_URL", "DICTATION_AUTH_ISSUER", "DICTATION_GPT_PROXY_URL", "DICTATION_GPT_PROXY_KEY_FILE"],
        "gpt_proxy": "proxy mode: DICTATION_GPT_PROXY_URL and DICTATION_GPT_PROXY_KEY_FILE together (either set makes the pair the whole setting), else config.toml [gpt_proxy] url and key_file in the settings folder (key_file: ~/ is the profile folder, a relative path the settings folder). Each transcription goes to that URL as the same multipart upload with Authorization: Bearer <the key file's key>; no ChatGPT sign-in is read, refreshed or locked, a 401 is a plain error, polish is off (the transcript is delivered as spoken). Keep the key file in your own profile (its ACL is the folder's). Half set is a configuration error; status shows it under proxy",
        "test_env": {"DICTATION_TEST_TAGGED_TRIGGERS": "1: a scratch resident under validate-live; only keys tagged as inkwire's count; needs its own DICTATION_STATE_DIR; the live sign-in read only, no receiver, no sounds", "DICTATION_TEST_INPUT_WAV": "with DICTATION_TEST_TAGGED_TRIGGERS=1 only: record from this 16 kHz mono 16-bit WAV instead of the microphone"},
        "windows_note": "dictation.exe is a GUI-subsystem program (no console window when it runs at sign-in), so PowerShell does not wait for it unless its output is piped: `dictation status | Out-String`"
    });
    #[cfg(all(windows, feature = "local-asr"))]
    if let Some(c) = v["commands"].as_array_mut() {
        c.push(json!({"name": "local-engine", "args": ["list [--json] | status [--json] | download <model> [--json] | use <model> | stop-using | update-helper | remove <model> | transcribe <model> [--idle-s N] [--piece-s N] <recording.wav>..."], "about": "the local speech engine (built only with the local-asr feature)"}));
        c.push(json!({"name": "engine-window", "args": ["[--demo NAME] [--appearance light|dark] [--shot FILE.bmp] [--dump]"], "about": "the local speech engine's window (the pill menu's Speech on this computer…) in a process of its own; --demo draws a named screen reading and writing nothing, --shot writes its image, --dump prints every control and what Windows' accessibility interface says of it (built only with the local-asr feature)"}));
    }
    v
}

fn usage() -> i32 {
    eprintln!("usage: dictation [run|spec|version|status|transcribe <wav> [--raw]|refresh|gpt-dictate login [--browser|--device]|signin start|signin finish [--expect-email <a>] [--wait-seconds <n>]|deliver <file>|custom spelling lint|apply|export|check|write [--file F]|display-name [get|set NAME|reset|check NAME]|press-copilot|rehook|action toggle|start|stop|cancel]");
    64
}

fn print(v: serde_json::Value) {
    println!("{v}");
}

/// The lists, merged from the built-in ones and the PC's files (dictation-core layers) and parsed, kept
/// between dictations and built again only when config.toml or a file changes (path, size or modification
/// time; dictation_core::kept, 2026-11-29). A broken edit keeps the last good list and is logged once with its
/// file:line:column (2026-12-01; before, a broken file meant none). Their compiled matchers are kept only
/// while used and COMPILED_IDLE after (2026-12-02, below).
static KEPT_CUSTOM_SPELLING: std::sync::Mutex<dictation_core::kept::Kept<Vec<custom_spelling::Term>>> = std::sync::Mutex::new(dictation_core::kept::Kept::new());
static KEPT_KEYTERMS: std::sync::Mutex<dictation_core::kept::Kept<Vec<dictation_core::keyterms::Keyterm>>> = std::sync::Mutex::new(dictation_core::kept::Kept::new());
/// The compiled matchers, only while a dictation uses them and COMPILED_IDLE after (memory first, 2026-12-02: kept
/// for the resident's life, 650 KB with 300 spellings and 90 keyterms; compiling again costs a few milliseconds).
static COMPILED_CUSTOM_SPELLING: dictation_core::kept::Compiled<Vec<custom_spelling::Term>, custom_spelling::CustomSpelling> =
    dictation_core::idle_drop::IdleDrop::new(dictation_core::kept::COMPILED_IDLE);
static COMPILED_KEYTERMS: dictation_core::kept::Compiled<Vec<dictation_core::keyterms::Keyterm>, dictation_core::keyterms::Keyterms> =
    dictation_core::idle_drop::IdleDrop::new(dictation_core::kept::COMPILED_IDLE);

/// The parsed custom spelling (built-in terms with the PC's file over them), kept until a file changes.
fn kept_custom_spelling_terms(cfg: &Config) -> std::sync::Arc<Vec<custom_spelling::Term>> {
    let r = cfg.resolved(dictation_core::layers::Kind::CustomSpelling);
    let (v, e) = dictation_core::layers::kept_load(&KEPT_CUSTOM_SPELLING, &r, &cfg.settings_dir, &|l| logf!("[custom-spelling] {l}"), || {
        dictation_core::layers::custom_spelling(&r).map(|(t, m)| {
            for w in &m.warnings {
                logf!("[custom-spelling] {w}");
            }
            t
        })
    });
    if let Some(p) = e {
        logf!("[custom-spelling] {p}; keeping the last good list");
    }
    v.unwrap_or_default()
}

fn kept_custom_spelling(cfg: &Config) -> std::sync::Arc<custom_spelling::CustomSpelling> {
    let terms = kept_custom_spelling_terms(cfg);
    if terms.is_empty() {
        return Default::default();
    }
    dictation_core::kept::compiled(&COMPILED_CUSTOM_SPELLING, &terms, |t| custom_spelling::CustomSpelling::compile(t))
}

/// The parsed keyterms (built-in list, then the PC's files), kept until a file changes.
fn kept_keyterm_list(cfg: &Config) -> std::sync::Arc<Vec<dictation_core::keyterms::Keyterm>> {
    let r = cfg.resolved(dictation_core::layers::Kind::Keyterms);
    let (v, e) = dictation_core::layers::kept_load(&KEPT_KEYTERMS, &r, &cfg.settings_dir, &|l| logf!("[keyterms] {l}"), || {
        dictation_core::layers::keyterms(&r).map(|(list, w)| {
            for w in &w {
                logf!("[keyterms] {w}");
            }
            list
        })
    });
    if let Some(e) = e {
        logf!("[keyterms] {}; keeping the last good list", e.join("; "));
    }
    v.unwrap_or_default()
}

fn kept_keyterms(cfg: &Config) -> Option<std::sync::Arc<dictation_core::keyterms::Keyterms>> {
    let list = kept_keyterm_list(cfg);
    (!list.is_empty()).then(|| dictation_core::kept::compiled(&COMPILED_KEYTERMS, &list, |l| dictation_core::keyterms::Keyterms::compile(l)))
}

/// What every transcript goes through before it is typed: custom spelling's exact pairs, then
/// keyterms' clear-winner correction (the Mac's raw path), before the polish style (styles.rs).
/// Returns the text and the two replacement counts.
pub fn finish_transcript(cfg: &Config, text: &str) -> (String, usize, usize) {
    let spelling = kept_custom_spelling(cfg);
    let (text, spelled) = spelling.apply(text);
    let Some(k) = kept_keyterms(cfg) else {
        return (text, spelled, 0);
    };
    let c = k.correct(&text, Default::default());
    let n = c.replaced.len();
    (c.text, spelled, n)
}

/// `dictation config path|folder|check|effective|init|adopt` (dictation-core cli::config) over this PC's
/// settings folder (the state folder unless one is chosen); config.toml there also holds the settings (config.rs).
fn config_cli(cfg: &Config, args: &[String]) -> i32 {
    settings_cli(cfg, args, false)
}

fn settings_cli(cfg: &Config, args: &[String], add: bool) -> i32 {
    settings_cli_with(cfg, args, add.then_some(false))
}

/// The settings CLI's host; `run`: None config, Some(false) add, Some(true) commit.
fn settings_cli_with(cfg: &Config, args: &[String], run: Option<bool>) -> i32 {
    use dictation_core::layers::Kind;
    use std::io::Write;
    let kinds = [Kind::CustomSpelling, Kind::Keyterms, Kind::Polish];
    let resolve = |k: Kind| cfg.resolved(k);
    let host = dictation_core::cli::ConfigHost {
        dir: cfg.settings_dir.clone(),
        source: cfg.settings_source,
        state: cfg.state_dir.clone(),
        home: Config::home_or(&cfg.state_dir),
        computer: Config::computer(),
        state_files: &[dictation_core::folders::ADOPT_RECORD],
        kinds: &kinds,
        resolve: &resolve,
        typed: &|_, _| None,
        config: Ok(cfg.problems.clone()),
        folder: cfg.folder.clone(),
        now: dictation_core::time::rfc3339_utc(dictation_core::time::Clock::now_unix_ms(&dictation_core::time::SystemClock)),
    };
    let out = if run == Some(true) {
        dictation_core::cli::commit_command(args, &host)
    } else if run == Some(false) {
        let mut stdin = || {
            use std::io::Read;
            let mut b = Vec::new();
            std::io::stdin().read_to_end(&mut b).map(|_| b)
        };
        dictation_core::cli::add_command(args, &host, &mut stdin)
    } else {
        dictation_core::cli::config(args, &host)
    };
    let _ = std::io::stdout().write_all(&out.stdout);
    let _ = std::io::stderr().write_all(&out.stderr);
    out.code
}

fn real_main() -> i32 {
    #[cfg(windows)]
    resident::attach_parent_console();
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // `--config-dir DIR`: the settings folder for this run (before anything reads the settings).
    if let Some(d) = dictation_core::cli::take_config_dir(&mut args) {
        std::env::set_var(dictation_core::folders::ENV, d);
    }
    let cmd = args.first().map(String::as_str).unwrap_or("run");
    match cmd {
        "spec" => {
            print(spec());
            return 0;
        }
        "version" | "--version" => {
            println!("{VERSION}");
            return 0;
        }
        #[cfg(windows)]
        "pick-folder" => return folder_pick::run_helper(),
        #[cfg(windows)]
        "--probe-pill-click-routes" => return resident::probe_pill_click_routes(),
        _ => {}
    }
    let cfg = match Config::load() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return 64;
        }
    };
    log::init(cfg.log_path());
    match cmd {
        // The key-term panel's helper (item 571): the settings folder's keyterms, drawn by dictation-win.
        #[cfg(windows)]
        "--keyterms-panel" => {
            let s = dictation_core::keyterm_panel::Session::new(cfg.resolved(dictation_core::layers::Kind::Keyterms), Box::new(|_: &str| 0));
            dictation_win::keyterm_panel::run_helper(s)
        }
        "run" => {
            #[cfg(windows)]
            {
                folder_pick::wait_for_previous();
                resident::run(cfg)
            }
            #[cfg(not(windows))]
            {
                eprintln!("run needs Windows");
                70
            }
        }
        #[cfg(all(windows, feature = "local-asr"))]
        "local-engine" => local_engine::cli(&cfg, &args[1..]),
        #[cfg(all(windows, feature = "local-asr"))]
        "engine-window" => local_engine::window(&cfg, &args[1..]),
        "status" => {
            let t = with_chatgpt(&cfg, |g| g.token_status());
            let d = kept_custom_spelling(&cfg);
            #[cfg(windows)]
            let running = resident::resident_running();
            #[cfg(not(windows))]
            let running = false;
            print(json!({
                "version": VERSION, "resident_running": running,
                "signed_in": t.present, "access_expires_unix": t.expires_unix, "last_refresh": t.last_refresh,
                "queue_dir": cfg.queue_dir, "queue_dir_exists": cfg.queue_dir.is_dir(),
                "custom_spelling_terms": d.len(), "keyterms": kept_keyterms(&cfg).map_or(0, |k| k.len()), "hotkey": cfg.settings.hotkey, "receiver": cfg.settings.receiver,
                "state_dir": cfg.state_dir, "settings_dir": cfg.settings_dir, "settings_source": cfg.settings_source,
                "proxy": cfg.endpoints.proxy.status()
            }));
            0
        }
        "transcribe" => {
            let Some(path) = args.get(1) else { return usage() };
            let raw = args.iter().any(|a| a == "--raw");
            match transcribe_wav(&cfg, std::path::Path::new(path)) {
                Ok(text) => {
                    let (text, replaced, keyterms) = if raw { (text, 0, 0) } else { finish_transcript(&cfg, &text) };
                    print(json!({"text": text, "replaced": replaced, "keyterms_replaced": keyterms, "engine": "chatgpt"}));
                    0
                }
                Err(e) => {
                    eprintln!("{}", e.message);
                    exit_code(e.kind)
                }
            }
        }
        "refresh" => {
            match with_chatgpt(&cfg, |g| g.token(true)) {
                Ok(t) => {
                    print(json!({"ok": true, "expires_unix": chatgpt::jwt_expiry(&t)}));
                    0
                }
                Err(e) => {
                    eprintln!("{}", e.message);
                    exit_code(e.kind)
                }
            }
        }
        "signin" => {
            let flag = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
            let result = match args.get(1).map(String::as_str) {
                Some("start") => with_chatgpt(&cfg, |g| g.signin_start()),
                Some("finish") => {
                    let wait = match flag("--wait-seconds").map(|w| w.parse::<u64>()) {
                        None => 600,
                        Some(Ok(w)) => w.min(chatgpt::signin::CODE_LIFETIME_S as u64),
                        Some(Err(_)) => return usage(),
                    };
                    let expect = flag("--expect-email");
                    with_chatgpt(&cfg, |g| g.signin_finish(expect.as_deref(), std::time::Duration::from_secs(wait)))
                }
                _ => return usage(),
            };
            signin_report(result)
        }
        "gpt-dictate" if args.get(1).map(String::as_str) == Some("login") => gpt_dictate_login(&cfg, &args[2..]),
        "custom-spelling" => custom_spelling_cli(&cfg, &args[1..]),
        "keyterms" => keyterms_cli(&cfg, &args[1..]),
        "polish" => polish_cli(&cfg, &args[1..]),
        "config" => config_cli(&cfg, &args[1..]),
        "add" => settings_cli(&cfg, &args[1..], true),
        "commit" => settings_cli_with(&cfg, &args[1..], Some(true)),
        "deliver" => {
            let Some(path) = args.get(1) else { return usage() };
            let Ok(bytes) = std::fs::read(path) else { return usage() };
            #[cfg(windows)]
            return match dictation_win::deliver::paste_now(&dictation_core::queue::decode_queue_text(&bytes), cfg.settings.paste_settle_ms) {
                Ok(p) => {
                    print(json!({"ok": true, "chord": p.chord, "clipboard_restored": p.restored}));
                    0
                }
                Err(e) => {
                    eprintln!("{e}");
                    70
                }
            };
            #[cfg(not(windows))]
            {
                let _ = bytes;
                70
            }
        }
        "display-name" => {
            let out = dictation_core::display_name::cli(&args[1..], &cfg.settings_dir);
            use std::io::Write;
            let _ = std::io::stdout().write_all(&out.stdout);
            let _ = std::io::stderr().write_all(&out.stderr);
            #[cfg(windows)]
            if out.code == 0 && matches!(args.get(1).map(String::as_str), Some("set" | "reset")) {
                resident::notify_name_changed();
            }
            out.code
        }
        "action" => {
            let Some(a) = args.get(1).and_then(|n| dictation_core::actions::Action::parse(n)) else {
                eprintln!("usage: dictation action toggle|start|stop|cancel");
                return 64;
            };
            #[cfg(windows)]
            return if resident::request_action(a, cfg.test.tagged_triggers) {
                print(json!({"ok": true, "action": a.name()}));
                0
            } else {
                eprintln!("no {} resident runs in this Windows session", name::current(&cfg));
                1
            };
            #[cfg(not(windows))]
            {
                let _ = a;
                70
            }
        }
        "rehook" => {
            #[cfg(windows)]
            return if resident::request_rehook() {
                print(json!({"ok": true}));
                0
            } else {
                eprintln!("no {} resident runs in this Windows session", name::current(&cfg));
                1
            };
            #[cfg(not(windows))]
            70
        }
        "press-copilot" => {
            #[cfg(windows)]
            {
                dictation_win::keys::press_copilot();
                0
            }
            #[cfg(not(windows))]
            70
        }
        _ => usage(),
    }
}

/// Print a sign-in's JSON answer, or its message (and JSON, when pending); the exit code.
fn signin_report(result: Result<serde_json::Value, chatgpt::signin::Failure>) -> i32 {
    match result {
        Ok(v) => {
            print(v);
            0
        }
        Err(f) => {
            if let Some(j) = f.json {
                print(j);
            }
            eprintln!("{}", f.message);
            match f.next {
                Next::TryAgain => 1,
                Next::StartAgain => 2,
            }
        }
    }
}

/// `dictation gpt-dictate login [--browser | --device] [--expect-email A] [--wait-seconds N]`: the
/// browser sign-in (loopback with PKCE) by default, `--browser` its synonym; `--device` the
/// device code, for a PC the person is not sitting at (`fleet.ts` uses `signin start|finish`).
fn gpt_dictate_login(cfg: &Config, args: &[String]) -> i32 {
    let flag = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let device = args.iter().any(|a| a == "--device");
    if device && args.iter().any(|a| a == "--browser") {
        return usage();
    }
    let max = chatgpt::signin::CODE_LIFETIME_S as u64;
    let wait = match flag("--wait-seconds").map(|w| w.parse::<u64>()) {
        None => if device { 600 } else { 300 },
        Some(Ok(w)) => w.min(max),
        Some(Err(_)) => return usage(),
    };
    let wait = std::time::Duration::from_secs(wait);
    let expect = flag("--expect-email");
    if device {
        return with_chatgpt(cfg, |g| match g.signin_start() {
            Ok(s) => {
                eprintln!("Open {} on any phone or computer, sign in to ChatGPT and enter the code {}", s["verification_url"].as_str().unwrap_or(""), s["user_code"].as_str().unwrap_or(""));
                signin_report(g.signin_finish(expect.as_deref(), wait))
            }
            Err(f) => signin_report(Err(f)),
        });
    }
    #[cfg(windows)]
    let (loopback, open, entropy) = (dictation_win::browser::ExclusiveLoopback, dictation_win::browser::ShellOpen, dictation_win::browser::SystemRandom);
    #[cfg(not(windows))]
    let (loopback, open, entropy) = (chatgpt::browser::StdLoopback, NoBrowser, chatgpt::browser::DevUrandom);
    let ports = chatgpt::browser::BrowserPorts { loopback: &loopback, open: &open, entropy: &entropy };
    let show = |url: &str| eprintln!("Sign in to ChatGPT in the browser that opens. If none does, open this page yourself:\n{url}");
    dictation_core::chatgpt::browser::set_app_name(&name::current(cfg));
    signin_report(with_chatgpt(cfg, |g| g.signin_browser(&ports, expect.as_deref(), wait, &show)))
}

#[cfg(not(windows))]
struct NoBrowser;
#[cfg(not(windows))]
impl chatgpt::browser::OpenUrl for NoBrowser {
    fn open(&self, _: &str) -> Result<(), String> {
        Err("the host build opens no browser".into())
    }
}

/// `dictation custom-spelling <verb> [--file F]`: the verbs run in dictation-core (cli::custom spelling),
/// the code the Mac's bridge runs for the same command, so the Snippets app and the Mac's
/// own test suite get the same bytes from either binary. Exit 0 ok, 2 invalid or refused,
/// 64 usage.
fn custom_spelling_cli(cfg: &Config, args: &[String]) -> i32 {
    use std::io::{Read, Write};
    let usage = || {
        eprintln!("usage: dictation custom-spelling {} [--file F]", dictation_core::cli::VERBS.join("|"));
        64
    };
    let mut path = cfg.custom_spelling_path();
    let mut verb = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--file" if i + 1 < args.len() => {
                path = std::path::PathBuf::from(&args[i + 1]);
                i += 1;
            }
            v if verb.is_none() && dictation_core::cli::VERBS.contains(&v) => verb = Some(v.to_string()),
            _ => return usage(),
        }
        i += 1;
    }
    let Some(verb) = verb else { return usage() };
    // apply, check and write read their input from stdin. Measured on a Windows PC (2026-11-26):
    // cmd.exe's redirection never reaches this GUI-subsystem program, which then sat on the
    // console forever; PowerShell pipes, Start-Process -RedirectStandardInput and programs
    // that spawn it with pipes (the Snippets app's server, deploy/fleet.ts) work. So a
    // console on stdin is refused at once instead of waited on.
    if verb != "lint" && verb != "export" && std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        eprintln!("dictation custom-spelling {verb} reads its input from a pipe or file, and stdin is a console: pipe it in (PowerShell: Get-Content -Raw -Encoding UTF8 FILE | dictation custom-spelling {verb} ...); cmd.exe redirection does not reach this program on Windows");
        return 64;
    }
    let out = dictation_core::cli::custom_spelling(&verb, &path, &mut || {
        let mut b = Vec::new();
        std::io::stdin().read_to_end(&mut b).map(|_| b)
    });
    let _ = std::io::stdout().write_all(&out.stdout);
    let _ = std::io::stderr().write_all(&out.stderr);
    out.code
}

/// `dictation keyterms <verb> ...`: dictation-core's keyterms CLI (the Mac's code), over the PC's
/// keyterms.toml unless `--file` names others; editing verbs change it unless `--target` does.
/// The PC's own polish.toml is read merged over the built-in styles (as a dictation uses it); a
/// file named with `--file` is read alone.
fn polish_settings(cfg: &Config, file: &std::path::Path) -> Result<dictation_core::polish::Settings, Vec<String>> {
    if file == cfg.polish_path() {
        return match dictation_core::layers::polish(&cfg.resolved(dictation_core::layers::Kind::Polish)) {
            Ok(Some((s, _))) => Ok(s),
            Ok(None) => Err(vec!["no polish: the built-in styles are off ([builtin] polish = false) and there is no polish.toml".into()]),
            Err(p) => Err(vec![p.to_string()]),
        };
    }
    dictation_core::polish::load(file)
}

/// `dictation polish lint|styles [--file F]`: polish.toml's problems (exit 1), or the styles.
fn polish_cli(cfg: &Config, args: &[String]) -> i32 {
    let file = args.iter().position(|a| a == "--file").and_then(|i| args.get(i + 1)).map(std::path::PathBuf::from).unwrap_or_else(|| cfg.polish_path());
    match args.first().map(String::as_str) {
        Some("lint") => match polish_settings(cfg, &file) {
            Ok(s) => {
                println!("ok: {} styles and Raw, {} models", s.templates.len(), s.models.len());
                0
            }
            Err(e) => {
                for p in e {
                    eprintln!("{p}");
                }
                1
            }
        },
        Some("models") => match polish_settings(cfg, &file) {
            Ok(s) => {
                styles::refresh_models(cfg, args.iter().any(|a| a == "--refresh"));
                let path = cfg.polish_models_path();
                let cache = dictation_core::polish_models::Cache::load(&path);
                let fetched = cache.as_ref().filter(|c| c.fetched_at > 0).map(|c| dictation_core::time::rfc3339_utc(c.fetched_at * 1000));
                let picker = with_chatgpt(cfg, |g| g.model_picker(&path));
                print(json!({"list_fetched": fetched, "listed": cache.map(|c| c.models.len()).unwrap_or(0), "models": dictation_core::polish_models::table(&s, &picker)}));
                0
            }
            Err(e) => {
                for p in e {
                    eprintln!("{p}");
                }
                1
            }
        },
        Some("styles") => match styles::current(cfg) {
            Some((_, st, m)) => {
                let list: Vec<_> = st.list().iter().map(|s| json!({"digit": s.digit, "id": s.id, "name": s.name})).collect();
                print(json!({"group": dictation_core::polish_styles::GROUP, "styles": list, "current": st.current().id, "model": m.id}));
                0
            }
            None => {
                eprintln!("no usable polish.toml at {}", file.display());
                1
            }
        },
        _ => usage(),
    }
}

fn keyterms_cli(cfg: &Config, args: &[String]) -> i32 {
    use std::io::{Read, Write};
    let a = args.to_vec();
    // write reads stdin; a console there is refused at once (see custom_spelling_cli).
    if a.first().is_some_and(|v| v == "write" || v == "correct" || v == "candidates") && std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        eprintln!("dictation keyterms {} reads its input from a pipe or file, and stdin is a console", a[0]);
        return 64;
    }
    // Without --file the chain is read as the app reads it (dictation-core layers::keyterm_lists).
    let chain = cfg.resolved(dictation_core::layers::Kind::Keyterms);
    let out = dictation_core::cli::keyterms(&a, Some(&chain), &mut || {
        let mut b = Vec::new();
        std::io::stdin().read_to_end(&mut b).map(|_| b)
    });
    let _ = std::io::stdout().write_all(&out.stdout);
    let _ = std::io::stderr().write_all(&out.stderr);
    out.code
}

#[cfg(not(windows))]
struct NoHttp;
#[cfg(not(windows))]
impl chatgpt::Http for NoHttp {
    fn post(&self, _: &str, _: &[(&str, String)], _: chatgpt::Body, _: u64) -> Result<(u16, Vec<u8>), String> {
        Err("HTTP is implemented on Windows only".into())
    }
}

fn main() {
    // Linux has its own commands (the Python client's flags, kept for the XFCE seat).
    #[cfg(target_os = "linux")]
    std::process::exit(linux::main(std::env::args().skip(1).collect()));
    #[cfg(not(target_os = "linux"))]
    std::process::exit(real_main());
}

#[cfg(test)]
mod tests {
    #[test]
    fn spec_advertises_the_test_hook_validate_live_detects() {
        // validate-live.ps1 starts a scratch resident only when the installed binary's spec has these.
        let t = &super::spec()["test_env"];
        assert!(t["DICTATION_TEST_TAGGED_TRIGGERS"].as_str().unwrap().contains("scratch"));
        assert!(t["DICTATION_TEST_INPUT_WAV"].as_str().unwrap().contains("DICTATION_TEST_TAGGED_TRIGGERS=1 only"));
    }

    #[test]
    fn spec_lists_every_command_the_dispatcher_knows() {
        let names: Vec<String> = super::spec()["commands"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap().to_string()).collect();
        for n in ["run", "spec", "version", "status", "transcribe", "refresh", "gpt-dictate login", "signin start", "signin finish", "deliver", "custom-spelling lint", "custom-spelling apply", "custom-spelling export|check|write", "keyterms lint|list", "keyterms candidates|correct", "press-copilot", "rehook", "action", "display-name"] {
            assert!(names.contains(&n.to_string()), "{n}");
        }
    }

    /// `spec` is the machine-readable SSoT agents read (CLI-first rule), so a verb the
    /// dispatcher takes and `spec` omits is drift: `keyterms` was missing until 2026-11-29.
    /// Every top-level word `real_main` matches must start some `spec` command's name.
    #[test]
    fn the_spec_and_version_are_named_from_brand_toml_never_a_typed_old_name() {
        // 6.8.0's Mac binary printed "inkwire 6.8.0" after the switch (seen in a deploy, 2026-12-01).
        assert_eq!(super::spec()["name"], format!("{} (Windows)", dictation_core::brand::identity::NAME));
        assert!(!super::spec().to_string().to_lowercase().contains("inkwire (windows)"));
    }

    #[test]
    fn no_dispatcher_verb_is_missing_from_spec() {
        let names: Vec<String> = super::spec()["commands"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap().to_string()).collect();
        let src = include_str!("main.rs");
        let body = &src[src.find("fn real_main()").unwrap()..];
        let mut verbs = Vec::new();
        let mut feature_gated = false;
        for line in body.lines() {
            let l = line.trim_start();
            // An arm behind a Cargo feature is in the spec only when that feature is built.
            let gated = std::mem::replace(&mut feature_gated, l.starts_with("#[cfg(") && l.contains("feature ="));
            if gated || line.len() - l.len() != 8 || !l.starts_with('"') || !l.contains("=>") {
                continue;
            }
            for lit in l.split("=>").next().unwrap().split('|') {
                let w = lit.trim().split(' ').next().unwrap().trim_matches('"');
                if !w.is_empty() && !w.starts_with('-') && !w.starts_with("if") {
                    verbs.push(w.to_string());
                }
            }
        }
        assert!(verbs.len() >= 12, "found {verbs:?}");
        for v in verbs {
            assert!(names.iter().any(|n| n.split(' ').next() == Some(v.as_str())), "`{v}` is dispatched but not in spec");
        }
    }

    fn cfg_in(dir: &std::path::Path) -> crate::config::Config {
        crate::config::Config {
            settings: Default::default(),
            hotkey: dictation_win::hotkey::parse_hotkey("copilot").unwrap(),
            state_dir: dir.to_path_buf(),
            settings_dir: dir.to_path_buf(),
            settings_source: dictation_core::folders::Source::Default,
            queue_dir: dir.join("queue"),
            endpoints: Default::default(),
            folder: Default::default(),
            problems: Vec::new(),
            test: Default::default(),
        }
    }

    /// Records what a transcription sends, and answers {"text":"ok"}.
    struct Seen(std::cell::RefCell<Vec<Vec<u8>>>);
    impl dictation_core::chatgpt::Http for Seen {
        fn post(&self, _: &str, _: &[(&str, String)], body: dictation_core::chatgpt::Body, _: u64) -> Result<(u16, Vec<u8>), String> {
            let bytes = match body {
                dictation_core::chatgpt::Body::Bytes(b) => b.to_vec(),
                dictation_core::chatgpt::Body::Stream { header, file, trailer } => [header, &std::fs::read(file).unwrap(), trailer].concat(),
            };
            self.0.borrow_mut().push(bytes);
            Ok((200, br#"{"text":"ok"}"#.to_vec()))
        }
    }

    fn speech_wav(path: &std::path::Path, ms: usize) {
        tone_wav(path, ms, 9000.0)
    }

    fn tone_wav(path: &std::path::Path, ms: usize, amplitude: f64) {
        let pcm: Vec<i16> = (0..ms * 16).map(|i| ((i as f64 * 0.09).sin() * amplitude) as i16).collect();
        let mut v = dictation_core::audio::wav_header((pcm.len() * 2) as u32).to_vec();
        pcm.iter().for_each(|s| v.extend_from_slice(&s.to_le_bytes()));
        std::fs::write(path, v).unwrap();
    }

    fn signed_in(dir: &std::path::Path) {
        std::fs::create_dir_all(dir.join("chatgpt")).unwrap();
        // An access token that expires in 2100: no refresh is attempted.
        std::fs::write(dir.join("chatgpt/auth.json"), r#"{"tokens":{"access_token":"eyJhbGciOiJub25lIn0.eyJleHAiOjQxMDI0NDQ4MDB9.sig","refresh_token":"r"}}"#).unwrap();
    }

    /// A recording under the silence gate makes no request at all, and the pill's words tell a quiet microphone from a
    /// silent one (dictation-core decides both).
    #[test]
    fn a_quiet_recording_is_not_sent_and_says_what_helps() {
        let dir = std::env::temp_dir().join(format!("inkwire-quiet-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        signed_in(&dir);
        let cfg = cfg_in(&dir);
        std::fs::create_dir_all(cfg.recordings_dir()).unwrap();
        let wav = cfg.recordings_dir().join("dictation-1.wav");
        for (amplitude, pill) in [(100.0, "Microphone very quiet: move closer or raise its input volume"), (0.0, "Nothing heard")] {
            tone_wav(&wav, 2_000, amplitude);
            let http = Seen(Default::default());
            let e = super::transcribe_wav_with(&cfg, &wav, &http).unwrap_err();
            assert!(http.0.borrow().is_empty(), "nothing is sent");
            assert_eq!(super::exit_code(e.kind), 3);
            assert_eq!(dictation_core::dictation::Failure::Transcription(e).text(), pill);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The upload is Ogg Opus by default (encoded now when the recorder left no copy), the
    /// WAV with `upload = "wav"`, and the WAV again when the Opus encode fails; the Opus copy
    /// never outlives the attempt, and the WAV is never touched.
    #[test]
    fn the_upload_is_ogg_opus_unless_told_otherwise() {
        let dir = std::env::temp_dir().join(format!("inkwire-upload-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        signed_in(&dir);
        let mut cfg = cfg_in(&dir);
        std::fs::create_dir_all(cfg.recordings_dir()).unwrap();
        let wav = cfg.recordings_dir().join("dictation-1.wav");
        speech_wav(&wav, 4_000);
        let wav_len = std::fs::metadata(&wav).unwrap().len() as usize;
        let sent = |cfg: &crate::config::Config| {
            let http = Seen(Default::default());
            assert_eq!(super::transcribe_wav_with(cfg, &wav, &http).unwrap(), "ok");
            assert!(!super::opus_path(&wav).exists(), "the Opus copy is removed after the attempt");
            assert_eq!(std::fs::metadata(&wav).unwrap().len() as usize, wav_len, "the WAV is kept as it was");
            let raw = http.0.borrow()[0].clone();
            (String::from_utf8_lossy(&raw).into_owned(), raw.len())
        };
        let (body, len) = sent(&cfg);
        assert!(body.contains("filename=\"audio.ogg\"\r\nContent-Type: audio/ogg\r\n\r\nOggS"), "default: Ogg Opus");
        assert!(len * 6 < wav_len, "{len} bytes sent for a {wav_len}-byte WAV");
        // A copy the recorder already wrote is sent as it is.
        std::fs::write(super::opus_path(&wav), b"OggS-from-the-recorder").unwrap();
        assert!(sent(&cfg).0.contains("audio/ogg\r\n\r\nOggS-from-the-recorder"));
        cfg.settings.upload = crate::config::Upload::Wav;
        assert!(sent(&cfg).0.contains("filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\nRIFF"));
        // 44.1 kHz cannot be encoded as it is: the WAV goes instead, nothing is lost.
        cfg.settings.upload = crate::config::Upload::Opus;
        let mut odd = std::fs::read(&wav).unwrap();
        odd[24..28].copy_from_slice(&44_100u32.to_le_bytes());
        std::fs::write(&wav, &odd).unwrap();
        assert!(sent(&cfg).0.contains("audio/wav\r\n\r\nRIFF"));
        // A WAV the person names elsewhere: an .ogg beside it is theirs, never sent or removed;
        // the copy is made in the recordings folder and removed after.
        let theirs = dir.join("talk.wav");
        speech_wav(&theirs, 2_000);
        std::fs::write(dir.join("talk.ogg"), b"someone else's file").unwrap();
        let http = Seen(Default::default());
        assert_eq!(super::transcribe_wav_with(&cfg, &theirs, &http).unwrap(), "ok");
        assert!(String::from_utf8_lossy(&http.0.borrow()[0]).contains("audio/ogg\r\n\r\nOggS"), "a fresh copy, not their file");
        assert_eq!(std::fs::read(dir.join("talk.ogg")).unwrap(), b"someone else's file");
        assert!(std::fs::read_dir(cfg.recordings_dir()).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().starts_with("upload-")), "no copy left behind");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The chain every Windows transcript takes before it is typed is the Mac's raw path:
    /// custom spelling's exact pairs first, then keyterms' clear-winner correction on the
    /// corrected text. Proven by a pair where only that order gives the keyterm.
    #[test]
    fn finish_transcript_applies_custom_spelling_then_keyterms() {
        let dir = std::env::temp_dir().join(format!("inkwire-finish-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = cfg_in(&dir);
        let said = "We ship with semantic rel ease today.";
        assert_eq!(super::finish_transcript(&cfg, said), (said.to_string(), 0, 0), "no files: the text unchanged");
        std::fs::write(cfg.custom_spelling_path(), "schema = 1\n[[term]]\nreplace = \"semantic release\"\nheard = [\"semantic rel ease\"]\n").unwrap();
        std::fs::write(cfg.keyterms_path(), "schema = 1\n[[keyterm]]\nterm = \"semantic-release\"\n").unwrap();
        assert_eq!(super::finish_transcript(&cfg, said), ("We ship with semantic-release today.".to_string(), 1, 1));
        // A broken edit keeps the last good list (logged once with its file:line:column), for
        // keyterms and custom spelling alike (2026-12-01; before, a broken file meant none).
        let bump = |p: std::path::PathBuf, s: u64| std::fs::File::options().write(true).open(p).unwrap().set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(s)).unwrap();
        std::fs::write(cfg.keyterms_path(), "schema = 1\n[[keyterm]]\nterm = \"\"\n").unwrap();
        bump(cfg.keyterms_path(), 2);
        assert_eq!(super::finish_transcript(&cfg, said), ("We ship with semantic-release today.".to_string(), 1, 1));
        std::fs::write(cfg.custom_spelling_path(), "not toml [").unwrap();
        bump(cfg.custom_spelling_path(), 3);
        assert_eq!(super::finish_transcript(&cfg, said), ("We ship with semantic-release today.".to_string(), 1, 1));
        // The built-in spellings apply under the PC's own (GitHub is one).
        assert_eq!(super::finish_transcript(&cfg, "on git hub").0, "on GitHub");
        // The parsed lists are kept between dictations and built again when a file changes: an
        // edit of the same size is seen through its modification time.
        std::fs::write(cfg.custom_spelling_path(), "schema = 1\n[[term]]\nreplace = \"Zebras Crossings\"\nheard = [\"semantic rel ease\"]\n").unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        std::fs::File::options().write(true).open(cfg.custom_spelling_path()).unwrap().set_modified(later).unwrap();
        assert_eq!(super::finish_transcript(&cfg, said).0, "We ship with Zebras Crossings today.");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
