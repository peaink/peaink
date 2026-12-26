//! Every environment variable and default the shell reads, in one place, read once. The names
//! and defaults are the Swift bridge's, so a test that sets one for the bridge sets it here too.

use dictation_core::layers::{FolderConfig, Kind, Resolved};
use std::path::PathBuf;
use std::sync::OnceLock;

pub struct Config {
    /// `DICTATION_GPT_TAP_MAX_HOLD_S`: the longest press that still counts as a tap.
    pub tap_max_hold_s: f64,
    /// `DICTATION_GPT_TAP_MAX_GAP_S`: the longest gap between the taps of a double tap.
    pub tap_max_gap_s: f64,
    /// `DICTATION_TAKEOVER_RETURN_DELAY_S`: between the Cmd+V and the Return.
    pub return_delay_s: f64,
    /// The settings folder (dictation-core folders): `DICTATION_CONFIG_DIR`, else the app's setting
    /// (`settings-folder` in the state folder), else ~/.config/dictation. A scratch copy points the
    /// variable at a folder of its own, so it never reads or writes the live bridge's.
    pub config_dir: PathBuf,
    /// Who chose `config_dir`, and a setting that could not be used (logged at start).
    pub config_source: dictation_core::folders::Source,
    pub config_problem: Option<String>,
    /// `DICTATION_STATE_DIR`, else the install folder ~/Library/Application Support/dictation: the app's
    /// own files (the ChatGPT sign-in `chatgpt/`, the speech endpoint's `orca-speech-key`, adopt's record,
    /// the settings-folder setting, the footprint watchdog's stamp), never the settings folder's. A
    /// scratch copy points it at its own folder.
    pub state_dir: PathBuf,
}

impl Config {
    fn from_env() -> Self {
        let num = |k: &str, d: f64| dictation_core::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
        let state_dir = dictation_core::env::var_os("DICTATION_STATE_DIR").map(PathBuf::from).unwrap_or_else(|| live_home("Library/Application Support/dictation"));
        let folder = match dictation_core::env::var_os(dictation_core::folders::ENV).filter(|v| !v.is_empty()) {
            // The variable alone: no default is computed, so a scratch copy never touches the live folder.
            Some(d) => dictation_core::folders::SettingsFolder { dir: d.into(), source: dictation_core::folders::Source::Env, problem: None },
            None => dictation_core::folders::resolve(None, &state_dir, live(".config/dictation"), &home()),
        };
        Config {
            tap_max_hold_s: num("DICTATION_GPT_TAP_MAX_HOLD_S", 0.25),
            tap_max_gap_s: num("DICTATION_GPT_TAP_MAX_GAP_S", 0.35),
            return_delay_s: num("DICTATION_TAKEOVER_RETURN_DELAY_S", 0.4),
            state_dir,
            config_dir: folder.dir,
            config_source: folder.source,
            config_problem: folder.problem,
        }
    }
}

impl Config {
    /// ~/.local/state/dictation (hit ledgers, the corpus; DICTATION_LOCAL_STATE_DIR for a scratch copy).
    pub fn local_state_dir(&self) -> PathBuf {
        dictation_core::env::var_os("DICTATION_LOCAL_STATE_DIR").map(PathBuf::from).unwrap_or_else(|| live(".local/state/dictation"))
    }

    pub fn custom_spelling_hits_file(&self) -> PathBuf {
        self.local_state_dir().join("custom-spelling-hits.json")
    }

    pub fn keyterm_hits_file(&self) -> PathBuf {
        dictation_core::env::var_os("DICTATION_KEYTERM_HITS_FILE").map(PathBuf::from).unwrap_or_else(|| self.local_state_dir().join("keyterm-hits.json"))
    }

    /// The bridge's log (`DICTATION_LOG_PATH`, else ~/Library/Logs/dictation.log).
    pub fn log_file(&self) -> PathBuf {
        dictation_core::env::var_os("DICTATION_LOG_PATH").map(PathBuf::from).unwrap_or_else(|| live_home("Library/Logs/dictation.log"))
    }

