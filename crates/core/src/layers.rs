//! The settings folder: built-in defaults compiled into the binary, the person's own files layered
//! over them, and where each customization is read from (owner's decision, 2026-12-01: the app runs
//! on compiled-in defaults and loads every customization only from its own settings folder; the
//! repository ships examples only).
//!
//! - **Built-in defaults** are the bytes of `inkwire/examples/*.toml`, compiled in with
//!   `include_str!` ([`builtin`]), so the shipped examples and the defaults can never differ. A
//!   missing user file means the built-in defaults, never an error.
//! - **The settings folder** is each system's existing one (Mac and Linux `~/.config/dictation`,
//!   Windows its state folder under `%LOCALAPPDATA%`; `DICTATION_CONFIG_DIR` / `DICTATION_STATE_DIR`
//!   for a scratch copy). Its `config.toml` ([`FolderConfig`]) says, per customization, whether
//!   the built-in entries are added (`[builtin]`) and where the person's file is (`[files]`).
//! - **Merge rules** (hand-written, [`merge`]): scalars and `[table]` fields replace the built-in
//!   value one by one; snippets, polish templates and models, and hotkeys are keyed (trigger, id):
//!   the person's entry replaces the built-in one, `enabled = false` hides it; custom spellings and
//!   keyterms are a union, a person's entry with the same key wins, and `remove = [...]` drops
//!   built-in ones. Unknown keys are reported and ignored, never fatal.
//! - **Versions**: every file carries `schema = 1` (the key these files have always had; `version`
//!   is read as its alias). A newer version is refused with a message; older ones would be migrated
//!   in memory only ([`migrate_in_memory`]), never rewritten on disk.
//! - **Errors** carry `file:line:column` ([`Problem`]); a caller that already holds a good value
//!   keeps it ([`crate::kept::get_or_keep`]).
//!
//! A file named by an environment override (`DICTATION_SNIPPETS_FILE` and the others) is the whole
//! list: the built-in entries are not added. Those overrides name the exact file a test, a scratch
//! copy or a deploy wants.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use toml::{Table, Value};

/// The version every file of this build is written in.
pub const VERSION: i64 = 1;
/// The settings folder's own settings.
pub const CONFIG_FILE: &str = "config.toml";
/// Shown as a layer's origin for the compiled-in defaults.
pub const BUILTIN_ORIGIN: &str = "built-in";

/// The compiled-in defaults: the same bytes as `inkwire/examples/` (one file, two uses).
pub mod builtin {
    pub const SNIPPETS: &str = include_str!("../../../examples/snippets.toml");
    pub const CUSTOM_SPELLING: &str = include_str!("../../../examples/custom-spelling.toml");
    pub const KEYTERMS: &str = include_str!("../../../examples/keyterms.toml");
    pub const POLISH: &str = include_str!("../../../examples/polish.toml");
    pub const HOTKEYS: &str = include_str!("../../../examples/hotkeys.toml");
    pub const CONFIG: &str = include_str!("../../../examples/config.toml");
    pub const DEVICES: &str = include_str!("../../../examples/devices.toml");
}

/// One customization.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    Snippets,
    CustomSpelling,
    Keyterms,
    Polish,
    Hotkeys,
    /// Device profiles: a USB device's button runs an action ([`crate::devices`], item 474).
    Devices,
}

impl Kind {
    pub const ALL: [Kind; 6] = [Kind::Snippets, Kind::CustomSpelling, Kind::Keyterms, Kind::Polish, Kind::Hotkeys, Kind::Devices];

    /// The key in `config.toml`'s `[builtin]` and `[files]`.
    pub fn key(self) -> &'static str {
        match self {
            Kind::Snippets => "snippets",
            Kind::CustomSpelling => "custom_spelling",
            Kind::Keyterms => "keyterms",
            Kind::Polish => "polish",
            Kind::Hotkeys => "hotkeys",
            Kind::Devices => "devices",
        }
    }

    /// The file's name in the settings folder (and in `examples/`).
    pub fn file(self) -> &'static str {
        match self {
            Kind::Snippets => "snippets.toml",
            Kind::CustomSpelling => "custom-spelling.toml",
            Kind::Keyterms => "keyterms.toml",
            Kind::Polish => "polish.toml",
            Kind::Hotkeys => "hotkeys.toml",
            Kind::Devices => "devices.toml",
        }
    }

    /// The compiled-in default.
    pub fn builtin(self) -> &'static str {
        match self {
            Kind::Snippets => builtin::SNIPPETS,
            Kind::CustomSpelling => builtin::CUSTOM_SPELLING,
            Kind::Keyterms => builtin::KEYTERMS,
            Kind::Polish => builtin::POLISH,
            Kind::Hotkeys => builtin::HOTKEYS,
            Kind::Devices => builtin::DEVICES,
        }
    }

    pub fn from_key(k: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|x| x.key() == k)
    }

    fn spec(self) -> &'static Spec {
        match self {
            Kind::Snippets => &SNIPPETS,
            Kind::CustomSpelling => &CUSTOM_SPELLING,
            Kind::Keyterms => &KEYTERMS,
            Kind::Polish => &POLISH,
            Kind::Hotkeys => &HOTKEYS,
            Kind::Devices => &DEVICES,
        }
    }
}

// ── problems ─────────────────────────────────────────────────────────────────

/// A problem in a file, with where it is when that is known (`line` 0 = the whole file).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub file: String,
    pub line: usize,
    pub column: usize,
    pub message: String,
}

impl Problem {
    pub fn new(file: &str, message: impl Into<String>) -> Problem {
        Problem { file: file.to_string(), line: 0, column: 0, message: message.into() }
    }
    fn at(file: &str, text: &str, offset: usize, message: impl Into<String>) -> Problem {
        let (line, column) = line_column(text, offset);
        Problem { file: file.to_string(), line, column, message: message.into() }
    }
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.line > 0 {
            write!(f, "{}:{}:{}: {}", self.file, self.line, self.column, self.message)
        } else {
            write!(f, "{}: {}", self.file, self.message)
        }
    }
}

/// 1-based line and column (in characters) of a byte offset.
pub fn line_column(text: &str, offset: usize) -> (usize, usize) {
    let mut end = offset.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let before = &text[..end];
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().map(|l| l.chars().count()).unwrap_or(0) + 1;
    (line, column)
}

/// The first line that sets `key` at the top of a file (for a problem with no span of its own).
fn key_offset(text: &str, key: &str) -> Option<usize> {
    let mut at = 0;
    for l in text.split_inclusive('\n') {
        let t = l.trim_start();
        if t.starts_with('[') {
            return None;
        }
        if t.strip_prefix(key).is_some_and(|r| r.trim_start().starts_with('=')) {
            return Some(at + (l.len() - t.len()));
        }
        at += l.len();
    }
    None
}

/// A problem about the top-level `key` of `text`, placed at the line that sets it.
/// A problem at `key = ` inside `[table]` (the first such line after the table's header), else at the file.
pub fn problem_at_table_key(file: &str, text: &str, table: &str, key: &str, message: impl Into<String>) -> Problem {
    let header = format!("[{table}]");
    let mut at = 0;
    let mut inside = false;
    for l in text.split_inclusive('\n') {
        let t = l.trim_start();
        if t.starts_with('[') {
            inside = t.trim_end().starts_with(&header);
        } else if inside && t.strip_prefix(key).is_some_and(|r| r.trim_start().starts_with('=')) {
            return Problem::at(file, text, at + (l.len() - t.len()), message);
        }
        at += l.len();
    }
    Problem::new(file, message)
}

pub fn problem_at_key(file: &str, text: &str, key: &str, message: impl Into<String>) -> Problem {
    match key_offset(text, key) {
        Some(off) => Problem::at(file, text, off, message),
        None => Problem::new(file, message),
    }
}

/// A TOML document as a table, or the parse error at its line and column.
pub fn parse_table(file: &str, text: &str) -> Result<Table, Problem> {
    text.parse::<Table>().map_err(|e| {
        let off = e.span().map(|s| s.start).unwrap_or(0);
        Problem::at(file, text, off, e.message().trim().to_string())
    })
}

// ── versions ─────────────────────────────────────────────────────────────────

/// The file's version (`schema`, or its alias `version`), removed from the table; a missing one is
/// the current version. Refuses a newer version, a non-number and a disagreement between the two.
fn take_version(file: &str, text: &str, t: &mut Table) -> Result<i64, Problem> {
    let at = |k: &str, m: String| Problem::at(file, text, key_offset(text, k).unwrap_or(0), m);
    let read = |k: &str, v: Option<Value>| -> Result<Option<i64>, Problem> {
        match v {
            None => Ok(None),
            Some(Value::Integer(n)) => Ok(Some(n)),
            Some(other) => Err(at(k, format!("{k} must be a whole number (found {})", other.type_str()))),
        }
    };
    let s = read("schema", t.remove("schema"))?;
    let v = read("version", t.remove("version"))?;
    let n = match (s, v) {
        (Some(a), Some(b)) if a != b => return Err(at("version", format!("schema = {a} and version = {b} disagree"))),
        (a, b) => a.or(b).unwrap_or(VERSION),
    };
    if n > VERSION {
        let k = if s.is_some() { "schema" } else { "version" };
        return Err(at(k, format!("version {n} was written by a newer build (this one reads {VERSION}): update the app")));
    }
    if n < 1 {
        return Err(at("schema", format!("version {n} is not a version (1 or more)")));
    }
    Ok(n)
}

/// Brings a table written in an older version up to [`VERSION`], in memory only: the file on disk is
/// never rewritten. Version 1 is the first, so there is nothing to do yet; each later version adds
/// one step here.
pub fn migrate_in_memory(_kind: &str, version: i64, t: Table) -> Table {
    debug_assert!(version <= VERSION);
    t
}

// ── what each file holds ─────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// The person's entry replaces the built-in one with the same key; the entry may carry its own
    /// `enabled` (hotkeys), which is kept.
    Keyed,
    /// As `Keyed`, and `enabled = false` hides the built-in entry (the entry itself has no such
    /// field: snippets, polish templates and models).
    KeyedHide,
    /// A union: every layer's entries; one with the same key as a built-in entry replaces it.
    Union,
    /// As `Keyed`, but field by field: a later entry with the same key changes only the fields it
    /// sets, so `id` plus `enabled = false` turns a catalog entry off and `id` plus `action` remaps
    /// it, without repeating the rest (device profiles).
    KeyedPatch,
}

struct ListSpec {
    name: &'static str,
    key: &'static str,
    fields: &'static [&'static str],
    mode: Mode,
    norm: fn(&str) -> String,
}

struct Spec {
    scalars: &'static [&'static str],
    tables: &'static [(&'static str, &'static [&'static str])],
    lists: &'static [ListSpec],
    /// A scalar naming an entry of a list (`default_template` → `template`).
    refs: &'static [(&'static str, &'static str)],
    /// `remove = [...]` drops built-in entries of the union list.
    removable: bool,
}

fn exact(s: &str) -> String {
    s.to_string()
}
fn spelling_key(s: &str) -> String {
    crate::custom_spelling::key(s)
}
fn keyterm_key(s: &str) -> String {
    crate::keyterms::fold(s)
}

static SNIPPETS: Spec = Spec {
    scalars: &[crate::trigger_prefix::KEY, crate::trigger_prefix::EXEMPT_KEY],
    tables: &[("mac", &["apps", "skip_origins", "elsewhere"])],
    lists: &[ListSpec { name: "snippet", key: "trigger", fields: &["trigger", "text", "step", "apple", "expand", "match", "quiet", "erase", "origin", "enabled"], mode: Mode::KeyedHide, norm: exact }],
    refs: &[],
    removable: false,
};
static CUSTOM_SPELLING: Spec = Spec {
    scalars: &[],
    tables: &[],
    lists: &[ListSpec { name: "term", key: "replace", fields: &["replace", "heard", "origin", "enabled", "note"], mode: Mode::Union, norm: spelling_key }],
    refs: &[],
    removable: true,
};
static KEYTERMS: Spec = Spec {
    scalars: &[],
    tables: &[],
    lists: &[ListSpec { name: "keyterm", key: "term", fields: &["term", "kind"], mode: Mode::Union, norm: keyterm_key }],
    refs: &[],
    removable: true,
};
static POLISH: Spec = Spec {
    scalars: &["shared", "default_template", "default_model", "timeout_s"],
    tables: &[],
    lists: &[
        ListSpec { name: "template", key: "id", fields: &["id", "name", "prompt", "note", "enabled"], mode: Mode::KeyedHide, norm: exact },
        ListSpec { name: "model", key: "id", fields: &["id", "model", "label", "effort", "service_tier", "note", "enabled"], mode: Mode::KeyedHide, norm: exact },
    ],
    refs: &[("default_template", "template"), ("default_model", "model")],
    removable: false,
};
static DEVICES: Spec = Spec {
    scalars: &[],
    tables: &[],
    lists: &[ListSpec { name: crate::devices::LIST, key: "id", fields: &crate::devices::FIELDS, mode: Mode::KeyedPatch, norm: exact }],
    refs: &[],
    removable: false,
};
static HOTKEYS: Spec = Spec {
    scalars: &[],
    tables: &[],
    lists: &[ListSpec { name: "hotkey", key: "id", fields: &["id", "name", "keys", "copy_selection", "run", "repeat_run", "repeat_window_ms", "step", "choice", "apps", "env", "enabled"], mode: Mode::Keyed, norm: exact }],
    refs: &[],
    removable: false,
};

