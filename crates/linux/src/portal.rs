//! GNOME on Wayland, the daemon's half:
//! the desktop portal's GlobalShortcuts (the hotkey without a Shell extension, GNOME 48+), and
//! the D-Bus service the GNOME Shell extension talks to (it owns the pill and the paste, the
//! only place on GNOME that knows the focused window). Both behind small ports, so the resident
//! does not care which one it got, and both tested against a mock portal on a private bus
//! (`tests/portal.rs`), because no GNOME session runs where the tests do.
//!
//! GlobalShortcuts needs an app id for a program outside a sandbox ("An app id is required",
//! xdg-desktop-portal 1.21.1's global-shortcuts.c, PR #197): the host Registry's `Register`
//! comes first, with the basename of an installed `.desktop` file. Then `CreateSession` and
//! `BindShortcuts`, each answered by a `Response` signal on its own Request object, and from
//! then on `Activated` / `Deactivated` for each press and release.

use crate::dbus::{head, Conn, Sender};
use std::collections::HashMap;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;
use zbus::message::Type;
use zbus::{DynamicType, ObjectPath, OwnedObjectPath, OwnedVariant, Variant};

pub const PORTAL_BUS: &str = "org.freedesktop.portal.Desktop";
pub const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
pub const APP_ID: &str = "com.vanjobber.dictation";

/// A press or release of a bound shortcut.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shortcut {
    Activated(String),
    Deactivated(String),
}

/// The token a request is answered on: /org/freedesktop/portal/desktop/request/<sender>/<token>.
fn request_path(conn: &Conn, token: &str) -> String {
    let sender = conn.unique_name().trim_start_matches(':').replace('.', "_");
    format!("{PORTAL_PATH}/request/{sender}/{token}")
}

/// Call a portal method that answers with a Request, and wait for its Response's results.
fn request(conn: &mut Conn, iface: &str, method: &str, token: &str, body: &(impl serde::Serialize + DynamicType)) -> Result<HashMap<String, OwnedVariant>, String> {
    let path = request_path(conn, token);
    // Subscribe before the call, so the answer cannot come first.
    conn.add_match(&format!("type='signal',interface='org.freedesktop.portal.Request',member='Response',path='{path}'"))?;
    conn.call(PORTAL_BUS, PORTAL_PATH, iface, method, body)?;
    // The person may have a dialog to answer first, so no time limit, as before.
    let m = loop {
        let m = match conn.next_message() {
            Ok(m) => m,
            Err(e) if conn.is_broken() => return Err(format!("the portal never answered: {e}")),
            Err(_) => continue, // a message zbus refuses, from anyone on the bus: not the answer
        };
        let h = head(&m);
        if h.kind == Type::Signal && h.interface == "org.freedesktop.portal.Request" && h.member == "Response" && h.path == path {
            break m;
        }
    };
    let (code, results): (u32, HashMap<String, OwnedVariant>) = m.body().deserialize().map_err(|e| e.to_string())?;
    match code {
        0 => Ok(results),
        1 => Err(format!("{method}: the person declined")),
        c => Err(format!("{method}: the portal answered {c}")),
    }
}

fn token(n: &str) -> String {
    format!("inkwire_{n}_{}", std::process::id())
}

