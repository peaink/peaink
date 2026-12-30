//! Inkwire for Linux: an XFCE/X11 seat first (it replaced the Python client,
//! `inkwire/linux-client/` until 2026-11-29, command for command), the GNOME Wayland laptop next
//! (the GNOME build's design).
//!
//! The Python client's commands keep their flags, because the XFCE shortcut (Win+V runs
//! `~/.local/bin/<seat>`), the autostart entry (`--pill`) and `install.sh` call them. `<seat>` is the
//! seat's command name, config.toml's `[seat] name` (paths.rs `Seat`; default `dictation`):
//!
//!   <seat>                 toggle recording in the running pill; starts the pill if needed
//!   <seat> --pill          run the pill (login autostart); --headless without X (tests);
//!                          --gnome [--portal-keys] for GNOME on Wayland (the plan's daemon)
//!   <seat> --quit | --status | --version | --selftest
//!   <seat> --watch-keys [--timeout S] [--all-devices] | --learn
//!   <seat> --retry | --reprocess T | --file X.wav [--raw]
//!
//! and the shared Inkwire commands: `spec`, `transcribe <wav> [--raw]`, `gpt-dictate login
//! [--browser | --device]`, `gpt-dictate status | logout`, `signin start|finish`, `custom-spelling …`, `keyterms …`,
//! `display-name [get | set NAME | reset | check NAME]`.
//! Exit codes: 0 ok · 1 not running, busy, network or server · 2 sign-in needed or a refused
//! server · 3 nothing heard · 64 usage · 70 internal.

pub mod control;
pub mod engine;
#[cfg(feature = "local-asr")]
pub mod local_engine;
pub mod paths;
pub mod resident;
pub mod speech;
pub mod words;

use dictation_linux::evdev::{key_name, Hotplug, KeyReader};
use dictation_linux::taps::{self, Keys, Taps};
use paths::{log, Client, Paths};
use serde_json::json;
use std::time::{Duration, Instant};

