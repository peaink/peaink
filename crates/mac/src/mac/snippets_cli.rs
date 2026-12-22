//! `dictation snippets lint|import|plan|apply|verify|device-probe|export|check|write|ios-picker`
//! (SnippetsCLI.swift, AppleTextReplacements.swift's I/O, SnippetEditorIO.swift's export and
//! write, SnippetUsage.swift's log reader).
//!
//! Apple's Text Replacements live in ~/Library/KeyboardServices/TextReplacements.db, a CoreData
//! SQLite store keyboardservicesd owns and syncs with CloudKit. It is READ directly, read-only
//! (the daemon's own query answers an unentitled caller with nothing), through the system
//! libsqlite3. It is WRITTEN only through the daemon: the private KeyboardServices framework's
//! `_KSTextReplacementClientStore`, the calls System Settings makes, and every write is judged by
//! reading the database back, never by the reply. The SQLite file is never written, except the
//! COPY a test names with `--backend fixture`. The pure parts (rules, plan, emitter, editor JSON)
//! are `src/snippet_source.rs`.

use crate::snippet_source::{self as ss, AppleRow, EditorDocument, Kind, PlanItem};
use crate::snippets::{self, Entry, Step};
use std::collections::BTreeMap;
use super::apple_tr::{read_rows, FixtureWriter, KsWriter, Writer};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const READBACK_S: u64 = 15;
const DEVICE_PROBE_SHORTCUT: &str = "zzqdevice1";
const DEVICE_PROBE_PHRASE: &str = "dictation snippets device probe -- safe to delete";
const IOS_PICKER_FILE: &str = "long-snippets.json";

fn err(s: &str) {
    eprintln!("{s}");
}

// ── Where things are (the flags, else the Swift's environment variables) ────

struct Ctx {
    file: PathBuf,
    db: PathBuf,
    /// The database was named (a flag or DICTATION_APPLE_TR_DB): never the real library's writer.
    db_named: bool,
    state: PathBuf,
    fixture: bool,
}

impl Ctx {
    fn base_path(&self) -> PathBuf {
        self.state.join("apple-base.json")
    }
}

// ── Which writer ────────────────────────────────────────────────────────────

fn writer(cx: &Ctx) -> Result<Box<dyn Writer>, String> {
    if cx.fixture {
        if !cx.db_named {
            return Err("fixture backend needs DICTATION_APPLE_TR_DB pointing at a COPY".into());
        }
        return Ok(Box::new(FixtureWriter(cx.db.clone())));
    }
    if cx.db_named {
        // Writing the real library while reading a different file would make every read-back meaningless.
        return Err("DICTATION_APPLE_TR_DB is set without DICTATION_APPLE_TR_BACKEND=fixture -- refusing to write the real library against a different database".into());
    }
    KsWriter::new().map(|w| Box::new(w) as Box<dyn Writer>).ok_or_else(|| "KeyboardServices write API unavailable on this macOS -- nothing written".into())
}

/// `--probe-apple-writer`: whether the real writer's framework, classes and selectors are there.
/// Nothing is sent to keyboardservicesd.
pub fn probe_writer() -> i32 {
    match KsWriter::new() {
        Some(_) => {
            println!("apple-writer available (KeyboardServices: _KSTextReplacementClientStore, both write selectors, the entry's setters)");
            0
        }
        None => {
            println!("apple-writer unavailable");
            1
        }
    }
}

// ── The base (digests of what was last applied) ─────────────────────────────

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Base {
    #[serde(default)]
    digests: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    file: Option<String>,
    #[serde(default = "one")]
    schema: i64,
}

fn one() -> i64 {
    1
}

fn load_base(cx: &Ctx) -> Base {
    std::fs::read(cx.base_path()).ok().and_then(|d| serde_json::from_slice(&d).ok()).unwrap_or(Base { schema: 1, ..Default::default() })
}

