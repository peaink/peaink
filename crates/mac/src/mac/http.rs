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
    use ureq::unversioned::transport::{Connector, TcpConnector};
    let config = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(10)))
        .max_idle_age(Duration::from_secs(IDLE_S))
        .build();
    ureq::Agent::with_parts(config, ().chain(TcpConnector::default()).chain(tls::Resuming), ureq::unversioned::resolver::DefaultResolver::default())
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

/// TLS for every agent through one rustls client config kept for the life of the process, so a dictation resumes the
/// TLS session of the one before it (2026-12-13, nightly efficiency run 13). Each dictation's job makes its own agent
/// (`Client::Job`), and ureq builds a new client config for every request that sets its own timeout, as each of ours
/// does, so before this every dictation's first request made a full handshake: the server's certificate chain sent
/// and verified again. A resumed TLS 1.3 handshake (a ticket from the earlier session and a fresh X25519 exchange, so
/// forward secrecy is kept) sends no certificate. Measured from the Mac against chatgpt.com, 30 interleaved rounds:
/// 2,829 → 219 bytes received and 1.3 → 0.2 ms of client CPU per handshake, 267 bytes more sent (the ticket).
/// rustls checks that a ticket was made under the same certificate verifier, which is why the whole config is kept,
/// not only its tickets: about 12 KB for good, most of it the roots (8 KB) and one ticket (3 KB).
mod tls {
    use rustls::client::{ClientSessionStore, Tls12ClientSessionValue, Tls13ClientSessionValue};
    use rustls::pki_types::ServerName;
    use rustls::NamedGroup;
    use std::io::{Read, Write};
    use std::sync::{Arc, LazyLock, Mutex};
    use ureq::unversioned::transport::{Buffers, ConnectionDetails, Connector, Either, LazyBuffers, NextTimeout, Transport, TransportAdapter};

    /// The config: *ring* with our key exchanges (`crypto`), webpki's roots, no client certificate, TLS 1.2 and 1.3,
    /// SNI on, as ureq built it from our `TlsConfig` before, with [`LastTicket`] as its ticket store.
    pub(super) static CONFIG: LazyLock<Arc<rustls::ClientConfig>> = LazyLock::new(|| {
        let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        let mut config = rustls::ClientConfig::builder_with_provider(super::crypto())
            .with_protocol_versions(rustls::ALL_VERSIONS)
            .expect("ring supports TLS 1.2 and 1.3")
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.resumption = resumption();
        Arc::new(config)
    });

    /// TLS 1.3 tickets kept in a [`LastTicket`]; no TLS 1.2 resumption.
    pub(super) fn resumption() -> rustls::client::Resumption {
        rustls::client::Resumption::store(Arc::new(LastTicket::default())).tls12_resumption(rustls::client::Tls12Resumption::Disabled)
    }

    /// The newest TLS 1.3 ticket and key-exchange hint of the last server spoken to, and nothing else. rustls's own
    /// store makes room for 32 servers of 8 tickets each, about 15 KB before the first ticket and 39 KB once full
    /// (measured); we speak to one server, and a ticket is used once, so one is enough: the connection that spends it
    /// brings the next. A second connection opened while the first is up (a long recording's chunks) makes a full
    /// handshake, as every connection did before. TLS 1.2 sessions are not kept (chatgpt.com speaks TLS 1.3).
    #[derive(Debug, Default)]
    pub(super) struct LastTicket(Mutex<Option<Server>>);

    #[derive(Debug)]
    struct Server {
        name: ServerName<'static>,
        kx_hint: Option<NamedGroup>,
        ticket: Option<Tls13ClientSessionValue>,
    }

    impl LastTicket {
        /// The entry for `name`, replacing another server's.
        fn with(&self, name: ServerName<'static>, f: impl FnOnce(&mut Server)) {
            let mut s = self.0.lock().unwrap_or_else(|p| p.into_inner());
            match &mut *s {
                Some(e) if e.name == name => f(e),
                _ => f(s.insert(Server { name, kx_hint: None, ticket: None })),
            }
        }

        fn read<T>(&self, name: &ServerName<'_>, f: impl FnOnce(&mut Server) -> Option<T>) -> Option<T> {
            match &mut *self.0.lock().unwrap_or_else(|p| p.into_inner()) {
                Some(e) if e.name == *name => f(e),
                _ => None,
            }
        }
    }

    impl ClientSessionStore for LastTicket {
        fn set_kx_hint(&self, name: ServerName<'static>, group: NamedGroup) {
            self.with(name, |e| e.kx_hint = Some(group));
        }

        fn kx_hint(&self, name: &ServerName<'_>) -> Option<NamedGroup> {
            self.read(name, |e| e.kx_hint)
        }

