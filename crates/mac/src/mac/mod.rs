//! The Mac shell: entry dispatch, in main.swift's order. The keeper, every subcommand and every
//! probe are handled (and exit) before anything could arm a tap; any argument left over is
//! refused with 64, so a probe this build lacks never starts a second resident shell.

pub mod malloc_mode;
mod app;
mod app_bundle;
pub(crate) mod counters;
mod daemon;
mod deliver;
mod folder_pick;
mod gpt;
mod hotkeys;
mod idle_keys;
mod http;
mod keeper;
mod key_feed;
mod menu_helper;
mod name;
mod keyterm_panel;
#[cfg(feature = "local-asr")]
mod local_engine;
#[cfg(feature = "local-asr")]
mod engine_window;
mod panel_keys;
mod panel_launch;
mod rename;
mod layout;
mod kq;
mod opus_tail;
mod orca_speech;
mod pill;
mod pill_probes;
mod pasteboard;
mod polish_call;
mod probes;
mod proc;
mod run;
mod snippet_probes;
mod apple_tr;
mod self_test;
mod snippets_cli;
mod snippets_live;
mod secure_input;
mod signature;
mod sys;
mod tap;
mod tray;
mod transcribe_cli;
mod vnc;
mod recorder;
mod route;
mod devices;
mod trackpad;
mod dictation;
mod dictation_probes;
mod voice;
mod voice_probes;
mod cues;
mod watch;

use crate::modes::Here as _;
use std::io::{Read, Write};

fn core_cli(out: dictation_core::cli::Output) -> i32 {
    let _ = std::io::stdout().write_all(&out.stdout);
    let _ = std::io::stderr().write_all(&out.stderr);
    out.code
}

fn stdin_all() -> std::io::Result<Vec<u8>> {
    let mut b = Vec::new();
    std::io::stdin().read_to_end(&mut b).map(|_| b)
}

const CUSTOM_SPELLING_USAGE: &str = "usage: dictation custom-spelling lint|apply|import-macwhisper|stats|export|check|write [--file F] [--from F] [--write] [--json]";

/// `custom-spelling <verb> [--file F] [--from F] [--write] [--json]`: the verbs Windows shares run
/// in dictation-core (the Swift bridge's CustomSpelling.swift calls the same core functions); the
/// MacWhisper import and the hit stats are the Mac's (spelling_tools.rs).
fn custom_spelling(args: &[String]) -> i32 {
    use crate::spelling_tools as st;
    let mut path = crate::config::get().custom_spelling_file();
    let (mut verb, mut from, mut write, mut json): (Option<&str>, Option<String>, bool, bool) = (None, None, false, false);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--file" => match it.next() {
                Some(f) => path = f.into(),
                None => return usage(CUSTOM_SPELLING_USAGE),
            },
            "--from" => match it.next() {
                Some(f) => from = Some(f.clone()),
                None => return usage(CUSTOM_SPELLING_USAGE),
            },
            "--write" => write = true,
            "--json" => json = true,
            v if verb.is_none() && (dictation_core::cli::VERBS.contains(&v) || ["import-macwhisper", "stats"].contains(&v)) => verb = Some(v),
            _ => return usage(CUSTOM_SPELLING_USAGE),
        }
    }
    let Some(verb) = verb else { return usage(CUSTOM_SPELLING_USAGE) };
    if dictation_core::cli::VERBS.contains(&verb) {
        return core_cli(dictation_core::cli::custom_spelling(verb, &path, &mut stdin_all));
    }
    let fail = |m: &str| {
        eprintln!("{m}");
        2
    };
    let load = || std::fs::read_to_string(&path).ok().and_then(|t| dictation_core::custom_spelling::parse_terms(&t).ok());
    match verb {
        "stats" => {
            let Some(terms) = load() else { return fail(&format!("{} missing or invalid: dictation custom-spelling lint", path.display())) };
            let cfg = crate::config::get();
            let l = st::load_ledger(&cfg.custom_spelling_hits_file(), Some(&cfg.log_file()));
            let rows = terms.iter().map(|t| {
                let k: String = t.replace.chars().take(40).collect();
                let e = l.hits.get(&k).cloned().unwrap_or_default();
                (t.replace.clone(), e.count, e.last, format!("{} heard", t.heard.len()))
            }).collect();
            st::print_stats(rows, &l.since, "entries", json);
            0
        }
        _ => {
            let list = match read_macwhisper(from.as_deref()) {
                Ok(l) => l,
                Err(e) => return fail(&e),
            };
            let text = std::fs::read_to_string(&path).ok();
            let existing = match &text {
                None => Vec::new(),
                Some(t) => match dictation_core::custom_spelling::parse_terms(t) {
                    Ok(v) => v,
                    Err(e) => return fail(&format!("{} is invalid; fix it first:\n{}", path.display(), e.join("\n"))),
                },
            };
            let (merged, report) = st::merge_macwhisper(&list, &existing);
            println!("{}", serde_json::to_string(&report).unwrap_or_default());
            if !write {
                eprintln!("dry run: nothing written (add --write)");
                return 0;
            }
            let pre = dictation_core::custom_spelling::preamble(text.as_deref().unwrap_or(""));
            let rendered = dictation_core::custom_spelling::render(&merged, &pre);
            if dictation_core::custom_spelling::parse_terms(&rendered).is_err() {
                return fail("the merged file would not parse; nothing written");
            }
            let tmp = path.with_extension("toml.tmp");
            if let Err(e) = std::fs::write(&tmp, &rendered).and_then(|_| std::fs::rename(&tmp, &path)) {
                return fail(&format!("write failed: {e}"));
            }
            eprintln!("wrote {}", path.display());
            0
        }
    }
}

