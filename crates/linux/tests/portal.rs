//! The GNOME path's D-Bus code against a mock desktop portal on a private session bus: the
//! host Registry, GlobalShortcuts (CreateSession, BindShortcuts, each answered by a Response on
//! its Request path; then Activated/Deactivated), and the daemon's own service the Shell
//! extension calls (Tap, Delivered, Status; the Deliver and State signals).
//!
//! Needs a bus no desktop uses: run under `dbus-run-session -- cargo test -p dictation-linux --test
//! portal` (a Linux gate does, with DICTATION_REQUIRE_SESSION_BUS=1). Without a session bus each test is skipped
//! and prints SKIPPED on stderr; with DICTATION_REQUIRE_SESSION_BUS set it fails instead.
//!
//! The daemon's side is `dictation_linux::dbus` (zbus 6's encoding, our own socket, 2026-12-02); the portal and the
//! extension here are zbus 5's full connection, object server and proxies, so the two ends are different
//! implementations meeting on a real dbus-daemon.
#![cfg(target_os = "linux")]

use zbus5 as zbus;
use dictation_linux::dbus::Conn;

use dictation_linux::portal::{self, Request, Shortcut};
use std::collections::HashMap;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;
use zbus::blocking::Connection;
use zbus::zvariant::{OwnedObjectPath, OwnedValue};

#[derive(Default, Clone)]
struct Seen {
    app_ids: Arc<Mutex<Vec<String>>>,
    bound: Arc<Mutex<Vec<(String, String)>>>,
}

fn respond_later(path: String, results: HashMap<&'static str, zbus::zvariant::Value<'static>>) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        let c = Connection::session().unwrap();
        c.emit_signal(None::<&str>, path.as_str(), "org.freedesktop.portal.Request", "Response", &(0u32, results)).unwrap();
    });
}

fn request_path(hdr: &zbus::message::Header<'_>, token: &str) -> String {
    let sender = hdr.sender().unwrap().as_str().trim_start_matches(':').replace('.', "_");
    format!("{}/request/{sender}/{token}", portal::PORTAL_PATH)
}

struct Registry(Seen);
#[zbus::interface(name = "org.freedesktop.host.portal.Registry")]
impl Registry {
    fn register(&self, app_id: &str, _options: HashMap<String, OwnedValue>) {
        self.0.app_ids.lock().unwrap().push(app_id.to_string());
    }
}

struct Shortcuts(Seen);
#[zbus::interface(name = "org.freedesktop.portal.GlobalShortcuts")]
impl Shortcuts {
    fn create_session(&self, options: HashMap<String, OwnedValue>, #[zbus(header)] hdr: zbus::message::Header<'_>) -> zbus::fdo::Result<OwnedObjectPath> {
        // An unsandboxed caller without a registered app id is refused, as xdg-desktop-portal does.
        if self.0.app_ids.lock().unwrap().is_empty() {
            return Err(zbus::fdo::Error::Failed("An app id is required".into()));
        }
        let token: String = options.get("handle_token").and_then(|v| String::try_from(v.try_clone().ok()?).ok()).unwrap();
        let st: String = options.get("session_handle_token").and_then(|v| String::try_from(v.try_clone().ok()?).ok()).unwrap();
        let path = request_path(&hdr, &token);
        respond_later(path.clone(), HashMap::from([("session_handle", zbus::zvariant::Value::from(format!("{}/session/x/{st}", portal::PORTAL_PATH)))]));
        Ok(OwnedObjectPath::try_from(path).unwrap())
    }
    fn bind_shortcuts(&self, _session: OwnedObjectPath, shortcuts: Vec<(String, HashMap<String, OwnedValue>)>, _parent: &str, options: HashMap<String, OwnedValue>, #[zbus(header)] hdr: zbus::message::Header<'_>) -> OwnedObjectPath {
        for (id, o) in shortcuts {
            let trig = o.get("preferred_trigger").and_then(|v| String::try_from(v.try_clone().ok()?).ok()).unwrap_or_default();
            self.0.bound.lock().unwrap().push((id, trig));
        }
        let token: String = options.get("handle_token").and_then(|v| String::try_from(v.try_clone().ok()?).ok()).unwrap();
        let path = request_path(&hdr, &token);
        respond_later(path.clone(), HashMap::new());
        OwnedObjectPath::try_from(path).unwrap()
    }
}

