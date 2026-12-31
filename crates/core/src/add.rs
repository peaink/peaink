//! `dictation add <kind>`: one new entry, checked, written as a file of its own in the settings
//! folder's drop-in folder, and, when that folder is a git clone, committed and pushed (people
//! and bots on several computers add entries to one private settings repository; one file per
//! entry means two writers never touch the same path, so git never sees a conflict).
//!
//! WHAT IT DOES
//! 1. Builds the entry from flags (`--trigger ;;sig --text …`) or from `--entry JSON` /
//!    `--entry-file F` (JSON or TOML, `-` for stdin) and checks it against the kind's schema
//!    ([`schema`], printed by `--schema`): every field known, of its type, the required ones there.
//! 2. Refuses a key already in the effective set (the file, its drop-ins, the overlays, the built-in
//!    entries), unless `--allow-override` (a keyed kind's new file then wins by order).
//! 3. Merges the new file over every layer and runs the customization's own parser (custom spelling,
//!    keyterms and polish everywhere; snippets and hotkeys where the system has their parser).
//! 4. Writes `<kind>.d/<ULID>-<source>.toml` (or `hosts/<computer>.d/…` with `--host`) through a
//!    temporary file and a rename, never over an existing file. ULIDs sort by time, so the drop-in
//!    order is the order entries were added.
//! 5. In a git work tree: commits that one path (`add(snippet): ;;sig`, trailer `Added-By: <source>`),
//!    then pushes, pulling with rebase and trying again with backoff when the push is refused. It
//!    pushes only when every commit ahead of the upstream is such an add commit that only adds files,
//!    so it never publishes a person's unfinished work.
//!
//! `dictation commit --source NAME` commits the person's own edits in the clone (Snippets.app calls it
//! on save) as one `edit(<kinds>)` commit with an `Edited-By:` trailer, after checking every
//! customization still loads, and pushes the same way; `add` pushes edit commits too. It stages only
//! what the app loads (config.toml, each list file and its drop-in folder, hosts/, the display name,
//! keyterms-common.toml, the polish history) and lists any other change as `skipped`.
//!
//! OUTPUT: one JSON object on stdout, a line for people on stderr. EXIT: 0 written (committed and
//! pushed when git applies); 2 refused (problems listed); 64 usage (`--source` is required); 73 the target exists; 74 I/O;
//! 75 written, not pushed yet or (git held by another program) not committed yet: nothing is lost, the next add or commit does it; 78 the
//! settings folder cannot be used (a rebase in progress).

use crate::cli::{ConfigHost, Output};
use crate::commit_queue::{foreign_in_progress, in_progress, owe, owes, settle, when_free, WAIT};
use crate::layers::{self, Kind, Layer};
use serde_json::json;
use std::path::{Path, PathBuf};
use toml::{Table, Value};

/// What `dictation add` adds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddKind {
    Snippet,
    Spelling,
    Keyterm,
    PolishStyle,
    Hotkey,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ty {
    Str,
    Bool,
    Num,
    Int,
    Strs,
    /// A list of tables (steps, choices).
    Tables,
    /// A list of string lists (`repeat_run`).
    Argvs,
    /// A table of strings (`env`).
    StrMap,
}

struct Field {
    name: &'static str,
    ty: Ty,
    required: bool,
    about: &'static str,
}

const fn f(name: &'static str, ty: Ty, required: bool, about: &'static str) -> Field {
    Field { name, ty, required, about }
}

const SNIPPET: &[Field] = &[
    f("trigger", Ty::Str, true, "what you type"),
    f("text", Ty::Str, false, "what it becomes (or step)"),
    f("step", Ty::Tables, false, "steps instead of text: {paste, type, delay, key}"),
    f("apple", Ty::Bool, false, "also an Apple Text Replacement (iPhone, iPad)"),
    f("expand", Ty::Bool, false, "false: listed, never expanded"),
    f("match", Ty::Str, false, "how the trigger matches"),
    f("quiet", Ty::Num, false, "seconds of quiet before it fires"),
    f("erase", Ty::Int, false, "characters to erase"),
    f("origin", Ty::Str, false, "where it came from"),
    f("enabled", Ty::Bool, false, "false: hides an earlier snippet with this trigger"),
];
const SPELLING: &[Field] = &[
    f("replace", Ty::Str, true, "what to write"),
    f("heard", Ty::Strs, true, "what the speech engine writes instead"),
    f("note", Ty::Str, false, "why"),
    f("origin", Ty::Str, false, "where it came from"),
    f("enabled", Ty::Bool, false, "false: kept, not applied"),
];
const KEYTERM: &[Field] = &[f("term", Ty::Str, true, "a name, term or e-mail address a dictation is pulled toward"), f("kind", Ty::Str, false, "name, term or email")];
const POLISH_STYLE: &[Field] = &[
    f("id", Ty::Str, true, "the style's id"),
    f("name", Ty::Str, true, "the name the pill shows"),
    f("prompt", Ty::Str, true, "the instructions"),
    f("note", Ty::Str, false, "why"),
    f("enabled", Ty::Bool, false, "false: hides an earlier style with this id"),
];
const HOTKEY: &[Field] = &[
    f("id", Ty::Str, true, "the hotkey's id"),
    f("keys", Ty::Str, true, "the chord, such as ctrl+alt+shift+n"),
    f("name", Ty::Str, false, "what it does"),
    f("run", Ty::Strs, false, "the command and its arguments"),
    f("step", Ty::Tables, false, "steps instead of run"),
    f("choice", Ty::Tables, false, "a menu of {label, run}"),
    f("copy_selection", Ty::Bool, false, "copy the selection first"),
    f("apps", Ty::Strs, false, "only in these apps (bundle ids)"),
    f("env", Ty::StrMap, false, "environment for the command"),
    f("repeat_run", Ty::Argvs, false, "a second press within repeat_window_ms runs these"),
    f("repeat_window_ms", Ty::Int, false, "the repeat window"),
    f("enabled", Ty::Bool, false, "false: registered never"),
];

impl AddKind {
    pub const ALL: [AddKind; 5] = [AddKind::Snippet, AddKind::Spelling, AddKind::Keyterm, AddKind::PolishStyle, AddKind::Hotkey];

    /// The kind's command-line name, then its aliases.
    pub fn names(self) -> &'static [&'static str] {
        match self {
            AddKind::Snippet => &["snippet"],
            AddKind::Spelling => &["spelling", "custom-spelling"],
            AddKind::Keyterm => &["keyterm"],
            AddKind::PolishStyle => &["polish-style", "polish-preset", "polish-template"],
            AddKind::Hotkey => &["hotkey"],
        }
    }

    pub fn from_name(s: &str) -> Option<AddKind> {
        AddKind::ALL.into_iter().find(|k| k.names().contains(&s))
    }

    /// The customization the entry belongs to.
    pub fn kind(self) -> Kind {
        match self {
            AddKind::Snippet => Kind::Snippets,
            AddKind::Spelling => Kind::CustomSpelling,
            AddKind::Keyterm => Kind::Keyterms,
            AddKind::PolishStyle => Kind::Polish,
            AddKind::Hotkey => Kind::Hotkeys,
        }
    }

    /// The array the entry is written in (`[[snippet]]`).
    pub fn list(self) -> &'static str {
        match self {
            AddKind::Snippet => "snippet",
            AddKind::Spelling => "term",
            AddKind::Keyterm => "keyterm",
            AddKind::PolishStyle => "template",
            AddKind::Hotkey => "hotkey",
        }
    }

    /// The field that names an entry (its key).
    pub fn key_field(self) -> &'static str {
        match self {
            AddKind::Snippet => "trigger",
            AddKind::Spelling => "replace",
            AddKind::Keyterm => "term",
            AddKind::PolishStyle | AddKind::Hotkey => "id",
        }
    }

    fn fields(self) -> &'static [Field] {
        match self {
            AddKind::Snippet => SNIPPET,
            AddKind::Spelling => SPELLING,
            AddKind::Keyterm => KEYTERM,
            AddKind::PolishStyle => POLISH_STYLE,
            AddKind::Hotkey => HOTKEY,
        }
    }
}