/// MacWhisper's Find & Replace list: its preferences' globalReplaceList (JSON strings), or with
/// --from a JSON array of {original, replacement} (tests) or a plist export.
fn read_macwhisper(from: Option<&str>) -> Result<Vec<crate::spelling_tools::MacWhisperEntry>, String> {
    let plist: Vec<u8> = match from {
        Some(f) => {
            let d = std::fs::read(f).map_err(|_| format!("{f} not found"))?;
            if let Ok(list) = serde_json::from_slice(&d) {
                return Ok(list);
            }
            d
        }
        None => {
            let r = run::run_process("/usr/bin/defaults", &["export", "com.goodsnooze.MacWhisper", "-"], None, std::time::Duration::from_secs(10), None);
            if !r.ok() {
                return Err("defaults export com.goodsnooze.MacWhisper failed (MacWhisper not installed?)".into());
            }
            r.stdout
        }
    };
    let r = run::run_process("/usr/bin/plutil", &["-extract", "globalReplaceList", "json", "-o", "-", "-"], Some(&plist), std::time::Duration::from_secs(10), None);
    let list: Vec<String> = serde_json::from_slice(&r.stdout).map_err(|_| "no globalReplaceList in MacWhisper's preferences".to_string())?;
    Ok(list.iter().filter_map(|s| serde_json::from_str(s).ok()).collect())
}

const GPT_DICTATE_USAGE: &str = "usage: dictation gpt-dictate <command>
  status              JSON: switch, sign-in (plan, email domain, expiry; never a token), microphone
  login [--browser | --device] [--expect-email <address>] [--wait-seconds <n>]
                      sign in to ChatGPT for dictation (browser with PKCE by default; --device a code)
  transcribe <file>   send an audio file and print the text; over 23 min it is cut into overlapping
                      chunks (ffmpeg), sent 3 at a time and joined; the seams are JSON on stderr
exit codes: 0 ok · 1 network/server or the sign-in folder (retry) · 2 sign-in needed · 3 nothing heard · 64 usage";

const SIGNIN_USAGE: &str = "usage: dictation signin start | finish [--expect-email <address>] [--wait-seconds <n>]";

