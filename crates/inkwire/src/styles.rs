//! Inkwire for Windows' polish styles (2026-11-29): `polish.toml` as the fleet ships it into the
//! state folder (the Mac's own file, no second copy), the picked style and model in
//! `polish-selection.json` (the Mac's `gpt-polish.json` shape: `{"template", "model"}`, `raw` for
//! Raw), what the pill shows, and the polish itself on this PC's ChatGPT sign-in (dictation-core's
//! `ChatGpt::polish_any`, the Mac's request, fallback and backstop). Platform-free, so tested on
//! the Mac; the resident (resident.rs) drives it.

use crate::config::Config;
use dictation_core::polish::{Model, Selection, Settings};
use dictation_core::polish_styles::{self as ps, Lang, Styles};
use dictation_win::pill_draw::MenuItem;
use std::sync::{Arc, Mutex};

static KEPT: Mutex<dictation_core::kept::Kept<Option<Settings>>> = Mutex::new(dictation_core::kept::Kept::new());

/// The polish styles as they are now: the built-in ones with the PC's polish.toml over them (the
/// fleet's copy of the Mac's file), merged again when config.toml or the file changes. A broken
/// edit keeps the last good styles and is logged once with its file:line:column; None only when
/// nothing good was ever loaded (then every dictation is delivered raw).
pub fn settings(cfg: &Config) -> Arc<Option<Settings>> {
    let r = cfg.resolved(dictation_core::layers::Kind::Polish);
    let (v, e) = dictation_core::layers::kept_load(&KEPT, &r, &cfg.settings_dir, &|l| crate::logf!("[polish] {l}"), || {
        dictation_core::layers::polish(&r).map(|o| {
            o.map(|(s, m)| {
                for w in &m.warnings {
                    crate::logf!("[polish] {w}");
                }
                crate::logf!("[polish] loaded {} styles, {} models from {}", s.templates.len(), s.models.len(), m.sources.join(" + "));
                s
            })
        })
    });
    if let Some(p) = e {
        crate::logf!("[polish] {p}; {}", if v.as_ref().is_some_and(|x| x.is_some()) { "keeping the last good styles" } else { "dictations are delivered raw" });
    }
    v.unwrap_or_else(|| Arc::new(None))
}

fn saved(cfg: &Config) -> Option<Selection> {
    std::fs::read(cfg.polish_selection_path()).ok().and_then(|d| serde_json::from_slice(&d).ok())
}

/// The styles with the saved one current, and the model a polished stop uses; None without a
/// usable polish.toml (then every dictation is delivered raw).
pub fn current(cfg: &Config) -> Option<(Arc<Option<Settings>>, Styles, Model)> {
    let all = settings(cfg);
    let s = all.as_ref().as_ref()?;
    let sel = saved(cfg);
    let styles = s.styles(sel.as_ref().map(|x| x.template.as_str()), Lang::En);
    let m = sel.as_ref().and_then(|x| s.model(&x.model)).or_else(|| s.model(&s.default_model))?.clone();
    Some((all.clone(), styles, m))
}

/// Saves `id` (a template id or `raw`) as the current style, keeping the model.
pub fn save(cfg: &Config, id: &str) {
    let model = current(cfg).map(|(_, _, m)| m.id).unwrap_or_default();
    let p = cfg.polish_selection_path();
    let tmp = p.with_extension("json.tmp");
    let body = serde_json::to_vec(&Selection { template: id.to_string(), model }).unwrap_or_default();
    if std::fs::write(&tmp, body).and_then(|_| std::fs::rename(&tmp, &p)).is_err() {
        crate::logf!("[polish] could not save the polish style to {}", p.display());
    }
}

/// What the recording pill shows under its level bars: the chips (label, lit), the stop line
/// for `stop_key` ("Copilot / Right Ctrl ×2 → Prompt (terra fast)"), the quick keys.
pub fn recording_lines(cfg: &Config, stop_key: &str) -> (Vec<(String, bool)>, String, String) {
    let hint = ps::keys_hint("Alt+", false, Lang::En);
    match current(cfg) {
        Some((_, st, m)) => {
            let cur = st.current().id.clone();
            let chips = st.list().iter().map(|s| (s.label(), s.id == cur)).collect();
            (chips, ps::stop_line(&st, stop_key, None, Some(&m.label)), hint)
        }
        None => (vec![], format!("{stop_key} → Raw (no polish.toml on this PC)"), String::new()),
    }
}

