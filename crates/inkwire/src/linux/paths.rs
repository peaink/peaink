//! Where the Linux build keeps things, and its settings. The layout is the Python client's
//! (`config.py`, v2.0.x), unchanged, so an upgrade keeps the person's keys, template, pill
//! position and last transcript, and `install.sh --rollback` to the Python works:
//!
//! | What | Where |
//! | --- | --- |
//! | Server URL and key (the operator's, read only) | `~/.config/dictation-stt/base-url`, `key` |
//! | Settings (`--learn` writes the keys) | `~/.config/dictation-stt/client.toml` |
//! | Pill position, chosen template, cached template list | `~/.local/state/<seat>/state.json` |
//! | Log (never text), last transcript, a failed clip | `~/.cache/<seat>/` (`<seat>.log`) |
//! | Control socket, lock, recordings in flight | `$XDG_RUNTIME_DIR/<seat>/` (0700; socket 0600) |
//!
//! `<seat>` is config.toml's `[seat] name` ([`Seat`]; default `dictation`; a seat's installer writes the name it installs under).
//!
//! The settings folder is `~/.config/dictation` unless `DICTATION_CONFIG_DIR` or the app's setting
//! (`~/.local/state/dictation/settings-folder`, `dictation config folder set DIR`) names another.
//!
//! New with the Rust build, all optional: `~/.config/dictation/custom-spelling.toml` and
//! `keyterms.toml` (the Mac's formats), and the ChatGPT sign-in (when `engine = "chatgpt"`) in
//! the Secret Service, else `~/.local/share/dictation/chatgpt/auth.json` (0600).
//! `DICTATION_STT_CONF` replaces the endpoint's settings folder (tests).
//!
//! The seat's own folders take the name `[seat] name` gives them.

use serde_json::Value;
use std::path::PathBuf;

/// The seat's own names, from `~/.config/dictation/config.toml` `[seat]` (2026-12-01: out of the code,
/// neutral by default). `name` is the command a person types, the process and window name, and the
/// folder name under `~/.cache`, `~/.local/state`, `$XDG_RUNTIME_DIR` and `~/.local/share/<name>/versions`
/// (default brand.toml's identity name). `guide` is the page the pill's 使用说明 item opens (none by
/// default: the item is hidden). A seat's installer writes both for the seat it installs (its command
/// name, and the guide when the seat has one), so an installed seat's folders never move.
#[derive(Debug, Clone, PartialEq)]
pub struct Seat {
    pub name: String,
    pub guide: Option<PathBuf>,
}

/// config.toml's `[seat]` table, beside `[builtin]` and `[files]` (dictation-core layers).
#[cfg(not(feature = "local-asr"))]
pub const KNOWN: dictation_core::layers::Known = dictation_core::layers::Known {
    scalars: &[],
    tables: &[("seat", &["name", "guide"]), (dictation_core::placement::TABLE, dictation_core::placement::FIELDS), (dictation_core::chatgpt::proxy::TABLE, dictation_core::chatgpt::proxy::FIELDS)],
};
/// The same, and the local engine's `[engine]` table (feature `local-asr`; a public build calls it an unknown key).
#[cfg(feature = "local-asr")]
pub const KNOWN: dictation_core::layers::Known = dictation_core::layers::Known {
    scalars: &[],
    tables: &[("seat", &["name", "guide"]), (dictation_core::placement::TABLE, dictation_core::placement::FIELDS), (dictation_core::chatgpt::proxy::TABLE, dictation_core::chatgpt::proxy::FIELDS), (dictation_core::local_asr::choice::TABLE, dictation_core::local_asr::choice::FIELDS)],
};

impl Seat {
    /// From `dir/config.toml` (a missing or broken file: the defaults; the problem is returned).
    pub fn load(dir: &std::path::Path, home: &std::path::Path) -> (Seat, Option<String>) {
        let mut s = Seat { name: dictation_core::brand::identity::NAME.to_string(), guide: None };
        let (cfg, problem) = match dictation_core::layers::FolderConfig::load_for(dir, KNOWN, &computer()) {
            Ok(c) => (c, None),
            Err(p) => (Default::default(), Some(format!("{p} (the seat's default names apply)"))),
        };
        let seat = cfg.extra.get("seat");
        let get = |k: &str| seat.and_then(|t| t.get(k)).and_then(|v| v.as_str()).map(str::trim).filter(|v| !v.is_empty());
        if let Some(n) = get("name") {
            if n.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) && !n.starts_with('.') {
                s.name = n.to_string();
            }
        }
        s.guide = get("guide").map(|g| dictation_core::layers::resolve_path(g, dir, home));
        (s, problem)
    }
}

/// This computer's short name (`DICTATION_HOST` for a test), the host overlays' file name.
pub fn computer() -> String {
    dictation_core::folders::computer_name(env("DICTATION_HOST"))
}

static SEAT_NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// The seat's command name for messages ("usage: <name> ..."), once [`Paths::resolve`] has run.
pub fn seat_name() -> &'static str {
    SEAT_NAME.get().map(String::as_str).unwrap_or(dictation_core::brand::identity::NAME)
}

