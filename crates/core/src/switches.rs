//! The switch files (`gpt-dictate`, `voice-send`, `snippets-sway`, `snippets-mac` in the settings
//! folder) and their environment overrides, read the Swift bridge's way (readGPTDictateMode,
//! readVoiceSendMode, readSnippetMode): the environment variable wins, else the file's first
//! word, lower-cased; an unrecognised word is `off`, a missing file the mode's own default. The
//! answer carries where it came from, for the log. Moved from the Mac shell (2026-12-08) so the
//! speech endpoint follows the same `gpt-dictate` switch on Linux.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Off,
    Shadow,
    Live,
}

impl Mode {
    pub fn word(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::Shadow => "shadow",
            Mode::Live => "live",
        }
    }
}

pub struct Switch {
    pub file: &'static str,
    pub env: &'static str,
    /// The words this switch takes (gpt-dictate has no shadow).
    pub words: &'static [Mode],
    pub absent: Mode,
}

pub const GPT_DICTATE: Switch = Switch { file: "gpt-dictate", env: "DICTATION_GPT_DICTATE", words: &[Mode::Off, Mode::Live], absent: Mode::Off };
pub const VOICE_SEND: Switch = Switch { file: "voice-send", env: "DICTATION_VOICE_SEND", words: &[Mode::Off, Mode::Shadow, Mode::Live], absent: Mode::Shadow };
pub const SNIPPETS_SWAY: Switch = Switch { file: "snippets-sway", env: "DICTATION_SNIPPETS_SWAY", words: &[Mode::Off, Mode::Shadow, Mode::Live], absent: Mode::Off };
pub const SNIPPETS_MAC: Switch = Switch { file: "snippets-mac", env: "DICTATION_SNIPPETS_MAC", words: &[Mode::Off, Mode::Shadow, Mode::Live], absent: Mode::Off };
pub const ALL: [&Switch; 4] = [&SNIPPETS_SWAY, &SNIPPETS_MAC, &VOICE_SEND, &GPT_DICTATE];

impl Switch {
    /// The switch's file in the settings folder `dir`.
    pub fn path_in(&self, dir: &Path) -> PathBuf {
        dir.join(self.file)
    }

    fn parse(&self, word: &str) -> Option<Mode> {
        self.words.iter().copied().find(|m| m.word() == word)
    }

    /// The mode, and where it came from, with the settings folder `dir`.
    pub fn read_in(&self, dir: &Path) -> (Mode, String) {
        if let Ok(raw) = crate::env::var(self.env) {
            let word = raw.trim().to_lowercase();
            return match self.parse(&word) {
                Some(m) => (m, format!("env {}", self.env)),
                None => (Mode::Off, format!("env {}={word} (unrecognised -> off)", self.env)),
            };
        }
        let path = self.path_in(dir).display().to_string();
        let Ok(data) = std::fs::read(&path) else { return (self.absent, format!("default (no {path})")) };
        let text = String::from_utf8_lossy(&data);
        let word = text.split_whitespace().next().unwrap_or("").to_lowercase();
        match self.parse(&word) {
            Some(m) => (m, format!("file {path}")),
            None => (Mode::Off, format!("file {path} holds '{}' (unrecognised -> off)", word.chars().take(16).collect::<String>())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_word_an_unknown_word_and_a_missing_file() {
        let d = std::env::temp_dir().join(format!("switches-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        // A file name no other test reads, and an env name no process sets.
        let s = Switch { file: "test-switch", env: "DICTATION_TEST_SWITCH_NEVER_SET", words: &[Mode::Off, Mode::Live], absent: Mode::Off };
        assert_eq!(s.read_in(&d).0, Mode::Off, "missing: the default");
        std::fs::write(d.join("test-switch"), "LIVE\n# a note").unwrap();
        assert_eq!(s.read_in(&d).0, Mode::Live, "the first word, lower-cased");
        std::fs::write(d.join("test-switch"), "shadow").unwrap();
        let (m, src) = s.read_in(&d);
        assert_eq!(m, Mode::Off, "a word this switch does not take is off");
        assert!(src.contains("unrecognised"), "{src}");
        let _ = std::fs::remove_dir_all(d);
    }
}
