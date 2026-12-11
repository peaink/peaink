//! The receiver for dictations sent from the Mac. The Mac copies `.<id>.txt.tmp` into
//! the queue folder and renames it to `<id>.txt` (inkwire.swift sendToWindowsTypingDaemon);
//! each `<id>.txt` is read, deleted, and pasted. The thread blocks in
//! ReadDirectoryChangesW until a file name changes: no polling, no CPU while idle (the
//! PowerShell daemon it replaces polled every 200 ms). Anything already waiting is
//! delivered at start. Only lengths are logged.

use dictation_core::queue::{decode_queue_text, is_queue_item};
use crate::window::wide;
use std::path::{Path, PathBuf};
use std::time::Duration;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::*;

pub fn start(dir: PathBuf) {
    std::thread::spawn(move || loop {
        if let Err(e) = watch(&dir) {
            crate::logf!("[receiver] {e}; retrying in 30 s");
        }
        std::thread::sleep(Duration::from_secs(30));
    });
}

fn process_pending(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut items: Vec<(std::time::SystemTime, PathBuf)> = rd
        .flatten()
        .filter(|e| e.file_name().to_str().map(is_queue_item).unwrap_or(false))
        .map(|e| (e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), e.path()))
        .collect();
    items.sort();
    for (_, path) in items {
        let Ok(bytes) = std::fs::read(&path) else { continue };
        if let Err(e) = std::fs::remove_file(&path) {
            crate::logf!("[receiver] cannot remove {} ({e}); skipping it", path.display());
            continue;
        }
        let text = decode_queue_text(&bytes);
        if text.trim().is_empty() {
            crate::logf!("[receiver] empty item skipped");
            continue;
        }
        match crate::deliver::deliver(text.clone()) {
            Ok(p) => crate::logf!("[receiver] pasted {} chars with {}; clipboard restored={}", text.chars().count(), p.chord, p.restored),
            Err(e) => crate::logf!("[receiver] paste of {} chars failed: {e}", text.chars().count()),
        }
    }
}

fn watch(dir: &Path) -> Result<(), String> {
    let name = wide(&dir.to_string_lossy());
    unsafe {
        let h = CreateFileW(
            name.as_ptr(),
            FILE_LIST_DIRECTORY,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        );
        if h == INVALID_HANDLE_VALUE {
            return Err(format!("cannot watch {} (error {})", dir.display(), GetLastError()));
        }
        crate::logf!("[receiver] watching {}", dir.display());
        process_pending(dir);
        let mut buf = vec![0u32; 1024];
        loop {
            let mut returned = 0u32;
            let ok = ReadDirectoryChangesW(
                h,
                buf.as_mut_ptr().cast(),
                (buf.len() * 4) as u32,
                0,
                FILE_NOTIFY_CHANGE_FILE_NAME,
                &mut returned,
                std::ptr::null_mut(),
                None,
            );
            if ok == 0 {
                let err = GetLastError();
                CloseHandle(h);
                return Err(format!("ReadDirectoryChangesW failed ({err})"));
            }
            process_pending(dir);
        }
    }
}