/// The GlobalShortcuts portal: register the app id, create a session, bind the shortcuts (id,
/// description, preferred trigger such as "SHIFT+LOGO+F23" for the Copilot key), then hand every
/// press and release to `on` from a thread of its own. Returns once the shortcuts are bound.
pub fn global_shortcuts(mut conn: Conn, shortcuts: &[(&str, &str, &str)], on: impl Fn(Shortcut) + Send + 'static) -> Result<std::thread::JoinHandle<()>, String> {
    let reg: HashMap<&str, Variant> = HashMap::new();
    conn.call(PORTAL_BUS, PORTAL_PATH, "org.freedesktop.host.portal.Registry", "Register", &(APP_ID, reg))?;
    let t = token("session");
    let mut opts: HashMap<&str, Variant> = HashMap::new();
    opts.insert("handle_token", Variant::from(token("create")));
    opts.insert("session_handle_token", Variant::from(t.clone()));
    let created = request(&mut conn, "org.freedesktop.portal.GlobalShortcuts", "CreateSession", &token("create"), &(opts,))?;
    let session: OwnedObjectPath = created.get("session_handle").and_then(|v| String::try_from(v.try_clone().ok()?).ok()).and_then(|s| OwnedObjectPath::try_from(s).ok()).ok_or("CreateSession gave no session_handle")?;
    let list: Vec<(&str, HashMap<&str, Variant>)> = shortcuts.iter().map(|(id, desc, trigger)| (*id, HashMap::from([("description", Variant::from(*desc)), ("preferred_trigger", Variant::from(*trigger))]))).collect();
    let mut bopts: HashMap<&str, Variant> = HashMap::new();
    bopts.insert("handle_token", Variant::from(token("bind")));
    let s_ref: ObjectPath = session.as_ref();
    request(&mut conn, "org.freedesktop.portal.GlobalShortcuts", "BindShortcuts", &token("bind"), &(s_ref, list, "", bopts))?;
    conn.add_match("type='signal',interface='org.freedesktop.portal.GlobalShortcuts'")?;
    let session_s = session.as_str().to_string();
    std::thread::Builder::new()
        .name("global-shortcuts".into())
        .spawn(move || {
            // Until the bus connection ends; a message zbus cannot decode is skipped.
            loop {
                let m = match conn.next_message() {
                    Ok(m) => m,
                    Err(e) if conn.is_broken() => {
                        eprintln!("global shortcuts: {e}; the portal's hotkeys stop until a restart");
                        return;
                    }
                    Err(_) => continue,
                };
                let h = head(&m);
                if h.kind != Type::Signal || h.interface != "org.freedesktop.portal.GlobalShortcuts" {
                    continue;
                }
                let Ok((s, id, _t, _o)) = m.body().deserialize::<(OwnedObjectPath, String, u64, HashMap<String, OwnedVariant>)>() else { continue };
                if s.as_str() != session_s {
                    continue;
                }
                match h.member.as_str() {
                    "Activated" => on(Shortcut::Activated(id)),
                    "Deactivated" => on(Shortcut::Deactivated(id)),
                    _ => {}
                }
            }
        })
        .map_err(|e| e.to_string())
}

// ── The service the Shell extension calls ─────────────────────────────────────────────────────

pub const SERVICE: &str = "com.vanjobber.dictation";
pub const SERVICE_PATH: &str = "/com/vanjobber/dictation";
pub const SERVICE_IFACE: &str = "com.vanjobber.dictation1";

/// What the extension asked for.
#[derive(Debug, Clone)]
pub enum Request {
    /// The hotkey: start, or stop with this side ("polished" or "raw").
    Tap(String),
    Cancel,
    /// The paste the daemon asked for with `Deliver(job, text)` is done (or failed).
    Delivered { job: u64, ok: bool, error: String },
    /// The daemon's state as JSON (the same document as `<seat> --status`).
    Status(mpsc::Sender<String>),
}

impl PartialEq for Request {
    /// Two Status requests are equal whoever waits for the answer (for tests).
    fn eq(&self, o: &Self) -> bool {
        match (self, o) {
            (Request::Tap(a), Request::Tap(b)) => a == b,
            (Request::Cancel, Request::Cancel) | (Request::Status(_), Request::Status(_)) => true,
            (Request::Delivered { job: a, ok: b, error: c }, Request::Delivered { job: x, ok: y, error: z }) => a == x && b == y && c == z,
            _ => false,
        }
    }
}