fn save_base(cx: &Ctx, b: &Base) -> std::io::Result<()> {
    std::fs::create_dir_all(&cx.state)?;
    let tmp = cx.base_path().with_extension(format!("json.{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec_pretty(b).unwrap_or_default())?;
    std::fs::rename(tmp, cx.base_path())
}

/// One spelling per file: absolute, symlinks resolved, and (as Foundation's
/// resolvingSymlinksInPath) without a /private prefix when the path exists without it.
fn canonical(p: &Path) -> String {
    let abs = if p.is_absolute() { p.to_path_buf() } else { std::env::current_dir().unwrap_or_default().join(p) };
    let real = std::fs::canonicalize(&abs).unwrap_or(abs);
    let s = real.display().to_string();
    match s.strip_prefix("/private") {
        Some(rest) if rest.starts_with('/') && Path::new(rest).exists() => rest.to_string(),
        _ => s,
    }
}

/// The base's file check: None = it belongs to this file (or is empty).
fn base_foreign(cx: &Ctx, base: &Base) -> Option<String> {
    let file = canonical(&cx.file);
    match &base.file {
        Some(recorded) if !base.digests.is_empty() && canonical(Path::new(recorded)) != file => Some(recorded.clone()),
        _ => None,
    }
}

// ── Apply ───────────────────────────────────────────────────────────────────

#[derive(Default)]
struct Report {
    done: Vec<PlanItem>,
    failed: Vec<(PlanItem, String)>,
    drift: Vec<PlanItem>,
    refused_removals: usize,
    refused_modifies: usize,
}

/// Every live row, text included, into a 0600 file before any write.
fn backup(cx: &Ctx, rows: &[AppleRow]) -> std::io::Result<String> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let dir = cx.state.join("backups");
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    let stamp = crate::spelling_tools::stamp_now().replace(':', "");
    let path = dir.join(format!("apple-{stamp}.json"));
    let tmp = path.with_extension("json.tmp");
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        f.write_all(&serde_json::to_vec_pretty(rows).unwrap_or_default())?;
    }
    std::fs::rename(&tmp, &path)?;
    Ok(path.display().to_string())
}