/// The tests that own the service's well-known name run one at a time (cargo runs tests in parallel threads).
static NAME: Mutex<()> = Mutex::new(());

/// Whether there is a session bus to test on. Without one each test is skipped, and says so on the real stderr (not
/// `eprintln!`, which the test harness swallows for a passing test), so a Linux run with no bus (a bare
/// `cargo test`, build-bench's case D) never reads as coverage. Under DICTATION_REQUIRE_SESSION_BUS (set where the suite must run, such as a
/// Linux gate) a missing bus fails the test instead.
fn bus() -> bool {
    if dictation_core::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some() {
        return true;
    }
    let test = std::thread::current().name().unwrap_or("a portal test").to_string();
    if dictation_core::env::var_os("DICTATION_REQUIRE_SESSION_BUS").is_some_and(|v| !v.is_empty()) {
        panic!("{test}: no session bus (DBUS_SESSION_BUS_ADDRESS), and DICTATION_REQUIRE_SESSION_BUS is set");
    }
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "SKIPPED {test}: no session bus, nothing checked (run under dbus-run-session)");
    false
}

#[test]
fn global_shortcuts_register_bind_and_deliver_presses() {
    if !bus() {
        return;
    }
    let seen = Seen::default();
    let _portal = zbus::blocking::connection::Builder::session()
        .unwrap()
        .name(portal::PORTAL_BUS)
        .unwrap()
        .serve_at(portal::PORTAL_PATH, Registry(seen.clone()))
        .unwrap()
        .serve_at(portal::PORTAL_PATH, Shortcuts(seen.clone()))
        .unwrap()
        .build()
        .unwrap();
    let (tx, rx) = mpsc::channel();
    let client = Conn::session().unwrap();
    portal::global_shortcuts(client, &[("dictate", "Start or stop a dictation", "SHIFT+LOGO+F23")], move |s| tx.send(s).unwrap()).unwrap();
    assert_eq!(*seen.app_ids.lock().unwrap(), vec![portal::APP_ID.to_string()]);
    assert_eq!(*seen.bound.lock().unwrap(), vec![("dictate".to_string(), "SHIFT+LOGO+F23".to_string())]);
    // The portal reports a press and a release of the Copilot key.
    let session = format!("{}/session/x/inkwire_session_{}", portal::PORTAL_PATH, std::process::id());
    let c = Connection::session().unwrap();
    let none: HashMap<&str, zbus::zvariant::Value> = HashMap::new();
    let s = zbus::zvariant::ObjectPath::try_from(session.as_str()).unwrap();
    c.emit_signal(None::<&str>, portal::PORTAL_PATH, "org.freedesktop.portal.GlobalShortcuts", "Activated", &(&s, "dictate", 1u64, &none)).unwrap();
    c.emit_signal(None::<&str>, portal::PORTAL_PATH, "org.freedesktop.portal.GlobalShortcuts", "Deactivated", &(&s, "dictate", 2u64, &none)).unwrap();
    // Another session's press is not ours.
    let other = zbus::zvariant::ObjectPath::try_from("/org/freedesktop/portal/desktop/session/x/other").unwrap();
    c.emit_signal(None::<&str>, portal::PORTAL_PATH, "org.freedesktop.portal.GlobalShortcuts", "Activated", &(&other, "dictate", 3u64, &none)).unwrap();
    assert_eq!(rx.recv_timeout(Duration::from_secs(3)).unwrap(), Shortcut::Activated("dictate".into()));
    assert_eq!(rx.recv_timeout(Duration::from_secs(3)).unwrap(), Shortcut::Deactivated("dictate".into()));
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "the other session's press was not delivered");
}

