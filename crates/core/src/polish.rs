//! The polish step's platform-free half (PolishEngine.swift; in dictation-core since 2026-11-29, so
//! Windows polishes from the same rules): `polish.toml` (shared rules,
//! templates, models) parsed with every problem reported, the pill's saved selection, the user
//! message (keyterms, then the transcript), the streamed answer read from its server-sent
//! events, the backstop that refuses an answer that looks wrong, and the Polish view's JSON
//! channel (export, check, write: one canonical render, refused when stale or when it would not
//! decode back). FAIL-OPEN lives in the caller: any failure delivers the raw transcript.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Template {
    pub id: String,
    pub name: String,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Model {
    pub id: String,
    pub model: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub shared: String,
    pub default_template: String,
    pub default_model: String,
    pub timeout_s: f64,
    pub templates: Vec<Template>,
    pub models: Vec<Model>,
}

impl Settings {
    pub fn template(&self, id: &str) -> Option<&Template> {
        self.templates.iter().find(|t| t.id == id)
    }
    pub fn model(&self, id: &str) -> Option<&Model> {
        self.models.iter().find(|m| m.id == id)
    }
    /// The polish styles: these templates in file order, then Raw; `selected` is the saved
    /// template id (or `raw`), else the file's default.
    pub fn styles(&self, selected: Option<&str>, lang: crate::polish_styles::Lang) -> crate::polish_styles::Styles {
        crate::polish_styles::Styles::new(self.templates.iter().map(|t| (t.id.as_str(), t.name.as_str(), t.note.as_deref())), selected, Some(&self.default_template), lang)
    }
    /// The shared rules, then the template's own.
    pub fn instructions(&self, t: &Template) -> String {
        if self.shared.is_empty() { t.prompt.clone() } else { format!("{}\n\n{}", self.shared.trim(), t.prompt) }
    }
}

#[derive(Deserialize)]
struct Raw {
    schema: i64,
    shared: Option<String>,
    default_template: Option<String>,
    default_model: Option<String>,
    timeout_s: Option<f64>,
    template: Option<Vec<Template>>,
    model: Option<Vec<Model>>,
}

fn id_ok(id: &str) -> bool {
    let mut c = id.chars();
    matches!(c.next(), Some('a'..='z')) && id.len() <= 32 && c.all(|x| x.is_ascii_lowercase() || x.is_ascii_digit() || x == '-')
}

/// The file's settings, or every problem found.
pub fn parse(text: &str) -> Result<Settings, Vec<String>> {
    let raw: Raw = toml::from_str(text).map_err(|e| vec![format!("not valid polish.toml: {}", e.to_string().trim())])?;
    let mut p = Vec::new();
    if raw.schema != 1 {
        p.push(format!("schema must be 1 (found {})", raw.schema));
    }
    let (templates, models) = (raw.template.unwrap_or_default(), raw.model.unwrap_or_default());
    if templates.is_empty() {
        p.push("no [[template]]".into());
    }
    if models.is_empty() {
        p.push("no [[model]]".into());
    }
    let mut seen = std::collections::HashSet::new();
    for (k, t) in templates.iter().enumerate() {
        if !id_ok(&t.id) {
            p.push(format!("template {}: id '{}' must be lowercase letters, digits and dashes", k + 1, t.id));
        }
        if t.id == crate::polish_styles::RAW_ID {
            p.push(format!("template {}: id 'raw' is reserved for the Raw polish style (no polish)", k + 1));
        }
        if !seen.insert(format!("t:{}", t.id)) {
            p.push(format!("template {}: id '{}' is used twice", k + 1, t.id));
        }
        if t.name.trim().is_empty() {
            p.push(format!("template '{}': empty name", t.id));
        }
        if t.prompt.trim().chars().count() < 20 {
            p.push(format!("template '{}': prompt is empty or too short", t.id));
        }
    }
    for (k, m) in models.iter().enumerate() {
        if !id_ok(&m.id) {
            p.push(format!("model {}: id '{}' must be lowercase letters, digits and dashes", k + 1, m.id));
        }
        if m.model.trim().is_empty() {
            p.push(format!("model '{}': empty model name", m.id));
        }
        if !seen.insert(format!("m:{}", m.id)) {
            p.push(format!("model {}: id '{}' is used twice", k + 1, m.id));
        }
        if let Some(e) = &m.effort {
            if !["none", "minimal", "low", "medium", "high"].contains(&e.as_str()) {
                p.push(format!("model '{}': effort '{e}' is not none|minimal|low|medium|high", m.id));
            }
        }
        if let Some(t) = &m.service_tier {
            if !["priority", "default", "flex"].contains(&t.as_str()) {
                p.push(format!("model '{}': service_tier '{t}' is not priority|default|flex", m.id));
            }
        }
    }
    let dt = raw.default_template.or_else(|| templates.first().map(|t| t.id.clone())).unwrap_or_default();
    let dm = raw.default_model.or_else(|| models.first().map(|m| m.id.clone())).unwrap_or_default();
    if !templates.is_empty() && !templates.iter().any(|t| t.id == dt) {
        p.push(format!("default_template '{dt}' is not a [[template]] id"));
    }
    if !models.is_empty() && !models.iter().any(|m| m.id == dm) {
        p.push(format!("default_model '{dm}' is not a [[model]] id"));
    }
    let timeout = raw.timeout_s.unwrap_or(8.0);
    if !(1.0..=60.0).contains(&timeout) {
        p.push(format!("timeout_s must be 1-60 (found {})", number(timeout)));
    }
    if !p.is_empty() {
        return Err(p);
    }
    Ok(Settings { shared: raw.shared.unwrap_or_default(), default_template: dt, default_model: dm, timeout_s: timeout, templates, models })
}