// ── one layer, cleaned ───────────────────────────────────────────────────────

/// One file as the merge reads it.
#[derive(Debug, Clone)]
pub struct Layer<'a> {
    /// `built-in`, or the file's path.
    pub origin: String,
    pub text: std::borrow::Cow<'a, str>,
}

impl<'a> Layer<'a> {
    pub fn builtin(kind: Kind) -> Layer<'static> {
        Layer { origin: BUILTIN_ORIGIN.into(), text: kind.builtin().into() }
    }
    fn is_builtin(&self) -> bool {
        self.origin == BUILTIN_ORIGIN
    }
}

struct Clean {
    table: Table,
    removes: Vec<String>,
    /// The original text would reach the typed parser unchanged (schema set, nothing dropped).
    verbatim: bool,
}

fn clean(kind: Kind, l: &Layer, warnings: &mut Vec<String>) -> Result<Clean, Problem> {
    let spec = kind.spec();
    let text = &*l.text;
    let mut t = parse_table(&l.origin, text)?;
    let had_schema = t.contains_key("schema") && !t.contains_key("version");
    let v = take_version(&l.origin, text, &mut t)?;
    let mut t = migrate_in_memory(kind.key(), v, t);
    let mut verbatim = had_schema;
    let mut removes = Vec::new();
    let mut warn = |w: String, verbatim: &mut bool| {
        warnings.push(w);
        *verbatim = false;
    };
    let keys: Vec<String> = t.keys().cloned().collect();
    for k in keys {
        if k == "remove" && spec.removable {
            let v = t.remove(&k).unwrap_or(Value::Boolean(false));
            let Some(list) = v.as_array().filter(|a| a.iter().all(Value::is_str)) else {
                return Err(Problem::at(&l.origin, text, key_offset(text, "remove").unwrap_or(0), "remove must be a list of strings"));
            };
            removes.extend(list.iter().filter_map(Value::as_str).map(String::from));
            verbatim = false;
            continue;
        }
        if spec.scalars.contains(&k.as_str()) {
            continue;
        }
        if let Some((_, fields)) = spec.tables.iter().find(|(n, _)| *n == k) {
            if let Some(Value::Table(inner)) = t.get_mut(&k) {
                let unknown: Vec<String> = inner.keys().filter(|f| !fields.contains(&f.as_str())).cloned().collect();
                for f in unknown {
                    inner.remove(&f);
                    warn(format!("{}: unknown key `{k}.{f}` (ignored)", l.origin), &mut verbatim);
                }
            }
            continue;
        }
        if let Some(ls) = spec.lists.iter().find(|s| s.name == k) {
            if let Some(Value::Array(items)) = t.get_mut(&k) {
                for (i, item) in items.iter_mut().enumerate() {
                    if let Value::Table(e) = item {
                        let unknown: Vec<String> = e.keys().filter(|f| !ls.fields.contains(&f.as_str())).cloned().collect();
                        for f in unknown {
                            e.remove(&f);
                            warn(format!("{}: unknown key `{f}` in {k} {} (ignored)", l.origin, i + 1), &mut verbatim);
                        }
                        if ls.mode == Mode::KeyedHide && e.contains_key("enabled") {
                            verbatim = false; // the typed parser has no such field: the merge applies it
                        }
                    }
                }
            }
            continue;
        }
        t.remove(&k);
        warn(format!("{}: unknown key `{k}` (ignored)", l.origin), &mut verbatim);
    }
    Ok(Clean { table: t, removes, verbatim })
}

// ── the merge ────────────────────────────────────────────────────────────────

/// The merged document every layer makes, ready for the customization's own parser.
#[derive(Debug, Clone, PartialEq)]
pub struct Merged {
    /// TOML text with `schema = 1`: a single layer's own bytes when nothing had to change.
    pub text: String,
    /// Every layer read, in order (`built-in` first when it is on).
    pub sources: Vec<String>,
    /// Unknown keys and the like: reported, never fatal.
    pub warnings: Vec<String>,
    /// Each effective value and the layer it came from, in the document's order: `snippet ";;sig"`,
    /// `template "brief"`, `default_template`, `mac.apps` (`dictation config show --origin`).
    pub origins: Vec<(String, String)>,
}

impl Merged {
    /// A short hash of the merged text (the reload's skip-if-unchanged).
    pub fn digest(&self) -> String {
        crate::polish::sha256_hex(self.text.as_bytes())[..16].to_string()
    }
}

/// One list entry while merging: the layer it came from (0 = the first, built-in when on) and its fields.
struct Entry {
    layer: usize,
    builtin: bool,
    fields: Table,
}

/// Layers `layers` (the built-in one first, when present) into one document by `kind`'s rules: a
/// later layer wins (a keyed entry, a union entry with the same key, a heard phrase, a scalar, a
/// table's field), `enabled = false` hides an earlier keyed entry, `remove` drops built-in union
/// entries.
pub fn merge(kind: Kind, layers: &[Layer]) -> Result<Merged, Problem> {
    let spec = kind.spec();
    let mut warnings = Vec::new();
    let sources: Vec<String> = layers.iter().map(|l| l.origin.clone()).collect();
    let mut cleaned = Vec::with_capacity(layers.len());
    for l in layers {
        cleaned.push((l.is_builtin(), clean(kind, l, &mut warnings)?));
    }
    if cleaned.is_empty() {
        return Ok(Merged { text: format!("schema = {VERSION}\n"), sources, warnings, origins: Vec::new() });
    }
    let mut out = Table::new();
    let mut scalar_origin: BTreeMap<String, usize> = BTreeMap::new();
    let mut lists: BTreeMap<&str, Vec<Entry>> = BTreeMap::new();
    let single = cleaned.len() == 1 && cleaned[0].1.verbatim;
    for (layer, (is_builtin, c)) in cleaned.into_iter().enumerate() {
        let removes: BTreeSet<String> = c.removes.iter().map(|r| r.trim().to_string()).collect();
        for (k, v) in c.table {
            if let Some(ls) = spec.lists.iter().find(|s| s.name == k) {
                let acc = lists.entry(ls.name).or_default();
                let Value::Array(items) = v else {
                    // Not a list of tables: the typed parser reports it.
                    out.insert(k, v);
                    continue;
                };
                for item in items {
                    let Value::Table(mut e) = item else { continue };
                    let key = e.get(ls.key).and_then(Value::as_str).map(ls.norm);
                    let same = |x: &Entry| key.is_some() && x.fields.get(ls.key).and_then(Value::as_str).map(ls.norm) == key;
                    let hide = ls.mode == Mode::KeyedHide && e.get("enabled").and_then(Value::as_bool) == Some(false);
                    if ls.mode == Mode::KeyedHide {
                        e.remove("enabled");
                    }
                    let new = Entry { layer, builtin: is_builtin, fields: e };
                    // A later entry replaces an earlier one with the same key (a union's entries of one
                    // layer stay as written: its parser reports a duplicate).
                    let at = if ls.mode == Mode::Union { acc.iter().position(|x| x.layer < layer && same(x)) } else { acc.iter().position(same) };
                    match (at, hide) {
                        (Some(i), true) => {
                            acc.remove(i);
                        }
                        (None, true) => {}
                        (Some(i), false) if ls.mode == Mode::KeyedPatch => {
                            let old = &mut acc[i];
                            old.fields.extend(new.fields);
                            old.layer = layer;
                        }
                        (Some(i), false) => acc[i] = new,
                        (None, false) => acc.push(new),
                    }
                }
            } else if let (Some(Value::Table(base)), Value::Table(add)) = (out.get_mut(&k), &v) {
                for (f, fv) in add {
                    base.insert(f.clone(), fv.clone());
                    scalar_origin.insert(format!("{k}.{f}"), layer);
                }
            } else {
                if let Value::Table(t) = &v {
                    for f in t.keys() {
                        scalar_origin.insert(format!("{k}.{f}"), layer);
                    }
                } else {
                    scalar_origin.insert(k.clone(), layer);
                }
                out.insert(k, v);
            }
        }
        if !removes.is_empty() {
            for ls in spec.lists.iter().filter(|s| s.mode == Mode::Union) {
                let wanted: BTreeSet<String> = removes.iter().map(|r| (ls.norm)(r)).collect();
                if let Some(acc) = lists.get_mut(ls.name) {
                    acc.retain(|x| !(x.builtin && x.fields.get(ls.key).and_then(Value::as_str).is_some_and(|k| wanted.contains(&(ls.norm)(k)))));
                }
            }
        }
    }
    if kind == Kind::CustomSpelling {
        if let Some(acc) = lists.get_mut("term") {
            yield_heard_phrases(acc);
        }
    }
    for (scalar, list) in spec.refs {
        let present = |id: &str| lists.get(list).is_some_and(|a| a.iter().any(|x| x.fields.get("id").and_then(Value::as_str) == Some(id)));
        let from_builtin = scalar_origin.get(*scalar).is_some_and(|l| layers[*l].is_builtin());
        if from_builtin && out.get(*scalar).and_then(Value::as_str).is_some_and(|id| !present(id)) {
            // The built-in default names an entry the person hid: the customization's own default
            // (its first entry) applies instead.
            out.remove(*scalar);
            scalar_origin.remove(*scalar);
        }
    }
    let mut origins: Vec<(String, String)> = scalar_origin.iter().map(|(k, l)| (k.clone(), layers[*l].origin.clone())).collect();
    for ls in spec.lists {
        for x in lists.get(ls.name).into_iter().flatten() {
            let key = x.fields.get(ls.key).and_then(Value::as_str).unwrap_or("?");
            origins.push((format!("{} {}", ls.name, Value::String(key.to_string())), layers[x.layer].origin.clone()));
        }
    }
    if single {
        return Ok(Merged { text: layers[0].text.to_string(), sources, warnings, origins });
    }
    for (name, acc) in lists {
        out.insert(name.to_string(), Value::Array(acc.into_iter().map(|x| Value::Table(x.fields)).collect()));
    }
    out.insert("schema".into(), Value::Integer(VERSION));
    let text = toml::to_string(&out).map_err(|e| Problem::new(sources.last().map(String::as_str).unwrap_or(BUILTIN_ORIGIN), format!("cannot write the merged settings: {e}")))?;
    Ok(Merged { text, sources, warnings, origins })
}

/// A heard phrase belongs to one term only: the term of the latest layer that lists it keeps it, an
/// earlier layer's term (the built-in ones included) loses it, and a term left with none is dropped.
/// Two terms of one layer that list the same phrase stay as they are (the parser refuses them).
fn yield_heard_phrases(acc: &mut Vec<Entry>) {
    let heard_key = |h: &str| crate::custom_spelling::key(&crate::custom_spelling::clean_heard(h));
    let heard = |x: &Entry| x.fields.get("heard").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(heard_key).collect::<Vec<_>>();
    let mut latest: BTreeMap<String, usize> = BTreeMap::new();
    for x in acc.iter() {
        for h in heard(x) {
            let l = latest.entry(h).or_insert(x.layer);
            *l = (*l).max(x.layer);
        }
    }
    acc.retain_mut(|x| {
        let layer = x.layer;
        let Some(Value::Array(h)) = x.fields.get_mut("heard") else { return true };
        let before = h.len();
        h.retain(|v| v.as_str().is_none_or(|s| latest.get(&heard_key(s)).is_none_or(|l| *l <= layer)));
        before == 0 || !h.is_empty()
    });
}

// ── the settings folder's config.toml ────────────────────────────────────────