/// `--expect-email` and `--wait-seconds`; None when an argument is malformed.
fn signin_fields(args: &[String]) -> Option<(Option<String>, Option<u64>)> {
    let (mut email, mut wait) = (None, None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--expect-email" => email = Some(it.next()?.clone()),
            "--wait-seconds" => wait = Some(it.next()?.parse().ok()?),
            "--browser" | "--device" => {}
            _ => return None,
        }
    }
    Some((email, wait))
}

fn signin(args: &[String]) -> i32 {
    let verb = args.first().map(String::as_str);
    let Some(f) = signin_fields(args.get(1..).unwrap_or(&[])) else { return usage(SIGNIN_USAGE) };
    match verb {
        Some("start") if f == (None, None) && args.len() == 1 => gpt::report(gpt::sign_in(gpt::SignIn::Start, None, None)),
        Some("finish") => gpt::report(gpt::sign_in(gpt::SignIn::Finish, f.0.as_deref(), f.1)),
        _ => usage(SIGNIN_USAGE),
    }
}

fn gpt_dictate(args: &[String]) -> i32 {
    match args.first().map(String::as_str) {
        Some("status") => {
            let s = gpt::summary();
            let (mode, src) = crate::modes::GPT_DICTATE.read();
            let mut v = gpt::status_json(&s, mode.word(), &src, sys::microphone_status());
            // Item 805: a program whose signature does not hold is refused the microphone without a question.
            v["code_signature"] = signature::status_json(signature::check());
            println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
            // Proxy mode needs no sign-in: 0 when its key reads, 78 (configuration) when it is half set or the key does not.
            match gpt::proxy().ready() {
                Ok(true) => 0,
                Err(_) => 78,
                Ok(false) if s.present => 0,
                Ok(false) => 2,
            }
        }
        Some("login") => {
            let rest = &args[1..];
            let device = rest.iter().any(|x| x == "--device");
            let Some(f) = signin_fields(rest).filter(|_| !(device && rest.iter().any(|x| x == "--browser"))) else { return usage(GPT_DICTATE_USAGE) };
            if !device {
                return gpt::report(gpt::sign_in(gpt::SignIn::Browser, f.0.as_deref(), f.1));
            }
            match gpt::sign_in(gpt::SignIn::Start, None, None) {
                Ok(s) => {
                    eprintln!("Open {} on any phone or computer, sign in to ChatGPT and enter the code {}", s["verification_url"].as_str().unwrap_or("?"), s["user_code"].as_str().unwrap_or("?"));
                    gpt::report(gpt::sign_in(gpt::SignIn::Finish, f.0.as_deref(), f.1))
                }
                Err(e) => gpt::report(Err(e)),
            }
        }
        Some("transcribe") if args.len() == 2 => match gpt::transcribe_any(std::path::Path::new(&args[1]), None, &|_, _| {}) {
            Ok(r) => {
                println!("{}", r.text);
                if r.chunks > 1 {
                    eprintln!("{{\"chunks\":{},\"seams\":{}}}", r.chunks, serde_json::to_string(&r.seams).unwrap_or_else(|_| "[]".into()));
                }
                0
            }
            Err(e) => {
                eprintln!("dictation gpt-dictate: {}", e.message);
                gpt::exit_code(&e)
            }
        },
        _ => usage(GPT_DICTATE_USAGE),
    }
}

fn usage(u: &str) -> i32 {
    eprintln!("{u}");
    64
}

