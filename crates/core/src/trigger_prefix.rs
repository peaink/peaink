//! `trigger_prefix`: an optional top-level key of `snippets.toml` (beside `[mac]`) that every
//! snippet trigger the person writes must start with, so one rule elsewhere (a keyboard remapper
//! that forwards keys to the app while macOS holds Secure Input, say) can know a trigger by its
//! first characters. Unset: no rule. The key may sit in any snippets layer (the file, a drop-in, a
//! host overlay's `[snippets]` table, the local file); the later layer wins, as for every value.
//!
//! Enforced before anything is written: `dictation config check` and `dictation commit` report each
//! trigger without it (on every system, including those whose binary has no snippet parser),
//! `dictation add snippet` refuses a new one, and the Mac's `dictation snippets check|write` (what
//! Snippets.app's editor calls) refuses an entry without it. The built-in example snippets are not
//! the person's to rename and are not checked; `[builtin] snippets = false` turns them off. The live
//! expander never refuses a trigger: an entry already written still expands.
//!
//! `trigger_prefix_exempt` (2026-12-04, owner: triggers with `@` such as `it@` and `@c` need no `$`):
//! an optional list of strings beside it; a trigger that contains any of them needs no prefix. It
//! is resolved like the prefix (any snippets layer, the later wins) and means nothing without one.

use crate::layers::{Merged, Problem, BUILTIN_ORIGIN};
use toml::Value;

/// The key's name, at the top of a snippets document.
pub const KEY: &str = "trigger_prefix";
/// The exemption's key, beside [`KEY`].
pub const EXEMPT_KEY: &str = "trigger_prefix_exempt";

/// The rule a snippets document sets: every trigger starts with `prefix` or contains one of `exempt`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rule {
    pub prefix: String,
    pub exempt: Vec<String>,
}

impl Rule {
    /// Why `trigger` breaks the rule, or None when it meets it.
    pub fn violation(&self, trigger: &str) -> Option<String> {
        if trigger.starts_with(&self.prefix) || self.exempt.iter().any(|e| trigger.contains(e.as_str())) {
            return None;
        }
        let mut why = format!("snippet trigger {} does not start with {KEY} {}", Value::String(trigger.into()), Value::String(self.prefix.clone()));
        if !self.exempt.is_empty() {
            let list: Vec<String> = self.exempt.iter().map(|e| Value::String(e.clone()).to_string()).collect();
            why.push_str(&format!(" or contain one of {EXEMPT_KEY} [{}]", list.join(", ")));
        }
        Some(why)
    }
}

/// The exemption a snippets document sets: None when the key is absent (or the text is not TOML).
/// It must be a list of non-empty strings.
pub fn exempt_of(text: &str) -> Result<Option<Vec<String>>, String> {
    let Ok(t) = text.parse::<toml::Table>() else { return Ok(None) };
    let Some(v) = t.get(EXEMPT_KEY) else { return Ok(None) };
    let bad = || format!("{EXEMPT_KEY} must be a list of non-empty strings, like [\"@\"]");
    let list = v.as_array().ok_or_else(bad)?;
    list.iter().map(|x| x.as_str().filter(|s| !s.is_empty()).map(String::from).ok_or_else(bad)).collect::<Result<Vec<_>, _>>().map(Some)
}

/// The whole rule of a snippets document: None without a prefix (an exemption alone is no rule).
pub fn rule_of(text: &str) -> Result<Option<Rule>, String> {
    let exempt = exempt_of(text)?.unwrap_or_default();
    Ok(of(text)?.map(|prefix| Rule { prefix, exempt }))
}

/// The prefix a snippets document sets: None when the key is absent (or the text is not TOML: its
/// parser reports that). An empty string or a value that is not a string is an error.
pub fn of(text: &str) -> Result<Option<String>, String> {
    let Ok(t) = text.parse::<toml::Table>() else { return Ok(None) };
    match t.get(KEY) {
        None => Ok(None),
        Some(Value::String(s)) if !s.is_empty() => Ok(Some(s.clone())),
        Some(Value::String(_)) => Err(format!("{KEY} = \"\": remove the key for no rule")),
        Some(v) => Err(format!("{KEY} must be a string, not {}", v.type_str())),
    }
}

/// Why `trigger` breaks a prefix-only rule, or None when it starts with `prefix`.
pub fn violation(prefix: &str, trigger: &str) -> Option<String> {
    Rule { prefix: prefix.into(), exempt: Vec::new() }.violation(trigger)
}