/// Keys a system adds to `config.toml` (Windows' settings, the Mac's delivery hosts).
#[derive(Clone, Copy, Default)]
pub struct Known {
    pub scalars: &'static [&'static str],
    pub tables: &'static [(&'static str, &'static [&'static str])],
}

const FILE_KEYS: [&str; 8] = ["snippets", "custom_spelling", "keyterms", "keyterms_common", "keyterms_contacts", "polish", "hotkeys", "devices"];

/// `config.toml` in the settings folder, with this computer's overlays ([`FolderConfig::load_for`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FolderConfig {
    /// `[builtin]`: a kind set to false reads the person's file alone.
    pub builtin: BTreeMap<Kind, bool>,
    /// `[files]`: where a customization's file is, as written.
    pub files: BTreeMap<String, String>,
    /// The system's own keys ([`Known`]), for its own parser.
    pub extra: Table,
    pub warnings: Vec<String>,
    /// This computer's short name: its overlay `hosts/<computer>.toml` (empty: no host overlay).
    pub computer: String,
    /// Each value's file (`builtin.snippets`, `files.polish`, `delivery.sway_host`, `hotkey`), for
    /// `dictation config show --origin`; a value not listed is the built-in default.
    pub origins: BTreeMap<String, String>,
}

/// The folder of per-computer overlays in the settings folder (`hosts/<computer>.toml`).
pub const HOSTS_DIR: &str = "hosts";
/// This computer's untracked overrides of `config.toml` (git ignores `*.local.toml` in the starter template).
pub const CONFIG_LOCAL_FILE: &str = "config.local.toml";

/// `x.local.toml` for `x.toml`: the untracked, this-computer-only overlay of a file.
pub fn local_name(file: &str) -> String {
    format!("{}.local.toml", file.trim_end_matches(".toml"))
}

/// `x.d` for `x.toml`: the drop-in folder of a file (one file per entry allowed).
pub fn dropin_name(file: &str) -> String {
    format!("{}.d", file.trim_end_matches(".toml"))
}

/// The drop-in files of `folder` in file-name order: `*.toml`, skipping names that start with `.` or
/// `_` (drafts) and sync-conflict copies (each a warning, never read). A file iCloud Drive has not
/// downloaded yet stands in the list under its real name, so reading it reports it unavailable (the
/// last good set stays). A missing folder is no files.
pub fn dropins(folder: &Path, computer: &str) -> (Vec<PathBuf>, Vec<String>) {
    let Ok(rd) = std::fs::read_dir(folder) else { return (Vec::new(), Vec::new()) };
    let names: BTreeSet<String> = rd.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    let (mut files, mut warnings) = (Vec::new(), Vec::new());
    for n in &names {
        if let Some(real) = n.strip_prefix('.').and_then(|r| r.strip_suffix(".icloud")) {
            if real.ends_with(".toml") && !real.starts_with('_') && !names.contains(real) {
                files.push(folder.join(real));
            }
            continue;
        }
        if n.starts_with('.') || n.starts_with('_') || !n.ends_with(".toml") {
            continue;
        }
        if let Some(orig) = crate::folders::conflict_copy_of(n, &|o| names.contains(o), computer) {
            warnings.push(format!("{}: a sync-conflict copy of {orig} (not read): compare the two, keep one, delete the other", folder.join(n).display()));
            continue;
        }
        files.push(folder.join(n));
    }
    files.sort();
    (files, warnings)
}

impl FolderConfig {
    /// Parses `text` (the file `file`); unknown keys warn.
    pub fn parse(file: &str, text: &str, known: Known) -> Result<FolderConfig, Problem> {
        Self::parse_layer(file, text, known, false)
    }

    /// One layer: `config.toml`, a host overlay (`host`: its customization tables `[snippets]`,
    /// `[hotkeys]`… belong to the customizations, not to config) or `config.local.toml`.
    fn parse_layer(file: &str, text: &str, known: Known, host: bool) -> Result<FolderConfig, Problem> {
        let mut t = parse_table(file, text)?;
        let v = take_version(file, text, &mut t)?;
        let t = migrate_in_memory("config", v, t);
        let mut c = FolderConfig::default();
        let bad = |k: &str, m: String| Problem::at(file, text, text.find(&format!("[{k}]")).unwrap_or(0), m);
        for (k, v) in t {
            if host && Kind::from_key(&k).is_some() {
                continue;
            }
            match (k.as_str(), v) {
                ("builtin", Value::Table(b)) => {
                    for (bk, bv) in b {
                        match (Kind::from_key(&bk), bv) {
                            (Some(kind), Value::Boolean(on)) => {
                                c.builtin.insert(kind, on);
                            }
                            (Some(_), other) => return Err(bad("builtin", format!("builtin.{bk} must be true or false (found {})", other.type_str()))),
                            (None, _) => c.warnings.push(format!("{file}: unknown key `builtin.{bk}` (ignored)")),
                        }
                    }
                }
                ("files", Value::Table(f)) => {
                    for (fk, fv) in f {
                        match (FILE_KEYS.contains(&fk.as_str()), fv) {
                            (true, Value::String(p)) => {
                                c.files.insert(fk, p);
                            }
                            (true, other) => return Err(bad("files", format!("files.{fk} must be a path (found {})", other.type_str()))),
                            (false, _) => c.warnings.push(format!("{file}: unknown key `files.{fk}` (ignored)")),
                        }
                    }
                }
                (k @ ("builtin" | "files"), _) => return Err(Problem::new(file, format!("{k} must be a table ([{k}])"))),
                (k, v) if known.scalars.contains(&k) => {
                    c.extra.insert(k.to_string(), v);
                }
                (k, Value::Table(mut inner)) if known.tables.iter().any(|(n, _)| *n == k) => {
                    let fields = known.tables.iter().find(|(n, _)| *n == k).map(|(_, f)| *f).unwrap_or(&[]);
                    let unknown: Vec<String> = inner.keys().filter(|f| !fields.contains(&f.as_str())).cloned().collect();
                    for f in unknown {
                        inner.remove(&f);
                        c.warnings.push(format!("{file}: unknown key `{k}.{f}` (ignored)"));
                    }
                    c.extra.insert(k.to_string(), Value::Table(inner));
                }
                (k, _) => c.warnings.push(format!("{file}: unknown key `{k}` (ignored)")),
            }
        }
        for k in c.builtin.keys() {
            c.origins.insert(format!("builtin.{}", k.key()), file.to_string());
        }
        for k in c.files.keys() {
            c.origins.insert(format!("files.{k}"), file.to_string());
        }
        for (k, v) in &c.extra {
            match v {
                Value::Table(inner) => inner.keys().for_each(|f| {
                    c.origins.insert(format!("{k}.{f}"), file.to_string());
                }),
                _ => {
                    c.origins.insert(k.clone(), file.to_string());
                }
            }
        }
        Ok(c)
    }

    /// `over` applied on top of `self`: each key of `[builtin]`, `[files]` and every table one by
    /// one, scalars replaced.
    fn overlay(&mut self, over: FolderConfig) {
        self.builtin.extend(over.builtin);
        self.files.extend(over.files);
        for (k, v) in over.extra {
            match (self.extra.get_mut(&k), v) {
                (Some(Value::Table(base)), Value::Table(add)) => base.extend(add),
                (_, v) => {
                    self.extra.insert(k, v);
                }
            }
        }
        self.warnings.extend(over.warnings);
        self.origins.extend(over.origins);
    }

    /// The files whose change can change the settings for `computer`, in precedence order:
    /// `config.toml`, `hosts/<computer>.toml`, its drop-ins, `config.local.toml` (and the drop-in folder).
    pub fn layer_paths(dir: &Path, computer: &str) -> Vec<PathBuf> {
        let mut v = vec![dir.join(CONFIG_FILE)];
        if !computer.is_empty() {
            let host = dir.join(HOSTS_DIR).join(format!("{computer}.toml"));
            v.push(host.clone());
            v.push(dir.join(HOSTS_DIR).join(format!("{computer}.d")));
            v.extend(dropins(&dir.join(HOSTS_DIR).join(format!("{computer}.d")), computer).0);
        }
        v.push(dir.join(CONFIG_LOCAL_FILE));
        v
    }

    /// Reads `dir/config.toml`: a missing file is all defaults (no host overlay; [`Self::load_for`]
    /// adds it).
    pub fn load(dir: &Path, known: Known) -> Result<FolderConfig, Problem> {
        Self::load_for(dir, known, "")
    }

    /// The settings for `computer`, layered (one precedence chain): `config.toml`, then
    /// `hosts/<computer>.toml`, then `hosts/<computer>.d/*.toml` in name order, then
    /// `config.local.toml`; each key replaces the one before. A missing file is skipped; one that
    /// cannot be read or is not downloaded yet is a problem (the caller keeps its last good settings).
    pub fn load_for(dir: &Path, known: Known, computer: &str) -> Result<FolderConfig, Problem> {
        let mut c = FolderConfig { computer: computer.to_string(), ..Default::default() };
        for path in Self::layer_paths(dir, computer) {
            if path.extension().is_some_and(|e| e == "d") {
                continue;
            }
            let host = path.parent().is_some_and(|p| p.starts_with(dir.join(HOSTS_DIR)));
            match crate::folders::read(&path) {
                crate::folders::Read::Text(t) => c.overlay(FolderConfig::parse_layer(&path.display().to_string(), &t, known, host)?),
                crate::folders::Read::Missing => {}
                crate::folders::Read::Unavailable(m) => return Err(Problem::new(&path.display().to_string(), m)),
            }
        }
        Ok(c)
    }

    /// Whether the built-in entries of `kind` are added (default yes).
    pub fn builtin_on(&self, kind: Kind) -> bool {
        self.builtin.get(&kind).copied().unwrap_or(true)
    }

    /// `[files].key` resolved: `~/` from `home`, a relative path from the settings folder `dir`.
    pub fn file(&self, key: &str, dir: &Path, home: &Path) -> Option<PathBuf> {
        self.files.get(key).map(|p| resolve_path(p, dir, home))
    }
}

/// `~/x` under `home`, a relative path under `dir`, an absolute one as it is.
pub fn resolve_path(p: &str, dir: &Path, home: &Path) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/") {
        home.join(rest)
    } else if Path::new(p).is_absolute() {
        PathBuf::from(p)
    } else {
        dir.join(p)
    }
}

// ── where a customization comes from ─────────────────────────────────────────

/// Who named a customization's file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// An environment override: the exact file, the built-in entries not added.
    Env,
    /// `config.toml` `[files]`.
    Setting,
    /// The file of that name in the settings folder.
    Default,
}

/// A customization's files and whether the built-in entries go under them.
#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    pub kind: Kind,
    pub builtin: bool,
    /// The person's files, in layer order ([`resolve`]: the file, its drop-ins, this computer's
    /// overlays, the local file). A missing one is skipped.
    pub files: Vec<PathBuf>,
    /// The settings folder (a file under its `hosts/` is an overlay: its `[<kind>]` table is the layer).
    pub dir: PathBuf,
    /// The file the person edits (keyterms: their own list), the editor channels' target.
    pub own_file: PathBuf,
    /// Keyterms only: the generated contacts list (`keyterms-contacts.toml`, or its override), also
    /// in `files`; the editor shows it read-only.
    pub contacts: Option<PathBuf>,
    /// The drop-in folders read (their own changes count for a reload).
    pub dirs: Vec<PathBuf>,
    /// Sync-conflict copies skipped in the drop-in folders.
    pub warnings: Vec<String>,
    pub source: Source,
    /// A `config.toml` `[files]` path that was not used (hotkeys: only the settings folder's file is
    /// read, so a removed repository or worktree can never take every hotkey with it; 2026-12-02).
    pub ignored: Option<PathBuf>,
}

impl Resolved {
    /// Exactly `files`, in order, no built-in entries (a command given `--file F...`): read by the
    /// same layer rules as the settings folder `dir`, so a file under `dir/hosts/` is still an
    /// overlay whose `[<kind>]` table is the layer. The person's own file is the last one.
    pub fn explicit(kind: Kind, files: Vec<PathBuf>, dir: PathBuf) -> Resolved {
        let own_file = files.last().cloned().unwrap_or_default();
        Resolved { kind, builtin: false, files, dir, own_file, contacts: None, dirs: Vec::new(), warnings: Vec::new(), source: Source::Env, ignored: None }
    }

    /// The file the person edits (keyterms: their own list), the editor channels' target.
    pub fn own(&self) -> PathBuf {
        self.own_file.clone()
    }
}