/// A seat variable: `DICTATION_<suffix>` (any era's prefix, dictation-core's env).
pub fn seat_env(suffix: &str) -> Option<String> {
    env(&format!("DICTATION_{suffix}"))
}

pub struct Paths {
    pub seat: Seat,
    /// What config.toml got wrong, if anything (logged once the log is open).
    pub seat_problem: Option<String>,
    pub conf: PathBuf,
    pub client_toml: PathBuf,
    /// The settings folder (dictation-core folders): `DICTATION_CONFIG_DIR`, else the app's setting
    /// (`settings-folder` in [`Paths::app_state`]), else `~/.config/dictation`.
    pub inkwire_conf: PathBuf,
    pub settings_source: dictation_core::folders::Source,
    /// A settings-folder setting that could not be used (logged once the log is open).
    pub settings_problem: Option<String>,
    /// The app's own state folder, whatever the seat is called: `~/.local/state/dictation` (the
    /// settings-folder setting lives here, since the seat's name is read from the settings folder).
    pub app_state: PathBuf,
    pub cache: PathBuf,
    pub state_json: PathBuf,
    pub run: PathBuf,
    pub socket: PathBuf,
    pub lock: PathBuf,
    pub log: PathBuf,
    pub failed_wav: PathBuf,
    pub failed_meta: PathBuf,
    pub last_json: PathBuf,
    pub chatgpt_dir: PathBuf,
}

fn env(k: &str) -> Option<String> {
    dictation_core::env::var(k).ok().filter(|v| !v.is_empty())
}

impl Paths {
    pub fn resolve() -> Paths {
        let home = PathBuf::from(env("HOME").unwrap_or_else(|| "/tmp".into()));
        let conf = seat_env("STT_CONF").map(PathBuf::from).unwrap_or_else(|| home.join(".config/dictation-stt"));
        let app_state = home.join(".local/state").join(dictation_core::brand::identity::NAME);
        let chosen = dictation_core::folders::resolve(env(dictation_core::folders::ENV).map(PathBuf::from), &app_state, home.join(".config/dictation"), &home);
        let inkwire_conf = chosen.dir;
        let (seat, seat_problem) = Seat::load(&inkwire_conf, &home);
        let _ = SEAT_NAME.set(seat.name.clone());
        let n = seat.name.clone();
        let cache = home.join(".cache").join(&n);
        let state = home.join(".local/state").join(&n);
        let uid = unsafe { libc::getuid() };
        let run = PathBuf::from(env("XDG_RUNTIME_DIR").unwrap_or_else(|| format!("/run/user/{uid}"))).join(&n);
        Paths {
            client_toml: conf.join("client.toml"),
            conf,
            inkwire_conf,
            settings_source: chosen.source,
            settings_problem: chosen.problem,
            app_state,
            state_json: state.join("state.json"),
            socket: run.join("ctl.sock"),
            lock: run.join("pill.lock"),
            log: cache.join(format!("{n}.log")),
            failed_wav: cache.join("last-failed.wav"),
            failed_meta: cache.join("last-failed.json"),
            last_json: cache.join("last.json"),
            chatgpt_dir: home.join(".local/share/dictation/chatgpt"),
            seat,
            seat_problem,
            cache,
            run,
        }
    }

    pub fn make_run_dir(&self) -> std::io::Result<()> {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&self.run)
    }
}

/// `client.toml`, the Python client's four keys plus the Rust build's three. A key with the
/// wrong type is ignored (the Python rule), so an old file always loads.
#[derive(Debug, Clone, PartialEq)]
pub struct Client {
    pub polished_key: u16,
    pub raw_key: u16,
    pub ignore_devices: Vec<String>,
    pub language: String,
    /// "endpoint" (the operator's speech endpoint; the default when base-url exists) or
    /// "chatgpt" (the person's own ChatGPT account, raw text only).
    pub engine: String,
    /// The microphone backend: "pw-record" (default), or "pipewire" / "cpal" in builds that
    /// have them.
    pub audio: String,
    /// Ctrl+Alt+1-9 and Ctrl+Alt+0 pick the next dictation's polish style between dictations
    /// (X11 passive grabs, each only if no other client holds it; 2026-11-29). Default on.
    pub idle_style_keys: bool,
}

impl Default for Client {
    fn default() -> Self {
        Client { polished_key: 56, raw_key: 100, ignore_devices: vec!["ydotoold virtual device".into()], language: "zh".into(), engine: String::new(), audio: String::new(), idle_style_keys: true }
    }
}

