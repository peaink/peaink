//! Keeps every polish style on the newest model of its family (owner, 2026-11-30: "always on the
//! latest"). polish.toml names a model per style ("gpt-6.1-terra"); the account's own Codex model
//! list (`GET chatgpt.com/backend-api/codex/models`, the list the Codex app reads with the same
//! sign-in) says what exists now. Each style is sent to the highest version of the same family
//! this account may use, and the configured name is the fallback for everything that goes wrong.
//!
//! - **Family and version** come from the slug, `gpt-<version>-<family>`: "gpt-6.1-terra" is
//!   family "terra", version 6.1; "gpt-6.2-sol-healthcare" is family "sol-healthcare", so a
//!   configuration never jumps to a variant. A slug without that shape (gpt-reserve,
//!   codex-auto-review) has no family and is never picked.
//! - **What may be picked:** listed with `visibility` "list" (not "hide"), the account's plan in
//!   `available_in_plans` when both are known, the style's reasoning effort among
//!   `supported_reasoning_levels` and its `service_tier` among `service_tiers` (so behaviour stays
//!   the same), not itself retiring (an `upgrade` pointer), never a lower version than the
//!   configured one, and not a model that already failed in this process. Effort `none` is not
//!   checked: the list never advertises it for any model (2026-11-30, all 12), yet the backend
//!   accepts it (`luna light` has polished with it since 2026-11-21) and OpenAI documents it.
//! - **Retired models:** a configured model whose entry carries `upgrade.model` moves to that
//!   model first (followed at most 8 hops, no cycles), then to the newest of the new family.
//! - **When the list fails or lacks the family:** the configured name, unchanged.
//! - **When a picked model fails** with a 4xx other than 401 (refused for this account, or a
//!   setting it does not take), the same style is tried at once with its configured name and the
//!   picked model is avoided for the rest of the process ([`mark_failed`]).
//!
//! The list is fetched at most once a day and cached in a small JSON file per device (the shell
//! chooses where; [`Cache`]): a failed fetch is retried after an hour, the last good list is used
//! for up to seven days, and a list fetched for another account is ignored. Fetching is the
//! shell's, off the dictation's path, so a polish never waits for it ([`super::chatgpt::ChatGpt::model_list`]).

use crate::polish::{Model, Settings};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Mutex;

/// The account's Codex model list. `client_version` is high so that no model is hidden for
/// being newer than some Codex release (the list leaves out models whose
/// `minimal_client_version` is above it; measured 2026-11-30: 0.150.0 showed 5 of 12).
pub const LIST_URL: &str = "https://chatgpt.com/backend-api/codex/models?client_version=999.0.0";
/// The list's URL beside a polish URL: [`LIST_URL`] for the real one, the same server's
/// `models` for any other (a test's fake ChatGPT), so a test never reaches the real list.
pub fn list_url_for(polish_url: &str) -> String {
    if polish_url == crate::chatgpt::polish::DEFAULT_URL {
        return LIST_URL.to_string();
    }
    let base = polish_url.split('?').next().unwrap_or(polish_url);
    let dir = base.rsplit_once('/').map(|(d, _)| d).unwrap_or(base);
    format!("{dir}/models?client_version=999.0.0")
}

/// A good list is kept this long before the next fetch.
pub const FRESH_S: i64 = 24 * 3600;
/// After a failed fetch, the next try waits this long.
pub const RETRY_S: i64 = 3600;
/// The last good list is used for this long when fetches keep failing; then the configured names.
pub const STALE_S: i64 = 7 * 24 * 3600;
/// The cache file's usual name.
pub const CACHE_FILE: &str = "polish-models.json";

/// One model of the list, as much of it as picking needs.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct Listed {
    pub slug: String,
    #[serde(default)]
    pub visibility: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plans: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub efforts: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tiers: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upgrade: Option<String>,
}

/// The answer's fields picking reads; every other field (the 850 KB answer is mostly each model's
/// base instructions) is skipped by serde without being built, so the daily fetch costs the
/// resident bridge little memory.
#[derive(Deserialize)]
struct Answer {
    models: Vec<RawModel>,
}

#[derive(Deserialize)]
struct RawModel {
    slug: Option<String>,
    visibility: Option<String>,
    available_in_plans: Option<Vec<String>>,
    supported_reasoning_levels: Option<Vec<RawLevel>>,
    service_tiers: Option<Vec<RawTier>>,
    upgrade: Option<RawUpgrade>,
}

