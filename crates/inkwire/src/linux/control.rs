//! The control channel between `<seat>` commands and the resident (the Python client's
//! `control.py`, the same socket and protocol, so the installer and a rolled-back Python client
//! talk to either): one line per request (`toggle`, `status`, `reprocess structured`, ...), one
//! line back. The socket is `$XDG_RUNTIME_DIR/<seat>/ctl.sock` (paths.rs), 0600 in a 0700 folder.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::time::Duration;

#[derive(Debug)]
pub enum SendError {
    NotRunning,
    Io(std::io::Error),
}

pub fn send(socket: &Path, cmd: &str, timeout: Duration) -> Result<String, SendError> {
    let mut s = UnixStream::connect(socket).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused => SendError::NotRunning,
        _ => SendError::Io(e),
    })?;
    s.set_read_timeout(Some(timeout)).map_err(SendError::Io)?;
    s.set_write_timeout(Some(timeout)).map_err(SendError::Io)?;
    s.write_all(format!("{cmd}\n").as_bytes()).map_err(SendError::Io)?;
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line).map_err(SendError::Io)?;
    Ok(line.trim().to_string())
}

/// Bind the socket (the caller holds the single-instance lock).
pub fn listen(socket: &Path) -> std::io::Result<UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::remove_file(socket);
    let l = UnixListener::bind(socket)?;
    std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600))?;
    l.set_nonblocking(true)?;
    Ok(l)
}

/// Read one request line from an accepted connection (2 s at most, 4 KB at most).
pub fn read_request(s: &UnixStream) -> Option<String> {
    s.set_nonblocking(false).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    let mut line = String::new();
    let mut r = BufReader::new(s).take(4096);
    r.read_line(&mut line).ok()?;
    Some(line.trim().to_string())
}

use std::io::Read as _;

pub fn reply(mut s: &UnixStream, text: &str) {
    let _ = s.write_all(format!("{text}\n").as_bytes());
}