/// The help, `{cmd}` replaced by the seat's command name ([`paths::seat_name`]).
const HELP: &str = concat!("{cmd}: voice input through the speech endpoint (", dictation_core::brand_display_name!(), " for Linux)

  {cmd}                 toggle recording in the running pill (Win+V);
                             starts the pill if it is not running
  {cmd} --pill          run the pill (what login autostart runs)
  {cmd} --quit          ask the running pill to exit
  {cmd} --status        state of the running pill
  {cmd} --version       client version and the server's api number
  {cmd} --selftest      run the double-tap self-test
  {cmd} --watch-keys    print key events and double taps from all keyboards
  {cmd} --learn         choose the keys: double tap the polished key, then the raw key
  {cmd} --retry         resend the last recording that failed
  {cmd} --reprocess T   re-run the last dictation with template T (or raw) and paste
  {cmd} --file X.wav [--raw]   transcribe a WAV file and paste (testing)
  {cmd} spec            every command as JSON
  {cmd} orca-speech url|key|serve [--port N] [--auth FILE]
                        the speech endpoint Orca's microphone uses (no display needed)
  {cmd} gpt-dictate login --device [--expect-email A] [--auth FILE]
                        sign in to ChatGPT with a code (no browser)
");

fn spec() -> serde_json::Value {
    #[allow(unused_mut)]
    let mut v = json!({
        "name": format!("{} (Linux)", dictation_core::brand::identity::NAME), "version": crate::VERSION,
        "commands": [
            {"name": "(none)", "about": "toggle recording in the running pill; starts it if needed"},
            {"name": "--pill", "args": ["[--headless | --gnome [--portal-keys]]"], "about": "the resident: keys, microphone, pill, control socket; --gnome: the Shell extension draws and pastes over com.vanjobber.dictation1 (and --portal-keys takes the hotkey from the GlobalShortcuts portal)"},
            {"name": "--quit", "about": "ask the running pill to exit"},
            {"name": "--status", "about": "JSON state of the running pill"},
            {"name": "--version", "about": "client version, the server's api and templates; exit 1 below api 2"},
            {"name": "--selftest", "about": "the double-tap vectors (exit 1 on a failure)"},
            {"name": "--watch-keys", "args": ["[--timeout S]", "[--all-devices]"], "about": "print key events and double taps"},
            {"name": "--learn", "about": "double tap the polished key, then the raw key; saved to client.toml"},
            {"name": "--retry", "about": "resend the last recording that failed"},
            {"name": "--reprocess", "args": ["<template|raw>"], "about": "re-run the last dictation and paste at the cursor"},
            {"name": "--file", "args": ["<X.wav>", "[--raw]"], "about": "send a WAV through the pipeline and paste (tests)"},
            {"name": "spec", "about": "this JSON"},
            {"name": "version", "about": "the version alone (the installer's folder name)"},
            {"name": "ctl", "args": ["<line>"], "about": "send one control line (below) to the running pill and print its answer"},
            {"name": "transcribe", "args": ["<audio.wav>", "[--raw]"], "about": "JSON {text, replaced, keyterms_replaced, engine}; --raw skips custom spelling and keyterms"},
            {"name": "gpt-dictate login", "args": ["[--browser | --device]", "[--expect-email A]", "[--wait-seconds N]"], "about": "sign this computer in to ChatGPT (engine = \"chatgpt\"): the browser by default, a code with --device (no browser: a headless server)"},
            {"name": "orca-speech url|key|serve", "args": ["[--port N]"], "about": "the OpenAI-compatible speech endpoint Orca's microphone uses, on 127.0.0.1 (dictation-core's, the Mac's): url and key print what to enter in Orca (the key made on first use, 0600); serve runs it in the foreground (POST /v1/audio/transcriptions, POST /v1/polish, GET /v1/info; only while gpt-dictate is live; log on stderr; exit 75 when it cannot listen). No display, keyboard, audio device or Secret Service needed"},
            {"name": "--auth FILE", "args": ["(before or after any command)"], "about": "the ChatGPT sign-in is FILE (0600) for this run: gpt-dictate login|status|logout, signin, transcribe and orca-speech serve read and write it, never the Secret Service"},
            {"name": "gpt-dictate status", "about": "JSON {signed_in, engine, account, expires, last_refresh, store}: whether this computer holds a ChatGPT sign-in, read from the store only (no request, no refresh); the account masked; exit 0 signed in, 2 not"},
            {"name": "gpt-dictate logout", "about": "remove this computer's ChatGPT sign-in from every place it may be kept (the Secret Service under each name, the 0600 file), under the store's lock; JSON {ok, from}; exit 0 also when there was none (the GNOME installer's --purge runs it)"},
            {"name": "signin start|finish", "about": "the device code in two steps (relayed sign-ins)"},
            {"name": "custom-spelling lint|apply|export|check|write", "args": ["[--file F]"], "about": "the shared custom spelling verbs, over custom-spelling.toml in ~/.config/dictation"},
            {"name": "keyterms …", "about": "the shared keyterms verbs, over the settings folder's keyterms as the app reads them (with --file, exactly those files)"},
            {"name": "config folder", "args": ["[show | set <dir> | reset]"], "about": "the app's settings-folder setting (~/.local/state/dictation/settings-folder; DICTATION_CONFIG_DIR wins over it): print the settings folder and who chose it, choose an existing folder (a git clone of your settings or a folder in a cloud drive), or go back to ~/.config/dictation. Takes effect at the next start; the pill menu's 设置文件夹… picks one and restarts the pill. Exit 2 refused, 64 usage"},
            {"name": "commit", "args": ["--source NAME", "[--no-push]", "[--retries N]"], "about": "the person's own edits in the settings folder's git clone (a hand edit; Snippets.app calls it after its own commit) as one edit(<kinds>) commit with an Edited-By trailer, refused while any customization does not load, then pushed with pull --rebase (uncommitted edits stashed and put back) and retries. Exit 0, 2 a customization does not load, 64 usage, 75 committed not pushed yet, 78 not a clone of its own or a rebase under way"},
            {"name": "--config-dir DIR", "args": ["(before any command)"], "about": "the settings folder for this one run, as DICTATION_CONFIG_DIR (a bot's clone; no running app needed)"},
            {"name": "add", "args": ["<snippet|spelling|keyterm|polish-style|hotkey>", "[entry flags | --entry JSON | --entry-file F|-]", "--source NAME", "[--host NAME|this]", "[--allow-override]", "[--dry-run]", "[--no-git]", "[--no-push]", "[--retries N]", "| <kind> --schema"], "about": "one entry, checked against the kind's schema and the app's own parser over every layer, refused when its key is already defined, written as <kind>.d/<ULID>-<source>.toml in the settings folder (hosts/<computer>.d/ with --host); in a git clone committed alone (trailer Added-By) and pushed, pulling with rebase and retrying with backoff. One JSON object on stdout. Exit 0 written (and pushed), 2 refused, 64 usage, 73 exists, 74 I/O, 75 committed but not pushed yet, 78 a rebase or merge under way"},
            {"name": "config show", "args": ["[--origin]", "[--json]", "[--kind custom_spelling|keyterms]"], "about": "every effective value of config.toml (with this computer's hosts/<computer>.toml and config.local.toml) and of each customization (the file, its drop-in folder <name>.d/, this computer's overlay, <name>.local.toml), and with --origin the file each came from (built-in for a default); --json adds the precedence chain"},
            {"name": "config state", "args": ["--dry-run | --apply | --revert"], "about": "the app's own files an older build left in the settings folder (adopt's record) moved to ~/.local/state/dictation, as the pill does at its start; --revert puts them back. JSON report; exit 2 when a name is in both folders with different contents"},
            {"name": "pick-folder", "args": ["[START]"], "about": "the folder picker the pill menu runs in a process of its own (the desktop portal, else zenity or kdialog): the chosen folder on stdout, nothing when cancelled; exit 69 when there is none"},
            {"name": "--keyterms-panel", "about": "the key-term panel under the pill (item 572), a single-use helper the pill starts on a click of the idle strip's free area: one JSON line on stdin (the pill's place), then `frame X TOP W H` and `close`; every keyterm with add, change and remove in place, each committed with Edited-By: keyterm-panel. DICTATION_KEYTERM_PANEL_PROBE=1: no grab, test commands on stdin, JSON lines on stdout"},
            {"name": "config path|check|effective|init|adopt", "args": ["[--plain]", "[--example snippets|custom-spelling|keyterms|polish|hotkeys|config]", "[--kind custom_spelling|keyterms]", "[--values-only]", "[--from <dir>]", "[--copy]", "[--dry-run | --apply | --revert]"], "about": "the settings folder (~/.config/dictation unless DICTATION_CONFIG_DIR or config folder set chose another): custom spelling and keyterms are the built-in defaults with its files over them; config.toml's [builtin] turns the built-in entries off, [files] moves a file. path and check print JSON (check exits 2 on any problem, with file:line:column); effective prints each value as a dictation uses it; init writes the examples, never over a file; adopt makes this seat read only its own files (adopt --revert undoes it)"},
            {"name": "display-name get|set|reset|check", "args": ["[NAME]"], "about": concat!("the name every surface shows (default ", dictation_core::brand_display_name!(), "), in display-name in the same folder; the running pill shows a change at once")}
        ],
        "control_socket": ["toggle", "start", "stop [polished|raw]", "tap [polished|raw]", "cancel", "status", "reprocess <t>", "retry", "template <t>", "file <path> [polished|raw]", "reload", "rename", "quit"],
        "env": ["DICTATION_GPT_DICTATE", "DICTATION_ORCA_SPEECH_PORT", "DICTATION_ORCA_SPEECH_KEY_FILE", "DICTATION_GPT_RECORDINGS_DIR", "DICTATION_GPT_CODEX_HOME", "DICTATION_POLISH_MODELS_FILE", "DICTATION_STT_CONF", "DICTATION_TARGET", "DICTATION_CAPTURE_SINK", "DICTATION_QUIET", "DICTATION_NO_SOUND", "DICTATION_LAUNCHER", "DICTATION_FONT", "DICTATION_TRANSCRIBE_URL", "DICTATION_REFRESH_URL", "DICTATION_AUTH_ISSUER", "DICTATION_GPT_PROXY_URL", "DICTATION_GPT_PROXY_KEY_FILE"],
        "gpt_proxy": "proxy mode: DICTATION_GPT_PROXY_URL and DICTATION_GPT_PROXY_KEY_FILE together (either set makes the pair the whole setting), else config.toml [gpt_proxy] url and key_file in ~/.config/dictation (key_file: ~/ is home, a relative path the settings folder). Each ChatGPT transcription goes to that URL as the same multipart upload with Authorization: Bearer <the key file's key>; no ChatGPT sign-in is read, refreshed or locked, a 401 is a plain error, polish is off. The key file must be 0600 (owner only). Half set is a configuration error (exit 78 from gpt-dictate status and version)",
        "seat": "config.toml [seat] in ~/.config/dictation: name (the command, process and window name and the folder name under ~/.cache, ~/.local/state and $XDG_RUNTIME_DIR; default dictation; install.sh writes the name it installs under) and guide (the page the pill's 使用说明 item opens; none by default)",
        "exit_codes": {"0": "ok", "1": "not running, busy, network or server", "2": "sign-in needed, or the server is too old", "3": "nothing heard", "64": "usage", "70": "internal", "78": "proxy mode misconfigured (half set, or its key file unreadable or not 0600)"}
    });
    #[cfg(feature = "local-asr")]
    if let Some(c) = v["commands"].as_array_mut() {
        c.push(serde_json::json!({"name": "local-engine", "args": ["list [--json] | status [--json] | download <model> [--json] | use <model> | stop-using | update-helper | remove <model> | transcribe <model> [--idle-s N] [--piece-s N] <recording.wav>..."], "about": "the local speech engine (built only with the local-asr feature)"}));
        c.push(serde_json::json!({"name": "engine-window", "args": ["[--demo NAME] [--appearance light|dark] [--shot FILE.png] [--dump]"], "about": "the local speech engine's window (the pill menu's 本机语音识别 item) in a process of its own; read by screen readers through AT-SPI (the same steps in a terminal: local-engine help); --demo draws a named screen reading and writing nothing, --shot writes its image, --dump prints every element with its role, name, state and the focus order, then the AT-SPI tree (built only with the local-asr feature)"}));
    }
    v
}

fn has(args: &[String], f: &str) -> bool {
    args.iter().any(|a| a == f)
}

fn after(args: &[String], f: &str) -> Option<String> {
    args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned()
}

pub fn main(mut args: Vec<String>) -> i32 {
    // `--config-dir DIR`: the settings folder for this run (before Paths::resolve reads it).
    if let Some(d) = dictation_core::cli::take_config_dir(&mut args) {
        std::env::set_var(dictation_core::folders::ENV, d);
    }
    if let Err(e) = engine::take_auth_file(&mut args) {
        eprintln!("{}: {e}", paths::seat_name());
        return 64;
    }
    let serving = args.first().map(String::as_str) == Some("orca-speech");
    let filled = if serving { Vec::new() } else { dictation_linux::sys::session_env(std::path::Path::new("/run/user")) };
    let p = Paths::resolve();
    if serving {
        // A service's log is its stderr (the journal); the seat's log file belongs to the pill.
        paths::log_to_stderr();
    } else {
        paths::log_to(p.log.clone());
    }
    if let Some(problem) = &p.seat_problem {
        log(&format!("[config] {problem}"));
    }
    if let Some(problem) = &p.settings_problem {
        log(&format!("[settings] *** {problem} ***"));
    }
    if has(&args, "--pill") {
        let moved = dictation_core::folders::move_state(&p.inkwire_conf, &p.app_state, &[dictation_core::folders::ADOPT_RECORD], true, false);
        for m in &moved.moved {
            log(&format!("[settings] moved the app's own {m} out of the settings folder into {}", p.app_state.display()));
        }
        log(&format!("[settings] folder {} ({:?}){}", p.inkwire_conf.display(), p.settings_source, if p.inkwire_conf.is_dir() { "" } else { " -- not there yet: built-in defaults; each dictation reads it again" }));
        for w in dictation_core::folders::sync_warnings(&p.inkwire_conf, &paths::computer()) {
            log(&format!("[settings] {w}"));
        }
    }
    if !filled.is_empty() && has(&args, "--pill") {
        log(&format!("session env filled in by the client: {}", filled.join(", ")));
    }
    let first = args.first().map(String::as_str).unwrap_or("");
    match first {
        "--help" | "-h" => {
            print!("{}", HELP.replace("{cmd}", paths::seat_name()));
            return 0;
        }
        "spec" => {
            println!("{}", spec());
            return 0;
        }
        "transcribe" => return cmd_transcribe(&p, &args[1..]),
        #[cfg(feature = "local-asr")]
        "local-engine" => return local_engine::cli(&p, &args[1..]),
        "orca-speech" => return speech::cli(p, &args[1..]),
        // One raw line to the running pill's socket (tests and diagnosis): `ctl template clean`.
        "ctl" => return send(&p, &args[1..].join(" "), false),
        "gpt-dictate" if args.get(1).map(String::as_str) == Some("login") => return cmd_login(&p, &args[2..]),
        "gpt-dictate" if args.get(1).map(String::as_str) == Some("status") => return cmd_signin_status(&p),
        "gpt-dictate" if args.get(1).map(String::as_str) == Some("logout") => return cmd_signout(&p),
        "signin" => return cmd_signin(&p, &args[1..]),
        "custom-spelling" => {
            let mut a = args[1..].to_vec();
            if !has(&a, "--file") {
                a.extend(["--file".into(), p.inkwire_conf.join("custom-spelling.toml").to_string_lossy().into_owned()]);
            }
            return shared_cli(|read| dictation_core::cli::custom_spelling(&a[0], std::path::Path::new(&after(&a, "--file").unwrap()), read), a.is_empty());
        }
        // The display name (2026-11-29): get | set NAME | reset | check NAME, the core's verbs; the
        // running pill sees a change through its inotify watch.
        "display-name" => return shared_cli(|_| dictation_core::display_name::cli(&args[1..], &p.inkwire_conf), false),
        // The settings folder (dictation-core layers): custom spelling and keyterms are the built-in
        // defaults with ~/.config/dictation's files over them.
        "config" => return shared_cli(|_| engine::config_cli(&p, &args[1..]), false),
        "add" => return shared_cli(|stdin| engine::add_cli(&p, &args[1..], stdin), false),
        "commit" => return shared_cli(|_| engine::commit_cli(&p, &args[1..]), false),
        "pick-folder" => return pick_folder(args.get(1).map(String::as_str)),
        "--keyterms-panel" => return keyterm_panel(&p),
        #[cfg(feature = "local-asr")]
        "engine-window" => return local_engine::window(&p, &args[1..]),
        "keyterms" => {
            // Without --file the chain is read as the app reads it (dictation-core layers::keyterm_lists).
            let chain = engine::resolved(&p, dictation_core::layers::Kind::Keyterms);
            return shared_cli(|read| dictation_core::cli::keyterms(&args[1..], Some(&chain), read), false);
        }
        _ => {}
    }
    if has(&args, "--selftest") {
        let (ok, lines) = dictation_linux::taps::selftest();
        for l in lines {
            println!("{l}");
        }
        println!("{}", if ok { "self-test passed" } else { "self-test FAILED" });
        return if ok { 0 } else { 1 };
    }
    if has(&args, "--watch-keys") {
        return watch_keys(&p, after(&args, "--timeout").and_then(|t| t.parse().ok()), has(&args, "--all-devices"));
    }
    if has(&args, "--learn") {
        let rc = learn(&p);
        if rc == 0 {
            let _ = control::send(&p.socket, "reload", Duration::from_secs(5));
        }
        return rc;
    }
    if first == "version" {
        println!("{}", crate::VERSION);
        return 0;
    }
    if has(&args, "--version") {
        return cmd_version(&p);
    }
    if has(&args, "--pill") || first == "run" {
        let desktop = if has(&args, "--gnome") {
            resident::Desktop::Gnome { portal_keys: has(&args, "--portal-keys") }
        } else if has(&args, "--headless") {
            resident::Desktop::Headless
        } else {
            resident::Desktop::X11
        };
        return cmd_pill(p, desktop);
    }
    if has(&args, "--quit") {
        return send(&p, "quit", false);
    }
    if has(&args, "--status") {
        return send(&p, "status", false);
    }
    if has(&args, "--retry") {
        return send(&p, "retry", true);
    }
    if let Some(i) = args.iter().position(|a| a == "--reprocess") {
        let t = args.get(i + 1).cloned().unwrap_or_else(|| "raw".into());
        return send(&p, &format!("reprocess {t}"), true);
    }
    if let Some(f) = after(&args, "--file") {
        let abs = std::fs::canonicalize(&f).map(|p| p.to_string_lossy().into_owned()).unwrap_or(f);
        return send(&p, &format!("file {abs} {}", if has(&args, "--raw") { "raw" } else { "polished" }), true);
    }
    if args.is_empty() {
        return send(&p, "toggle", true);
    }
    print!("{}", HELP.replace("{cmd}", paths::seat_name()));
    2
}

fn shared_cli(run: impl FnOnce(&mut dyn FnMut() -> std::io::Result<Vec<u8>>) -> dictation_core::cli::Output, usage: bool) -> i32 {
    use std::io::{Read, Write};
    if usage {
        eprintln!("usage: {} custom-spelling {} [--file F]", paths::seat_name(), dictation_core::cli::VERBS.join("|"));
        return 64;
    }
    let out = run(&mut || {
        let mut b = Vec::new();
        std::io::stdin().read_to_end(&mut b).map(|_| b)
    });
    let _ = std::io::stdout().write_all(&out.stdout);
    let _ = std::io::stderr().write_all(&out.stderr);
    out.code
}

fn cmd_pill(p: Paths, desktop: resident::Desktop) -> i32 {
    dictation_linux::sys::set_process_name(&p.seat.name);
    dictation_linux::pill::set_window_name(&p.seat.name);
    if let Err(e) = p.make_run_dir() {
        eprintln!("{}: {e}", p.run.display());
        return 70;
    }
    let lock = match dictation_linux::sys::try_lock(&p.lock) {
        Ok(Some(f)) => f,
        Ok(None) => {
            println!("the pill is already running");
            return 0;
        }
        Err(e) => {
            eprintln!("{}: {e}", p.lock.display());
            return 70;
        }
    };
    let listener = match control::listen(&p.socket) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("{}: {e}", p.socket.display());
            return 70;
        }
    };
    let socket = p.socket.clone();
    let (rc, restart) = match resident::Resident::new(p, desktop, listener) {
        Ok(mut r) => {
            let rc = r.run();
            (rc, r.restart)
        }
        Err(e) => {
            log(&format!("cannot start the pill: {e}"));
            eprintln!("cannot start the pill: {e}");
            (70, false)
        }
    };
    drop(lock);
    if restart {
        // The settings folder changed from the menu: the same program and arguments again, in this
        // process (the lock and the socket closed above or on exec; the socket's name is reused).
        use std::os::unix::process::CommandExt;
        let _ = std::fs::remove_file(&socket);
        if let Ok(exe) = std::env::current_exe() {
            let e = std::process::Command::new(exe).args(std::env::args_os().skip(1)).exec();
            log(&format!("[settings] could not start again ({e}): start the pill yourself"));
        }
    }
    rc
}