pub fn load(path: &std::path::Path) -> Result<Settings, Vec<String>> {
    let text = std::fs::read_to_string(path).map_err(|_| vec![format!("cannot read {}", path.display())])?;
    parse(&text)
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Selection {
    pub template: String,
    pub model: String,
}

/// The selection resolved against the file: the saved choice where it still exists, else the
/// file's defaults.
pub fn choice<'a>(s: &'a Settings, saved: Option<&Selection>) -> Option<(&'a Template, &'a Model)> {
    let t = saved.and_then(|x| s.template(&x.template)).or_else(|| s.template(&s.default_template))?;
    let m = saved.and_then(|x| s.model(&x.model)).or_else(|| s.model(&s.default_model))?;
    Some((t, m))
}

/// Longer than this is delivered raw.
pub const MAX_CHARS: usize = 20_000;

/// The user message: the keyterms, then the transcript.
pub fn input(text: &str, keyterms: &[String]) -> String {
    format!(
        "Keyterms (names, email addresses and terms this speaker uses, spelled as they want them. When a word or phrase in the transcript sounds like one and the context fits, write it exactly as listed; a spoken address such as \"name dot x at domain dot com\" is written as the address. Never insert a keyterm that was not said):\n{}\n\n<transcript>\n{text}\n</transcript>",
        if keyterms.is_empty() { "(none)".to_string() } else { keyterms.join("\n") }
    )
}

/// The request body (the Codex desktop app's own clean-up request).
pub fn request_body(model: &Model, instructions: &str, user: &str) -> Value {
    let mut b = serde_json::json!({
        "model": model.model, "instructions": instructions,
        "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": user}]}],
        "tools": [], "tool_choice": "none", "parallel_tool_calls": false, "store": false, "stream": true, "include": [],
    });
    if let Some(e) = &model.effort {
        b["reasoning"] = serde_json::json!({"effort": e});
    }
    if let Some(t) = &model.service_tier {
        b["service_tier"] = t.clone().into();
    }
    b
}

/// The final text from the streamed events: response.output_text.done, else
/// response.completed's output, else the joined deltas.
pub fn text_from_sse(body: &[u8]) -> Option<String> {
    let (mut deltas, mut done, mut completed) = (String::new(), None::<String>, None::<String>);
    for line in String::from_utf8_lossy(body).split('\n') {
        let Some(payload) = line.strip_prefix("data:") else { continue };
        let Ok(j) = serde_json::from_str::<Value>(payload.trim()) else { continue };
        match j["type"].as_str() {
            Some("response.output_text.delta") => deltas.push_str(j["delta"].as_str().unwrap_or("")),
            Some("response.output_text.done") => {
                if let Some(t) = j["text"].as_str() {
                    done = Some(t.into());
                }
            }
            Some("response.completed") => {
                let texts: Vec<&str> = j["response"]["output"].as_array().into_iter().flatten().flat_map(|o| o["content"].as_array().into_iter().flatten()).filter_map(|c| c["text"].as_str()).collect();
                if !texts.is_empty() {
                    completed = Some(texts.concat());
                }
            }
            _ => {}
        }
    }
    let t = done.or(completed).unwrap_or(deltas).trim().to_string();
    (!t.is_empty()).then_some(t)
}

