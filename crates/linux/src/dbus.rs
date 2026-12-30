//! A small blocking D-Bus client on zbus 6's `core` feature (2026-12-02): the messages, their encoding and the
//! authentication commands come from zbus, the socket is ours. zbus 6.6.0 added the feature "the D-Bus API that needs
//! no connection, for programs that do their own I/O" (its release notes), and this is that program: one Unix socket,
//! read and written by blocking calls, with no async runtime, executor thread or thread pool behind it.
//!
//! Why (measured 2026-12-02): zbus 5 with `blocking-api` and `async-io`
//! brought 67 crates into the Linux build, about a fifth of the static binary's code, and was the clean build's critical
//! path; and it started a `blocking` worker at every connection, whose 1.7.0 release woke the idle GNOME daemon twice
//! a second (the `=1.6.2` pin this replaced). What the daemon needs from D-Bus is small: method calls with their
//! replies, signals matched by a rule, signals sent, a well-known name and one served interface. That is this file.
//!
//! The shape: a [`Conn`] is used by one thread at a time. [`Conn::call`] sends a call and reads until its reply,
//! keeping every other message it reads meanwhile for [`Conn::next_message`], so a signal that arrives before the reply it
//! follows (a portal's `Response`) is not lost. A served interface splits the connection with [`Conn::split`]: one
//! thread reads the calls, and any thread sends replies and signals through the cloneable [`Sender`].

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use zbus::connection::handshake::{AuthMechanism, Command};
use zbus::message::{Flags, Type};
use zbus::{DynamicType, Message};

/// How long a method call waits for its reply: the reference implementation's default (libdbus,
/// `_DBUS_DEFAULT_TIMEOUT_VALUE`, 25 s).
pub const CALL_TIMEOUT: Duration = Duration::from_secs(25);

pub const BUS_NAME: &str = "org.freedesktop.DBus";
const BUS_PATH: &str = "/org/freedesktop/DBus";

/// One connection to a message bus, authenticated and named (`Hello` answered).
pub struct Conn {
    r: BufReader<UnixStream>,
    w: Arc<Mutex<UnixStream>>,
    unique: String,
    kept: VecDeque<Message>,
    /// A read failed part-way through a message (a timeout, the bus gone): the socket's framing is lost, so every
    /// later read fails too, rather than taking a message from the middle of one.
    broken: bool,
}

/// At most this many messages set aside by [`Conn::call`] for [`Conn::next_message`]; a connection that never reads them (the
/// Secret Service's: the bus's `NameAcquired`) drops the oldest beyond it.
const KEPT_MAX: usize = 64;

/// The writing half of a connection, for replies and signals from any thread.
#[derive(Clone)]
pub struct Sender {
    w: Arc<Mutex<UnixStream>>,
}

fn err(what: &str, e: impl std::fmt::Display) -> String {
    format!("{what}: {e}")
}

/// The socket path of a bus address (`unix:path=…` or, on Linux, `unix:abstract=…`), the first one of a `;` list
/// this client can use. Values are percent-decoded as the specification requires.
fn connect_address(address: &str) -> Result<UnixStream, String> {
    let mut last = format!("no usable address in {address:?}");
    for one in address.split(';').filter(|a| !a.is_empty()) {
        let Some(rest) = one.strip_prefix("unix:") else {
            last = format!("unsupported transport in {one:?}");
            continue;
        };
        for kv in rest.split(',') {
            let Some((k, v)) = kv.split_once('=') else { continue };
            let v = unescape(v);
            let r = match k {
                "path" => UnixStream::connect(&v),
                "abstract" => {
                    use std::os::linux::net::SocketAddrExt;
                    std::os::unix::net::SocketAddr::from_abstract_name(v.as_bytes()).and_then(|a| UnixStream::connect_addr(&a))
                }
                _ => continue,
            };
            match r {
                Ok(s) => return Ok(s),
                Err(e) => last = err(one, e),
            }
        }
    }
    Err(last)
}