/// `keyterms <verb> [--file F...]`: dictation-core's CLI. With no --file, this Mac's keyterms as the
/// app reads them (the built-in list, every file of the chain, this Mac's host overlay's `[keyterms]`
/// table); the editing verbs change the person's own list unless --target names another.
fn keyterms(args: &[String]) -> i32 {
    // `dictation keyterms open [--add TERM | --from-clipboard]`: the Keyterms view with the term
    // prefilled (one Cmd+S saves it); the "add the selected text" hotkey runs this.
    if args.first().is_some_and(|v| v == "open") {
        let mut term = args.iter().position(|x| x == "--add").and_then(|i| args.get(i + 1)).cloned();
        if args.iter().any(|x| x == "--from-clipboard") {
            term = pasteboard::string(&pasteboard::open(None));
        }
        if let Some(t) = &term {
            if t.chars().count() > 80 || t.contains('\n') {
                eprintln!("not one keyterm: select just one (a person, a place or a word), on one line of at most 80 characters");
                return 65;
            }
        }
        polish_call::open_editor_view_blocking("/keyterms", term.as_deref().map(str::trim).filter(|t| !t.is_empty()).map(|t| format!("add={}", polish_call::encode_alnum(t))), None, |url| {
            let _ = run::run_process("/usr/bin/open", &[url], None, std::time::Duration::from_secs(10), None);
        });
        return 0;
    }
    if args.first().is_some_and(|v| v == "stats") {
        return crate::keyterms::stats(args.iter().any(|x| x == "--json"));
    }
    // Without --file the chain is read as the app reads it (dictation-core layers::keyterm_lists).
    let chain = crate::config::resolved(dictation_core::layers::Kind::Keyterms);
    core_cli(dictation_core::cli::keyterms(args, Some(&chain), &mut stdin_all))
}

/// `dictation config path|check|effective|init|adopt` (dictation-core cli::config): the settings
/// folder ~/.config/dictation (DICTATION_CONFIG_DIR) and every customization the Mac reads.
fn config(a: &[String]) -> i32 {
    settings_cli(a, false)
}

/// `dictation add <kind> …` (dictation-core add): one entry as a file of its own in the settings folder.
fn add(a: &[String]) -> i32 {
    crate::config::refuse_live_in_tests(&crate::config::get().config_dir);
    settings_cli(a, true)
}

/// `dictation commit --source NAME`: the person's own edits in the settings clone, committed and pushed.
fn commit(a: &[String]) -> i32 {
    crate::config::refuse_live_in_tests(&crate::config::get().config_dir);
    settings_cli_with(a, Some(true))
}

fn settings_cli(a: &[String], add: bool) -> i32 {
    settings_cli_with(a, add.then_some(false))
}

/// The settings CLI's host; `run`: None config, Some(false) add, Some(true) commit.
fn settings_cli_with(a: &[String], run: Option<bool>) -> i32 {
    use dictation_core::layers::{Kind, Merged};
    let cfg = crate::config::get();
    if a.first().is_some_and(|v| v == "adopt" || v == "init") {
        crate::config::refuse_live_in_tests(&cfg.config_dir);
    }
    let typed = |k: Kind, m: &Merged| -> Option<Result<String, String>> {
        match k {
            Kind::Snippets => Some(crate::snippets::parse_document(&m.text).map(|v| format!("{v:#?}")).map_err(|e| dictation_core::layers::parser_problem(m, &e).to_string())),
            Kind::Hotkeys => Some(crate::hotkeys::parse(&m.text, false).map(|v| format!("{v:#?}")).map_err(|e| dictation_core::layers::parser_problem(m, &e).to_string())),
            _ => None,
        }
    };
    if a.first().is_some_and(|v| v == "state" || v == "folder" && a.get(1).is_some_and(|w| w == "set" || w == "reset")) {
        crate::config::refuse_live_in_tests(&cfg.state_dir);
    }
    let home = crate::config::home(); // `~/` in config.toml [files] and in a stored settings folder
    let host = dictation_core::cli::ConfigHost {
        dir: cfg.config_dir.clone(),
        source: cfg.config_source,
        state: cfg.state_dir.clone(),
        home,
        computer: crate::config::computer(),
        state_files: &crate::config::STATE_FILES,
        kinds: &Kind::ALL,
        resolve: &crate::config::resolved,
        typed: &typed,
        config: dictation_core::layers::FolderConfig::load_for(&cfg.config_dir, crate::config::KNOWN, &crate::config::computer()).map(|c| c.warnings),
        folder: dictation_core::layers::FolderConfig::load_for(&cfg.config_dir, crate::config::KNOWN, &crate::config::computer()).unwrap_or_default(),
        now: dictation_core::time::rfc3339_utc(dictation_core::time::Clock::now_unix_ms(&dictation_core::time::SystemClock)),
    };
    if run == Some(true) {
        return core_cli(dictation_core::cli::commit_command(a, &host));
    }
    if run == Some(false) {
        let mut stdin = || {
            use std::io::Read;
            let mut b = Vec::new();
            std::io::stdin().read_to_end(&mut b).map(|_| b)
        };
        return core_cli(dictation_core::cli::add_command(a, &host, &mut stdin));
    }
    core_cli(dictation_core::cli::config(a, &host))
}

