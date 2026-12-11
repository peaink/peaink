//! The custom-spelling verbs that are the Mac's own (CustomSpelling.swift, UsageHits.swift):
//! `import-macwhisper` (MacWhisper's Find & Replace list merged in, existing terms never removed
//! or reworded) and `stats` (each
//! entry's hits since the ledger began, from ~/.local/state/dictation/custom-spelling-hits.json).
//! The rules themselves (key, clean_heard, parse, render) are dictation-core's.

use dictation_core::custom_spelling::{self as cs, Term};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

#[derive(Deserialize, Clone)]
pub struct MacWhisperEntry {
    pub original: String,
    pub replacement: String,
}

#[derive(Serialize, Default)]
pub struct ImportReport {
    pub added_terms: usize,
    pub conflicts: Vec<String>,
    pub entries: usize,
    pub merged_phrases: usize,
    pub phrases: usize,
    pub skipped_same_as_target: usize,
    pub targets: usize,
}

/// Merge MacWhisper's list into `existing` (mergeMacWhisper): entries grouped by target (targets
/// differing only in case or spacing are one group, written the way most entries write it); a
/// phrase another term already hears stays with that term.
pub fn merge_macwhisper(list: &[MacWhisperEntry], existing: &[Term]) -> (Vec<Term>, ImportReport) {
    struct Group {
        spellings: BTreeMap<String, usize>,
        heard: Vec<String>,
        order: usize,
    }
    let mut groups: HashMap<String, Group> = HashMap::new();
    let mut r = ImportReport { entries: list.len(), ..Default::default() };
    for (n, e) in list.iter().enumerate() {
        let target = e.replacement.trim().to_string();
        let heard = cs::clean_heard(&e.original);
        if target.is_empty() || heard.is_empty() {
            continue;
        }
        if heard == target {
            r.skipped_same_as_target += 1;
            continue;
        }
        let g = groups.entry(cs::key(&target)).or_insert(Group { spellings: BTreeMap::new(), heard: Vec::new(), order: n });
        *g.spellings.entry(target).or_insert(0) += 1;
        if !g.heard.iter().any(|h| cs::key(h) == cs::key(&heard)) {
            g.heard.push(heard);
        }
    }
    r.targets = groups.len();
    let mut terms = existing.to_vec();
    let mut owner: HashMap<String, usize> = HashMap::new();
    for (i, t) in terms.iter().enumerate() {
        for h in &t.heard {
            owner.entry(cs::key(&cs::clean_heard(h))).or_insert(i);
        }
    }
    let mut ordered: Vec<Group> = groups.into_values().collect();
    ordered.sort_by_key(|g| g.order);
    for g in ordered {
        let mut by_count: Vec<(&String, &usize)> = g.spellings.iter().collect();
        by_count.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        let spelling = by_count[0].0.clone();
        if g.spellings.len() > 1 {
            let all: Vec<String> = g.spellings.keys().map(|k| format!("\"{k}\"")).collect();
            r.conflicts.push(format!("{} -> kept \"{spelling}\"", all.join(" / ")));
        }
        let idx = terms.iter().position(|t| cs::key(&t.replace) == cs::key(&spelling));
        let target = match idx {
            Some(i) => i,
            None => {
                terms.push(Term { replace: spelling.clone(), heard: Vec::new(), origin: Some("macwhisper".into()), enabled: None, note: None });
                r.added_terms += 1;
                terms.len() - 1
            }
        };
        for h in g.heard {
            let k = cs::key(&h);
            if let Some(&o) = owner.get(&k) {
                if o != target {
                    r.conflicts.push(format!("\"{h}\" is heard by \"{}\" already; not added to \"{spelling}\"", terms[o].replace));
                }
                continue;
            }
            terms[target].heard.push(h);
            owner.insert(k, target);
            r.phrases += 1;
            if idx.is_some() {
                r.merged_phrases += 1;
            }
        }
    }
    terms.retain(|t| !t.heard.is_empty());
    (terms, r)
}

// ── Hit ledgers (UsageHits.swift) ────────────────────────────────────────────

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct LedgerEntry {
    pub count: u64,
    pub last: String,
}

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Ledger {
    pub since: String,
    pub hits: BTreeMap<String, LedgerEntry>,
}

pub fn stamp_now() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    iso8601(secs as i64)
}

