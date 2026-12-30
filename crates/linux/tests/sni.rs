//! The tray item (`dictation_linux::sni`, item 184) against a mock StatusNotifierWatcher and a mock host on a private
//! session bus, both zbus 5's full connection and object server (another implementation than the item's own socket):
//! the registration, every property a host reads (types included), a click asking for the menu, the change signals,
//! and registering again when the watcher comes back (a panel restart).
//!
//! Run under `dbus-run-session -- cargo test -p dictation-linux --test sni` (vm.sh test-linux does). Without a
//! session bus each test is skipped and prints SKIPPED; with DICTATION_REQUIRE_SESSION_BUS set it fails instead.
#![cfg(target_os = "linux")]

use zbus5 as zbus;
use dictation_core::tray::Status;
use dictation_linux::dbus::Conn;
use dictation_linux::sni::{self, Event, Look};
use std::collections::HashMap;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;
use zbus::blocking::Connection;
use zbus::zvariant::OwnedValue;

fn bus() -> bool {
    if dictation_core::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some() {
        return true;
    }
    let test = std::thread::current().name().unwrap_or("a tray test").to_string();
    if dictation_core::env::var_os("DICTATION_REQUIRE_SESSION_BUS").is_some_and(|v| !v.is_empty()) {
        panic!("{test}: no session bus (DBUS_SESSION_BUS_ADDRESS), and DICTATION_REQUIRE_SESSION_BUS is set");
    }
    eprintln!("SKIPPED {test}: no session bus, nothing checked (run under dbus-run-session)");
    false
}

/// The tests share the watcher's well-known name: one at a time.
static ONE: Mutex<()> = Mutex::new(());

struct Watcher(Arc<Mutex<Vec<String>>>);

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    fn register_status_notifier_item(&self, service: String) {
        self.0.lock().unwrap().push(service);
    }
}

fn watcher(seen: &Arc<Mutex<Vec<String>>>) -> Connection {
    zbus::blocking::connection::Builder::session().unwrap().name(sni::WATCHER).unwrap().serve_at("/StatusNotifierWatcher", Watcher(Arc::clone(seen))).unwrap().build().unwrap()
}

