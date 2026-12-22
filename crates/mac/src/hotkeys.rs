//! hotkeys.toml, the platform-free half (Hotkeys.swift's HotkeySource and parseChord,
//! HotkeySteps.swift's step grammar, HotkeyChooser.swift's choices): the chord grammar and its
//! canonical spelling, every validation message the Swift prints (the same order, the same words),
//! the step summaries `hotkeys list` and the logs show (never paste text or arguments), and `list`'s
//! line. The registration, the runner and the chooser are `src/mac/hotkeys.rs`.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub const SCHEMA_VERSION: i64 = 1;
pub const FILE_ENV: &str = "DICTATION_HOTKEYS_FILE";
pub const DEBOUNCE_S: f64 = 0.25;
pub const CARBON_FN_BIT: u32 = 1 << 17;
pub const MAX_TIMES: i64 = 256;
pub const MAX_GAP_MS: i64 = 1000;
pub const DEFAULT_GAP_MS: i64 = 20;
pub const RUN_TIMEOUT_DEFAULT_S: f64 = 10.0;
pub const RUN_TIMEOUT_MAX_S: f64 = 60.0;
pub const MAX_CHOICES: usize = 40;
const MAX_DELAY_S: f64 = crate::snippets::MAX_DELAY_S;

/// The person's hotkeys.toml (the editor's file): `DICTATION_HOTKEYS_FILE`, else config.toml's
/// `[files]`, else the settings folder's. What the daemon registers is the built-in hotkeys with
/// this file over them ([`load_merged`]).
pub fn file_path() -> String {
    crate::config::resolved(dictation_core::layers::Kind::Hotkeys).own().display().to_string()
}

/// The merged hotkeys document (built-in, then the person's file), for [`parse`].
pub fn load_merged() -> Result<dictation_core::layers::Merged, dictation_core::layers::Problem> {
    dictation_core::layers::load(&crate::config::resolved(dictation_core::layers::Kind::Hotkeys))
}

/// Swift's `"\(d)"` for a Double: an integral value keeps its ".0".
pub fn swift_double(d: f64) -> String {
    if d.is_finite() && d == d.trunc() && d.abs() < 1e16 {
        format!("{d:.1}")
    } else {
        format!("{d}")
    }
}

// ── The file as written (the editor's JSON is these, field names as in TOML) ──