/// The entry's JSON Schema (draft 2020-12), as `--schema` prints it.
pub fn schema(k: AddKind) -> serde_json::Value {
    let ty = |t: Ty| match t {
        Ty::Str => json!({"type": "string"}),
        Ty::Bool => json!({"type": "boolean"}),
        Ty::Num => json!({"type": "number"}),
        Ty::Int => json!({"type": "integer"}),
        Ty::Strs => json!({"type": "array", "items": {"type": "string"}}),
        Ty::Tables => json!({"type": "array", "items": {"type": "object"}}),
        Ty::Argvs => json!({"type": "array", "items": {"type": "array", "items": {"type": "string"}}}),
        Ty::StrMap => json!({"type": "object", "additionalProperties": {"type": "string"}}),
    };
    let props: serde_json::Map<String, serde_json::Value> = k
        .fields()
        .iter()
        .map(|f| {
            let mut v = ty(f.ty);
            v["description"] = json!(f.about);
            (f.name.to_string(), v)
        })
        .collect();
    let mut s = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": format!("dictation add {}", k.names()[0]),
        "type": "object",
        "properties": props,
        "required": k.fields().iter().filter(|f| f.required).map(|f| f.name).collect::<Vec<_>>(),
        "additionalProperties": false,
    });
    match k {
        AddKind::Snippet => s["anyOf"] = json!([{"required": ["text"]}, {"required": ["step"]}]),
        AddKind::Hotkey => s["anyOf"] = json!([{"required": ["run"]}, {"required": ["step"]}, {"required": ["choice"]}]),
        AddKind::Keyterm => s["properties"]["kind"]["enum"] = json!(["name", "term", "email"]),
        _ => {}
    }
    s
}

/// Every problem with `entry` against the schema of `k` (empty: it fits).
pub fn check_schema(k: AddKind, entry: &Table) -> Vec<String> {
    let mut p = Vec::new();
    for (name, v) in entry {
        let Some(field) = k.fields().iter().find(|f| f.name == name) else {
            p.push(format!("unknown field `{name}` (fields: {})", k.fields().iter().map(|f| f.name).collect::<Vec<_>>().join(", ")));
            continue;
        };
        let ok = match field.ty {
            Ty::Str => v.as_str().is_some_and(|s| !s.trim().is_empty() || name != k.key_field()),
            Ty::Bool => v.is_bool(),
            Ty::Num => v.is_float() || v.is_integer(),
            Ty::Int => v.is_integer(),
            Ty::Strs => v.as_array().is_some_and(|a| a.iter().all(Value::is_str)),
            Ty::Tables => v.as_array().is_some_and(|a| a.iter().all(Value::is_table)),
            Ty::Argvs => v.as_array().is_some_and(|a| a.iter().all(|x| x.as_array().is_some_and(|y| y.iter().all(Value::is_str)))),
            Ty::StrMap => v.as_table().is_some_and(|t| t.values().all(Value::is_str)),
        };
        if !ok {
            p.push(format!("`{name}` has the wrong type (found {})", v.type_str()));
        }
    }
    for field in k.fields().iter().filter(|f| f.required) {
        if !entry.contains_key(field.name) {
            p.push(format!("`{}` is required", field.name));
        }
    }
    let has = |n: &str| entry.contains_key(n);
    match k {
        AddKind::Snippet if !has("text") && !has("step") => p.push("a snippet needs `text` or `step`".into()),
        AddKind::Hotkey if !has("run") && !has("step") && !has("choice") => p.push("a hotkey needs `run`, `step` or `choice`".into()),
        AddKind::Spelling if entry.get("heard").and_then(Value::as_array).is_some_and(|a| a.is_empty()) => p.push("`heard` needs at least one phrase".into()),
        AddKind::Keyterm if entry.get("kind").and_then(Value::as_str).is_some_and(|x| !["name", "term", "email"].contains(&x)) => p.push("`kind` is name, term or email".into()),
        _ => {}
    }
    p
}

/// A JSON value as TOML (whole numbers stay integers; null is refused).
pub fn json_to_toml(v: &serde_json::Value) -> Result<Value, String> {
    Ok(match v {
        serde_json::Value::Null => return Err("null is not a value here".into()),
        serde_json::Value::Bool(b) => Value::Boolean(*b),
        serde_json::Value::Number(n) => match n.as_i64() {
            Some(i) => Value::Integer(i),
            None => Value::Float(n.as_f64().ok_or("a number out of range")?),
        },
        serde_json::Value::String(s) => Value::String(s.clone()),
        serde_json::Value::Array(a) => Value::Array(a.iter().map(json_to_toml).collect::<Result<_, _>>()?),
        serde_json::Value::Object(o) => Value::Table(o.iter().map(|(k, v)| Ok((k.clone(), json_to_toml(v)?))).collect::<Result<_, String>>()?),
    })
}

/// A ULID: 48 bits of milliseconds since 1970 then 80 random bits, in Crockford's base 32 (26
/// characters that sort in time order). The random bits come from std's per-process random hash keys.
pub fn ulid(now_ms: u64) -> String {
    use std::hash::{BuildHasher, Hasher};
    let rand = |salt: u64| {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(salt ^ now_ms);
        h.write_u32(std::process::id());
        h.finish()
    };
    let r: u128 = ((rand(1) as u128) << 64 | rand(2) as u128) & ((1u128 << 80) - 1);
    let v: u128 = ((now_ms as u128 & ((1 << 48) - 1)) << 80) | r;
    const A: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    (0..26).rev().map(|i| A[((v >> (i * 5)) & 31) as usize] as char).collect()
}

/// `name` made safe for a file name and a trailer: lowercase ASCII letters, digits and `-`, at most 32.
pub fn slug(name: &str) -> String {
    let s: String = name.to_ascii_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let s = s.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    s.chars().take(32).collect::<String>().trim_end_matches('-').to_string()
}

/// The file's text: a comment, the version, the one entry (in a host overlay's shape when `host`).
pub fn file_text(k: AddKind, entry: &Table, source: &str, now: &str, host: bool) -> String {
    let mut doc = Table::new();
    doc.insert("schema".into(), Value::Integer(layers::VERSION));
    doc.insert(k.list().into(), Value::Array(vec![Value::Table(entry.clone())]));
    let body = if host {
        let mut outer = Table::new();
        outer.insert(k.kind().key().into(), Value::Table(doc));
        toml::to_string(&outer).unwrap_or_default()
    } else {
        toml::to_string(&doc).unwrap_or_default()
    };
    format!("# Added by `dictation add {}` ({source}, {now}). One entry: edit or delete this file like any other.\n{body}", k.names()[0])
}

// ── git ──────────────────────────────────────────────────────────────────────

pub(crate) fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    // LANGUAGE: git's own messages in English, which crate::commit_queue reads to tell a busy git from a failure.
    let o = std::process::Command::new("git").env("LANGUAGE", "en").arg("-C").arg(dir).args(args).stdin(std::process::Stdio::null()).output().map_err(|e| format!("git: {e}"))?;
    if o.status.success() {
        Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
    } else {
        Err(format!("git {}: {}", args.first().copied().unwrap_or(""), String::from_utf8_lossy(&o.stderr).trim()))
    }
}

/// What happened in git.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct GitResult {
    pub repo: bool,
    pub committed: bool,
    pub commit: Option<String>,
    pub pushed: bool,
    pub attempts: u32,
    pub reason: Option<String>,
}

/// The trailer every add commit carries.
pub const TRAILER: &str = "Added-By";
/// The trailer of a commit of the person's own edits (`dictation commit`, which Snippets.app calls on save).
pub const EDIT_TRAILER: &str = "Edited-By";

