//! The one place settings and paths are resolved (env override > config.toml > default).
//!
//! State lives in `%LOCALAPPDATA%\dictation\` (DICTATION_STATE_DIR overrides). The settings
//! folder is that same folder unless DICTATION_CONFIG_DIR or the app's setting (`settings-folder` here,
//! `dictation config folder set DIR`) names another (dictation-core folders); the person's files are read
//! from the settings folder, the app writes only here:
//!   config.toml       optional settings (below)             (settings folder)
//!   custom-spelling.toml   optional, the Mac's format       (settings folder)
//!   polish.toml       the polish styles (none: the built-in) (settings folder)
//!   display-name      the name the pill shows               (settings folder)
//!   settings-folder   the app's settings-folder setting
//!   polish-selection.json  the polish style and model picked (the pill's menu, Alt+digit)
//!   pill.json         the pill's remembered spot, where it was last dragged (`pill_spot`)
//!   chatgpt\auth.json.dpapi the ChatGPT sign-in, sealed with DPAPI for this user (dictation-core's
//!                     SealedFileStore; signin-pending.json.dpapi and auth.json.lock beside it)
//!   recordings\       a dictation's WAV while it is transcribed; kept 7 days on failure
//!   dictation.log      lifecycle lines and lengths, never transcript text
//! The receiver's queue, where a Mac's dictations arrive: C:\ProgramData\dictation\queue (DICTATION_QUEUE_DIR
//! overrides; the Mac's `[delivery] windows_queue` names the same folder).
//!
//! THE TEST HOOK (validate-live's scratch resident, 2026-11-29; the Mac's
//! DICTATION_TEST_TAGGED_TRIGGERS + DICTATION_INPUT_DEVICE). Inert unless the process that starts
//! inkwire sets it; the resident's scheduled task never does.
//!   DICTATION_TEST_TAGGED_TRIGGERS=1  the hook takes only keys carrying OUR_EXTRA, the tag every
//!                     installed resident ignores, so a second, scratch resident answers to the
//!                     harness's keys and never to the person's, and the live one never to the
//!                     harness's. Needs its own DICTATION_STATE_DIR (never the live folder); the
//!                     receiver is off (sounds follow its config.toml, which validate-live copies
//!                     from the person's); the single-instance mutex and the message
//!                     window are its own; the ChatGPT sign-in is the live folder's, read only
//!                     (no refresh, no write, no lock: a refresh here would spend the refresh
//!                     token the live resident holds).
//!   DICTATION_TEST_INPUT_WAV=<file>   with the above only: the recorder reads this 16 kHz mono
//!                     16-bit WAV at real-time pace instead of the microphone (silence after
//!                     its end), so a dictation runs end to end with nothing played aloud.

use dictation_win::hotkey::{parse_hotkey, Hotkey};
use dictation_core::chatgpt::store::{Item, SecretStore, StoreError};
use dictation_core::chatgpt::Endpoints;
use serde::Deserialize;
use std::path::PathBuf;

/// The settings in config.toml, each optional (a missing key keeps its default). An unknown key,
/// and a key whose value is wrong, are reported (file:line:column) and the rest still apply: a
/// typo never stops the resident (2026-12-01, the settings folder; until then deny_unknown_fields).
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The dictation key: "auto" (the Copilot key and a Right Ctrl double tap), "copilot",
    /// "rctrl", "ralt", "menu", "scrolllock", "pause" (comma-joined), or a chord such as
    /// "ctrl+alt+d" (inkwire-win's hotkey.rs).
    pub hotkey: String,
    /// A recording stops by itself here; ChatGPT's transcribe takes about 1,400 s per request.
    pub max_seconds: u32,
    /// A shorter recording (a stray press) is thrown away.
    pub min_seconds: f32,
    /// Windows' own "Speech On" / "Speech Off" / "Speech Misrecognition" sounds.
    pub sounds: bool,
    /// The pill near the bottom of the screen (recording, transcribing, errors).
    pub pill: bool,
    /// Between dictations the pill stays as a slim strip naming the polish style; a click opens
    /// the "Polish styles" menu. Off: the pill shows only while a dictation runs.
    pub pill_idle: bool,
    /// Between dictations, Ctrl+Alt+1-9 and Ctrl+Alt+0 pick the next dictation's polish style
    /// (RegisterHotKey; 2026-11-29), unless an installed keyboard layout types a character with
    /// Ctrl+Alt+digit (AltGr): then the idle strip offers its click only, and says so.
    pub idle_style_keys: bool,
    /// Wait after setting the clipboard and after the paste chord (ms).
    pub paste_settle_ms: u64,
    /// Failed recordings are kept this long for a retry with `dictation transcribe`.
    pub keep_failed_days: u64,
    /// Receive dictations sent from the Mac into the queue folder.
    pub receiver: bool,
    /// What is uploaded: "opus" (Ogg Opus at 32 kb/s, encoded while recording; about an
    /// eighth of the WAV's bytes, the format the Mac's long recordings use) or "wav" (the
    /// recording as it is). The WAV is always kept until the transcript is in.
    pub upload: Upload,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Upload {
    Opus,
    Wav,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            hotkey: "auto".into(),
            max_seconds: 1380,
            min_seconds: 0.6,
            sounds: true,
            pill: true,
            pill_idle: true,
            idle_style_keys: true,
            paste_settle_ms: 200,
            keep_failed_days: 7,
            receiver: true,
            upload: Upload::Opus,
        }
    }
}

