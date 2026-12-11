//! The sign-in sealed with DPAPI (owner's decision 5.3, 2026-11-28): `CryptProtectData` in
//! user scope, so only this Windows user on this PC can open `chatgpt\auth.json.dpapi`.
//! Microsoft: "Typically, only a user with the same logon credential as the user who
//! encrypted the data can decrypt the data. In addition, the encryption and decryption usually
//! must be done on the same computer." (CryptProtectData). No prompt (UI forbidden), no key
//! of our own to keep. The core's `SealedFileStore` does the file layout and the one-time
//! migration of an older build's plain `auth.json`.

use dictation_core::chatgpt::store::Seal;
use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};

pub struct Dpapi;

fn blob(b: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB { cbData: b.len() as u32, pbData: b.as_ptr() as *mut u8 }
}

/// Copy DPAPI's output and free it (LocalFree, as both functions document).
unsafe fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
    LocalFree(out.pbData as _);
    v
}

fn last_error() -> String {
    format!("Windows error {}", unsafe { windows_sys::Win32::Foundation::GetLastError() })
}

/// `CryptProtectData` in user scope with `entropy` (the neutral one for every sign-in, [`crate::sealing::ENTROPY`];
/// another for a tool that reseals what an older build sealed).
pub fn seal_with(entropy: &[u8], plain: &[u8]) -> Result<Vec<u8>, String> {
    let (input, entropy) = (blob(plain), blob(entropy));
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    let name = crate::window::wide("ChatGPT sign-in");
    let ok = unsafe { CryptProtectData(&input, name.as_ptr(), &entropy, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out) };
    if ok == 0 {
        return Err(format!("CryptProtectData failed ({})", last_error()));
    }
    Ok(unsafe { take(out) })
}

/// `CryptUnprotectData` with `entropy`.
pub fn open_with(entropy: &[u8], sealed: &[u8]) -> Result<Vec<u8>, String> {
    let (input, entropy) = (blob(sealed), blob(entropy));
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    let ok = unsafe { CryptUnprotectData(&input, std::ptr::null_mut(), &entropy, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out) };
    if ok == 0 {
        return Err(format!("CryptUnprotectData failed ({})", last_error()));
    }
    Ok(unsafe { take(out) })
}

impl Seal for Dpapi {
    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, String> {
        seal_with(crate::sealing::ENTROPY, plain)
    }

    fn open(&self, sealed: &[u8]) -> Result<Vec<u8>, String> {
        open_with(crate::sealing::ENTROPY, sealed)
    }

    fn extension(&self) -> &'static str {
        "dpapi"
    }
}

// Run on Windows, and on Linux under Wine (tool/windows-under-wine.sh, `moon run inkwire-win:wine`).
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_then_open_gives_the_same_bytes_and_the_blob_hides_them() {
        let plain = "{\"tokens\":{\"refresh_token\":\"rt-测试-🙂\"}}".as_bytes();
        let sealed = Dpapi.seal(plain).expect("CryptProtectData");
        assert_ne!(sealed, plain);
        assert!(!sealed.windows(plain.len()).any(|w| w == plain), "the plain text must not appear in the blob");
        assert_eq!(Dpapi.open(&sealed).expect("CryptUnprotectData"), plain);
        assert_eq!(Dpapi.extension(), "dpapi");
    }

    #[test]
    fn a_damaged_blob_does_not_open() {
        let mut sealed = Dpapi.seal(b"secret").unwrap();
        let last = sealed.len() - 1;
        sealed[last] ^= 0xff;
        assert!(Dpapi.open(&sealed).is_err());
        assert!(Dpapi.open(b"not a dpapi blob").is_err());
    }

    #[test]
    fn another_entropy_does_not_open_it() {
        let sealed = seal_with(b"another entropy", b"secret").unwrap();
        assert!(Dpapi.open(&sealed).is_err(), "a blob sealed with other entropy must not open with ours");
        assert_eq!(open_with(b"another entropy", &sealed).unwrap(), b"secret");
    }

    #[test]
    fn two_seals_of_one_text_differ_and_both_open() {
        let (a, b) = (Dpapi.seal(b"same").unwrap(), Dpapi.seal(b"same").unwrap());
        assert_ne!(a, b, "DPAPI salts every blob");
        assert_eq!(Dpapi.open(&a).unwrap(), b"same");
        assert_eq!(Dpapi.open(&b).unwrap(), b"same");
    }
}
