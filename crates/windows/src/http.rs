//! HTTP POST and GET through WinHTTP: Windows' own TLS stack, certificate store and proxy
//! settings, so the binary carries no TLS library. A POST body is streamed (a header, a
//! file read in 64 KB pieces, a trailer), so a long recording never sits in memory. The GET
//! is the account's model list (dictation-core's polish_models, 2026-11-30).
//!
//! One session per burst of requests (2026-12-02): this adapter used to open a WinHTTP session (`WinHttpOpen`, with
//! automatic proxy settings) for every request, so a dictation's transcription and polish set up two. The session now
//! lives in an [`IdleDrop`] for [`IDLE_S`] after the last request, as the Mac and Linux adapters keep their agent
//! (2026-12-01), and an idle resident holds none. Measured on a Windows 11 PC against chatgpt.com (interleaved, 20
//! dictations a side): CPU cycles per dictation, median, 45.6 M before and 37.8 M after (−17 %), and private bytes
//! 10 s after the last request 2.54 MB before and 2.36 MB after. Not a connection saved: WinHTTP's own request
//! statistics (`WINHTTP_REQUEST_STAT_FLAG_FIRST_REQUEST`) showed one TCP connection per process on both sides, so
//! Windows already reuses a connection across a process's sessions. The timeouts and the User-Agent belong to each
//! request, not to the shared session (measured 2026-12-02).

use dictation_core::abort::{self, ABORTED};
use dictation_core::chatgpt::{Body, Http};
use dictation_core::idle_drop::{IdleDrop, Lease};
use crate::window::wide;
use std::io::Read;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows_sys::Win32::Networking::WinHttp::*;

pub struct WinHttp;

/// How long the session outlives the last request: as the other systems' adapters (`crates/linux/src/http.rs`), long
/// enough for a dictation's polish, short enough that the resident's idle life holds no session.
pub const IDLE_S: u64 = 8;

/// A WinHTTP session handle (null when `WinHttpOpen` failed; a request then opens its own and reports that one's
/// error), closed when the last clone goes.
pub struct Session {
    h: H,
}
// SAFETY: a WinHTTP handle in synchronous mode may be used from any thread; Microsoft's samples share one session
// across threads, and this adapter never uses one request handle from two threads.
unsafe impl Send for Session {}
unsafe impl Sync for Session {}

static SESSION: IdleDrop<Arc<Session>> = IdleDrop::new(Duration::from_secs(IDLE_S));
static OPENED: AtomicUsize = AtomicUsize::new(0);

fn open_session() -> H {
    OPENED.fetch_add(1, Ordering::Relaxed);
    H(unsafe { WinHttpOpen(std::ptr::null(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, std::ptr::null(), std::ptr::null(), 0) })
}

/// The process's one session while requests use it and for [`IDLE_S`] after. No User-Agent at the session: each
/// request sends its own as a header. The automatic proxy result is the session's, so a proxy or VPN change takes
/// effect at the next session, at most `IDLE_S` after a burst of requests ends (the connection pool, measured, is the
/// process's anyway).
pub fn session() -> Lease<Arc<Session>> {
    SESSION.get(|| Arc::new(Session { h: open_session() }))
}

/// How many sessions the process has opened (for tests and probes).
pub fn sessions_opened() -> usize {
    OPENED.load(Ordering::Relaxed)
}

/// Whether a session is kept now (for tests and probes).
pub fn session_kept() -> bool {
    SESSION.is_kept()
}

struct H(*mut core::ffi::c_void);
impl Drop for H {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                WinHttpCloseHandle(self.0);
            }
        }
    }
}

/// A request's handle, closed exactly once: by the request when it ends, or from another thread by its dictation's
/// cancel (dictation-core's `abort`, item 473). Microsoft's page for WinHttpCloseHandle: "An application can terminate
/// an in-progress synchronous or asynchronous request by closing the HINTERNET request handle"; the call blocked on it
/// returns ERROR_WINHTTP_OPERATION_CANCELLED and the connection is closed.
struct Req(Arc<Mutex<usize>>);