#[derive(Deserialize)]
struct RawLevel {
    effort: Option<String>,
}

#[derive(Deserialize)]
struct RawTier {
    id: Option<String>,
}

#[derive(Deserialize)]
struct RawUpgrade {
    model: Option<String>,
}

/// The list from the server's answer (`{"models": [...]}`); an error when it has no models or a
/// field has an unexpected type (then every style keeps its configured name).
pub fn parse_list(body: &[u8]) -> Result<Vec<Listed>, String> {
    let a: Answer = serde_json::from_slice(body).map_err(|e| format!("the model list is not the expected JSON ({e})"))?;
    let out: Vec<Listed> = a
        .models
        .into_iter()
        .filter_map(|m| {
            Some(Listed {
                slug: m.slug.filter(|s| !s.is_empty())?,
                visibility: m.visibility.unwrap_or_default(),
                plans: m.available_in_plans,
                efforts: m.supported_reasoning_levels.map(|l| l.into_iter().filter_map(|x| x.effort).collect()),
                tiers: m.service_tiers.map(|t| t.into_iter().filter_map(|x| x.id).collect()),
                upgrade: m.upgrade.and_then(|u| u.model).filter(|s| !s.is_empty()),
            })
        })
        .collect();
    if out.is_empty() {
        return Err("the model list is empty".into());
    }
    Ok(out)
}

/// ("terra", [6, 1]) for "gpt-6.1-terra"; None for a slug without that shape.
pub fn family_version(slug: &str) -> Option<(&str, Vec<u32>)> {
    let rest = slug.strip_prefix("gpt-")?;
    let (version, family) = rest.split_once('-')?;
    if family.is_empty() || !family.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
        return None;
    }
    let v: Option<Vec<u32>> = version.split('.').map(|p| if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) { p.parse().ok() } else { None }).collect();
    Some((family, v?))
}

/// Versions compared part by part, a missing part counting as 0 (6 == 6.0 < 6.1 < 6.10).
fn newer(a: &[u32], b: &[u32]) -> bool {
    let n = a.len().max(b.len());
    let at = |v: &[u32], i: usize| v.get(i).copied().unwrap_or(0);
    (0..n).map(|i| at(a, i).cmp(&at(b, i))).find(|o| o.is_ne()) == Some(std::cmp::Ordering::Greater)
}

/// The tier names that mean the same thing: OpenAI renamed "priority" to "Fast mode" and takes
/// either in a request (Fast mode guide, 2026-07-30).
fn same_tier(a: &str, b: &str) -> bool {
    let norm = |s: &str| if s == "fast" { "priority".to_string() } else { s.to_string() };
    norm(a) == norm(b)
}

/// Whether `l` keeps the style's behaviour and is open to the account.
fn compatible(l: &Listed, m: &Model, plan: Option<&str>) -> bool {
    if let (Some(p), Some(plans)) = (plan, &l.plans) {
        if !plans.iter().any(|x| x == p) {
            return false;
        }
    }
    if let (Some(e), Some(efforts)) = (m.effort.as_deref().filter(|e| *e != "none"), &l.efforts) {
        if !efforts.is_empty() && !efforts.iter().any(|x| x == e) {
            return false;
        }
    }
    if let (Some(t), Some(tiers)) = (m.service_tier.as_deref(), &l.tiers) {
        if !tiers.iter().any(|x| same_tier(x, t)) {
            return false;
        }
    }
    true
}

/// The model a style is sent to, and why it differs from the configured one (None: unchanged).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pick {
    pub model: String,
    pub why: Option<String>,
}