fn wait_for(what: &str, mut ok: impl FnMut() -> bool) {
    for _ in 0..100 {
        if ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    panic!("timed out waiting for {what}");
}

fn look(status: Status, words: &str) -> Look {
    Look { name: "Speak".into(), status, words: words.into() }
}

#[test]
fn the_item_registers_and_answers_a_host() {
    if !bus() {
        return;
    }
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let _w = watcher(&seen);
    let mut c = Conn::session().unwrap();
    assert!(sni::watcher_present(&mut c), "the mock watcher is on the bus");
    let (tx, rx) = mpsc::channel();
    let item = sni::Item::start(c, "dictation", look(Status::Idle, "就绪"), tx, || {}).unwrap();
    wait_for("the registration", || seen.lock().unwrap().contains(&item.name));
    assert!(item.name.starts_with("org.kde.StatusNotifierItem-"), "{}", item.name);

    // The host's reads, as a panel makes them: GetAll, then single properties.
    let host = Connection::session().unwrap();
    let all: HashMap<String, OwnedValue> = host.call_method(Some(item.name.as_str()), sni::ITEM_PATH, Some("org.freedesktop.DBus.Properties"), "GetAll", &(sni::ITEM_IFACE,)).unwrap().body().deserialize().unwrap();
    let s = |k: &str| String::try_from(all.get(k).unwrap_or_else(|| panic!("no {k}")).try_clone().unwrap()).unwrap();
    assert_eq!(s("Category"), "ApplicationStatus");
    assert_eq!(s("Id"), "dictation");
    assert_eq!(s("Title"), "Speak");
    assert_eq!(s("Status"), "Active");
    assert_eq!(bool::try_from(all.get("ItemIsMenu").unwrap().try_clone().unwrap()).unwrap(), false);
    assert!(!all.contains_key("Menu"), "no DBusMenu: the host must call ContextMenu");
    let pix: Vec<(i32, i32, Vec<u8>)> = all.get("IconPixmap").unwrap().try_clone().unwrap().try_into().unwrap();
    assert!(pix.iter().any(|(w, h, d)| *w == 22 && *h == 22 && d.len() == 22 * 22 * 4), "a 22-pixel ARGB icon: {:?}", pix.iter().map(|p| (p.0, p.1, p.2.len())).collect::<Vec<_>>());
    let (_, _, title, words): (String, Vec<(i32, i32, Vec<u8>)>, String, String) = all.get("ToolTip").unwrap().try_clone().unwrap().try_into().unwrap();
    assert_eq!((title.as_str(), words.as_str()), ("Speak", "就绪"));
    let e = host.call_method(Some(item.name.as_str()), sni::ITEM_PATH, Some("org.freedesktop.DBus.Properties"), "Get", &(sni::ITEM_IFACE, "Menu")).unwrap_err();
    assert!(e.to_string().contains("UnknownProperty"), "{e}");
    let xml: String = host.call_method(Some(item.name.as_str()), sni::ITEM_PATH, Some("org.freedesktop.DBus.Introspectable"), "Introspect", &()).unwrap().body().deserialize().unwrap();
    assert!(xml.contains(r#"<method name="ContextMenu">"#), "{xml}");

    // A right click and a left click: the menu at the point.
    host.call_method(Some(item.name.as_str()), sni::ITEM_PATH, Some(sni::ITEM_IFACE), "ContextMenu", &(640i32, 12i32)).unwrap();
    assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), Event::Menu(640, 12));
    host.call_method(Some(item.name.as_str()), sni::ITEM_PATH, Some(sni::ITEM_IFACE), "Activate", &(600i32, 10i32)).unwrap();
    assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), Event::Menu(600, 10));

    // A change: NewIcon and NewToolTip, and the new values read back.
    let rule = zbus::MatchRule::builder().msg_type(zbus::message::Type::Signal).interface(sni::ITEM_IFACE).unwrap().build();
    let mut signals = zbus::blocking::MessageIterator::for_match_rule(rule, &host, Some(16)).unwrap();
    item.set(look(Status::Recording, "录音中"));
    let mut got = Vec::new();
    while got.len() < 3 {
        let m = signals.next().unwrap().unwrap();
        got.push(m.header().member().unwrap().to_string());
    }
    assert_eq!(got, ["NewIcon", "NewStatus", "NewToolTip"]);
    let tip: OwnedValue = host.call_method(Some(item.name.as_str()), sni::ITEM_PATH, Some("org.freedesktop.DBus.Properties"), "Get", &(sni::ITEM_IFACE, "ToolTip")).unwrap().body().deserialize().unwrap();
    let (_, _, _, words): (String, Vec<(i32, i32, Vec<u8>)>, String, String) = tip.try_into().unwrap();
    assert_eq!(words, "录音中");
    // Nothing changed: no signal.
    item.set(look(Status::Recording, "录音中"));
    drop(item);
}

#[test]
fn the_item_registers_again_when_the_watcher_comes_back() {
    if !bus() {
        return;
    }
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let w = watcher(&seen);
    let (tx, rx) = mpsc::channel();
    let item = sni::Item::start(Conn::session().unwrap(), "dictation", look(Status::Idle, ""), tx, || {}).unwrap();
    wait_for("the first registration", || seen.lock().unwrap().len() == 1);
    drop(w);
    assert_eq!(rx.recv_timeout(Duration::from_secs(3)).unwrap(), Event::Host(false), "the watcher went");
    let _w2 = watcher(&seen);
    assert_eq!(rx.recv_timeout(Duration::from_secs(3)).unwrap(), Event::Host(true), "the watcher came back");
    wait_for("the second registration", || seen.lock().unwrap().len() == 2);
    assert_eq!(seen.lock().unwrap()[1], item.name);
}

#[test]
fn no_watcher_is_seen_as_none() {
    if !bus() {
        return;
    }
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    // The previous test's watcher leaves the bus a moment after its test ends; one that stays fails this (3 s).
    wait_for("the bus to have no watcher", || !sni::watcher_present(&mut Conn::session().unwrap()));
}