impl Req {
    fn h(&self) -> *mut core::ffi::c_void {
        *self.0.lock().unwrap_or_else(|p| p.into_inner()) as *mut core::ffi::c_void
    }
    fn closer(&self) -> impl FnOnce() + Send + 'static {
        let slot = Arc::clone(&self.0);
        move || close_once(&slot)
    }
}

fn close_once(slot: &Mutex<usize>) {
    let h = std::mem::take(&mut *slot.lock().unwrap_or_else(|p| p.into_inner()));
    if h != 0 {
        unsafe {
            WinHttpCloseHandle(h as *mut core::ffi::c_void);
        }
    }
}

impl Drop for Req {
    fn drop(&mut self) {
        close_once(&self.0);
    }
}

fn last_error(what: &str) -> String {
    format!("{what} failed (WinHTTP error {})", unsafe { windows_sys::Win32::Foundation::GetLastError() })
}

/// (secure, host, port, path)
fn split_url(url: &str) -> Result<(bool, String, u16, String), String> {
    let (secure, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(format!("unsupported URL {url}"));
    };
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().map_err(|_| format!("bad port in {url}"))?),
        None => (hostport, if secure { 443 } else { 80 }),
    };
    Ok((secure, host.to_string(), port, path.to_string()))
}

impl Http for WinHttp {
    fn post(&self, url: &str, headers: &[(&str, String)], body: Body, timeout_s: u64) -> Result<(u16, Vec<u8>), String> {
        request("POST", url, headers, Some(body), timeout_s)
    }

    fn get(&self, url: &str, headers: &[(&str, String)], timeout_s: u64) -> Result<(u16, Vec<u8>), String> {
        request("GET", url, headers, None, timeout_s)
    }
}

fn request(method: &str, url: &str, headers: &[(&str, String)], body: Option<Body>, timeout_s: u64) -> Result<(u16, Vec<u8>), String> {
    let abort = abort::current();
    if abort.as_ref().is_some_and(|a| a.aborted()) {
        return Err(format!("{ABORTED}: the dictation was cancelled before this request"));
    }
    let r = request_in(method, url, headers, body, timeout_s, abort.as_ref());
    match (r, &abort) {
        (Err(e), Some(a)) if a.aborted() => Err(format!("{ABORTED}: the request was aborted ({e})")),
        (r, _) => r,
    }
}