/// The newest model for `m` in `list` (see the module header for the rules). `avoid` names
/// models that must not be picked (those that failed in this process).
pub fn pick(list: &[Listed], m: &Model, plan: Option<&str>, avoid: &dyn Fn(&str) -> bool) -> Pick {
    let find = |slug: &str| list.iter().find(|l| l.slug == slug);
    let usable = |l: &Listed| l.visibility != "hide" && compatible(l, m, plan) && !avoid(&l.slug);
    let mut current = m.model.clone();
    let mut why: Option<String> = None;
    let mut visited = HashSet::from([current.clone()]);
    for _ in 0..8 {
        let Some(next) = find(&current).and_then(|l| l.upgrade.clone()) else { break };
        if !visited.insert(next.clone()) || !find(&next).is_some_and(usable) {
            break;
        }
        why = Some(format!("{current} is retiring; the list names {next}"));
        current = next;
    }
    if let Some((family, version)) = family_version(&current).map(|(f, v)| (f.to_string(), v)) {
        let best = list
            .iter()
            .filter(|l| l.upgrade.is_none() && usable(l))
            .filter_map(|l| family_version(&l.slug).filter(|(f, _)| *f == family).map(|(_, v)| (v, l)))
            .filter(|(v, _)| newer(v, &version))
            .fold(None::<(Vec<u32>, &Listed)>, |acc, (v, l)| match acc {
                Some((bv, bl)) if !newer(&v, &bv) => Some((bv, bl)),
                _ => Some((v, l)),
            });
        if let Some((_, l)) = best {
            why = Some(format!("the newest {family} in the account's model list"));
            current = l.slug.clone();
        }
    }
    if current == m.model {
        why = None;
    }
    Pick { model: current, why }
}

// ── The cache file ──────────────────────────────────────────────────────────

/// What the shell keeps between processes: the last good list, for one account.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct Cache {
    /// The ChatGPT account id the list was fetched for.
    pub account: String,
    /// Unix seconds of the last good fetch (0: none yet).
    pub fetched_at: i64,
    /// Unix seconds of the last try, good or not.
    pub attempted_at: i64,
    pub models: Vec<Listed>,
}

impl Cache {
    pub fn load(path: &std::path::Path) -> Option<Cache> {
        serde_json::from_slice(&std::fs::read(path).ok()?).ok()
    }

    /// Replaced in one step (a temporary file and a rename), readable by this user only.
    pub fn save(&self, path: &std::path::Path) -> std::io::Result<()> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec(self).map_err(std::io::Error::other)?)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        }
        std::fs::rename(&tmp, path)
    }

    /// Whether a fetch is due: no cache, another account, a good list older than a day, or a
    /// failed try older than an hour. A time in the future (a clock set back) counts as due.
    pub fn due(c: Option<&Cache>, account: &str, now: i64) -> bool {
        let Some(c) = c else { return true };
        if c.account != account || c.fetched_at > now + 3600 || c.attempted_at > now + 3600 {
            return true;
        }
        if c.fetched_at > 0 && now - c.fetched_at < FRESH_S {
            return false;
        }
        now - c.attempted_at >= RETRY_S
    }

    /// The list to pick from: this account's, at most seven days old.
    pub fn list_for(&self, account: &str, now: i64) -> Option<&[Listed]> {
        (self.account == account && self.fetched_at > 0 && now - self.fetched_at <= STALE_S && !self.models.is_empty()).then_some(self.models.as_slice())
    }

    /// After a fetch: the new list, or the old one kept with the failed try stamped.
    pub fn after_fetch(old: Option<Cache>, account: &str, now: i64, got: Option<Vec<Listed>>) -> Cache {
        match got {
            Some(models) => Cache { account: account.to_string(), fetched_at: now, attempted_at: now, models },
            None => match old.filter(|c| c.account == account) {
                Some(c) => Cache { attempted_at: now, ..c },
                None => Cache { account: account.to_string(), fetched_at: 0, attempted_at: now, models: vec![] },
            },
        }
    }
}

// ── Picking for a polish ────────────────────────────────────────────────────

/// What one polish picks with: the cached list (if any) and the account's plan.
#[derive(Clone, Debug, Default)]
pub struct Picker {
    pub list: Option<Vec<Listed>>,
    pub plan: Option<String>,
}

impl Picker {
    /// No list: every style keeps its configured name.
    pub fn none() -> Picker {
        Picker::default()
    }

    pub fn from_cache(path: &std::path::Path, account: &str, plan: Option<String>, now: i64) -> Picker {
        let list = Cache::load(path).and_then(|c| c.list_for(account, now).map(<[Listed]>::to_vec));
        Picker { list, plan }
    }

    pub fn pick(&self, m: &Model) -> Pick {
        match &self.list {
            Some(l) => pick(l, m, self.plan.as_deref(), &failed),
            None => Pick { model: m.model.clone(), why: None },
        }
    }
}

/// One model to try: the style as sent, and the configured name when this one was picked.
#[derive(Clone, Debug, PartialEq)]
pub struct Try {
    pub model: Model,
    pub picked_from: Option<String>,
}