pub fn run(mut args: Vec<String>) -> i32 {
    sys::ignore_sigpipe();
    // `--config-dir DIR`: the settings folder for this run (before anything reads the settings).
    if let Some(d) = dictation_core::cli::take_config_dir(&mut args) {
        std::env::set_var(dictation_core::folders::ENV, d);
    }
    let a = &args[1..];
    if a.len() == 1 && (a[0] == "--version" || a[0] == "version") {
        return match daemon::version() {
            Some(v) => {
                println!("{} {v}", dictation_core::brand::identity::NAME); // the command name (brand.toml), never a typed one
                0
            }
            None => {
                eprintln!("this binary's embedded Info.plist has no CFBundleShortVersionString");
                70
            }
        };
    }
    if a.len() == 1 && a[0] == "--menu-helper" {
        return menu_helper::run_helper();
    }
    if a.first().is_some_and(|x| x == "--pick-folder") && a.len() <= 2 {
        return folder_pick::run_helper(a.get(1).map(String::as_str));
    }
    if a.len() == 1 && a[0] == "--rename-helper" {
        return rename::run_helper();
    }
    #[cfg(feature = "local-asr")]
    if a.first().is_some_and(|x| x == "--engine-window") {
        return engine_window::run_helper(&a[1..]);
    }
    if a.len() == 1 && a[0] == "--keyterms-panel" {
        return keyterm_panel::run_helper();
    }
    if a.iter().any(|x| x == "--clipboard-keeper") {
        keeper::run_keeper(a.iter().position(|x| x == "--pasteboard").and_then(|i| a.get(i + 1)).map(String::as_str));
    }
    if a.first().map(String::as_str) == Some("--self-test-dictation") {
        return self_test::run(a);
    }
    if a.iter().any(|x| x == "--transcribe-file") {
        return transcribe_cli::run(a);
    }
    match a.first().map(String::as_str) {
        Some("snippets") => return snippets_cli::cli(&a[1..]),
        Some("hotkeys") => return hotkeys::cli(&a[1..]),
        Some("trackpad") => return trackpad::cli(&a[1..]),
        Some("custom-spelling") => return custom_spelling(&a[1..]),
        Some("orca-speech") => return orca_speech::cli(&a[1..]),
        Some("keyterms") => return keyterms(&a[1..]),
        Some("gpt-dictate") => return gpt_dictate(&a[1..]),
        Some("polish") => return polish_call::cli(&a[1..]),
        Some("signin") => return signin(&a[1..]),
        Some("display-name") => return name::cli(&a[1..]),
        Some("config") => return config(&a[1..]),
        Some("add") => return add(&a[1..]),
        Some("commit") => return commit(&a[1..]),
        Some("app") => return app_bundle::cli(&a[1..]),
        #[cfg(feature = "local-asr")]
        Some("local-engine") => return local_engine::cli(&a[1..]),
        _ => {}
    }
    if a.len() == 2 && a[0] == "--permissions-report" {
        return app_bundle::permissions_report(&a[1]);
    }
    if let Some(code) = probes::dispatch(a) {
        return code;
    }
    if let Some(first) = a.first() {
        eprintln!("{}: unexpected argument {first} (the daemon takes none)", dictation_core::brand::identity::NAME);
        return 64;
    }
    // The app bundle: launchd's agent is the resident bridge (its log opened here, as launchd's
    // StandardErrorPath does for the bare install); opened from Finder, it is the setup (app_bundle.rs).
    if app_bundle::is_agent() {
        app_bundle::redirect_log();
    } else if app_bundle::bundle_root().is_some() {
        return app_bundle::setup();
    }
    daemon::run()
}
