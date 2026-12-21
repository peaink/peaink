//! `dictation custom-spelling <verb>`: the verbs both binaries share, run here so the Snippets
//! app's Custom spelling view and the conformance gate get the same bytes from the Mac and from
//! Windows. Each binary keeps its own argument parsing (the Mac has two more verbs,
//! `import-macwhisper` and `stats`, for Mac apps) and writes [`Output`] to its streams.

use crate::custom_spelling;
use serde_json::json;
use std::path::Path;

/// The verbs [`custom_spelling`] runs.
pub const VERBS: [&str; 5] = ["lint", "apply", "export", "check", "write"];

/// What a verb printed and its exit code: 0 ok, 2 invalid, 64 unreadable input.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Output {
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl Output {
    pub(crate) fn line(code: i32, stdout: String, stderr: String) -> Self {
        Output { code, stdout: stdout.into_bytes(), stderr: stderr.into_bytes() }
    }
    fn json(code: i32, v: serde_json::Value) -> Self {
        // serde_json's map is ordered by key: the Mac's JSONEncoder .sortedKeys.
        Output::line(code, format!("{v}\n"), String::new())
    }
}

/// The Mac's jsonQuote (JSONEncoder without .withoutEscapingSlashes) escapes "/".
fn json_quote(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_default().replace('/', "\\/")
}