        fn set_tls12_session(&self, _: ServerName<'static>, _: Tls12ClientSessionValue) {}

        fn tls12_session(&self, _: &ServerName<'_>) -> Option<Tls12ClientSessionValue> {
            None
        }

        fn remove_tls12_session(&self, _: &ServerName<'static>) {}

        fn insert_tls13_ticket(&self, name: ServerName<'static>, ticket: Tls13ClientSessionValue) {
            self.with(name, |e| e.ticket = Some(ticket));
        }

        fn take_tls13_ticket(&self, name: &ServerName<'static>) -> Option<Tls13ClientSessionValue> {
            self.read(name, |e| e.ticket.take())
        }
    }

    /// Handshakes that resumed a session (test builds only).
    #[cfg(test)]
    pub(super) static RESUMED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    /// ureq's `RustlsConnector` with [`CONFIG`] in place of the config it would build per request.
    #[derive(Debug)]
    pub(super) struct Resuming;

    impl<In: Transport> Connector<In> for Resuming {
        type Out = Either<In, Tls>;

        fn connect(&self, details: &ConnectionDetails, chained: Option<In>) -> Result<Option<Self::Out>, ureq::Error> {
            let Some(transport) = chained else { return Ok(None) };
            if !details.needs_tls() || transport.is_tls() {
                return Ok(Some(Either::A(transport)));
            }
            let host = details.uri.host().unwrap_or_default();
            let host = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
            let name = rustls::pki_types::ServerName::try_from(host.to_string()).map_err(|_| ureq::Error::Tls("invalid server name"))?;
            let mut conn = rustls::ClientConnection::new(Arc::clone(&CONFIG), name)?;
            let mut sock = TransportAdapter::new(transport.boxed(), details.current_time.clone());
            sock.set_timeout(remaining(details));
            conn.complete_io(&mut sock)?;
            #[cfg(test)]
            if conn.handshake_kind() == Some(rustls::HandshakeKind::Resumed) {
                RESUMED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            let buffers = LazyBuffers::new(details.config.input_buffer_size(), details.config.output_buffer_size());
            Ok(Some(Either::B(Tls { buffers, stream: rustls::StreamOwned { conn, sock } })))
        }
    }

    /// The connection's time budget less what the TCP connect used, as ureq's own TLS step counts it (its
    /// `set_timeout_at` is private to ureq).
    fn remaining(details: &ConnectionDetails) -> NextTimeout {
        use ureq::unversioned::transport::time::{Duration, Instant};
        let mut t = details.timeout;
        if let (Duration::Exact(budget), Instant::Exact(start), Instant::Exact(now)) = (t.after, details.now, (details.current_time)()) {
            t.after = Duration::Exact(budget.saturating_sub(now.saturating_duration_since(start)));
        }
        t
    }

    /// A TLS connection as ureq's `RustlsTransport` is one.
    pub(super) struct Tls {
        buffers: LazyBuffers,
        stream: rustls::StreamOwned<rustls::ClientConnection, TransportAdapter>,
    }

    impl std::fmt::Debug for Tls {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("Tls").field("chained", &self.stream.sock.inner()).finish()
        }
    }

    impl Transport for Tls {
        fn buffers(&mut self) -> &mut dyn Buffers {
            &mut self.buffers
        }

        fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
            self.stream.get_mut().set_timeout(timeout);
            let output = &self.buffers.output()[..amount];
            self.stream.write_all(output)?;
            Ok(())
        }

        fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
            self.stream.get_mut().set_timeout(timeout);
            let input = self.buffers.input_append_buf();
            let amount = self.stream.read(input)?;
            self.buffers.input_appended(amount);
            Ok(amount > 0)
        }

        fn is_open(&mut self) -> bool {
            self.stream.get_mut().get_mut().is_open()
        }