/// `--keyterms-panel`: the key-term panel's helper (dictation-linux `keyterm_panel_window`), on the keyterm lists as
/// the dictation reads them. No ledger of uses on Linux yet, so every term's count is 0 (sorting by uses then sorts by term).
fn keyterm_panel(p: &Paths) -> i32 {
    let r = engine::resolved(p, dictation_core::layers::Kind::Keyterms);
    let session = dictation_core::keyterm_panel::Session::new(r, Box::new(|_| 0));
    let socket = p.socket.clone();
    let opts = dictation_linux::keyterm_panel_window::Options {
        probe: dictation_core::env::var("DICTATION_KEYTERM_PANEL_PROBE").as_deref() == Ok("1"),
        log: Box::new(|l| log(l)),
        toggle: Box::new(move || {
            if let Err(e) = control::send(&socket, "toggle", Duration::from_secs(5)) {
                log(&format!("[keyterm-panel] Super+V: the pill did not answer ({e:?})"));
            }
        }),
    };
    dictation_linux::keyterm_panel_window::run(session, opts)
}

/// `pick-folder [START]`: the folder picker for the menu's "Settings folder…" (the desktop portal,
/// else zenity, else kdialog); the chosen folder on stdout, nothing when cancelled. Exit 0, or 69
/// when no picker is available (then `config folder set DIR` is the way).
fn pick_folder(start: Option<&str>) -> i32 {
    let title = format!("Choose {}'s settings folder", dictation_core::brand::DISPLAY_NAME);
    let start = start.map(std::path::Path::new).filter(|s| s.is_dir());
    match dictation_linux::dbus::Conn::session().and_then(|mut c| dictation_linux::portal::choose_folder(&mut c, &title, start)) {
        Ok(Some(p)) => {
            println!("{}", p.display());
            return 0;
        }
        Ok(None) => return 0,
        Err(_) => {} // no portal with a FileChooser: the dialogs below
    }
    let s = start.map(|s| format!("{}/", s.display())).unwrap_or_default();
    for (prog, args) in [("zenity", vec!["--file-selection".to_string(), "--directory".into(), format!("--title={title}"), format!("--filename={s}")]), ("kdialog", vec!["--getexistingdirectory".to_string(), s.clone(), "--title".into(), title.clone()])] {
        match std::process::Command::new(prog).args(&args).stdin(std::process::Stdio::null()).output() {
            Ok(o) => {
                let p = String::from_utf8_lossy(&o.stdout).trim().to_string();
                if o.status.success() && !p.is_empty() {
                    println!("{p}");
                }
                return 0; // cancelled is an answer too
            }
            Err(_) => continue,
        }
    }
    eprintln!("no folder picker here (no desktop portal, zenity or kdialog): use `config folder set DIR`");
    69
}