/// The introspection data a caller may ask for (`org.freedesktop.DBus.Introspectable`), the interface the extension
/// declares in its own copy (`linux/gnome-extension/…/extension.js`).
const INTROSPECTION: &str = r#"<!DOCTYPE node PUBLIC "-//freedesktop//DTD D-BUS Object Introspection 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd">
<node>
  <interface name="com.vanjobber.dictation1">
    <method name="Tap"><arg type="s" direction="in" name="side"/></method>
    <method name="Cancel"/>
    <method name="Delivered"><arg type="t" direction="in" name="job"/><arg type="b" direction="in" name="ok"/><arg type="s" direction="in" name="error"/></method>
    <method name="Status"><arg type="s" direction="out" name="json"/></method>
    <method name="Placement"><arg type="s" direction="out" name="placement"/></method>
    <method name="DeviceKeys"><arg type="as" direction="out" name="keys"/></method>
    <signal name="Deliver"><arg type="t" name="job"/><arg type="s" name="text"/></signal>
    <signal name="State"><arg type="s" name="state"/><arg type="s" name="message"/></signal>
    <signal name="DeviceKeys"><arg type="as" name="keys"/></signal>
  </interface>
  <interface name="org.freedesktop.DBus.Introspectable"><method name="Introspect"><arg type="s" direction="out" name="xml"/></method></interface>
  <interface name="org.freedesktop.DBus.Properties"><method name="GetAll"><arg type="s" direction="in" name="interface"/><arg type="a{sv}" direction="out" name="properties"/></method></interface>
  <interface name="org.freedesktop.DBus.Peer"><method name="Ping"/></interface>
</node>"#;

/// One method call to the service: the request it makes, if any, sent to `tx` (then `wake`), and the reply.
fn serve(out: &Sender, m: &zbus::Message, tx: &mpsc::Sender<Request>, wake: &(dyn Fn() + Send + Sync), placement: &Mutex<String>, device_keys: &Mutex<Vec<String>>) -> Result<(), String> {
    let h = head(m);
    let send = |r: Request| {
        let _ = tx.send(r);
        wake();
    };
    // A call may leave out its interface (the specification allows it): take the one that has the method.
    let iface = match (h.interface.as_str(), h.member.as_str()) {
        ("", "Tap" | "Cancel" | "Delivered" | "Status" | "Placement" | "DeviceKeys") => SERVICE_IFACE,
        ("", "Introspect") => "org.freedesktop.DBus.Introspectable",
        ("", "GetAll") => "org.freedesktop.DBus.Properties",
        ("", "Ping" | "GetMachineId") => "org.freedesktop.DBus.Peer",
        (i, _) => i,
    };
    match (h.path.as_str(), iface, h.member.as_str()) {
        (SERVICE_PATH, SERVICE_IFACE, "Tap") => match m.body().deserialize::<String>() {
            Ok(side) => {
                send(Request::Tap(side));
                out.reply(m, &())
            }
            Err(e) => out.reply_error(m, "org.freedesktop.DBus.Error.InvalidArgs", &e.to_string()),
        },
        (SERVICE_PATH, SERVICE_IFACE, "Cancel") => {
            send(Request::Cancel);
            out.reply(m, &())
        }
        (SERVICE_PATH, SERVICE_IFACE, "Delivered") => match m.body().deserialize::<(u64, bool, String)>() {
            Ok((job, ok, error)) => {
                send(Request::Delivered { job, ok, error });
                out.reply(m, &())
            }
            Err(e) => out.reply_error(m, "org.freedesktop.DBus.Error.InvalidArgs", &e.to_string()),
        },
        (SERVICE_PATH, SERVICE_IFACE, "Status") => {
            let (stx, srx) = mpsc::channel();
            send(Request::Status(stx));
            let json = srx.recv_timeout(Duration::from_secs(2)).unwrap_or_else(|_| "{}".into());
            out.reply(m, &(json,))
        }
        // `[pill] placement` in effect (item 184): in "tray" the extension keeps its indicator in the
        // top bar between dictations, as the tray icon elsewhere.
        (SERVICE_PATH, SERVICE_IFACE, "Placement") => {
            let p = placement.lock().unwrap_or_else(|e| e.into_inner()).clone();
            out.reply(m, &(p,))
        }
        // The spare keys (prog1..prog4) of the enabled device profiles (item 474): the extension binds these and no
        // other. Every profile is off by default, so out of the box this is empty and GNOME binds no device key.
        (SERVICE_PATH, SERVICE_IFACE, "DeviceKeys") => {
            let k = device_keys.lock().unwrap_or_else(|e| e.into_inner()).clone();
            out.reply(m, &(k,))
        }
        (SERVICE_PATH, "org.freedesktop.DBus.Introspectable", "Introspect") => out.reply(m, &(INTROSPECTION,)),
        // GDBusProxy asks for the properties when it is made; the interface has none.
        (SERVICE_PATH, "org.freedesktop.DBus.Properties", "GetAll") => out.reply(m, &(HashMap::<&str, Variant>::new(),)),
        (_, "org.freedesktop.DBus.Peer", "Ping") => out.reply(m, &()),
        (_, "org.freedesktop.DBus.Peer", "GetMachineId") => match zbus::fdo::machine_id() {
            Ok(id) => out.reply(m, &(id,)),
            Err(e) => out.reply_error(m, "org.freedesktop.DBus.Error.Failed", &e.to_string()),
        },
        _ => out.reply_error(m, "org.freedesktop.DBus.Error.UnknownMethod", &format!("no method {}.{} at {}", h.interface, h.member, h.path)),
    }
}

