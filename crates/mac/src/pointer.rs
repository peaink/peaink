//! Where is the Synergy pointer? The marker grammar (SynergyPointerState.swift
//! `classifySynergyLine`) and the bounded tail read (inkwire.swift `synergyPointerIsRemote`),
//! platform-free. FAIL CLOSED TO LOCAL: a false "local" parks a transcript on the clipboard, a
//! false "remote" types the operator's speech into whatever sway had focused.

use std::io::{Read, Seek, SeekFrom};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Marker {
    Leaving,
    Entering,
    ServerStarted,
    ClientDisconnected,
    CoreStopped,
}

impl Marker {
    pub fn is_remote(self) -> bool {
        self == Marker::Leaving
    }
}

pub fn classify(line: &str) -> Option<Marker> {
    if line.contains("leaving screen") {
        return Some(Marker::Leaving);
    }
    if line.contains("entering screen") {
        return Some(Marker::Entering);
    }
    if line.contains("started server") || line.contains("core ipc connected") {
        return Some(Marker::ServerStarted);
    }
    if line.contains("has disconnected") || line.contains("core connected clients: none") {
        return Some(Marker::ClientDisconnected);
    }
    if ["core process exited", "stopping core process", "starting core process", "starting service", "cannot listen for clients"].iter().any(|m| line.contains(m)) {
        return Some(Marker::CoreStopped);
    }
    None
}

/// `DICTATION_SYNERGY_LOG`, else Synergy 3.7's JSONL log.
pub fn log_path() -> String {
    dictation_core::env::var("DICTATION_SYNERGY_LOG").unwrap_or_else(|_| format!("{}/Library/Logs/Synergy/synergy.jsonl", crate::config::home().display()))
}

const TAIL_BYTES: u64 = 256 * 1024;

/// The newest marker in the last 256 KiB of `path` says; no log or no marker is local.
pub fn is_remote(path: &str) -> bool {
    let Ok(mut f) = std::fs::File::open(path) else { return false };
    let Ok(end) = f.seek(SeekFrom::End(0)) else { return false };
    if f.seek(SeekFrom::Start(end.saturating_sub(TAIL_BYTES))).is_err() {
        return false;
    }
    let mut buf = Vec::new();
    if f.read_to_end(&mut buf).is_err() {
        return false;
    }
    let text = String::from_utf8_lossy(&buf);
    text.split('\n').rev().find_map(classify).is_some_and(Marker::is_remote)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grammar() {
        assert_eq!(classify("INFO: leaving screen"), Some(Marker::Leaving));
        assert_eq!(classify("{\"msg\":\"entering screen\"}"), Some(Marker::Entering));
        assert_eq!(classify("NOTE: started server, waiting for clients"), Some(Marker::ServerStarted));
        assert_eq!(classify("client \"sway-box\" has disconnected"), Some(Marker::ClientDisconnected));
        assert_eq!(classify("core process exited"), Some(Marker::CoreStopped));
        assert_eq!(classify("noise"), None);
    }
}