/// The address encoding's `%xx` escapes (two hex digits; anything else is kept as it is).
fn unescape(v: &str) -> String {
    let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let b = v.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push(h << 4 | l);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl Conn {
    /// The session bus: `DBUS_SESSION_BUS_ADDRESS`, else `$XDG_RUNTIME_DIR/bus` (what libdbus and zbus fall back to).
    pub fn session() -> Result<Conn, String> {
        match dictation_core::env::var_os("DBUS_SESSION_BUS_ADDRESS").filter(|v| !v.is_empty()) {
            Some(a) => Conn::open(&a.to_string_lossy()),
            None => {
                let run = dictation_core::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()).ok_or("no DBUS_SESSION_BUS_ADDRESS and no XDG_RUNTIME_DIR")?;
                let path = std::path::Path::new(&run).join("bus");
                let s = UnixStream::connect(&path).map_err(|e| err(&path.display().to_string(), e))?;
                Conn::start(s)
            }
        }
    }

    /// Connect to `address`, authenticate as this user (EXTERNAL) and say `Hello`.
    pub fn open(address: &str) -> Result<Conn, String> {
        Conn::start(connect_address(address)?)
    }

    fn start(s: UnixStream) -> Result<Conn, String> {
        s.set_read_timeout(Some(CALL_TIMEOUT)).map_err(|e| err("socket", e))?;
        let mut w = s.try_clone().map_err(|e| err("socket", e))?;
        let mut r = BufReader::new(s);
        // The handshake (zbus::connection::handshake): a 0 byte, AUTH EXTERNAL with our uid in ASCII decimal, OK, BEGIN.
        let uid = unsafe { libc::geteuid() }.to_string().into_bytes();
        let auth = Command::Auth(Some(AuthMechanism::External), Some(uid));
        w.write_all(format!("\0{auth}\r\n").as_bytes()).map_err(|e| err("auth", e))?;
        let mut line = String::new();
        r.read_line(&mut line).map_err(|e| err("auth", e))?;
        match line.trim_end().parse::<Command>() {
            Ok(Command::Ok(_)) => {}
            Ok(other) => return Err(format!("the bus refused the authentication: {other}")),
            Err(e) => return Err(format!("the bus answered {line:?}: {e}")),
        }
        w.write_all(format!("{}\r\n", Command::Begin).as_bytes()).map_err(|e| err("auth", e))?;
        let mut c = Conn { r, w: Arc::new(Mutex::new(w)), unique: String::new(), kept: VecDeque::new(), broken: false };
        let hello = c.call(BUS_NAME, BUS_PATH, BUS_NAME, "Hello", &())?;
        c.unique = hello.body().deserialize::<String>().map_err(|e| err("Hello", e))?;
        Ok(c)
    }

    /// This connection's unique name (`:1.42`).
    pub fn unique_name(&self) -> &str {
        &self.unique
    }

    pub fn sender(&self) -> Sender {
        Sender { w: Arc::clone(&self.w) }
    }

    /// Read one message from the socket, as long as it takes when `wait` is None.
    /// Whether the connection is gone (the bus closed it, or a read failed part-way through a message).
    pub fn is_broken(&self) -> bool {
        self.broken
    }

    /// Read one message from the socket, waiting at most `wait` for its first byte (for ever when None). A wait that
    /// ends before any byte, or a whole message zbus cannot decode, is an error that leaves the connection usable;
    /// the bus closing it, or a failure inside a message, breaks it.
    fn read(&mut self, wait: Option<Duration>) -> Result<Message, String> {
        if self.broken {
            return Err("the bus connection broke earlier".into());
        }
        self.r.get_ref().set_read_timeout(wait).map_err(|e| err("socket", e))?;
        match self.r.fill_buf() {
            Ok([]) => {
                self.broken = true;
                return Err("the bus closed the connection".into());
            }
            Ok(_) => {}
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut | std::io::ErrorKind::Interrupted) => return Err(err("no message from the bus in time", e)),
            Err(e) => {
                self.broken = true;
                return Err(err("the bus connection", e));
            }
        }
        // A message has begun: the rest of it follows without a wait of its own.
        self.r.get_ref().set_read_timeout(Some(CALL_TIMEOUT)).map_err(|e| err("socket", e))?;
        // The fixed part of the header gives the whole message's length (zbus::message::PrimaryHeader).
        let mut bytes = vec![0u8; 16];
        let whole = self.r.read_exact(&mut bytes).map_err(|e| err("the bus connection", e)).and_then(|()| {
            let (_, len) = zbus::message::PrimaryHeader::parse_with_len(&bytes).map_err(|e| err("a message header from the bus", e))?;
            bytes.resize(len, 0);
            self.r.read_exact(&mut bytes[16..]).map_err(|e| err("the bus connection", e))
        });
        if let Err(e) = whole {
            self.broken = true;
            return Err(e);
        }
        // No file descriptors were negotiated, so a message never carries one.
        Message::from_parts(bytes, &mut Vec::new()).map_err(|e| err("a message from the bus", e))
    }

    /// The socket, for a caller's own `poll` (the accessibility bridge joins the windows' event loops this way).
    pub fn fd(&self) -> std::os::fd::RawFd {
        use std::os::fd::AsRawFd;
        self.r.get_ref().as_raw_fd()
    }

    /// Whether a message is already read: kept by a call, or in the read buffer, where `poll` cannot see it.
    pub fn pending(&self) -> bool {
        !self.kept.is_empty() || !self.r.buffer().is_empty()
    }

    /// Whether [`Conn::try_message`] has something to give now: [`Conn::pending`], or bytes on the socket.
    pub fn ready(&self) -> bool {
        if self.pending() {
            return true;
        }
        if self.broken {
            return false;
        }
        let mut p = libc::pollfd { fd: self.fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one pollfd on our own socket, no wait.
        unsafe { libc::poll(&mut p, 1, 0) > 0 }
    }

    /// The next message when one is there ([`Conn::ready`]), else None; never waits for a message that has not begun.
    /// The bus closing the connection is an error.
    pub fn try_message(&mut self) -> Result<Option<Message>, String> {
        if let Some(m) = self.kept.pop_front() {
            return Ok(Some(m));
        }
        if !self.ready() {
            return Ok(None);
        }
        self.read(Some(Duration::from_millis(50))).map(Some)
    }

    /// The next message: one kept by an earlier [`Conn::call`] first, then the socket's, waiting for ever.
    pub fn next_message(&mut self) -> Result<Message, String> {
        match self.kept.pop_front() {
            Some(m) => Ok(m),
            None => self.read(None),
        }
    }

    /// Send a method call and wait for its reply (an error reply is an `Err` with its name and message).
    pub fn call<B: serde::Serialize + DynamicType>(&mut self, destination: &str, path: &str, interface: &str, member: &str, body: &B) -> Result<Message, String> {
        let what = format!("{interface}.{member}");
        let m = Message::method_call(path, member).destination(destination).interface(interface).build(body).map_err(|e| err(&what, e))?;
        let serial = m.primary_header().serial_num();
        self.sender().send(&m).map_err(|e| err(&what, e))?;
        let deadline = std::time::Instant::now() + CALL_TIMEOUT;
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Err(format!("{what}: no reply in {} s", CALL_TIMEOUT.as_secs()));
            }
            let r = match self.read(Some(left)) {
                Ok(r) => r,
                Err(e) if self.broken => return Err(err(&what, e)),
                // The wait ended (the deadline above says so), or zbus refused a message: any program on the bus can
                // send one, and it must not fail a call it has nothing to do with (2026-12-29). A refused reply names
                // no call we can trust, so its call ends at the deadline, as with a service that never answers.
                Err(_) => continue,
            };
            let h = r.header();
            if h.reply_serial() != Some(serial) || !matches!(r.message_type(), Type::MethodReturn | Type::Error) {
                drop(h);
                if self.kept.len() == KEPT_MAX {
                    self.kept.pop_front();
                }
                self.kept.push_back(r);
                continue;
            }
            if r.message_type() == Type::Error {
                let name = h.error_name().map(|n| n.to_string()).unwrap_or_default();
                let text = r.body().deserialize::<String>().unwrap_or_default();
                return Err(format!("{what}: {name}: {text}"));
            }
            drop(h);
            return Ok(r);
        }
    }

    /// Ask the bus for the signals `rule` matches (`type='signal',interface='…',…`).
    pub fn add_match(&mut self, rule: &str) -> Result<(), String> {
        self.call(BUS_NAME, BUS_PATH, BUS_NAME, "AddMatch", &(rule,)).map(|_| ())
    }

    /// Own a well-known name, never queued behind another owner (DBUS_NAME_FLAG_DO_NOT_QUEUE): Err when it is taken.
    pub fn request_name(&mut self, name: &str) -> Result<(), String> {
        let r = self.call(BUS_NAME, BUS_PATH, BUS_NAME, "RequestName", &(name, 4u32))?;
        match r.body().deserialize::<u32>().map_err(|e| err("RequestName", e))? {
            1 | 4 => Ok(()), // the primary owner now, or already
            n => Err(format!("the name {name} is taken (RequestName answered {n})")),
        }
    }

    /// Split into the reading connection (for one thread) and its sender; the kept messages stay with the reader.
    pub fn split(self) -> (Conn, Sender) {
        let s = self.sender();
        (self, s)
    }
}

