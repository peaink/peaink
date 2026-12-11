//! Where the adapters' log lines go: the binary registers its log once (`set_sink`), and
//! `logf!` here writes through it. Before that, lines are dropped.

use std::sync::OnceLock;

static SINK: OnceLock<fn(&str)> = OnceLock::new();

pub fn set_sink(f: fn(&str)) {
    let _ = SINK.set(f);
}

pub fn line(msg: &str) {
    if let Some(f) = SINK.get() {
        f(msg)
    }
}

#[macro_export]
macro_rules! logf {
    ($($arg:tt)*) => { $crate::log::line(&format!($($arg)*)) };
}