fn read_back(cx: &Ctx, expect: impl Fn(&[AppleRow]) -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(READBACK_S);
    loop {
        if read_rows(&cx.db).is_ok_and(|r| expect(&r)) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn apply(cx: &Ctx, plan: &[PlanItem], w: &dyn Writer, max_remove: usize, max_modify: usize, base: &mut Base) -> Report {
    let mut r = Report::default();
    let (mut removals, mut modifies) = (0, 0);
    for item in plan {
        match item.kind {
            Kind::InSync => {
                if let Some(t) = &item.toml_text {
                    base.digests.insert(item.shortcut.clone(), ss::text_digest(t));
                } else {
                    base.digests.remove(&item.shortcut);
                }
            }
            Kind::ForgetBase => {
                base.digests.remove(&item.shortcut);
            }
            Kind::PushAdd | Kind::PushModify | Kind::PushRemove => {
                if item.kind == Kind::PushRemove {
                    if removals >= max_remove {
                        r.refused_removals += 1;
                        continue;
                    }
                    removals += 1;
                }
                if item.kind == Kind::PushModify {
                    if modifies >= max_modify {
                        r.refused_modifies += 1;
                        continue;
                    }
                    modifies += 1;
                }
                let k = item.shortcut.as_str();
                // Re-read just before writing: an iPhone edit that synced in meanwhile is never overwritten.
                let Ok(now_rows) = read_rows(&cx.db) else {
                    r.failed.push((item.clone(), "Apple's database unreadable before the write".into()));
                    continue;
                };
                let current: Vec<&str> = now_rows.iter().filter(|x| x.shortcut == k).map(|x| x.phrase.as_str()).collect();
                let expected: Vec<&str> = if item.kind == Kind::PushAdd { vec![] } else { vec![item.apple_text.as_deref().unwrap_or("")] };
                if current != expected {
                    r.failed.push((item.clone(), "changed in Apple since the plan -- not written; re-run plan".into()));
                    continue;
                }
                let toml = item.toml_text.clone().unwrap_or_default();
                let apple = item.apple_text.clone().unwrap_or_default();
                let transport = match item.kind {
                    Kind::PushAdd => w.add(k, &toml),
                    Kind::PushModify => w.modify(k, &apple, &toml),
                    _ => w.remove(k, &apple),
                };
                if let Some(t) = transport {
                    // A timeout may still complete: no base recorded, so the next plan sees the real state.
                    r.failed.push((item.clone(), t));
                    continue;
                }
                let ok = if item.kind == Kind::PushRemove {
                    read_back(cx, |rows| !rows.iter().any(|x| x.shortcut == k))
                } else {
                    read_back(cx, |rows| rows.iter().filter(|x| x.shortcut == k).map(|x| x.phrase.as_str()).collect::<Vec<_>>() == [toml.as_str()])
                };
                if ok {
                    if item.kind == Kind::PushRemove {
                        base.digests.remove(k);
                    } else {
                        base.digests.insert(k.to_string(), ss::text_digest(&toml));
                    }
                    r.done.push(item.clone());
                } else {
                    r.failed.push((item.clone(), format!("not visible in the database after {READBACK_S} s")));
                }
            }
            _ => r.drift.push(item.clone()),
        }
    }
    r
}

// ── Usage, from the bridge's log ────────────────────────────────────────────

fn local_epoch(stamp: &[u8]) -> Option<f64> {
    let s = std::str::from_utf8(stamp).ok()?;
    let num = |a: usize, b: usize| s.get(a..b)?.parse::<i32>().ok();
    if s.len() != 19 || &s[4..5] != "-" || &s[7..8] != "-" || &s[10..11] != " " || &s[13..14] != ":" || &s[16..17] != ":" {
        return None;
    }
    // SAFETY: a zeroed tm filled field by field; mktime reads it in the local zone.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        tm.tm_year = num(0, 4)? - 1900;
        tm.tm_mon = num(5, 7)? - 1;
        tm.tm_mday = num(8, 10)?;
        tm.tm_hour = num(11, 13)?;
        tm.tm_min = num(14, 16)?;
        tm.tm_sec = num(17, 19)?;
        tm.tm_isdst = -1;
        let t = libc::mktime(&mut tm);
        (t != -1).then_some(t as f64)
    }
}

/// (unix seconds, id) for every counted use, oldest log first; and when the log starts.
fn usage_events() -> (Vec<(f64, String)>, Option<f64>) {
    let paths: Vec<PathBuf> = match dictation_core::env::var_os("DICTATION_SNIPPET_USAGE_LOG") {
        Some(p) => vec![PathBuf::from(p)],
        None => {
            let log = crate::config::get().log_file();
            vec![PathBuf::from(format!("{}.1", log.display())), log]
        }
    };
    const MARKER: &[u8] = b"  [snippet] ";
    let (mut out, mut since) = (Vec::new(), None);
    for p in paths {
        // Streamed a line at a time: the log may be 20 MB, and only the matching lines matter.
        let Ok(f) = std::fs::File::open(&p) else { continue };
        let mut first = true;
        for line in std::io::BufRead::split(std::io::BufReader::with_capacity(64 << 10, f), b'\n') {
            let Ok(line) = line else { break };
            if std::mem::take(&mut first) && since.is_none() && line.len() >= 19 {
                since = local_epoch(&line[..19]);
            }
            if line.len() > 19 + MARKER.len() && &line[19..19 + MARKER.len()] == MARKER {
                let rest = String::from_utf8_lossy(&line[19 + MARKER.len()..]);
                if let (Some(id), Some(t)) = (ss::usage_id(&rest), local_epoch(&line[..19])) {
                    out.push((t, id));
                }
            }
        }
    }
    (out, since)
}

// ── The editor's export and write ───────────────────────────────────────────

fn export(cx: &Ctx) -> Result<EditorDocument, Vec<String>> {
    let data = std::fs::read(&cx.file).map_err(|_| vec![format!("cannot read {}", cx.file.display())])?;
    let (entries, mac) = snippets::parse_full(&String::from_utf8_lossy(&data))?;
    let (events, since) = usage_events();
    let now = super::tap::unix_now();
    let mut doc = EditorDocument {
        schema: snippets::SCHEMA_VERSION,
        file: Some(cx.file.display().to_string()),
        digest: Some(crate::polish::sha256_hex(&data)),
        expect_digest: None,
        trigger_prefix: dictation_core::trigger_prefix::of(&String::from_utf8_lossy(&data)).ok().flatten(),
        trigger_prefix_exempt: dictation_core::trigger_prefix::exempt_of(&String::from_utf8_lossy(&data)).ok().flatten(),
        mac: ss::EditorMac::from_policy(&mac),
        entries: entries.iter().map(ss::EditorEntry::from_entry).collect(),
        drift: None,
        drift_error: None,
        limits: Some(ss::EditorLimits { apple_text_max_utf16: ss::PHRASE_MAX_UTF16, apple_trigger_min: ss::SHORTCUT_MIN_CHARACTERS }),
        usage: Some(ss::usage_stats(&entries, &events, now)),
        usage_since: since,
    };
    let base = load_base(cx);
    if let Some(recorded) = base_foreign(cx, &base) {
        doc.drift_error = Some(format!("the base state belongs to {recorded}, not {}", canonical(&cx.file)));
        return Ok(doc);
    }
    match read_rows(&cx.db) {
        Err(e) => doc.drift_error = Some(e),
        Ok(rows) => {
            doc.drift = Some(
                ss::plan(&entries, &rows, &base.digests)
                    .into_iter()
                    .filter(|i| i.kind.is_drift())
                    .map(|i| ss::EditorDrift { kind: i.kind.raw().into(), trigger: i.shortcut, apple_text: i.apple_text, toml_text: i.toml_text })
                    .collect(),
            )
        }
    }
    Ok(doc)
}

fn write(cx: &Ctx, input: &str, dry_run: bool) -> (i32, ss::WriteResult) {
    let fail = |errors: Vec<String>| ss::WriteResult { errors, ..Default::default() };
    let doc: EditorDocument = match serde_json::from_str(input) {
        Ok(d) => d,
        Err(e) => return (2, fail(vec![format!("not an editor document: {e}")])),
    };
    let current = std::fs::read(&cx.file).ok();
    if doc.expect_digest.is_none() || doc.expect_digest != current.as_deref().map(crate::polish::sha256_hex) {
        return (2, ss::WriteResult { conflict: true, ..fail(vec!["snippets.toml changed since the editor loaded it -- reload, then redo the edit".into()]) });
    }
    let mut doc2 = doc.clone();
    if let Some(Ok((old, _))) = current.as_deref().map(|c| snippets::parse_full(&String::from_utf8_lossy(c))) {
        doc2.entries = ss::release_renamed_btt(&doc.entries, &old);
    }
    if doc2.trigger_prefix.is_none() {
        // A client that does not know the key never drops it from the file.
        doc2.trigger_prefix = current.as_deref().and_then(|c| dictation_core::trigger_prefix::of(&String::from_utf8_lossy(c)).ok().flatten());
    }
    if doc2.trigger_prefix_exempt.is_none() {
        doc2.trigger_prefix_exempt = current.as_deref().and_then(|c| dictation_core::trigger_prefix::exempt_of(&String::from_utf8_lossy(c)).ok().flatten());
    }
    let (_, checked) = ss::check(&doc2, effective_rule(cx, doc2.trigger_prefix.clone(), doc2.trigger_prefix_exempt.clone()).as_ref());
    let refused: Vec<String> = doc2.entries.iter().zip(&checked.entries).flat_map(|(e, c)| c.errors.iter().filter(|m| m.contains(dictation_core::trigger_prefix::KEY)).map(move |m| format!("snippet {}: {m}", ss::swift_debug(&e.trigger)))).collect();
    if !refused.is_empty() {
        return (2, fail(refused));
    }
    let toml = match ss::render(&doc2) {
        Ok(t) => t,
        Err(e) => return (2, fail(e)),
    };
    let bytes = toml.into_bytes();
    let same = current.as_deref() == Some(bytes.as_slice());
    let ok = |changed: bool| ss::WriteResult { ok: true, digest: Some(crate::polish::sha256_hex(&bytes)), count: Some(doc.entries.len()), changed: Some(changed), ..Default::default() };
    if same || dry_run {
        return (0, ok(!same));
    }
    let tmp = cx.file.with_extension(format!("toml.{}-write.{}", dictation_core::brand::identity::NAME, std::process::id()));
    if let Err(e) = std::fs::write(&tmp, &bytes).and_then(|_| std::fs::rename(&tmp, &cx.file)) {
        let _ = std::fs::remove_file(&tmp);
        return (2, fail(vec![format!("write failed: {e}")]));
    }
    (0, ok(true))
}

/// The `trigger_prefix` and `trigger_prefix_exempt` a snippets file is held to, each its own, else,
/// when the file is the settings folder's own `snippets.toml`, the one its other layers set (a
/// drop-in, a host overlay, the local file). A file elsewhere (a scratch copy, a test's) answers
/// to its own keys only. None: no prefix, no rule.
fn effective_rule(cx: &Ctx, own_prefix: Option<String>, own_exempt: Option<Vec<String>>) -> Option<dictation_core::trigger_prefix::Rule> {
    let layered = || {
        let r = crate::config::resolved(dictation_core::layers::Kind::Snippets);
        if canonical(&r.own()) != canonical(&cx.file) {
            return None;
        }
        dictation_core::layers::load(&r).ok()
    };
    let merged = std::cell::OnceCell::new();
    let merged = || merged.get_or_init(layered).as_ref().map(|m| m.text.clone());
    let prefix = own_prefix.or_else(|| merged().and_then(|t| dictation_core::trigger_prefix::of(&t).ok().flatten()))?;
    let exempt = own_exempt.or_else(|| merged().and_then(|t| dictation_core::trigger_prefix::exempt_of(&t).ok().flatten())).unwrap_or_default();
    Some(dictation_core::trigger_prefix::Rule { prefix, exempt })
}

/// The rule for the snippets file itself, as `lint` reads it.
fn file_rule(cx: &Ctx) -> Option<dictation_core::trigger_prefix::Rule> {
    let t = std::fs::read_to_string(&cx.file).unwrap_or_default();
    effective_rule(cx, dictation_core::trigger_prefix::of(&t).ok().flatten(), dictation_core::trigger_prefix::exempt_of(&t).ok().flatten())
}

// ── ios-picker's JSON, as Foundation's JSONSerialization writes it ──────────

/// `.prettyPrinted` + `.sortedKeys` of a [String: String]: two-space indent, `" : "`, `/` escaped.
fn foundation_pretty(map: &BTreeMap<String, String>) -> Vec<u8> {
    fn esc(s: &str) -> String {
        let mut o = String::from("\"");
        for c in s.chars() {
            match c {
                '"' => o.push_str("\\\""),
                '\\' => o.push_str("\\\\"),
                '/' => o.push_str("\\/"),
                '\n' => o.push_str("\\n"),
                '\r' => o.push_str("\\r"),
                '\t' => o.push_str("\\t"),
                '\u{8}' => o.push_str("\\b"),
                '\u{c}' => o.push_str("\\f"),
                c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
                c => o.push(c),
            }
        }
        o.push('"');
        o
    }
    if map.is_empty() {
        return b"{\n\n}".to_vec();
    }
    let body: Vec<String> = map.iter().map(|(k, v)| format!("  {} : {}", esc(k), esc(v))).collect();
    format!("{{\n{}\n}}", body.join(",\n")).into_bytes()
}

// ── The CLI ─────────────────────────────────────────────────────────────────

const USAGE: &str = "usage: dictation snippets lint|import|plan|apply|verify|device-probe|export|check|write|ios-picker";

fn flag<'a>(rest: &'a [String], name: &str) -> Option<&'a str> {
    let i = rest.iter().position(|x| x == name)?;
    rest.get(i + 1).map(String::as_str)
}