    /// The person's snippets.toml (the editor and the reconcile's file; the expander layers the
    /// built-in snippets under it): `DICTATION_SNIPPETS_FILE`, else `[files]`, else the folder's.
    pub fn snippets_file(&self) -> PathBuf {
        resolved(Kind::Snippets).own()
    }

    /// The person's custom-spelling.toml, found the same way.
    pub fn custom_spelling_file(&self) -> PathBuf {
        resolved(Kind::CustomSpelling).own()
    }
}

/// The Mac's own keys in config.toml, beside `[builtin]` and `[files]` (dictation-core layers):
/// `[delivery]`, where a dictation or a snippet goes when it leaves this Mac (2026-12-01: the hosts
/// came out of the code; none is set by default, and a tier with no host is skipped); `[pill]`; and
/// `[gpt_proxy]`, the transcription proxy (dictation-core's `chatgpt::proxy`).
#[cfg(not(feature = "local-asr"))]
pub const KNOWN: dictation_core::layers::Known = dictation_core::layers::Known {
    scalars: &[],
    tables: &[("delivery", &["sway_host", "windows_target", "windows_queue"]), (dictation_core::placement::TABLE, dictation_core::placement::FIELDS), (dictation_core::chatgpt::proxy::TABLE, dictation_core::chatgpt::proxy::FIELDS), (dictation_core::layers::ORCA_SPEECH_TABLE, &["port"])],
};
/// The same, and the local engine's `[engine]` table (feature `local-asr`; a public build calls it an unknown key).
#[cfg(feature = "local-asr")]
pub const KNOWN: dictation_core::layers::Known = dictation_core::layers::Known {
    scalars: &[],
    tables: &[("delivery", &["sway_host", "windows_target", "windows_queue"]), (dictation_core::placement::TABLE, dictation_core::placement::FIELDS), (dictation_core::chatgpt::proxy::TABLE, dictation_core::chatgpt::proxy::FIELDS), (dictation_core::layers::ORCA_SPEECH_TABLE, &["port"]), (dictation_core::local_asr::choice::TABLE, dictation_core::local_asr::choice::FIELDS)],
};

/// The speech endpoint's port: `DICTATION_ORCA_SPEECH_PORT`, else config.toml's `[orca_speech] port` (an integer or a
/// string; 0 is off; item 805: an app's agent never sees a bare install's plist, so the off switch lives here), else
/// the default. `Err` names a value that is not a port (the daemon then stays off rather than guess).
pub fn orca_speech_port() -> Result<Option<u16>, String> {
    if dictation_core::env::var_os("DICTATION_ORCA_SPEECH_PORT").is_some() {
        return Ok(dictation_core::speech_server::port());
    }
    let f = folder();
    port_setting(f.extra.get(dictation_core::layers::ORCA_SPEECH_TABLE).and_then(|t| t.get("port")))
}

/// Whether config.toml names `[orca_speech] port` at all (a scratch copy listens only on a port it was given).
pub fn orca_speech_port_named() -> bool {
    folder().extra.get(dictation_core::layers::ORCA_SPEECH_TABLE).and_then(|t| t.get("port")).is_some()
}

/// `[orca_speech] port`'s value read: absent is the default port, 0 off.
fn port_setting(v: Option<&toml::Value>) -> Result<Option<u16>, String> {
    let Some(v) = v else { return Ok(Some(dictation_core::speech_server::DEFAULT_PORT)) };
    let n = v.as_integer().or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()));
    match n.and_then(|n| u16::try_from(n).ok()) {
        Some(0) => Ok(None),
        Some(p) => Ok(Some(p)),
        None => Err(format!("[orca_speech] port = {v} is not a port number (0 to 65535)")),
    }
}

#[cfg(test)]
mod orca_speech_port_tests {
    use super::port_setting;

    #[test]
    fn the_port_setting_reads_integers_and_strings_and_zero_is_off() {
        let v = |t: &str| toml::from_str::<toml::Table>(&format!("port = {t}")).unwrap()["port"].clone();
        assert_eq!(port_setting(None), Ok(Some(dictation_core::speech_server::DEFAULT_PORT)));
        assert_eq!(port_setting(Some(&v("0"))), Ok(None));
        assert_eq!(port_setting(Some(&v("\"0\""))), Ok(None), "adopt writes it as a string");
        assert_eq!(port_setting(Some(&v("47700"))), Ok(Some(47700)));
        assert!(port_setting(Some(&v("70000"))).is_err());
        assert!(port_setting(Some(&v("\"off\""))).is_err());
    }
}