/// A customization's files: `env(name)` (an override) wins, then `config.toml`, then the settings
/// folder. Keyterms read three files (common, own, contacts), each overridable on its own. Hotkeys
/// take no `config.toml` path: they are read from the settings folder's `hotkeys.toml` only (or an
/// environment override, which tests and scratch copies use), and a `[files] hotkeys` setting is
/// reported in [`Resolved::ignored`] (2026-12-02: a live Mac's hotkeys file sat in a temporary
/// worktree, and removing the worktree unregistered every hotkey).
///
/// THE PRECEDENCE CHAIN (2026-12-02, one for every customization and system), each layer over the
/// one before: the built-in entries (unless `[builtin]` turns them off); the file (`[files]` or the
/// folder's); its drop-in folder `<name>.d/*.toml` in file-name order; this computer's overlay
/// `hosts/<computer>.toml` (its `[<kind>]` table) and that overlay's drop-ins `hosts/<computer>.d/`;
/// the untracked `<name>.local.toml`. Keyterms read `keyterms-common.toml` first and the generated
/// `keyterms-contacts.toml` just before the local file. An environment override replaces the whole
/// chain with its one file.
pub fn resolve(kind: Kind, dir: &Path, home: &Path, cfg: &FolderConfig, env: &dyn Fn(&str) -> Option<PathBuf>) -> Resolved {
    let one = |var: &str, key: &str, name: &str| -> (PathBuf, Source) {
        if let Some(p) = env(var) {
            return (p, Source::Env);
        }
        match cfg.file(key, dir, home) {
            Some(p) => (p, Source::Setting),
            None => (dir.join(name), Source::Default),
        }
    };
    let var = |k: Kind| match k {
        Kind::Snippets => "DICTATION_SNIPPETS_FILE",
        Kind::CustomSpelling => "DICTATION_CUSTOM_SPELLING_FILE",
        Kind::Keyterms => "DICTATION_KEYTERMS_FILE",
        Kind::Polish => "DICTATION_POLISH_FILE",
        Kind::Hotkeys => "DICTATION_HOTKEYS_FILE",
        Kind::Devices => "DICTATION_DEVICES_FILE",
    };
    let mut ignored = None;
    let (base, own, contacts, source) = if kind == Kind::Hotkeys {
        match env(var(kind)) {
            Some(p) => (vec![p.clone()], p, None, Source::Env),
            None => {
                ignored = cfg.file(kind.key(), dir, home).filter(|p| *p != dir.join(kind.file()));
                (vec![dir.join(kind.file())], dir.join(kind.file()), None, Source::Default)
            }
        }
    } else if kind == Kind::Keyterms {
        let common = one("DICTATION_KEYTERMS_COMMON_FILE", "keyterms_common", "keyterms-common.toml");
        let own = one(var(kind), kind.key(), kind.file());
        let contacts = one("DICTATION_KEYTERMS_CONTACTS_FILE", "keyterms_contacts", "keyterms-contacts.toml");
        let source = if own.1 == Source::Env || common.1 == Source::Env { Source::Env } else { own.1 };
        (vec![common.0, own.0.clone()], own.0, Some(contacts.0), source)
    } else {
        let (p, s) = one(var(kind), kind.key(), kind.file());
        (vec![p.clone()], p, None, s)
    };
    let contacts_file = contacts.clone();
    let mut files = base;
    let (mut dirs, mut warnings) = (Vec::new(), Vec::new());
    if source != Source::Env {
        // The layers in the settings folder (never for an environment override: that file is the whole list).
        let mut add_dir = |d: PathBuf, files: &mut Vec<PathBuf>| {
            let (f, w) = dropins(&d, &cfg.computer);
            files.extend(f);
            warnings.extend(w);
            dirs.push(d);
        };
        add_dir(dir.join(dropin_name(kind.file())), &mut files);
        if !cfg.computer.is_empty() {
            let hosts = dir.join(HOSTS_DIR);
            files.push(hosts.join(format!("{}.toml", cfg.computer)));
            add_dir(hosts.join(format!("{}.d", cfg.computer)), &mut files);
        }
        files.extend(contacts);
        files.push(dir.join(local_name(kind.file())));
    } else {
        files.extend(contacts);
    }
    Resolved { kind, builtin: source != Source::Env && cfg.builtin_on(kind), files, dir: dir.to_path_buf(), own_file: own, contacts: contacts_file, dirs, warnings, source, ignored }
}

/// Whether `f` is one of this computer's overlays (under `dir/hosts/`): its `[<kind>]` table is the layer.
fn is_host_overlay(f: &Path, dir: &Path) -> bool {
    f.parent().is_some_and(|p| p.starts_with(dir.join(HOSTS_DIR)))
}

/// The layers of `r`: the built-in one when it is on, then every person's file that exists. A file
/// that exists but cannot be read, or that a cloud drive has not downloaded yet, is a problem (never
/// silently the defaults).
pub fn layers(r: &Resolved) -> Result<Vec<Layer<'static>>, Problem> {
    layers_over(r, &[])
}

/// [`layers`] with some files' text given instead of read (`over`: path and text), so a save can be
/// checked against every layer before it is written (the key-term panel, `keyterm_panel`).
pub fn layers_over(r: &Resolved, over: &[(PathBuf, String)]) -> Result<Vec<Layer<'static>>, Problem> {
    let mut out = Vec::new();
    if r.builtin {
        out.push(Layer::builtin(r.kind));
    }
    for f in &r.files {
        let read = match over.iter().find(|(p, _)| p == f) {
            Some((_, t)) => crate::folders::Read::Text(t.clone()),
            None => crate::folders::read(f),
        };
        match read {
            crate::folders::Read::Text(t) if is_host_overlay(f, &r.dir) => {
                // A host overlay holds every customization's table: this kind's is the layer.
                let origin = f.display().to_string();
                let mut table = parse_table(&origin, &t)?;
                match table.remove(r.kind.key()) {
                    Some(Value::Table(mine)) => {
                        let text = toml::to_string(&mine).map_err(|e| Problem::new(&origin, e.to_string()))?;
                        out.push(Layer { origin: format!("{origin} [{}]", r.kind.key()), text: text.into() });
                    }
                    Some(other) => return Err(Problem::new(&origin, format!("{} must be a table ([{}]), found {}", r.kind.key(), r.kind.key(), other.type_str()))),
                    None => {}
                }
            }
            crate::folders::Read::Text(t) => out.push(Layer { origin: f.display().to_string(), text: t.into() }),
            crate::folders::Read::Missing => {}
            // Not on this computer yet, or unreadable: never "missing", so the caller keeps its last good set.
            crate::folders::Read::Unavailable(m) => return Err(Problem::new(&f.display().to_string(), m)),
        }
    }
    Ok(out)
}

/// The merged document of `r` ([`layers`] then [`merge`]).
pub fn load(r: &Resolved) -> Result<Merged, Problem> {
    let mut m = merge(r.kind, &layers(r)?)?;
    if let Some(p) = &r.ignored {
        m.warnings.push(ignored_warning(r, p));
    }
    m.warnings.extend(r.warnings.iter().cloned());
    Ok(m)
}

/// The rules a merged document must meet beyond its parser, which hold on every system whether or
/// not its binary parses that customization: today `snippets.toml`'s `trigger_prefix` and
/// `trigger_prefix_exempt` ([`crate::trigger_prefix`]). Empty: none broken.
pub fn rule_problems(kind: Kind, m: &Merged) -> Vec<Problem> {
    match kind {
        Kind::Snippets => crate::trigger_prefix::problems(m),
        Kind::Devices => crate::devices::problems(m),
        _ => Vec::new(),
    }
}

/// The kinds that have rules of their own ([`rule_problems`]), checked even where a system does not
/// read them (devices: the whole profile list is the rule, so every system refuses the same file).
pub const RULED: [Kind; 2] = [Kind::Snippets, Kind::Devices];

/// The warning for a `[files]` path [`resolve`] did not use.
pub fn ignored_warning(r: &Resolved, p: &Path) -> String {
    format!(
        "config.toml [files] {} = {} is ignored: {} are read only from {} (copy the file there)",
        r.kind.key(),
        p.display(),
        r.kind.key(),
        r.own().display()
    )
}

/// Whether the person's own file of `r` exists (the last-good rule's "own file": [`crate::last_good`]).
pub fn own_file_exists(r: &Resolved) -> bool {
    r.own().is_file()
}

/// A customization built from `r`'s files and kept until one changes ([`crate::kept::get_or_keep_own`]):
/// a failed build keeps the last good value, and so does a person's own file that vanished (a deleted
/// file, a cloud drive or disk holding the settings folder not mounted), which `say` reports once.
pub fn kept_load<T, E>(slot: &std::sync::Mutex<crate::kept::Kept<T>>, r: &Resolved, dir: &Path, say: &dyn Fn(&str), build: impl FnOnce() -> Result<T, E>) -> (Option<std::sync::Arc<T>>, Option<E>) {
    crate::kept::get_or_keep_own(slot, &stamp_paths(r, dir), own_file_exists(r), build, || say(&format!("{} is gone (deleted, or its folder is not mounted) -- keeping the last good {}", r.own().display(), r.kind.key())))
}

/// Every path whose change can change `r`'s merged document (for [`crate::kept`] stamps).
pub fn stamp_paths(r: &Resolved, dir: &Path) -> Vec<PathBuf> {
    let mut v = vec![dir.join(CONFIG_FILE), dir.join(CONFIG_LOCAL_FILE)];
    v.extend(r.files.iter().cloned());
    v.extend(r.dirs.iter().cloned()); // a drop-in added or removed changes its folder
    v
}

/// One problem line from a customization parser's messages, naming the layers it came from.
pub fn parser_problem(m: &Merged, errors: &[String]) -> Problem {
    let file = m.sources.iter().rev().find(|s| *s != BUILTIN_ORIGIN).cloned().unwrap_or_else(|| BUILTIN_ORIGIN.into());
    let over = if m.sources.len() > 1 { format!(" (merged over {})", m.sources[..m.sources.len() - 1].join(", ")) } else { String::new() };
    Problem::new(&file, format!("{}{over}", errors.join("; ")))
}

// ── the typed customizations dictation-core parses ───────────────────────────

/// The custom spelling of `r`, merged and checked.
pub fn custom_spelling(r: &Resolved) -> Result<(Vec<crate::custom_spelling::Term>, Merged), Problem> {
    let m = load(r)?;
    crate::custom_spelling::parse_terms(&m.text).map(|t| (t, m.clone())).map_err(|e| parser_problem(&m, &e))
}

/// The polish settings of `r`, merged and checked; None when there is nothing to merge (the
/// built-in styles turned off and no file: no polish, every dictation as spoken).
pub fn polish(r: &Resolved) -> Result<Option<(crate::polish::Settings, Merged)>, Problem> {
    let l = layers(r)?;
    if l.is_empty() {
        return Ok(None);
    }
    let m = merge(r.kind, &l)?;
    crate::polish::parse(&m.text).map(|s| Some((s, m.clone()))).map_err(|e| parser_problem(&m, &e))
}

/// The keyterms of `r`: the built-in list, then the person's files in order, unioned by the
/// keyterms rules (the first listing of a term is kept, with a warning) after the person's own
/// entries have replaced built-in ones and `remove` has dropped built-in ones. Returns the list and
/// the warnings (duplicates, unknown keys).
pub fn keyterms(r: &Resolved) -> Result<(Vec<crate::keyterms::Keyterm>, Vec<String>), Vec<String>> {
    let (lists, mut warnings) = keyterm_lists(r, false)?;
    let (list, mut dup) = crate::keyterms::union(&lists)?;
    warnings.append(&mut dup);
    Ok((list, warnings))
}

/// One layer's keyterms: its origin (a file, `<file> [keyterms]` for a host overlay, or the built-in list) and its entries.
pub type KeytermList = (String, Vec<crate::keyterms::Keyterm>);

/// THE keyterms reader (item 565): every layer of `r` as the app reads it, before the union: each
/// layer's origin and its list, the built-in one already reduced by the person's `remove` and own
/// entries, plus the unknown-key warnings. A host overlay contributes only its `[keyterms]` table
/// ([`layers`]), so the other customizations' tables beside it (`[devices]`, `[snippets]`) are never
/// read as keyterms. Every keyterms command (lint, list, the editor's channel, the Mac's stats) and
/// the app go through here, so they cannot drift (2026-12-13: lint and list read each file raw and
/// refused `hosts/<computer>.toml` once it held `[devices]`). `strict` (lint): an unknown key is an
/// error, not an ignored warning.
pub fn keyterm_lists(r: &Resolved, strict: bool) -> Result<(Vec<KeytermList>, Vec<String>), Vec<String>> {
    keyterm_lists_over(r, strict, &[])
}