fn load(cx: &Ctx, allow_missing: bool) -> Option<(Vec<Entry>, Option<String>)> {
    let Ok(data) = std::fs::read(&cx.file) else {
        if allow_missing {
            return Some((Vec::new(), None));
        }
        err(&format!("cannot read {}", cx.file.display()));
        return None;
    };
    let raw = String::from_utf8_lossy(&data).into_owned();
    match snippets::parse(&raw) {
        Ok(e) => Some((e, Some(raw))),
        Err(e) => {
            err(&format!("{} is invalid:\n{}", cx.file.display(), e.join("\n")));
            None
        }
    }
}

fn json_line<T: serde::Serialize>(v: &T) {
    println!("{}", serde_json::to_string(v).unwrap_or_else(|_| "{\"ok\":false}".into()));
}

pub fn cli(raw_args: &[String]) -> i32 {
    let env = |k: &str| dictation_core::env::var_os(k).map(PathBuf::from);
    let (mut file, mut db, mut state, mut backend) = (env("DICTATION_SNIPPETS_FILE"), env("DICTATION_APPLE_TR_DB"), env("DICTATION_SNIPPETS_STATE_DIR"), dictation_core::env::var("DICTATION_APPLE_TR_BACKEND").ok());
    let mut args: Vec<String> = Vec::new();
    let mut i = 0;
    while i < raw_args.len() {
        let a = raw_args[i].as_str();
        if matches!(a, "--file" | "--apple-db" | "--state-dir" | "--backend") {
            let Some(v) = raw_args.get(i + 1) else {
                err(&format!("{a} needs a value"));
                return 2;
            };
            match a {
                "--file" => file = Some(v.into()),
                "--apple-db" => db = Some(v.into()),
                "--state-dir" => state = Some(v.into()),
                _ => backend = Some(v.clone()),
            }
            i += 2;
        } else {
            args.push(raw_args[i].clone());
            i += 1;
        }
    }
    let cfg = crate::config::get();
    let cx = Ctx {
        file: file.unwrap_or_else(|| cfg.snippets_file()),
        db_named: db.is_some(),
        db: db.unwrap_or_else(|| crate::config::home().join("Library/KeyboardServices/TextReplacements.db")),
        state: state.unwrap_or_else(|| cfg.local_state_dir().join("snippets")),
        fixture: backend.as_deref() == Some("fixture"),
    };
    let Some(verb) = args.first().cloned() else {
        err(USAGE);
        return 2;
    };
    let rest = &args[1..];
    match verb.as_str() {
        "lint" => {
            let Some((entries, _)) = load(&cx, false) else { return 2 };
            let rule = file_rule(&cx);
            let off: Vec<(&Entry, String)> = entries.iter().filter_map(|e| rule.as_ref().and_then(|r| r.violation(&e.trigger)).map(|why| (e, why))).collect();
            for (e, why) in &off {
                err(&format!("{} {}: {why}", e.id(), ss::swift_debug(&e.trigger)));
            }
            if !off.is_empty() {
                return 2;
            }
            for e in entries.iter().filter(|e| e.expand) {
                if ss::never_fires(&e.trigger) {
                    println!("warning: {} {} can never fire: it holds a combining or non-BMP character no single key types", e.id(), ss::swift_debug(&e.trigger));
                }
            }
            for e in &entries {
                for w in ss::warnings(e) {
                    println!("warning: {} {} {w}", e.id(), ss::swift_debug(&e.trigger));
                }
            }
            println!(
                "ok: {} snippets (apple={} expand={} word={} rich={}) in {}",
                entries.len(),
                entries.iter().filter(|e| e.apple).count(),
                entries.iter().filter(|e| e.expand).count(),
                entries.iter().filter(|e| e.word).count(),
                entries.iter().filter(|e| e.plain_text().is_none()).count(),
                cx.file.display()
            );
            0
        }
        "ios-picker" => {
            let Some((entries, _)) = load(&cx, false) else { return 2 };
            let dir = flag(rest, "--dir").map(PathBuf::from).or_else(|| env("DICTATION_IOS_PICKER_DIR")).unwrap_or_else(|| crate::config::home().join("Library/Mobile Documents/iCloud~is~workflow~my~workflows/Documents/Snippets"));
            let mut picked: Vec<(&Entry, String)> = entries.iter().filter_map(|e| e.flattened_text().filter(|t| t.encode_utf16().count() > ss::PHRASE_MAX_UTF16).map(|t| (e, t))).collect();
            picked.sort_by(|a, b| a.0.trigger.cmp(&b.0.trigger));
            let map: BTreeMap<String, String> = picked.iter().map(|(e, t)| (e.trigger.clone(), t.clone())).collect();
            let data = foundation_pretty(&map);
            let path = dir.join(IOS_PICKER_FILE);
            for (e, t) in &picked {
                println!("PICK   {} {}  {}u", e.id(), e.trigger, t.encode_utf16().count());
            }
            let same = std::fs::read(&path).ok().as_deref() == Some(data.as_slice());
            let digest = crate::polish::sha256_hex(&data)[..12].to_string();
            if same || rest.iter().any(|x| x == "--dry-run") {
                println!("summary picker={} {} sha256:{digest} {}", picked.len(), if same { "unchanged" } else { "would write" }, path.display());
                return 0;
            }
            let tmp = path.with_extension("json.tmp");
            if let Err(e) = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&tmp, &data)).and_then(|_| std::fs::rename(&tmp, &path)) {
                err(&format!("cannot write {}: {e}", path.display()));
                return 2;
            }
            if std::fs::read(&path).ok().as_deref() != Some(data.as_slice()) {
                err(&format!("read-back of {} differs", path.display()));
                return 2;
            }
            println!("summary picker={} written sha256:{digest} {}", picked.len(), path.display());
            0
        }
        "import" => import(&cx, rest),
        "plan" | "apply" | "verify" => reconcile(&cx, &verb, rest),
        "export" => match export(&cx) {
            Err(e) => {
                err(&format!("{} is invalid:\n{}", cx.file.display(), e.join("\n")));
                2
            }
            Ok(doc) => {
                json_line(&doc);
                0
            }
        },
        "check" => {
            let mut input = String::new();
            let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut input);
            let (code, r) = match serde_json::from_str::<EditorDocument>(&input) {
                Ok(doc) => ss::check(&doc, effective_rule(&cx, doc.trigger_prefix.clone(), doc.trigger_prefix_exempt.clone()).as_ref()),
                Err(e) => (2, ss::CheckResult { entries: vec![], errors: vec![format!("not an editor document: {e}")], ok: false }),
            };
            json_line(&r);
            code
        }
        "write" => {
            let mut input = String::new();
            let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut input);
            let (code, r) = write(&cx, &input, rest.iter().any(|x| x == "--dry-run"));
            json_line(&r);
            code
        }
        "device-probe" => device_probe(&cx, rest),
        other => {
            err(&format!("unknown verb {other}"));
            2
        }
    }
}

