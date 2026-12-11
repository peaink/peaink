//! The Mac shell's build script: the Info.plist every Mac build embeds (its NSMicrophoneUsageDescription,
//! which macOS requires before it lets a bare binary record) goes into the binary's __TEXT,__info_plist
//! section, so a bare-binary install keeps the TCC identity it has; and the version is
//! compiled in for `--version`.
//!
//! The version is the Cargo package's (CARGO_PKG_VERSION: the workspace version the public release bumps),
//! falling back to inkwire/Info.plist's CFBundleShortVersionString only while the package still says 0.0.0
//! (the private release streams write the plist). The embedded plist is a copy with that version written
//! into both version keys, so the bare binary's plist and `--version` never disagree. The app bundle's own
//! Contents/Info.plist is written by inkwire/packaging/mac/bundle.sh, which checks it against `--version`.
fn plist_value(text: &str, key: &str) -> Option<String> {
    let rest = text.split(&format!("<key>{key}</key>")).nth(1)?;
    let start = rest.find("<string>")? + "<string>".len();
    let end = rest[start..].find("</string>")? + start;
    Some(rest[start..end].trim().to_string())
}

fn with_version(text: &str, version: &str) -> String {
    let mut out = text.to_string();
    for key in ["CFBundleShortVersionString", "CFBundleVersion"] {
        let Some(k) = out.find(&format!("<key>{key}</key>")) else { continue };
        let Some(s) = out[k..].find("<string>").map(|i| i + k + "<string>".len()) else { continue };
        let Some(e) = out[s..].find("</string>").map(|i| i + s) else { continue };
        out.replace_range(s..e, version);
    }
    out
}

fn main() {
    let plist = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Info.plist");
    println!("cargo::rerun-if-changed={}", plist.display());
    let text = std::fs::read_to_string(&plist).unwrap_or_default();
    let pkg = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();
    let version = if !pkg.is_empty() && pkg != "0.0.0" { pkg } else { plist_value(&text, "CFBundleShortVersionString").unwrap_or_default() };
    println!("cargo::rustc-env=DICTATION_MAC_VERSION={version}");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") && !text.is_empty() {
        let out = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join("Info.plist");
        std::fs::write(&out, with_version(&text, &version)).expect("write the embedded Info.plist");
        println!("cargo::rustc-link-arg-bins=-Wl,-sectcreate,__TEXT,__info_plist,{}", out.display());
    }
}