impl Sender {
    /// End the connection both ways: the reading thread's next read returns, and the bus releases every name the
    /// connection owned.
    pub fn shutdown(&self) {
        let w = self.w.lock().unwrap_or_else(|e| e.into_inner());
        let _ = w.shutdown(std::net::Shutdown::Both);
    }

    pub fn send(&self, m: &Message) -> std::io::Result<()> {
        // One message at a time on the socket, whole: the lock covers the write of all its bytes.
        let mut w = self.w.lock().unwrap_or_else(|e| e.into_inner());
        w.write_all(m.data().bytes())
    }

    /// Send a signal (to every connection whose match rule takes it).
    pub fn signal<B: serde::Serialize + DynamicType>(&self, path: &str, interface: &str, member: &str, body: &B) -> Result<(), String> {
        let what = format!("{interface}.{member}");
        let m = Message::signal(path, interface, member).build(body).map_err(|e| err(&what, e))?;
        self.send(&m).map_err(|e| err(&what, e))
    }

    /// Answer a method call, unless its caller asked for no reply.
    pub fn reply<B: serde::Serialize + DynamicType>(&self, call: &Message, body: &B) -> Result<(), String> {
        if call.primary_header().flags().contains(Flags::NO_REPLY_EXPECTED) {
            return Ok(());
        }
        let m = Message::method_return(&call.header()).build(body).map_err(|e| err("reply", e))?;
        self.send(&m).map_err(|e| err("reply", e))
    }