fn import(cx: &Ctx, rest: &[String]) -> i32 {
    if !rest.iter().any(|x| x == "--apple") {
        err("import needs --apple");
        return 2;
    }
    let Some((existing, raw)) = load(cx, true) else { return 2 };
    let rows = match read_rows(&cx.db) {
        Ok(r) => r,
        Err(e) => {
            err(&e);
            return 2;
        }
    };
    let mut notes = Vec::new();
    let mut count: BTreeMap<&str, usize> = BTreeMap::new();
    for r in &rows {
        *count.entry(&r.shortcut).or_default() += 1;
    }
    let mut cands: Vec<Entry> = Vec::new();
    for r in &rows {
        let id = snippets::snippet_id(&r.shortcut);
        if r.shortcut.is_empty() {
            notes.push("apple  (empty shortcut)  SKIP empty shortcut".to_string());
            continue;
        }
        if count[r.shortcut.as_str()] > 1 {
            notes.push(format!("apple  {id} {}  SKIP duplicate shortcut in Apple", r.shortcut));
            continue;
        }
        if r.phrase.is_empty() {
            notes.push(format!("apple  {id} {}  SKIP empty phrase", r.shortcut));
            continue;
        }
        if let Some(why) = ss::apple_violations(&r.shortcut, &r.phrase).first() {
            notes.push(format!("apple  {id} {}  SKIP {why}", r.shortcut));
            continue;
        }
        cands.push(Entry { trigger: r.shortcut.clone(), steps: vec![Step::Paste(r.phrase.clone())], expand: true, erase: ss::grapheme_count(&r.shortcut), word: true, quiet: 0.0, apple: true, origin: Some("apple".into()), erase_opt: None });
    }
    let mut proposals = Vec::new();
    for c in cands {
        match existing.iter().find(|e| e.trigger == c.trigger) {
            Some(k) => notes.push(if k.steps == c.steps { format!("apple  {} {}  already in TOML", c.id(), c.trigger) } else { format!("apple  {} {}  CONFLICT with the TOML entry (text differs) -- left as is", c.id(), c.trigger) }),
            None => proposals.push(c),
        }
    }
    for n in &notes {
        println!("{n}");
    }
    for p in &proposals {
        let shape = p.plain_text().map(|t| format!("text {}c", ss::grapheme_count(t))).unwrap_or_else(|| format!("steps {}", p.steps.len()));
        println!("NEW    {} {}  {shape} apple={} match={} origin={}", p.id(), p.trigger, p.apple, if p.word { "word" } else { "immediate" }, p.origin.as_deref().unwrap_or("-"));
    }
    println!("summary proposals={} notes={} conflicts={}", proposals.len(), notes.len(), notes.iter().filter(|n| n.contains("CONFLICT")).count());
    if proposals.is_empty() {
        return 0;
    }
    if !rest.iter().any(|x| x == "--write") {
        println!("(dry run: add --write to append)");
        return 1;
    }
    let doc = match ss::appending(&proposals, raw.as_deref()) {
        Ok(d) => d,
        Err(e) => {
            err(&e.join("\n"));
            return 2;
        }
    };
    let tmp = cx.file.with_extension(concat!("toml.", dictation_core::identity_name!(), "-import"));
    let written = cx.file.parent().map(std::fs::create_dir_all).unwrap_or(Ok(())).and_then(|_| std::fs::write(&tmp, &doc)).and_then(|_| std::fs::rename(&tmp, &cx.file));
    if let Err(e) = written {
        err(&format!("{e}"));
        return 2;
    }
    println!("wrote {} entries to {} (round-trip verified)", proposals.len(), cx.file.display());
    0
}