/// The git work tree whose top is the settings folder itself, or None (no git, or the folder is only a
/// part of a bigger repository, such as a home folder kept in git: never committed into).
pub fn settings_repo(dir: &Path) -> Option<PathBuf> {
    if !crate::cli::in_git_work_tree(dir) {
        return None;
    }
    let top = PathBuf::from(git(dir, &["rev-parse", "--show-toplevel"]).ok()?);
    let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    (canon(&top) == canon(dir)).then_some(top)
}

/// The identity git writes commits with: the clone's own when it has one, else the writer's (`-c user.name=<source>
/// -c user.email=<source>@users.noreply.invalid`; a bot's or a seat's clone may have none set). The commit and the
/// rebase after a refused push both need it: a rebase rewrites the commits, and its auto-stash is a commit too.
fn identity(top: &Path, source: &str) -> Vec<String> {
    if git(top, &["config", "user.email"]).is_ok_and(|e| !e.is_empty()) {
        return Vec::new();
    }
    vec!["-c".into(), format!("user.name={source}"), "-c".into(), format!("user.email={source}@users.noreply.invalid")]
}

/// Commits `paths` (`["-A"]`: every change git does not ignore) with `message` and a `trailer`
/// naming `source`, as the clone's own identity (else as the writer: a bot's clone may have none set).
pub(crate) fn commit(top: &Path, paths: &[&str], message: &str, trailer: &str, source: &str) -> Result<Option<String>, String> {
    if paths == ["-A"] {
        git(top, &["add", "-A"])?;
    } else {
        let mut a = vec!["add", "--"];
        a.extend(paths);
        git(top, &a)?;
    }
    if paths == ["-A"] && git(top, &["diff", "--cached", "--quiet"]).is_ok() {
        return Ok(None); // nothing to commit
    }
    let id = identity(top, source);
    let mut args: Vec<&str> = id.iter().map(String::as_str).collect();
    let t = format!("{trailer}: {source}");
    args.extend(["commit", "--quiet", "--no-verify", "-m", message, "-m", &t]);
    if paths != ["-A"] {
        args.extend(["--only", "--"]);
        args.extend(paths);
    }
    git(top, &args)?;
    Ok(git(top, &["rev-parse", "--short", "HEAD"]).ok())
}

/// Pushes the commits ahead of the upstream, pulling with rebase (the person's uncommitted edits
/// stashed and put back) and trying again with backoff when the push is refused. One push at a time in
/// this process; commits go on meanwhile, except during the rebase.
fn push_with_retries(top: &Path, source: &str, g: &mut GitResult, retries: u32, sleep: &dyn Fn(u32)) {
    static PUSHING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = PUSHING.lock().unwrap_or_else(|e| e.into_inner());
    if git(top, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"]).is_err() {
        g.reason = Some("no upstream branch: committed only".into());
        return;
    }
    for attempt in 1..=retries.max(1) {
        g.attempts = attempt;
        if let Some(why) = foreign_commits(top) {
            g.reason = Some(why);
            return;
        }
        match git(top, &["push", "--quiet"]) {
            Ok(_) => {
                g.pushed = true;
                g.reason = None;
                return;
            }
            Err(e) => g.reason = Some(e),
        }
        if attempt == retries.max(1) {
            return;
        }
        sleep(attempt);
        // Others pushed first: new files never touch the same path, so the rebase is clean; an edit in
        // progress (Snippets.app saves into the same clone) is stashed and put back around it.
        // `pull --rebase` in its two halves, so that only the rebase holds up a commit, never the network. A
        // change saved but not committed yet is committed first; the abort only ever ends our own rebase.
        let mut rebase: Vec<String> = identity(top, source);
        rebase.extend(["-c", "rebase.autoStash=true", "rebase", "--quiet"].map(String::from));
        let rebase: Vec<&str> = rebase.iter().map(String::as_str).collect();
        let rebased = git(top, &["fetch", "--quiet"]).and_then(|_| {
            when_free(top, WAIT, || {
                settle(top, None)?;
                git(top, &rebase).inspect_err(|_| {
                    if in_progress(top).is_some() {
                        let _ = git(top, &["rebase", "--abort"]);
                    }
                })
            })
        });
        if let Err(e) = rebased {
            g.reason = Some(format!("{e} (committed here; push it later)"));
            return;
        }
    }
}

/// Why the commits ahead of the upstream may not be pushed (one that is neither an add commit that only
/// adds files nor an edit commit), or None.
fn foreign_commits(top: &Path) -> Option<String> {
    let log = git(top, &["log", "--format=%H", "@{u}..HEAD"]).ok()?;
    for c in log.lines().filter(|l| !l.is_empty()) {
        let body = git(top, &["log", "-1", "--format=%B", c]).unwrap_or_default();
        let has = |t: &str| body.lines().any(|l| l.starts_with(&format!("{t}: ")));
        if has(EDIT_TRAILER) {
            continue;
        }
        if !has(TRAILER) {
            return Some(format!("commit {} ahead of the upstream is not an add or edit commit: committed only, never pushing someone's work", &c[..c.len().min(10)]));
        }
        let changes = git(top, &["diff-tree", "--no-commit-id", "--name-status", "-r", c]).unwrap_or_default();
        if changes.lines().any(|l| !l.starts_with('A')) {
            return Some(format!("add commit {} changes or deletes a file: committed only", &c[..c.len().min(10)]));
        }
    }
    None
}

// ── the command ──────────────────────────────────────────────────────────────

pub const USAGE: &str = "usage: dictation add <snippet|spelling|keyterm|polish-style|hotkey> [entry flags | --entry JSON | --entry-file F|-] --source NAME [--host NAME|this] [--allow-override] [--dry-run] [--no-git] [--no-push] [--retries N] | dictation add <kind> --schema";

fn out(code: i32, v: serde_json::Value, human: String) -> Output {
    let mut o = Output { code, stdout: format!("{v}\n").into_bytes(), stderr: Vec::new() };
    if !human.is_empty() {
        o.stderr = format!("{human}\n").into_bytes();
    }
    o
}

/// The entry from the flags (`args` after the kind).
fn entry_from_flags(k: AddKind, args: &[String], stdin: &mut dyn FnMut() -> std::io::Result<Vec<u8>>) -> Result<Table, String> {
    let mut t = Table::new();
    let value = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();
    let all = |f: &str| args.iter().enumerate().filter(|(_, a)| *a == f).filter_map(|(i, _)| args.get(i + 1).cloned()).collect::<Vec<_>>();
    if let Some(e) = value("--entry") {
        return parse_entry(&e);
    }
    if let Some(p) = value("--entry-file") {
        let bytes = if p == "-" { stdin().map_err(|e| format!("stdin: {e}"))? } else { std::fs::read(&p).map_err(|e| format!("{p}: {e}"))? };
        return parse_entry(&String::from_utf8_lossy(&bytes));
    }
    let s = |t: &mut Table, k: &str, v: Option<String>| {
        if let Some(v) = v {
            t.insert(k.into(), Value::String(v));
        }
    };
    match k {
        AddKind::Snippet => {
            s(&mut t, "trigger", value("--trigger"));
            s(&mut t, "text", value("--text"));
            s(&mut t, "origin", value("--origin"));
            if args.iter().any(|a| a == "--apple") {
                t.insert("apple".into(), Value::Boolean(true));
            }
        }
        AddKind::Spelling => {
            s(&mut t, "replace", value("--replace"));
            let heard = all("--heard");
            if !heard.is_empty() {
                t.insert("heard".into(), Value::Array(heard.into_iter().map(Value::String).collect()));
            }
            s(&mut t, "note", value("--note"));
        }
        AddKind::Keyterm => {
            s(&mut t, "term", value("--term"));
            s(&mut t, "kind", value("--kind"));
        }
        AddKind::PolishStyle => {
            s(&mut t, "id", value("--id"));
            s(&mut t, "name", value("--name"));
            s(&mut t, "note", value("--note"));
            match (value("--prompt"), value("--prompt-file")) {
                (Some(p), _) => s(&mut t, "prompt", Some(p)),
                (None, Some(f)) => s(&mut t, "prompt", Some(std::fs::read_to_string(&f).map_err(|e| format!("{f}: {e}"))?)),
                _ => {}
            }
        }
        AddKind::Hotkey => {
            s(&mut t, "id", value("--id"));
            s(&mut t, "keys", value("--keys"));
            s(&mut t, "name", value("--name"));
            let run = all("--run");
            if !run.is_empty() {
                t.insert("run".into(), Value::Array(run.into_iter().map(Value::String).collect()));
            }
        }
    }
    Ok(t)
}