/// The idle pill's style name.
pub fn current_name(cfg: &Config) -> String {
    current(cfg).map(|(_, st, _)| st.current().name.clone()).unwrap_or_else(|| "Raw".into())
}

/// The menu's command ids: "Rename…", and each style's (the base plus its place in the list).
pub const MENU_RENAME: u32 = 90;
/// "Settings folder…": the folder picker (folder_pick.rs).
pub const MENU_SETTINGS_FOLDER: u32 = 91;
/// "Key terms…": the key-term panel (item 571; dictation-win keyterm_panel.rs), the keyboard path to
/// what a click on the pill's free area opens, and the only one while the pill rests in the
/// notification area.
pub const MENU_KEYTERMS: u32 = 92;
pub const MENU_KEYTERMS_LABEL: &str = "Key terms…";
/// "Speech on this computer…": the local speech engine's window in a process of its own (feature `local-asr`).
#[cfg(feature = "local-asr")]
pub const MENU_ENGINE: u32 = 93;
pub const MENU_STYLE: u32 = 100;

/// The pill's menu (a click on the style, a right click anywhere): the styles under a header
/// that names the app, "Rename…" (the keyboard and accessibility path to the rename field),
/// and what picks a style now. `idle_key(d)`: whether Ctrl+Alt+`d` picks style `d` now.
pub fn menu(cfg: &Config, name: &str, idle_key: impl Fn(u8) -> bool, now: &str) -> Vec<MenuItem> {
    let mut items = Vec::new();
    match current(cfg) {
        Some((_, st, _)) => {
            items.push(MenuItem::Header(format!("{name} · {}", ps::GROUP)));
            for (i, s) in st.list().iter().enumerate() {
                let label = if s.is_raw() { format!("{} (no polish)", s.name) } else { s.name.clone() };
                // The menu opens at idle: the key beside a style is Ctrl+Alt+digit, and only while held.
                let label = match s.digit {
                    Some(d) if idle_key(d) => format!("{label}\tCtrl+Alt+{d}"),
                    _ => label,
                };
                items.push(MenuItem::Command { id: MENU_STYLE + i as u32, label, checked: i == st.index() });
            }
        }
        None => items.push(MenuItem::Header(format!("{name} · no polish.toml on this PC: dictations are delivered as spoken"))),
    }
    items.push(MenuItem::Separator);
    items.push(MenuItem::Command { id: MENU_RENAME, label: dictation_core::display_name::RENAME_MENU.into(), checked: false });
    items.push(MenuItem::Command { id: MENU_SETTINGS_FOLDER, label: dictation_core::folders::MENU.into(), checked: false });
    items.push(MenuItem::Command { id: MENU_KEYTERMS, label: MENU_KEYTERMS_LABEL.into(), checked: false });
    #[cfg(feature = "local-asr")]
    items.push(MenuItem::Command { id: MENU_ENGINE, label: dictation_core::local_asr::screen::MENU.into(), checked: false });
    if !now.is_empty() {
        items.push(MenuItem::Separator);
        items.push(MenuItem::Header(now.to_string()));
    }
    items
}

/// The polished text for `template` on this PC's sign-in, or why not (the caller delivers the
/// transcript as it is). Blocking: a worker thread's.
/// The model is each style's newest of its family in the account's model list (the cache
/// `polish_models_path`, refreshed at most daily on a thread of its own after the polish), the
/// configured name when there is no list; it comes back as "terra-fast/gpt-6.1-terra" (no space:
/// validate-live.ps1 reads the log line's "with (\S+) in").
pub fn polish(cfg: &Config, text: &str, template: &str) -> Result<(String, String), String> {
    let (all, _, m) = current(cfg).ok_or("no polish.toml")?;
    let s = all.as_ref().as_ref().ok_or("no polish.toml")?;
    let t = s.template(template).ok_or_else(|| format!("no style {template} in polish.toml"))?;
    let models = cfg.polish_models_path();
    let (r, used) = crate::with_chatgpt(cfg, |g| g.polish_any(&cfg.polish_url(), text, s, t, &m, &[], &g.model_picker(&models)));
    refresh_models_later(cfg);
    r.map(|out| (out, format!("{}/{}", used.id, used.model))).map_err(|e| e.message)
}