fn request_in(method: &str, url: &str, headers: &[(&str, String)], body: Option<Body>, timeout_s: u64, abort: Option<&abort::Abort>) -> Result<(u16, Vec<u8>), String> {
    let (secure, host, port, path) = split_url(url)?;
    let session = session();
    // A kept session that failed to open is not reused: this request opens its own, as every request did before
    // (the failed one is dropped with the rest IDLE_S after the burst).
    let own;
    let session_h = if session.h.0.is_null() {
        own = open_session();
        if own.0.is_null() {
            return Err(last_error("WinHttpOpen"));
        }
        own.0
    } else {
        session.h.0
    };
    unsafe {
        let connect = H(WinHttpConnect(session_h, wide(&host).as_ptr(), port, 0));
        if connect.0.is_null() {
            return Err(last_error("WinHttpConnect"));
        }
        let flags = if secure { WINHTTP_FLAG_SECURE } else { 0 };
        let opened = WinHttpOpenRequest(connect.0, wide(method).as_ptr(), wide(&path).as_ptr(), std::ptr::null(), std::ptr::null(), std::ptr::null(), flags);
        if opened.is_null() {
            return Err(last_error("WinHttpOpenRequest"));
        }
        let req = Req(Arc::new(Mutex::new(opened as usize)));
        if let Some(a) = abort {
            a.on_abort(req.closer());
        }
        // This request's timeouts (resolve, connect, send, receive), on its own handle: Microsoft's page for
        // WinHttpSetTimeouts takes "The HINTERNET handle returned by WinHttpOpen or WinHttpOpenRequest".
        let t = (timeout_s.min(3600) * 1000) as i32;
        if WinHttpSetTimeouts(req.h(), 15_000, 15_000, t, t) == 0 {
            return Err(last_error("WinHttpSetTimeouts"));
        }
        // Every header on the request, the User-Agent too (the shared session has none).
        let mut header_block = String::new();
        for (k, v) in headers {
            header_block.push_str(&format!("{k}: {v}\r\n"));
        }
        let hb = wide(&header_block);
        if !header_block.is_empty() && WinHttpAddRequestHeaders(req.h(), hb.as_ptr(), (hb.len() - 1) as u32, WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE) == 0 {
            return Err(last_error("WinHttpAddRequestHeaders"));
        }
        let total: u64 = match &body {
            None => 0,
            Some(Body::Bytes(b)) => b.len() as u64,
            Some(Body::Stream { header, file, trailer }) => {
                header.len() as u64 + std::fs::metadata(file).map_err(|e| e.to_string())?.len() + trailer.len() as u64
            }
        };
        if total > u32::MAX as u64 {
            return Err("body too large".into());
        }
        if WinHttpSendRequest(req.h(), std::ptr::null(), 0, std::ptr::null(), 0, total as u32, 0) == 0 {
            return Err(last_error("WinHttpSendRequest"));
        }
        let write = |bytes: &[u8]| -> Result<(), String> {
            let mut off = 0;
            while off < bytes.len() {
                let mut written = 0u32;
                if WinHttpWriteData(req.h(), bytes[off..].as_ptr().cast(), (bytes.len() - off) as u32, &mut written) == 0 {
                    return Err(last_error("WinHttpWriteData"));
                }
                off += written as usize;
            }
            Ok(())
        };
        match body {
            None => {}
            Some(Body::Bytes(b)) => write(b)?,
            Some(Body::Stream { header, file, trailer }) => {
                write(header)?;
                let mut f = std::fs::File::open(file).map_err(|e| e.to_string())?;
                let mut buf = vec![0u8; 64 * 1024];
                loop {
                    let n = f.read(&mut buf).map_err(|e| e.to_string())?;
                    if n == 0 {
                        break;
                    }
                    write(&buf[..n])?;
                }
                write(trailer)?;
            }
        }
        if WinHttpReceiveResponse(req.h(), std::ptr::null_mut()) == 0 {
            return Err(last_error("WinHttpReceiveResponse"));
        }
        let mut status: u32 = 0;
        let mut len = 4u32;
        if WinHttpQueryHeaders(req.h(), WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, std::ptr::null(), (&mut status as *mut u32).cast(), &mut len, std::ptr::null_mut()) == 0 {
            return Err(last_error("WinHttpQueryHeaders"));
        }
        let mut out = Vec::new();
        let mut chunk = vec![0u8; 16 * 1024];
        loop {
            let mut read = 0u32;
            if WinHttpReadData(req.h(), chunk.as_mut_ptr().cast(), chunk.len() as u32, &mut read) == 0 {
                return Err(last_error("WinHttpReadData"));
            }
            if read == 0 {
                break;
            }
            out.extend_from_slice(&chunk[..read as usize]);
            if out.len() > 8 << 20 {
                return Err("response larger than 8 MB".into());
            }
        }
        Ok((status as u16, out))
    }
}

