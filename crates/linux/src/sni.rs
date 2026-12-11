//! The tray icon on X11 desktops (item 184, `[pill] placement = "tray"`): a StatusNotifierItem
//! (freedesktop's draft, KDE's `org.kde.StatusNotifierItem`), served on our own blocking D-Bus
//! client ([`crate::dbus`], zbus 6's `core`), with no library and no DBusMenu.
//!
//! - The item owns `org.kde.StatusNotifierItem-<pid>-1`, serves `/StatusNotifierItem` and registers
//!   with the watcher (`org.kde.StatusNotifierWatcher.RegisterStatusNotifierItem`); XFCE's panel
//!   (its Status Tray plugin), KDE Plasma, LXQt and others are watchers. When the watcher goes and
//!   comes back (the panel restarted), the item registers again ([`Event::Host`] says so).
//! - Its menu is ours: the item has no `Menu` property, so the host calls `ContextMenu(x, y)` on a
//!   right click and `Activate(x, y)` on a left click ([`Event::Menu`]), and the resident opens the
//!   pill's own X11 menu at that point. A DBusMenu would be a second menu implementation and a
//!   second copy of every item's state.
//! - The icon is dictation-core's (`tray::icon_argb_be`) at a few sizes in `IconPixmap`; the tooltip
//!   is the display name over what the app is doing. A change sends `NewIcon` and `NewToolTip`.
//! - One thread reads the connection; the resident sends the signals from its own thread through
//!   the connection's [`Sender`].
//!
//! Specification: <https://www.freedesktop.org/wiki/Specifications/StatusNotifierItem/StatusNotifierItem/>.

use crate::dbus::{head, Conn, Sender, BUS_NAME};
use dictation_core::tray::Status;
use std::collections::HashMap;
use std::sync::{mpsc, Arc, Mutex};
use zbus::message::Type;
use zbus::Variant;

pub const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
pub const ITEM_PATH: &str = "/StatusNotifierItem";
pub const ITEM_IFACE: &str = "org.kde.StatusNotifierItem";
const PROPS: &str = "org.freedesktop.DBus.Properties";
/// The pixmap sizes offered: hosts pick the nearest (XFCE's panel asks at its row height).
const SIZES: [u32; 4] = [16, 22, 32, 48];

/// What the host asked for, for the resident.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A click (left: `Activate`, right: `ContextMenu`): the menu at this point, in root coordinates.
    Menu(i32, i32),
    /// The watcher is there (registered, or registered again after it came back) or gone.
    Host(bool),
}

/// What the item shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Look {
    /// The app's display name: the item's `Title` and the tooltip's title.
    pub name: String,
    pub status: Status,
    /// The tooltip's second line (what the app is doing, in the seat's language).
    pub words: String,
}

/// Whether a watcher (a tray host) is on the session bus now.
pub fn watcher_present(conn: &mut Conn) -> bool {
    conn.call(BUS_NAME, "/org/freedesktop/DBus", BUS_NAME, "NameHasOwner", &(WATCHER,)).ok().and_then(|m| m.body().deserialize::<bool>().ok()).unwrap_or(false)
}

const INTROSPECTION: &str = r#"<!DOCTYPE node PUBLIC "-//freedesktop//DTD D-BUS Object Introspection 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd">
<node>
  <interface name="org.kde.StatusNotifierItem">
    <property name="Category" type="s" access="read"/>
    <property name="Id" type="s" access="read"/>
    <property name="Title" type="s" access="read"/>
    <property name="Status" type="s" access="read"/>
    <property name="WindowId" type="i" access="read"/>
    <property name="IconName" type="s" access="read"/>
    <property name="IconPixmap" type="a(iiay)" access="read"/>
    <property name="ToolTip" type="(sa(iiay)ss)" access="read"/>
    <property name="ItemIsMenu" type="b" access="read"/>
    <method name="Activate"><arg type="i" direction="in" name="x"/><arg type="i" direction="in" name="y"/></method>
    <method name="SecondaryActivate"><arg type="i" direction="in" name="x"/><arg type="i" direction="in" name="y"/></method>
    <method name="ContextMenu"><arg type="i" direction="in" name="x"/><arg type="i" direction="in" name="y"/></method>
    <method name="Scroll"><arg type="i" direction="in" name="delta"/><arg type="s" direction="in" name="orientation"/></method>
    <signal name="NewTitle"/>
    <signal name="NewIcon"/>
    <signal name="NewToolTip"/>
    <signal name="NewStatus"><arg type="s" name="status"/></signal>
  </interface>
  <interface name="org.freedesktop.DBus.Properties">
    <method name="Get"><arg type="s" direction="in" name="interface"/><arg type="s" direction="in" name="property"/><arg type="v" direction="out" name="value"/></method>
    <method name="GetAll"><arg type="s" direction="in" name="interface"/><arg type="a{sv}" direction="out" name="properties"/></method>
  </interface>
  <interface name="org.freedesktop.DBus.Introspectable"><method name="Introspect"><arg type="s" direction="out" name="xml"/></method></interface>
  <interface name="org.freedesktop.DBus.Peer"><method name="Ping"/></interface>