impl Client {
    pub fn load(p: &Paths) -> Client {
        let mut c = Client::default();
        let Ok(text) = std::fs::read_to_string(&p.client_toml) else { return c };
        let Ok(t) = text.parse::<toml::Table>() else { return c };
        if let Some(v) = t.get("polished_key").and_then(|v| v.as_integer()).and_then(|v| u16::try_from(v).ok()) {
            c.polished_key = v;
        }
        if let Some(v) = t.get("raw_key").and_then(|v| v.as_integer()).and_then(|v| u16::try_from(v).ok()) {
            c.raw_key = v;
        }
        if let Some(a) = t.get("ignore_devices").and_then(|v| v.as_array()) {
            if a.iter().all(|x| x.is_str()) {
                c.ignore_devices = a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect();
            }
        }
        if let Some(v) = t.get("idle_style_keys").and_then(|v| v.as_bool()) {
            c.idle_style_keys = v;
        }
        for (k, slot) in [("language", &mut c.language), ("engine", &mut c.engine), ("audio", &mut c.audio)] {
            if let Some(v) = t.get(k).and_then(|v| v.as_str()) {
                *slot = v.to_string();
            }
        }
        c
    }

    /// Rewrite client.toml keeping every other setting (`--learn`).
    pub fn save(&self, p: &Paths) -> std::io::Result<()> {
        std::fs::create_dir_all(&p.conf)?;
        let q = |s: &str| serde_json::to_string(s).unwrap();
        let mut lines = vec![
            format!("# {n} client settings (written by {n} --learn)", n = seat_name()),
            "# Linux key codes: 56 = Left Alt, 100 = Right Alt".to_string(),
            format!("polished_key = {}", self.polished_key),
            format!("raw_key = {}", self.raw_key),
            format!("ignore_devices = [{}]", self.ignore_devices.iter().map(|s| q(s)).collect::<Vec<_>>().join(", ")),
            format!("language = {}", q(&self.language)),
        ];
        if !self.engine.is_empty() {
            lines.push(format!("engine = {}", q(&self.engine)));
        }
        if !self.audio.is_empty() {
            lines.push(format!("audio = {}", q(&self.audio)));
        }
        if !self.idle_style_keys {
            lines.push("idle_style_keys = false".into());
        }
        lines.push(String::new());
        let tmp = p.client_toml.with_extension("tmp");
        std::fs::write(&tmp, lines.join("\n"))?;
        std::fs::rename(tmp, &p.client_toml)
    }
}

/// state.json: merged, never replaced (the Python `save_state(**kw)`).
pub fn load_state(p: &Paths) -> serde_json::Map<String, Value> {
    std::fs::read(&p.state_json).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).and_then(|v| v.as_object().cloned()).unwrap_or_default()
}

pub fn save_state(p: &Paths, kv: &[(&str, Value)]) {
    let mut st = load_state(p);
    // A null removes the key (an older key a newer one replaces: `pill_cx` by `pill_spot`).
    for (k, v) in kv {
        if v.is_null() {
            st.remove(*k);
        } else {
            st.insert(k.to_string(), v.clone());
        }
    }
    if let Some(d) = p.state_json.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tmp = p.state_json.with_extension("tmp");
    if std::fs::write(&tmp, serde_json::to_vec(&Value::Object(st)).unwrap()).is_ok() {
        let _ = std::fs::rename(tmp, &p.state_json);
    }
}

/// The local time as the Python log wrote it: `%Y-%m-%d %H:%M:%S`.
pub fn local_stamp() -> String {
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)
    }
}

static LOG: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();

pub fn log_to(path: PathBuf) {
    let _ = LOG.set(Some(path));
}

/// Every log line on stderr instead of the seat's log file: `orca-speech serve`, a service whose manager (systemd,
/// launchd) keeps its output, and the suites that read it.
pub fn log_to_stderr() {
    let _ = LOG.set(None);
}

/// One line in the log (timings, sizes, status codes; never the text). Rotated at 1 MB.
pub fn log(msg: &str) {
    use std::io::Write;
    let Some(p) = LOG.get() else { return };
    let Some(p) = p else {
        let _ = std::io::stderr().lock().write_all(format!("{}  {msg}\n", local_stamp()).as_bytes());
        return;
    };
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if std::fs::metadata(p).map(|m| m.len() > 1 << 20).unwrap_or(false) {
        let _ = std::fs::rename(p, p.with_extension("log.1"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
        let _ = writeln!(f, "{} {msg}", local_stamp());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_old_client_toml_loads_and_a_wrong_type_is_ignored() {
        let d = std::env::temp_dir().join(format!("inkwire-paths-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&d);
        std::env::set_var("DICTATION_STT_CONF", &d);
        let p = Paths::resolve();
        std::fs::write(&p.client_toml, "polished_key = 29\nraw_key = \"x\"\nignore_devices = [\"a\", \"b\"]\nlanguage = \"en\"\n").unwrap();
        let c = Client::load(&p);
        assert_eq!((c.polished_key, c.raw_key, c.language.as_str()), (29, 100, "en"));
        assert_eq!(c.ignore_devices, vec!["a", "b"]);
        let mut c2 = c.clone();
        c2.engine = "chatgpt".into();
        c2.save(&p).unwrap();
        assert_eq!(Client::load(&p), c2);
        // The idle style keys: on unless the file says false, and a save keeps the false.
        assert!(c2.idle_style_keys);
        c2.idle_style_keys = false;
        c2.save(&p).unwrap();
        assert_eq!(Client::load(&p), c2);
        let _ = std::fs::remove_dir_all(d);
    }
}
