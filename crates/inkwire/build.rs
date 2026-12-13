//! dictation.exe's application manifest, linked in as its RT_MANIFEST resource (2026-12-03). It opts the process into
//! Windows' segment heap (`heapType`, Windows 10 2004 and later; older Windows ignores the element): measured on a
//! Windows 11 PC with the allocator paths of a dictation, private bytes at rest 2.72-2.98 → 2.14 MB (medians), flat
//! across rounds where the default heap kept growing, for about 40 KB more at start. Nothing else is in the manifest: no
//! supportedOS, DPI or common-controls entries, so every other behaviour stays as it was without one.
//!
//! A second manifest resource (`keyterm-panel.manifest`, id 101, which the loader never applies by itself) names
//! ComCtl32 version 6: only the key-term panel's single-use helper (dictation-win `keyterm_panel.rs`, item 571) makes an
//! activation context from it, so the resident keeps the classic controls and never loads ComCtl32 at all.
//!
//! The resource file is written here, not by rc.exe or llvm-rc: rust-lld has no libxml2, so /MANIFEST:EMBED would
//! need Microsoft's mt.exe, and a `.res` handed to the linker needs neither (lld-link converts it itself). Its bytes
//! equal llvm-rc's for `1 24 "dictation.exe.manifest"` (compared on 2026-12-03). Other targets (the Linux binary, the
//! host build the conformance gate runs) get nothing.
use std::path::PathBuf;

/// One resource entry of a 32-bit .res file: the header (type and name as ordinals) and the data, padded to 4 bytes.
fn entry(out: &mut Vec<u8>, ty: u16, name: u16, flags: u16, lang: u16, data: &[u8]) {
    let le32 = |o: &mut Vec<u8>, v: u32| o.extend_from_slice(&v.to_le_bytes());
    let le16 = |o: &mut Vec<u8>, v: u16| o.extend_from_slice(&v.to_le_bytes());
    le32(out, data.len() as u32); // DataSize
    le32(out, 0x20); // HeaderSize
    le16(out, 0xffff);
    le16(out, ty);
    le16(out, 0xffff);
    le16(out, name);
    le32(out, 0); // DataVersion
    le16(out, flags); // MemoryFlags
    le16(out, lang); // LanguageId
    le32(out, 0); // Version
    le32(out, 0); // Characteristics
    out.extend_from_slice(data);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=dictation.exe.manifest");
    println!("cargo:rerun-if-changed=keyterm-panel.manifest");
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if os != "windows" || env != "msvc" {
        return;
    }
    let manifest = std::fs::read("dictation.exe.manifest").expect("crates/inkwire/dictation.exe.manifest");
    let mut res = Vec::new();
    entry(&mut res, 0, 0, 0, 0, &[]); // the empty entry every .res file starts with
    // RT_MANIFEST (24), CREATEPROCESS_MANIFEST_RESOURCE_ID (1), MOVEABLE | PURE, en-US: what rc.exe writes.
    entry(&mut res, 24, 1, 0x30, 0x0409, &manifest);
    // The key-term panel's ComCtl32 6 manifest, id 101 (dictation-win keyterm_panel::KEYTERM_PANEL_MANIFEST_ID).
    let panel = std::fs::read("keyterm-panel.manifest").expect("crates/inkwire/keyterm-panel.manifest");
    entry(&mut res, 24, 101, 0x30, 0x0409, &panel);
    let path = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("dictation-manifest.res");
    std::fs::write(&path, &res).unwrap();
    println!("cargo:rustc-link-arg-bin=dictation={}", path.display());
}