/// Start the pill in the background if it does not answer (the Python `_ensure_pill`).
fn ensure_pill(p: &Paths) -> bool {
    if control::send(&p.socket, "status", Duration::from_secs(2)).is_ok() {
        return true;
    }
    let me = paths::seat_env("LAUNCHER").map(std::path::PathBuf::from).or_else(|| std::env::current_exe().ok());
    let Some(me) = me else { return false };
    use std::os::unix::process::CommandExt;
    let spawned = std::process::Command::new(me).arg("--pill").stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).process_group(0).spawn();
    let Ok(mut child) = spawned else { return false };
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    let end = Instant::now() + Duration::from_secs(8);
    while Instant::now() < end {
        std::thread::sleep(Duration::from_millis(200));
        if control::send(&p.socket, "status", Duration::from_secs(2)).is_ok() {
            return true;
        }
    }
    false
}

fn send(p: &Paths, cmd: &str, autostart: bool) -> i32 {
    if autostart && !ensure_pill(p) {
        println!("could not start the pill");
        // The display name names the app in the notification too (2026-11-29).
        let name = dictation_core::display_name::load(&p.inkwire_conf).unwrap_or_else(|_| dictation_core::display_name::DEFAULT.to_string());
        let _ = dictation_linux::sys::notify(&name, &format!("{name} 启动失败"), &words::no_pill(&name));
        return 1;
    }
    match control::send(&p.socket, cmd, Duration::from_secs(10)) {
        Ok(r) => {
            println!("{r}");
            if r.starts_with("ok") || r.starts_with('{') {
                0
            } else {
                1
            }
        }
        Err(_) => {
            println!("the pill is not running");
            1
        }
    }
}