/// config.toml's settings keys (beside `[builtin]` and `[files]`, dictation-core layers).
pub const SETTING_KEYS: &[&str] = &["hotkey", "max_seconds", "min_seconds", "sounds", "pill", "pill_idle", "idle_style_keys", "paste_settle_ms", "keep_failed_days", "receiver", "upload"];

#[derive(Debug, Clone)]
pub struct Config {
    pub settings: Settings,
    /// config.toml's `[builtin]` and `[files]` (where custom spelling, keyterms and polish come from).
    pub folder: dictation_core::layers::FolderConfig,
    /// What config.toml got wrong, each with its file:line:column; the rest applied. Logged at start.
    pub problems: Vec<String>,
    pub hotkey: Hotkey,
    /// The app's own files: the sign-in, recordings, the log, the picked polish style, the model cache
    /// and the settings-folder setting.
    pub state_dir: PathBuf,
    /// The settings folder (dictation-core folders): `DICTATION_CONFIG_DIR`, else the app's setting
    /// (`settings-folder` in the state folder), else the state folder itself (Windows' one folder until
    /// the runtime-names step). A chosen folder holds only the person's files.
    pub settings_dir: PathBuf,
    pub settings_source: dictation_core::folders::Source,
    pub queue_dir: PathBuf,
    /// ChatGPT's servers (DICTATION_TRANSCRIBE_URL, DICTATION_REFRESH_URL, DICTATION_AUTH_ISSUER
    /// override them, the same variables on every platform).
    pub endpoints: Endpoints,
    /// The scratch resident's test hook (module header); inert by default.
    pub test: TestHook,
}

/// DICTATION_TEST_TAGGED_TRIGGERS and DICTATION_TEST_INPUT_WAV, checked (module header).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TestHook {
    /// Only keys tagged OUR_EXTRA start, stop or style a dictation.
    pub tagged_triggers: bool,
    /// The recorder reads this WAV instead of the microphone.
    pub input_wav: Option<PathBuf>,
}

impl TestHook {
    /// From the environment (`get`), for a resident whose state folder is `state_dir` and whose
    /// live folder (no DICTATION_STATE_DIR) is `live_dir`. Refused, never silently ignored: a WAV
    /// without tagged triggers, and tagged triggers in the live folder.
    pub fn from_env(get: &dyn Fn(&str) -> Option<String>, state_dir: &std::path::Path, live_dir: &std::path::Path) -> Result<TestHook, String> {
        let tagged = get("DICTATION_TEST_TAGGED_TRIGGERS").as_deref() == Some("1");
        let wav = get("DICTATION_TEST_INPUT_WAV").filter(|v| !v.trim().is_empty()).map(PathBuf::from);
        if wav.is_some() && !tagged {
            return Err("DICTATION_TEST_INPUT_WAV needs DICTATION_TEST_TAGGED_TRIGGERS=1 (a scratch resident under validate-live)".into());
        }
        if tagged && same_dir(state_dir, live_dir) {
            return Err("DICTATION_TEST_TAGGED_TRIGGERS needs a scratch DICTATION_STATE_DIR, never the live state folder".into());
        }
        if let Some(w) = &wav {
            if !w.is_file() {
                return Err(format!("DICTATION_TEST_INPUT_WAV: no file at {}", w.display()));
            }
        }
        Ok(TestHook { tagged_triggers: tagged, input_wav: wav })
    }
}