    /// Answer a method call with an error (`org.freedesktop.DBus.Error.UnknownMethod` and the like).
    pub fn reply_error(&self, call: &Message, name: &str, text: &str) -> Result<(), String> {
        if call.primary_header().flags().contains(Flags::NO_REPLY_EXPECTED) {
            return Ok(());
        }
        let m = Message::error(&call.header(), name).build(&(text,)).map_err(|e| err("error reply", e))?;
        self.send(&m).map_err(|e| err("error reply", e))
    }
}

/// The parts of a message's header the callers match on, as owned strings (empty when absent).
pub struct Head {
    pub kind: Type,
    pub path: String,
    pub interface: String,
    pub member: String,
}

pub fn head(m: &Message) -> Head {
    let h = m.header();
    Head {
        kind: m.message_type(),
        path: h.path().map(|p| p.to_string()).unwrap_or_default(),
        interface: h.interface().map(|i| i.to_string()).unwrap_or_default(),
        member: h.member().map(|n| n.to_string()).unwrap_or_default(),
    }
}

/// A bus of the tests' own on a socket in a scratch folder: a real dbus-daemon would not pass on a message zbus refuses.
#[cfg(test)]
pub(crate) mod fake_bus {
    use super::*;
    use std::os::unix::net::UnixListener;

    /// The bus's end of one connection, after the handshake and `Hello`.
    pub struct Peer {
        r: BufReader<UnixStream>,
    }