#[test]
fn the_service_takes_the_extensions_calls_and_sends_its_signals() {
    if !bus() {
        return;
    }
    let _one = NAME.lock().unwrap_or_else(|e| e.into_inner());
    let (tx, rx) = mpsc::channel();
    let svc = portal::Service::start(Conn::session().unwrap(), tx, || {}).unwrap();
    // A stand-in for the extension: it subscribes to Deliver, calls Tap and Delivered.
    let ext = Connection::session().unwrap();
    let rule = zbus::MatchRule::builder().msg_type(zbus::message::Type::Signal).interface(portal::SERVICE_IFACE).unwrap().build();
    let mut signals = zbus::blocking::MessageIterator::for_match_rule(rule, &ext, Some(8)).unwrap();
    ext.call_method(Some(portal::SERVICE), portal::SERVICE_PATH, Some(portal::SERVICE_IFACE), "Tap", &("raw",)).unwrap();
    assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), Request::Tap("raw".into()));
    svc.deliver(7, "你好").unwrap();
    let m = signals.next().unwrap().unwrap();
    assert_eq!(m.header().member().unwrap().as_str(), "Deliver");
    assert_eq!(m.body().deserialize::<(u64, String)>().unwrap(), (7, "你好".to_string()));
    svc.state("recording", "0:03").unwrap();
    let m = signals.next().unwrap().unwrap();
    assert_eq!(m.body().deserialize::<(String, String)>().unwrap(), ("recording".to_string(), "0:03".to_string()));
    ext.call_method(Some(portal::SERVICE), portal::SERVICE_PATH, Some(portal::SERVICE_IFACE), "Delivered", &(7u64, true, "")).unwrap();
    assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), Request::Delivered { job: 7, ok: true, error: String::new() });
    // Status is answered by the resident's loop through a channel.
    let t = std::thread::spawn(move || {
        if let Ok(Request::Status(back)) = rx.recv_timeout(Duration::from_secs(2)) {
            back.send(r#"{"state":"idle"}"#.into()).unwrap();
        }
    });
    let reply: String = ext.call_method(Some(portal::SERVICE), portal::SERVICE_PATH, Some(portal::SERVICE_IFACE), "Status", &()).unwrap().body().deserialize().unwrap();
    t.join().unwrap();
    assert_eq!(reply, r#"{"state":"idle"}"#);
    // The placement (item 184): front until the resident says otherwise; the extension asks for it.
    let placement = |ext: &Connection| -> String { ext.call_method(Some(portal::SERVICE), portal::SERVICE_PATH, Some(portal::SERVICE_IFACE), "Placement", &()).unwrap().body().deserialize().unwrap() };
    assert_eq!(placement(&ext), "front");
    svc.set_placement("tray");
    assert_eq!(placement(&ext), "tray");
    // The device keys (item 474): none until the resident says (every profile is off by default), so the extension
    // binds no device key; a change is answered and signalled, an unchanged set is not signalled again.
    let device_keys = |ext: &Connection| -> Vec<String> { ext.call_method(Some(portal::SERVICE), portal::SERVICE_PATH, Some(portal::SERVICE_IFACE), "DeviceKeys", &()).unwrap().body().deserialize().unwrap() };
    assert!(device_keys(&ext).is_empty(), "off by default: no device key");
    assert!(svc.set_device_keys(&["prog1".to_string()]));
    let m = signals.next().unwrap().unwrap();
    assert_eq!(m.header().member().unwrap().as_str(), "DeviceKeys");
    assert_eq!(m.body().deserialize::<(Vec<String>,)>().unwrap().0, vec!["prog1".to_string()]);
    assert_eq!(device_keys(&ext), vec!["prog1".to_string()]);
    assert!(!svc.set_device_keys(&["prog1".to_string()]), "unchanged: no signal");
    assert!(svc.set_device_keys(&[]));
    let m = signals.next().unwrap().unwrap();
    assert!(m.body().deserialize::<(Vec<String>,)>().unwrap().0.is_empty(), "turned off: the extension unbinds");
    assert!(device_keys(&ext).is_empty());
    drop(svc);
    // Started with it: answered from the first call, before anything else runs. (The bus frees the
    // dropped service's name when it sees the connection end: a moment.)
    let mut again = None;
    for _ in 0..40 {
        let (tx, _rx) = mpsc::channel();
        if let Ok(s) = portal::Service::start_placed(Conn::session().unwrap(), "tray", tx, || {}) {
            again = Some(s);
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _svc = again.expect("the name was freed");
    assert_eq!(placement(&ext), "tray");
}

/// What GDBusProxy and other generic callers ask any object: Introspect, the properties (none), Ping; and an unknown
/// method is an error reply, never silence. A second daemon cannot take the name.
#[test]
fn the_service_answers_the_standard_interfaces_and_refuses_the_rest() {
    if !bus() {
        return;
    }
    let _one = NAME.lock().unwrap_or_else(|e| e.into_inner());
    let (tx, _rx) = mpsc::channel();
    let _svc = portal::Service::start(Conn::session().unwrap(), tx, || {}).unwrap();
    let ext = Connection::session().unwrap();
    let xml: String = ext.call_method(Some(portal::SERVICE), portal::SERVICE_PATH, Some("org.freedesktop.DBus.Introspectable"), "Introspect", &()).unwrap().body().deserialize().unwrap();
    assert!(xml.contains(r#"<interface name="com.vanjobber.dictation1">"#) && xml.contains(r#"<signal name="Deliver">"#), "{xml}");
    let props: HashMap<String, OwnedValue> = ext.call_method(Some(portal::SERVICE), portal::SERVICE_PATH, Some("org.freedesktop.DBus.Properties"), "GetAll", &(portal::SERVICE_IFACE,)).unwrap().body().deserialize().unwrap();
    assert!(props.is_empty());
    ext.call_method(Some(portal::SERVICE), portal::SERVICE_PATH, Some("org.freedesktop.DBus.Peer"), "Ping", &()).unwrap();
    let e = ext.call_method(Some(portal::SERVICE), portal::SERVICE_PATH, Some(portal::SERVICE_IFACE), "Nope", &()).unwrap_err();
    assert!(e.to_string().contains("UnknownMethod"), "{e}");
    // A typed proxy, as the extension's makeProxyWrapper is: its Tap arrives through the same path.
    let p = zbus::blocking::Proxy::new(&ext, portal::SERVICE, portal::SERVICE_PATH, portal::SERVICE_IFACE).unwrap();
    p.call_method("Cancel", &()).unwrap();
    let (tx2, _rx2) = mpsc::channel();
    let second = portal::Service::start(Conn::session().unwrap(), tx2, || {});
    assert!(second.is_err(), "a second daemon took the name");
}

/// A notification goes to org.freedesktop.Notifications with the critical urgency hint.
#[test]
fn a_notification_reaches_the_notification_service() {
    if !bus() {
        return;
    }
    type Seen = Arc<Mutex<Vec<(String, String, String, u8)>>>; // app, summary, body, urgency
    struct Notes(Seen);
    #[zbus::interface(name = "org.freedesktop.Notifications")]
    impl Notes {
        #[allow(clippy::too_many_arguments)]
        fn notify(&self, app: String, _replaces: u32, _icon: String, summary: String, body: String, _actions: Vec<String>, hints: HashMap<String, OwnedValue>, _timeout: i32) -> u32 {
            let urgency = hints.get("urgency").and_then(|v| u8::try_from(v).ok()).unwrap_or(0);
            self.0.lock().unwrap().push((app, summary, body, urgency));
            1
        }
    }
    let got = Arc::new(Mutex::new(Vec::new()));
    let _server = zbus::blocking::connection::Builder::session().unwrap().name("org.freedesktop.Notifications").unwrap().serve_at("/org/freedesktop/Notifications", Notes(Arc::clone(&got))).unwrap().build().unwrap();
    dictation_linux::sys::notify("test-app", "启动失败", "body").unwrap();
    assert_eq!(*got.lock().unwrap(), vec![("test-app".to_string(), "启动失败".to_string(), "body".to_string(), 2)]);
}

/// The sign-in store's Secret Service calls against a mock keyring (zbus 5's object server): OpenSession "plain",
/// the default alias, the collection's Locked property, CreateItem with replace, SearchItems, GetSecret and Delete.
/// The real GNOME Keyring is in the GNOME test machine (linux/test/gnome-e2e.sh, `verify.sh signin`).
#[test]
fn the_secret_service_client_writes_reads_and_removes_an_item() {
    if !bus() {
        return;
    }
    use dictation_core::chatgpt::store::{Item, SecretStore};
    use zbus::zvariant::{ObjectPath, Value};
    type Items = Arc<Mutex<Vec<(HashMap<String, String>, Vec<u8>, bool)>>>; // attributes, secret, deleted
    const COLL: &str = "/org/freedesktop/secrets/collection/login";
    struct Svc(Items);
    #[zbus::interface(name = "org.freedesktop.Secret.Service")]
    impl Svc {
        fn open_session(&self, algorithm: &str, _input: OwnedValue) -> zbus::fdo::Result<(OwnedValue, OwnedObjectPath)> {
            if algorithm != "plain" {
                return Err(zbus::fdo::Error::NotSupported(algorithm.into()));
            }
            Ok((OwnedValue::try_from(Value::from("")).unwrap(), OwnedObjectPath::try_from("/org/freedesktop/secrets/session/s1").unwrap()))
        }
        fn read_alias(&self, name: &str) -> OwnedObjectPath {
            OwnedObjectPath::try_from(if name == "default" { COLL } else { "/" }).unwrap()
        }
        fn search_items(&self, attributes: HashMap<String, String>) -> (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) {
            let items = self.0.lock().unwrap();
            let found = items.iter().enumerate().filter(|(_, (a, _, gone))| !gone && attributes.iter().all(|(k, v)| a.get(k) == Some(v))).map(|(i, _)| OwnedObjectPath::try_from(format!("{COLL}/{i}")).unwrap()).collect();
            (found, vec![])
        }
    }
    struct Coll(Items);
    #[zbus::interface(name = "org.freedesktop.Secret.Collection")]
    impl Coll {
        #[zbus(property)]
        fn locked(&self) -> bool {
            false
        }
        fn create_item(&self, properties: HashMap<String, OwnedValue>, item: (OwnedObjectPath, Vec<u8>, Vec<u8>, String), replace: bool) -> (OwnedObjectPath, OwnedObjectPath) {
            let attrs: HashMap<String, String> = properties.get("org.freedesktop.Secret.Item.Attributes").and_then(|v| HashMap::try_from(v.try_clone().ok()?).ok()).unwrap();
            assert!(properties.contains_key("org.freedesktop.Secret.Item.Label"), "every item has a label");
            assert_eq!(item.0.as_str(), "/org/freedesktop/secrets/session/s1", "the secret travels in the session it opened");
            assert_eq!(item.3, "application/json");
            let mut items = self.0.lock().unwrap();
            let i = match items.iter().position(|(a, _, gone)| replace && !gone && *a == attrs) {
                Some(i) => {
                    items[i].1 = item.2;
                    i
                }
                None => {
                    items.push((attrs, item.2, false));
                    items.len() - 1
                }
            };
            (OwnedObjectPath::try_from(format!("{COLL}/{i}")).unwrap(), OwnedObjectPath::try_from("/").unwrap())
        }
    }
    struct It(Items, usize);
    #[zbus::interface(name = "org.freedesktop.Secret.Item")]
    impl It {
        fn get_secret(&self, session: OwnedObjectPath) -> (OwnedObjectPath, Vec<u8>, Vec<u8>, String) {
            (session, vec![], self.0.lock().unwrap()[self.1].1.clone(), "application/json".into())
        }
        fn delete(&self) -> OwnedObjectPath {
            self.0.lock().unwrap()[self.1].2 = true;
            OwnedObjectPath::try_from("/").unwrap()
        }
    }
    let items: Items = Arc::default();
    let mut b = zbus::blocking::connection::Builder::session().unwrap().name("org.freedesktop.secrets").unwrap().serve_at("/org/freedesktop/secrets", Svc(Arc::clone(&items))).unwrap().serve_at(COLL, Coll(Arc::clone(&items))).unwrap();
    // The client writes two applications' items (the rename's) and may read a third: room for each.
    for i in 0..4 {
        let p: ObjectPath = ObjectPath::try_from(format!("{COLL}/{i}")).unwrap();
        b = b.serve_at(p, It(Arc::clone(&items), i)).unwrap();
    }
    let _keyring = b.build().unwrap();
    let ss = dictation_linux::secret_service::SecretService::connect().unwrap();
    assert_eq!(ss.read(Item::Auth).unwrap(), None);
    ss.write(Item::Auth, br#"{"t":1}"#).unwrap();
    // #372 writes the current application's item only (the earlier name is read, never written).
    let written = dictation_linux::secret_service::APPLICATIONS.len();
    assert_eq!(items.lock().unwrap().iter().filter(|(_, _, g)| !g).count(), written, "each written application's item is there");
    assert_eq!(ss.read(Item::Auth).unwrap().as_deref(), Some(&br#"{"t":1}"#[..]));
    ss.write(Item::Auth, br#"{"t":2}"#).unwrap();
    assert_eq!(items.lock().unwrap().len(), written, "a second write replaces, never adds");
    assert_eq!(ss.read(Item::Auth).unwrap().as_deref(), Some(&br#"{"t":2}"#[..]));
    assert_eq!(ss.read(Item::PendingSignIn).unwrap(), None);
    ss.remove(Item::Auth).unwrap();
    assert_eq!(ss.read(Item::Auth).unwrap(), None);
}