/// Every problem the rule finds in a merged snippets document: a bad value, then each trigger from
/// the person's layers without the prefix, named with the file it came from.
pub fn problems(m: &Merged) -> Vec<Problem> {
    let origin = |key: &str| m.origins.iter().find(|(k, _)| k == key).map(|(_, o)| o.clone());
    let set_in = origin(KEY).unwrap_or_else(|| m.sources.last().cloned().unwrap_or_else(|| BUILTIN_ORIGIN.into()));
    let rule = match rule_of(&m.text) {
        Ok(Some(r)) => r,
        Ok(None) => return Vec::new(),
        Err(e) if e.starts_with(EXEMPT_KEY) => return vec![Problem::new(&origin(EXEMPT_KEY).unwrap_or(set_in), e)],
        Err(e) => return vec![Problem::new(&set_in, e)],
    };
    let Ok(doc) = m.text.parse::<toml::Table>() else { return Vec::new() };
    let triggers = doc.get("snippet").and_then(Value::as_array).into_iter().flatten().filter_map(|s| s.get("trigger").and_then(Value::as_str));
    triggers
        .filter_map(|t| {
            let file = origin(&format!("snippet {}", Value::String(t.into()))).unwrap_or_else(|| set_in.clone());
            if file == BUILTIN_ORIGIN {
                return None;
            }
            rule.violation(t).map(|why| Problem::new(&file, format!("{why} (set in {set_in})")))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layers::{merge, Kind, Layer};

    fn lay(origin: &str, text: &str) -> Layer<'static> {
        Layer { origin: origin.into(), text: text.to_string().into() }
    }

    #[test]
    fn the_value() {
        assert_eq!(of("schema = 1\n").unwrap(), None);
        assert_eq!(of("schema = 1\ntrigger_prefix = '$'\n").unwrap().as_deref(), Some("$"));
        assert!(of("trigger_prefix = ''\n").unwrap_err().contains("remove the key"));
        assert!(of("trigger_prefix = 1\n").unwrap_err().contains("must be a string"));
        assert_eq!(violation("$", "$sell"), None);
        assert!(violation("$", ";;sig").unwrap().contains(r#"snippet trigger ";;sig" does not start with trigger_prefix "$""#));
    }

    #[test]
    fn the_exemption() {
        assert_eq!(exempt_of("schema = 1\n").unwrap(), None);
        assert_eq!(exempt_of("trigger_prefix_exempt = ['@']\n").unwrap(), Some(vec!["@".to_string()]));
        assert_eq!(exempt_of("trigger_prefix_exempt = []\n").unwrap(), Some(vec![]));
        assert!(exempt_of("trigger_prefix_exempt = '@'\n").unwrap_err().contains("must be a list"));
        assert!(exempt_of("trigger_prefix_exempt = ['']\n").unwrap_err().contains("non-empty"));
        assert_eq!(rule_of("trigger_prefix_exempt = ['@']\n").unwrap(), None, "an exemption alone is no rule");
        let r = rule_of("trigger_prefix = '$'\ntrigger_prefix_exempt = ['@', '::']\n").unwrap().unwrap();
        for ok in ["$sell", "@c", "it@", "hello@x", "a::b"] {
            assert_eq!(r.violation(ok), None, "{ok}");
        }
        let why = r.violation("sell").unwrap();
        assert!(why.contains(r#"snippet trigger "sell" does not start with trigger_prefix "$" or contain one of trigger_prefix_exempt ["@", "::"]"#), "{why}");
    }

    #[test]
    fn every_layer_is_checked_and_named_and_the_built_in_ones_are_not() {
        let file = lay("/s/snippets.toml", "schema = 1\ntrigger_prefix = '$'\n[[snippet]]\ntrigger = '$ok'\ntext = 'a'\n[[snippet]]\ntrigger = 'bad'\ntext = 'b'\n");
        let dropin = lay("/s/snippets.d/01-bot.toml", "schema = 1\n[[snippet]]\ntrigger = ';;also'\ntext = 'c'\n");
        let m = merge(Kind::Snippets, &[Layer::builtin(Kind::Snippets), file.clone(), dropin]).unwrap();
        let p: Vec<String> = problems(&m).iter().map(|p| p.to_string()).collect();
        assert_eq!(p.len(), 2, "{p:?}");
        assert!(p[0].starts_with("/s/snippets.toml: snippet trigger \"bad\"") && p[0].ends_with("(set in /s/snippets.toml)"), "{p:?}");
        assert!(p[1].starts_with("/s/snippets.d/01-bot.toml: snippet trigger \";;also\""), "{p:?}");
        // A host overlay's own prefix wins over the file's, as any later layer does.
        let host = lay("/s/hosts/box.toml", "trigger_prefix = '%'\n");
        let m = merge(Kind::Snippets, &[file, host]).unwrap();
        let p: Vec<String> = problems(&m).iter().map(|p| p.to_string()).collect();
        assert_eq!(p.len(), 2, "both triggers lack %: {p:?}");
        assert!(p[0].ends_with("(set in /s/hosts/box.toml)"), "{p:?}");
        // An exemption in a later layer (a drop-in) applies to every layer's triggers.
        let layered = lay("/s/snippets.toml", "schema = 1\ntrigger_prefix = '$'\n[[snippet]]\ntrigger = 'it@'\ntext = 'a'\n[[snippet]]\ntrigger = 'bad'\ntext = 'b'\n");
        let ex = lay("/s/snippets.d/02-ex.toml", "schema = 1\ntrigger_prefix_exempt = ['@']\n");
        let m = merge(Kind::Snippets, &[layered.clone(), ex]).unwrap();
        let p: Vec<String> = problems(&m).iter().map(|p| p.to_string()).collect();
        assert_eq!(p.len(), 1, "it@ is exempt, bad is not: {p:?}");
        assert!(p[0].contains("\"bad\""), "{p:?}");
        let m = merge(Kind::Snippets, &[layered, lay("/s/snippets.d/02-ex.toml", "schema = 1\ntrigger_prefix_exempt = '@'\n")]).unwrap();
        let p: Vec<String> = problems(&m).iter().map(|p| p.to_string()).collect();
        assert!(p.len() == 1 && p[0].starts_with("/s/snippets.d/02-ex.toml: trigger_prefix_exempt must be a list"), "a bad value is named with its file: {p:?}");
        // Unset: no rule.
        let m = merge(Kind::Snippets, &[lay("/s/snippets.toml", "schema = 1\n[[snippet]]\ntrigger = 'x'\ntext = 'y'\n")]).unwrap();
        assert!(problems(&m).is_empty());
    }
}