/// The local engine's model download (dictation-core's `local_asr::download::Fetch`, feature `local-asr`): a GET from
/// byte `from` on a session of its own (a download outlives the shared session's idle time), redirects followed as
/// WinHTTP does by default (the model host answers a pinned URL with a redirect to its storage), the body streamed to
/// the caller, never held. Each read waits at most 60 s; the caller's cancel stops the body between reads.
#[cfg(feature = "local-asr")]
impl dictation_core::local_asr::download::Fetch for WinHttp {
    fn get(&self, url: &str, from: u64) -> Result<(u16, Box<dyn Read + '_>), String> {
        let (secure, host, port, path) = split_url(url)?;
        let session = open_session();
        if session.0.is_null() {
            return Err(last_error("WinHttpOpen"));
        }
        unsafe {
            let connect = H(WinHttpConnect(session.0, wide(&host).as_ptr(), port, 0));
            if connect.0.is_null() {
                return Err(last_error("WinHttpConnect"));
            }
            let flags = if secure { WINHTTP_FLAG_SECURE } else { 0 };
            let req = H(WinHttpOpenRequest(connect.0, wide("GET").as_ptr(), wide(&path).as_ptr(), std::ptr::null(), std::ptr::null(), std::ptr::null(), flags));
            if req.0.is_null() {
                return Err(last_error("WinHttpOpenRequest"));
            }
            if WinHttpSetTimeouts(req.0, 15_000, 15_000, 60_000, 60_000) == 0 {
                return Err(last_error("WinHttpSetTimeouts"));
            }
            if from > 0 {
                let hb = wide(&format!("Range: bytes={from}-\r\n"));
                if WinHttpAddRequestHeaders(req.0, hb.as_ptr(), (hb.len() - 1) as u32, WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE) == 0 {
                    return Err(last_error("WinHttpAddRequestHeaders"));
                }
            }
            if WinHttpSendRequest(req.0, std::ptr::null(), 0, std::ptr::null(), 0, 0, 0) == 0 {
                return Err(last_error("WinHttpSendRequest"));
            }
            if WinHttpReceiveResponse(req.0, std::ptr::null_mut()) == 0 {
                return Err(last_error("WinHttpReceiveResponse"));
            }
            let mut status: u32 = 0;
            let mut len = 4u32;
            if WinHttpQueryHeaders(req.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, std::ptr::null(), (&mut status as *mut u32).cast(), &mut len, std::ptr::null_mut()) == 0 {
                return Err(last_error("WinHttpQueryHeaders"));
            }
            Ok((status as u16, Box::new(Download { req, _connect: connect, _session: session })))
        }
    }
}

/// A download's body, read from its request handle; the handles close in field order when it is dropped.
#[cfg(feature = "local-asr")]
struct Download {
    req: H,
    _connect: H,
    _session: H,
}

#[cfg(feature = "local-asr")]
impl Read for Download {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut read = 0u32;
        let n = buf.len().min(u32::MAX as usize) as u32;
        if unsafe { WinHttpReadData(self.req.0, buf.as_mut_ptr().cast(), n, &mut read) } == 0 {
            return Err(std::io::Error::other(last_error("WinHttpReadData")));
        }
        Ok(read as usize)
    }
}

/// The computer's memory in whole GiB (rounded to the nearest), 0 when unknown; for the local engine's recommendation.
#[cfg(feature = "local-asr")]
/// Whether Windows' Smart App Control is enforcing (Windows 11): then it blocks every program that Microsoft's app
/// intelligence cannot vouch for and that no certificate authority in the Trusted Root Program signed, and the local
/// speech engine's downloaded helper is unsigned, so it could never start. Microsoft's own description: "Malware,
/// Potentially Unwanted Apps (PUA), and unknown, unsigned code are blocked by default" (learn.microsoft.com, Smart App
/// Control overview, 2026-09-30). The state is `VerifiedAndReputablePolicyState` under the code-integrity policy key:
/// 0 off, 1 on, 2 evaluation (which blocks nothing). Unreadable means not on (older Windows has no such value).
#[cfg(feature = "local-asr")]
pub fn smart_app_control_on() -> bool {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD};
    let key = wide("SYSTEM\\CurrentControlSet\\Control\\CI\\Policy");
    let name = wide("VerifiedAndReputablePolicyState");
    let (mut v, mut size) = (0u32, 4u32);
    let r = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), name.as_ptr(), RRF_RT_REG_DWORD, std::ptr::null_mut(), (&mut v as *mut u32).cast(), &mut size) };
    r == 0 && v == 1
}

pub fn total_memory_gib() -> u64 {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 {
        return 0;
    }
    (m.ullTotalPhys + (1 << 29)) >> 30
}

/// Ctrl-C (and Ctrl-Break) for `dictation local-engine`: the first sets `flag` (the download stops at its next chunk,
/// what was fetched kept); a second ends the command (exit 130).
#[cfg(feature = "local-asr")]
pub fn on_ctrl_c(flag: &'static std::sync::atomic::AtomicBool) {
    use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
    static FLAG: std::sync::OnceLock<&'static std::sync::atomic::AtomicBool> = std::sync::OnceLock::new();
    let _ = FLAG.set(flag);
    unsafe extern "system" fn handler(kind: u32) -> i32 {
        if kind > 1 {
            return 0;
        }
        match FLAG.get() {
            Some(f) if !f.swap(true, std::sync::atomic::Ordering::SeqCst) => 1,
            _ => std::process::exit(130),
        }
    }
    // SAFETY: registers a handler that only touches an atomic or exits.
    unsafe { SetConsoleCtrlHandler(Some(handler), 1) };
}