fn reconcile(cx: &Ctx, verb: &str, rest: &[String]) -> i32 {
    let Some((entries, _)) = load(cx, false) else { return 2 };
    let rows = match read_rows(&cx.db) {
        Ok(r) => r,
        Err(e) => {
            err(&e);
            return 2;
        }
    };
    let mut base = load_base(cx);
    if let Some(recorded) = base_foreign(cx, &base) {
        // The file moved (2026-12-02: the settings folder became the settings repository's clone, and the base still
        // named the checkout's old path): --adopt-base takes the base over for this file, only while the recorded file
        // is gone, so a base of another file that still exists can never be taken by mistake.
        let gone = !Path::new(&recorded).exists();
        if !(gone && rest.iter().any(|x| x == "--adopt-base")) {
            let hint = if gone { "; that file is gone: if this file is where it moved, add --adopt-base" } else { "" };
            err(&format!("the base state in {} belongs to {recorded}, not {} -- pass --state-dir for another file{hint}", cx.state.display(), canonical(&cx.file)));
            return 2;
        }
        eprintln!("adopting the base state of {recorded} (gone) for {}", canonical(&cx.file));
    }
    let plan = ss::plan(&entries, &rows, &base.digests);
    let (work, drift) = (plan.iter().filter(|i| i.kind.is_push()).count(), plan.iter().filter(|i| i.kind.is_drift()).count());
    let summary = ss::summary(&plan);
    if verb == "plan" {
        if rest.iter().any(|x| x == "--json") {
            #[derive(serde::Serialize)]
            struct Item {
                #[serde(rename = "appleLen", skip_serializing_if = "Option::is_none")]
                apple_len: Option<usize>,
                id: String,
                kind: &'static str,
                shortcut: String,
                #[serde(rename = "tomlLen", skip_serializing_if = "Option::is_none")]
                toml_len: Option<usize>,
            }
            #[derive(serde::Serialize)]
            struct Out {
                items: Vec<Item>,
            }
            let out = Out { items: plan.iter().filter(|i| i.kind != Kind::InSync).map(|i| Item { apple_len: i.apple_text.as_deref().map(ss::grapheme_count), id: i.id(), kind: i.kind.raw(), shortcut: i.shortcut.clone(), toml_len: i.toml_text.as_deref().map(ss::grapheme_count) }).collect() };
            println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
        } else {
            for i in plan.iter().filter(|i| i.kind != Kind::InSync) {
                println!("{}", ss::describe(i));
            }
            println!("summary {summary} apple_rows={}", rows.len());
        }
        return if work == 0 && drift == 0 { 0 } else { 1 };
    }
    if verb == "verify" {
        let toml_apple: std::collections::HashSet<&str> = entries.iter().filter(|e| e.apple).map(|e| e.trigger.as_str()).collect();
        let pending: Vec<&AppleRow> = rows.iter().filter(|r| toml_apple.contains(r.shortcut.as_str()) && (r.needs_save_to_cloud || !r.has_cloud_record)).collect();
        for i in plan.iter().filter(|i| i.kind != Kind::InSync) {
            println!("{}", ss::describe(i));
        }
        for r in &pending {
            println!("icloud-pending {} {}  needsSave={} record={}", snippets::snippet_id(&r.shortcut), r.shortcut, r.needs_save_to_cloud, r.has_cloud_record);
        }
        println!("summary {summary} icloud_pending={}", pending.len());
        return if plan.iter().all(|i| matches!(i.kind, Kind::InSync | Kind::ForgetBase)) && pending.is_empty() { 0 } else { 1 };
    }
    let cap = |name: &str, default: usize| -> Option<usize> {
        match flag(rest, name) {
            None => Some(default),
            Some(raw) => match raw.parse::<usize>() {
                Ok(n) => Some(n),
                Err(_) => {
                    err(&format!("{name} wants a non-negative integer, got '{raw}'"));
                    None
                }
            },
        }
    };
    let (Some(max_remove), Some(max_modify)) = (cap("--max-remove", 5), cap("--max-modify", 25)) else { return 2 };
    let w = match writer(cx) {
        Ok(w) => w,
        Err(e) => {
            err(&e);
            return 2;
        }
    };
    if work > 0 {
        match backup(cx, &rows) {
            Ok(p) => println!("backup {p}"),
            Err(e) => {
                err(&format!("backup failed, nothing written: {e}"));
                return 2;
            }
        }
    }
    let report = apply(cx, &plan, w.as_ref(), max_remove, max_modify, &mut base);
    base.file = Some(canonical(&cx.file));
    base.schema = 1;
    if let Err(e) = save_base(cx, &base) {
        err(&format!("could not save base state: {e}"));
        return 2;
    }
    for i in &report.done {
        println!("done   {}", ss::describe(i));
    }
    for (i, why) in &report.failed {
        println!("FAILED {}  -- {why}", ss::describe(i));
    }
    for i in &report.drift {
        println!("drift  {}  -- left untouched; resolve in the TOML", ss::describe(i));
    }
    if report.refused_removals > 0 {
        println!("REFUSED {} removal(s) over --max-remove {max_remove}", report.refused_removals);
    }
    if report.refused_modifies > 0 {
        println!("REFUSED {} modification(s) over --max-modify {max_modify}", report.refused_modifies);
    }
    let refused = report.refused_removals + report.refused_modifies;
    println!("summary done={} failed={} drift={} refused={refused}", report.done.len(), report.failed.len(), report.drift.len());
    if report.failed.is_empty() && report.drift.is_empty() && refused == 0 {
        0
    } else {
        1
    }
}