        fn is_tls(&self) -> bool {
            true
        }
    }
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

/// The local engine's model download (dictation-core's `local_asr::download::Fetch`, feature `local-asr`): a GET from
/// byte `from` through an agent of its own (a download outlives the shared agent's idle time), redirects followed (the
/// model host answers a pinned URL with a redirect to its storage), the body streamed to the caller, never held. The
/// connection and the start of the answer are bounded (10 s, 60 s) and the whole body by 4 h (ureq has no idle limit per
/// read, so a stalled connection ends there at the latest; the part is kept and the next download resumes it); the
/// caller's cancel stops the body between reads.
#[cfg(feature = "local-asr")]
impl dictation_core::local_asr::download::Fetch for Ureq {
    fn get(&self, url: &str, from: u64) -> Result<(u16, Box<dyn Read + '_>), String> {
        let agent = new_agent();
        let mut req = agent.get(url).config().timeout_recv_response(Some(Duration::from_secs(60))).timeout_recv_body(Some(Duration::from_secs(4 * 3600))).build();
        if from > 0 {
            req = req.header("Range", format!("bytes={from}-"));
        }
        let resp = req.call().map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        Ok((status, Box::new(resp.into_body().into_reader())))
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

    /// The second connection through a config with our ticket store resumes the first one's TLS session (no
    /// certificate sent), and the store keeps one server's ticket: another server's replaces it. Against a local rustls
    /// server; the client accepts any certificate and signature, since the test is about the tickets.
    #[test]
    fn a_second_connection_resumes_the_first_ones_tls_session() {
        use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
        use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
        #[derive(Debug)]
        struct AnyCert;
        impl ServerCertVerifier for AnyCert {
            fn verify_server_cert(&self, _: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime) -> Result<ServerCertVerified, rustls::Error> {
                Ok(ServerCertVerified::assertion())
            }
            fn verify_tls12_signature(&self, _: &[u8], _: &CertificateDer<'_>, _: &rustls::DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
                Ok(HandshakeSignatureValid::assertion())
            }
            fn verify_tls13_signature(&self, _: &[u8], _: &CertificateDer<'_>, _: &rustls::DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
                Ok(HandshakeSignatureValid::assertion())
            }
            fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
                vec![rustls::SignatureScheme::ED25519]
            }
        }
        /// Signs with zeros: the client above checks no signature, so the test needs no key.
        #[derive(Debug)]
        struct Unsigned;
        impl rustls::sign::SigningKey for Unsigned {
            fn choose_scheme(&self, offered: &[rustls::SignatureScheme]) -> Option<Box<dyn rustls::sign::Signer>> {
                offered.contains(&rustls::SignatureScheme::ED25519).then(|| Box::new(Unsigned) as Box<dyn rustls::sign::Signer>)
            }
            fn algorithm(&self) -> rustls::SignatureAlgorithm {
                rustls::SignatureAlgorithm::ED25519
            }
        }
        impl rustls::sign::Signer for Unsigned {
            fn sign(&self, _: &[u8]) -> Result<Vec<u8>, rustls::Error> {
                Ok(vec![0; 64])
            }
            fn scheme(&self) -> rustls::SignatureScheme {
                rustls::SignatureScheme::ED25519
            }
        }
        let certified = rustls::sign::CertifiedKey::new(vec![CertificateDer::from(vec![0x30, 0x00])], Arc::new(Unsigned));
        // X25519 only: a rustls server ranks P-384 first and would answer our X25519 share with a HelloRetryRequest.
        let mut only_x25519 = (*crypto()).clone();
        only_x25519.kx_groups.truncate(1);
        let server = Arc::new(
            rustls::ServerConfig::builder_with_provider(Arc::new(only_x25519))
                .with_protocol_versions(&[&rustls::version::TLS13])
                .unwrap()
                .with_no_client_auth()
                .with_cert_resolver(Arc::new(rustls::sign::SingleCertAndKey::from(certified))),
        );
        let mut client = rustls::ClientConfig::builder_with_provider(crypto())
            .with_protocol_versions(rustls::ALL_VERSIONS)
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyCert))
            .with_no_client_auth();
        client.resumption = tls::resumption();
        let client = Arc::new(client);

        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let Ok(mut s) = s else { return };
                let mut c = rustls::ServerConnection::new(Arc::clone(&server)).unwrap();
                while c.is_handshaking() {
                    if c.complete_io(&mut s).is_err() {
                        break;
                    }
                }
                let _ = c.writer().write_all(b"ok");
                c.send_close_notify();
                let _ = c.complete_io(&mut s);
            }
        });
        let connect = |name: &str| {
            let mut s = std::net::TcpStream::connect(addr).unwrap();
            let mut c = rustls::ClientConnection::new(Arc::clone(&client), ServerName::try_from(name.to_string()).unwrap()).unwrap();
            let mut body = Vec::new();
            rustls::Stream::new(&mut c, &mut s).read_to_end(&mut body).unwrap();
            assert_eq!(body, b"ok");
            c.handshake_kind().unwrap()
        };
        use rustls::HandshakeKind::{Full, Resumed};
        assert_eq!(connect("a.test"), Full);
        assert_eq!(connect("a.test"), Resumed, "the first session's ticket was kept");
        assert_eq!(connect("a.test"), Resumed, "the resumed session brought the next ticket");
        assert_eq!(connect("b.test"), Full);
        assert_eq!(connect("a.test"), Full, "another server's ticket replaced the first one's");
    }

    /// Live, by hand (`cargo test … -- --ignored`): two dictation jobs, each with its own agent, one request each to
    /// chatgpt.com; the second job's handshake resumes the first one's session.
    #[test]
    #[ignore = "reaches chatgpt.com"]
    fn live_a_second_dictation_resumes_the_first_ones_tls_session() {
        let url = "https://chatgpt.com/cdn-cgi/trace";
        let before = tls::RESUMED.load(Ordering::SeqCst);
        let (s1, _) = Abort::new().run(|| Ureq.get(url, &[], 15)).unwrap();
        let (s2, _) = Abort::new().run(|| Ureq.get(url, &[], 15)).unwrap();
        assert_eq!((s1, s2), (200, 200));
        assert_eq!(tls::RESUMED.load(Ordering::SeqCst) - before, 1, "the second job's agent resumed the first one's session");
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