static REFRESHING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Fetches the account's model list when one is due (at most daily, a failure retried hourly),
/// on a thread of its own and one at a time, so a dictation never waits for it.
pub fn refresh_models_later(cfg: &Config) {
    use std::sync::atomic::Ordering;
    if REFRESHING.swap(true, Ordering::SeqCst) {
        return;
    }
    let cfg = cfg.clone();
    let spawned = std::thread::Builder::new().name("polish-models".into()).spawn(move || {
        refresh_models(&cfg, false);
        REFRESHING.store(false, Ordering::SeqCst);
    });
    if spawned.is_err() {
        REFRESHING.store(false, Ordering::SeqCst);
    }
}

/// The same, here and now (the `polish models` command).
pub fn refresh_models(cfg: &Config, force: bool) {
    if let Some(line) = crate::with_chatgpt(cfg, |g| g.refresh_model_list(&cfg.polish_models_url(), &cfg.polish_models_path(), force)) {
        crate::log::line(&line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(dir: &std::path::Path) -> Config {
        let mut c = Config::load_from(dir.to_path_buf()).unwrap();
        c.state_dir = dir.to_path_buf();
        c.settings_dir = dir.to_path_buf();
        c
    }

    #[test]
    fn styles_from_the_shipped_file_and_the_saved_pick() {
        let d = std::env::temp_dir().join(format!("inkwire-styles-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        // No polish.toml: the built-in polish styles (the example compiled in), never raw text.
        let c = cfg(&d);
        assert_eq!(current(&c).expect("built-in styles").1.list()[0].id, "structured");
        // The built-in styles off and no file: every dictation is delivered as spoken.
        std::fs::write(d.join("config.toml"), "[builtin]\npolish = false\n").unwrap();
        let c = cfg(&d);
        assert!(current(&c).is_none());
        let (chips, stop, _) = recording_lines(&c, "Copilot");
        assert!(chips.is_empty() && stop.contains("Raw"));
        let m = menu(&c, "语音助手", |_| false, "");
        assert_eq!(m, vec![MenuItem::Header("语音助手 · no polish.toml on this PC: dictations are delivered as spoken".into()), MenuItem::Separator, MenuItem::Command { id: MENU_RENAME, label: "Rename…".into(), checked: false }, MenuItem::Command { id: MENU_SETTINGS_FOLDER, label: "Settings folder…".into(), checked: false }, MenuItem::Command { id: MENU_KEYTERMS, label: "Key terms…".into(), checked: false }]);
        std::fs::write(c.polish_path(), "schema = 1\ndefault_template = \"email\"\n[[template]]\nid = \"clean\"\nname = \"Clean\"\nprompt = \"Task: minimal cleanup of the words.\"\n[[template]]\nid = \"email\"\nname = \"Email\"\nprompt = \"Task: an email body from the words.\"\n[[model]]\nid = \"tf\"\nmodel = \"x\"\nlabel = \"terra fast\"\n").unwrap();
        let (chips, stop, hint) = recording_lines(&c, "Copilot");
        assert_eq!(chips, vec![("1 Clean".to_string(), false), ("2 Email".to_string(), true), ("0 Raw".to_string(), false)]);
        assert_eq!(stop, "Copilot → Email (terra fast)");
        assert!(hint.starts_with("Alt+1–9"));
        save(&c, "raw");
        assert_eq!(current_name(&c), "Raw");
        assert_eq!(recording_lines(&c, "Copilot").1, "Copilot → Raw");
        save(&c, "clean");
        assert_eq!(current(&c).unwrap().1.polished_template(), Some("clean"));
        let m = menu(&c, dictation_core::brand::DISPLAY_NAME, |d| d == 1, "Now: click");
        assert_eq!(m[0], MenuItem::Header(format!("{} · Polish styles", dictation_core::brand::DISPLAY_NAME)));
        assert_eq!(m[1], MenuItem::Command { id: MENU_STYLE, label: "Clean\tCtrl+Alt+1".into(), checked: true });
        assert_eq!(m[2], MenuItem::Command { id: MENU_STYLE + 1, label: "Email".into(), checked: false });
        assert_eq!(m[3], MenuItem::Command { id: MENU_STYLE + 2, label: "Raw (no polish)".into(), checked: false });
        assert_eq!(&m[4..], &[MenuItem::Separator, MenuItem::Command { id: MENU_RENAME, label: "Rename…".into(), checked: false }, MenuItem::Command { id: MENU_SETTINGS_FOLDER, label: "Settings folder…".into(), checked: false }, MenuItem::Command { id: MENU_KEYTERMS, label: "Key terms…".into(), checked: false }, MenuItem::Separator, MenuItem::Header("Now: click".into())]);
        let _ = std::fs::remove_dir_all(&d);
    }
}