fn prefix(s: &str, n: usize) -> String {
    s.chars().take(n).collect::<String>().to_lowercase()
}

/// The raw transcript without the fillers it opens with (English and Chinese).
pub fn dropping_leading_fillers(s: &str) -> &str {
    const WORDS: [&str; 16] = ["um", "umm", "uh", "uhm", "erm", "er", "ah", "hmm", "mm", "so", "okay", "ok", "well", "like", "yeah", "alright"];
    const CJK: [&str; 5] = ["那个", "就是", "嗯", "呃", "啊"];
    let mut rest = s;
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_whitespace() || is_punctuation(c));
        if let Some(f) = CJK.iter().find(|f| rest.starts_with(**f)) {
            rest = &rest[f.len()..];
            continue;
        }
        let wlen = rest.char_indices().find(|(_, c)| !c.is_ascii_alphabetic()).map(|(i, _)| i).unwrap_or(rest.len());
        let word = &rest[..wlen];
        if word.is_empty() || !WORDS.contains(&word.to_lowercase().as_str()) {
            return rest;
        }
        let after = &rest[wlen..];
        if after.chars().next().is_some_and(|c| c.is_alphabetic() || c == '\'') {
            return rest;
        }
        rest = after;
    }
}

/// Swift's Character.isPunctuation: Unicode general category P*. FF01..FF0F covers the fullwidth comma (FF0C).
fn is_punctuation(c: char) -> bool {
    c.is_ascii_punctuation() && !"$+<=>^`|~".contains(c) || matches!(c, '\u{2010}'..='\u{2027}' | '\u{3001}'..='\u{3003}' | '\u{3008}'..='\u{3011}' | '\u{FF01}'..='\u{FF0F}' | '\u{FF1A}' | '\u{FF1B}' | '\u{FF1F}' | '\u{00A1}' | '\u{00BF}' | '\u{00AB}' | '\u{00BB}')
}

/// The backstop: why the polished text must not be delivered, or None.
pub fn looks_wrong(raw: &str, out: &str) -> Option<String> {
    let lead = prefix(out, 24);
    let raw_lead = prefix(dropping_leading_fillers(raw), 24);
    for opener in ["sure", "here is", "here's", "certainly", "of course", "好的", "当然", "以下是"] {
        if lead.starts_with(opener) && !raw_lead.starts_with(opener) {
            return Some(format!("it opens like a reply (\"{opener}\")"));
        }
    }
    if out.contains("<transcript>") || out.contains("</transcript>") {
        return Some("it repeats the transcript tags".into());
    }
    let (r, o) = (raw.chars().count(), out.chars().count());
    let ratio = o as f64 / r.max(1) as f64;
    if r >= 80 && ratio < 0.3 {
        return Some(format!("it is {:.0}% of the raw length (a summary?)", ratio * 100.0));
    }
    if r >= 40 && ratio > 1.8 {
        return Some(format!("it is {:.0}% of the raw length (added content?)", ratio * 100.0));
    }
    None
}

/// A refusal that means "this account cannot use that model": move on to the next.
pub fn model_refused(message: &str) -> bool {
    message.contains("model_not_found") || message.contains("is not supported when using Codex")
}

// ── TOML rendering (SnippetSource.swift tomlString, HotkeyEditorIO.q) ────────

