//! Environment variables: every variable of the app is named `DICTATION_X` (brand.toml [identity] env_prefix, the
//! neutral name that never changes, owner 2026-11-30), and every environment read in the binaries goes through
//! here, so a later change to how variables are read is made once.
//!
//! The earlier names (`VANSPEAK_X`, `INKWIRE_X`) were read as quiet aliases until 2026-12-22. No public release
//! documented them, so they are not read any more.
//!
//! The same rule in TypeScript (`inkwire/tool/lib/env.ts`).

// SSoT-OK: this module is the one resolver every environment read in the binaries goes through.
use std::ffi::{OsStr, OsString};

/// The prefix of every variable the app reads.
pub const PREFIX: &str = crate::brand::identity::ENV_PREFIX;

/// `std::env::var_os`.
pub fn var_os<K: AsRef<OsStr>>(name: K) -> Option<OsString> {
    std::env::var_os(name)
}

/// `std::env::var` (NotPresent when the variable is not set, NotUnicode when it is not UTF-8).
pub fn var<K: AsRef<OsStr>>(name: K) -> Result<String, std::env::VarError> {
    std::env::var(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prefix_is_the_neutral_one() {
        assert_eq!(PREFIX, "DICTATION_");
    }

    #[test]
    fn an_earlier_eras_name_is_not_read() {
        // Names no other test uses, so setting them cannot race another test's read.
        let old = ["VANSPEAK_CORE_ENV_TEST", "INKWIRE_CORE_ENV_TEST"];
        for o in old {
            std::env::set_var(o, "old");
        }
        assert_eq!(var("DICTATION_CORE_ENV_TEST"), Err(std::env::VarError::NotPresent));
        std::env::set_var("DICTATION_CORE_ENV_TEST", "new");
        assert_eq!(var_os("DICTATION_CORE_ENV_TEST"), Some("new".into()));
        for o in old {
            std::env::remove_var(o);
        }
        std::env::remove_var("DICTATION_CORE_ENV_TEST");
    }
}