/// `gpt-dictate status`: the sign-in as the store holds it, for a guide's "signed in" step and an
/// unattended deploy's proof. Read only: no request and no refresh, so it answers offline and never spends the
/// refresh token. The account is masked (`j…@example.com`): the line may be pasted into a report.
fn cmd_signin_status(p: &Paths) -> i32 {
    use dictation_core::chatgpt::store::Item;
    let cfg = Client::load(p);
    let engine = match engine::EngineKind::choose(&cfg, p) {
        engine::EngineKind::ChatGpt => "chatgpt",
        engine::EngineKind::Endpoint => "endpoint",
    };
    // Proxy mode: no sign-in is opened or read; the status says where transcriptions go (never the key).
    let proxy = engine::proxy(p);
    if proxy.asked() {
        let ready = proxy.ready();
        println!("{}", json!({"signed_in": false, "engine": engine, "proxy": proxy.status()}));
        return if ready.is_ok() { 0 } else { 78 };
    }
    let store = engine::token_store(p);
    let auth = store.read(Item::Auth).ok().flatten().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok());
    let t = engine::with_chatgpt(p, |g| g.token_status());
    let account = auth.as_ref().and_then(|a| a["tokens"]["id_token"].as_str()).and_then(dictation_core::chatgpt::jwt_claims).and_then(|c| c["email"].as_str().map(mask_email));
    let expires = t.expires_unix.map(|e| dictation_core::time::rfc3339_utc(e * 1000));
    println!(
        "{}",
        json!({"signed_in": t.present, "engine": engine, "account": account, "expires": expires, "last_refresh": t.last_refresh, "store": if t.present { Some(store.location(Item::Auth)) } else { None }})
    );
    if t.present {
        0
    } else {
        2
    }
}

