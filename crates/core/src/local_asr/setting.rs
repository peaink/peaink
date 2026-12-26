//! Writing the person's choice into `config.toml`'s `[engine]` table ([`super::choice`] reads it), only when they
//! press "Use for dictation" or "Stop using it" on the engine's screen, never by itself.
//!
//! The edit touches only the two lines it owns, `speech` and `local_model` inside `[engine]`: every other line, comment
//! and blank stays byte for byte. The result is parsed and must say exactly what was asked, or nothing is written (a
//! file that sets the table another way, such as a dotted `engine.speech` key or an inline table, is left for the
//! person to edit, with a sentence saying so). The write goes through a temporary file and a rename, so the dictation
//! never reads half a file.

use super::choice::TABLE;
use std::path::Path;

/// What to write: use the local engine with this model, or stop using it (the shell's own engine again).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Want<'a> {
    Use(&'a str),
    StopUsing,
}

fn is_header(line: &str) -> Option<String> {
    let t = line.trim();
    let t = t.split('#').next().unwrap_or("").trim();
    (t.starts_with('[') && t.ends_with(']') && !t.starts_with("[[")).then(|| t[1..t.len() - 1].trim().to_string())
}

fn key_of(line: &str) -> Option<&str> {
    let t = line.trim_start();
    if t.starts_with('#') {
        return None;
    }
    let (k, _) = t.split_once('=')?;
    Some(k.trim().trim_matches('"'))
}

/// The new text of `config.toml` for `want`, or why it cannot be changed safely.
pub fn edit(text: &str, want: Want) -> Result<String, String> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let header = lines.iter().position(|l| is_header(l).as_deref() == Some(TABLE));
    let mut out: Vec<String> = vec![];
    match header {
        Some(h) => {
            let end = lines[h + 1..].iter().position(|l| is_header(l).is_some() || l.trim_start().starts_with("[[")).map_or(lines.len(), |i| h + 1 + i);
            out.extend(lines[..=h].iter().map(|s| s.to_string()));
            if !out.last().is_some_and(|l| l.ends_with('\n')) {
                out.last_mut().unwrap().push('\n');
            }
            if let Want::Use(id) = want {
                out.push("speech = \"local\"\n".into());
                out.push(format!("local_model = \"{id}\"\n"));
            }
            out.extend(lines[h + 1..end].iter().filter(|l| !matches!(key_of(l), Some("speech" | "local_model"))).map(|s| s.to_string()));
            out.extend(lines[end..].iter().map(|s| s.to_string()));
            // A table left with no key at all goes, header and all, so "stop using" leaves the file as it was before.
            let has_key = out.iter().skip(h + 1).take_while(|l| is_header(l).is_none()).any(|l| key_of(l).is_some());
            if !has_key {
                out.remove(h);
                // The blank line that set it apart goes too when the table was the file's last.
                if h == out.len() && h > 0 && out[h - 1].trim().is_empty() {
                    out.remove(h - 1);
                }
            }
        }
        None => {
            out.extend(lines.iter().map(|s| s.to_string()));
            if let Want::Use(id) = want {
                if out.last().is_some_and(|l| !l.ends_with('\n')) {
                    out.last_mut().unwrap().push('\n');
                }
                if !out.is_empty() {
                    out.push("\n".into());
                }
                out.push(format!("[{TABLE}]\nspeech = \"local\"\nlocal_model = \"{id}\"\n"));
            }
        }
    }
    let new = out.concat();
    let parsed: toml::Table = new.parse().map_err(|e| format!("config.toml would not read after the change ({e}); edit it by hand"))?;
    let engine = parsed.get(TABLE).and_then(|v| v.as_table());
    let speech = engine.and_then(|t| t.get("speech")).and_then(|v| v.as_str());
    let model = engine.and_then(|t| t.get("local_model")).and_then(|v| v.as_str());
    let ok = match want {
        Want::Use(id) => speech == Some("local") && model == Some(id),
        Want::StopUsing => speech != Some("local"),
    };
    if !ok {
        return Err("config.toml sets the speech engine in a form this window cannot change safely; edit its [engine] table by hand".into());
    }
    Ok(new)
}