/// The models to try for a polish, in order: the preferred style, then polish.toml's others, each
/// as picked and then (when that differs) with its configured name; one per model and tier.
pub fn chain(settings: &Settings, preferred: &Model, picker: &Picker) -> Vec<Try> {
    let mut seen = HashSet::new();
    let mut out = vec![];
    for m in std::iter::once(preferred).chain(settings.models.iter().filter(|m| m.id != preferred.id)) {
        let p = picker.pick(m);
        let mut tries = vec![];
        if p.model != m.model {
            tries.push(Try { model: Model { model: p.model.clone(), ..m.clone() }, picked_from: Some(m.model.clone()) });
        }
        tries.push(Try { model: m.clone(), picked_from: None });
        for t in tries {
            if seen.insert(format!("{}|{}", t.model.model, t.model.service_tier.clone().unwrap_or_default())) {
                out.push(t);
            }
        }
    }
    out
}

/// A failure of a picked model that its configured name may not share: a 4xx other than 401.
pub fn picked_failure(message: &str) -> bool {
    crate::polish::model_refused(message) || ["HTTP 400", "HTTP 403", "HTTP 404", "HTTP 422"].iter().any(|s| message.contains(s))
}

static FAILED: Mutex<Option<HashSet<String>>> = Mutex::new(None);
static NOTED: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// A picked model failed: it is not picked again in this process.
pub fn mark_failed(model: &str) {
    FAILED.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashSet::new).insert(model.to_string());
}

pub fn failed(model: &str) -> bool {
    FAILED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|s| s.contains(model))
}

/// The log line for the first use of a style with a model in this process (None afterwards):
/// "[polish] terra-fast: gpt-6.1-terra -> gpt-6.2-terra (the newest terra in ...)".
pub fn note_once(t: &Try) -> Option<String> {
    let key = format!("{}|{}", t.model.id, t.model.model);
    if !NOTED.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashSet::new).insert(key) {
        return None;
    }
    Some(match &t.picked_from {
        Some(from) => format!("[polish] model {}: {from} -> {} (newer in the account's model list)", t.model.id, t.model.model),
        None => format!("[polish] model {}: {} (as configured)", t.model.id, t.model.model),
    })
}

