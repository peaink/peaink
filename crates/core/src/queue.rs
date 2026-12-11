//! The queue the Mac writes dictations into for another machine to type (a folder under
//! `C:\ProgramData` on the Windows receiver): the Mac copies `.<id>.txt.tmp`, then renames it to
//! `<id>.txt`. Moved from windows/inkwire/src/pure.rs (2026-11-28), so any receiver reads the
//! Mac's files the same way.

pub fn is_queue_item(name: &str) -> bool {
    !name.starts_with('.') && name.len() > 4 && name.to_ascii_lowercase().ends_with(".txt")
}

/// Decode a queue file: UTF-8, BOM stripped, invalid bytes replaced.
pub fn decode_queue_text(bytes: &[u8]) -> String {
    let b = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    String::from_utf8_lossy(b).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_names() {
        assert!(is_queue_item("bridge-1.txt"));
        assert!(!is_queue_item(".bridge-1.txt.tmp"));
        assert!(!is_queue_item("bridge-1.done"));
        assert_eq!(decode_queue_text(&[0xEF, 0xBB, 0xBF, b'h', b'i']), "hi");
        assert_eq!(decode_queue_text("中文".as_bytes()), "中文");
    }
}