/// Ends the local engine's helper named in its pid file (`<pid>\n<path>\n`, dictation-core's `choice::PID_FILE`), only
/// while that process still runs that program (a process id Windows has since given to another program is left
/// alone), and waits up to 3 s for it to go: Windows cannot delete or replace a running program or a mapped model.
/// True when no helper of ours runs any more.
#[cfg(feature = "local-asr")]
pub fn end_helper(pid_file: &std::path::Path) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE};
    use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
    let Ok(text) = std::fs::read_to_string(pid_file) else { return true };
    let mut l = text.lines();
    let (Some(Ok(pid)), Some(path)) = (l.next().map(|p| p.trim().parse::<u32>()), l.next()) else { return true };
    let want = std::path::Path::new(path.trim());
    // SAFETY: plain Win32 calls on a handle this function opens and closes.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | SYNCHRONIZE, 0, pid);
        if h.is_null() {
            let _ = std::fs::remove_file(pid_file);
            return true;
        }
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let ours = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut n) != 0 && {
            let got = std::path::PathBuf::from(String::from_utf16_lossy(&buf[..n as usize]));
            got.to_string_lossy().eq_ignore_ascii_case(&want.to_string_lossy())
        };
        let mut gone = true;
        if ours {
            TerminateProcess(h, 1);
            gone = WaitForSingleObject(h, 3000) == WAIT_OBJECT_0;
        }
        CloseHandle(h);
        if gone {
            let _ = std::fs::remove_file(pid_file);
        }
        gone
    }
}

/// The bytes this user may still write on the volume holding `dir` (or its nearest existing parent).
#[cfg(feature = "local-asr")]
pub fn free_bytes(dir: &std::path::Path) -> Option<u64> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let mut d = dir;
    while !d.exists() {
        d = d.parent()?;
    }
    let w: Vec<u16> = d.as_os_str().to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
    let mut avail = 0u64;
    (unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut avail, std::ptr::null_mut(), std::ptr::null_mut()) } != 0).then_some(avail)
}