/// The Windows receiver's queue folder, the same default as the Windows binary's (config.rs there).
pub const WINDOWS_QUEUE_DEFAULT: &str = "C:/ProgramData/dictation/queue";

/// A `[delivery]` value: its environment override (tests, a scratch copy), else config.toml's; an
/// empty value is unset.
fn delivery(env: &str, key: &str) -> Option<String> {
    if let Ok(v) = dictation_core::env::var(env) {
        return Some(v).filter(|v| !v.trim().is_empty());
    }
    folder().extra.get("delivery").and_then(|d| d.get(key)).and_then(|v| v.as_str()).map(str::to_string).filter(|v| !v.trim().is_empty())
}

/// The ssh host whose sway session a dictation or snippet is typed into while the Synergy pointer
/// is on it (`DICTATION_SWAY_HOST`, else `[delivery] sway_host`). None: the sway tier is off.
pub fn sway_host() -> Option<String> {
    delivery("DICTATION_SWAY_HOST", "sway_host")
}

/// The ssh target of the Windows typing receiver the TigerVNC tier sends to
/// (`DICTATION_WINDOWS_SSH_TARGET`, else `[delivery] windows_target`). None: that tier types ASCII
/// through System Events or uses the clipboard, as when the receiver is unreachable.
pub fn windows_target() -> Option<String> {
    delivery("DICTATION_WINDOWS_SSH_TARGET", "windows_target")
}

/// The receiver's queue folder on that PC (`[delivery] windows_queue`, else the Windows default).
pub fn windows_queue() -> String {
    delivery("DICTATION_WINDOWS_QUEUE", "windows_queue").unwrap_or_else(|| WINDOWS_QUEUE_DEFAULT.into())
}

static FOLDER: std::sync::Mutex<dictation_core::kept::Kept<FolderConfig>> = std::sync::Mutex::new(dictation_core::kept::Kept::new());

/// The settings folder's config.toml with this Mac's overlays (`hosts/<computer>.toml`, its drop-ins,
/// `config.local.toml`), read again when one changes; a broken edit keeps the last good one (none
/// yet: the defaults) and is logged once with its file:line:column.
pub fn folder() -> std::sync::Arc<FolderConfig> {
    let (dir, me) = (get().config_dir.clone(), computer());
    let (v, e) = dictation_core::kept::get_or_keep(&FOLDER, &FolderConfig::layer_paths(&dir, &me), || FolderConfig::load_for(&dir, KNOWN, &me));
    if let Some(p) = e {
        report(&format!("[config] *** {p} -- keeping the last good settings ***"));
    }
    let v = v.unwrap_or_default();
    static WARNED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    let mut seen = WARNED.lock().unwrap_or_else(|e| e.into_inner());
    if *seen != v.warnings {
        for w in &v.warnings {
            report(&format!("[config] {w}"));
        }
        seen.clone_from(&v.warnings);
    }
    v
}

/// Where `kind` comes from on this Mac: an environment override (the exact file), else
/// config.toml, else the settings folder; the built-in entries underneath unless turned off.
pub fn resolved(kind: Kind) -> Resolved {
    dictation_core::layers::resolve(kind, &get().config_dir, &home(), &folder(), &|v| dictation_core::env::var_os(v).filter(|x| !x.is_empty()).map(PathBuf::from))
}

/// The bridge's log on the Mac; stderr elsewhere (the crate's unit tests).
pub fn report(line: &str) {
    #[cfg(target_os = "macos")]
    crate::mac::counters::log(line);
    #[cfg(not(target_os = "macos"))]
    eprintln!("{line}");
}

/// A folder under HOME that the live app owns, so a test never reaches it ([`refuse_live_in_tests`]).
pub fn live(rel: &str) -> PathBuf {
    let p = home().join(rel);
    refuse_live_in_tests(&p);
    p
}