fn same_dir(a: &std::path::Path, b: &std::path::Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(x), Ok(y)) => x == y,
        _ => a.to_string_lossy().trim_end_matches(['\\', '/']).eq_ignore_ascii_case(b.to_string_lossy().trim_end_matches(['\\', '/'])),
    }
}

/// A sign-in store that reads and never writes, removes or locks: the scratch resident's view
/// of the live sign-in (a refresh needs the lock, so it never happens from this process).
pub struct ReadOnly(pub Box<dyn SecretStore>);

impl SecretStore for ReadOnly {
    fn read(&self, item: Item) -> Result<Option<Vec<u8>>, StoreError> {
        self.0.read(item)
    }
    fn write(&self, _: Item, _: &[u8]) -> Result<(), StoreError> {
        Err(StoreError::Lock("read-only sign-in (DICTATION_TEST_TAGGED_TRIGGERS=1)".into()))
    }
    fn remove(&self, _: Item) -> Result<(), StoreError> {
        Err(StoreError::Lock("read-only sign-in (DICTATION_TEST_TAGGED_TRIGGERS=1)".into()))
    }
    fn with_lock(&self, _: &mut dyn FnMut()) -> Result<(), StoreError> {
        Err(StoreError::Lock("read-only sign-in (DICTATION_TEST_TAGGED_TRIGGERS=1): no refresh from a scratch resident".into()))
    }
    fn location(&self, item: Item) -> String {
        self.0.location(item)
    }
}

pub const USER_AGENT: &str = "dictation (Windows)";
/// Ends every ChatGPT error that needs a new sign-in.
pub const LOGIN_HINT: &str = "sign in again: dictation gpt-dictate login";

fn env(name: &str) -> Option<String> {
    dictation_core::env::var(name).ok().filter(|v| !v.is_empty())
}

/// ChatGPT's servers, each replaced by `DICTATION_TRANSCRIBE_URL`, `DICTATION_REFRESH_URL` or
/// `DICTATION_AUTH_ISSUER` when set (the black-box tests' fake ChatGPT), and proxy mode: the
/// `DICTATION_GPT_PROXY_URL` and `DICTATION_GPT_PROXY_KEY_FILE` pair, else config.toml's
/// `[gpt_proxy]` (dictation-core's `chatgpt::proxy`; on Windows the key file keeps its folder's ACL,
/// so it belongs in the person's own profile, as the sign-in does). The core reads no environment;
/// this CLI does.
fn endpoints_for(proxy: dictation_core::chatgpt::proxy::Proxy) -> Endpoints {
    let d = Endpoints::default();
    Endpoints {
        transcribe_url: env("DICTATION_TRANSCRIBE_URL").unwrap_or(d.transcribe_url),
        refresh_url: env("DICTATION_REFRESH_URL").unwrap_or(d.refresh_url),
        auth_issuer: env("DICTATION_AUTH_ISSUER").unwrap_or(d.auth_issuer),
        proxy,
    }
}

impl Config {
    pub fn state_dir() -> PathBuf {
        if let Some(d) = env("DICTATION_STATE_DIR") {
            return PathBuf::from(d);
        }
        Self::live_state_dir()
    }

