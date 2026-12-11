//! The DPAPI sign-in's extra entropy, kept platform-free so its rule is tested on every host; `dpapi.rs` uses it on
//! Windows.

/// Sealed and opened with this: another program running as the same user must also know it to open the blob with
/// DPAPI (it does not stop one that reads this source; it stops a generic sweep).
pub const ENTROPY: &[u8] = concat!(dictation_core::identity_name!(), " ChatGPT sign-in").as_bytes();

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_entropy_is_the_neutral_one() {
        // Every sign-in a public build seals uses it: never edit it.
        assert_eq!(ENTROPY, b"dictation ChatGPT sign-in");
    }
}