/// One row per style for `polish models`: id, configured, picked, why.
pub fn table(settings: &Settings, picker: &Picker) -> Vec<serde_json::Value> {
    settings
        .models
        .iter()
        .map(|m| {
            let p = picker.pick(m);
            serde_json::json!({"id": m.id, "label": m.label, "configured": m.model, "sent": p.model, "why": p.why})
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(id: &str, slug: &str, effort: Option<&str>, tier: Option<&str>) -> Model {
        Model { id: id.into(), model: slug.into(), label: id.into(), effort: effort.map(str::to_string), service_tier: tier.map(str::to_string), note: None }
    }

    fn listed(slug: &str) -> Listed {
        Listed { slug: slug.into(), visibility: "list".into(), plans: Some(vec!["plus".into(), "free".into()]), efforts: Some(vec!["low".into(), "medium".into(), "high".into()]), tiers: Some(vec!["priority".into()]), upgrade: None }
    }

    fn never(_: &str) -> bool {
        false
    }

    /// The shape of the real answer (2026-11-30), trimmed.
    const ANSWER: &str = r#"{"models":[
      {"slug":"gpt-6.2-sol","visibility":"list","available_in_plans":["plus","pro"],"supported_reasoning_levels":[{"effort":"low"},{"effort":"medium"}],"service_tiers":[{"id":"priority","name":"Fast"}],"upgrade":null,"base_instructions":"..."},
      {"slug":"gpt-6.1-terra","visibility":"list","available_in_plans":["free","plus"],"supported_reasoning_levels":[{"effort":"low"}],"service_tiers":[{"id":"priority","name":"Fast"}],"upgrade":null},
      {"slug":"gpt-reserve","visibility":"hide","available_in_plans":["plus"],"supported_reasoning_levels":[{"effort":"low"}],"service_tiers":[],"upgrade":null},
      {"slug":"gpt-6-luna","visibility":"list","available_in_plans":["free","plus"],"supported_reasoning_levels":[{"effort":"low"},{"effort":"medium"}],"service_tiers":[{"id":"priority","name":"Fast"}],"upgrade":null},
      {"slug":"gpt-5.6-terra","visibility":"list","available_in_plans":["free","plus"],"supported_reasoning_levels":[{"effort":"low"}],"service_tiers":[{"id":"priority"}],"upgrade":{"model":"gpt-6.1-terra","retirement_at":"2026-12-23T20:00:00Z"}},
      {"no_slug":true}
    ]}"#;

    #[test]
    fn parses_the_real_shape() {
        let l = parse_list(ANSWER.as_bytes()).unwrap();
        assert_eq!(l.len(), 5);
        assert_eq!(l[0], Listed { slug: "gpt-6.2-sol".into(), visibility: "list".into(), plans: Some(vec!["plus".into(), "pro".into()]), efforts: Some(vec!["low".into(), "medium".into()]), tiers: Some(vec!["priority".into()]), upgrade: None });
        assert_eq!(l[4].upgrade.as_deref(), Some("gpt-6.1-terra"));
        assert!(parse_list(b"{}").is_err());
        assert!(parse_list(br#"{"models":[]}"#).is_err());
        assert!(parse_list(b"<html>").is_err());
    }

    #[test]
    fn the_list_url_follows_the_polish_url() {
        assert_eq!(list_url_for(crate::chatgpt::polish::DEFAULT_URL), LIST_URL);
        assert_eq!(list_url_for("http://127.0.0.1:5/backend-api/codex/responses"), "http://127.0.0.1:5/backend-api/codex/models?client_version=999.0.0");
    }

    #[test]
    fn family_and_version_from_the_slug() {
        assert_eq!(family_version("gpt-6.1-terra"), Some(("terra", vec![6, 1])));
        assert_eq!(family_version("gpt-6-luna"), Some(("luna", vec![6])));
        assert_eq!(family_version("gpt-6.2-sol-healthcare"), Some(("sol-healthcare", vec![6, 2])));
        assert_eq!(family_version("gpt-reserve"), None);
        assert_eq!(family_version("codex-auto-review"), None);
        assert_eq!(family_version("gpt-6..1-terra"), None);
        assert!(newer(&[6, 1], &[6]) && newer(&[6, 10], &[6, 2]) && newer(&[7], &[6, 9]) && !newer(&[6, 0], &[6]) && !newer(&[6], &[6, 1]));
    }

    #[test]
    fn todays_list_changes_nothing() {
        let l = parse_list(ANSWER.as_bytes()).unwrap();
        for (slug, effort, tier) in [("gpt-6.1-terra", "low", Some("priority")), ("gpt-6.1-terra", "low", None), ("gpt-6.2-sol", "low", None), ("gpt-6-luna", "low", None), ("gpt-6-luna", "none", None)] {
            let p = pick(&l, &model("x", slug, Some(effort), tier), Some("plus"), &never);
            assert_eq!(p, Pick { model: slug.into(), why: None }, "{slug}");
        }
    }

    #[test]
    fn a_newer_version_of_the_family_is_picked() {
        let l = vec![listed("gpt-6.1-terra"), listed("gpt-6.2-terra"), listed("gpt-6.10-terra"), listed("gpt-7-sol"), listed("gpt-6.2-terra-mini")];
        let p = pick(&l, &model("terra-fast", "gpt-6.1-terra", Some("low"), Some("priority")), Some("plus"), &never);
        assert_eq!(p.model, "gpt-6.10-terra");
        assert!(p.why.unwrap().contains("newest terra"));
        // The configured model need not be listed; a family with nothing newer stays.
        assert_eq!(pick(&l, &model("t", "gpt-6-terra", Some("low"), None), None, &never).model, "gpt-6.10-terra");
        assert_eq!(pick(&l, &model("l", "gpt-6-luna", Some("low"), None), None, &never).model, "gpt-6-luna");
        // Never a lower version.
        assert_eq!(pick(&l, &model("t", "gpt-8-terra", Some("low"), None), None, &never).model, "gpt-8-terra");
    }

    #[test]
    fn hidden_other_plans_other_settings_and_failed_models_are_not_picked() {
        let base = model("t", "gpt-6.1-terra", Some("low"), Some("priority"));
        let hidden = Listed { visibility: "hide".into(), ..listed("gpt-6.2-terra") };
        assert_eq!(pick(&[listed("gpt-6.1-terra"), hidden], &base, Some("plus"), &never).model, "gpt-6.1-terra");
        let pro_only = Listed { plans: Some(vec!["pro".into()]), ..listed("gpt-6.2-terra") };
        assert_eq!(pick(&[pro_only.clone()], &base, Some("plus"), &never).model, "gpt-6.1-terra");
        assert_eq!(pick(&[pro_only], &base, None, &never).model, "gpt-6.2-terra", "plan unknown: not filtered");
        let no_low = Listed { efforts: Some(vec!["medium".into()]), ..listed("gpt-6.2-terra") };
        assert_eq!(pick(&[no_low.clone()], &base, Some("plus"), &never).model, "gpt-6.1-terra");
        assert_eq!(pick(&[no_low], &model("t", "gpt-6.1-terra", Some("none"), None), Some("plus"), &never).model, "gpt-6.2-terra", "effort none is not checked");
        let no_fast = Listed { tiers: Some(vec![]), ..listed("gpt-6.2-terra") };
        assert_eq!(pick(&[no_fast.clone()], &base, Some("plus"), &never).model, "gpt-6.1-terra");
        assert_eq!(pick(&[no_fast], &model("t", "gpt-6.1-terra", Some("low"), None), Some("plus"), &never).model, "gpt-6.2-terra", "no tier asked: any");
        assert_eq!(pick(&[listed("gpt-6.2-terra")], &model("t", "gpt-6.1-terra", Some("low"), Some("fast")), Some("plus"), &never).model, "gpt-6.2-terra", "fast is priority");
        assert_eq!(pick(&[listed("gpt-6.2-terra")], &base, Some("plus"), &|s| s == "gpt-6.2-terra").model, "gpt-6.1-terra");
    }

    #[test]
    fn a_retired_model_follows_its_upgrade_then_the_newest_of_that_family() {
        let old = Listed { upgrade: Some("gpt-6.1-terra".into()), ..listed("gpt-5.6-terra") };
        let p = pick(&[old.clone(), listed("gpt-6.1-terra")], &model("t", "gpt-5.6-terra", Some("low"), None), Some("plus"), &never);
        assert_eq!(p.model, "gpt-6.1-terra");
        assert!(p.why.unwrap().contains("retiring"));
        // Into another family, and on to its newest.
        let moved = Listed { upgrade: Some("gpt-6-sol".into()), ..listed("gpt-5.6-terra") };
        assert_eq!(pick(&[moved, listed("gpt-6-sol"), listed("gpt-6.2-sol")], &model("t", "gpt-5.6-terra", Some("low"), None), None, &never).model, "gpt-6.2-sol");
        // A target that is not listed, is hidden, or loops is not followed.
        let dangling = Listed { upgrade: Some("gpt-9-terra".into()), ..listed("gpt-5.6-terra") };
        assert_eq!(pick(&[dangling], &model("t", "gpt-5.6-terra", Some("low"), None), None, &never).model, "gpt-5.6-terra");
        let a = Listed { upgrade: Some("gpt-5.7-terra".into()), ..listed("gpt-5.6-terra") };
        let b = Listed { upgrade: Some("gpt-5.6-terra".into()), ..listed("gpt-5.7-terra") };
        assert_eq!(pick(&[a, b], &model("t", "gpt-5.6-terra", Some("low"), None), None, &never).model, "gpt-5.7-terra", "one hop, then the loop stops");
        // A retiring model is never the newest pick.
        let retiring_new = Listed { upgrade: Some("gpt-6.1-terra".into()), ..listed("gpt-6.5-terra") };
        assert_eq!(pick(&[retiring_new, listed("gpt-6.1-terra")], &model("t", "gpt-6.1-terra", Some("low"), None), None, &never).model, "gpt-6.1-terra");
    }

    #[test]
    fn the_cache_is_due_daily_retried_hourly_and_kept_a_week() {
        let now = 1_800_000_000;
        assert!(Cache::due(None, "a", now));
        let good = Cache::after_fetch(None, "a", now, Some(vec![listed("gpt-6.1-terra")]));
        assert!(!Cache::due(Some(&good), "a", now + FRESH_S - 1));
        assert!(Cache::due(Some(&good), "a", now + FRESH_S));
        assert!(Cache::due(Some(&good), "b", now), "another account");
        assert!(Cache::due(Some(&good), "a", now - 7200), "a clock set back");
        let failed = Cache::after_fetch(Some(good.clone()), "a", now + FRESH_S, None);
        assert_eq!((failed.fetched_at, failed.models.len()), (now, 1), "the old list is kept");
        assert!(!Cache::due(Some(&failed), "a", now + FRESH_S + RETRY_S - 1));
        assert!(Cache::due(Some(&failed), "a", now + FRESH_S + RETRY_S));
        assert!(failed.list_for("a", now + STALE_S).is_some());
        assert!(failed.list_for("a", now + STALE_S + 1).is_none());
        assert!(failed.list_for("b", now).is_none());
        let first_failed = Cache::after_fetch(Some(good), "b", now, None);
        assert_eq!((first_failed.account.as_str(), first_failed.fetched_at, first_failed.models.len()), ("b", 0, 0));
        assert!(first_failed.list_for("b", now).is_none());
        assert!(!Cache::due(Some(&first_failed), "b", now + 10));
    }

    #[test]
    fn the_cache_file_round_trips_and_a_picker_reads_it() {
        let d = std::env::temp_dir().join(format!("inkwire-polish-models-{}", std::process::id()));
        let p = d.join("sub").join(CACHE_FILE);
        let now = 1_800_000_000;
        Cache::after_fetch(None, "acct", now, Some(vec![listed("gpt-6.1-terra"), listed("gpt-6.2-terra")])).save(&p).unwrap();
        assert_eq!(Cache::load(&p).unwrap().models.len(), 2);
        let m = model("t", "gpt-6.1-terra", Some("low"), None);
        assert_eq!(Picker::from_cache(&p, "acct", None, now).pick(&m).model, "gpt-6.2-terra");
        assert_eq!(Picker::from_cache(&p, "other", None, now).pick(&m).model, "gpt-6.1-terra");
        assert_eq!(Picker::from_cache(&d.join("missing.json"), "acct", None, now).pick(&m).model, "gpt-6.1-terra");
        std::fs::write(&p, "{broken").unwrap();
        assert_eq!(Picker::from_cache(&p, "acct", None, now).pick(&m).model, "gpt-6.1-terra");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_chain_tries_each_pick_then_its_configured_name() {
        let s = crate::polish::parse("schema = 1\n[[template]]\nid = \"c\"\nname = \"C\"\nprompt = \"Task: minimal cleanup of the words.\"\n[[model]]\nid = \"tf\"\nmodel = \"gpt-81-terra\"\nlabel = \"tf\"\neffort = \"low\"\nservice_tier = \"priority\"\n[[model]]\nid = \"t\"\nmodel = \"gpt-81-terra\"\nlabel = \"t\"\neffort = \"low\"\n[[model]]\nid = \"l\"\nmodel = \"gpt-81-luna\"\nlabel = \"l\"\neffort = \"none\"\n").unwrap();
        let picker = Picker { list: Some(vec![listed("gpt-81-terra"), listed("gpt-82-terra"), listed("gpt-81-luna")]), plan: None };
        let c: Vec<(String, String, Option<String>)> = chain(&s, &s.models[0], &picker).into_iter().map(|t| (t.model.id, t.model.model, t.picked_from)).collect();
        assert_eq!(
            c,
            vec![
                ("tf".into(), "gpt-82-terra".into(), Some("gpt-81-terra".into())),
                ("tf".into(), "gpt-81-terra".into(), None),
                ("t".into(), "gpt-82-terra".into(), Some("gpt-81-terra".into())),
                ("t".into(), "gpt-81-terra".into(), None),
                ("l".into(), "gpt-81-luna".into(), None),
            ]
        );
        assert_eq!(chain(&s, &s.models[2], &Picker::none()).iter().map(|t| t.model.model.as_str()).collect::<Vec<_>>(), ["gpt-81-luna", "gpt-81-terra", "gpt-81-terra"]);
        // A failed pick is not picked again.
        mark_failed("gpt-82-terra");
        assert_eq!(chain(&s, &s.models[0], &picker)[0].model.model, "gpt-81-terra");
        assert!(picked_failure("ChatGPT answered HTTP 400: {\"code\":\"unsupported_value\"}") && picked_failure("model_not_found") && !picked_failure("ChatGPT answered HTTP 401: x") && !picked_failure("ChatGPT answered HTTP 500: x"));
        let t = Try { model: model("note-test", "gpt-note-2-terra", None, None), picked_from: Some("gpt-note-1-terra".into()) };
        assert!(note_once(&t).unwrap().contains("gpt-note-1-terra -> gpt-note-2-terra"));
        assert!(note_once(&t).is_none());
    }
}