</node>"#;

type Pixmap = (i32, i32, Vec<u8>);

/// The item's `Status`: Active always (Passive lets a host hide it, and between dictations it is
/// the app), NeedsAttention for a failure.
fn status_word(s: Status) -> &'static str {
    if s == Status::Failed { "NeedsAttention" } else { "Active" }
}

fn pixmaps(s: Status) -> Vec<Pixmap> {
    SIZES.iter().map(|&n| (n as i32, n as i32, dictation_core::tray::icon_argb_be(s, n))).collect()
}

/// One property's value, None for a name the item does not have (`Menu` among them, on purpose).
fn property(name: &str, id: &str, look: &Look) -> Option<Variant<'static>> {
    Some(match name {
        "Category" => Variant::from("ApplicationStatus"),
        "Id" => Variant::from(id.to_string()),
        "Title" => Variant::from(look.name.clone()),
        "Status" => Variant::from(status_word(look.status)),
        "WindowId" => Variant::from(0i32),
        "IconName" => Variant::from(""),
        "IconPixmap" => Variant::from(pixmaps(look.status)),
        "ToolTip" => Variant::from((String::new(), pixmaps(look.status), look.name.clone(), look.words.clone())),
        "ItemIsMenu" => Variant::from(false),
        _ => return None,
    })
}

const NAMES: [&str; 9] = ["Category", "Id", "Title", "Status", "WindowId", "IconName", "IconPixmap", "ToolTip", "ItemIsMenu"];

/// One method call to the item: its reply, and what the resident should do.
fn serve(out: &Sender, m: &zbus::Message, id: &str, look: &Mutex<Look>, tx: &mpsc::Sender<Event>, wake: &(dyn Fn() + Send + Sync)) -> Result<(), String> {
    let h = head(m);
    let look = look.lock().unwrap_or_else(|e| e.into_inner()).clone();
    match (h.path.as_str(), h.interface.as_str(), h.member.as_str()) {
        (ITEM_PATH, ITEM_IFACE | "", "Activate" | "ContextMenu" | "SecondaryActivate") => match m.body().deserialize::<(i32, i32)>() {
            Ok((x, y)) => {
                // The middle button (SecondaryActivate) opens the menu too: every click has one meaning.
                let _ = tx.send(Event::Menu(x, y));
                wake();
                out.reply(m, &())
            }
            Err(e) => out.reply_error(m, "org.freedesktop.DBus.Error.InvalidArgs", &e.to_string()),
        },
        (ITEM_PATH, ITEM_IFACE | "", "Scroll") => out.reply(m, &()),
        (ITEM_PATH, PROPS | "", "Get") => match m.body().deserialize::<(String, String)>() {
            Ok((iface, name)) if iface == ITEM_IFACE => match property(&name, id, &look) {
                Some(v) => out.reply(m, &(v,)),
                None => out.reply_error(m, "org.freedesktop.DBus.Error.UnknownProperty", &format!("no property {name}")),
            },
            Ok((iface, _)) => out.reply_error(m, "org.freedesktop.DBus.Error.UnknownInterface", &format!("no interface {iface}")),
            Err(e) => out.reply_error(m, "org.freedesktop.DBus.Error.InvalidArgs", &e.to_string()),
        },
        (ITEM_PATH, PROPS | "", "GetAll") => {
            let all: HashMap<&str, Variant> = match m.body().deserialize::<String>() {
                Ok(iface) if iface == ITEM_IFACE => NAMES.iter().filter_map(|n| property(n, id, &look).map(|v| (*n, v))).collect(),
                _ => HashMap::new(),
            };
            out.reply(m, &(all,))
        }
        (_, "org.freedesktop.DBus.Introspectable" | "", "Introspect") => out.reply(m, &(INTROSPECTION,)),
        (_, "org.freedesktop.DBus.Peer" | "", "Ping") => out.reply(m, &()),
        _ => out.reply_error(m, "org.freedesktop.DBus.Error.UnknownMethod", &format!("no method {}.{} at {}", h.interface, h.member, h.path)),
    }
}