/// UTC, `YYYY-MM-DDTHH:MM:SSZ` (ISO8601DateFormatter's withInternetDateTime).
pub fn iso8601(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// A ledger from `path`; a missing one starts now and is written at once (custom spelling's is
/// seeded from the bridge log `seed_log`, so its window starts with the table).
pub fn load_ledger(path: &std::path::Path, seed_log: Option<&std::path::Path>) -> Ledger {
    if let Some(l) = std::fs::read(path).ok().and_then(|d| serde_json::from_slice(&d).ok()) {
        return l;
    }
    if let Some(log) = seed_log {
        return seed(log);
    }
    let fresh = Ledger { since: stamp_now(), hits: BTreeMap::new() };
    write_ledger(path, &fresh);
    fresh
}

fn seed(log: &std::path::Path) -> Ledger {
    let mut l = Ledger { since: stamp_now(), hits: BTreeMap::new() };
    let Ok(text) = std::fs::read_to_string(log) else { return l };
    let mut first: Option<String> = None;
    for line in text.lines().filter(|l| l.contains("] id=") && (l.contains("[custom-spelling]") || l.contains("[dictionary]"))) {
        let Some(at) = line.find("replacement(s): ") else { continue };
        let when: String = line.chars().take(19).collect::<String>().replace(' ', "T");
        first.get_or_insert_with(|| when.clone());
        for item in line[at + 16..].split(", ") {
            let Some(x) = item.rfind(" x") else { continue };
            let Ok(n) = item[x + 2..].parse::<u64>() else { continue };
            let e = l.hits.entry(item[..x].to_string()).or_insert(LedgerEntry { count: 0, last: when.clone() });
            e.count += n;
            e.last = when.clone();
        }
    }
    if let Some(f) = first {
        l.since = f;
    }
    l
}

pub fn write_ledger(path: &std::path::Path, l: &Ledger) {
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if let Ok(text) = serde_json::to_string_pretty(l) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }
}

/// Counts one dictation's hits.
pub fn record_hits(keys: &[String], path: &std::path::Path, seed_log: Option<&std::path::Path>) {
    if keys.is_empty() {
        return;
    }
    let mut l = load_ledger(path, seed_log);
    let now = stamp_now();
    for k in keys {
        let e = l.hits.entry(k.clone()).or_insert(LedgerEntry { count: 0, last: now.clone() });
        e.count += 1;
        e.last = now.clone();
    }
    write_ledger(path, &l);
}

/// One stats table (printHitStats): `rows` are (term, hits, last, detail).
pub fn print_stats(mut rows: Vec<(String, u64, String, String)>, since: &str, label: &str, json: bool) {
    rows.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let fired = rows.iter().filter(|r| r.1 > 0).count();
    if json {
        let v = serde_json::json!({
            "entries": rows.len(), "fired": fired, "since": since,
            "rows": rows.iter().map(|r| serde_json::json!({"detail": r.3, "hits": r.1, "last": r.2, "term": r.0})).collect::<Vec<_>>(),
        });
        println!("{v}");
    } else {
        println!("since {since}: {fired} of {} {label} used", rows.len());
        for r in rows {
            println!("{:6}  {:<20}  {}", r.1, if r.2.is_empty() { "never" } else { &r.2 }, r.0.chars().take(60).collect::<String>());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso8601(1_795_000_000), "2026-11-18T11:06:40Z");
    }
}

// ── the live table (CustomSpelling.swift LiveCustomSpelling) ─────────────────

static LIVE: std::sync::Mutex<dictation_core::kept::Kept<Vec<dictation_core::custom_spelling::Term>>> = std::sync::Mutex::new(dictation_core::kept::Kept::new());
/// The compiled table, only while a dictation uses it and COMPILED_IDLE after (memory first, 2026-12-02); the
/// parsed terms above stay, so a broken edit still keeps the last good table.
static COMPILED: dictation_core::kept::Compiled<Vec<dictation_core::custom_spelling::Term>, dictation_core::custom_spelling::CustomSpelling> =
    dictation_core::idle_drop::IdleDrop::new(dictation_core::kept::COMPILED_IDLE);

/// The terms as they are now (the built-in spellings with the person's custom-spelling.toml over
/// them), merged again when a file changes; a broken edit keeps the last good terms and is logged
/// with its file:line:column. `log` says what was loaded or refused. A settings reload calls this alone.
pub fn refresh(log: &dyn Fn(&str)) -> std::sync::Arc<Vec<dictation_core::custom_spelling::Term>> {
    let r = crate::config::resolved(dictation_core::layers::Kind::CustomSpelling);
    let (v, e) = dictation_core::layers::kept_load(&LIVE, &r, &crate::config::get().config_dir, &|l| log(&format!("[custom-spelling] *** {l} ***")), || {
        dictation_core::layers::custom_spelling(&r).map(|(terms, m)| {
            for w in &m.warnings {
                log(&format!("[custom-spelling] {w}"));
            }
            let on = terms.iter().filter(|t| t.enabled.unwrap_or(true) && !t.replace.trim().is_empty());
            let (n, heard) = on.fold((0, 0), |(n, h), t| (n + 1, h + t.heard.len()));
            log(&format!("[custom-spelling] loaded {n} terms, {heard} heard phrases from {}", m.sources.join(" + ")));
            terms
        })
    });
    if let Some(p) = e {
        log(&format!("[custom-spelling] *** {p} -- keeping the previous {} terms", v.as_ref().map(|t| t.len()).unwrap_or(0)));
    }
    v.unwrap_or_default()
}

/// The table as it is now ([`refresh`]'s terms, compiled; the compiled table is let go when idle).
pub fn live(log: &dyn Fn(&str)) -> std::sync::Arc<dictation_core::custom_spelling::CustomSpelling> {
    use dictation_core::custom_spelling::CustomSpelling;
    let terms = refresh(log);
    if terms.is_empty() {
        return std::sync::Arc::new(CustomSpelling::compile(&[]));
    }
    dictation_core::kept::compiled(&COMPILED, &terms, |t| CustomSpelling::compile(t))
}