/// `--entry` text: a JSON object, else a TOML table.
fn parse_entry(text: &str) -> Result<Table, String> {
    let trimmed = text.trim_start();
    if trimmed.starts_with('{') {
        let v: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("--entry is not JSON: {e}"))?;
        match json_to_toml(&v)? {
            Value::Table(t) => Ok(t),
            _ => Err("--entry must be an object".into()),
        }
    } else {
        text.parse::<Table>().map_err(|e| format!("--entry is not JSON or TOML: {}", e.message().trim()))
    }
}

/// `dictation add …` for the settings folder of `h`. `now_ms` and `now` (RFC 3339) stamp the file;
/// `sleep(attempt)` waits between push attempts (the tests pass a no-op).
pub fn add(args: &[String], h: &ConfigHost, now_ms: u64, sleep: &dyn Fn(u32), stdin: &mut dyn FnMut() -> std::io::Result<Vec<u8>>) -> Output {
    let usage = || Output { code: 64, stdout: Vec::new(), stderr: format!("{USAGE}\n").into_bytes() };
    let Some(k) = args.first().and_then(|a| AddKind::from_name(a)) else { return usage() };
    let rest = &args[1..];
    let flag = |f: &str| rest.iter().any(|a| a == f);
    let value = |f: &str| rest.iter().position(|a| a == f).and_then(|i| rest.get(i + 1)).cloned();
    if flag("--schema") {
        return out(0, schema(k), String::new());
    }
    let refuse = |problems: Vec<String>| {
        let human = format!("refused: {}", problems.join("; "));
        out(2, json!({"ok": false, "kind": k.names()[0], "problems": problems}), human)
    };
    let entry = match entry_from_flags(k, rest, stdin) {
        Ok(e) => e,
        Err(e) => return refuse(vec![e]),
    };
    let problems = check_schema(k, &entry);
    if !problems.is_empty() {
        return refuse(problems);
    }
    let key = entry.get(k.key_field()).and_then(Value::as_str).unwrap_or_default().to_string();
    let Some(source) = value("--source").map(|s| slug(&s)).filter(|s| !s.is_empty()) else {
        return Output { code: 64, stdout: Vec::new(), stderr: b"dictation add: --source NAME is required (letters, digits, -): every entry names its writer\n".to_vec() };
    };
    let host = match value("--host").as_deref() {
        None => None,
        Some("this") => Some(h.computer.clone()).filter(|c| !c.is_empty()),
        Some(name) => Some(slug(name)).filter(|c| !c.is_empty()),
    };
    if value("--host").is_some() && host.is_none() {
        return refuse(vec!["--host needs a computer name (this: this computer's)".into()]);
    }
    // The effective set now, and with the new file over it.
    let r = (h.resolve)(k.kind());
    if r.source == layers::Source::Env {
        return refuse(vec![format!("{} is named by an environment variable (the whole list): add to that file instead", k.kind().key())]);
    }
    let current = match layers::layers(&r) {
        Ok(l) => l,
        Err(p) => return refuse(vec![p.to_string()]),
    };
    let label = format!("{} {}", k.list(), Value::String(key.clone()));
    if !flag("--allow-override") {
        let origins = if k == AddKind::Keyterm { layers::keyterm_origins(&r).unwrap_or_default() } else { layers::merge(k.kind(), &current).map(|m| m.origins).unwrap_or_default() };
        let fold = |s: &str| if k == AddKind::Keyterm { crate::keyterms::fold(s) } else if k == AddKind::Spelling { crate::custom_spelling::key(s) } else { s.to_string() };
        let want = fold(&key);
        if k == AddKind::Spelling {
            // A heard phrase belongs to one term: taking one from another term needs --allow-override.
            let heard_key = |h: &str| crate::custom_spelling::key(&crate::custom_spelling::clean_heard(h));
            let mine: Vec<String> = entry.get("heard").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(heard_key).collect();
            let terms = layers::merge(k.kind(), &current).ok().and_then(|m| crate::custom_spelling::parse_terms(&m.text).ok()).unwrap_or_default();
            if let Some((t, h)) = terms.iter().find_map(|t| t.heard.iter().find(|h| mine.contains(&heard_key(h))).map(|h| (t, h))) {
                return refuse(vec![format!("\"{h}\" is already heard by the term {} (--allow-override moves it to this one)", t.replace)]);
            }
        }
        if let Some((_, o)) = origins.iter().find(|(l, _)| l.split_once(' ').is_some_and(|(list, rest)| list == k.list() && serde_json::from_str::<String>(rest).is_ok_and(|v| fold(&v) == want))) {
            return refuse(vec![format!("{label} is already defined in {o} (--allow-override adds it anyway; the new file wins)")]);
        }
    }
    let now = crate::time::rfc3339_utc(now_ms as i64);
    let text = file_text(k, &entry, &source, &now, host.is_some());
    let folder = match &host {
        Some(c) => h.dir.join(layers::HOSTS_DIR).join(format!("{c}.d")),
        None => h.dir.join(layers::dropin_name(k.kind().file())),
    };
    let file = folder.join(format!("{}-{source}.toml", ulid(now_ms)));
    let mut with_new = current.clone();
    let layer_text = if host.is_some() {
        // A host overlay's file: the kind's table is the layer.
        text.parse::<Table>().ok().and_then(|mut t| t.remove(k.kind().key())).and_then(|v| toml::to_string(&v).ok()).unwrap_or_default()
    } else {
        text.clone()
    };
    with_new.push(Layer { origin: file.display().to_string(), text: layer_text.into() });
    if let Err(e) = full_check(k, &with_new, h) {
        return refuse(vec![e]);
    }
    let rel = file.strip_prefix(&h.dir).map(|p| p.display().to_string().replace('\\', "/")).unwrap_or_else(|_| file.display().to_string());
    let report = |code: i32, git: Option<GitResult>, written: bool, human: String| {
        out(code, json!({"ok": code == 0 || code == 75, "kind": k.names()[0], "key": key, "file": file.display().to_string(), "relative": rel, "written": written, "git": git, "warnings": r.warnings, "problems": []}), human)
    };
    if flag("--dry-run") {
        let mut o = report(0, None, false, format!("would write {rel} (dry run)"));
        o.stderr.extend(text.as_bytes());
        return o;
    }
    // A git work tree: refuse while a rebase or merge is under way (the person is in the middle of something).
    let top = if flag("--no-git") { None } else { settings_repo(&h.dir) };
    if let Some(t) = &top {
        if let Some(busy) = foreign_in_progress(t) {
            return out(78, json!({"ok": false, "kind": k.names()[0], "problems": [format!("{} is in the middle of a git {busy}: finish it first", t.display())]}), "refused: a git rebase or merge is under way".into());
        }
    }
    if file.exists() {
        return out(73, json!({"ok": false, "kind": k.names()[0], "problems": [format!("{} exists: never overwritten", file.display())]}), "refused: the target exists".into());
    }
    if let Err(e) = crate::folders::write_atomic(&file, text.as_bytes()) {
        return out(74, json!({"ok": false, "kind": k.names()[0], "problems": [format!("{}: {e}", file.display())]}), format!("could not write {}: {e}", file.display()));
    }
    let Some(top) = top else { return report(0, Some(GitResult::default()), true, format!("added {label} in {rel}")) };
    let rel_top = file.strip_prefix(top.canonicalize().unwrap_or(top.clone())).or_else(|_| file.strip_prefix(&top)).map(|p| p.display().to_string().replace('\\', "/")).unwrap_or(rel.clone());
    let retries = value("--retries").and_then(|v| v.parse().ok()).unwrap_or(5);
    let message = format!("add({}): {}", k.names()[0], key.chars().take(60).collect::<String>());
    let mut g = GitResult { repo: true, ..Default::default() };
    let mine = owe(&top, &[rel_top], &message, TRAILER, &source);
    match when_free(&top, WAIT, || settle(&top, Some(&mine))) {
        Ok(c) => {
            g.committed = true;
            g.commit = c;
            if flag("--no-push") {
                g.reason = Some("--no-push".into());
            } else {
                push_with_retries(&top, &source, &mut g, retries, sleep);
            }
        }
        Err(e) => g.reason = Some(format!("{e}: written, not committed yet")),
    }
    let code = if g.pushed || (g.committed && g.reason.as_deref() == Some("--no-push")) || (g.committed && g.reason.as_deref().is_some_and(|r| r.starts_with("no upstream"))) { 0 } else { 75 };
    let human = match (&g.committed, &g.pushed) {
        (true, true) => format!("added {label} in {rel}; committed and pushed"),
        (true, false) => format!("added {label} in {rel}; committed ({})", g.reason.clone().unwrap_or_default()),
        _ => format!("added {label} in {rel}; not committed ({})", g.reason.clone().unwrap_or_default()),
    };
    report(code, Some(g), true, human)
}