/// `gpt-dictate logout`: the sign-in removed from every place the store keeps it (the store knows each
/// application name across the renames, so no script repeats them).
fn cmd_signout(p: &Paths) -> i32 {
    use dictation_core::chatgpt::store::{locked, Item};
    let store = engine::token_store(p);
    let from = store.location(Item::Auth);
    match locked(&*store, || store.remove(Item::Auth).and_then(|()| store.remove(Item::PendingSignIn))).and_then(|r| r) {
        Ok(()) => {
            log("[signin] signed out: the ChatGPT sign-in removed (gpt-dictate logout)");
            println!("{}", json!({"ok": true, "from": from}));
            0
        }
        Err(e) => {
            println!("{}", json!({"ok": false, "error": e.to_string()}));
            1
        }
    }
}

/// `jane@example.com` -> `j…@example.com`: enough for the person to recognise her account.
fn mask_email(e: &str) -> String {
    match e.split_once('@') {
        Some((user, domain)) => format!("{}…@{domain}", user.chars().next().unwrap_or('?')),
        None => "…".into(),
    }
}

fn cmd_version(p: &Paths) -> i32 {
    println!("{} {} ({} for Linux)", paths::seat_name(), crate::VERSION, dictation_core::brand::DISPLAY_NAME); // the seat's command (config.toml [seat] name)
    let cfg = Client::load(p);
    if engine::EngineKind::choose(&cfg, p) == engine::EngineKind::ChatGpt {
        let proxy = engine::proxy(p);
        if let Some(target) = proxy.target() {
            return match target.and_then(|(url, _)| proxy.ready().map(|_| url.to_string())) {
                Ok(url) => {
                    println!("engine: transcription proxy {} (polish off)", dictation_core::chatgpt::proxy::shown_url(&url));
                    0
                }
                Err(e) => {
                    println!("engine: transcription proxy, misconfigured: {}", e.message);
                    78
                }
            };
        }
        let t = engine::with_chatgpt(p, |g| g.token_status());
        println!("engine: ChatGPT account, {}", if t.present { "signed in".to_string() } else { format!("not signed in ({} gpt-dictate login)", paths::seat_name()) });
        return if t.present { 0 } else { 2 };
    }
    match engine::with_endpoint(p, &cfg.language, |ep| ep.info()) {
        Ok(i) => {
            println!("server: api {}, templates {}", i.api.map(|a| a.to_string()).unwrap_or_else(|| "None".into()), i.ids().join(", "));
            if let Some(api) = dictation_core::speech_endpoint::check_api(&i) {
                println!("{}", words::refused(api, dictation_core::speech_endpoint::MIN_API));
                return 1;
            }
            0
        }
        Err(e) => {
            println!("server: unreachable ({})", words::api_reason(&e).0);
            1
        }
    }
}