/// [`keyterm_lists`] with some files' text given instead of read (`over`: path and text, [`layers_over`]),
/// so the key-term panel (item 567) checks a save against every layer before it writes anything.
pub fn keyterm_lists_over(r: &Resolved, strict: bool, over: &[(PathBuf, String)]) -> Result<(Vec<KeytermList>, Vec<String>), Vec<String>> {
    let layers = layers_over(r, over).map_err(|p| vec![p.to_string()])?;
    let mut warnings = Vec::new();
    let mut lists: Vec<(String, Vec<crate::keyterms::Keyterm>)> = Vec::new();
    let mut errors = Vec::new();
    let mut removed: BTreeSet<String> = BTreeSet::new();
    for l in &layers {
        let parsed = (|| -> Result<(Vec<crate::keyterms::Keyterm>, Vec<String>), Vec<String>> {
            let mut unknown = Vec::new();
            let c = clean(Kind::Keyterms, l, &mut unknown).map_err(|p| vec![p.to_string()])?;
            if strict && !unknown.is_empty() {
                return Err(unknown.iter().map(|w| w.trim_end_matches(" (ignored)").to_string()).collect());
            }
            warnings.append(&mut unknown);
            let text = if c.verbatim { l.text.to_string() } else { merge(Kind::Keyterms, std::slice::from_ref(l)).map_err(|p| vec![p.to_string()])?.text };
            let list = crate::keyterms::parse(&text).map_err(|e| e.into_iter().map(|m| format!("{}: {m}", l.origin)).collect::<Vec<_>>())?;
            Ok((list, c.removes))
        })();
        match parsed {
            Ok((list, removes)) => {
                removed.extend(removes.iter().map(|r| crate::keyterms::fold(r)));
                lists.push((l.origin.clone(), list));
            }
            Err(e) => errors.extend(e),
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    if r.builtin {
        let theirs: BTreeSet<String> = lists.iter().skip(1).flat_map(|(_, l)| l.iter().map(|k| crate::keyterms::fold(&k.term))).collect();
        if let Some((_, b)) = lists.first_mut() {
            b.retain(|k| {
                let f = crate::keyterms::fold(&k.term);
                !removed.contains(&f) && !theirs.contains(&f)
            });
        }
    }
    Ok((lists, warnings))
}

/// Where each effective keyterm comes from: the first of the person's layers that lists it, else the
/// built-in list (`dictation config show --origin`).
pub fn keyterm_origins(r: &Resolved) -> Result<Vec<(String, String)>, Vec<String>> {
    let (list, _) = keyterms(r)?;
    let layers = layers(r).map_err(|p| vec![p.to_string()])?;
    let parsed: Vec<(String, BTreeSet<String>)> = layers
        .iter()
        .map(|l| {
            let terms = merge(Kind::Keyterms, std::slice::from_ref(l)).ok().and_then(|m| crate::keyterms::parse(&m.text).ok()).unwrap_or_default();
            (l.origin.clone(), terms.iter().map(|k| crate::keyterms::fold(&k.term)).collect())
        })
        .collect();
    Ok(list
        .iter()
        .map(|k| {
            let f = crate::keyterms::fold(&k.term);
            let from = parsed.iter().find(|(o, set)| o != BUILTIN_ORIGIN && set.contains(&f)).or_else(|| parsed.iter().find(|(_, set)| set.contains(&f)));
            (format!("keyterm {}", Value::String(k.term.clone())), from.map(|(o, _)| o.clone()).unwrap_or_else(|| BUILTIN_ORIGIN.into()))
        })
        .collect())
}

// ── adopt: this device's own files, the built-in entries off ─────────────────

/// What `dictation config adopt` records, so `--revert` undoes exactly what it did.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AdoptRecord {
    /// The settings folder adopt wrote into (the record sits in the state folder, which outlives a change
    /// of settings folder); empty in a record from before 2026-12-02, which sat in that folder itself.
    #[serde(default)]
    pub dir: String,
    pub mode: String,
    pub from: String,
    /// Files copied into the settings folder: name → SHA-256 of the copy.
    pub copied: BTreeMap<String, String>,
    /// config.toml as adopt wrote it (SHA-256), and whether it created the file.
    pub config_sha256: String,
    pub created_config: bool,
    /// config.toml before adopt replaced it (adopt only replaces its own).
    pub previous_config: Option<String>,
    pub at: String,
}

/// adopt's record, in the state folder (never the settings folder, which holds only the person's files).
pub const ADOPT_RECORD: &str = crate::folders::ADOPT_RECORD;

/// The files `adopt` takes from a folder: name there → `[files]` key.
/// config.toml's table for the speech endpoint the Mac serves (`[orca_speech] port`; 0 is off), the persistent
/// form of `DICTATION_ORCA_SPEECH_PORT` (item 805: a bare install turned it off in its plist).
pub const ORCA_SPEECH_TABLE: &str = "orca_speech";

pub const ADOPT_FILES: [(&str, &str); 5] = [
    ("snippets.toml", "snippets"),
    ("custom-spelling.toml", "custom_spelling"),
    ("keyterms-common.toml", "keyterms_common"),
    ("keyterms.toml", "keyterms"),
    ("polish.toml", "polish"),
];

/// The plan: which files, copied or pointed at, and the config.toml that results.
#[derive(Debug, Clone, PartialEq)]
pub struct AdoptPlan {
    pub dir: PathBuf,
    /// The state folder, where adopt keeps its record.
    pub state: PathBuf,
    pub copy: bool,
    pub from: PathBuf,
    /// `[files]` key → the file it is taken from.
    pub files: Vec<(String, PathBuf)>,
    /// A hotkeys file to seed the settings folder's `hotkeys.toml` with: copied only when the folder
    /// has none, never pointed at (hotkeys are read from the settings folder only), never overwriting.
    pub hotkeys: Option<PathBuf>,
    /// The kinds whose built-in entries are turned off.
    pub builtin_off: Vec<Kind>,
    /// Other settings the device keeps (`--set delivery.sway_host=h`): table, key, string value.
    pub extra: Vec<(String, String, String)>,
}

/// The settings [`AdoptPlan::from_env`] carries, by their variables' names after the prefix. A variable that names one
/// of them under another prefix is not the app's: it is never read, and never passed over in silence either.
const CARRIED: [&str; 9] = ["SNIPPETS_FILE", "CUSTOM_SPELLING_FILE", "POLISH_FILE", "KEYTERMS_FILE", "KEYTERMS_COMMON_FILE", "KEYTERMS_CONTACTS_FILE", "DEVICES_FILE", "HOTKEYS_FILE", "ORCA_SPEECH_PORT"];

impl AdoptPlan {
    /// `from` (a folder holding the customizations by their usual names) and `hotkeys` (a file),
    /// for the settings folder `dir`. Every kind's built-in entries go off but the device catalog's
    /// (product data, not a person's list: a profile is turned off in devices.toml): the device keeps exactly
    /// the files it has.
    pub fn new(dir: &Path, state: &Path, from: &Path, hotkeys: Option<&Path>, copy: bool) -> AdoptPlan {
        let files: Vec<(String, PathBuf)> = ADOPT_FILES.iter().map(|(n, k)| (k.to_string(), from.join(n))).filter(|(_, p)| p.is_file()).collect();
        let hotkeys = hotkeys.filter(|h| h.is_file()).map(Path::to_path_buf);
        AdoptPlan { dir: dir.to_path_buf(), state: state.to_path_buf(), copy, from: from.to_path_buf(), files, hotkeys, builtin_off: Kind::ALL.into_iter().filter(|k| *k != Kind::Devices).collect(), extra: Vec::new() }
    }

    fn file_name(key: &str) -> &'static str {
        ADOPT_FILES.iter().find(|(_, k)| *k == key).map(|(n, _)| *n).unwrap_or("snippets.toml")
    }

    /// The config.toml this plan writes.
    pub fn config_text(&self) -> String {
        let mut s = String::from("# Written by `dictation config adopt`: this device reads its own customization files only (the\n# built-in entries are off). `dictation config adopt --revert` undoes it. See inkwire/examples/config.toml.\nversion = 1\n\n[builtin]\n");
        for k in Kind::ALL {
            s.push_str(&format!("{} = {}\n", k.key(), !self.builtin_off.contains(&k)));
        }
        if !self.copy && !self.files.is_empty() {
            s.push_str("\n[files]\n");
            for (k, p) in &self.files {
                s.push_str(&format!("{k} = {}\n", toml_str(&p.display().to_string())));
            }
        }
        let mut tables: Vec<&str> = self.extra.iter().map(|(t, _, _)| t.as_str()).collect();
        tables.dedup();
        for t in tables {
            s.push_str(&format!("\n[{t}]\n"));
            for (_, k, v) in self.extra.iter().filter(|(x, _, _)| x == t) {
                s.push_str(&format!("{k} = {}\n", toml_str(v)));
            }
        }
        s
    }

    /// The plan that carries a bare install's LaunchAgent environment into the settings folder (item 805, 2026-12-22):
    /// an app bundle's agent is started from the bundle's own plist and never sees the `DICTATION_*` variables the
    /// bare install's plist set, so a family Mac moving to the app lost its snippets, key terms and the speech
    /// listener's off switch. Each variable becomes what the settings folder says for it: a customization's file a
    /// `[files]` entry (pointed at, never copied; the built-in entries off, as an environment override's whole list
    /// had them), the hotkeys file the folder's hotkeys.toml when it has none, `DICTATION_ORCA_SPEECH_PORT`
    /// `[orca_speech] port`. Only the app's own prefix is read (`env::PREFIX`); other variables (PATH) are skipped,
    /// unless they name one of these settings under another prefix. `Ok(None)`: nothing to carry. `Err`: a variable
    /// this cannot carry or does not read, named, so the move stops before the switch instead of dropping it.
    pub fn from_env(dir: &Path, state: &Path, env: &[(String, String)]) -> Result<Option<AdoptPlan>, String> {
        let mut plan = AdoptPlan { dir: dir.to_path_buf(), state: state.to_path_buf(), copy: false, from: PathBuf::new(), files: Vec::new(), hotkeys: None, builtin_off: Vec::new(), extra: Vec::new() };
        let (mut unknown, mut foreign) = (Vec::new(), Vec::new());
        for (name, value) in env {
            let Some(rest) = name.strip_prefix(crate::env::PREFIX) else {
                if CARRIED.iter().any(|s| name.strip_suffix(s).is_some_and(|p| p.ends_with('_'))) {
                    foreign.push(name.as_str());
                }
                continue;
            };
            let file = |key: &str| (key.to_string(), PathBuf::from(value));
            match rest {
                "SNIPPETS_FILE" => plan.files.push(file("snippets")),
                "CUSTOM_SPELLING_FILE" => plan.files.push(file("custom_spelling")),
                "POLISH_FILE" => plan.files.push(file("polish")),
                "KEYTERMS_FILE" => plan.files.push(file("keyterms")),
                "KEYTERMS_COMMON_FILE" => plan.files.push(file("keyterms_common")),
                "KEYTERMS_CONTACTS_FILE" => plan.files.push(file("keyterms_contacts")),
                "DEVICES_FILE" => plan.files.push(file("devices")),
                "HOTKEYS_FILE" => plan.hotkeys = Some(PathBuf::from(value)),
                "ORCA_SPEECH_PORT" => {
                    if value.trim().parse::<u16>().is_err() {
                        unknown.push(format!("{name}={value} (not a port number)"));
                    }
                    plan.extra.push((ORCA_SPEECH_TABLE.to_string(), "port".to_string(), value.trim().to_string()));
                }
                _ => unknown.push(name.clone()),
            }
        }
        if !foreign.is_empty() {
            return Err(format!("the bare install's LaunchAgent sets {}, which the app does not read (its variables start with {}): rename them in the plist, or name the files in the settings folder's config.toml", foreign.join(", "), crate::env::PREFIX));
        }
        if !unknown.is_empty() {
            return Err(format!("the bare install's LaunchAgent sets {}, which the app cannot carry into its settings folder", unknown.join(", ")));
        }
        if let Some((n, p)) = plan.files.iter().find(|(_, p)| !p.is_file()) {
            return Err(format!("the bare install's LaunchAgent names {} for {n}, which is not a file", p.display()));
        }
        if plan.files.is_empty() && plan.hotkeys.is_none() && plan.extra.is_empty() {
            return Ok(None);
        }
        if !plan.files.is_empty() {
            plan.builtin_off = Kind::ALL.into_iter().filter(|k| *k != Kind::Devices).collect();
        }
        Ok(Some(plan))
    }

    /// `table.key=value` (an adopt `--set`), checked: both names plain words.
    pub fn parse_set(arg: &str) -> Option<(String, String, String)> {
        let (path, value) = arg.split_once('=')?;
        let (t, k) = path.split_once('.')?;
        let word = |w: &str| !w.is_empty() && w.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        (word(t) && word(k) && t != "builtin" && t != "files").then(|| (t.to_string(), k.to_string(), value.to_string()))
    }
}

