//! HTTP for the core's [`Http`] port on the Mac: a copy of the Linux adapter (crates/linux/src/http.rs),
//! ureq 3 with rustls and its bundled roots, so the
//! binary needs nothing from the system but libc. Proxies are off (the Python client ran curl
//! with `--noproxy '*'`: the speech endpoint is reached straight over Tailscale, never through
//! `HTTPS_PROXY`). A streamed body is sent with its `Content-Length`, as curl `-F` did, never
//! chunked. An answer with any status is an answer; only no answer is an `Err`, and a timeout's
//! reason starts with [`TIMED_OUT`].

use dictation_core::chatgpt::{Body, Http, TIMED_OUT};
use dictation_core::abort::{self, Abort, ABORTED};
use dictation_core::idle_drop::{IdleDrop, Lease};
use std::io::Read;
use std::time::Duration;

pub struct Ureq;

/// How long the agent, its pool and its idle connection outlive the last request. A dictation's polish follows its
/// transcription within milliseconds, to the same host, so it reuses that connection (no second TCP connection or
/// TLS handshake); the next dictation, usually further off, starts afresh. A server that closed the connection
/// meanwhile is caught by ureq's check of a pooled socket before reuse (a non-blocking read: closed or not quiet,
/// it is discarded).
pub const IDLE_S: u64 = 8;

static AGENT: IdleDrop<ureq::Agent> = IdleDrop::new(Duration::from_secs(IDLE_S));

/// The process's one agent while requests use it and for [`IDLE_S`] after; an idle resident holds no agent, pool or
/// connection (measured: 567,747 bytes of heap kept by one idle connection to chatgpt.com). Each request sets its own timeout.
pub fn agent() -> Lease<ureq::Agent> {
    AGENT.get(new_agent)
}

fn new_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(10)))
        .max_idle_age(Duration::from_secs(IDLE_S))
        .tls_config(ureq::tls::TlsConfig::builder().unversioned_rustls_crypto_provider(crypto()).build())
        .build()
        .into()
}

/// The agent a request goes through: a dictation job's own while its abort handle is current
/// (dictation-core's `abort`, item 473), else the shared one.
enum Client {
    Shared(Lease<ureq::Agent>),
    Job(ureq::Agent, Abort),
}

impl std::ops::Deref for Client {
    type Target = ureq::Agent;
    fn deref(&self) -> &ureq::Agent {
        match self {
            Client::Shared(a) => a,
            Client::Job(a, _) => a,
        }
    }
}

impl Client {
    /// The job's agent is made at its first request (the transcription and the polish then share its connection) and
    /// shut down when the job is cancelled: ureq closes every socket of it, which wakes a read or write blocked on
    /// one, so the server sees the client go. Refused at once once the job is cancelled.
    fn now() -> Result<Client, String> {
        let Some(a) = abort::current() else { return Ok(Client::Shared(agent())) };
        if a.aborted() {
            return Err(format!("{ABORTED}: the dictation was cancelled before this request"));
        }
        let agent = a.keep(|| {
            let ag = new_agent();
            let shut = ag.clone();
            a.on_abort(move || shut.shutdown());
            ag
        });
        Ok(Client::Job(agent, a))
    }

    /// A failure after the job was cancelled says so, whatever ureq saw (a reset, an end of stream).
    fn says(&self, r: Result<(u16, Vec<u8>), String>) -> Result<(u16, Vec<u8>), String> {
        match (self, r) {
            (Client::Job(_, a), Err(e)) if a.aborted() => Err(format!("{ABORTED}: the request was aborted ({e})")),
            (_, r) => r,
        }
    }
}