    /// The resident's own folder, whatever DICTATION_STATE_DIR says: `%LOCALAPPDATA%\dictation`.
    pub fn live_state_dir() -> PathBuf {
        env("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join(dictation_core::identity_name!())
    }

    pub fn load() -> Result<Config, String> {
        let mut c = Self::load_from(Self::state_dir())?;
        c.test = TestHook::from_env(&env, &c.state_dir, &Self::live_state_dir())?;
        c.apply_test_hook();
        Ok(c)
    }

    /// A scratch resident hears nothing from the Mac (the live resident's receiver owns the queue).
    pub fn apply_test_hook(&mut self) {
        if self.test.tagged_triggers {
            self.settings.receiver = false;
        }
    }

    /// The settings in `state_dir` (tests point it at a temporary folder). Never fails on the file:
    /// a broken file is all defaults, a wrong key keeps its default, and each problem is in
    /// `problems` (the resident logs them).
    pub fn load_from(state_dir: PathBuf) -> Result<Config, String> {
        let chosen = dictation_core::folders::resolve(env(dictation_core::folders::ENV).map(PathBuf::from), &state_dir, state_dir.clone(), &Self::home_or(&state_dir));
        let (settings, folder, mut problems, loaded) = Self::settings_from(&chosen.dir);
        problems.extend(chosen.problem);
        let home = Self::home_or(&state_dir);
        let proxy = dictation_core::chatgpt::proxy::Proxy::resolve_loaded(&env, loaded.map(|()| &folder.extra), &chosen.dir, &home);
        let hotkey = parse_hotkey(&settings.hotkey)?;
        Ok(Config {
            hotkey,
            state_dir,
            settings_dir: chosen.dir,
            settings_source: chosen.source,
            queue_dir: env("DICTATION_QUEUE_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(concat!(r"C:\ProgramData\", dictation_core::identity_name!(), r"\queue"))),
            endpoints: endpoints_for(proxy),
            settings,
            folder,
            problems,
            test: TestHook::default(),
        })
    }

    /// `[pill] placement` as written (None: not set, or a wrong value, reported in `problems`).
    pub fn placement(&self) -> Option<dictation_core::placement::Placement> {
        dictation_core::placement::from_extra(&self.folder.extra).ok().flatten()
    }

    /// The user's home folder (`USERPROFILE`, else `HOME`), else `fallback`.
    pub fn home_or(fallback: &std::path::Path) -> PathBuf {
        env("USERPROFILE").or_else(|| env("HOME")).map(PathBuf::from).unwrap_or_else(|| fallback.to_path_buf())
    }

    /// This PC's short name (`DICTATION_HOST` for a test, else `COMPUTERNAME`), the host overlays' file name.
    pub fn computer() -> String {
        dictation_core::folders::computer_name(env("DICTATION_HOST").or_else(|| env("COMPUTERNAME")))
    }

    /// config.toml read key by key: each setting checked on its own, so one wrong value costs only
    /// that setting.
    /// config.toml with this PC's overlays as it is on disk now (the engine's screen reads its choice again after a
    /// write; the resident reads it at each dictation through `folder`).
    #[cfg(feature = "local-asr")]
    pub fn folder_now(&self) -> dictation_core::layers::FolderConfig {
        Self::settings_from(&self.settings_dir).1
    }

    fn settings_from(state_dir: &std::path::Path) -> (Settings, dictation_core::layers::FolderConfig, Vec<String>, Result<(), String>) {
        use dictation_core::layers::{problem_at_key, FolderConfig, Known};
        use dictation_core::chatgpt::proxy;
        // config.toml with this PC's overlays (hosts\<computer>.toml, its drop-ins, config.local.toml).
        // The local engine's [engine] table is known only to a build with the feature (a public build calls it unknown).
        #[cfg(not(feature = "local-asr"))]
        let tables: &[(&str, &[&str])] = &[(proxy::TABLE, proxy::FIELDS)];
        #[cfg(feature = "local-asr")]
        let tables: &[(&str, &[&str])] = &[(proxy::TABLE, proxy::FIELDS), (dictation_core::local_asr::choice::TABLE, dictation_core::local_asr::choice::FIELDS)];
        let folder = match FolderConfig::load_for(state_dir, Known { scalars: SETTING_KEYS, tables }, &Self::computer()) {
            Ok(f) => f,
            Err(p) => return (Settings::default(), FolderConfig::default(), vec![format!("{p} (all settings at their defaults)")], Err(p.to_string())),
        };
        // A wrong value is placed at its line in the file it came from.
        let config_file = state_dir.join(dictation_core::layers::CONFIG_FILE).display().to_string();
        let at = |k: &str| {
            let file = folder.origins.get(k).cloned().unwrap_or_else(|| config_file.clone());
            let text = std::fs::read_to_string(&file).unwrap_or_default();
            (file, text)
        };
        let mut problems: Vec<String> = folder.warnings.clone();
        let mut good = toml::Table::new();
        // `[pill]` (item 184): the placement, the same table on every system. It sits beside the
        // older `pill = true|false` (whether the pill shows at all); a table means the pill shows.
        if let Some(toml::Value::Table(t)) = folder.extra.get(dictation_core::placement::TABLE) {
            for f in t.keys().filter(|f| !dictation_core::placement::FIELDS.contains(&f.as_str())) {
                problems.push(format!("{config_file}: unknown key `pill.{f}` (ignored)"));
            }
            if let Err(e) = dictation_core::placement::from_extra(&folder.extra) {
                let (file, text) = at(dictation_core::placement::TABLE);
                problems.push(dictation_core::layers::problem_at_table_key(&file, &text, dictation_core::placement::TABLE, dictation_core::placement::KEY, format!("{e} (front applies)")).to_string());
            }
        }
        for (k, v) in &folder.extra {
            // `[gpt_proxy]` is dictation-core's (chatgpt::proxy), read with the endpoints.
            if (k == dictation_core::placement::TABLE && v.is_table()) || k == proxy::TABLE {
                continue;
            }
            let one: toml::Table = [(k.clone(), v.clone())].into_iter().collect();
            match Settings::deserialize(toml::Value::Table(one)) {
                Ok(_) => {
                    good.insert(k.clone(), v.clone());
                }
                Err(e) => {
                    let (file, text) = at(k);
                    problems.push(problem_at_key(&file, &text, k, format!("{k}: {} (its default applies)", e.message().trim())).to_string())
                }
            }
        }
        let mut settings = Settings::deserialize(toml::Value::Table(good)).unwrap_or_default();
        let d = Settings::default();
        if settings.max_seconds < 5 || settings.max_seconds > 1400 {
            let (file, text) = at("max_seconds");
            problems.push(problem_at_key(&file, &text, "max_seconds", format!("max_seconds {} is outside 5..=1400 (its default {} applies)", settings.max_seconds, d.max_seconds)).to_string());
            settings.max_seconds = d.max_seconds;
        }
        if let Err(e) = parse_hotkey(&settings.hotkey) {
            let (file, text) = at("hotkey");
            problems.push(problem_at_key(&file, &text, "hotkey", format!("{e} (the default \"{}\" applies)", d.hotkey)).to_string());
            settings.hotkey = d.hotkey;
        }
        (settings, folder, problems, Ok(()))
    }

    /// Where `kind` comes from on this PC: an environment override (the exact file), else
    /// config.toml's `[files]`, else the settings folder; the built-in entries underneath unless
    /// `[builtin]` turns them off (the fleet does, for the files it ships).
    pub fn resolved(&self, kind: dictation_core::layers::Kind) -> dictation_core::layers::Resolved {
        dictation_core::layers::resolve(kind, &self.settings_dir, &Self::home_or(&self.state_dir), &self.folder, &|v| env(v).map(PathBuf::from))
    }

    /// The PC's ChatGPT sign-in: `chatgpt\auth.json.dpapi` and `signin-pending.json.dpapi`,
    /// sealed for this Windows user (an older build's plain `auth.json` is sealed at the first
    /// lock and removed), beside `auth.json.lock`. The host build (tests, conformance) keeps
    /// plain files.
    ///
    /// Under the test hook: the live folder's sign-in, read only (module header).
    pub fn token_store(&self) -> Box<dyn SecretStore> {
        // Proxy mode opens no sign-in at all (dictation-core's chatgpt::proxy).
        if self.endpoints.proxy.asked() {
            return Box::new(dictation_core::chatgpt::proxy::NoStore);
        }
        if self.test.tagged_triggers {
            return Box::new(ReadOnly(Self::store_at(Self::live_state_dir().join("chatgpt"))));
        }
        Self::store_at(self.state_dir.join("chatgpt"))
    }

    fn store_at(dir: PathBuf) -> Box<dyn SecretStore> {
        #[cfg(windows)]
        return Box::new(dictation_core::chatgpt::store::SealedFileStore::new(dir, Box::new(dictation_win::dpapi::Dpapi), crate::log::line));
        #[cfg(not(windows))]
        Box::new(dictation_core::chatgpt::store::FileStore::new(dir))
    }
    /// The PC's own custom-spelling.toml (the editor's file; dictations use it over the built-in spellings).
    pub fn custom_spelling_path(&self) -> PathBuf {
        self.resolved(dictation_core::layers::Kind::CustomSpelling).own()
    }
    /// The PC's own keyterms.toml (the fleet ships the Mac's `keyterms-common.toml` here).
    pub fn keyterms_path(&self) -> PathBuf {
        self.resolved(dictation_core::layers::Kind::Keyterms).own()
    }
    /// The PC's own polish.toml (the fleet ships the Mac's here; absent = the built-in polish styles).
    pub fn polish_path(&self) -> PathBuf {
        self.resolved(dictation_core::layers::Kind::Polish).own()
    }
    pub fn polish_selection_path(&self) -> PathBuf {
        self.state_dir.join("polish-selection.json")
    }
    /// The pill's own state: where the person dragged it (dictation-core `pill_spot`).
    pub fn pill_state_path(&self) -> PathBuf {
        self.state_dir.join("pill.json")
    }
    /// The polish request's URL (`DICTATION_POLISH_URL` for the tests' fake ChatGPT).
    pub fn polish_url(&self) -> String {
        env("DICTATION_POLISH_URL").unwrap_or_else(|| dictation_core::chatgpt::polish::DEFAULT_URL.to_string())
    }
    /// The cache of the account's model list (dictation-core's polish_models), beside polish.toml.
    pub fn polish_models_path(&self) -> PathBuf {
        self.state_dir.join(dictation_core::polish_models::CACHE_FILE)
    }
    /// The model list's URL (`DICTATION_POLISH_MODELS_URL`, else beside the polish URL, so the
    /// tests' fake ChatGPT answers it too).
    pub fn polish_models_url(&self) -> String {
        env("DICTATION_POLISH_MODELS_URL").unwrap_or_else(|| dictation_core::polish_models::list_url_for(&self.polish_url()))
    }
    pub fn recordings_dir(&self) -> PathBuf {
        self.state_dir.join("recordings")
    }
    pub fn log_path(&self) -> PathBuf {
        self.state_dir.join("dictation.log")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_validation() {
        let s: Settings = toml::from_str("").unwrap();
        assert_eq!(s.hotkey, "auto");
        assert!(s.pill_idle);
        assert!(s.idle_style_keys);
        assert!(!toml::from_str::<Settings>("idle_style_keys = false").unwrap().idle_style_keys);
        assert!(toml::from_str::<Settings>("unknown = 1").is_ok(), "unknown keys are reported by settings_from, never fatal");
        let s: Settings = toml::from_str("hotkey = \"ctrl+alt+d\"\nsounds = false").unwrap();
        assert!(!s.sounds);
        assert_eq!(s.max_seconds, 1380);
        assert_eq!(s.upload, Upload::Opus);
        assert_eq!(toml::from_str::<Settings>("upload = \"wav\"").unwrap().upload, Upload::Wav);
        assert!(toml::from_str::<Settings>("upload = \"flac\"").is_err());
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("inkwire-testhook-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// An environment of `pairs`, owned.
    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let v: Vec<(String, String)> = pairs.iter().map(|(k, x)| (k.to_string(), x.to_string())).collect();
        move |k: &str| v.iter().find(|(n, _)| n == k).map(|(_, x)| x.clone())
    }

    #[test]
    fn test_hook_is_inert_unless_set_and_refuses_the_unsafe_forms() {
        let (live, scratch) = (tmp("live"), tmp("scratch"));
        let wav = scratch.join("s.wav");
        std::fs::write(&wav, b"x").unwrap();
        let w = wav.to_string_lossy().to_string();
        const TAG: &str = "DICTATION_TEST_TAGGED_TRIGGERS";
        const WAV: &str = "DICTATION_TEST_INPUT_WAV";
        let hook = |pairs: &[(&str, &str)], dir: &std::path::Path| TestHook::from_env(&env_of(pairs), dir, &live);
        // Nothing set: inert, in either folder.
        assert_eq!(hook(&[], &live), Ok(TestHook::default()));
        assert_eq!(hook(&[(TAG, "0")], &scratch), Ok(TestHook::default()));
        // A WAV alone is refused: the input is replaced only for a tagged-trigger resident.
        assert!(hook(&[(WAV, &w)], &scratch).unwrap_err().contains("needs DICTATION_TEST_TAGGED_TRIGGERS=1"));
        assert!(hook(&[(WAV, &w)], &live).is_err());
        // Tagged triggers in the live folder are refused.
        assert!(hook(&[(TAG, "1")], &live).unwrap_err().contains("scratch DICTATION_STATE_DIR"));
        // Both, in a scratch folder: on; a missing WAV is refused.
        assert_eq!(hook(&[(TAG, "1"), (WAV, &w)], &scratch), Ok(TestHook { tagged_triggers: true, input_wav: Some(wav.clone()) }));
        assert_eq!(hook(&[(TAG, "1")], &scratch), Ok(TestHook { tagged_triggers: true, input_wav: None }));
        assert!(hook(&[(TAG, "1"), (WAV, "/no/such/file.wav")], &scratch).unwrap_err().contains("no file"));
        // Applied: no receiver, sounds as configured; untouched when inert.
        let mut c = Config::load_from(scratch.clone()).unwrap();
        c.apply_test_hook();
        assert!(c.settings.receiver && c.settings.sounds);
        c.test = TestHook { tagged_triggers: true, input_wav: None };
        c.apply_test_hook();
        assert!(!c.settings.receiver && c.settings.sounds);
        let _ = (std::fs::remove_dir_all(&live), std::fs::remove_dir_all(&scratch));
    }

    #[test]
    fn the_scratch_resident_reads_the_sign_in_and_never_writes_or_locks_it() {
        let d = tmp("ro");
        let inner = dictation_core::chatgpt::store::FileStore::new(d.clone());
        inner.write(Item::Auth, b"{}").unwrap();
        let ro = ReadOnly(Box::new(dictation_core::chatgpt::store::FileStore::new(d.clone())));
        assert_eq!(ro.read(Item::Auth).unwrap().as_deref(), Some(&b"{}"[..]));
        assert!(matches!(ro.write(Item::Auth, b"new"), Err(StoreError::Lock(_))));
        assert!(matches!(ro.remove(Item::Auth), Err(StoreError::Lock(_))));
        let mut ran = false;
        assert!(matches!(ro.with_lock(&mut || ran = true), Err(StoreError::Lock(_))));
        assert!(!ran, "no refresh may run under the read-only store");
        assert_eq!(inner.read(Item::Auth).unwrap().as_deref(), Some(&b"{}"[..]));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_wrong_or_unknown_key_is_reported_with_its_line_and_the_rest_still_applies() {
        let d = tmp("keys");
        std::fs::write(d.join("config.toml"), "sounds = false\nmystery = 1\nmax_seconds = \"long\"\nhotkey = \"nonsense+key\"\n[builtin]\npolish = false\n").unwrap();
        let c = Config::load_from(d.clone()).unwrap();
        assert!(!c.settings.sounds, "a good key applies");
        assert_eq!((c.settings.max_seconds, c.settings.hotkey.as_str()), (1380, "auto"), "wrong values keep their defaults");
        assert_eq!(c.problems.len(), 3, "{:?}", c.problems);
        assert!(c.problems.iter().any(|p| p.contains("config.toml:3:1: max_seconds")), "{:?}", c.problems);
        assert!(c.problems.iter().any(|p| p.contains("`mystery`")), "{:?}", c.problems);
        assert!(!c.folder.builtin_on(dictation_core::layers::Kind::Polish));
        std::fs::write(d.join("config.toml"), "sounds = = false\n").unwrap();
        let c = Config::load_from(d.clone()).unwrap();
        assert!(c.settings.sounds && c.problems[0].contains("config.toml:1:10"), "{:?}", c.problems);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_pill_table_sits_beside_the_older_pill_switch() {
        use dictation_core::placement::Placement;
        let d = tmp("pill");
        let load = |t: &str| {
            std::fs::write(d.join("config.toml"), t).unwrap();
            Config::load_from(d.clone()).unwrap()
        };
        let c = load("pill_idle = false\n[pill]\nplacement = \"behind\"\n");
        assert_eq!((c.placement(), c.settings.pill, c.settings.pill_idle), (Some(Placement::Behind), true, false));
        assert!(c.problems.is_empty(), "{:?}", c.problems);
        let c = load("pill = false\n");
        assert_eq!((c.placement(), c.settings.pill), (None, false), "the older switch still hides the pill");
        let c = load("sounds = false\n\n[pill]\nplacement = \"dock\"\nsize = 2\n");
        assert_eq!((c.placement(), c.settings.pill, c.settings.sounds), (None, true, false));
        assert!(c.problems.iter().any(|p| p.contains("config.toml:4:1: pill.placement must be one of")), "{:?}", c.problems);
        assert!(c.problems.iter().any(|p| p.contains("`pill.size`")), "{:?}", c.problems);
        let _ = std::fs::remove_dir_all(&d);
    }
}
