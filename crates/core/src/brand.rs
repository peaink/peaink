//! Generated from brand.toml at the repository root: do not edit; edit brand.toml (the maintainers regenerate this file).
//!
//! The product's names as compile-time constants: inlined where used, no allocation and no file read at run
//! time. [`identity`] never changes (folders, signing identifier, labels, D-Bus and environment names key on
//! it); the names at the top may. The macros give the same values as literals, for `concat!`, which accepts
//! literals only: `concat!(dictation_core::brand_display_name!(), " for Linux")`.

pub const DISPLAY_NAME: &str = "VanSpeak";
pub const SHORT_NAME: &str = "VanSpeak";
pub const SLUG: &str = "vanspeak";
pub const SUMMARY: &str = "Dictation for every app: speak, and the text is typed where you are writing";
pub const DOMAIN: &str = "vanjobber.com";
pub const COMPANY: &str = "1489258 B.C. LTD.";
pub const GITHUB_ORG: &str = "peaink";
pub const GITHUB_REPO: &str = "peaink";
pub const HOMEPAGE: &str = "https://github.com/peaink/peaink";
pub const TAG_PREFIX: &str = "v";

/// System identifiers: never change (brand.toml [identity]).
pub mod identity {
    pub const RDNS: &str = "com.vanjobber.dictation";
    pub const NAME: &str = "dictation";
    pub const ENV_PREFIX: &str = "DICTATION_";
    pub const DBUS_OBJECT: &str = "/com/vanjobber/dictation";
    pub const DBUS_INTERFACE: &str = "com.vanjobber.dictation1";
    pub const GNOME_UUID: &str = "dictation@vanjobber.com";
    pub const WINGET_ID: &str = "Vanjobber.Dictation";
    pub const VENDOR_RDNS: &str = "com.vanjobber";
}

/// Sentences fixed at build or install time, the names filled in (brand.toml [text]).
pub mod text {
    pub const MIC_USAGE: &str = "VanSpeak records a dictation while you double-tap Left Option, sends it to your ChatGPT account's dictation service, and types the text where you are working.";
    pub const DESKTOP_COMMENT: &str = "Double tap Alt to dictate into any app (VanSpeak for Linux)";
    pub const TASK_DESCRIPTION: &str = "VanSpeak for Windows";
    pub const AUTOMATION_USAGE: &str = "VanSpeak types your dictation through System Events when a remote screen cannot take typed text.";
}

/// brand.toml [brand] as a literal, for `concat!`.
#[macro_export]
macro_rules! brand_display_name {
    () => {
        "VanSpeak"
    };
}

/// brand.toml [brand] as a literal, for `concat!`.
#[macro_export]
macro_rules! brand_short_name {
    () => {
        "VanSpeak"
    };
}

/// brand.toml [identity] as a literal, for `concat!`.
#[macro_export]
macro_rules! identity_rdns {
    () => {
        "com.vanjobber.dictation"
    };
}

/// brand.toml [identity] as a literal, for `concat!`.
#[macro_export]
macro_rules! identity_name {
    () => {
        "dictation"
    };
}