fn toml_str(s: &str) -> String {
    Value::String(s.to_string()).to_string()
}

/// The JSON report of an adopt run.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct AdoptReport {
    pub ok: bool,
    pub applied: bool,
    pub actions: Vec<String>,
    pub refused: Vec<String>,
}

fn sha_file(p: &Path) -> Option<String> {
    std::fs::read(p).ok().map(|b| crate::polish::sha256_hex(&b))
}

fn write_atomic(p: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = p.with_extension("tmp-adopt");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, p)
}

/// Runs the plan (`apply` false: says what it would do). Never moves or overwrites a person's
/// file: a copy target that exists with other bytes is refused, and a config.toml that adopt did not
/// write is refused unless it already says the same.
pub fn adopt(plan: &AdoptPlan, apply: bool, now: &str) -> AdoptReport {
    let mut r = AdoptReport { applied: apply, ..Default::default() };
    let cfg_path = plan.dir.join(CONFIG_FILE);
    let rec_path = plan.state.join(ADOPT_RECORD);
    let want = plan.config_text();
    let prior = read_record(&plan.dir, &plan.state);
    let current = std::fs::read_to_string(&cfg_path).ok();
    let ours = |c: &str| prior.as_ref().is_some_and(|p| p.config_sha256 == crate::polish::sha256_hex(c.as_bytes()));
    match current.as_deref() {
        Some(c) if c == want => r.actions.push(format!("{} already says this; unchanged", cfg_path.display())),
        Some(c) if !ours(c) => r.refused.push(format!("{} exists and was not written by adopt: merge by hand (wanted:\n{want})", cfg_path.display())),
        Some(_) => r.actions.push(format!("rewrite {} (adopt's own, from an earlier run)", cfg_path.display())),
        None => r.actions.push(format!("write {}", cfg_path.display())),
    }
    let mut copied = prior.as_ref().map(|p| p.copied.clone()).unwrap_or_default();
    let mut to_copy: Vec<(PathBuf, PathBuf, String)> = Vec::new();
    if plan.copy {
        for (key, src) in &plan.files {
            let name = AdoptPlan::file_name(key);
            let dst = plan.dir.join(name);
            let s = sha_file(src).unwrap_or_default();
            match sha_file(&dst) {
                Some(d) if d == s => r.actions.push(format!("{} already holds {}'s bytes", dst.display(), src.display())),
                Some(_) => r.refused.push(format!("{} exists with other bytes: never overwritten", dst.display())),
                None => {
                    r.actions.push(format!("copy {} -> {}", src.display(), dst.display()));
                    to_copy.push((src.clone(), dst, s));
                }
            }
        }
    }
    // Hotkeys are seeded, never pointed at and never overwritten: the settings folder's own file wins.
    if let Some(src) = &plan.hotkeys {
        let dst = plan.dir.join(Kind::Hotkeys.file());
        let s = sha_file(src).unwrap_or_default();
        match sha_file(&dst) {
            Some(d) if d == s => r.actions.push(format!("{} already holds {}'s bytes", dst.display(), src.display())),
            Some(_) => r.actions.push(format!("keep {} (the settings folder's own hotkeys; {} not copied)", dst.display(), src.display())),
            None => {
                r.actions.push(format!("copy {} -> {} (hotkeys are read from the settings folder only)", src.display(), dst.display()));
                to_copy.push((src.clone(), dst, s));
            }
        }
    }
    r.ok = r.refused.is_empty();
    if !apply || !r.ok {
        return r;
    }
    // Nothing is written unless every step can be: a refusal above leaves the folder as it was.
    for (src, dst, s) in to_copy {
        if let Err(e) = std::fs::read(&src).and_then(|b| write_atomic(&dst, &b)) {
            r.refused.push(format!("copy {}: {e}", dst.display()));
            r.ok = false;
            return r;
        }
        copied.insert(dst.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), s);
    }
    if current.as_deref() != Some(want.as_str()) {
        if let Err(e) = write_atomic(&cfg_path, want.as_bytes()) {
            r.refused.push(format!("write {}: {e}", cfg_path.display()));
            r.ok = false;
            return r;
        }
    }
    let rec = AdoptRecord {
        dir: plan.dir.display().to_string(),
        mode: if plan.copy { "copy" } else { "point" }.into(),
        from: plan.from.display().to_string(),
        copied,
        config_sha256: crate::polish::sha256_hex(want.as_bytes()),
        created_config: prior.as_ref().map(|p| p.created_config).unwrap_or(current.is_none()),
        previous_config: prior.as_ref().and_then(|p| p.previous_config.clone()),
        at: now.to_string(),
    };
    if let Err(e) = serde_json::to_vec_pretty(&rec).map_err(std::io::Error::other).and_then(|b| write_atomic(&rec_path, &b)) {
        r.refused.push(format!("write {}: {e}", rec_path.display()));
        r.ok = false;
    } else if plan.dir != plan.state {
        let _ = std::fs::remove_file(plan.dir.join(ADOPT_RECORD)); // an older build's, now in the state folder
    }
    r
}

/// adopt's record: the state folder's, else one an older build left in the settings folder (the
/// state move at the app's start takes it over; a CLI run before that start still finds it).
fn read_record(dir: &Path, state: &Path) -> Option<AdoptRecord> {
    let ours = |r: &AdoptRecord| r.dir.is_empty() || Path::new(&r.dir) == dir;
    [state, dir].iter().find_map(|d| std::fs::read(d.join(ADOPT_RECORD)).ok().and_then(|b| serde_json::from_slice::<AdoptRecord>(&b).ok()).filter(ours))
}