/// Asks the watcher to show the item, without waiting for its answer: a watcher may read the item's
/// properties before it answers, and the item's only reader would be the one waiting (a 25 s stall
/// at the start, or after a panel restart). The answer arrives later and is ignored.
fn register(out: &Sender, name: &str) -> Result<(), String> {
    let m = zbus::Message::method_call(WATCHER_PATH, "RegisterStatusNotifierItem").destination(WATCHER).interface(WATCHER).build(&(name,)).map_err(|e| format!("RegisterStatusNotifierItem: {e}"))?;
    out.send(&m).map_err(|e| format!("RegisterStatusNotifierItem: {e}"))
}

/// The item while it is shown; dropped, it leaves the tray (the connection ends, and with it the name).
pub struct Item {
    out: Sender,
    look: Arc<Mutex<Look>>,
    /// The bus name the watcher knows the item by.
    pub name: String,
}

impl Item {
    /// Owns the item's name, registers it with the watcher and serves it from a thread of its own;
    /// clicks and the host's comings and goings go to `tx` (then `wake`).
    pub fn start(mut conn: Conn, id: &str, look: Look, tx: mpsc::Sender<Event>, wake: impl Fn() + Send + Sync + 'static) -> Result<Item, String> {
        let name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
        conn.request_name(&name)?;
        conn.add_match(&format!("type='signal',sender='{BUS_NAME}',interface='{BUS_NAME}',member='NameOwnerChanged',arg0='{WATCHER}'"))?;
        let look = Arc::new(Mutex::new(look));
        let (mut reader, out) = conn.split();
        register(&out, &name)?;
        let (replies, shared, id, me) = (out.clone(), Arc::clone(&look), id.to_string(), name.clone());
        std::thread::Builder::new()
            .name("tray-item".into())
            .spawn(move || loop {
                match reader.next_message() {
                    Ok(m) if m.message_type() == Type::MethodCall => {
                        let _ = serve(&replies, &m, &id, &shared, &tx, &wake);
                    }
                    Ok(m) if m.message_type() == Type::Signal && head(&m).member == "NameOwnerChanged" => {
                        // (name, old owner, new owner): a new owner is a watcher that (re)started.
                        if let Ok((_, _, new)) = m.body().deserialize::<(String, String, String)>() {
                            let back = !new.is_empty() && register(&replies, &me).is_ok();
                            let _ = tx.send(Event::Host(back));
                            wake();
                        }
                    }
                    Ok(_) => {}
                    Err(e) if reader.is_broken() => {
                        eprintln!("the tray item: {e}; it is gone from the tray until a restart");
                        let _ = tx.send(Event::Host(false));
                        wake();
                        return;
                    }
                    Err(_) => {}
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Item { out, look, name })
    }

    /// The item follows the app: the host is told what changed (nothing when nothing did).
    pub fn set(&self, look: Look) {
        let old = {
            let mut g = self.look.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::replace(&mut *g, look.clone())
        };
        if old.status != look.status {
            let _ = self.out.signal(ITEM_PATH, ITEM_IFACE, "NewIcon", &());
            let _ = self.out.signal(ITEM_PATH, ITEM_IFACE, "NewStatus", &(status_word(look.status),));
        }
        if old.name != look.name {
            let _ = self.out.signal(ITEM_PATH, ITEM_IFACE, "NewTitle", &());
        }
        if old != look {
            let _ = self.out.signal(ITEM_PATH, ITEM_IFACE, "NewToolTip", &());
        }
    }
}

impl Drop for Item {
    fn drop(&mut self) {
        self.out.shutdown();
    }
}