/// Runs `verb` (one of [`VERBS`]) on the custom spelling at `path`. `stdin` is called only by
/// apply, check and write, which read their input from it.
pub fn custom_spelling(verb: &str, path: &Path, stdin: &mut dyn FnMut() -> std::io::Result<Vec<u8>>) -> Output {
    let load = || std::fs::read_to_string(path).map_err(|_| vec![format!("{} not found", path.display())]).and_then(|t| custom_spelling::parse_terms(&t));
    match verb {
        "lint" => match load() {
            Ok(terms) => {
                let d = custom_spelling::CustomSpelling::compile(&terms);
                Output::line(0, format!("ok: {} terms, {} heard phrases ({})\n", d.len(), d.phrases(), path.display()), String::new())
            }
            Err(e) => Output::line(2, String::new(), e.join("\n") + "\n"),
        },
        "apply" => {
            let Ok(terms) = load() else {
                return Output::line(2, String::new(), format!("{} missing or invalid: dictation custom-spelling lint\n", path.display()));
            };
            let Ok(input) = stdin() else { return Output { code: 64, ..Default::default() } };
            let (text, hits) = custom_spelling::CustomSpelling::compile(&terms).apply_hits(&String::from_utf8_lossy(&input));
            let stderr: String = hits.iter().map(|h| format!("{{\"heard\":{},\"replace\":{}}}\n", json_quote(&h.heard), json_quote(&h.replace))).collect();
            Output::line(0, text, stderr)
        }
        "export" => match custom_spelling::export(path) {
            Ok(doc) => Output::json(0, serde_json::to_value(doc).unwrap_or_default()),
            Err(e) => Output::json(2, json!({"ok": false, "changed": false, "conflict": false, "errors": e})),
        },
        "check" | "write" => {
            let input = stdin().unwrap_or_default();
            let Ok(doc) = serde_json::from_slice::<custom_spelling::Document>(&input) else {
                return Output::json(2, json!({"ok": false, "changed": false, "conflict": false, "errors": ["stdin is not an editor document"]}));
            };
            if verb == "check" {
                let r = custom_spelling::check(&doc);
                return Output::json(if r.ok { 0 } else { 2 }, serde_json::to_value(&r).unwrap_or_default());
            }
            let r = custom_spelling::write(&doc, path);
            Output::json(if r.ok { 0 } else { 2 }, serde_json::to_value(&r).unwrap_or_default())
        }
        _ => Output::line(64, String::new(), format!("unknown custom spelling verb {verb:?}: one of {}\n", VERBS.join("|"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(verb: &str, path: &Path, input: &str) -> Output {
        let bytes = input.as_bytes().to_vec();
        custom_spelling(verb, path, &mut || Ok(bytes.clone()))
    }

    #[test]
    fn the_snippets_app_round_trip() {
        let dir = std::env::temp_dir().join(format!("inkwire-core-cli-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("custom-spelling.toml");
        let _ = std::fs::remove_file(&path);

        // An absent file exports empty, with no digest; the first write creates it.
        let out = run("export", &path, "");
        assert_eq!(out.code, 0);
        let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(doc.get("digest").is_none());
        let w = run("write", &path, r#"{"schema":1,"terms":[{"replace":"ClickHouse","heard":["click house"]}]}"#);
        assert_eq!(w.code, 0, "{}", String::from_utf8_lossy(&w.stdout));
        assert!(String::from_utf8_lossy(&w.stdout).starts_with(r#"{"changed":true,"conflict":false,"digest":""#));

        // A stale digest is a conflict; the file is untouched.
        let stale = run("write", &path, r#"{"schema":1,"expect_digest":"0","terms":[]}"#);
        assert_eq!(stale.code, 2);
        assert!(String::from_utf8_lossy(&stale.stdout).contains(r#""conflict":true"#));

        let a = run("apply", &path, "use Click house/now");
        assert_eq!((a.code, String::from_utf8(a.stdout).unwrap()), (0, "use ClickHouse/now".to_string()));
        assert_eq!(String::from_utf8(a.stderr).unwrap(), "{\"heard\":\"Click house\",\"replace\":\"ClickHouse\"}\n");

        let l = run("lint", &path, "");
        assert_eq!(l.code, 0);
        assert!(String::from_utf8_lossy(&l.stdout).starts_with("ok: 1 terms, 1 heard phrases ("));

        let c = run("check", &path, r#"{"schema":1,"terms":[{"replace":"","heard":[]}]}"#);
        assert_eq!((c.code, String::from_utf8(c.stdout).unwrap()), (2, "{\"errors\":{\"0\":[\"replace is empty\",\"no heard phrase\"]},\"ok\":false}\n".to_string()));
        assert_eq!(run("check", &path, "not json").stdout, b"{\"changed\":false,\"conflict\":false,\"errors\":[\"stdin is not an editor document\"],\"ok\":false}\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_missing_file_and_an_unknown_verb() {
        let path = Path::new("/nonexistent/custom-spelling.toml");
        assert_eq!(run("lint", path, "").stderr, b"/nonexistent/custom-spelling.toml not found\n");
        assert_eq!(run("apply", path, "x").code, 2);
        assert_eq!(run("import-macwhisper", path, "").code, 64);
    }
}

/// The verbs [`keyterms`] runs.
pub const KEYTERM_VERBS: [&str; 8] = ["lint", "list", "candidates", "correct", "export", "write", "add", "remove"];

/// What `dictation keyterms` was asked: the files given with `--file` (common first; an absent file
/// is an empty list; none: the settings folder's chain), the thresholds, and the verb.
pub struct KeytermArgs {
    pub verb: String,
    pub files: Vec<std::path::PathBuf>,
    pub thresholds: crate::keyterms::Thresholds,
    /// The file export, write, add and remove change (one of `files`, or added to them).
    pub target: Option<std::path::PathBuf>,
    pub term: Option<String>,
    pub kind: Option<crate::keyterms::Kind>,
}

/// Parses `<verb> [--file F]... [--target F] [--term T] [--kind name|email|term]
/// [--candidate X] [--replace X] [--margin X]`. `chain`: the caller has the settings folder's chain
/// ([`crate::layers::resolve`]), which stands in for missing `--file` and `--target`.
pub fn keyterm_args(args: &[String], chain: bool) -> Result<KeytermArgs, String> {
    let mut it = args.iter();
    let verb = it.next().cloned().ok_or("missing verb")?;
    if !KEYTERM_VERBS.contains(&verb.as_str()) {
        return Err(format!("unknown keyterms verb {verb:?}: one of {}", KEYTERM_VERBS.join("|")));
    }
    let mut a = KeytermArgs { verb, files: Vec::new(), thresholds: Default::default(), target: None, term: None, kind: None };
    while let Some(flag) = it.next() {
        let v = it.next().ok_or(format!("{flag} needs a value"))?;
        let num = || v.parse::<f64>().map_err(|_| format!("{flag}: not a number: {v}"));
        match flag.as_str() {
            "--file" => a.files.push(v.into()),
            "--candidate" => a.thresholds.candidate = num()?,
            "--replace" => a.thresholds.replace = num()?,
            "--margin" => a.thresholds.margin = num()?,
            "--email-local" => a.thresholds.email_local = num()?,
            "--target" => a.target = Some(v.into()),
            "--term" => a.term = Some(v.trim().to_string()),
            "--kind" => a.kind = Some(match v.as_str() { "name" => crate::keyterms::Kind::Name, "email" => crate::keyterms::Kind::Email, "term" => crate::keyterms::Kind::Term, _ => return Err(format!("--kind: one of name|email|term, not {v}")) }),
            _ => return Err(format!("unknown argument {flag}")),
        }
    }
    // An explicit list gets the target among its files; the chain already holds its own file.
    if let Some(t) = a.target.as_ref().filter(|_| !a.files.is_empty() || !chain) {
        if !a.files.contains(t) {
            a.files.push(t.clone());
        }
    }
    if a.files.is_empty() && !chain {
        return Err("give at least one --file (common first, then the person's own)".into());
    }
    if ["export", "write", "add", "remove"].contains(&a.verb.as_str()) && a.target.is_none() && !chain {
        return Err(format!("{} needs --target F (the file to change)", a.verb));
    }
    if ["add", "remove"].contains(&a.verb.as_str()) && a.term.as_deref().is_none_or(str::is_empty) {
        return Err(format!("{} needs --term T", a.verb));
    }
    Ok(a)
}

/// Loads and checks the lists one person uses together, given as files (no built-in entries), read
/// by the app's own layer rules ([`crate::layers::keyterm_lists`]).
pub fn load_keyterms(files: &[std::path::PathBuf]) -> Result<Vec<crate::keyterms::Keyterm>, Vec<String>> {
    crate::layers::keyterms(&crate::layers::Resolved::explicit(crate::layers::Kind::Keyterms, files.to_vec(), std::path::PathBuf::new())).map(|(l, _)| l)
}

/// The layers a keyterms command reads: the settings folder's chain as the app reads it, or exactly
/// the `--file` list (read by the same rules, a file under the chain's `hosts/` still an overlay).
fn keyterm_chain(a: &KeytermArgs, chain: Option<&crate::layers::Resolved>) -> crate::layers::Resolved {
    match chain {
        Some(r) if a.files.is_empty() => r.clone(),
        _ => {
            let mut r = crate::layers::Resolved::explicit(crate::layers::Kind::Keyterms, a.files.clone(), chain.map(|r| r.dir.clone()).unwrap_or_default());
            if let Some(t) = &a.target {
                r.own_file = t.clone();
            }
            r
        }
    }
}

/// Runs `dictation keyterms <verb>`: lint and list read only the files; candidates and correct
/// read the transcript from `stdin`. `chain` is the settings folder's keyterms
/// ([`crate::layers::resolve`]): without `--file` every verb reads it as the app does (the built-in
/// list, the files, their drop-ins, this computer's host overlay's `[keyterms]` table, the contacts
/// and local files), and the editing verbs change its own file unless `--target` names another.
pub fn keyterms(args: &[String], chain: Option<&crate::layers::Resolved>, stdin: &mut dyn FnMut() -> std::io::Result<Vec<u8>>) -> Output {
    let a = match keyterm_args(args, chain.is_some()) {
        Ok(a) => a,
        Err(e) => return Output::line(64, String::new(), format!("{e}\n")),
    };
    let r = keyterm_chain(&a, chain);
    if ["export", "write", "add", "remove"].contains(&a.verb.as_str()) {
        // The person's own file unless --target names another (with --file too: those are the lists read).
        let target = a.target.clone().or_else(|| chain.map(|c| c.own())).unwrap_or_else(|| r.own());
        return keyterm_edit(&a, &r, &target, stdin);
    }
    // lint is strict: an unknown key the app would ignore is an error here.
    let loaded = crate::layers::keyterm_lists(&r, a.verb == "lint").and_then(|(lists, mut warnings)| {
        let (list, mut dup) = crate::keyterms::union(&lists)?;
        warnings.append(&mut dup);
        Ok((list, warnings))
    });
    let (list, dup_warnings) = match loaded {
        Ok(l) => l,
        Err(e) => return Output::line(2, String::new(), e.iter().map(|m| format!("{m}\n")).collect()),
    };
    let k = crate::keyterms::Keyterms::compile(&list);
    match a.verb.as_str() {
        "lint" => {
            let warn: String = dup_warnings.iter().map(|w| format!("warning: {w}\n")).chain(k.twins().iter().map(|(a, b)| format!("warning: {a:?} and {b:?} sound alike: without the polish model neither is written for the other\n"))).collect();
            let emails = list.iter().filter(|k| k.kind == crate::keyterms::Kind::Email).count();
            Output::line(0, format!("ok: {} names and terms (cap {}), {emails} email addresses (cap {})\n", list.len() - emails, crate::keyterms::MAX_KEYTERMS, crate::keyterms::MAX_EMAIL_KEYTERMS), warn)
        }
        "list" => Output::json(0, json!({ "keyterms": list, "cap": crate::keyterms::MAX_KEYTERMS, "email_cap": crate::keyterms::MAX_EMAIL_KEYTERMS, "twins": k.twins() })),
        verb => {
            let text = match stdin() {
                Ok(b) => String::from_utf8_lossy(&b).into_owned(),
                Err(e) => return Output::line(64, String::new(), format!("stdin: {e}\n")),
            };
            if verb == "candidates" {
                Output::json(0, json!({ "candidates": k.candidates(&text, a.thresholds), "thresholds": a.thresholds }))
            } else {
                let c = k.correct(&text, a.thresholds);
                let hits: String = c.replaced.iter().map(|h| format!("{}\n", serde_json::to_string(h).unwrap_or_default())).collect();
                Output::line(0, c.text, hits)
            }
        }
    }
}

#[cfg(test)]
mod keyterm_cli_tests {
    use super::*;

    #[test]
    fn verbs_args_and_cap() {
        let dir = std::env::temp_dir().join(format!("kt-cli-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("keyterms.toml");
        std::fs::write(&f, "schema = 1\n[[keyterm]]\nterm = \"ClickHouse\"\n").unwrap();
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let fp = f.display().to_string();
        let missing = dir.join("absent.toml").display().to_string();
        let lint = keyterms(&args(&["lint", "--file", &missing, "--file", &fp]), None, &mut || Ok(vec![]));
        assert_eq!((lint.code, String::from_utf8_lossy(&lint.stdout).into_owned()), (0, "ok: 1 names and terms (cap 300), 0 email addresses (cap 1000)\n".into()));
        let fixed = keyterms(&args(&["correct", "--file", &fp]), None, &mut || Ok(b"put it in Click House".to_vec()));
        assert_eq!(String::from_utf8_lossy(&fixed.stdout), "put it in ClickHouse");
        assert_eq!(keyterms(&args(&["nope", "--file", &fp]), None, &mut || Ok(vec![])).code, 64);
        assert_eq!(keyterms(&args(&["lint"]), None, &mut || Ok(vec![])).code, 64);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Item 565 (2026-12-13): a host overlay holding other customizations' tables (`[devices]`, the
    /// DJI profile turned on per host) made lint and list refuse it ("unknown field `devices`") and
    /// export and add skip its keyterms. Every verb now reads the chain as the app does.
    #[test]
    fn a_host_overlay_with_other_tables_gives_only_its_keyterms() {
        use crate::layers::{self, FolderConfig, Kind};
        let d = std::env::temp_dir().join(format!("kt-host-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("hosts")).unwrap();
        std::fs::write(d.join("keyterms.toml"), "schema = 1\n[[keyterm]]\nterm = \"ClickHouse\"\n").unwrap();
        let host = "[devices]\nschema = 1\n[[devices.device]]\nid = \"dji-mic-mini-2s\"\nenabled = true\n\n[snippets]\nschema = 1\n\n[keyterms]\nschema = 1\n[[keyterms.keyterm]]\nterm = \"Restate\"\nkind = \"term\"\n";
        std::fs::write(d.join("hosts/box.toml"), host).unwrap();
        let chain = layers::resolve(Kind::Keyterms, &d, &d, &FolderConfig::load_for(&d, Default::default(), "box").unwrap(), &|_| None);
        let run = |v: &[&str], input: &str| {
            let b = input.as_bytes().to_vec();
            keyterms(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>(), Some(&chain), &mut || Ok(b.clone()))
        };
        let text = |o: &Output| (o.code, String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned());

        let lint = text(&run(&["lint"], ""));
        assert_eq!((lint.0, lint.1.as_str()), (0, "ok: 2 names and terms (cap 300), 0 email addresses (cap 1000)\n"), "{lint:?}");
        let list: serde_json::Value = serde_json::from_slice(&run(&["list"], "").stdout).unwrap();
        let terms: Vec<&str> = list["keyterms"].as_array().unwrap().iter().map(|k| k["term"].as_str().unwrap()).collect();
        assert_eq!(terms, ["ClickHouse", "Restate"]);
        assert_eq!(terms, layers::keyterms(&chain).unwrap().0.iter().map(|k| k.term.as_str()).collect::<Vec<_>>(), "list says what the app loads");
        assert_eq!(run(&["correct"], "deploy it on re state").code, 0);

        // The editor's channel sees the host's keyterms among the others and refuses a duplicate of one.
        let export: serde_json::Value = serde_json::from_slice(&run(&["export"], "").stdout).unwrap();
        assert_eq!(export["file"], d.join("keyterms.toml").display().to_string(), "the own file by default");
        assert_eq!(export["others"][0]["term"], "Restate", "{export}");
        assert_eq!(export["counts"]["names_terms"], 2);
        let add: serde_json::Value = serde_json::from_slice(&run(&["add", "--term", "restate"], "").stdout).unwrap();
        assert_eq!(add["already"]["term"], "Restate", "{add}");
        assert_eq!(run(&["add", "--term", "Ada Example"], "").code, 0);
        let own_real = std::fs::canonicalize(d.join("keyterms.toml")).unwrap().display().to_string();
        let by_target: serde_json::Value = serde_json::from_slice(&run(&["export", "--target", &own_real], "").stdout).unwrap();
        assert_eq!((by_target["keyterms"].as_array().unwrap().len(), by_target["others"].as_array().unwrap().len()), (2, 1), "--target alone keeps the chain, its own file not among the others: {by_target}");

        // Given as --file, the host overlay is still read as one.
        let own = d.join("keyterms.toml").display().to_string();
        let explicit = d.join("hosts/box.toml").display().to_string();
        assert_eq!(text(&run(&["lint", "--file", &own, "--file", &explicit], "")).0, 0);
        let given: serde_json::Value = serde_json::from_slice(&run(&["export", "--file", &explicit], "").stdout).unwrap();
        assert_eq!((given["file"].as_str(), given["others"][0]["term"].as_str()), (Some(own.as_str()), Some("Restate")), "--file without --target edits the chain's own file: {given}");

        // An unknown key inside a keyterm entry: the app ignores it with a warning, lint refuses it.
        std::fs::write(d.join("hosts/box.toml"), format!("{host}weight = 3\n")).unwrap();
        let lint = text(&run(&["lint"], ""));
        assert_eq!(lint.0, 2, "{lint:?}");
        assert!(lint.2.contains("hosts/box.toml [keyterms]: unknown key `weight` in keyterm 1"), "{lint:?}");
        assert_eq!(run(&["list"], "").code, 0, "list reads what the app reads");
        std::fs::write(d.join("keyterms.toml"), "schema = 1\n[[keyterm]]\nterm = \"ClickHouse\"\nsounds = 1\n").unwrap();
        assert!(text(&run(&["lint"], "")).2.contains("keyterms.toml: unknown key `sounds` in keyterm 1"), "the own file too");

        // A broken other layer is an error for the editor, never silently left out.
        std::fs::write(d.join("hosts/box.toml"), "[keyterms]\nschema = 1\n[[keyterms.keyterm]]\nterm = \"\"\n").unwrap();
        std::fs::write(d.join("keyterms.toml"), "schema = 1\n").unwrap();
        let export = run(&["export"], "");
        assert_eq!(export.code, 2, "{}", String::from_utf8_lossy(&export.stdout));
        std::fs::remove_dir_all(&d).ok();
    }
}

/// The editor's document for one keyterm file: its entries, the person's other lists (read
/// only), the counts against both caps, twins and duplicate warnings.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct KeytermDocument {
    pub schema: u32,
    #[serde(default)]
    pub file: Option<String>,
    #[serde(default)]
    pub digest: Option<String>,
    #[serde(default)]
    pub expect_digest: Option<String>,
    pub keyterms: Vec<crate::keyterms::Keyterm>,
}

fn read_target(target: &std::path::Path) -> Result<(Option<Vec<u8>>, Vec<crate::keyterms::Keyterm>), String> {
    match std::fs::read(target) {
        Ok(b) => crate::keyterms::parse(&String::from_utf8_lossy(&b)).map(|l| (Some(b), l)).map_err(|e| e.join("; ")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok((None, Vec::new())),
        Err(e) => Err(format!("{}: {e}", target.display())),
    }
}

/// The other lists, each tagged with its layer, for the editor and for the union check: every
/// layer of `r` but the target's, read as the app reads them ([`crate::layers::keyterm_lists`]; a
/// host overlay's `[keyterms]` table, never its other tables). A broken one is an error, never
/// skipped (before item 565 one that did not parse alone was silently left out).
fn others(r: &crate::layers::Resolved, target: &std::path::Path) -> Result<Vec<crate::layers::KeytermList>, Vec<String>> {
    // The same file however it is spelled (the editor passes its real path: /var is /private/var).
    let same = |origin: &str| origin == target.display().to_string() || std::fs::canonicalize(origin).ok().is_some_and(|o| std::fs::canonicalize(target).ok() == Some(o));
    crate::layers::keyterm_lists(r, false).map(|(lists, _)| lists.into_iter().filter(|(origin, _)| !same(origin)).collect())
}

/// Validates `list` as the target's new content (with every other list) and writes it.
fn save_keyterms(r: &crate::layers::Resolved, target: &std::path::Path, old: Option<&[u8]>, list: Vec<crate::keyterms::Keyterm>) -> Output {
    let header = old.map(|b| crate::keyterms::header_of(&String::from_utf8_lossy(b))).unwrap_or_else(|| "# keyterms.toml -- keyterms for contextual biasing (dictation-core src/keyterms.rs).\n".into());
    let text = crate::keyterms::render(&header, &list);
    if let Err(e) = crate::keyterms::parse(&text) {
        return Output::json(2, json!({ "ok": false, "errors": e }));
    }
    let mut lists = match others(r, target) {
        Ok(l) => l,
        Err(e) => return Output::json(2, json!({ "ok": false, "errors": e })),
    };
    lists.push((target.display().to_string(), list.clone()));
    let warnings = match crate::keyterms::union(&lists) {
        Ok((_, w)) => w,
        Err(e) => return Output::json(2, json!({ "ok": false, "errors": e })),
    };
    let changed = old != Some(text.as_bytes());
    if changed {
        let tmp = target.with_extension("toml.tmp");
        if let Err(e) = std::fs::write(&tmp, &text).and_then(|_| std::fs::rename(&tmp, target)) {
            return Output::json(2, json!({ "ok": false, "errors": [format!("{}: {e}", target.display())] }));
        }
    }
    Output::json(0, json!({ "ok": true, "changed": changed, "count": list.len(), "digest": custom_spelling::sha256_hex(text.as_bytes()), "warnings": warnings }))
}

fn keyterm_edit(a: &KeytermArgs, r: &crate::layers::Resolved, target: &std::path::Path, stdin: &mut dyn FnMut() -> std::io::Result<Vec<u8>>) -> Output {
    let (old, list) = match read_target(target) {
        Ok(x) => x,
        Err(e) => return Output::json(2, json!({ "ok": false, "errors": [e] })),
    };
    let other = match others(r, target) {
        Ok(l) => l,
        Err(e) => return Output::json(2, json!({ "ok": false, "errors": e })),
    };
    match a.verb.as_str() {
        "export" => {
            let mut all = other.clone();
            all.push((target.display().to_string(), list.clone()));
            let (merged, warnings) = crate::keyterms::union(&all).unwrap_or_default();
            let k = crate::keyterms::Keyterms::compile(&merged);
            let emails = merged.iter().filter(|x| x.kind == crate::keyterms::Kind::Email).count();
            let others_json: Vec<_> = other.iter().flat_map(|(f, l)| l.iter().map(move |x| json!({ "term": x.term, "kind": x.kind, "file": f }))).collect();
            Output::json(0, json!({
                "schema": 1, "file": target.display().to_string(), "digest": old.as_deref().map(custom_spelling::sha256_hex),
                "keyterms": list, "others": others_json, "twins": k.twins(), "warnings": warnings,
                "counts": { "names_terms": merged.len() - emails, "emails": emails },
                "caps": { "names_terms": crate::keyterms::MAX_KEYTERMS, "emails": crate::keyterms::MAX_EMAIL_KEYTERMS },
            }))
        }
        "write" => {
            let input = match stdin() { Ok(b) => b, Err(e) => return Output::line(64, String::new(), format!("stdin: {e}\n")) };
            let doc: KeytermDocument = match serde_json::from_slice(&input) {
                Ok(d) => d,
                Err(e) => return Output::json(2, json!({ "ok": false, "errors": [format!("not a keyterms document: {e}")] })),
            };
            if doc.expect_digest != old.as_deref().map(custom_spelling::sha256_hex) {
                return Output::json(2, json!({ "ok": false, "conflict": true, "errors": ["the file changed since it was loaded -- reload, then redo the edit"] }));
            }
            save_keyterms(r, target, old.as_deref(), doc.keyterms)
        }
        "add" => {
            let term = a.term.clone().unwrap_or_default();
            let mut all = other;
            all.push((target.display().to_string(), list.clone()));
            if let Some((f, k)) = all.iter().find_map(|(f, l)| l.iter().find(|k| crate::keyterms::same_term(&k.term, &term)).map(|k| (f.clone(), k.clone()))) {
                return Output::json(0, json!({ "ok": true, "changed": false, "already": { "term": k.term, "file": f } }));
            }
            let mut next = list;
            next.push(crate::keyterms::Keyterm { kind: a.kind.unwrap_or_else(|| crate::keyterms::guess_kind(&term)), term });
            save_keyterms(r, target, old.as_deref(), next)
        }
        _ => {
            let term = a.term.clone().unwrap_or_default();
            let before = list.len();
            let next: Vec<_> = list.into_iter().filter(|k| !crate::keyterms::same_term(&k.term, &term)).collect();
            if next.len() == before {
                return Output::json(3, json!({ "ok": false, "errors": [format!("{term:?} is not in {}", target.display())] }));
            }
            save_keyterms(r, target, old.as_deref(), next)
        }
    }
}

#[cfg(test)]
mod keyterm_edit_tests {
    use super::*;

    fn run(args: &[&str], stdin: &str) -> (i32, serde_json::Value) {
        let b = stdin.as_bytes().to_vec();
        let o = keyterms(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>(), None, &mut || Ok(b.clone()));
        (o.code, serde_json::from_slice(&o.stdout).unwrap_or(serde_json::Value::Null))
    }

    #[test]
    fn add_remove_export_write_keep_one_file_canonical() {
        let dir = std::env::temp_dir().join(format!("kt-edit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let own = dir.join("keyterms.toml");
        let common = dir.join("common.toml");
        std::fs::write(&own, "# mine\nschema = 1\n").unwrap();
        std::fs::write(&common, "schema = 1\n[[keyterm]]\nterm = \"Inkwire\"\n").unwrap();
        let (o, c) = (own.display().to_string(), common.display().to_string());
        let (code, v) = run(&["add", "--file", &c, "--target", &o, "--term", "Robin Fixture"], "");
        assert_eq!((code, v["changed"].as_bool()), (0, Some(true)), "{v}");
        assert!(std::fs::read_to_string(&own).unwrap().starts_with("# mine\nschema = 1\n"), "header kept");
        let (_, v) = run(&["add", "--file", &c, "--target", &o, "--term", "inkwire"], "");
        assert_eq!(v["already"]["term"], "Inkwire", "a duplicate in another list is not added");
        let (_, doc) = run(&["export", "--file", &c, "--target", &o], "");
        assert_eq!(doc["keyterms"][0]["kind"], "name");
        assert_eq!(doc["others"][0]["term"], "Inkwire");
        let stale = serde_json::json!({ "schema": 1, "expect_digest": "nope", "keyterms": [] }).to_string();
        assert_eq!(run(&["write", "--file", &c, "--target", &o], &stale).1["conflict"], true);
        let fresh = serde_json::json!({ "schema": 1, "expect_digest": doc["digest"], "keyterms": [{ "term": "ClickHouse", "kind": "term" }] }).to_string();
        assert_eq!(run(&["write", "--file", &c, "--target", &o], &fresh).0, 0);
        assert_eq!(run(&["remove", "--file", &c, "--target", &o, "--term", "clickhouse"], "").0, 0);
        assert_eq!(run(&["remove", "--file", &c, "--target", &o, "--term", "nope"], "").0, 3);
        let over = serde_json::json!({ "schema": 1, "expect_digest": run(&["export", "--file", &c, "--target", &o], "").1["digest"], "keyterms": (0..300).map(|i| serde_json::json!({ "term": format!("t{i}") })).collect::<Vec<_>>() }).to_string();
        let (code, v) = run(&["write", "--file", &c, "--target", &o], &over);
        assert_eq!(code, 2, "301 with the common list is over the cap: {v}");
        std::fs::remove_dir_all(&dir).ok();
    }
}

// ── dictation config ─────────────────────────────────────────────────────────

/// The shell's own parse of a merged document, as [`ConfigHost::typed`] takes it.
pub type TypedParse<'a> = dyn Fn(crate::layers::Kind, &crate::layers::Merged) -> Option<Result<String, String>> + 'a;

/// What `dictation config` needs from the shell that runs it.
pub struct ConfigHost<'a> {
    /// The settings folder.
    pub dir: std::path::PathBuf,
    /// Who chose it (crate::folders): `DICTATION_CONFIG_DIR`, the app's setting, or the default.
    pub source: crate::folders::Source,
    /// The state folder, where the app's own files and its settings-folder setting live.
    pub state: std::path::PathBuf,
    pub home: std::path::PathBuf,
    /// This computer's short name (crate::folders::computer_name).
    pub computer: String,
    /// The app's own files an older build left in the settings folder (crate::folders::move_state).
    pub state_files: &'a [&'a str],
    /// The customizations this system reads.
    pub kinds: &'a [crate::layers::Kind],
    /// Where each comes from (the shell's environment overrides applied).
    pub resolve: &'a dyn Fn(crate::layers::Kind) -> crate::layers::Resolved,
    /// The shell's own parse of a merged document (snippets, hotkeys): a canonical rendering of the
    /// value it would run with, or its errors. None: the core parses it (custom spelling, keyterms,
    /// polish).
    pub typed: &'a TypedParse<'a>,
    /// config.toml's own problem or warnings, as the shell loaded it.
    pub config: Result<Vec<String>, crate::layers::Problem>,
    /// The effective config.toml with this computer's overlays (values and origins, for `config show`).
    pub folder: crate::layers::FolderConfig,
    /// RFC 3339 time, for adopt's record.
    pub now: String,
}

pub const CONFIG_USAGE: &str = "usage: dictation config path [--plain] | folder [show | set DIR | reset] | state [--dry-run | --apply | --revert] | check | effective [--kind K] [--values-only] | show [--origin] [--json] [--kind K] | init [--only K | --example NAME] | set TABLE.KEY=VALUE... | adopt --from DIR [--hotkeys FILE] [--copy] [--set TABLE.KEY=VALUE]... (--dry-run | --apply) | adopt --revert [--dry-run]";

/// The value a customization runs with, as text (its parser's own `{:#?}`), or every problem.
fn typed_value(h: &ConfigHost, r: &crate::layers::Resolved) -> (Vec<String>, Vec<String>, Result<String, String>) {
    use crate::layers::{self, Kind};
    if r.kind == Kind::Keyterms {
        let sources = layers::layers(r).map(|l| l.iter().map(|x| x.origin.clone()).collect()).unwrap_or_default();
        return match layers::keyterms(r) {
            Ok((l, w)) => (sources, w, Ok(format!("{l:#?}"))),
            Err(e) => (sources, Vec::new(), Err(e.join("; "))),
        };
    }
    let m = match layers::load(r) {
        Ok(m) => m,
        Err(p) => return (Vec::new(), Vec::new(), Err(p.to_string())),
    };
    let broken = layers::rule_problems(r.kind, &m);
    if !broken.is_empty() {
        return (m.sources.clone(), m.warnings.clone(), Err(broken.iter().map(|p| p.to_string()).collect::<Vec<_>>().join("; ")));
    }
    let v = match (h.typed)(r.kind, &m) {
        Some(v) => v,
        None => match r.kind {
            Kind::CustomSpelling => crate::custom_spelling::parse_terms(&m.text).map(|t| format!("{t:#?}")).map_err(|e| layers::parser_problem(&m, &e).to_string()),
            Kind::Polish if m.sources.is_empty() => Ok("None (no polish: the built-in styles are off and there is no file)".into()),
            Kind::Polish => crate::polish::parse(&m.text).map(|s| format!("{s:#?}")).map_err(|e| layers::parser_problem(&m, &e).to_string()),
            Kind::Devices => crate::devices::parse(&m.text).map(|p| format!("{p:#?}")).map_err(|e| layers::parser_problem(&m, &e).to_string()),
            _ => Err(format!("{}: no parser on this system", r.kind.key())),
        },
    };
    (m.sources.clone(), m.warnings.clone(), v)
}

/// The rule problems of a customization this system does not parse ([`crate::layers::rule_problems`]);
/// one that does not load is its own system's to report.
pub(crate) fn rules_only(r: &crate::layers::Resolved) -> Vec<String> {
    crate::layers::load(r).map(|m| crate::layers::rule_problems(r.kind, &m).iter().map(|p| p.to_string()).collect()).unwrap_or_default()
}

/// The layers, lowest first, in the words `config show` prints (one chain for every system).
pub const PRECEDENCE: [&str; 7] = [
    "built-in defaults (the app's examples), unless config.toml [builtin] turns a customization's off",
    "the file in the settings folder (snippets.toml, custom-spelling.toml, ...; config.toml [files] may move it)",
    "its drop-in folder, every *.toml in file-name order (snippets.d/, custom-spelling.d/, ...; names starting with . or _ skipped)",
    "this computer's overlay hosts/<computer>.toml (config keys at its top, a customization's in its [snippets], [hotkeys], ... table)",
    "that overlay's drop-in folder hosts/<computer>.d/",
    "the untracked local file (config.local.toml, snippets.local.toml, ...)",
    "an environment variable (DICTATION_SNIPPETS_FILE and the others replace the whole list; DICTATION_CONFIG_DIR moves the folder)",
];

/// `dictation config show [--origin] [--json] [--kind K]`: every effective value, and with `--origin`
/// the file it came from (`built-in` for a default).
fn config_show(h: &ConfigHost, kinds: &[crate::layers::Kind], origin: bool, as_json: bool, with_config: bool) -> Output {
    use crate::layers::{self, Kind, BUILTIN_ORIGIN};
    let f = &h.folder;
    let mut config_rows: Vec<(String, String, String)> = Vec::new();
    if with_config {
        let o = |k: &str| f.origins.get(k).cloned().unwrap_or_else(|| BUILTIN_ORIGIN.into());
        for k in Kind::ALL {
            let key = format!("builtin.{}", k.key());
            config_rows.push((key.clone(), f.builtin_on(k).to_string(), o(&key)));
        }
        for (k, v) in &f.files {
            config_rows.push((format!("files.{k}"), toml::Value::String(v.clone()).to_string(), o(&format!("files.{k}"))));
        }
        for (k, v) in &f.extra {
            match v {
                toml::Value::Table(t) => t.iter().for_each(|(fk, fv)| config_rows.push((format!("{k}.{fk}"), fv.to_string(), o(&format!("{k}.{fk}"))))),
                _ => config_rows.push((k.clone(), v.to_string(), o(k))),
            }
        }
    }
    let mut kinds_out = serde_json::Map::new();
    let mut text = String::new();
    let mut code = 0;
    if with_config {
        text.push_str(&format!("# config ({}; computer {})
", h.dir.display(), if h.computer.is_empty() { "?" } else { &h.computer }));
        for (k, v, o) in &config_rows {
            text.push_str(&if origin { format!("{k} = {v}    <- {o}
") } else { format!("{k} = {v}
") });
        }
    }
    for k in kinds {
        let r = (h.resolve)(*k);
        let rows = if *k == Kind::Keyterms {
            layers::keyterm_origins(&r).map_err(|e| e.join("; "))
        } else {
            layers::load(&r).map_err(|p| p.to_string()).map(|m| {
                // A scalar or a table's field shows its value too (a list entry is named by its key).
                let doc: toml::Table = m.text.parse().unwrap_or_default();
                let value = |key: &str| -> Option<String> {
                    let mut parts = key.splitn(2, '.');
                    let first = doc.get(parts.next()?)?;
                    Some(match parts.next() { Some(f) => first.get(f)?.to_string(), None => first.to_string() })
                };
                m.origins.into_iter().map(|(key, o)| match (key.contains(' '), value(&key)) { (false, Some(v)) => (format!("{key} = {v}"), o), _ => (key, o) }).collect()
            })
        };
        text.push_str(&format!("# {}
", k.key()));
        match &rows {
            Ok(rows) => {
                for (key, o) in rows {
                    text.push_str(&if origin { format!("{key}    <- {o}
") } else { format!("{key}
") });
                }
            }
            Err(e) => {
                code = 2;
                text.push_str(&format!("ERROR {e}
"));
            }
        }
        kinds_out.insert(
            k.key().into(),
            match rows {
                Ok(rows) => json!({"files": r.files.iter().filter(|p| p.exists()).map(|p| p.display().to_string()).collect::<Vec<_>>(), "values": rows.iter().map(|(key, o)| json!({"key": key, "origin": o})).collect::<Vec<_>>()}),
                Err(e) => json!({"problem": e}),
            },
        );
    }
    if as_json {
        let cfg: Vec<serde_json::Value> = config_rows.iter().map(|(k, v, o)| json!({"key": k, "value": v, "origin": o})).collect();
        return Output::json(code, json!({"dir": h.dir.display().to_string(), "computer": h.computer, "precedence": PRECEDENCE, "config": cfg, "customizations": kinds_out}));
    }
    Output::line(code, text, String::new())
}

/// Whether `dir` is inside a git work tree (a `.git` in it or a folder above it). No git process.
pub fn in_git_work_tree(dir: &Path) -> bool {
    dir.ancestors().any(|a| a.join(".git").exists())
}

/// `dictation config folder [show | set DIR | reset]`: the app's own settings-folder setting
/// (crate::folders), a file in the state folder read at the app's start.
fn config_folder(args: &[String], h: &ConfigHost) -> Output {
    let env_note = (h.source == crate::folders::Source::Env).then(|| format!("{} is set and wins over this setting", crate::folders::ENV));
    let setting = h.state.join(crate::folders::SETTING_FILE);
    match (args.first().map(String::as_str), args.len()) {
        (None | Some("show"), _) => Output::json(0, json!({"dir": h.dir.display().to_string(), "source": h.source, "setting": setting.display().to_string(), "note": env_note})),
        (Some("set"), 2) => {
            let dir = std::path::PathBuf::from(&args[1]);
            match crate::folders::set(&h.state, &dir, &h.home) {
                Ok(stored) => Output::json(0, json!({"ok": true, "set": stored, "setting": setting.display().to_string(), "restart": "takes effect when the app starts again", "note": env_note})),
                Err(e) => Output::json(2, json!({"ok": false, "problem": e})),
            }
        }
        (Some("reset"), 1) => match crate::folders::reset(&h.state) {
            Ok(had) => Output::json(0, json!({"ok": true, "removed": had, "restart": "the default settings folder applies when the app starts again", "note": env_note})),
            Err(e) => Output::json(2, json!({"ok": false, "problem": e})),
        },
        _ => Output::line(64, String::new(), format!("{CONFIG_USAGE}\n")),
    }
}

/// `dictation config <verb>`: the settings folder (crate::layers). `path` and `check` print JSON;
/// `effective` prints each customization's value as its parser holds it (the before/after
/// comparison of a change to the layering); `init` writes the examples into the folder, never over
/// a file; `adopt` makes this device read exactly its own files (built-in entries off), pointing at
/// a folder or copying from it, never moving or overwriting, and `--revert` undoes it. Exit 0 ok,
/// 2 a problem or a refusal, 64 usage.
pub fn config(args: &[String], h: &ConfigHost) -> Output {
    use crate::layers::{self, Kind};
    let flag = |f: &str| args.iter().any(|a| a == f);
    let value = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();
    let usage = || Output::line(64, String::new(), format!("{CONFIG_USAGE}\n"));
    let only: Option<Kind> = match value("--kind").or_else(|| value("--only")) {
        Some(k) => match Kind::from_key(&k) {
            Some(k) if h.kinds.contains(&k) => Some(k),
            _ => return usage(),
        },
        None => None,
    };
    let kinds: Vec<Kind> = h.kinds.iter().copied().filter(|k| only.is_none_or(|o| o == *k)).collect();
    match args.first().map(String::as_str) {
        Some("path") => {
            if flag("--plain") {
                return Output::line(0, format!("{}\n", h.dir.display()), String::new());
            }
            let mut m = serde_json::Map::new();
            for k in &kinds {
                let r = (h.resolve)(*k);
                // `own` is the file the person edits ([`crate::layers::Resolved::own`], what the app's own
                // snippet reconcile and every editor channel use); keyterms add their read-only lists. A settings
                // editor reads these instead of guessing, so it opens the file the app reads.
                let mut v = json!({"files": r.files.iter().map(|f| f.display().to_string()).collect::<Vec<_>>(), "own": r.own().display().to_string(), "builtin": r.builtin, "source": format!("{:?}", r.source).to_lowercase()});
                if *k == Kind::Keyterms {
                    v["common"] = json!(r.files.first().map(|f| f.display().to_string()));
                    v["contacts"] = json!(r.contacts.as_ref().map(|f| f.display().to_string()));
                }
                m.insert(k.key().into(), v);
            }
            Output::json(
                0,
                json!({
                    "dir": h.dir.display().to_string(),
                    "dir_source": h.source,
                    "dir_exists": h.dir.is_dir(),
                    "git": in_git_work_tree(&h.dir),
                    "state": h.state.display().to_string(),
                    "computer": h.computer,
                    "config": h.dir.join(layers::CONFIG_FILE).display().to_string(),
                    "customizations": m
                }),
            )
        }
        Some("folder") => config_folder(&args[1..], h),
        Some("show") => config_show(h, &kinds, flag("--origin"), flag("--json"), only.is_none()),
        Some("state") => {
            // The app's own files out of the settings folder (the app does this at its start); --revert
            // puts them back for a rollback to a build that reads them there.
            let (dry, revert) = (flag("--dry-run"), flag("--revert"));
            if !dry && !revert && !flag("--apply") {
                return usage();
            }
            let r = crate::folders::move_state(&h.dir, &h.state, h.state_files, !dry, revert);
            Output::json(if r.refused.is_empty() { 0 } else { 2 }, json!({"settings": h.dir.display().to_string(), "state": h.state.display().to_string(), "applied": !dry, "revert": revert, "report": r}))
        }
        Some("check") => {
            let mut ok = true;
            let mut m = serde_json::Map::new();
            let cfg = match &h.config {
                Ok(w) => json!({"ok": true, "warnings": w}),
                Err(p) => {
                    ok = false;
                    json!({"ok": false, "problem": p.to_string()})
                }
            };
            for k in &kinds {
                let r = (h.resolve)(*k);
                let (sources, warnings, v) = typed_value(h, &r);
                ok &= v.is_ok();
                m.insert(k.key().into(), json!({"ok": v.is_ok(), "sources": sources, "warnings": warnings, "problem": v.err()}));
            }
            // A customization this system does not read still meets its rules (snippets'
            // trigger_prefix on Windows and Linux), so every system refuses the same files.
            for k in layers::RULED.iter().filter(|k| !h.kinds.contains(*k) && only.is_none_or(|o| o == **k)) {
                let p = rules_only(&(h.resolve)(*k));
                ok &= p.is_empty();
                m.insert(k.key().into(), json!({"ok": p.is_empty(), "rules_only": true, "problem": (!p.is_empty()).then(|| p.join("; "))}));
            }
            // `[pill] placement` (item 184): a wrong value fails the check, placed at its line.
            let pill = match crate::placement::from_extra(&h.folder.extra) {
                Ok(p) => json!({"ok": true, "placement": p.unwrap_or_default().name(), "set": p.is_some()}),
                Err(e) => {
                    ok = false;
                    let file = h.folder.origins.get("pill.placement").cloned().unwrap_or_else(|| h.dir.join(layers::CONFIG_FILE).display().to_string());
                    let text = std::fs::read_to_string(&file).unwrap_or_default();
                    json!({"ok": false, "problem": layers::problem_at_table_key(&file, &text, crate::placement::TABLE, crate::placement::KEY, e).to_string()})
                }
            };
            // `[gpt_proxy]`: as the file sets it (the environment pair, when set, replaces it at run time). Half set, a
            // URL without a scheme or a key file others may read fails the check.
            let gpt_proxy = {
                let p = crate::chatgpt::proxy::Proxy::resolve(&|_| None, &h.folder.extra, &h.dir, &h.home);
                let mut v = p.status();
                let problem = p.ready().err();
                ok &= problem.is_none();
                v["ok"] = problem.is_none().into();
                v
            };
            // Sync-conflict copies and cloud placeholders are reported, never failed on: the person decides.
            let sync = crate::folders::sync_warnings(&h.dir, &h.computer);
            Output::json(if ok { 0 } else { 2 }, json!({"ok": ok, "dir": h.dir.display().to_string(), "dir_exists": h.dir.is_dir(), "config": cfg, "pill": pill, "gpt_proxy": gpt_proxy, "customizations": m, "sync": sync}))
        }
        Some("effective") => {
            let (mut out, mut code) = (String::new(), 0);
            for k in &kinds {
                let r = (h.resolve)(*k);
                let (sources, _, v) = typed_value(h, &r);
                if !flag("--values-only") {
                    out.push_str(&format!("# {} (from: {})\n", k.key(), sources.join(", ")));
                } else {
                    out.push_str(&format!("# {}\n", k.key()));
                }
                match v {
                    Ok(t) => out.push_str(&format!("{t}\n")),
                    Err(e) => {
                        code = 2;
                        out.push_str(&format!("ERROR {e}\n"));
                    }
                }
            }
            Output::line(code, out, String::new())
        }
        Some("init") => {
            let mut written = Vec::new();
            let mut kept = Vec::new();
            let mut files: Vec<(&str, &str)> = kinds.iter().map(|k| (k.file(), k.builtin())).collect();
            if only.is_none() {
                files.push((layers::CONFIG_FILE, layers::builtin::CONFIG));
            }
            if let Some(name) = value("--example") {
                // One example by its name (any system's: a settings folder can serve several computers).
                let all: Vec<(&str, &str)> = Kind::ALL.iter().map(|k| (k.file(), k.builtin())).chain([(layers::CONFIG_FILE, layers::builtin::CONFIG)]).collect();
                match all.iter().find(|(f, _)| f.strip_suffix(".toml") == Some(name.as_str())) {
                    Some(x) => files = vec![*x],
                    None => return Output::line(64, String::new(), format!("no example `{name}`: one of {}\n", all.iter().map(|(f, _)| f.trim_end_matches(".toml")).collect::<Vec<_>>().join(", "))),
                }
            }
            for (name, text) in files {
                let p = h.dir.join(name);
                if p.exists() {
                    kept.push(p.display().to_string());
                    continue;
                }
                if let Err(e) = std::fs::create_dir_all(&h.dir).and_then(|_| std::fs::write(&p, text)) {
                    return Output::line(2, String::new(), format!("{}: {e}\n", p.display()));
                }
                written.push(p.display().to_string());
            }
            Output::json(0, json!({"written": written, "kept_existing": kept}))
        }
        Some("set") => {
            // `config set TABLE.KEY=VALUE...`: an installer's explicit setting (the Linux seat's name). Values are
            // strings, `[builtin]`'s true or false. A file holding none of these tables gains them at its end, its
            // comments kept; otherwise it is written again whole (comments dropped).
            let path = h.dir.join(layers::CONFIG_FILE);
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            let mut t = match layers::parse_table(&path.display().to_string(), &text) {
                Ok(t) => t,
                Err(p) => return Output::line(2, String::new(), format!("{p}\n")),
            };
            let mut set = Vec::new();
            for a in &args[1..] {
                let Some((path_k, v)) = a.split_once('=') else { return usage() };
                let Some((tb, k)) = path_k.split_once('.') else { return usage() };
                let word = |w: &str| !w.is_empty() && w.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
                if !word(tb) || !word(k) {
                    return usage();
                }
                let value = if tb == "builtin" {
                    match v {
                        "true" => toml::Value::Boolean(true),
                        "false" => toml::Value::Boolean(false),
                        _ => return usage(),
                    }
                } else if tb == crate::placement::TABLE && k == crate::placement::KEY {
                    // `[pill] placement` (item 184): only the three names are written.
                    match crate::placement::Placement::parse(v) {
                        Ok(p) => toml::Value::String(p.name().into()),
                        Err(e) => return Output::line(64, String::new(), format!("{e}\n")),
                    }
                } else {
                    toml::Value::String(v.to_string())
                };
                set.push((tb.to_string(), k.to_string(), value));
            }
            if set.is_empty() {
                return usage();
            }
            let fresh_tables = set.iter().all(|(tb, _, _)| !t.contains_key(tb));
            let out = if fresh_tables {
                let mut s = if text.is_empty() { "version = 1\n".to_string() } else { text.clone() };
                let mut tables: Vec<&str> = set.iter().map(|(tb, _, _)| tb.as_str()).collect();
                tables.dedup();
                for tb in tables {
                    if !s.ends_with('\n') {
                        s.push('\n');
                    }
                    s.push_str(&format!("\n[{tb}]\n"));
                    for (_, k, v) in set.iter().filter(|(x, _, _)| x == tb) {
                        s.push_str(&format!("{k} = {v}\n"));
                    }
                }
                s
            } else {
                for (tb, k, v) in &set {
                    let e = t.entry(tb.clone()).or_insert_with(|| toml::Value::Table(toml::Table::new()));
                    match e.as_table_mut() {
                        Some(x) => {
                            x.insert(k.clone(), v.clone());
                        }
                        None => return Output::line(2, String::new(), format!("{}: {tb} is not a table\n", path.display())),
                    }
                }
                match toml::to_string(&t) {
                    Ok(s) => s,
                    Err(e) => return Output::line(2, String::new(), format!("{}: {e}\n", path.display())),
                }
            };
            if let Err(p) = layers::parse_table(&path.display().to_string(), &out) {
                return Output::line(2, String::new(), format!("the result would not parse: {p}\n"));
            }
            let tmp = path.with_extension("toml.tmp");
            if let Err(e) = std::fs::create_dir_all(&h.dir).and_then(|_| std::fs::write(&tmp, &out)).and_then(|_| std::fs::rename(&tmp, &path)) {
                return Output::line(2, String::new(), format!("{}: {e}\n", path.display()));
            }
            let names: Vec<String> = set.iter().map(|(tb, k, _)| format!("{tb}.{k}")).collect();
            Output::json(0, json!({"written": path.display().to_string(), "set": names}))
        }
        Some("adopt") => {
            let (dry, apply) = (flag("--dry-run"), flag("--apply"));
            if flag("--revert") {
                let r = layers::adopt_revert(&h.dir, &h.state, !dry);
                return Output::json(if r.ok { 0 } else { 2 }, serde_json::to_value(&r).unwrap_or_default());
            }
            let Some(from) = value("--from") else { return usage() };
            if dry == apply {
                return usage();
            }
            let hotkeys = value("--hotkeys").map(std::path::PathBuf::from);
            let mut plan = layers::AdoptPlan::new(&h.dir, &h.state, Path::new(&from), hotkeys.as_deref(), flag("--copy"));
            for (i, a) in args.iter().enumerate() {
                if a == "--set" {
                    match args.get(i + 1).and_then(|v| layers::AdoptPlan::parse_set(v)) {
                        Some(x) => plan.extra.push(x),
                        None => return usage(),
                    }
                }
            }
            let r = layers::adopt(&plan, apply, &h.now);
            Output::json(if r.ok { 0 } else { 2 }, serde_json::to_value(&r).unwrap_or_default())
        }
        _ => usage(),
    }
}

#[cfg(test)]
mod config_set_tests {
    use super::*;

    #[test]
    fn config_set_adds_tables_keeping_comments_and_rewrites_an_existing_one() {
        let d = std::env::temp_dir().join(format!("cli-config-set-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let none = |_: crate::layers::Kind| unreachable!();
        let host = ConfigHost { dir: d.clone(), source: crate::folders::Source::Default, state: d.join("state"), home: d.clone(), computer: "box".into(), state_files: &[], kinds: &[], resolve: &none, typed: &|_, _| None, config: Ok(Vec::new()), folder: Default::default(), now: "t".into() };
        let run = |a: &[&str]| config(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>(), &host);
        std::fs::write(d.join("config.toml"), "# mine\nversion = 1\n").unwrap();
        assert_eq!(run(&["set", "seat.name=seat-one", "seat.guide=~/g.html", "builtin.keyterms=false"]).code, 0);
        let t = std::fs::read_to_string(d.join("config.toml")).unwrap();
        assert!(t.starts_with("# mine\n"), "{t}");
        let c = crate::layers::FolderConfig::parse("c", &t, crate::layers::Known { scalars: &[], tables: &[("seat", &["name", "guide"])] }).unwrap();
        assert_eq!(c.extra["seat"]["name"].as_str(), Some("seat-one"));
        assert!(!c.builtin_on(crate::layers::Kind::Keyterms));
        assert_eq!(run(&["set", "seat.name=other"]).code, 0, "an existing table is rewritten");
        let c = crate::layers::FolderConfig::parse("c", &std::fs::read_to_string(d.join("config.toml")).unwrap(), crate::layers::Known { scalars: &[], tables: &[("seat", &["name", "guide"])] }).unwrap();
        assert_eq!((c.extra["seat"]["name"].as_str(), c.extra["seat"]["guide"].as_str()), (Some("other"), Some("~/g.html")));
        assert_eq!(run(&["set", "builtin.keyterms=maybe"]).code, 64);
        assert_eq!(run(&["set", "nodot=1"]).code, 64);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn config_check_reports_the_transcription_proxy_and_fails_a_half_set_one() {
        let d = std::env::temp_dir().join(format!("cli-config-proxy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let empty = crate::layers::FolderConfig::default();
        let none = |k: crate::layers::Kind| crate::layers::resolve(k, &d, &d, &empty, &|_| None);
        let known = crate::layers::Known { scalars: &[], tables: &[(crate::chatgpt::proxy::TABLE, crate::chatgpt::proxy::FIELDS)] };
        let check = |text: &str| {
            std::fs::write(d.join("config.toml"), text).unwrap();
            let folder = crate::layers::FolderConfig::load_for(&d, known, "box").unwrap();
            assert!(folder.warnings.is_empty(), "{:?}", folder.warnings);
            let host = ConfigHost { dir: d.clone(), source: crate::folders::Source::Default, state: d.join("state"), home: d.clone(), computer: "box".into(), state_files: &[], kinds: &[], resolve: &none, typed: &|_, _| None, config: Ok(Vec::new()), folder, now: "t".into() };
            let o = config(&["check".to_string()], &host);
            (o.code, serde_json::from_slice::<serde_json::Value>(&o.stdout).unwrap()["gpt_proxy"].clone())
        };
        let (code, p) = check("version = 1\n");
        assert_eq!((code, p["mode"].as_str()), (0, Some("off")));
        let (code, p) = check("version = 1\n[gpt_proxy]\nurl = \"https://proxy.test/t\"\n");
        assert_eq!((code, p["mode"].as_str(), p["ok"].as_bool()), (2, Some("misconfigured"), Some(false)));
        std::fs::write(d.join("proxy-key"), "k-1\n").unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(d.join("proxy-key"), std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
        let (code, p) = check("version = 1\n[gpt_proxy]\nurl = \"https://proxy.test/t\"\nkey_file = \"proxy-key\"\n");
        assert_eq!((code, p["mode"].as_str(), p["key_ok"].as_bool()), (0, Some("on"), Some(true)), "{p}");
        assert!(!p.to_string().contains("k-1"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn config_check_reports_the_pill_placement_and_set_writes_only_its_names() {
        let d = std::env::temp_dir().join(format!("cli-config-pill-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let empty = crate::layers::FolderConfig::default();
        let none = |k: crate::layers::Kind| crate::layers::resolve(k, &d, &d, &empty, &|_| None);
        let known = crate::layers::Known { scalars: &[], tables: &[(crate::placement::TABLE, crate::placement::FIELDS)] };
        let check = |text: &str| {
            std::fs::write(d.join("config.toml"), text).unwrap();
            let folder = crate::layers::FolderConfig::load_for(&d, known, "box").unwrap();
            let host = ConfigHost { dir: d.clone(), source: crate::folders::Source::Default, state: d.join("state"), home: d.clone(), computer: "box".into(), state_files: &[], kinds: &[], resolve: &none, typed: &|_, _| None, config: Ok(Vec::new()), folder, now: "t".into() };
            let o = config(&["check".to_string()], &host);
            (o.code, serde_json::from_slice::<serde_json::Value>(&o.stdout).unwrap()["pill"].clone())
        };
        let (code, pill) = check("version = 1\n");
        assert_eq!((code, pill["placement"].as_str(), pill["set"].as_bool()), (0, Some("front"), Some(false)));
        let (code, pill) = check("version = 1\n[pill]\nplacement = \"tray\"\n");
        assert_eq!((code, pill["placement"].as_str()), (0, Some("tray")));
        let (code, pill) = check("version = 1\n\n[pill]\nplacement = \"dock\"\n");
        assert_eq!((code, pill["ok"].as_bool()), (2, Some(false)));
        assert!(pill["problem"].as_str().unwrap().contains("config.toml:4:"), "placed at its line: {pill}");
        let host = ConfigHost { dir: d.clone(), source: crate::folders::Source::Default, state: d.join("state"), home: d.clone(), computer: "box".into(), state_files: &[], kinds: &[], resolve: &none, typed: &|_, _| None, config: Ok(Vec::new()), folder: Default::default(), now: "t".into() };
        std::fs::write(d.join("config.toml"), "version = 1\n").unwrap();
        assert_eq!(config(&["set".into(), "pill.placement=dock".into()], &host).code, 64, "no Dock");
        assert_eq!(config(&["set".into(), "pill.placement=Behind".into()], &host).code, 0);
        let c = crate::layers::FolderConfig::parse("c", &std::fs::read_to_string(d.join("config.toml")).unwrap(), known).unwrap();
        assert_eq!(crate::placement::from_extra(&c.extra), Ok(Some(crate::placement::Placement::Behind)));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// `config path` names the file each customization's editor edits (`own`; keyterms also `common` and
    /// `contacts`), so an editor opens the file the app reads instead of guessing the settings folder.
    /// Three layouts: the folder's own files (the app as installed), config.toml `[files]` (adopt's point
    /// mode), and environment overrides naming the exact files.
    #[test]
    fn config_path_names_the_file_each_editor_edits_in_every_layout() {
        use crate::layers::Kind;
        let d = std::env::temp_dir().join(format!("cli-config-path-own-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("data")).unwrap();
        let kinds = [Kind::Snippets, Kind::CustomSpelling, Kind::Keyterms, Kind::Polish, Kind::Hotkeys];
        let path = |folder: crate::layers::FolderConfig, env: &dyn Fn(&str) -> Option<std::path::PathBuf>| {
            let resolve = |k: Kind| crate::layers::resolve(k, &d, &d, &folder, env);
            let host = ConfigHost { dir: d.clone(), source: crate::folders::Source::Default, state: d.join("state"), home: d.clone(), computer: "box".into(), state_files: &[], kinds: &kinds, resolve: &resolve, typed: &|_, _| None, config: Ok(Vec::new()), folder: folder.clone(), now: "t".into() };
            let o = config(&["path".to_string()], &host);
            assert_eq!(o.code, 0);
            serde_json::from_slice::<serde_json::Value>(&o.stdout).unwrap()["customizations"].clone()
        };
        let s = |p: std::path::PathBuf| p.display().to_string();
        // The folder's own files.
        let c = path(Default::default(), &|_| None);
        assert_eq!(c["snippets"]["own"], s(d.join("snippets.toml")));
        assert_eq!(c["hotkeys"]["own"], s(d.join("hotkeys.toml")));
        assert_eq!((c["keyterms"]["own"].clone(), c["keyterms"]["common"].clone(), c["keyterms"]["contacts"].clone()), (s(d.join("keyterms.toml")).into(), s(d.join("keyterms-common.toml")).into(), s(d.join("keyterms-contacts.toml")).into()));
        assert!(c["snippets"].get("common").is_none(), "common and contacts are keyterms' only");
        // config.toml [files] (adopt pointing at another folder).
        std::fs::write(d.join("config.toml"), format!("version = 1\n[files]\nsnippets = {:?}\nkeyterms = {:?}\n", s(d.join("data/snippets.toml")), s(d.join("data/keyterms.toml")))).unwrap();
        let folder = crate::layers::FolderConfig::load_for(&d, crate::layers::Known { scalars: &[], tables: &[] }, "box").unwrap();
        let c = path(folder, &|_| None);
        assert_eq!((c["snippets"]["own"].clone(), c["snippets"]["source"].clone()), (s(d.join("data/snippets.toml")).into(), "setting".into()));
        assert_eq!(c["keyterms"]["own"], s(d.join("data/keyterms.toml")));
        assert_eq!(c["polish"]["own"], s(d.join("polish.toml")), "a kind [files] leaves alone stays in the folder");
        // Environment overrides, which win over config.toml.
        let data = d.join("data");
        let env = |v: &str| match v {
            "DICTATION_SNIPPETS_FILE" => Some(data.join("s.toml")),
            "DICTATION_HOTKEYS_FILE" => Some(data.join("h.toml")),
            "DICTATION_KEYTERMS_COMMON_FILE" => Some(data.join("kc.toml")),
            "DICTATION_KEYTERMS_FILE" => Some(data.join("k.toml")),
            "DICTATION_KEYTERMS_CONTACTS_FILE" => Some(data.join("contacts.toml")),
            _ => None,
        };
        let folder = crate::layers::FolderConfig::load_for(&d, crate::layers::Known { scalars: &[], tables: &[] }, "box").unwrap();
        let c = path(folder, &env);
        assert_eq!((c["snippets"]["own"].clone(), c["snippets"]["source"].clone()), (s(data.join("s.toml")).into(), "env".into()));
        assert_eq!(c["hotkeys"]["own"], s(data.join("h.toml")));
        assert_eq!((c["keyterms"]["own"].clone(), c["keyterms"]["common"].clone(), c["keyterms"]["contacts"].clone()), (s(data.join("k.toml")).into(), s(data.join("kc.toml")).into(), s(data.join("contacts.toml")).into()));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn config_folder_set_show_reset_and_init_one_example_once() {
        let d = std::env::temp_dir().join(format!("cli-config-folder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("clone")).unwrap();
        let none = |_: crate::layers::Kind| unreachable!();
        let host = ConfigHost { dir: d.join("settings"), source: crate::folders::Source::Default, state: d.join("state"), home: d.clone(), computer: "box".into(), state_files: &[], kinds: &[], resolve: &none, typed: &|_, _| None, config: Ok(Vec::new()), folder: Default::default(), now: "t".into() };
        let run = |a: &[&str]| config(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>(), &host);
        let out = |o: &Output| serde_json::from_slice::<serde_json::Value>(&o.stdout).unwrap();
        let set = run(&["folder", "set", &d.join("clone").display().to_string()]);
        assert_eq!((set.code, out(&set)["set"].as_str()), (0, Some("~/clone")));
        assert_eq!(std::fs::read_to_string(d.join("state").join(crate::folders::SETTING_FILE)).unwrap(), "~/clone\n");
        assert_eq!(run(&["folder", "set", &d.join("missing").display().to_string()]).code, 2);
        assert_eq!(out(&run(&["folder", "reset"]))["removed"], true);
        assert_eq!(run(&["folder", "set"]).code, 64);
        assert_eq!(String::from_utf8(run(&["path", "--plain"]).stdout).unwrap(), format!("{}\n", d.join("settings").display()));
        let first = run(&["init", "--example", "snippets"]);
        assert_eq!(out(&first)["written"].as_array().unwrap().len(), 1);
        assert_eq!(std::fs::read_to_string(d.join("settings/snippets.toml")).unwrap(), crate::layers::builtin::SNIPPETS);
        std::fs::write(d.join("settings/snippets.toml"), "mine").unwrap();
        let again = run(&["init", "--example", "snippets"]);
        assert_eq!((again.code, out(&again)["kept_existing"].as_array().unwrap().len()), (0, 1));
        assert_eq!(std::fs::read_to_string(d.join("settings/snippets.toml")).unwrap(), "mine", "never overwritten");
        assert_eq!(run(&["init", "--example", "nope"]).code, 64);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// `dictation add …` (crate::add) with the real clock, and between push attempts a wait of 1, 2, 4, 8,
/// 16 s plus up to a second of jitter, so several bots retrying at once spread out.
pub fn add_command(args: &[String], h: &ConfigHost, stdin: &mut dyn FnMut() -> std::io::Result<Vec<u8>>) -> Output {
    let now_ms = crate::time::Clock::now_unix_ms(&crate::time::SystemClock).max(0) as u64;
    crate::add::add(args, h, now_ms, &backoff, stdin)
}

/// `dictation commit --source NAME …` (crate::add::commit_edits) with the same waits as `add`.
pub fn commit_command(args: &[String], h: &ConfigHost) -> Output {
    crate::add::commit_edits(args, h, &backoff)
}

fn backoff(attempt: u32) {
    let jitter = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_millis() as u64).unwrap_or(0);
    std::thread::sleep(std::time::Duration::from_millis((1000u64 << (attempt.saturating_sub(1)).min(4)) + jitter));
}

/// Takes `--config-dir DIR` out of a command line: the settings folder for this one run (a bot's clone,
/// no running app needed). The shell sets `DICTATION_CONFIG_DIR` from it before it reads any setting.
pub fn take_config_dir(args: &mut Vec<String>) -> Option<String> {
    let i = args.iter().position(|a| a == "--config-dir")?;
    let v = args.get(i + 1).cloned()?;
    args.drain(i..=i + 1);
    Some(v)
}