/// rustls's cryptography, named here rather than left to ureq's features (2026-12-06): *ring*, with our own order of
/// key exchanges (below). ureq 3.6.0 made its `rustls` feature build aws-lc-rs instead, a C library: measured on a
/// clean fast Linux musl build, 157 → 190 CPU-seconds, and then the static link failed (aws-lc-sys built against
/// glibc's headers), so a plain `cargo update` would have broken that build; with this, an update keeps *ring*.
/// Moving to aws-lc-rs for its post-quantum key exchange is a decision of its own, not an update's side effect.
///
/// The key exchanges are named too, X25519 first (2026-12-12): rustls 0.23.48 moved ring's order to P-384 first, and
/// a new client config sends its one key share for the first group. chatgpt.com answers a P-384 share with a
/// HelloRetryRequest for X25519, one more round trip. The config remembers the server's choice only while it lives,
/// and ours goes with the agent after [`IDLE_S`], so every dictation's first handshake would pay it (measured from the
/// Mac, 30 fresh handshakes each: 9.9 ms → 15.0 ms median, 318 → 621 bytes sent). P-256 and P-384 stay as fallbacks.
fn crypto() -> std::sync::Arc<rustls::crypto::CryptoProvider> {
    use rustls::crypto::ring::kx_group::{SECP256R1, SECP384R1, X25519};
    #[allow(deprecated)] // rustls 0.23.48 deprecates ring's provider: ring has no post-quantum key exchange
    let mut p = rustls::crypto::ring::default_provider();
    p.kx_groups = vec![X25519, SECP256R1, SECP384R1];
    std::sync::Arc::new(p)
}

fn reason(e: ureq::Error, timeout: Duration) -> String {
    let t = timeout.as_secs_f64();
    match e {
        ureq::Error::Timeout(x) => format!("{TIMED_OUT} after {t} s ({x})"),
        ureq::Error::Io(io) if io.kind() == std::io::ErrorKind::TimedOut => format!("{TIMED_OUT} after {t} s ({io})"),
        other => other.to_string(),
    }
}

fn answer(r: Result<ureq::http::Response<ureq::Body>, ureq::Error>, timeout: Duration) -> Result<(u16, Vec<u8>), String> {
    let mut resp = r.map_err(|e| reason(e, timeout))?;
    let status = resp.status().as_u16();
    // Answers are JSON documents or a polish's stream of events; 8 MB is far above any of them.
    let body = resp.body_mut().with_config().limit(8 << 20).read_to_vec().map_err(|e| reason(e, timeout))?;
    Ok((status, body))
}

impl Http for Ureq {
    fn post(&self, url: &str, headers: &[(&str, String)], body: Body, timeout_s: u64) -> Result<(u16, Vec<u8>), String> {
        self.post_within(url, headers, body, Duration::from_secs(timeout_s))
    }

    /// The whole answer within `timeout`, fractions kept (the polish's budget).
    fn post_within(&self, url: &str, headers: &[(&str, String)], body: Body, timeout: Duration) -> Result<(u16, Vec<u8>), String> {
        let agent = Client::now()?;
        let r = post_with(&agent, url, headers, body, timeout);
        agent.says(r)
    }

    fn get(&self, url: &str, headers: &[(&str, String)], timeout_s: u64) -> Result<(u16, Vec<u8>), String> {
        let agent = Client::now()?;
        let mut req = agent.get(url).config().timeout_global(Some(Duration::from_secs(timeout_s))).build();
        for (k, v) in headers {
            req = req.header(*k, v.as_str());
        }
        let r = answer(req.call(), Duration::from_secs(timeout_s));
        agent.says(r)
    }
}