// Run on Windows, and on Linux under Wine (inkwire/tool/windows-under-wine.sh, `moon run inkwire-windows:wine`):
// WinHTTP against a one-request server on 127.0.0.1, so what goes over the wire is checked byte for byte.
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    /// Accept one request; return (request head, body) and answer `status` with `reply`.
    fn one_request(l: TcpListener, status: &'static str, reply: &'static [u8]) -> std::thread::JoinHandle<(String, Vec<u8>)> {
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 8192];
            let head_end = loop {
                let n = s.read(&mut chunk).unwrap();
                assert!(n > 0, "connection closed before the request head ended");
                buf.extend_from_slice(&chunk[..n]);
                if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break i + 4;
                }
            };
            let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
            // A GET carries no body (and may carry no Content-Length).
            let len: usize = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap())).unwrap_or(0);
            while buf.len() < head_end + len {
                let n = s.read(&mut chunk).unwrap();
                assert!(n > 0, "connection closed before the body ended");
                buf.extend_from_slice(&chunk[..n]);
            }
            write!(s, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", reply.len()).unwrap();
            s.write_all(reply).unwrap();
            (head, buf[head_end..head_end + len].to_vec())
        })
    }

    /// Whether this test runs under Wine: Wine's ntdll exports `wine_get_version`, Windows' does not.
    fn under_wine() -> bool {
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
        // SAFETY: both calls take NUL-terminated names and only read them; ntdll is always loaded.
        unsafe {
            let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
            !ntdll.is_null() && GetProcAddress(ntdll, c"wine_get_version".as_ptr().cast()).is_some()
        }
    }

    /// A cancel while the request waits for its answer closes the request handle: the server reads the end of the
    /// stream, the request fails at once as aborted, and a later request of the same job is refused unsent (item 473).
    #[test]
    fn an_abort_closes_the_request_in_flight() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/backend-api/transcribe", l.local_addr().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let mut r = BufReader::new(s);
            let mut line = String::new();
            while r.read_line(&mut line).unwrap_or(0) > 0 {
                line.clear();
            }
            tx.send(()).unwrap();
        });
        let a = dictation_core::abort::Abort::new();
        let fire = a.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            fire.abort();
        });
        let t0 = std::time::Instant::now();
        let e = a.run(|| WinHttp.post(&url, &[], Body::Bytes(b"{}"), 30)).expect_err("an aborted request has no answer");
        assert!(e.starts_with(ABORTED), "{e}");
        // Wine's WinHTTP keeps a synchronous request alive until its blocking call returns, so the close from the
        // other thread does not end the wait there (21 s under Wine, every run). Windows ends it at once,
        // as Microsoft's page says. Under Wine the request must still end as aborted and the server must still see
        // the close; only the bound on the wait is Windows'.
        if !under_wine() {
            assert!(t0.elapsed() < Duration::from_secs(5), "aborted after {:?}", t0.elapsed());
        }
        rx.recv_timeout(Duration::from_secs(5)).expect("the server saw the connection close");
        assert!(a.run(|| WinHttp.post(&url, &[], Body::Bytes(b"{}"), 30)).unwrap_err().starts_with(ABORTED));
    }

    #[test]
    fn a_post_sends_its_headers_and_bytes_and_reads_the_answer() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let server = one_request(l, "201 Created", b"{\"ok\":true}");
        let headers = [("User-Agent", "inkwire-test/1".to_string()), ("Content-Type", "application/json".to_string())];
        let (status, body) = WinHttp.post(&format!("http://127.0.0.1:{port}/backend-api/transcribe?x=1"), &headers, Body::Bytes(b"{\"a\":1}"), 10).expect("post");
        assert_eq!((status, body.as_slice()), (201, &b"{\"ok\":true}"[..]));
        let (head, sent) = server.join().unwrap();
        assert!(head.starts_with("POST /backend-api/transcribe?x=1 HTTP/1.1\r\n"), "{head}");
        assert!(head.contains("User-Agent: inkwire-test/1\r\n"), "{head}");
        assert!(head.contains("Content-Type: application/json\r\n"), "{head}");
        assert_eq!(sent, b"{\"a\":1}");
    }

    #[test]
    fn a_streamed_body_arrives_whole_with_its_length() {
        let dir = std::env::temp_dir().join(format!("inkwire-http-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("audio.ogg");
        let middle: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect(); // more than one 64 KB piece
        std::fs::write(&file, &middle).unwrap();
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let server = one_request(l, "200 OK", b"done");
        let body = Body::Stream { header: b"--b\r\n", file: &file, trailer: b"\r\n--b--\r\n" };
        let (status, answer) = WinHttp.post(&format!("http://127.0.0.1:{port}/up"), &[], body, 10).expect("post");
        assert_eq!((status, answer.as_slice()), (200, &b"done"[..]));
        let (head, sent) = server.join().unwrap();
        let want = [b"--b\r\n".as_slice(), &middle, b"\r\n--b--\r\n"].concat();
        assert!(head.to_ascii_lowercase().contains(&format!("content-length: {}\r\n", want.len())), "{head}");
        assert_eq!(sent.len(), want.len());
        assert!(sent == want, "the streamed body differs");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_get_sends_its_headers_and_reads_the_answer() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let server = one_request(l, "200 OK", b"{\"models\":[]}");
        let headers = [("User-Agent", "inkwire-test/1".to_string()), ("chatgpt-account-id", "acct".to_string())];
        let (status, body) = WinHttp.get(&format!("http://127.0.0.1:{port}/backend-api/codex/models?client_version=999.0.0"), &headers, 10).expect("get");
        assert_eq!((status, body.as_slice()), (200, &b"{\"models\":[]}"[..]));
        let (head, sent) = server.join().unwrap();
        assert!(head.starts_with("GET /backend-api/codex/models?client_version=999.0.0 HTTP/1.1\r\n"), "{head}");
        assert!(head.contains("chatgpt-account-id: acct\r\n"), "{head}");
        assert!(sent.is_empty());
    }

    /// A keep-alive HTTP/1.1 server on a free loopback port that answers every request `200 ok`, records each
    /// request head, and counts the TCP connections it accepted.
    fn keep_alive_server() -> (String, Arc<AtomicUsize>, Arc<Mutex<Vec<String>>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let accepted = Arc::new(AtomicUsize::new(0));
        let heads = Arc::new(Mutex::new(Vec::new()));
        let (n, h) = (Arc::clone(&accepted), Arc::clone(&heads));
        std::thread::spawn(move || {
            for s in l.incoming() {
                let Ok(s) = s else { return };
                n.fetch_add(1, Ordering::SeqCst);
                let h = Arc::clone(&h);
                std::thread::spawn(move || {
                    let mut r = BufReader::new(s.try_clone().unwrap());
                    let mut w = s;
                    loop {
                        let (mut len, mut head) = (0usize, String::new());
                        loop {
                            let mut line = String::new();
                            if r.read_line(&mut line).unwrap_or(0) == 0 {
                                return;
                            }
                            if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                                len = v.trim().parse().unwrap();
                            }
                            head.push_str(&line);
                            if line == "\r\n" {
                                break;
                            }
                        }
                        let mut body = vec![0; len];
                        r.read_exact(&mut body).unwrap();
                        h.lock().unwrap().push(head);
                        w.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").unwrap();
                    }
                });
            }
        });
        (url, accepted, heads)
    }

    /// A dictation's requests share the kept session: at most one session opened for three requests, one connection on
    /// a keep-alive server, and each request carries its own User-Agent (the session has none). The connection count alone does not tell main from this branch:
    /// Windows (and Wine) reuse a connection across a process's sessions, measured 2026-12-02; the User-Agent lines do
    /// (main's per-request sessions sent an empty `User-Agent: ` for a request without one).
    #[test]
    fn requests_share_the_session_and_carry_their_own_user_agent() {
        let (url, accepted, heads) = keep_alive_server();
        let dir = std::env::temp_dir().join(format!("inkwire-http-reuse-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("audio.ogg");
        std::fs::write(&file, vec![0u8; 100_000]).unwrap();
        let upload = Body::Stream { header: b"head", file: &file, trailer: b"tail" };
        let ua = |v: &str| ("User-Agent", v.to_string());
        let opened = sessions_opened();
        assert_eq!(WinHttp.post(&format!("{url}/backend-api/transcribe"), &[ua("one/1")], upload, 30).unwrap(), (200, b"ok".to_vec()));
        assert_eq!(WinHttp.post(&format!("{url}/backend-api/codex/responses"), &[ua("two/2"), ("Content-Type", "application/json".into())], Body::Bytes(b"{}"), 5).unwrap(), (200, b"ok".to_vec()));
        assert_eq!(WinHttp.get(&format!("{url}/backend-api/codex/models"), &[], 15).unwrap(), (200, b"ok".to_vec()));
        assert!(session_kept(), "the session outlives its requests for IDLE_S");
        // Three requests, at most one session opened (none when a parallel test's session is still kept); a session
        // per request would open three.
        assert!(sessions_opened() - opened <= 1, "{} sessions for three requests", sessions_opened() - opened);
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(accepted.load(Ordering::SeqCst), 1, "each request opened its own connection");
        // Each request carries its own User-Agent, once; a request with none sends none.
        let heads = heads.lock().unwrap();
        let agents: Vec<Vec<&str>> = heads.iter().map(|h| h.lines().filter(|l| l.to_ascii_lowercase().starts_with("user-agent:")).collect()).collect();
        assert_eq!(agents, vec![vec!["User-Agent: one/1"], vec!["User-Agent: two/2"], vec![]], "{heads:?}");
    }

    #[test]
    fn no_server_is_an_error_not_an_answer() {
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port(); // bound, then dropped
        assert!(WinHttp.post(&format!("http://127.0.0.1:{port}/"), &[], Body::Bytes(b""), 5).is_err());
        assert!(WinHttp.post("ftp://example.invalid/", &[], Body::Bytes(b""), 5).is_err());
    }
}