fn cmd_transcribe(p: &Paths, args: &[String]) -> i32 {
    let Some(path) = args.first() else {
        eprintln!("usage: {} transcribe <audio.wav> [--raw]", paths::seat_name());
        return 64;
    };
    let cfg = Client::load(p);
    let kind = engine::EngineKind::choose(&cfg, p);
    let wav = std::path::Path::new(path);
    let bytes = std::fs::metadata(wav).map(|m| m.len()).unwrap_or(0);
    let levels = dictation_core::audio::wav_file_levels(wav).ok();
    let up = dictation_core::transcriber::Upload { file: wav, bytes, levels: levels.as_ref() };
    #[cfg(feature = "local-asr")]
    let local = local_engine::resolve(p);
    #[cfg(not(feature = "local-asr"))]
    let local: Option<Result<String, dictation_core::transcriber::Error>> = None;
    #[cfg(feature = "local-asr")]
    let local = local.map(|l| l.and_then(|e| dictation_core::transcriber::transcribe(&*e, &up)));
    let r = match (local, kind) {
        (Some(r), _) => r,
        (None, engine::EngineKind::Endpoint) => engine::with_endpoint(p, &cfg.language, |ep| dictation_core::transcriber::transcribe(ep, &up)),
        (None, engine::EngineKind::ChatGpt) => engine::with_chatgpt(p, |g| dictation_core::transcriber::transcribe(g, &up)),
    };
    match r {
        Ok(text) => {
            let (text, a, b) = if has(args, "--raw") { (text, 0, 0) } else { engine::finish_text(p, &text) };
            println!("{}", json!({"text": text, "replaced": a, "keyterms_replaced": b, "engine": format!("{kind:?}").to_lowercase()}));
            0
        }
        Err(e) => {
            eprintln!("{}", e.message);
            match e.kind {
                dictation_core::transcriber::ErrorKind::SignIn => 2,
                dictation_core::transcriber::ErrorKind::NothingHeard => 3,
                _ => 1,
            }
        }
    }
}

fn signin_report(r: Result<serde_json::Value, dictation_core::chatgpt::signin::Failure>) -> i32 {
    match r {
        Ok(v) => {
            println!("{v}");
            0
        }
        Err(f) => {
            if let Some(j) = f.json {
                println!("{j}");
            }
            eprintln!("{}", f.message);
            match f.next {
                dictation_core::chatgpt::signin::Next::TryAgain => 1,
                dictation_core::chatgpt::signin::Next::StartAgain => 2,
            }
        }
    }
}

fn cmd_signin(p: &Paths, args: &[String]) -> i32 {
    let r = match args.first().map(String::as_str) {
        Some("start") => engine::with_chatgpt(p, |g| g.signin_start()),
        Some("finish") => {
            let wait = after(args, "--wait-seconds").and_then(|w| w.parse::<u64>().ok()).unwrap_or(600).min(dictation_core::chatgpt::signin::CODE_LIFETIME_S as u64);
            let expect = after(args, "--expect-email");
            engine::with_chatgpt(p, |g| g.signin_finish(expect.as_deref(), Duration::from_secs(wait)))
        }
        _ => {
            eprintln!("usage: {} signin start|finish [--expect-email A] [--wait-seconds N]", paths::seat_name());
            return 64;
        }
    };
    signin_report(r)
}

/// The browser sign-in by default (RFC 8252 loopback, PKCE), `--device` for a code instead.
fn cmd_login(p: &Paths, args: &[String]) -> i32 {
    use dictation_core::chatgpt::browser::{BrowserPorts, DevUrandom, StdLoopback};
    let device = has(args, "--device");
    if device && has(args, "--browser") {
        eprintln!("usage: {} gpt-dictate login [--browser | --device] [--expect-email A] [--wait-seconds N]", paths::seat_name());
        return 64;
    }
    let max = dictation_core::chatgpt::signin::CODE_LIFETIME_S as u64;
    let wait = Duration::from_secs(after(args, "--wait-seconds").and_then(|w| w.parse::<u64>().ok()).unwrap_or(if device { 600 } else { 300 }).min(max));
    let expect = after(args, "--expect-email");
    if device {
        return engine::with_chatgpt(p, |g| match g.signin_start() {
            Ok(s) => {
                eprintln!("Open {} on any phone or computer, sign in to ChatGPT and enter the code {}", s["verification_url"].as_str().unwrap_or(""), s["user_code"].as_str().unwrap_or(""));
                signin_report(g.signin_finish(expect.as_deref(), wait))
            }
            Err(f) => signin_report(Err(f)),
        });
    }
    let ports = BrowserPorts { loopback: &StdLoopback, open: &dictation_linux::sys::XdgOpen, entropy: &DevUrandom };
    let show = |url: &str| eprintln!("Sign in to ChatGPT in the browser that opens. If none does, open this page yourself:\n{url}");
    dictation_core::chatgpt::browser::set_app_name(&dictation_core::display_name::load(&p.inkwire_conf).unwrap_or_else(|_| dictation_core::display_name::DEFAULT.into()));
    signin_report(engine::with_chatgpt(p, |g| g.signin_browser(&ports, expect.as_deref(), wait, &show)))
}