/// One POST through `agent`, its streamed body sent with its `Content-Length`.
fn post_with(agent: &ureq::Agent, url: &str, headers: &[(&str, String)], body: Body, timeout: Duration) -> Result<(u16, Vec<u8>), String> {
    let mut req = agent.post(url).config().timeout_global(Some(timeout)).build();
    for (k, v) in headers {
        req = req.header(*k, v.as_str());
    }
    match body {
        Body::Bytes(b) => answer(req.header("Content-Length", b.len().to_string()).send(b), timeout),
        Body::Stream { header, file, trailer } => {
            let f = std::fs::File::open(file).map_err(|e| format!("{}: {e}", file.display()))?;
            let len = header.len() as u64 + f.metadata().map_err(|e| e.to_string())?.len() + trailer.len() as u64;
            let mut chain = header.chain(f).chain(trailer);
            answer(req.header("Content-Length", len.to_string()).send(ureq::SendBody::from_reader(&mut chain)), timeout)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// The first key exchange is the one the client sends a share for: X25519, which chatgpt.com takes without a
    /// HelloRetryRequest (see `crypto`).
    #[test]
    fn x25519_is_the_first_key_exchange() {
        let names: Vec<_> = crypto().kx_groups.iter().map(|g| g.name()).collect();
        assert_eq!(names, [rustls::NamedGroup::X25519, rustls::NamedGroup::secp256r1, rustls::NamedGroup::secp384r1]);
    }

    /// A keep-alive HTTP/1.1 server on a free loopback port that answers every request `200 ok` and counts the TCP
    /// connections it accepted.
    fn server() -> (String, Arc<AtomicUsize>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let accepted = Arc::new(AtomicUsize::new(0));
        let n = Arc::clone(&accepted);
        std::thread::spawn(move || {
            for s in l.incoming() {
                let Ok(s) = s else { return };
                n.fetch_add(1, Ordering::SeqCst);
                std::thread::spawn(move || {
                    let mut r = BufReader::new(s.try_clone().unwrap());
                    let mut w = s;
                    loop {
                        let mut len = 0usize;
                        loop {
                            let mut line = String::new();
                            if r.read_line(&mut line).unwrap_or(0) == 0 {
                                return;
                            }
                            if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                                len = v.trim().parse().unwrap();
                            }
                            if line == "\r\n" {
                                break;
                            }
                        }
                        let mut body = vec![0; len];
                        std::io::Read::read_exact(&mut r, &mut body).unwrap();
                        w.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").unwrap();
                    }
                });
            }
        });
        (url, accepted)
    }

    /// A cancel while a request waits for its answer closes the socket (the server reads the end of the stream) and the
    /// request fails at once as aborted, long before its timeout; a later request of the job is refused unsent.
    #[test]
    fn an_abort_closes_the_socket_of_a_request_in_flight() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let mut r = BufReader::new(s);
            let mut line = String::new();
            // Read the request, never answer; the read returns 0 when the client closes.
            while r.read_line(&mut line).unwrap_or(0) > 0 {
                line.clear();
            }
            tx.send(()).unwrap();
        });
        let a = Abort::new();
        let fire = a.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            fire.abort();
        });
        let t0 = std::time::Instant::now();
        let r = a.run(|| Ureq.post(&format!("{url}/transcribe"), &[], Body::Bytes(b"{}"), 30));
        let e = r.expect_err("an aborted request has no answer");
        assert!(e.starts_with(ABORTED), "{e}");
        assert!(t0.elapsed() < Duration::from_secs(5), "aborted after {:?}", t0.elapsed());
        rx.recv_timeout(Duration::from_secs(5)).expect("the server saw the client close the connection");
        let again = a.run(|| Ureq.post(&format!("{url}/polish"), &[], Body::Bytes(b"{}"), 30));
        assert!(again.unwrap_err().starts_with(ABORTED));
    }

    #[test]
    fn a_transcription_and_its_polish_share_one_connection() {
        let (url, accepted) = server();
        let wav = std::env::temp_dir().join(format!("http-reuse-{}.wav", std::process::id()));
        std::fs::write(&wav, vec![0u8; 100_000]).unwrap();
        let upload = Body::Stream { header: b"head", file: &wav, trailer: b"tail" };
        assert_eq!(Ureq.post(&format!("{url}/audio/transcriptions"), &[], upload, 30).unwrap(), (200, b"ok".to_vec()));
        assert_eq!(Ureq.post(&format!("{url}/polish"), &[("Content-Type", "application/json".into())], Body::Bytes(b"{}"), 5).unwrap(), (200, b"ok".to_vec()));
        assert_eq!(Ureq.get(&format!("{url}/info"), &[], 15).unwrap(), (200, b"ok".to_vec()));
        let _ = std::fs::remove_file(&wav);
        assert_eq!(accepted.load(Ordering::SeqCst), 1, "each request opened its own connection");
    }

    /// An https request reaches the TLS handshake with the provider `crypto` names: ureq 3.6 panics there when no
    /// provider is set and its `rustls` feature (aws-lc-rs) is off. The server reads the ClientHello and hangs up.
    #[test]
    fn an_https_request_sends_a_client_hello() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("https://{}/", l.local_addr().unwrap());
        let seen = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut head = [0u8; 6];
            std::io::Read::read_exact(&mut s, &mut head).unwrap();
            head
        });
        assert!(Ureq.get(&url, &[], 5).is_err(), "a server that hangs up is no answer");
        let head = seen.join().unwrap();
        assert_eq!((head[0], head[5]), (0x16, 0x01), "a TLS handshake record carrying a ClientHello");
    }
}