/// A path under HOME that only the live bridge writes (its install folder, its log).
pub fn live_home(rel: &str) -> PathBuf {
    let p = home().join(rel);
    refuse_live_in_tests(&p);
    p
}

/// Set by inkwire/tool/lib/test-scratch.sh, which every Mac test and gate sources (2026-12-01).
pub const NO_LIVE_ENV: &str = "DICTATION_TEST_NO_LIVE_DIRS";
/// The exit code of a test process that reached a live folder (EX_CONFIG).
pub const LIVE_REFUSED: i32 = 78;

/// The line a test process stops with when it reaches `p`, a path under the live bridge's HOME, or
/// None: outside a test, or when `p` is not under the account's own home `account` (a suite that runs
/// the binary under a throwaway HOME may write there). Pure, for the unit test.
pub fn live_refusal(in_test: bool, p: &std::path::Path, account: &std::path::Path) -> Option<String> {
    (in_test && p.starts_with(account)).then(|| format!("dictation: refusing the live folder {} under a test ({NO_LIVE_ENV} is set): the test left its DICTATION_* scratch override unset (tool/lib/test-scratch.sh)", p.display()))
}

/// The account's own home from the user database, never HOME (a test may point HOME anywhere).
/// `DICTATION_TEST_ACCOUNT_HOME` stands in for it under a test, so tool/test-scratch-folders.sh can
/// prove the refusal under a throwaway HOME.
fn account_home() -> PathBuf {
    if let Some(h) = dictation_core::env::var_os("DICTATION_TEST_ACCOUNT_HOME") {
        return h.into();
    }
    // SAFETY: getpwuid's record is read at once, before any other call could reuse it.
    unsafe {
        let pw = libc::getpwuid(libc::getuid());
        if pw.is_null() || (*pw).pw_dir.is_null() {
            return home();
        }
        PathBuf::from(std::ffi::CStr::from_ptr((*pw).pw_dir).to_string_lossy().into_owned())
    }
}

/// Mac tests wrote into the live folders until the switch to the neutral names (2026-12-01): its first run on a
/// developer's Mac was refused because ~/Library/Caches/com.vanjobber.dictation and ~/.local/state/dictation already
/// held test files. Under a test every default that resolves to a live folder now stops the
/// process (exit 78) instead of writing there, so a missed override fails its suite at once.
pub fn refuse_live_in_tests(p: &std::path::Path) {
    if dictation_core::env::var_os(NO_LIVE_ENV).is_none_or(|v| v.is_empty()) {
        return;
    }
    if let Some(line) = live_refusal(true, p, &account_home()) {
        eprintln!("{line}");
        std::process::exit(LIVE_REFUSED);
    }
}

pub fn home() -> PathBuf {
    dictation_core::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

/// The app's own files that builds before 2026-12-02 wrote into the settings folder; the state move
/// (dictation-core folders::move_state) takes them to the state folder at the bridge's start.
pub const STATE_FILES: [&str; 3] = ["chatgpt", "orca-speech-key", dictation_core::folders::ADOPT_RECORD];

/// This Mac's short name (`DICTATION_HOST` for a test), the host overlays' file name.
pub fn computer() -> String {
    dictation_core::folders::computer_name(dictation_core::env::var("DICTATION_HOST").ok())
}

pub fn get() -> &'static Config {
    static C: OnceLock<Config> = OnceLock::new();
    C.get_or_init(Config::from_env)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_test_process_is_refused_every_live_folder_and_nothing_else_is() {
        let (account, p) = (std::path::Path::new("/Users/example"), std::path::Path::new("/Users/example/.local/state/dictation"));
        let line = live_refusal(true, p, account).expect("refused under a test");
        assert!(line.contains("/Users/example/.local/state/dictation") && line.contains(NO_LIVE_ENV), "{line}");
        assert_eq!(live_refusal(false, p, account), None, "the live bridge is never refused");
        assert_eq!(live_refusal(true, std::path::Path::new("/tmp/t/home/.local/state/dictation"), account), None, "a throwaway HOME is not the live bridge's");
        assert_eq!(live_refusal(true, std::path::Path::new("/Users/example-two/.config/dictation"), account), None, "a path is compared by components");
    }
}