pub const COMMIT_USAGE: &str = "usage: dictation commit --source NAME [--no-push] [--retries N] | dictation commit --source NAME --file PATH --message TEXT";

/// Every customization's problem, if any (each merged over its layers and run through its parser).
fn check_all(h: &ConfigHost) -> Vec<String> {
    let mut p = Vec::new();
    for k in h.kinds {
        let r = (h.resolve)(*k);
        let res = if *k == Kind::Keyterms {
            layers::keyterms(&r).map(|_| ()).map_err(|e| e.join("; "))
        } else {
            match layers::load(&r) {
                Err(e) => Err(e.to_string()),
                Ok(m) if !layers::rule_problems(*k, &m).is_empty() => Err(layers::rule_problems(*k, &m).iter().map(|p| p.to_string()).collect::<Vec<_>>().join("; ")),
                Ok(m) => match (h.typed)(*k, &m) {
                    Some(r) => r.map(|_| ()),
                    None => match k {
                        Kind::CustomSpelling => crate::custom_spelling::parse_terms(&m.text).map(|_| ()).map_err(|e| layers::parser_problem(&m, &e).to_string()),
                        Kind::Polish if !m.sources.is_empty() => crate::polish::parse(&m.text).map(|_| ()).map_err(|e| layers::parser_problem(&m, &e).to_string()),
                        Kind::Devices => crate::devices::parse(&m.text).map(|_| ()).map_err(|e| layers::parser_problem(&m, &e).to_string()),
                        _ => Ok(()),
                    },
                },
            }
        };
        if let Err(e) = res {
            p.push(format!("{}: {e}", k.key()));
        }
    }
    for k in layers::RULED.iter().filter(|k| !h.kinds.contains(*k)) {
        p.extend(crate::cli::rules_only(&(h.resolve)(*k)).into_iter().map(|e| format!("{}: {e}", k.key())));
    }
    p
}

/// `dictation commit --source NAME`: the person's own edits in the settings clone (what Snippets.app
/// saved, a hand edit) as one commit `edit(<kinds>): <n> files` with an `Edited-By:` trailer, refused
/// while any customization does not load, then pushed like an add. Exit 0 committed (and pushed),
/// or nothing to commit; 2 a customization does not load; 64 usage; 75 committed, not pushed yet; 78
/// not a git clone of its own, or a rebase or merge under way.
/// With `--file PATH --message TEXT` (each save in Snippets.app): [`commit_file`].
pub fn commit_edits(args: &[String], h: &ConfigHost, sleep: &dyn Fn(u32)) -> Output {
    let value = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();
    let Some(source) = value("--source").map(|s| slug(&s)).filter(|s| !s.is_empty()) else {
        return Output { code: 64, stdout: Vec::new(), stderr: format!("{COMMIT_USAGE}\n").into_bytes() };
    };
    match (value("--file"), value("--message").filter(|m| !m.trim().is_empty())) {
        (None, None) if !args.iter().any(|a| a == "--file" || a == "--message") => {}
        (Some(f), Some(m)) => return commit_file(Path::new(&f), &m, &source),
        _ => return Output { code: 64, stdout: Vec::new(), stderr: format!("{COMMIT_USAGE}\n").into_bytes() },
    }
    let Some(top) = settings_repo(&h.dir) else {
        return out(78, json!({"ok": false, "problems": [format!("{} is not a git clone of its own", h.dir.display())]}), "refused: not a git clone".into());
    };
    if let Some(busy) = foreign_in_progress(&top) {
        return out(78, json!({"ok": false, "problems": [format!("a git {busy} is under way: finish it first")]}), "refused: a git rebase or merge is under way".into());
    }
    let problems = check_all(h);
    if !problems.is_empty() {
        let human = format!("refused: {}", problems.join("; "));
        return out(2, json!({"ok": false, "problems": problems}), human);
    }
    // Only what the app loads as the person's settings is staged; any other change (an export, a dump
    // dropped into the folder) is listed as skipped, never committed.
    let mut paths: Vec<String> = vec![layers::CONFIG_FILE.into(), layers::HOSTS_DIR.into(), crate::display_name::FILE_NAME.into(), "keyterms-common.toml".into(), "polish-history.jsonl".into()];
    for k in Kind::ALL {
        paths.extend([k.file().to_string(), layers::dropin_name(k.file())]);
    }
    let ours = |p: &str| paths.iter().any(|x| p == x || p.starts_with(&format!("{x}/")));
    let mut g = GitResult { repo: true, ..Default::default() };
    let (mut message, mut skipped) = (String::new(), Vec::new());
    let result = when_free(&top, WAIT, || {
        // What the app itself saved and has not committed yet goes first, each under its own message.
        settle(&top, None)?;
        let changed: Vec<String> = git(&top, &["status", "--porcelain", "--untracked-files=all"])
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.split_whitespace().last()) // (git() trims the first line's leading status space)
            .map(|p| p.trim_matches('"').to_string())
            .collect();
        let (mine, others): (Vec<String>, Vec<String>) = changed.into_iter().partition(|p| ours(p));
        skipped = others;
        let mut kinds: Vec<String> = mine.iter().map(|p| p.split('/').next().unwrap_or("").trim_end_matches(".toml").trim_end_matches(".d").to_string()).collect();
        kinds.sort();
        kinds.dedup();
        let n = mine.len();
        message = format!("edit({}): {n} file{}", kinds.join(", "), if n == 1 { "" } else { "s" });
        let staged: Vec<&str> = mine.iter().map(String::as_str).collect();
        if staged.is_empty() { Ok(None) } else { commit_paths_all(&top, &staged, &message, &source) }
    });
    match result {
        // Nothing new: still push what is ahead (an edit Snippets.app committed itself).
        Ok(None) if git(&top, &["log", "--oneline", "@{u}..HEAD"]).is_ok_and(|l| !l.trim().is_empty()) => {}
        Ok(None) => return out(0, json!({"ok": true, "git": g, "reason": "nothing to commit", "skipped": skipped}), "nothing to commit".into()),
        Ok(Some(c)) => {
            g.committed = true;
            g.commit = Some(c);
        }
        Err(e) => {
            g.reason = Some(e.clone());
            return out(74, json!({"ok": false, "git": g, "problems": [e]}), "could not commit".into());
        }
    }
    if args.iter().any(|a| a == "--no-push") {
        g.reason = Some("--no-push".into());
    } else {
        push_with_retries(&top, &source, &mut g, value("--retries").and_then(|v| v.parse().ok()).unwrap_or(5), sleep);
    }
    let code = if g.pushed || g.reason.as_deref().is_some_and(|r| r == "--no-push" || r.starts_with("no upstream")) { 0 } else { 75 };
    let human = format!("committed {message}{}", if g.pushed { " and pushed".to_string() } else { format!(" ({})", g.reason.clone().unwrap_or_default()) });
    out(code, json!({"ok": true, "message": message, "git": g, "skipped": skipped}), human)
}

