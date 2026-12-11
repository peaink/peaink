//! One log file, rotated at 1 MB (one old copy kept). Lifecycle lines and lengths
//! only: transcript text never reaches the log.

use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();
static LOCK: Mutex<()> = Mutex::new(());
const MAX_BYTES: u64 = 1 << 20;

pub fn init(path: PathBuf) {
    // The Windows adapters log through this file too.
    dictation_win::log::set_sink(line);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = LOG_PATH.set(path);
}

pub fn line(msg: &str) {
    let Some(path) = LOG_PATH.get() else { return };
    let _guard = LOCK.lock();
    if std::fs::metadata(path).map(|m| m.len() > MAX_BYTES).unwrap_or(false) {
        let _ = std::fs::rename(path, path.with_extension("log.1"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{} [{}] {}", dictation_core::time::rfc3339_utc(dictation_core::time::Clock::now_unix_ms(&dictation_core::time::SystemClock)), std::process::id(), msg);
    }
}

#[macro_export]
macro_rules! logf {
    ($($arg:tt)*) => { $crate::log::line(&format!($($arg)*)) };
}