/// Feed every key event from every keyboard to `on` until it returns true or the time is up.
fn key_loop(p: &Paths, timeout: Option<f64>, all_devices: bool, mut on: impl FnMut(&dictation_linux::evdev::KeyEvent, &KeyReader) -> bool) -> i32 {
    let cfg = Client::load(p);
    let mut r = KeyReader::new(if all_devices { Vec::new() } else { cfg.ignore_devices.clone() });
    let (added, _) = r.rescan();
    for (path, n) in &added {
        println!("listening: {path}  {n}");
    }
    for e in &r.errors {
        println!("cannot open {e}");
    }
    if added.is_empty() {
        println!("no keyboard found under /dev/input (is this account in group input?)");
        return 1;
    }
    let hot = Hotplug::new().ok();
    let end = timeout.map(|t| Instant::now() + Duration::from_secs_f64(t));
    loop {
        let left = end.map(|e| e.saturating_duration_since(Instant::now()));
        if left.is_some_and(|l| l.is_zero()) {
            return 0;
        }
        let mut fds: Vec<libc::pollfd> = r.fds().into_iter().map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }).collect();
        if let Some(h) = &hot {
            fds.push(libc::pollfd { fd: h.fd, events: libc::POLLIN, revents: 0 });
        }
        let ms = left.map(|l| l.as_millis() as i32 + 1).unwrap_or(-1);
        if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, ms) } <= 0 {
            continue;
        }
        for f in &fds {
            if f.revents == 0 {
                continue;
            }
            if hot.as_ref().is_some_and(|h| h.fd == f.fd) {
                if hot.as_ref().unwrap().drain().input {
                    std::thread::sleep(Duration::from_millis(300));
                    let (added, removed) = r.rescan();
                    for (path, n) in added {
                        println!("listening: {path}  {n}");
                    }
                    for path in removed {
                        println!("gone: {path}");
                    }
                }
                continue;
            }
            match r.read(f.fd) {
                None => println!("keyboard removed"),
                Some(evs) => {
                    for ev in evs {
                        if on(&ev, &r) {
                            return 0;
                        }
                    }
                }
            }
        }
    }
}

fn watch_keys(p: &Paths, timeout: Option<f64>, all: bool) -> i32 {
    let cfg = Client::load(p);
    let keys = [cfg.polished_key, cfg.raw_key];
    println!("tap keys: {} ({}) = polished, {} ({}) = raw. Ctrl+C to stop.", cfg.polished_key, key_name(cfg.polished_key), cfg.raw_key, key_name(cfg.raw_key));
    let tap_keys = Keys::These { polished: cfg.polished_key, raw: cfg.raw_key };
    let mut st = Taps::default();
    key_loop(p, timeout, all, |ev, r| {
        let what = match ev.value {
            1 => "down",
            0 => "up",
            2 => "repeat",
            _ => "?",
        };
        if ev.value != 2 {
            println!("{:.3} key {:3} {:12} {what}", ev.t, ev.code, key_name(ev.code));
        }
        if ev.value == taps::PRESS && keys.contains(&ev.code) && st.has_held() {
            let down = r.pressed();
            st.forget_released(|k| down.contains(&k));
        }
        if let Some(k) = st.event(tap_keys, ev.t, ev.code, ev.value) {
            println!("{:.3} DOUBLE TAP {} -> {}", ev.t, key_name(k), if k == cfg.polished_key { "polished" } else { "raw" });
        }
        false
    })
}

fn learn(p: &Paths) -> i32 {
    println!("双击您想用来「润色」的键（默认左 Alt）……");
    let mut found: Vec<u16> = Vec::new();
    let mut st = Taps::default();
    let _ = key_loop(p, Some(120.0), false, |ev, _| {
        let Some(k) = st.event(Keys::Any, ev.t, ev.code, ev.value) else { return false };
        if found.first() == Some(&k) {
            println!("这个键已经用作「润色」了，请换一个键双击。");
            return false;
        }
        found.push(k);
        println!("  记下：{}（代码 {k}）", key_name(k));
        if found.len() == 1 {
            println!("再双击您想用来「原话（不润色）」的键（默认右 Alt）……");
            st = Default::default();
            return false;
        }
        true
    });
    if found.len() < 2 {
        println!("没有学完（两分钟内没双击两个键），设置没改。");
        return 1;
    }
    let mut c = Client::load(p);
    c.polished_key = found[0];
    c.raw_key = found[1];
    if let Err(e) = c.save(p) {
        println!("{}: {e}", p.client_toml.display());
        return 1;
    }
    println!("已保存到 {}：润色 = {}，原话 = {}。", p.client_toml.display(), key_name(found[0]), key_name(found[1]));
    0
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_account_is_masked_to_its_first_letter_and_domain() {
        assert_eq!(super::mask_email("jane@example.com"), "j…@example.com");
        assert_eq!(super::mask_email("not-an-address"), "…");
    }
}