/// One saved file committed under the caller's own message, through [`commit_edited_files`] and never pushed (a plain
/// `dictation commit` pushes it). Exit 0 committed, or no change against HEAD; 75 git had no room for it: written
/// down, and the next writer commits it; 78 not in a git work tree.
fn commit_file(file: &Path, message: &str, source: &str) -> Output {
    let g = commit_edited_files(&[file.to_path_buf()], message, source, 0, &|_| {}).pop().unwrap_or_default();
    let reason = g.reason.clone().unwrap_or_default();
    let code = match &g {
        g if !g.repo => 78,
        g if g.committed || reason == NO_CHANGE => 0,
        _ => 75,
    };
    let problems: Vec<&String> = if code == 0 { Vec::new() } else { vec![&reason] };
    out(code, json!({"ok": code == 0, "git": g, "problems": problems}), reason.clone())
}

/// [`commit_edited_files`]'s reason when the file equals HEAD's.
const NO_CHANGE: &str = "no change against HEAD";

/// Commits exactly `paths` (changed, added or deleted), with the edit trailer.
fn commit_paths_all(top: &Path, paths: &[&str], message: &str, source: &str) -> Result<Option<String>, String> {
    let mut a = vec!["add", "-A", "--"];
    a.extend(paths);
    git(top, &a)?;
    commit(top, paths, message, EDIT_TRAILER, source)
}

/// Commits exactly `files`, each in the git work tree that holds it, as one commit per work tree:
/// `subject`, then `Edited-By: <source>` (the key-term panel's saves, item 567, and Snippets.app's, through
/// [`commit_file`]), then pushes that work tree as an add is pushed (pull --rebase and retries; never when a
/// commit ahead is someone's own work; `retries` 0: no push). A file outside any work
/// tree is reported in its result and left uncommitted. Commits are made one at a time, and one git has no
/// room for now (another program's lock, a rebase or merge under way) stays owed: the next call commits it
/// (crate::commit_queue). An empty `subject` names no change: it only commits what is owed beside `files`.
pub fn commit_edited_files(files: &[PathBuf], subject: &str, source: &str, retries: u32, sleep: &dyn Fn(u32)) -> Vec<GitResult> {
    let source = slug(source);
    let mut by_top: Vec<(PathBuf, Vec<String>)> = Vec::new();
    let mut out = Vec::new();
    for f in files {
        let dir = f.parent().unwrap_or(Path::new("."));
        if subject.is_empty() && !owes(dir) {
            continue;
        }
        let Ok(top) = git(dir, &["rev-parse", "--show-toplevel"]).map(PathBuf::from) else {
            out.push(GitResult { reason: Some(format!("{} is not in a git work tree: saved, not committed", f.display())), ..Default::default() });
            continue;
        };
        let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
        let rel = canon(f).strip_prefix(canon(&top)).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| f.display().to_string());
        match by_top.iter_mut().find(|(t, _)| *t == top) {
            Some((_, rels)) => rels.push(rel),
            None => by_top.push((top, vec![rel])),
        }
    }
    for (top, rels) in by_top {
        let mut g = GitResult { repo: true, ..Default::default() };
        let mine = (!subject.is_empty()).then(|| owe(&top, &rels, subject, EDIT_TRAILER, &source));
        match when_free(&top, WAIT, || settle(&top, mine.as_ref())) {
            Ok(Some(c)) => {
                g.committed = true;
                g.commit = Some(c);
                if retries > 0 {
                    push_with_retries(&top, &source, &mut g, retries, sleep);
                }
            }
            // A file whose content equals HEAD's (an edit undone) makes no commit.
            Ok(None) if mine.is_some() => g.reason = Some(NO_CHANGE.into()),
            Ok(None) => continue,
            Err(e) => g.reason = Some(format!("{e}: saved, not committed yet")),
        }
        out.push(g);
    }
    out
}

/// Whether a change saved beside `files` is still to be committed (read from the disk, without starting git).
pub fn owes_commit(files: &[PathBuf]) -> bool {
    files.iter().filter_map(|f| f.parent()).any(owes)
}