/// Undoes [`adopt`]: removes the copies it made (only while they still hold the copied bytes) and
/// its config.toml (only while unchanged), then its record. A file edited since is kept and named.
pub fn adopt_revert(dir: &Path, state: &Path, apply: bool) -> AdoptReport {
    let mut r = AdoptReport { applied: apply, ..Default::default() };
    let Some(rec) = read_record(dir, state) else {
        r.actions.push(format!("no {} in {}: nothing to revert", ADOPT_RECORD, state.display()));
        r.ok = true;
        return r;
    };
    for (name, sha) in &rec.copied {
        let p = dir.join(name);
        match sha_file(&p) {
            None => r.actions.push(format!("{} already gone", p.display())),
            Some(s) if &s == sha => {
                r.actions.push(format!("remove {} (adopt's copy)", p.display()));
                if apply {
                    let _ = std::fs::remove_file(&p);
                }
            }
            Some(_) => r.refused.push(format!("{} was edited since adopt copied it: kept", p.display())),
        }
    }
    let cfg = dir.join(CONFIG_FILE);
    match sha_file(&cfg) {
        None => {}
        Some(s) if s == rec.config_sha256 => {
            if rec.created_config {
                r.actions.push(format!("remove {} (adopt wrote it)", cfg.display()));
                if apply {
                    let _ = std::fs::remove_file(&cfg);
                }
            } else if let Some(prev) = &rec.previous_config {
                r.actions.push(format!("restore {} as it was", cfg.display()));
                if apply {
                    let _ = write_atomic(&cfg, prev.as_bytes());
                }
            }
        }
        Some(_) => r.refused.push(format!("{} was edited since adopt wrote it: kept", cfg.display())),
    }
    if apply {
        let _ = std::fs::remove_file(state.join(ADOPT_RECORD));
        let _ = std::fs::remove_file(dir.join(ADOPT_RECORD));
    }
    r.ok = true;
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lay(origin: &str, text: &str) -> Layer<'static> {
        Layer { origin: origin.into(), text: text.to_string().into() }
    }

    #[test]
    fn every_builtin_default_parses_as_its_example() {
        for k in Kind::ALL {
            let m = merge(k, &[Layer::builtin(k)]).unwrap_or_else(|p| panic!("{p}"));
            assert_eq!(m.text, k.builtin(), "{k:?}: a lone built-in layer is its own bytes");
            assert!(m.warnings.is_empty(), "{k:?}: {:?}", m.warnings);
        }
        crate::custom_spelling::parse_terms(builtin::CUSTOM_SPELLING).unwrap();
        crate::keyterms::parse(builtin::KEYTERMS).unwrap();
        crate::polish::parse(builtin::POLISH).unwrap();
        let c = FolderConfig::parse("config.toml", builtin::CONFIG, Known::default()).unwrap();
        assert!(c.warnings.is_empty(), "{:?}", c.warnings);
        assert!(Kind::ALL.iter().all(|k| c.builtin_on(*k)), "the example's [builtin] is the default");
    }

    #[test]
    fn a_parse_error_names_its_file_line_and_column() {
        let p = merge(Kind::Polish, &[Layer::builtin(Kind::Polish), lay("/s/polish.toml", "schema = 1\ntimeout_s = = 3\n")]).unwrap_err();
        assert_eq!((p.file.as_str(), p.line, p.column), ("/s/polish.toml", 2, 13), "{p}");
        assert!(p.to_string().starts_with("/s/polish.toml:2:13: "), "{p}");
        let p = merge(Kind::Snippets, &[lay("/s/snippets.toml", "# a\nschema = 2\n")]).unwrap_err();
        assert_eq!(p.line, 2, "{p}");
        assert!(p.message.contains("newer build"), "{p}");
        let p = merge(Kind::Snippets, &[lay("x", "schema = 1\nversion = 2\n")]).unwrap_err();
        assert!(p.message.contains("disagree"), "{p}");
    }

    #[test]
    fn a_lone_file_reaches_its_parser_byte_for_byte_and_version_is_schemas_alias() {
        let t = "# mine\nschema = 1\n[[term]]\nreplace = \"Zed\"\nheard = [\"zedd\"]\n";
        assert_eq!(merge(Kind::CustomSpelling, &[lay("f", t)]).unwrap().text, t);
        let m = merge(Kind::CustomSpelling, &[lay("f", "version = 1\n[[term]]\nreplace = \"Zed\"\nheard = [\"zedd\"]\n")]).unwrap();
        assert_eq!(crate::custom_spelling::parse_terms(&m.text).unwrap()[0].replace, "Zed");
        let m = merge(Kind::CustomSpelling, &[lay("f", "[[term]]\nreplace = \"Zed\"\nheard = [\"zedd\"]\n")]).unwrap();
        assert!(crate::custom_spelling::parse_terms(&m.text).is_ok(), "no version at all is the current one");
    }

    #[test]
    fn unknown_keys_warn_and_are_dropped_never_fatal() {
        let m = merge(Kind::Keyterms, &[lay("k", "schema = 1\ncolour = 1\n[[keyterm]]\nterm = \"Zed\"\nkind = \"term\"\nweight = 3\n")]).unwrap();
        assert_eq!(m.warnings.len(), 2, "{:?}", m.warnings);
        assert!(m.warnings[0].contains("`colour`") && m.warnings[1].contains("`weight` in keyterm 1"), "{:?}", m.warnings);
        assert_eq!(crate::keyterms::parse(&m.text).unwrap().len(), 1, "the deny_unknown_fields parser never sees them");
    }

    #[test]
    fn snippets_are_keyed_by_trigger_the_persons_win_and_enabled_false_hides() {
        let mine = "schema = 1\n[mac]\nelsewhere = \"none\"\n[[snippet]]\ntrigger = ';;shrug'\ntext = 'mine'\n[[snippet]]\ntrigger = ';;mail'\nenabled = false\n[[snippet]]\ntrigger = 'zz'\ntext = 'new'\n";
        let m = merge(Kind::Snippets, &[Layer::builtin(Kind::Snippets), lay("mine", mine)]).unwrap();
        let t: Table = m.text.parse().unwrap();
        let s = t["snippet"].as_array().unwrap();
        let trig: Vec<&str> = s.iter().map(|e| e["trigger"].as_str().unwrap()).collect();
        assert_eq!(trig, [";;shrug", ";;sig", "zz"], "replaced in place, hidden, added at the end");
        assert_eq!(s[0]["text"].as_str(), Some("mine"));
        assert!(s.iter().all(|e| e.get("enabled").is_none()), "the snippet parser never sees enabled");
        assert_eq!(t["mac"]["elsewhere"].as_str(), Some("none"), "a [mac] field replaced");
        assert_eq!(t["mac"]["apps"].as_array().map(Vec::len), Some(2), "the other [mac] fields kept");
    }

    #[test]
    fn spellings_union_the_persons_win_heard_phrases_move_and_remove_drops() {
        let mine = "schema = 1\nremove = [\"macos\"]\n[[term]]\nreplace = \"github\"\nheard = [\"get hub\"]\n[[term]]\nreplace = \"Jay Script\"\nheard = [\"java script\"]\n";
        let m = merge(Kind::CustomSpelling, &[Layer::builtin(Kind::CustomSpelling), lay("mine", mine)]).unwrap();
        let terms = crate::custom_spelling::parse_terms(&m.text).unwrap_or_else(|e| panic!("{e:?}\n{}", m.text));
        let r: Vec<&str> = terms.iter().map(|t| t.replace.as_str()).collect();
        assert_eq!(r, ["github", "Jay Script"], "GitHub replaced by key, JavaScript lost its only phrase, macOS removed");
    }

    #[test]
    fn polish_templates_are_keyed_and_a_hidden_default_falls_back() {
        let mine = "schema = 1\ntimeout_s = 12\n[[template]]\nid = \"structured\"\nenabled = false\n[[template]]\nid = \"mine\"\nname = \"Mine\"\nprompt = \"Task: my own polish, twenty characters at least.\"\n";
        let m = merge(Kind::Polish, &[Layer::builtin(Kind::Polish), lay("mine", mine)]).unwrap();
        let s = crate::polish::parse(&m.text).unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(s.timeout_s, 12.0);
        assert!(s.template("structured").is_none() && s.template("mine").is_some());
        assert_eq!(s.default_template, "clean", "the built-in default was hidden: the first template");
        assert_eq!(s.default_model, "terra-fast", "built-in models kept");
        let m = merge(Kind::Polish, &[Layer::builtin(Kind::Polish), lay("mine", "schema = 1\ndefault_template = \"nope\"\n")]).unwrap();
        assert!(crate::polish::parse(&m.text).is_err(), "the person's own wrong default is still reported");
    }

    #[test]
    fn hotkeys_keep_their_own_enabled() {
        let m = merge(Kind::Hotkeys, &[Layer::builtin(Kind::Hotkeys), lay("mine", "schema = 1\n[[hotkey]]\nid = \"open-terminal\"\nkeys = \"ctrl+opt+cmd+t\"\nrun = [\"/usr/bin/open\", \"-a\", \"Terminal\"]\nenabled = true\n")]).unwrap();
        let t: Table = m.text.parse().unwrap();
        let h = t["hotkey"].as_array().unwrap();
        assert_eq!(h.len(), 1);
        assert_eq!(h[0]["enabled"].as_bool(), Some(true));
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("layers-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn keyterms_union_keeps_the_old_rules_between_the_persons_files() {
        let d = tmp("kt");
        std::fs::write(d.join("keyterms-common.toml"), "schema = 1\n[[keyterm]]\nterm = \"Acme Labs\"\nkind = \"name\"\n").unwrap();
        std::fs::write(d.join("keyterms.toml"), "schema = 1\nremove = [\"nothing\"]\n[[keyterm]]\nterm = \"AcmeLabs\"\nkind = \"term\"\n").unwrap();
        let none = |_: &str| None;
        let mut cfg = FolderConfig::default();
        let r = resolve(Kind::Keyterms, &d, &d, &cfg, &none);
        assert!(r.builtin && r.source == Source::Default);
        let (l, w) = keyterms(&r).unwrap();
        assert_eq!(l.len(), 1, "the first listing kept");
        assert_eq!(l[0].kind, crate::keyterms::Kind::Name);
        assert!(w.iter().any(|w| w.contains("first is kept")), "{w:?}");
        cfg.builtin.insert(Kind::Keyterms, false);
        assert!(!resolve(Kind::Keyterms, &d, &d, &cfg, &none).builtin);
        let env = |k: &str| (k == "DICTATION_KEYTERMS_FILE").then(|| d.join("keyterms.toml"));
        let r = resolve(Kind::Keyterms, &d, &d, &FolderConfig::default(), &env);
        assert!(!r.builtin && r.source == Source::Env, "an environment override is the exact file");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn folder_config_resolves_files_and_warns_on_unknown_keys() {
        let c = FolderConfig::parse("c.toml", "version = 1\nmystery = 2\n[builtin]\nsnippets = false\nnope = true\n[files]\nsnippets = \"~/a/s.toml\"\npolish = \"p.toml\"\n", Known::default()).unwrap();
        assert!(!c.builtin_on(Kind::Snippets) && c.builtin_on(Kind::Polish));
        assert_eq!(c.warnings.len(), 2, "{:?}", c.warnings);
        assert_eq!(c.file("snippets", Path::new("/d"), Path::new("/h")), Some(PathBuf::from("/h/a/s.toml")));
        assert_eq!(c.file("polish", Path::new("/d"), Path::new("/h")), Some(PathBuf::from("/d/p.toml")));
        let p = FolderConfig::parse("c.toml", "[builtin]\nsnippets = \"no\"\n", Known::default()).unwrap_err();
        assert!(p.message.contains("true or false"), "{p}");
        let known = Known { scalars: &["hotkey"], tables: &[("delivery", &["sway_host"])] };
        let c = FolderConfig::parse("c.toml", "hotkey = \"auto\"\n[delivery]\nsway_host = \"h\"\nx = 1\n", known).unwrap();
        assert_eq!(c.extra.len(), 2);
        assert_eq!(c.warnings.len(), 1);
    }

    #[test]
    fn a_missing_file_is_the_builtin_defaults_and_none_at_all_is_empty() {
        let d = tmp("missing");
        let none = |_: &str| None;
        let r = resolve(Kind::Polish, &d, &d, &FolderConfig::default(), &none);
        let (s, m) = polish(&r).unwrap().unwrap();
        assert_eq!(m.sources, [BUILTIN_ORIGIN]);
        assert!(!s.templates.is_empty(), "built-in polish styles, never raw text");
        let mut cfg = FolderConfig::default();
        cfg.builtin.insert(Kind::CustomSpelling, false);
        let r = resolve(Kind::CustomSpelling, &d, &d, &cfg, &none);
        assert!(custom_spelling(&r).unwrap().0.is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn hotkeys_are_read_from_the_settings_folder_only() {
        // 2026-12-02: config.toml named a hotkeys file inside a worktree; removing the worktree left none.
        let d = tmp("hk-folder");
        let elsewhere = d.join("repo").join("hotkeys.toml");
        let none = |_: &str| None;
        let cfg = FolderConfig::parse("c.toml", &format!("[builtin]\nhotkeys = false\n[files]\nhotkeys = {}\n", toml_str(&elsewhere.display().to_string())), Known::default()).unwrap();
        let r = resolve(Kind::Hotkeys, &d, &d, &cfg, &none);
        assert_eq!((r.files[0].clone(), r.own()), (d.join("hotkeys.toml"), d.join("hotkeys.toml")), "never the configured path");
        assert_eq!((r.source, r.ignored.clone()), (Source::Default, Some(elsewhere.clone())));
        std::fs::write(d.join("hotkeys.toml"), "schema = 1\n").unwrap();
        let m = load(&r).unwrap();
        assert!(m.warnings.iter().any(|w| w.contains("is ignored") && w.contains(&elsewhere.display().to_string())), "{:?}", m.warnings);
        assert!(own_file_exists(&r));
        // naming the settings folder's own file is fine (no warning); an environment override still wins
        let same = FolderConfig::parse("c.toml", "[files]\nhotkeys = \"hotkeys.toml\"\n", Known::default()).unwrap();
        assert_eq!(resolve(Kind::Hotkeys, &d, &d, &same, &none).ignored, None);
        let env = |v: &str| (v == "DICTATION_HOTKEYS_FILE").then(|| PathBuf::from("/x/h.toml"));
        let e = resolve(Kind::Hotkeys, &d, &d, &cfg, &env);
        assert_eq!((e.files, e.source, e.builtin, e.ignored), (vec![PathBuf::from("/x/h.toml")], Source::Env, false, None));
        // the other kinds still take their [files] path
        let sn = FolderConfig::parse("c.toml", "[files]\nsnippets = \"/r/s.toml\"\n", Known::default()).unwrap();
        assert_eq!(resolve(Kind::Snippets, &d, &d, &sn, &none).files[0], PathBuf::from("/r/s.toml"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_precedence_chain_drop_ins_host_overlay_local_file() {
        let d = tmp("chain");
        let w = |p: &str, t: &str| {
            let f = d.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, t).unwrap();
        };
        w("snippets.toml", "schema = 1\n[[snippet]]\ntrigger = \";;a\"\ntext = \"base\"\n[[snippet]]\ntrigger = \";;b\"\ntext = \"base\"\n");
        w("snippets.d/01-x.toml", "schema = 1\n[[snippet]]\ntrigger = \";;a\"\ntext = \"dropin\"\n");
        w("snippets.d/02-y.toml", "schema = 1\n[[snippet]]\ntrigger = \";;c\"\ntext = \"dropin\"\n");
        w("snippets.d/_draft.toml", "not = toml = at all");
        w("snippets.d/02-y 2.toml", "schema = 1\n[[snippet]]\ntrigger = \";;c\"\ntext = \"LOSER\"\n");
        w("hosts/box.toml", "[delivery]\nsway_host = \"h.example.com\"\n[snippets]\nschema = 1\n[[snippets.snippet]]\ntrigger = \";;b\"\ntext = \"host\"\n");
        w("snippets.local.toml", "schema = 1\n[[snippet]]\ntrigger = \";;c\"\ntext = \"local\"\n");
        w("config.toml", "[builtin]\nsnippets = false\n[delivery]\nsway_host = \"base.example.com\"\nwindows_target = \"a@example.com\"\n");
        w("config.local.toml", "[delivery]\nwindows_target = \"b@example.com\"\n");
        let known = Known { scalars: &[], tables: &[("delivery", &["sway_host", "windows_target"])] };
        let cfg = FolderConfig::load_for(&d, known, "box").unwrap();
        assert!(cfg.warnings.is_empty(), "{:?}", cfg.warnings);
        assert_eq!(cfg.extra["delivery"]["sway_host"].as_str(), Some("h.example.com"), "the host overlay over config.toml");
        assert_eq!(cfg.extra["delivery"]["windows_target"].as_str(), Some("b@example.com"), "config.local.toml last");
        assert!(cfg.origins["delivery.windows_target"].ends_with("config.local.toml") && cfg.origins["builtin.snippets"].ends_with("config.toml"));
        let none = |_: &str| None;
        let r = resolve(Kind::Snippets, &d, &d, &cfg, &none);
        let m = load(&r).unwrap();
        let text = |t: &str| m.origins.iter().find(|(k, _)| k == &format!("snippet \"{t}\"")).map(|(_, o)| o.clone()).unwrap();
        assert!(m.text.contains("dropin") && !m.text.contains("LOSER"), "{}", m.text);
        assert!(text(";;a").ends_with("01-x.toml"), "a drop-in over the file");
        assert!(text(";;b").ends_with("hosts/box.toml [snippets]"), "the host's table over the file");
        assert!(text(";;c").ends_with("snippets.local.toml"), "the local file last");
        assert!(m.warnings.iter().any(|w| w.contains("02-y 2.toml") && w.contains("sync-conflict")), "{:?}", m.warnings);
        assert_eq!(r.own(), d.join("snippets.toml"));
        // Another computer reads none of box's overlay.
        let other = resolve(Kind::Snippets, &d, &d, &FolderConfig::load_for(&d, known, "other").unwrap(), &none);
        assert!(!load(&other).unwrap().text.contains("\"host\""));
        // A drop-in iCloud has not downloaded keeps the last good set (a problem, never fewer entries).
        w("snippets.d/.03-z.toml.icloud", "");
        assert!(load(&resolve(Kind::Snippets, &d, &d, &cfg, &none)).unwrap_err().message.contains("not downloaded"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_later_layer_takes_a_heard_phrase_and_a_spelling_from_an_earlier_one() {
        let base = lay("/s/custom-spelling.toml", "schema = 1\n[[term]]\nreplace = \"Zed\"\nheard = [\"zedd\", \"zet\"]\n[[term]]\nreplace = \"Kay\"\nheard = [\"kai\"]\n");
        let drop = lay("/s/custom-spelling.d/1.toml", "schema = 1\n[[term]]\nreplace = \"Zedd Inc\"\nheard = [\"zedd\"]\n[[term]]\nreplace = \"Kay\"\nheard = [\"kay\"]\n");
        let m = merge(Kind::CustomSpelling, &[base, drop]).unwrap();
        let terms = crate::custom_spelling::parse_terms(&m.text).unwrap();
        let by = |r: &str| terms.iter().find(|t| t.replace == r).map(|t| t.heard.clone());
        assert_eq!(by("Zed"), Some(vec!["zet".to_string()]), "the drop-in took \"zedd\"");
        assert_eq!(by("Zedd Inc"), Some(vec!["zedd".to_string()]));
        assert_eq!(by("Kay"), Some(vec!["kay".to_string()]), "the drop-in's Kay replaced the file's");
    }

    #[test]
    fn adopt_seeds_hotkeys_by_copy_and_never_overwrites_them() {
        let (from, dir, hk) = (tmp("seed-from"), tmp("seed-dir"), tmp("seed-hk"));
        std::fs::write(from.join("snippets.toml"), "schema = 1\n").unwrap();
        std::fs::write(hk.join("hotkeys.toml"), "schema = 1\n# seed\n").unwrap();
        let plan = AdoptPlan::new(&dir, &dir.join(".state"), &from, Some(&hk.join("hotkeys.toml")), false);
        assert!(!plan.config_text().contains("hotkeys = \""), "never a [files] hotkeys path:\n{}", plan.config_text());
        let r = adopt(&plan, true, "t");
        assert!(r.ok, "{r:?}");
        assert_eq!(std::fs::read_to_string(dir.join("hotkeys.toml")).unwrap(), "schema = 1\n# seed\n");
        assert!(dir.join(".state").join(ADOPT_RECORD).is_file() && !dir.join(ADOPT_RECORD).exists(), "the record is the state folder's");
        // the person edits it; a later adopt (every deploy) keeps theirs
        std::fs::write(dir.join("hotkeys.toml"), "schema = 1\n# hers\n").unwrap();
        let r = adopt(&plan, true, "t");
        assert!(r.ok && r.actions.iter().any(|a| a.starts_with("keep ")), "{r:?}");
        assert_eq!(std::fs::read_to_string(dir.join("hotkeys.toml")).unwrap(), "schema = 1\n# hers\n");
        // revert keeps the edited file
        let r = adopt_revert(&dir, &dir.join(".state"), true);
        assert!(dir.join("hotkeys.toml").exists(), "{r:?}");
        // an earlier adopt's config.toml with a [files] hotkeys path is rewritten without it
        let old = format!("{}[files]\nhotkeys = \"/old/worktree/hotkeys.toml\"\n", plan.config_text());
        // (an older build's record, in the settings folder itself: read, then replaced by the state folder's)
        let prior = AdoptRecord { dir: String::new(), mode: "point".into(), from: String::new(), copied: BTreeMap::new(), config_sha256: crate::polish::sha256_hex(old.as_bytes()), created_config: true, previous_config: None, at: "t".into() };
        std::fs::write(dir.join(CONFIG_FILE), &old).unwrap();
        std::fs::write(dir.join(ADOPT_RECORD), serde_json::to_vec(&prior).unwrap()).unwrap();
        assert!(adopt(&plan, true, "t").ok);
        assert_eq!(std::fs::read_to_string(dir.join(CONFIG_FILE)).unwrap(), plan.config_text());
        assert!(!dir.join(ADOPT_RECORD).exists() && dir.join(".state").join(ADOPT_RECORD).exists(), "the older record moved to the state folder");
        let _ = (std::fs::remove_dir_all(&from), std::fs::remove_dir_all(&dir), std::fs::remove_dir_all(&hk));
    }

    #[test]
    fn adopt_points_or_copies_never_overwrites_and_reverts_exactly() {
        let (from, dir) = (tmp("adopt-from"), tmp("adopt-dir"));
        std::fs::write(from.join("snippets.toml"), "schema = 1\n").unwrap();
        std::fs::write(from.join("polish.toml"), "schema = 1\n").unwrap();
        // point
        let plan = AdoptPlan::new(&dir, &dir.join(".state"), &from, None, false);
        let r = adopt(&plan, false, "t");
        assert!(r.ok && !dir.join(CONFIG_FILE).exists(), "a dry run writes nothing");
        assert!(adopt(&plan, true, "t").ok);
        let c = FolderConfig::load(&dir, Known::default()).unwrap();
        assert!(Kind::ALL.iter().all(|k| c.builtin_on(*k) == (*k == Kind::Devices)), "every list but the device catalog");
        let mut with = plan.clone();
        with.extra = vec![AdoptPlan::parse_set("delivery.sway_host=h1").unwrap(), AdoptPlan::parse_set("delivery.windows_target=u@h2").unwrap()];
        let known = Known { scalars: &[], tables: &[("delivery", &["sway_host", "windows_target"])] };
        let c2 = FolderConfig::parse("c", &with.config_text(), known).unwrap();
        assert_eq!(c2.extra["delivery"]["windows_target"].as_str(), Some("u@h2"));
        assert!(AdoptPlan::parse_set("builtin.snippets=true").is_none() && AdoptPlan::parse_set("nodot=1").is_none());
        assert_eq!(c.file("snippets", &dir, &dir), Some(from.join("snippets.toml")));
        assert!(adopt(&plan, true, "t").ok, "a second run is a no-op");
        assert!(adopt_revert(&dir, &dir.join(".state"), true).ok);
        assert!(!dir.join(CONFIG_FILE).exists() && !dir.join(ADOPT_RECORD).exists());
        // a config.toml adopt did not write is refused
        std::fs::write(dir.join(CONFIG_FILE), "version = 1\n").unwrap();
        assert!(!adopt(&plan, true, "t").ok);
        std::fs::remove_file(dir.join(CONFIG_FILE)).unwrap();
        // copy: never overwrites, revert keeps an edited copy
        std::fs::write(dir.join("polish.toml"), "schema = 1\n# hers\n").unwrap();
        let plan = AdoptPlan::new(&dir, &dir.join(".state"), &from, None, true);
        assert!(!adopt(&plan, true, "t").ok, "an existing different file is refused");
        assert_eq!(std::fs::read_to_string(dir.join("polish.toml")).unwrap(), "schema = 1\n# hers\n");
        std::fs::remove_file(dir.join("polish.toml")).unwrap();
        assert!(adopt(&plan, true, "t").ok);
        assert!(from.join("snippets.toml").exists(), "copied, never moved");
        std::fs::write(dir.join("snippets.toml"), "schema = 1\n# edited\n").unwrap();
        let r = adopt_revert(&dir, &dir.join(".state"), true);
        assert!(dir.join("snippets.toml").exists() && !dir.join("polish.toml").exists(), "{r:?}");
        assert_eq!(r.refused.len(), 1);
        let _ = (std::fs::remove_dir_all(&from), std::fs::remove_dir_all(&dir));
    }

    #[test]
    fn a_bare_plists_environment_is_carried_into_the_settings_folder() {
        let d = std::env::temp_dir().join(format!("carry-{}", std::process::id()));
        let (dir, state, data) = (d.join("cfg"), d.join("state"), d.join("data"));
        std::fs::create_dir_all(&data).unwrap();
        for f in ["s.toml", "k.toml", "kc.toml", "h.toml"] {
            std::fs::write(data.join(f), "schema = 1\n").unwrap();
        }
        let e = |pairs: &[(&str, String)]| pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect::<Vec<_>>();
        let p = |f: &str| data.join(f).display().to_string();
        // A family Mac's plist: PATH skipped, the files pointed at, the hotkeys seeded, the listener off.
        let env = e(&[("PATH", "/opt/homebrew/bin:/usr/bin".into()), ("DICTATION_SNIPPETS_FILE", p("s.toml")), ("DICTATION_KEYTERMS_FILE", p("k.toml")),
            ("DICTATION_KEYTERMS_COMMON_FILE", p("kc.toml")), ("DICTATION_HOTKEYS_FILE", p("h.toml")), ("DICTATION_ORCA_SPEECH_PORT", "0".into())]);
        let plan = AdoptPlan::from_env(&dir, &state, &env).unwrap().expect("something to carry");
        assert_eq!(plan.files, vec![("snippets".into(), data.join("s.toml")), ("keyterms".into(), data.join("k.toml")), ("keyterms_common".into(), data.join("kc.toml"))]);
        assert_eq!(plan.hotkeys, Some(data.join("h.toml")));
        assert!(!plan.copy && plan.builtin_off.contains(&Kind::Snippets) && !plan.builtin_off.contains(&Kind::Devices), "the whole list, as the override had it");
        let text = plan.config_text();
        assert!(text.contains("[orca_speech]\nport = \"0\""), "{text}");
        let r = adopt(&plan, true, "2026-12-22T00:00:00Z");
        assert!(r.ok, "{r:?}");
        assert_eq!(std::fs::read_to_string(dir.join("hotkeys.toml")).unwrap(), "schema = 1\n", "hotkeys seeded");
        let cfg = FolderConfig::load_for(&dir, Known { scalars: &[], tables: &[(ORCA_SPEECH_TABLE, &["port"])] }, "box").unwrap();
        assert_eq!(cfg.file("snippets", &dir, &d), Some(data.join("s.toml")));
        assert_eq!(cfg.extra[ORCA_SPEECH_TABLE]["port"].as_str(), Some("0"));
        // Run again (the setup opened twice): unchanged.
        assert!(adopt(&AdoptPlan::from_env(&dir, &state, &env).unwrap().unwrap(), true, "2026-12-22T00:01:00Z").ok);
        // A config.toml the person wrote is never overwritten: the move must stop.
        std::fs::write(dir.join("config.toml"), "version = 1\n[pill]\nplacement = \"tray\"\n").unwrap();
        assert!(!adopt(&AdoptPlan::from_env(&dir, &state, &env).unwrap().unwrap(), true, "2026-12-22T00:02:00Z").ok);
        // Nothing of the app's: nothing to carry.
        assert_eq!(AdoptPlan::from_env(&dir, &state, &e(&[("PATH", "/usr/bin".into())])).unwrap(), None);
        // A variable it cannot carry, or a file that is not there, stops it, named.
        let err = AdoptPlan::from_env(&dir, &state, &e(&[("DICTATION_SWAY_HOST", "h".into())])).unwrap_err();
        assert!(err.contains("DICTATION_SWAY_HOST"), "{err}");
        let err = AdoptPlan::from_env(&dir, &state, &e(&[("DICTATION_POLISH_FILE", p("missing.toml"))])).unwrap_err();
        assert!(err.contains("missing.toml") && err.contains("not a file"), "{err}");
        assert!(AdoptPlan::from_env(&dir, &state, &e(&[("DICTATION_ORCA_SPEECH_PORT", "off".into())])).is_err());
        // Settings under another prefix only: named and refused, never "nothing to carry"; beside the app's own too.
        let other = [("PATH", "/usr/bin".into()), ("EARLIERNAME_SNIPPETS_FILE", p("s.toml")), ("EARLIERNAME_ORCA_SPEECH_PORT", "0".into())];
        let err = AdoptPlan::from_env(&dir, &state, &e(&other)).unwrap_err();
        assert!(err.contains("EARLIERNAME_SNIPPETS_FILE, EARLIERNAME_ORCA_SPEECH_PORT") && err.contains("does not read") && !err.contains("PATH"), "{err}");
        assert!(AdoptPlan::from_env(&dir, &state, &e(&[("DICTATION_KEYTERMS_FILE", p("k.toml")), ("EARLIERNAME_SNIPPETS_FILE", p("s.toml"))])).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn every_carried_setting_is_known_to_the_carry() {
        for s in CARRIED {
            // A known setting is refused for its value (no such file, no port number), never as one it cannot place.
            let env = [(format!("{}{s}", crate::env::PREFIX), "/nowhere".to_string())];
            match AdoptPlan::from_env(Path::new("/x"), Path::new("/y"), &env) {
                Ok(p) => assert_eq!((s, p.unwrap().hotkeys.is_some()), ("HOTKEYS_FILE", true)),
                Err(e) => assert!(e.contains("not a file") || e.contains("not a port number"), "{s}: {e}"),
            }
        }
    }
}