/// Fields are in alphabetical order so the JSON reads as the Swift's `.sortedKeys`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct RawHotkey {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apps: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice: Option<Vec<RawChoice>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy_selection: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<BTreeMap<String, String>>,
    pub id: String,
    pub keys: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat_run: Option<Vec<Vec<String>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat_window_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<Vec<RawStep>>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct RawStep {
    #[serde(default, skip_serializing_if = "Option::is_none", serialize_with = "crate::snippet_source::json_opt_f64")]
    pub delay: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub menu: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paste: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paste_output: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub times: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none", serialize_with = "crate::snippet_source::json_opt_f64")]
    pub timeout: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct RawChoice {
    pub label: String,
    pub run: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct RawFile {
    pub schema: i64,
    #[serde(default)]
    pub hotkey: Option<Vec<RawHotkey>>,
}

pub fn decode(text: &str) -> Result<RawFile, String> {
    toml::from_str::<RawFile>(text).map_err(|e| format!("TOML: {}", e.to_string().trim_end()))
}

// ── Chords ──────────────────────────────────────────────────────────────────

pub const CONTROL: u32 = 0x1000;
pub const OPTION: u32 = 0x0800;
pub const SHIFT: u32 = 0x0200;
pub const COMMAND: u32 = 0x0100;

const MODIFIERS: [(&[&str], u32, &str); 5] = [
    (&["ctrl", "control", "⌃"], CONTROL, "ctrl"),
    (&["opt", "option", "alt", "⌥"], OPTION, "opt"),
    (&["shift", "⇧"], SHIFT, "shift"),
    (&["cmd", "command", "⌘"], COMMAND, "cmd"),
    (&["fn", "globe"], 0, "fn"),
];

/// Carbon's kVK_* codes by name.
pub fn key_code(name: &str) -> Option<u16> {
    let fkeys: [u16; 20] = [
        0x7A, 0x78, 0x63, 0x76, 0x60, 0x61, 0x62, 0x64, 0x65, 0x6D, 0x67, 0x6F, 0x69, 0x6B, 0x71,
        0x6A, 0x40, 0x4F, 0x50, 0x5A,
    ];
    if let Some(n) = name.strip_prefix('f').and_then(|n| n.parse::<usize>().ok()) {
        return ((1..=20).contains(&n) && format!("f{n}") == name).then(|| fkeys[n - 1]);
    }
    Some(match name {
        "a" => 0x00,
        "s" => 0x01,
        "d" => 0x02,
        "f" => 0x03,
        "h" => 0x04,
        "g" => 0x05,
        "z" => 0x06,
        "x" => 0x07,
        "c" => 0x08,
        "v" => 0x09,
        "b" => 0x0B,
        "q" => 0x0C,
        "w" => 0x0D,
        "e" => 0x0E,
        "r" => 0x0F,
        "y" => 0x10,
        "t" => 0x11,
        "1" => 0x12,
        "2" => 0x13,
        "3" => 0x14,
        "4" => 0x15,
        "6" => 0x16,
        "5" => 0x17,
        "=" => 0x18,
        "9" => 0x19,
        "7" => 0x1A,
        "-" => 0x1B,
        "8" => 0x1C,
        "0" => 0x1D,
        "]" => 0x1E,
        "o" => 0x1F,
        "u" => 0x20,
        "[" => 0x21,
        "i" => 0x22,
        "p" => 0x23,
        "l" => 0x25,
        "j" => 0x26,
        "'" => 0x27,
        "k" => 0x28,
        ";" => 0x29,
        "\\" => 0x2A,
        "," => 0x2B,
        "/" => 0x2C,
        "n" => 0x2D,
        "m" => 0x2E,
        "." => 0x2F,
        "`" => 0x32,
        "return" | "enter" => 0x24,
        "tab" => 0x30,
        "space" => 0x31,
        "delete" | "backspace" => 0x33,
        "esc" | "escape" => 0x35,
        "forwarddelete" => 0x75,
        "home" => 0x73,
        "end" => 0x77,
        "pageup" => 0x74,
        "pagedown" => 0x79,
        "left" => 0x7B,
        "right" => 0x7C,
        "down" => 0x7D,
        "up" => 0x7E,
        _ => return None,
    })
}

/// Keys whose real-keyboard events carry the Fn flag (HotkeySteps.swift FN_FLAGGED_KEYCODES):
/// a registration matches only a press carrying it, so `fn+home` is simply `home`.
pub fn fn_flagged(code: u16) -> bool {
    matches!(
        code,
        0x7A | 0x78
            | 0x63
            | 0x76
            | 0x60
            | 0x61
            | 0x62
            | 0x64
            | 0x65
            | 0x6D
            | 0x67
            | 0x6F
            | 0x69
            | 0x6B
            | 0x71
            | 0x6A
            | 0x40
            | 0x4F
            | 0x50
            | 0x5A
            | 0x7B
            | 0x7C
            | 0x7E
            | 0x7D
            | 0x73
            | 0x77
            | 0x74
            | 0x79
            | 0x75
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Chord {
    pub key_code: u16,
    pub carbon_modifiers: u32,
    pub canonical: String,
    pub fn_: bool,
    pub is_function_key: bool,
}

impl Chord {
    /// Whether macOS ignores this chord from the keyboard while Secure Event Input is on: Option
    /// with nothing but Shift beside it, the chords that type a character (Option+S is ß). Measured
    /// 2026-12-03 on macOS 26.7.1 with Google Chrome holding Secure Input: a physical Option+S typed
    /// ß three times and the registered hotkey never fired, while a synthetic press posted at the
    /// HID point still fired it (so the 2026-11-12 synthetic measurement could not see this).
    pub fn dropped_under_secure_input(&self) -> bool {
        let m = self.carbon_modifiers & (CONTROL | OPTION | SHIFT | COMMAND);
        m & OPTION != 0 && m & (CONTROL | COMMAND) == 0
    }
}

/// The Darwin notification that presses entry `id` as its chord would (`notifyutil -p <name>`):
/// the way in for a key macOS does not deliver as a hotkey (Secure Event Input, above), for a
/// Karabiner-Elements rule, a Shortcut or a script. One name per entry, so a post carries no payload.
pub fn trigger_name(id: &str) -> String {
    format!("{}.hotkey.{id}", dictation_core::brand::identity::RDNS)
}

/// The log line for Secure Event Input turning on: who holds it and which registered chords the
/// keyboard cannot reach until it ends (`dropped`: "id=chord"), each still reachable by its trigger.
pub fn secure_input_on_line(holder: &str, dropped: &[String]) -> String {
    if dropped.is_empty() {
        return format!("[hotkey] *** Secure Event Input is on, held by {holder}: no keyboard tap sees a key until it ends, so no snippet expands; leave that app's password field to end it ***");
    }
    format!(
        "[hotkey] *** Secure Event Input is on, held by {holder}: no keyboard tap sees a key until it ends, so no snippet expands, and macOS ignores these chords from the keyboard: {}; leave that app's password field to end it, or press them by notification (notifyutil -p {}) ***",
        dropped.join(", "),
        trigger_name("<id>")
    )
}

/// The banner for a Secure Event Input hold that lasts (item 175): who holds it, what stops working
/// (every snippet, since no keyboard tap sees a key; the Option chords macOS drops), and the way out.
/// `holders` as "Google Chrome (pid 40335)"; `dropped` as "id=chord".
pub fn secure_input_banner(holders: &[String], dropped: &[String], held_s: f64) -> (String, String) {
    let app = |h: &String| h.split(" (pid ").next().unwrap_or(h).to_string();
    let apps: Vec<String> = holders.iter().map(app).collect();
    let who = if apps.is_empty() { "An app".to_string() } else { apps.join(" or ") };
    let mins = (held_s / 60.0).round().max(1.0) as i64;
    let chords: Vec<&str> = dropped.iter().filter_map(|d| d.split('=').nth(1)).collect();
    let title = if chords.is_empty() { "Snippets are paused".to_string() } else { "Snippets and Option shortcuts are paused".to_string() };
    let mut body = format!("{who} has held Secure Input for {mins} min (a password field), so no app sees your typing: snippets do not expand");
    if !chords.is_empty() {
        body.push_str(&format!(", and {} type a character instead unless another tool forwards them", chords.join(", ")));
    }
    body.push_str(&format!(". Switch to {} and click outside its password field, or close that sign-in page.", apps.first().map(String::as_str).unwrap_or("that app")));
    (title, body)
}

/// Whitespace as Foundation's `.whitespaces` (no line breaks).
fn trim_ws(s: &str) -> &str {
    s.trim_matches(|c: char| {
        c.is_whitespace()
            && !matches!(
                c,
                '\n' | '\r' | '\u{0B}' | '\u{0C}' | '\u{85}' | '\u{2028}' | '\u{2029}'
            )
    })
}

pub fn parse_chord(text: &str, allow_bare: bool) -> Result<Chord, String> {
    let lower = text.to_lowercase();
    let parts: Vec<&str> = lower.split('+').map(trim_ws).collect();
    let key = parts.last().copied().unwrap_or("");
    if key.is_empty() {
        return Err(format!("keys '{text}': no key after the modifiers"));
    }
    let (mut mods, mut seen) = (0u32, BTreeSet::new());
    for word in &parts[..parts.len() - 1] {
        let Some(m) = MODIFIERS.iter().find(|m| m.0.contains(word)) else {
            return Err(format!(
                "keys '{text}': unknown modifier '{word}' (ctrl, opt, shift, cmd, fn)"
            ));
        };
        if !seen.insert(m.2) {
            return Err(format!("keys '{text}': '{}' given twice", m.2));
        }
        mods |= m.1;
    }
    let Some(code) = key_code(key) else {
        return Err(format!("keys '{text}': unknown key '{key}'"));
    };
    let is_function_key =
        key.chars().count() >= 2 && key.starts_with('f') && key[1..].parse::<i64>().is_ok();
    let native = fn_flagged(code);
    let fn_ = seen.contains("fn") && !native;
    if native {
        seen.remove("fn");
    }
    if fn_ {
        mods |= CARBON_FN_BIT;
    }
    if !(mods != 0 || is_function_key || allow_bare || (native && lower.contains("fn"))) {
        return Err(format!(
            "keys '{text}': needs a modifier (only F-keys may stand alone)"
        ));
    }
    let mut canon: Vec<&str> = MODIFIERS
        .iter()
        .filter(|m| seen.contains(m.2))
        .map(|m| m.2)
        .collect();
    canon.push(key);
    Ok(Chord {
        key_code: code,
        carbon_modifiers: mods,
        canonical: canon.join("+"),
        fn_,
        is_function_key,
    })
}

// ── Steps and choices ───────────────────────────────────────────────────────

/// CGEventFlags bits a posted key carries.
pub const FLAG_SHIFT: u64 = 0x20000;
pub const FLAG_CONTROL: u64 = 0x40000;
pub const FLAG_OPTION: u64 = 0x80000;
pub const FLAG_COMMAND: u64 = 0x100000;
pub const FLAG_FN: u64 = 0x800000;

#[derive(Debug, Clone, PartialEq)]
pub struct SentKey {
    pub key_code: u16,
    pub flags: u64,
    pub canonical: String,
}

pub fn parse_sent_key(text: &str) -> Result<SentKey, String> {
    let c = parse_chord(text, true)?;
    let m = c.carbon_modifiers;
    let mut flags = 0;
    for (bit, flag) in [
        (CONTROL, FLAG_CONTROL),
        (OPTION, FLAG_OPTION),
        (SHIFT, FLAG_SHIFT),
        (COMMAND, FLAG_COMMAND),
    ] {
        if m & bit != 0 {
            flags |= flag;
        }
    }
    if c.fn_ || fn_flagged(c.key_code) {
        flags |= FLAG_FN;
    }
    Ok(SentKey {
        key_code: c.key_code,
        flags,
        canonical: c.canonical,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Key {
        key: SentKey,
        times: i64,
        gap_ms: i64,
    },
    Delay(f64),
    Run {
        argv: Vec<String>,
        timeout: f64,
    },
    Paste(String),
    PasteOutput(Vec<String>),
    Menu(Vec<String>),
}

fn last_component(p: &str) -> &str {
    let t = p.trim_end_matches('/');
    t.rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(if p.starts_with('/') { "/" } else { p })
}

impl Step {
    /// For logs and `hotkeys list`: never the paste text or the argv's arguments.
    pub fn summary(&self) -> String {
        match self {
            Step::Key { key, times, gap_ms } => {
                if *times == 1 {
                    format!("key {}", key.canonical)
                } else {
                    format!(
                        "key {} x{times}{}",
                        key.canonical,
                        if *gap_ms == DEFAULT_GAP_MS {
                            String::new()
                        } else {
                            format!(" @{gap_ms}ms")
                        }
                    )
                }
            }
            Step::Delay(d) => format!("delay {}s", swift_double(*d)),
            Step::Run { argv, .. } => format!("run {}", last_component(&argv[0])),
            Step::Paste(t) => format!("paste ({} chars)", t.chars().count()),
            Step::PasteOutput(argv) => {
                // A script run by an interpreter is named by the script, not the interpreter.
                let tool = if argv.len() > 1 && argv[0].ends_with("/bun") {
                    &argv[1]
                } else {
                    &argv[0]
                };
                format!("paste output of {}", last_component(tool))
            }
            Step::Menu(path) => format!("menu {}", path.join(" > ")),
        }
    }

    /// Steps that act on the front app (checked against an app scope first).
    pub fn touches_front_app(&self) -> bool {
        !matches!(self, Step::Delay(_) | Step::Run { .. })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub label: String,
    pub run: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Hotkey {
    pub id: String,
    pub name: String,
    pub chord: Chord,
    pub copy_selection: bool,
    /// run[0] is absolute after ~ expansion; empty when steps or choices are used.
    pub run: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub enabled: bool,
    pub steps: Vec<Step>,
    pub apps: BTreeSet<String>,
    pub choices: Vec<Choice>,
    pub repeat_runs: Vec<Vec<String>>,
    pub repeat_window_s: f64,
}

impl Hotkey {
    pub fn command(&self, tap: usize) -> Option<&[String]> {
        if tap == 1 {
            Some(&self.run)
        } else {
            self.repeat_runs.get(tap.checked_sub(2)?).map(Vec::as_slice)
        }
    }

    /// `dictation hotkeys list`'s line.
    pub fn list_line(&self) -> String {
        let what = if !self.choices.is_empty() {
            format!(
                "choose: {}",
                self.choices
                    .iter()
                    .map(|c| c.label.as_str())
                    .collect::<Vec<_>>()
                    .join(" | ")
            )
        } else if self.steps.is_empty() {
            self.run.join(" ")
        } else {
            self.steps
                .iter()
                .map(Step::summary)
                .collect::<Vec<_>>()
                .join(" > ")
        };
        [
            self.id.clone(),
            self.chord.canonical.clone(),
            (if self.enabled { "enabled" } else { "disabled" }).into(),
            if self.apps.is_empty() {
                "everywhere".into()
            } else {
                self.apps.iter().cloned().collect::<Vec<_>>().join(",")
            },
            (if self.copy_selection { "copy" } else { "-" }).into(),
            what,
        ]
        .join("\t")
    }
}

/// A leading `~/` (or a bare `~`) expands in every argument (NSString expandingTildeInPath).
pub fn expand_argv(argv: &[String]) -> Vec<String> {
    let home = crate::config::home().display().to_string();
    argv.iter()
        .map(|a| {
            if a == "~" {
                home.clone()
            } else if let Some(rest) = a.strip_prefix("~/") {
                let mut s = format!("{home}/{rest}");
                while s.len() > 1 && s.ends_with('/') {
                    s.pop();
                }
                s
            } else {
                a.clone()
            }
        })
        .collect()
}

fn executable(path: &str) -> bool {
    let Ok(c) = std::ffi::CString::new(path) else {
        return false;
    };
    // SAFETY: a NUL-terminated path; access only reads it.
    unsafe { libc_access(c.as_ptr()) }
}

#[cfg(unix)]
unsafe fn libc_access(p: *const std::ffi::c_char) -> bool {
    extern "C" {
        fn access(path: *const std::ffi::c_char, mode: i32) -> i32;
    }
    access(p, 1) == 0
}

#[cfg(not(unix))]
unsafe fn libc_access(_: *const std::ffi::c_char) -> bool {
    false
}

/// Reverse-DNS: at least two dot-separated parts of [A-Za-z0-9-].
pub fn is_bundle_id(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    parts.len() >= 2
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
}

fn parse_steps(
    raw: &[RawStep],
    at_entry: &str,
    enabled: bool,
    check: bool,
    errors: &mut Vec<String>,
) -> Vec<Step> {
    let mut out = Vec::new();
    for (n, s) in raw.iter().enumerate() {
        let at = format!("{at_entry} step #{}", n + 1);
        let kinds = [
            s.key.is_some(),
            s.delay.is_some(),
            s.run.is_some(),
            s.paste.is_some(),
            s.paste_output.is_some(),
            s.menu.is_some(),
        ]
        .iter()
        .filter(|x| **x)
        .count();
        if kinds != 1 {
            errors.push(format!(
                "{at}: needs exactly one of key/delay/run/paste/paste_output/menu (has {kinds})"
            ));
            continue;
        }
        if s.times.is_some() && s.key.is_none() {
            errors.push(format!("{at}: times is for key steps only"));
        }
        if s.gap_ms.is_some() && s.key.is_none() {
            errors.push(format!("{at}: gap_ms is for key steps only"));
        }
        if s.timeout.is_some() && s.run.is_none() {
            errors.push(format!("{at}: timeout is for run steps only"));
        }
        if let Some(k) = &s.key {
            let times = s.times.unwrap_or(1);
            if !(1..=MAX_TIMES).contains(&times) {
                errors.push(format!("{at}: times must be 1-{MAX_TIMES}"));
                continue;
            }
            let gap = s.gap_ms.unwrap_or(DEFAULT_GAP_MS);
            if !(1..=MAX_GAP_MS).contains(&gap) {
                errors.push(format!("{at}: gap_ms must be 1-{MAX_GAP_MS}"));
                continue;
            }
            match parse_sent_key(k) {
                Err(e) => errors.push(format!("{at}: {e}")),
                Ok(key) => out.push(Step::Key {
                    key,
                    times,
                    gap_ms: gap,
                }),
            }
        } else if let Some(d) = s.delay {
            if !(d > 0.0 && d <= MAX_DELAY_S) {
                errors.push(format!(
                    "{at}: delay {} outside (0, {}]",
                    swift_double(d),
                    swift_double(MAX_DELAY_S)
                ));
                continue;
            }
            out.push(Step::Delay(d));
        } else if let Some(raw_argv) = &s.run {
            let timeout = s.timeout.unwrap_or(RUN_TIMEOUT_DEFAULT_S);
            if raw_argv.is_empty() {
                errors.push(format!("{at}: run is empty"));
                continue;
            }
            if !(0.1..=RUN_TIMEOUT_MAX_S).contains(&timeout) {
                errors.push(format!(
                    "{at}: timeout must be 0.1-{} s",
                    RUN_TIMEOUT_MAX_S as i64
                ));
                continue;
            }
            let argv = expand_argv(raw_argv);
            if !argv[0].starts_with('/') {
                errors.push(format!(
                    "{at}: run[0] must be an absolute path (got '{}')",
                    raw_argv[0]
                ));
                continue;
            }
            if check && enabled && !executable(&argv[0]) {
                errors.push(format!("{at}: {} is not an executable file", argv[0]));
                continue;
            }
            out.push(Step::Run { argv, timeout });
        } else if let Some(raw_argv) = &s.paste_output {
            if raw_argv.is_empty() {
                errors.push(format!("{at}: paste_output is empty"));
                continue;
            }
            let argv = expand_argv(raw_argv);
            if !argv[0].starts_with('/') {
                errors.push(format!(
                    "{at}: paste_output[0] must be an absolute path (got '{}')",
                    raw_argv[0]
                ));
                continue;
            }
            if check && enabled && !executable(&argv[0]) {
                errors.push(format!("{at}: {} is not an executable file", argv[0]));
                continue;
            }
            out.push(Step::PasteOutput(argv));
        } else if let Some(t) = &s.paste {
            if t.is_empty() {
                errors.push(format!("{at}: paste is empty"));
                continue;
            }
            out.push(Step::Paste(t.clone()));
        } else if let Some(path) = &s.menu {
            if path.len() < 2 || path.iter().any(|p| trim_ws(p).is_empty()) {
                errors.push(format!("{at}: menu needs the menu title and at least one item, none empty (got {} parts)", path.len()));
                continue;
            }
            out.push(Step::Menu(path.clone()));
        }
    }
    if raw.is_empty() {
        errors.push(format!("{at_entry}: [[hotkey.step]] is empty"));
    }
    out
}

fn parse_choices(
    raw: &[RawChoice],
    at_entry: &str,
    enabled: bool,
    check: bool,
    errors: &mut Vec<String>,
) -> Vec<Choice> {
    if raw.len() < 2 || raw.len() > MAX_CHOICES {
        errors.push(format!(
            "{at_entry}: [[hotkey.choice]] needs 2-{MAX_CHOICES} choices (has {})",
            raw.len()
        ));
    }
    let (mut out, mut labels) = (Vec::new(), BTreeSet::new());
    for (n, c) in raw.iter().enumerate() {
        let at = format!("{at_entry} choice #{}", n + 1);
        let label = trim_ws(&c.label).to_string();
        if label.is_empty() {
            errors.push(format!("{at}: label is empty"));
            continue;
        }
        if !labels.insert(label.clone()) {
            errors.push(format!("{at}: label '{label}' used twice"));
        }
        if c.run.is_empty() {
            errors.push(format!("{at}: run is empty"));
            continue;
        }
        let argv = expand_argv(&c.run);
        if !argv[0].starts_with('/') {
            errors.push(format!(
                "{at}: run[0] must be an absolute path (got '{}')",
                c.run[0]
            ));
            continue;
        }
        if check && enabled && !executable(&argv[0]) {
            errors.push(format!("{at}: {} is not an executable file", argv[0]));
            continue;
        }
        out.push(Choice { label, run: argv });
    }
    out
}

/// HotkeySource.parse: every entry, or every problem.
pub fn parse(text: &str, check_executables: bool) -> Result<Vec<Hotkey>, Vec<String>> {
    let raw = decode(text).map_err(|e| vec![e])?;
    if raw.schema != SCHEMA_VERSION {
        return Err(vec![format!(
            "schema {} is not {SCHEMA_VERSION}",
            raw.schema
        )]);
    }
    let (mut errors, mut out) = (Vec::<String>::new(), Vec::new());
    let mut ids = BTreeSet::new();
    let mut claimed: HashMap<Chord, Vec<(String, BTreeSet<String>)>> = HashMap::new();
    for r in raw.hotkey.unwrap_or_default() {
        let w = format!("hotkey '{}'", r.id);
        if r.id.is_empty()
            || r.id
                .chars()
                .any(|c| !c.is_ascii_lowercase() && !c.is_ascii_digit() && c != '-')
        {
            errors.push(format!("{w}: id must be [a-z0-9-]+"));
        }
        if !ids.insert(r.id.clone()) {
            errors.push(format!("{w}: id used twice"));
        }
        let enabled = r.enabled.unwrap_or(true);
        let mut apps = BTreeSet::new();
        if let Some(list) = &r.apps {
            if list.is_empty() {
                errors.push(format!("{w}: apps is empty (leave it out for everywhere)"));
            }
            for a in list {
                if !is_bundle_id(a) {
                    errors.push(format!(
                        "{w}: apps entry '{a}' is not a bundle id (e.g. com.google.Chrome)"
                    ));
                }
                if !apps.insert(a.clone()) {
                    errors.push(format!("{w}: apps lists {a} twice"));
                }
            }
        }
        let mut chord = None;
        match parse_chord(&r.keys, false) {
            Err(e) => errors.push(format!("{w}: {e}")),
            Ok(c) if c.carbon_modifiers == 0 && !c.is_function_key && apps.is_empty() => {
                errors.push(format!(
                    "{w}: '{}' is the bare key {} -- only with apps, never everywhere",
                    r.keys, c.canonical
                ));
            }
            Ok(c) => {
                if enabled {
                    for (other, other_apps) in claimed.get(&c).into_iter().flatten() {
                        if other_apps.is_empty()
                            || apps.is_empty()
                            || !other_apps.is_disjoint(&apps)
                        {
                            errors.push(format!(
                                "{w}: {} is already hotkey '{other}'{}",
                                c.canonical,
                                if other_apps.is_empty() && apps.is_empty() {
                                    ""
                                } else {
                                    " in an overlapping app scope"
                                }
                            ));
                        }
                    }
                    claimed
                        .entry(c.clone())
                        .or_default()
                        .push((r.id.clone(), apps.clone()));
                }
                chord = Some(c);
            }
        }
        let (mut steps, mut choices) = (Vec::new(), Vec::new());
        if let Some(raw_choices) = &r.choice {
            if r.run.is_some() || r.step.is_some() {
                errors.push(format!(
                    "{w}: has [[hotkey.choice]] and run or [[hotkey.step]] (one of the three)"
                ));
            }
            choices = parse_choices(raw_choices, &w, enabled, check_executables, &mut errors);
            if r.copy_selection.is_some() || r.repeat_run.is_some() {
                errors.push(format!(
                    "{w}: copy_selection and repeat_run are for run, not [[hotkey.choice]]"
                ));
            }
        }
        match (&r.run, &r.step) {
            (Some(_), Some(_)) => errors.push(format!(
                "{w}: has both run and [[hotkey.step]] (one or the other)"
            )),
            (None, None) if r.choice.is_none() => errors.push(format!(
                "{w}: has neither run nor [[hotkey.step]] nor [[hotkey.choice]]"
            )),
            (None, Some(raw_steps)) => {
                steps = parse_steps(raw_steps, &w, enabled, check_executables, &mut errors);
                if r.copy_selection.is_some() {
                    errors.push(format!(
                        "{w}: copy_selection is for run; a chain starts with key = \"cmd+c\""
                    ));
                }
                if r.repeat_run.is_some() || r.repeat_window_ms.is_some() {
                    errors.push(format!("{w}: repeat_run is for run, not [[hotkey.step]]"));
                }
            }
            _ => {}
        }
        let mut run = Vec::new();
        if let Some(raw_run) = &r.run {
            if raw_run.is_empty() {
                errors.push(format!("{w}: run is empty"));
            } else {
                run = expand_argv(raw_run);
                if !run[0].starts_with('/') {
                    errors.push(format!(
                        "{w}: run[0] must be an absolute path (got '{}')",
                        raw_run[0]
                    ));
                } else if check_executables && enabled && !executable(&run[0]) {
                    errors.push(format!("{w}: {} is not an executable file", run[0]));
                }
            }
        }
        let mut repeat_runs = Vec::new();
        for (n, cmd) in r.repeat_run.iter().flatten().enumerate() {
            if cmd.is_empty() {
                errors.push(format!("{w}: repeat_run[{n}] is empty"));
                continue;
            }
            let cmd = expand_argv(cmd);
            if !cmd[0].starts_with('/') {
                errors.push(format!("{w}: repeat_run[{n}][0] must be an absolute path"));
            } else if check_executables && enabled && !executable(&cmd[0]) {
                errors.push(format!("{w}: {} is not an executable file", cmd[0]));
            }
            repeat_runs.push(cmd);
        }
        let window_ms = r.repeat_window_ms.unwrap_or(400);
        if !(100..=2000).contains(&window_ms) {
            errors.push(format!("{w}: repeat_window_ms must be 100-2000"));
        }
        for k in r.env.iter().flat_map(|e| e.keys()) {
            if k.is_empty() || k.contains('=') {
                errors.push(format!("{w}: env name '{k}' is not valid"));
            }
        }
        if let Some(chord) = chord {
            out.push(Hotkey {
                name: r.name.clone().unwrap_or_else(|| r.id.clone()),
                id: r.id,
                chord,
                copy_selection: r.copy_selection.unwrap_or(false),
                run,
                env: r.env.unwrap_or_default(),
                enabled,
                steps,
                apps,
                choices,
                repeat_runs,
                repeat_window_s: window_ms as f64 / 1000.0,
            });
        }
    }
    if errors.is_empty() {
        Ok(out)
    } else {
        Err(errors)
    }
}

// ── The Hotkeys view's channel (HotkeyEditorIO.swift) ───────────────────────

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct EditorHotkey {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub raw: RawHotkey,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct EditorDocument {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    pub hotkeys: Vec<EditorHotkey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preamble: Option<String>,
    pub schema: i64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct WriteResult {
    pub changed: bool,
    pub conflict: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    pub errors: Vec<String>,
    pub ok: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckResult {
    pub errors: BTreeMap<String, Vec<String>>,
    pub ok: bool,
}

/// The file's preamble and each entry's note (comment lines above it and inside it), in file order.
pub fn notes(text: &str) -> (String, Vec<Option<String>>) {
    let lines: Vec<&str> = text.split('\n').collect();
    let starts: Vec<usize> = (0..lines.len())
        .filter(|&i| trim_ws(lines[i]) == "[[hotkey]]")
        .collect();
    let Some(&first) = starts.first() else {
        return (text.to_string(), Vec::new());
    };
    let is_comment = |l: &str| trim_ws(l).starts_with('#');
    let is_blank = |l: &str| trim_ws(l).is_empty();
    // The comment block (with blank lines inside it) that ends right above `end`.
    let leading = |end: usize, floor: usize| {
        let mut i = end;
        while i > floor && (is_comment(lines[i - 1]) || is_blank(lines[i - 1])) {
            i -= 1;
        }
        while i < end && is_blank(lines[i]) {
            i += 1;
        }
        i
    };
    let strip = |ls: &[&str]| -> Option<String> {
        let mut body: Vec<String> = ls
            .iter()
            .filter(|l| is_comment(l))
            .map(|l| {
                let t = &trim_ws(l)[1..];
                t.strip_prefix(' ').unwrap_or(t).to_string()
            })
            .collect();
        while body.first().is_some_and(|s| s.is_empty()) {
            body.remove(0);
        }
        while body.last().is_some_and(|s| s.is_empty()) {
            body.pop();
        }
        (!body.is_empty()).then(|| body.join("\n"))
    };
    let first_note = leading(first, 0);
    let mut preamble = lines[..first_note].join("\n");
    while preamble.ends_with('\n') {
        preamble.pop();
    }
    let mut out = Vec::new();
    for (k, &s) in starts.iter().enumerate() {
        let end = starts.get(k + 1).copied().unwrap_or(lines.len());
        let next_note = if k + 1 < starts.len() {
            leading(end, s + 1)
        } else {
            end
        };
        let lead = if k == 0 {
            &lines[first_note..s]
        } else {
            &lines[leading(s, starts[k - 1] + 1)..s]
        };
        let inner = &lines[s + 1..next_note];
        let parts: Vec<String> = [strip(lead), strip(inner)].into_iter().flatten().collect();
        out.push((!parts.is_empty()).then(|| parts.join("\n")));
    }
    (preamble, out)
}

pub fn export(path: &str) -> Result<EditorDocument, Vec<String>> {
    let data = std::fs::read(path).map_err(|_| vec![format!("{path} unreadable")])?;
    let text = String::from_utf8_lossy(&data).into_owned();
    let raw = decode(&text).map_err(|e| vec![e])?;
    let (preamble, notes) = notes(&text);
    let entries = raw.hotkey.unwrap_or_default();
    if notes.len() != entries.len() {
        return Err(vec![format!(
            "found {} [[hotkey]] lines but {} entries",
            notes.len(),
            entries.len()
        )]);
    }
    Ok(EditorDocument {
        schema: raw.schema,
        file: Some(path.to_string()),
        digest: Some(crate::polish::sha256_hex(&data)),
        expect_digest: None,
        preamble: Some(preamble),
        hotkeys: entries
            .into_iter()
            .zip(notes)
            .map(|(raw, note)| EditorHotkey { raw, note })
            .collect(),
    })
}

use crate::polish::{number as toml_number, q};

fn strings(a: &[String]) -> String {
    format!(
        "[{}]",
        a.iter().map(|s| q(s)).collect::<Vec<_>>().join(", ")
    )
}

fn bare_key(k: &str) -> String {
    if !k.is_empty()
        && k.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        k.to_string()
    } else {
        q(k)
    }
}

pub fn block(e: &EditorHotkey) -> String {
    let r = &e.raw;
    let mut l: Vec<String> = Vec::new();
    if let Some(note) = e.note.as_deref().filter(|n| !n.is_empty()) {
        for line in note.split('\n') {
            l.push(if line.is_empty() {
                "#".into()
            } else {
                format!("# {line}")
            });
        }
    }
    l.push("[[hotkey]]".into());
    l.push(format!("id = {}", q(&r.id)));
    if let Some(v) = &r.name {
        l.push(format!("name = {}", q(v)));
    }
    l.push(format!("keys = {}", q(&r.keys)));
    if let Some(v) = &r.apps {
        l.push(format!("apps = {}", strings(v)));
    }
    if let Some(v) = r.enabled {
        l.push(format!("enabled = {v}"));
    }
    if let Some(v) = r.copy_selection {
        l.push(format!("copy_selection = {v}"));
    }
    if let Some(v) = &r.env {
        l.push(format!(
            "env = {{ {} }}",
            v.iter()
                .map(|(k, x)| format!("{} = {}", bare_key(k), q(x)))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if let Some(v) = &r.run {
        l.push(format!("run = {}", strings(v)));
    }
    if let Some(v) = &r.repeat_run {
        l.push("repeat_run = [".into());
        for cmd in v {
            l.push(format!("  {},", strings(cmd)));
        }
        l.push("]".into());
    }
    if let Some(v) = r.repeat_window_ms {
        l.push(format!("repeat_window_ms = {v}"));
    }
    for s in r.step.iter().flatten() {
        l.push(String::new());
        l.push("[[hotkey.step]]".into());
        if let Some(v) = &s.key {
            l.push(format!("key = {}", q(v)));
        }
        if let Some(v) = s.times {
            l.push(format!("times = {v}"));
        }
        if let Some(v) = s.gap_ms {
            l.push(format!("gap_ms = {v}"));
        }
        if let Some(v) = s.delay {
            l.push(format!("delay = {}", toml_number(v)));
        }
        if let Some(v) = &s.run {
            l.push(format!("run = {}", strings(v)));
        }
        if let Some(v) = s.timeout {
            l.push(format!("timeout = {}", toml_number(v)));
        }
        if let Some(v) = &s.paste {
            l.push(format!("paste = {}", q(v)));
        }
        if let Some(v) = &s.paste_output {
            l.push(format!("paste_output = {}", strings(v)));
        }
        if let Some(v) = &s.menu {
            l.push(format!("menu = {}", strings(v)));
        }
    }
    for c in r.choice.iter().flatten() {
        l.push(String::new());
        l.push("[[hotkey.choice]]".into());
        l.push(format!("label = {}", q(&c.label)));
        l.push(format!("run = {}", strings(&c.run)));
    }
    l.join("\n")
}

pub fn render(doc: &EditorDocument, preamble: &str) -> String {
    let mut parts = vec![preamble.to_string()];
    parts.extend(doc.hotkeys.iter().map(block));
    parts.join("\n\n") + "\n"
}

/// Every problem, filed under the entry id it names ("" for the file as a whole).
pub fn problems(rendered: &str, check_executables: bool) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    if let Err(e) = parse(rendered, check_executables) {
        for m in e {
            let id = m
                .strip_prefix("hotkey '")
                .and_then(|rest| rest.find('\'').map(|end| rest[..end].to_string()));
            out.entry(id.unwrap_or_default()).or_default().push(m);
        }
    }
    out
}

pub fn check(doc: &EditorDocument, preamble: &str) -> CheckResult {
    let found = problems(&render(doc, preamble), true);
    CheckResult {
        ok: found.is_empty(),
        errors: found,
    }
}

/// Writes iff the file still has the digest the page loaded, the render passes the bridge's rules,
/// and it decodes back to exactly the entries (and notes) sent. Atomic.
pub fn write(doc: &EditorDocument, path: &str) -> WriteResult {
    let fail = |digest: Option<String>, errors: Vec<String>| WriteResult {
        ok: false,
        digest,
        errors,
        ..Default::default()
    };
    let Ok(data) = std::fs::read(path) else {
        return fail(None, vec![format!("{path} unreadable")]);
    };
    let current = crate::polish::sha256_hex(&data);
    if doc.expect_digest.as_deref() != Some(current.as_str()) {
        return WriteResult {
            conflict: true,
            ..fail(
                Some(current),
                vec!["the file changed since the page loaded it (reload to see the change)".into()],
            )
        };
    }
    let (preamble, _) = notes(&String::from_utf8_lossy(&data));
    let rendered = render(doc, &preamble);
    let found = problems(&rendered, true);
    if !found.is_empty() {
        return fail(Some(current), found.into_values().flatten().collect());
    }
    let sent: Vec<RawHotkey> = doc.hotkeys.iter().map(|h| h.raw.clone()).collect();
    if decode(&rendered)
        .map(|b| b.hotkey.unwrap_or_default())
        .ok()
        .as_ref()
        != Some(&sent)
    {
        return fail(Some(current), vec!["the rendered file does not decode back to the entries sent (a value TOML cannot carry?)".into()]);
    }
    let want: Vec<Option<String>> = doc
        .hotkeys
        .iter()
        .map(|h| h.note.clone().filter(|n| !n.is_empty()))
        .collect();
    if notes(&rendered).1 != want {
        return fail(
            Some(current),
            vec!["a note does not survive as comments (a line starting with [[hotkey]]?)".into()],
        );
    }
    if rendered.as_bytes() == data.as_slice() {
        return WriteResult {
            ok: true,
            digest: Some(current),
            ..Default::default()
        };
    }
    let tmp = format!("{path}.{}-write.{}", dictation_core::brand::identity::NAME, std::process::id());
    if let Err(e) =
        std::fs::write(&tmp, rendered.as_bytes()).and_then(|_| std::fs::rename(&tmp, path))
    {
        let _ = std::fs::remove_file(&tmp);
        return fail(Some(current), vec![format!("write failed: {e}")]);
    }
    WriteResult {
        ok: true,
        changed: true,
        digest: Some(crate::polish::sha256_hex(rendered.as_bytes())),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secure_input_drops_only_option_and_option_shift_chords() {
        let dropped = |k: &str| parse_chord(k, true).unwrap().dropped_under_secure_input();
        assert!(dropped("opt+s"));
        assert!(dropped("opt+shift+s"));
        assert!(dropped("opt+esc"));
        assert!(!dropped("ctrl+opt+s"));
        assert!(!dropped("opt+cmd+z"));
        assert!(!dropped("ctrl+esc"));
        assert!(!dropped("shift+cmd+t"));
        assert!(!dropped("f13"));
    }

    #[test]
    fn trigger_names_and_secure_input_lines() {
        assert_eq!(trigger_name("tts-read-en"), "com.vanjobber.dictation.hotkey.tts-read-en");
        let on = secure_input_on_line("Google Chrome (pid 40335)", &["tts-read-en=opt+s".into()]);
        assert!(on.starts_with("[hotkey] *** Secure Event Input is on, held by Google Chrome (pid 40335)"), "{on}");
        assert!(on.contains("tts-read-en=opt+s") && on.contains("notifyutil -p com.vanjobber.dictation.hotkey.<id>"), "{on}");
        let none = secure_input_on_line("loginwindow (pid 185)", &[]);
        assert!(none.contains("no snippet expands") && !none.contains("notifyutil"), "{none}");
    }

    #[test]
    fn secure_input_banner_names_holder_snippets_and_chords() {
        let (t, b) = secure_input_banner(&["Google Chrome (pid 40335)".into()], &["tts-read-en=opt+s".into()], 130.0);
        assert_eq!(t, "Snippets and Option shortcuts are paused");
        assert!(b.starts_with("Google Chrome has held Secure Input for 2 min"), "{b}");
        assert!(b.contains("snippets do not expand") && b.contains("opt+s type a character"), "{b}");
        assert!(b.ends_with("Switch to Google Chrome and click outside its password field, or close that sign-in page."), "{b}");
        let (t, b) = secure_input_banner(&["Orca (pid 1)".into(), "Google Chrome (pid 2)".into()], &[], 30.0);
        assert_eq!(t, "Snippets are paused");
        assert!(b.starts_with("Orca or Google Chrome has held Secure Input for 1 min"), "{b}");
    }

    #[test]
    fn chords_are_canonical() {
        let c = parse_chord("Option+Control+S", false).unwrap();
        assert_eq!(c.canonical, "ctrl+opt+s");
        assert_eq!(c.carbon_modifiers, CONTROL | OPTION);
        let f = parse_chord("fn+ctrl+opt+shift+cmd+i", false).unwrap();
        assert_eq!(f.canonical, "ctrl+opt+shift+cmd+fn+i");
        assert!(f.fn_ && f.carbon_modifiers & CARBON_FN_BIT != 0);
        assert_eq!(
            parse_chord("cmd+fn+f1", false).unwrap(),
            parse_chord("cmd+f1", false).unwrap()
        );
        assert_eq!(parse_chord("f13", false).unwrap().canonical, "f13");
        assert!(parse_chord("s", false)
            .unwrap_err()
            .contains("needs a modifier"));
        assert!(parse_chord("hyper+s", false)
            .unwrap_err()
            .contains("unknown modifier 'hyper'"));
        assert!(parse_chord("opt+alt+s", false)
            .unwrap_err()
            .contains("'opt' given twice"));
        assert_eq!(parse_chord("fn+home", false).unwrap().carbon_modifiers, 0);
    }

    #[test]
    fn steps_summarise_without_text() {
        let toml = "schema = 1\n[[hotkey]]\nid = \"b\"\nkeys = \"cmd+f1\"\napps = [\"com.apple.Safari\"]\n[[hotkey.step]]\nkey = \"opt+cmd+1\"\n[[hotkey.step]]\ndelay = 0.3\n[[hotkey.step]]\npaste = \"x\"\n[[hotkey.step]]\nmenu = [\"View\", \"Zoom In\"]\n[[hotkey.step]]\nkey = \"left\"\ntimes = 3\ngap_ms = 2\n";
        let h = parse(toml, true).unwrap();
        assert_eq!(h[0].list_line(), "b\tcmd+f1\tenabled\tcom.apple.Safari\t-\tkey opt+cmd+1 > delay 0.3s > paste (1 chars) > menu View > Zoom In > key left x3 @2ms");
    }

    #[test]
    fn swift_doubles() {
        assert_eq!(swift_double(6.0), "6.0");
        assert_eq!(swift_double(0.3), "0.3");
    }

    #[test]
    fn notes_round_trip() {
        let text = "# head\nschema = 1\n\n# first\n[[hotkey]]\nid = \"a\"\nkeys = \"opt+s\"\n# inside\nrun = [\"/bin/echo\"]\n\n[[hotkey]]\nid = \"b\"\nkeys = \"opt+d\"\nrun = [\"/bin/echo\"]\n";
        let (pre, n) = notes(text);
        assert_eq!(pre, "# head\nschema = 1");
        assert_eq!(n, vec![Some("first\ninside".to_string()), None]);
    }
}