/// The customization's own parser over every layer plus the new file.
fn full_check(k: AddKind, layers_with_new: &[Layer], h: &ConfigHost) -> Result<(), String> {
    if k == AddKind::Keyterm {
        let mut lists = Vec::new();
        for l in layers_with_new {
            let m = layers::merge(Kind::Keyterms, std::slice::from_ref(l)).map_err(|p| p.to_string())?;
            lists.push((l.origin.clone(), crate::keyterms::parse(&m.text).map_err(|e| format!("{}: {}", l.origin, e.join("; ")))?));
        }
        return crate::keyterms::union(&lists).map(|_| ()).map_err(|e| e.join("; "));
    }
    let m = layers::merge(k.kind(), layers_with_new).map_err(|p| p.to_string())?;
    // The rules (snippets' trigger_prefix) on the new file only: an entry already written is
    // `config check`'s to report, not a reason to refuse a good new one.
    let new_file = layers_with_new.last().map(|l| l.origin.as_str()).unwrap_or_default();
    let broken: Vec<String> = layers::rule_problems(k.kind(), &m).into_iter().filter(|p| p.file == new_file).map(|p| p.message).collect();
    if !broken.is_empty() {
        return Err(broken.join("; "));
    }
    if let Some(r) = (h.typed)(k.kind(), &m) {
        return r.map(|_| ());
    }
    match k {
        AddKind::Spelling => crate::custom_spelling::parse_terms(&m.text).map(|_| ()).map_err(|e| layers::parser_problem(&m, &e).to_string()),
        AddKind::PolishStyle => crate::polish::parse(&m.text).map(|_| ()).map_err(|e| layers::parser_problem(&m, &e).to_string()),
        // Snippets and hotkeys on a system without their parser: the schema check above is the check.
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layers::{FolderConfig, Kind};

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("add-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// `add` with `--source t` unless the call names its own.
    fn run(d: &Path, args: &[&str]) -> (i32, serde_json::Value) {
        let mut a = args.to_vec();
        if !a.contains(&"--source") {
            a.extend(["--source", "t"]);
        }
        run_raw(d, &a)
    }

    fn run_raw(d: &Path, args: &[&str]) -> (i32, serde_json::Value) {
        let resolve = |k: Kind| layers::resolve(k, d, d, &FolderConfig::load_for(d, Default::default(), "box").unwrap(), &|_| None);
        let h = ConfigHost { dir: d.to_path_buf(), source: crate::folders::Source::Default, state: d.join(".state"), home: d.to_path_buf(), computer: "box".into(), state_files: &[], kinds: &Kind::ALL, resolve: &resolve, typed: &|_, _| None, config: Ok(Vec::new()), folder: Default::default(), now: "t".into() };
        let a: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let o = add(&a, &h, 1_796_000_000_000, &|_| {}, &mut || Ok(Vec::new()));
        (o.code, serde_json::from_slice(&o.stdout).unwrap_or(serde_json::Value::Null))
    }

    #[test]
    fn a_ulid_is_26_characters_and_sorts_by_time() {
        let (a, b) = (ulid(1_000), ulid(2_000));
        assert_eq!((a.len(), b.len()), (26, 26));
        assert!(a < b, "{a} {b}");
        assert_ne!(ulid(1_000), ulid(1_000), "random bits");
        assert_eq!(slug("Lantern Bot!"), "lantern-bot");
    }

    #[test]
    fn add_writes_one_file_per_entry_and_refuses_bad_or_duplicate_entries() {
        let d = scratch("write");
        let (code, j) = run(&d, &["snippet", "--trigger", ";;zz", "--text", "Zed", "--source", "Lantern Bot"]);
        assert_eq!(code, 0, "{j}");
        let rel = j["relative"].as_str().unwrap();
        assert!(rel.starts_with("snippets.d/") && rel.ends_with("-lantern-bot.toml"), "{rel}");
        let text = std::fs::read_to_string(d.join(rel)).unwrap();
        assert!(text.contains("[[snippet]]") && text.contains("trigger = \";;zz\""), "{text}");
        assert_eq!(run_raw(&d, &["snippet", "--trigger", ";;zy", "--text", "x"]).0, 64, "--source is required");
        let (code, j) = run(&d, &["snippet", "--trigger", ";;zz", "--text", "again", "--source", "t"]);
        assert_eq!(code, 2, "a duplicate is refused: {j}");
        assert!(j["problems"][0].as_str().unwrap().contains("already defined"), "{j}");
        assert_eq!(run(&d, &["snippet", "--trigger", ";;zz", "--text", "again", "--allow-override"]).0, 0);
        assert_eq!(run(&d, &["snippet", "--trigger", ";;shrug", "--text", "x"]).0, 2, "a built-in trigger is taken too");
        let (code, j) = run(&d, &["snippet", "--entry", "{\"trigger\": \";;q\", \"colour\": 1}"]);
        assert_eq!(code, 2);
        let p = j["problems"].to_string();
        assert!(p.contains("unknown field `colour`") && p.contains("needs `text` or `step`"), "{p}");
        let (code, j) = run(&d, &["spelling", "--entry", "{\"replace\": \"Zed Example\", \"heard\": [\"zed example\"]}"]);
        assert_eq!(code, 0, "{j}");
        let (code, j) = run(&d, &["spelling", "--replace", "Other", "--heard", "zed example"]);
        assert_eq!(code, 2, "a heard phrase another term has is refused: {j}");
        assert!(j["problems"][0].as_str().unwrap().contains("already heard by the term Zed Example"), "{j}");
        let (code, j) = run(&d, &["keyterm", "--term", "Ada Example", "--kind", "name", "--host", "this"]);
        assert_eq!(code, 0, "{j}");
        assert!(j["relative"].as_str().unwrap().starts_with("hosts/box.d/"), "{j}");
        let r = layers::resolve(Kind::Keyterms, &d, &d, &FolderConfig::load_for(&d, Default::default(), "box").unwrap(), &|_| None);
        assert!(layers::keyterms(&r).unwrap().0.iter().any(|k| k.term == "Ada Example"), "the host drop-in is read");
        assert_eq!(run(&d, &["keyterm", "--term", "x", "--kind", "planet"]).0, 2);
        assert_eq!(run(&d, &["nope"]).0, 64);
        let (code, j) = run(&d, &["polish-preset", "--schema"]);
        assert_eq!((code, j["required"].clone()), (0, json!(["id", "name", "prompt"])));
        let (code, j) = run(&d, &["polish-style", "--id", "brief", "--name", "Brief", "--prompt", "Rewrite the dictation as one short, plain paragraph. Keep every fact and name exactly as spoken.", "--dry-run"]);
        assert_eq!(code, 0, "{j}");
        assert!(!d.join("polish.d").exists(), "a dry run writes nothing");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Two computers' clones of one settings repository add an entry each: the second push is refused,
    /// pulled with rebase (no conflict: different new files) and pushed again; both entries arrive.
    /// A clone with someone's own commit ahead commits but never pushes that commit.
    #[cfg(unix)]
    #[test]
    fn trigger_prefix_refuses_a_new_trigger_without_it_and_every_system_reports_the_old_ones() {
        let d = scratch("prefix");
        std::fs::write(d.join("config.toml"), "schema = 1\n[builtin]\nsnippets = false\n").unwrap();
        std::fs::write(d.join("snippets.toml"), "schema = 1\ntrigger_prefix = '$'\n[[snippet]]\ntrigger = 'old'\ntext = 'o'\n").unwrap();
        let (code, j) = run(&d, &["snippet", "--trigger", ";;x", "--text", "X"]);
        assert_eq!(code, 2, "refused: {j}");
        assert!(j.to_string().contains(r#"snippet trigger \";;x\" does not start with trigger_prefix \"$\""#), "{j}");
        let (code, j) = run(&d, &["snippet", "--trigger", "$x", "--text", "X"]);
        assert_eq!(code, 0, "an old entry without the prefix does not block a good new one: {j}");
        // A system that does not parse snippets (Windows, Linux) still reports the old one.
        let cfg = FolderConfig::load_for(&d, Default::default(), "box").unwrap();
        let resolve = |k: Kind| layers::resolve(k, &d, &d, &cfg, &|_| None);
        for kinds in [&Kind::ALL[..], &[Kind::CustomSpelling, Kind::Keyterms][..]] {
            let h = ConfigHost { dir: d.clone(), source: crate::folders::Source::Default, state: d.join(".state"), home: d.clone(), computer: "box".into(), state_files: &[], kinds, resolve: &resolve, typed: &|_, _| None, config: Ok(Vec::new()), folder: Default::default(), now: "t".into() };
            let p = check_all(&h);
            assert_eq!(p.len(), 1, "{p:?}");
            assert!(p[0].starts_with("snippets: ") && p[0].contains("snippet trigger \"old\"") && !p[0].contains("$x"), "{p:?}");
            let o = crate::cli::config(&["check".into()], &h);
            let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
            assert_eq!((o.code, j["customizations"]["snippets"]["ok"].as_bool()), (2, Some(false)), "{j}");
        }
        // trigger_prefix_exempt (2026-12-04): a trigger containing "@" needs no prefix, on every system.
        std::fs::write(d.join("snippets.toml"), "schema = 1\ntrigger_prefix = '$'\ntrigger_prefix_exempt = ['@']\n[[snippet]]\ntrigger = 'it@'\ntext = 'o'\n").unwrap();
        let (code, j) = run(&d, &["snippet", "--trigger", "@c", "--text", "C"]);
        assert_eq!(code, 0, "an exempt trigger is taken: {j}");
        let (code, j) = run(&d, &["snippet", "--trigger", ";;z", "--text", "Z"]);
        assert_eq!(code, 2, "a trigger neither prefixed nor exempt is still refused: {j}");
        assert!(j.to_string().contains("or contain one of trigger_prefix_exempt"), "{j}");
        for kinds in [&Kind::ALL[..], &[Kind::CustomSpelling, Kind::Keyterms][..]] {
            let h = ConfigHost { dir: d.clone(), source: crate::folders::Source::Default, state: d.join(".state"), home: d.clone(), computer: "box".into(), state_files: &[], kinds, resolve: &resolve, typed: &|_, _| None, config: Ok(Vec::new()), folder: Default::default(), now: "t".into() };
            assert_eq!(check_all(&h), Vec::<String>::new(), "it@ and @c are exempt on every system");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn commit_file_commits_that_file_under_its_own_message_and_nothing_else() {
        let d = scratch("commit-file");
        for a in [&["init", "-q"][..], &["config", "user.name", "t"], &["config", "user.email", "t@example.com"], &["commit", "-qn", "--allow-empty", "-m", "start"]] {
            git(&d, a).unwrap();
        }
        let resolve = |k: Kind| layers::resolve(k, &d, &d, &FolderConfig::load_for(&d, Default::default(), "box").unwrap(), &|_| None);
        let h = ConfigHost { dir: d.clone(), source: crate::folders::Source::Default, state: d.join(".state"), home: d.clone(), computer: "box".into(), state_files: &[], kinds: &Kind::ALL, resolve: &resolve, typed: &|_, _| None, config: Ok(Vec::new()), folder: Default::default(), now: "t".into() };
        let commit = |args: &[&str]| {
            let args: Vec<String> = ["--source", "snippets-app"].iter().chain(args).map(|s| s.to_string()).collect();
            let o = commit_edits(&args, &h, &|_| {});
            (o.code, serde_json::from_slice::<serde_json::Value>(&o.stdout).unwrap_or_default())
        };
        let file = d.join("snippets.toml");
        std::fs::write(&file, "schema = 1\n").unwrap();
        std::fs::write(d.join("hotkeys.toml"), "schema = 1\n").unwrap();
        let f = file.to_str().unwrap();
        for bad in [&["--file", f][..], &["--message", "x"], &["--file", f, "--message", " "], &["--file"]] {
            assert_eq!(commit(bad).0, 64, "{bad:?}");
        }
        let (code, j) = commit(&["--file", f, "--message", "chore(snippets): add $x\n\nSaved."]);
        assert_eq!((code, j["git"]["committed"].as_bool()), (0, Some(true)), "{j}");
        assert_eq!(git(&d, &["log", "-1", "--format=%B"]).unwrap(), "chore(snippets): add $x\n\nSaved.\n\nEdited-By: snippets-app");
        assert_eq!(git(&d, &["status", "--porcelain"]).unwrap(), "?? hotkeys.toml");
        let (code, j) = commit(&["--file", f, "--message", "again"]);
        assert_eq!((code, j["ok"].as_bool(), j["git"]["reason"].as_str()), (0, Some(true), Some(NO_CHANGE)), "{j}");
        let outside = std::env::temp_dir().join("no-such-folder-here/snippets.toml");
        assert_eq!(commit(&["--file", outside.to_str().unwrap(), "--message", "x"]).0, 78);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn two_clones_add_at_once_and_both_entries_reach_the_repository() {
        if std::process::Command::new("git").arg("--version").output().is_err() {
            return; // no git here
        }
        let d = scratch("git");
        let g = |dir: &Path, a: &[&str]| assert!(std::process::Command::new("git").arg("-C").arg(dir).args(a).output().unwrap().status.success(), "git {a:?}");
        g(&d, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
        g(&d, &["clone", "-q", "origin.git", "seed"]);
        let seed = d.join("seed");
        g(&seed, &["-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-q", "--allow-empty", "-m", "start"]);
        g(&seed, &["push", "-q", "origin", "HEAD:main"]);
        for c in ["a", "b"] {
            g(&d, &["clone", "-q", "origin.git", c]);
        }
        // Clone b has no identity of its own, as on a machine where git was never configured (an empty value
        // here overrides this machine's global one): its commit and the rebase after the refused push both run
        // as the writer.
        g(&d.join("b"), &["config", "user.name", ""]);
        g(&d.join("b"), &["config", "user.email", ""]);
        let (code, j) = run(&d.join("a"), &["keyterm", "--term", "Ada Example", "--source", "bot-a"]);
        assert_eq!((code, j["git"]["pushed"].as_bool()), (0, Some(true)), "{j}");
        let (code, j) = run(&d.join("b"), &["keyterm", "--term", "Bo Example", "--source", "bot-b"]);
        assert_eq!((code, j["git"]["pushed"].as_bool(), j["git"]["attempts"].as_u64()), (0, Some(true), Some(2)), "refused once, rebased, pushed: {j}");
        g(&seed, &["pull", "-q", "origin", "main"]);
        let n = std::fs::read_dir(seed.join("keyterms.d")).unwrap().count();
        assert_eq!(n, 2, "both entries in the repository");
        let log = String::from_utf8(std::process::Command::new("git").arg("-C").arg(&seed).args(["log", "--format=%B"]).output().unwrap().stdout).unwrap();
        assert!(log.contains("Added-By: bot-a") && log.contains("Added-By: bot-b"), "{log}");
        // An edit in progress in clone b (Snippets.app saved into it): another add still pushes, the
        // edit stashed and put back around the rebase; then `dictation commit` commits and pushes it.
        let (code, _) = run(&d.join("a"), &["keyterm", "--term", "Di Example", "--source", "bot-a"]);
        assert_eq!(code, 0);
        g(&d.join("b"), &["pull", "-q"]);
        std::fs::write(d.join("b/keyterms.toml"), "schema = 1\n[[keyterm]]\nterm = \"Ed Example\"\n").unwrap();
        g(&d.join("b"), &["add", "keyterms.toml"]);
        g(&d.join("b"), &["-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-q", "-m", "base file"]);
        g(&d.join("b"), &["push", "-q"]);
        g(&d.join("a"), &["pull", "-q"]);
        std::fs::write(d.join("b/keyterms.toml"), "schema = 1\n[[keyterm]]\nterm = \"Ed Example\"\n[[keyterm]]\nterm = \"Fay Example\"\n").unwrap();
        let (code, j) = run(&d.join("a"), &["keyterm", "--term", "Gus Example", "--source", "bot-a"]);
        assert_eq!(code, 0, "{j}");
        let (code, j) = run(&d.join("b"), &["keyterm", "--term", "Hal Example", "--source", "bot-b"]);
        assert_eq!((code, j["git"]["pushed"].as_bool()), (0, Some(true)), "a dirty tree does not stop the rebase: {j}");
        assert!(std::fs::read_to_string(d.join("b/keyterms.toml")).unwrap().contains("Fay Example"), "the edit is put back");
        let resolve = |k: Kind| layers::resolve(k, &d.join("b"), &d.join("b"), &FolderConfig::load_for(&d.join("b"), Default::default(), "box").unwrap(), &|_| None);
        let h = ConfigHost { dir: d.join("b"), source: crate::folders::Source::Default, state: d.join(".state"), home: d.clone(), computer: "box".into(), state_files: &[], kinds: &Kind::ALL, resolve: &resolve, typed: &|_, _| None, config: Ok(Vec::new()), folder: Default::default(), now: "t".into() };
        std::fs::write(d.join("b/contacts-export.csv"), "a stray file").unwrap();
        let o = commit_edits(&["--source".into(), "snippets-app".into()], &h, &|_| {});
        let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
        assert_eq!((o.code, j["git"]["pushed"].as_bool(), j["message"].as_str()), (0, Some(true), Some("edit(keyterms): 1 file")), "{j}");
        assert_eq!(j["skipped"], json!(["contacts-export.csv"]), "a stray file is listed, never committed: {j}");
        let o = commit_edits(&["--source".into(), "snippets-app".into()], &h, &|_| {});
        assert_eq!(o.code, 0, "nothing to commit");
        // Someone's own unpushed commit in clone a: add commits, but does not push it.
        g(&d.join("a"), &["pull", "-q"]);
        std::fs::write(d.join("a/notes.txt"), "mine").unwrap();
        g(&d.join("a"), &["add", "notes.txt"]);
        g(&d.join("a"), &["-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-q", "-m", "my notes"]);
        let (code, j) = run(&d.join("a"), &["keyterm", "--term", "Cy Example", "--source", "bot-a"]);
        assert_eq!((code, j["git"]["committed"].as_bool(), j["git"]["pushed"].as_bool()), (75, Some(true), Some(false)), "{j}");
        assert!(j["git"]["reason"].as_str().unwrap().contains("not an add or edit commit"), "{j}");
        let _ = std::fs::remove_dir_all(&d);
    }
}
