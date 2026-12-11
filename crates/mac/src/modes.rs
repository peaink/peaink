//! The switch files in this Mac's settings folder: dictation-core's `switches` (the rules, shared with the
//! Linux speech endpoint since 2026-12-08), read in `config::get().config_dir`.

pub use dictation_core::switches::{Mode, Switch, ALL, GPT_DICTATE, SNIPPETS_MAC, SNIPPETS_SWAY, VOICE_SEND};

/// A switch read in this Mac's settings folder.
pub trait Here {
    fn read(&self) -> (Mode, String);
    fn path(&self) -> String;
}

impl Here for Switch {
    fn read(&self) -> (Mode, String) {
        self.read_in(&crate::config::get().config_dir)
    }
    fn path(&self) -> String {
        self.path_in(&crate::config::get().config_dir).display().to_string()
    }
}