/// The daemon's end: owns the name, serves the interface from a thread of its own; requests go to `tx` (and `wake`
/// is called, so a poll(2) loop notices), signals go out with [`Service::deliver`] and [`Service::state`].
pub struct Service {
    out: Sender,
    placement: Arc<Mutex<String>>,
    device_keys: Arc<Mutex<Vec<String>>>,
}

impl Service {
    pub fn start(conn: Conn, tx: mpsc::Sender<Request>, wake: impl Fn() + Send + Sync + 'static) -> Result<Service, String> {
        Service::start_placed(conn, "front", tx, wake)
    }

    /// [`Service::start`] with the placement in effect already set: the extension asks `Placement`
    /// the moment the name has an owner, so it must be right before the name is taken (a later
    /// [`Service::set_placement`] raced it: the GNOME test machine's tray showed no microphone).
    pub fn start_placed(mut conn: Conn, placement: &str, tx: mpsc::Sender<Request>, wake: impl Fn() + Send + Sync + 'static) -> Result<Service, String> {
        conn.request_name(SERVICE)?;
        let (mut reader, out) = conn.split();
        let replies = out.clone();
        let placement = Arc::new(Mutex::new(placement.to_string()));
        let shared = Arc::clone(&placement);
        let device_keys = Arc::new(Mutex::new(Vec::new()));
        let keys_shared = Arc::clone(&device_keys);
        std::thread::Builder::new()
            .name("dbus-service".into())
            .spawn(move || {
                // Until the bus connection ends (or the service is dropped). Signals and replies addressed to us need
                // no answer; a message zbus cannot decode is skipped.
                loop {
                    match reader.next_message() {
                        Ok(m) if m.message_type() == Type::MethodCall => {
                            let _ = serve(&replies, &m, &tx, &wake, &shared, &keys_shared);
                        }
                        Ok(_) => {}
                        Err(e) if reader.is_broken() => {
                            eprintln!("the D-Bus service: {e}; the extension cannot reach the daemon until a restart");
                            return;
                        }
                        Err(_) => {}
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Service { out, placement, device_keys })
    }

    /// The placement in effect, which `Placement` answers (as given to [`Service::start_placed`]).
    pub fn set_placement(&self, placement: &str) {
        *self.placement.lock().unwrap_or_else(|e| e.into_inner()) = placement.to_string();
    }

    /// The enabled device profiles' spare keys (`prog1`..`prog4`), which `DeviceKeys` answers; a change is signalled
    /// (`DeviceKeys`), so the extension binds exactly these. True when they changed.
    pub fn set_device_keys(&self, keys: &[String]) -> bool {
        let mut k = self.device_keys.lock().unwrap_or_else(|e| e.into_inner());
        if k.as_slice() == keys {
            return false;
        }
        *k = keys.to_vec();
        drop(k);
        let _ = self.out.signal(SERVICE_PATH, SERVICE_IFACE, "DeviceKeys", &(keys.to_vec(),));
        true
    }

    /// Ask the extension to paste `text` where the person is typing; it answers `Delivered`.
    pub fn deliver(&self, job: u64, text: &str) -> Result<(), String> {
        self.out.signal(SERVICE_PATH, SERVICE_IFACE, "Deliver", &(job, text))
    }

    /// The pill's state for the extension's indicator ("recording", "transcribing", ... and a
    /// message: a failure's words, a recording's seconds).
    pub fn state(&self, state: &str, message: &str) -> Result<(), String> {
        self.out.signal(SERVICE_PATH, SERVICE_IFACE, "State", &(state, message))
    }
}

impl Drop for Service {
    /// The connection ends with the service: its thread returns and the name is free again.
    fn drop(&mut self) {
        self.out.shutdown();
    }
}

/// The FileChooser portal's folder picker (the pill menu's "Settings folder…", run in its own
/// process by `dictation pick-folder`): the chosen folder, None when the person cancelled. An error
/// when no portal answers (the caller falls back to zenity or kdialog).
pub fn choose_folder(conn: &mut Conn, title: &str, start: Option<&std::path::Path>) -> Result<Option<std::path::PathBuf>, String> {
    let t = token("folder");
    let mut opts: HashMap<&str, Variant> = HashMap::new();
    opts.insert("handle_token", Variant::from(t.clone()));
    opts.insert("directory", Variant::from(true));
    opts.insert("modal", Variant::from(true));
    if let Some(s) = start {
        use std::os::unix::ffi::OsStrExt;
        let mut b = s.as_os_str().as_bytes().to_vec();
        b.push(0); // the portal takes a NUL-terminated byte string
        opts.insert("current_folder", Variant::from(b));
    }
    let results = match request(conn, "org.freedesktop.portal.FileChooser", "OpenFile", &t, &("", title, opts)) {
        Ok(r) => r,
        Err(e) if e.contains("declined") => return Ok(None),
        Err(e) => return Err(e),
    };
    let uris: Vec<String> = results.get("uris").and_then(|v| Vec::<String>::try_from(v.try_clone().ok()?).ok()).unwrap_or_default();
    Ok(uris.first().and_then(|u| file_uri_path(u)))
}

/// `file:///a%20b` → `/a b`; None for any other scheme.
pub fn file_uri_path(uri: &str) -> Option<std::path::PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let rest = uri.strip_prefix("file://")?;
    let rest = &rest[rest.find('/')?..]; // a host part ("file://localhost/x") is dropped
    let b = rest.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).ok()?, 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    Some(std::path::PathBuf::from(std::ffi::OsString::from_vec(out)))
}

#[cfg(test)]
mod folder_uri_tests {
    #[test]
    fn a_file_uri_becomes_its_path() {
        assert_eq!(super::file_uri_path("file:///home/example/My%20Settings").unwrap(), std::path::PathBuf::from("/home/example/My Settings"));
        assert_eq!(super::file_uri_path("file://localhost/srv/x").unwrap(), std::path::PathBuf::from("/srv/x"));
        assert_eq!(super::file_uri_path("https://example.com/x"), None);
        assert_eq!(super::file_uri_path("file:///a%2").unwrap(), std::path::PathBuf::from("/a%2"));
    }
}