    /// Our connection to a fresh fake bus, and the bus's end of it.
    pub fn connect(name: &str) -> (Conn, Peer) {
        let dir = std::env::temp_dir().join(format!("dictation-fake-bus-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bus");
        let _ = std::fs::remove_file(&path);
        let l = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let mut p = Peer { r: BufReader::new(s) };
            let mut line = String::new();
            p.r.read_line(&mut line).unwrap();
            assert!(line.starts_with("\0AUTH EXTERNAL"), "{line:?}");
            p.r.get_mut().write_all(b"OK 0123456789abcdef0123456789abcdef\r\n").unwrap();
            line.clear();
            p.r.read_line(&mut line).unwrap();
            assert_eq!(line, "BEGIN\r\n");
            let hello = p.next();
            p.answer(&hello, &":1.7");
            p
        });
        let c = Conn::open(&format!("unix:path={}", path.display())).unwrap();
        let p = server.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        (c, p)
    }

    impl Peer {
        pub fn next(&mut self) -> Message {
            let mut b = vec![0u8; 16];
            self.r.read_exact(&mut b).unwrap();
            let (_, len) = zbus::message::PrimaryHeader::parse_with_len(&b).unwrap();
            b.resize(len, 0);
            self.r.read_exact(&mut b[16..]).unwrap();
            Message::from_parts(b, &mut Vec::new()).unwrap()
        }

        pub fn send(&mut self, m: &Message) {
            self.r.get_mut().write_all(m.data().bytes()).unwrap();
        }

        pub fn answer<B: serde::Serialize + DynamicType>(&mut self, call: &Message, body: &B) {
            self.send(&Message::method_return(&call.header()).build(body).unwrap());
        }

        /// A whole message whose length is right and which zbus refuses: a signal with one more header field, of the
        /// code 0, which the specification calls invalid.
        pub fn send_refused(&mut self) {
            let m = Message::signal("/a", "a.b", "C").build(&()).unwrap();
            let whole = m.data().bytes();
            // The header fields' length is the u32 at 12, the fields follow, padded to 8 (this machine's byte order).
            let end = 16 + u32::from_ne_bytes(whole[12..16].try_into().unwrap()) as usize;
            let mut b = whole[..end].to_vec();
            b.resize(end.next_multiple_of(8), 0);
            b.extend([0, 1, b'u', 0]); // the code, then a variant: its signature "u", its value
            b.extend(7u32.to_ne_bytes());
            let fields = (b.len() - 16) as u32;
            b[12..16].copy_from_slice(&fields.to_ne_bytes());
            assert!(Message::from_parts(b.clone(), &mut Vec::new()).is_err(), "zbus takes this message now: the tests need another");
            self.r.get_mut().write_all(&b).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A message zbus refuses, from any program on the bus, does not fail a call that waits for its reply.
    #[test]
    fn a_refused_message_does_not_fail_a_waiting_call() {
        let (mut c, mut bus) = fake_bus::connect("call");
        let server = std::thread::spawn(move || {
            let call = bus.next();
            bus.send_refused();
            bus.answer(&call, &42u32);
            bus
        });
        let r = c.call("a.b", "/a", "a.b", "Ask", &()).expect("the reply after the refused message");
        assert_eq!(r.body().deserialize::<u32>().unwrap(), 42);
        assert!(!c.is_broken());
        drop(server.join().unwrap());
        assert!(c.call("a.b", "/a", "a.b", "Ask", &()).is_err(), "a closed connection still fails a call at once");
    }

    #[test]
    fn an_address_is_unescaped() {
        assert_eq!(unescape("/run/user/1000/bus"), "/run/user/1000/bus");
        assert_eq!(unescape("/tmp/a%20b%2c"), "/tmp/a b,");
        assert_eq!(unescape("/tmp/x%2"), "/tmp/x%2");
        // Only two hex digits make an escape; a non-ASCII byte after % is kept, never a panic.
        assert_eq!(unescape("/tmp/a%+f"), "/tmp/a%+f");
        assert_eq!(unescape("/tmp/a%aé/bus"), "/tmp/a%aé/bus");
    }

    #[test]
    fn no_bus_at_the_address_is_an_error() {
        assert!(Conn::open("unix:path=/nonexistent/dbus-test-socket").is_err());
        assert!(Conn::open("tcp:host=localhost,port=1").is_err());
    }
}