pub fn escape_basic(s: &str, multiline: bool) -> String {
    let mut out = String::new();
    for u in s.chars() {
        match u {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str(if multiline { "\n" } else { "\\n" }),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 || c as u32 == 0x7F => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// tomlString: a literal where it can be one, else an escaped basic string.
pub fn toml_string(s: &str) -> String {
    let control = s.chars().any(|c| ((c as u32) < 0x20 && c != '\n' && c != '\t' && c != '\r') || c as u32 == 0x7F);
    let (cr, lf) = (s.contains('\r'), s.contains('\n'));
    if !lf && !cr {
        if !control && !s.contains('\'') {
            return format!("'{s}'");
        }
        return format!("\"{}\"", escape_basic(s, false));
    }
    if !control && !cr && !s.contains("'''") && !s.ends_with('\'') {
        return format!("'''\n{s}'''");
    }
    format!("\"\"\"\n{}\"\"\"", escape_basic(s, true))
}

/// HotkeyEditorIO.q: a basic string, or tomlString's form for text with a line break.
pub fn q(s: &str) -> String {
    if s.contains('\n') || s.contains('\r') { toml_string(s) } else { format!("\"{}\"", escape_basic(s, false)) }
}

/// Integral values without a fraction, others in their shortest form.
pub fn number(d: f64) -> String {
    if d == d.round() && d.abs() < 1e15 { format!("{}", d as i64) } else { format!("{d}") }
}

// ── The Polish view's channel ────────────────────────────────────────────────

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Document {
    pub schema: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect_digest: Option<String>,
    pub shared: String,
    pub default_template: String,
    pub default_model: String,
    pub timeout_s: f64,
    pub templates: Vec<Template>,
    pub models: Vec<Model>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct WriteResult {
    pub ok: bool,
    pub changed: bool,
    pub conflict: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    pub errors: Vec<String>,
}

pub fn sha256_hex(b: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

/// The comments at the top of the file, kept through every write.
pub fn preamble(text: &str) -> String {
    let mut lines = Vec::new();
    for line in text.split('\n') {
        let t = line.trim();
        if !(t.is_empty() || t.starts_with('#')) {
            break;
        }
        lines.push(line);
    }
    let head = lines.join("\n");
    let head = head.trim_end();
    if head.is_empty() { "# polish.toml -- see PolishEngine.swift\n".into() } else { format!("{head}\n") }
}

fn literal(t: &str) -> String {
    format!("'''\n{t}'''")
}

pub fn render(d: &Document, pre: &str) -> String {
    let mut s = format!("{pre}schema = 1\n");
    s += &format!("default_template = {}\ndefault_model = {}\n", q(&d.default_template), q(&d.default_model));
    s += &format!("timeout_s = {}\n", number(d.timeout_s));
    if !d.shared.is_empty() {
        s += &format!("\nshared = {}\n", literal(&d.shared));
    }
    for t in &d.templates {
        s += &format!("\n[[template]]\nid = {}\nname = {}\n", q(&t.id), q(&t.name));
        if let Some(n) = t.note.as_ref().filter(|n| !n.is_empty()) {
            s += &format!("note = {}\n", q(n));
        }
        s += &format!("prompt = {}\n", literal(&t.prompt));
    }
    for m in &d.models {
        s += &format!("\n[[model]]\nid = {}\nmodel = {}\nlabel = {}\n", q(&m.id), q(&m.model), q(&m.label));
        for (k, v) in [("effort", &m.effort), ("service_tier", &m.service_tier), ("note", &m.note)] {
            if let Some(v) = v.as_ref().filter(|v| !v.is_empty()) {
                s += &format!("{k} = {}\n", q(v));
            }
        }
    }
    s
}

fn nonempty(o: &Option<String>) -> Option<String> {
    o.clone().filter(|v| !v.is_empty())
}

/// The document with empty optionals dropped, as a write stores it.
pub fn canonical(d: &Document) -> Document {
    let mut c = d.clone();
    for t in &mut c.templates {
        t.note = nonempty(&t.note);
    }
    for m in &mut c.models {
        m.effort = nonempty(&m.effort);
        m.service_tier = nonempty(&m.service_tier);
        m.note = nonempty(&m.note);
    }
    c
}

pub fn problems(d: &Document) -> Vec<String> {
    let mut out = Vec::new();
    let texts = std::iter::once(("shared".to_string(), &d.shared)).chain(d.templates.iter().map(|t| (format!("template '{}' prompt", t.id), &t.prompt)));
    for (what, text) in texts {
        if text.contains("'''") {
            out.push(format!("{what} contains three single quotes in a row, which the file cannot hold"));
        }
        if text.chars().any(|c| (c as u32) < 0x20 && c != '\n' && c != '\t') {
            out.push(format!("{what} contains a control character"));
        }
    }
    if let Err(e) = parse(&render(&canonical(d), "")) {
        out.extend(e);
    }
    out
}

pub fn export(path: &std::path::Path) -> Result<Document, Vec<String>> {
    let data = std::fs::read(path).map_err(|_| vec![format!("{} not found", path.display())])?;
    let st = parse(&String::from_utf8_lossy(&data))?;
    Ok(Document { schema: 1, file: Some(path.display().to_string()), digest: Some(sha256_hex(&data)), expect_digest: None, shared: st.shared, default_template: st.default_template, default_model: st.default_model, timeout_s: st.timeout_s, templates: st.templates, models: st.models })
}

pub fn write(doc: &Document, path: &std::path::Path) -> WriteResult {
    let data = std::fs::read(path).ok();
    let current = data.as_deref().map(sha256_hex);
    if doc.expect_digest != current {
        return WriteResult { ok: false, conflict: true, digest: current, errors: vec!["the file changed since the page loaded it (reload to see the change)".into()], ..Default::default() };
    }
    let d = canonical(doc);
    let p = problems(&d);
    if !p.is_empty() {
        return WriteResult { ok: false, digest: current, errors: p, ..Default::default() };
    }
    let rendered = render(&d, &preamble(&data.as_deref().map(String::from_utf8_lossy).unwrap_or_default()));
    match parse(&rendered) {
        Ok(b) if b.shared == d.shared && b.templates == d.templates && b.models == d.models && b.default_template == d.default_template && b.default_model == d.default_model => {}
        _ => return WriteResult { ok: false, digest: current, errors: vec!["the rendered file does not decode back to the document sent".into()], ..Default::default() },
    }
    if data.as_deref() == Some(rendered.as_bytes()) {
        return WriteResult { ok: true, changed: false, digest: current, ..Default::default() };
    }
    let tmp = path.with_extension("toml.tmp");
    if let Err(e) = std::fs::write(&tmp, &rendered).and_then(|_| std::fs::rename(&tmp, path)) {
        return WriteResult { ok: false, digest: current, errors: vec![format!("write failed: {e}")], ..Default::default() };
    }
    WriteResult { ok: true, changed: true, digest: Some(sha256_hex(rendered.as_bytes())), ..Default::default() }
}

#[cfg(test)]
mod tests {
    /// The fullwidth comma (U+FF0C) was also listed on its own, inside FF01..FF0F (cargo: unreachable pattern);
    /// dropping it changes no answer: the list as it was, checked against every char there is.
    #[test]
    fn is_punctuation_unchanged_without_the_redundant_fullwidth_comma() {
        #[allow(unreachable_patterns)]
        fn before(c: char) -> bool {
            c.is_ascii_punctuation() && !"$+<=>^`|~".contains(c) || matches!(c, '\u{2010}'..='\u{2027}' | '\u{3001}'..='\u{3003}' | '\u{3008}'..='\u{3011}' | '\u{FF01}'..='\u{FF0F}' | '\u{FF1A}' | '\u{FF1B}' | '\u{FF1F}' | '\u{FF0C}' | '\u{00A1}' | '\u{00BF}' | '\u{00AB}' | '\u{00BB}')
        }
        let differ: Vec<char> = (0..=char::MAX as u32).filter_map(char::from_u32).filter(|&c| is_punctuation(c) != before(c)).collect();
        assert!(differ.is_empty(), "answers changed for {differ:?}");
        assert!(is_punctuation('\u{FF0C}'), "the fullwidth comma is still punctuation");
        assert_eq!(dropping_leading_fillers("嗯，好的"), "好的", "and still skipped after a filler");
    }

    use super::*;

    #[test]
    fn backstop_and_fillers() {
        assert_eq!(dropping_leading_fillers("um, so here's the plan"), "here's the plan");
        assert!(looks_wrong("please fix the build", "Sure! Here is the fix").is_some());
        assert!(looks_wrong("sure, fix the build", "Sure, fix the build.").is_none());
        assert!(looks_wrong("x", "<transcript>x</transcript>").is_some());
    }

    #[test]
    fn raw_id_reserved_and_styles() {
        let t = |id: &str| format!("[[template]]\nid = \"{id}\"\nname = \"N\"\nprompt = \"a prompt long enough to pass\"\n");
        let m = "[[model]]\nid = \"m\"\nmodel = \"x\"\nlabel = \"m\"\n";
        let bad = parse(&format!("schema = 1\n{}{m}", t("raw"))).unwrap_err();
        assert!(bad.iter().any(|e| e.contains("reserved")), "{bad:?}");
        let ok = parse(&format!("schema = 1\n{}{}{m}", t("clean"), t("email"))).unwrap();
        let st = ok.styles(Some("email"), crate::polish_styles::Lang::En);
        assert_eq!(st.current().id, "email");
        assert_eq!(st.list().len(), 3);
        assert_eq!(ok.styles(None, crate::polish_styles::Lang::En).current().id, "clean");
    }

    #[test]
    fn sse() {
        let b = b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"he\"}\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"llo\"}\n";
        assert_eq!(text_from_sse(b).as_deref(), Some("hello"));
        let b = b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"x\"}\ndata: {\"type\":\"response.output_text.done\",\"text\":\" done \"}\n";
        assert_eq!(text_from_sse(b).as_deref(), Some("done"));
    }
}