fn device_probe(cx: &Ctx, rest: &[String]) -> i32 {
    let action = rest.first().map(String::as_str).unwrap_or("status");
    let (k, p) = (DEVICE_PROBE_SHORTCUT, DEVICE_PROBE_PHRASE);
    let status = || match read_rows(&cx.db) {
        Err(_) => "unreadable".to_string(),
        Ok(rows) => match rows.iter().find(|r| r.shortcut == k) {
            None => "absent".into(),
            Some(r) => format!("present needsSave={} cloudRecord={}", r.needs_save_to_cloud, r.has_cloud_record),
        },
    };
    if action == "status" {
        println!("{k}: {}", status());
        return 0;
    }
    if action != "add" && action != "remove" {
        err("device-probe add|remove|status");
        return 2;
    }
    let w = match writer(cx) {
        Ok(w) => w,
        Err(e) => {
            err(&e);
            return 2;
        }
    };
    if let Some(t) = if action == "add" { w.add(k, p) } else { w.remove(k, p) } {
        err(&t);
        return 1;
    }
    let ok = read_back(cx, |rows| rows.iter().any(|r| r.shortcut == k && (action == "remove" || r.has_cloud_record)) == (action == "add"));
    println!("{k}: {}", status());
    if ok {
        0
    } else {
        1
    }
}