/// Reads `path` (a missing file is empty), edits it for `want` and writes it through a temporary file and a rename.
pub fn apply(path: &Path, want: Want) -> Result<(), String> {
    // A config.toml that is a link (into a clone of the person's settings, say) is written where it points, so the
    // link stays a link.
    let real = std::fs::canonicalize(path).ok().filter(|_| std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()));
    let path = real.as_deref().unwrap_or(path);
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("config.toml could not be read ({e})")),
    };
    let new = edit(&text, want)?;
    if new == text {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("the settings folder could not be made ({e})"))?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".engine.tmp");
    std::fs::write(&tmp, new).and_then(|_| std::fs::rename(&tmp, path)).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("config.toml could not be written ({e})")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choosing_adds_a_table_and_stopping_leaves_the_file_as_it_was() {
        let before = "# my settings\n[pill]\nplacement = \"tray\"\n";
        let used = edit(before, Want::Use("qwen3-asr-0.6b")).unwrap();
        assert_eq!(used, "# my settings\n[pill]\nplacement = \"tray\"\n\n[engine]\nspeech = \"local\"\nlocal_model = \"qwen3-asr-0.6b\"\n");
        let stopped = edit(&used, Want::StopUsing).unwrap();
        assert_eq!(stopped, before);
        assert_eq!(edit("", Want::Use("qwen3-asr-1.7b")).unwrap(), "[engine]\nspeech = \"local\"\nlocal_model = \"qwen3-asr-1.7b\"\n");
        assert_eq!(edit("", Want::StopUsing).unwrap(), "");
    }

    #[test]
    fn only_the_two_owned_lines_change_inside_an_existing_table() {
        let before = "[engine] # the speech engine\nlocal_idle_s = 60 # quicker\nspeech = \"chatgpt\"\n\n[pill]\nplacement = \"front\"\n";
        let used = edit(before, Want::Use("qwen3-asr-1.7b")).unwrap();
        assert_eq!(used, "[engine] # the speech engine\nspeech = \"local\"\nlocal_model = \"qwen3-asr-1.7b\"\nlocal_idle_s = 60 # quicker\n\n[pill]\nplacement = \"front\"\n");
        let switched = edit(&used, Want::Use("qwen3-asr-0.6b")).unwrap();
        assert!(switched.contains("local_model = \"qwen3-asr-0.6b\"\n") && !switched.contains("1.7b"));
        let stopped = edit(&switched, Want::StopUsing).unwrap();
        assert_eq!(stopped, "[engine] # the speech engine\nlocal_idle_s = 60 # quicker\n\n[pill]\nplacement = \"front\"\n", "the table keeps its other key");
    }

    #[test]
    fn a_form_it_cannot_change_safely_is_refused_untouched() {
        assert!(edit("engine.speech = \"chatgpt\"\n", Want::Use("qwen3-asr-0.6b")).unwrap_err().contains("edit it by hand"));
        assert!(edit("engine = { speech = \"local\" }\n", Want::StopUsing).unwrap_err().contains("by hand"));
    }

    #[test]
    fn apply_writes_through_a_rename_and_creates_a_missing_file() {
        let d = std::env::temp_dir().join(format!("dictation-setting-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let p = d.join("cfg/config.toml");
        apply(&p, Want::Use("qwen3-asr-0.6b")).unwrap();
        assert!(std::fs::read_to_string(&p).unwrap().contains("speech = \"local\""));
        apply(&p, Want::StopUsing).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "");
        assert!(!d.join("cfg/config.toml.engine.tmp").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_config_is_written_through_the_link() {
        let d = std::env::temp_dir().join(format!("dictation-setting-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("clone")).unwrap();
        std::fs::create_dir_all(d.join("cfg")).unwrap();
        std::fs::write(d.join("clone/config.toml"), "# shared\n").unwrap();
        std::os::unix::fs::symlink(d.join("clone/config.toml"), d.join("cfg/config.toml")).unwrap();
        apply(&d.join("cfg/config.toml"), Want::Use("qwen3-asr-0.6b")).unwrap();
        assert!(std::fs::symlink_metadata(d.join("cfg/config.toml")).unwrap().file_type().is_symlink(), "still a link");
        assert!(std::fs::read_to_string(d.join("clone/config.toml")).unwrap().starts_with("# shared\n"));
        assert!(std::fs::read_to_string(d.join("clone/config.toml")).unwrap().contains("speech = \"local\""));
    }
}
