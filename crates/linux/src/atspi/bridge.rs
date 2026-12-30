//! The bridge itself (Linux only): the session-bus watch, the accessibility-bus connection, the answers to a screen
//! reader's calls from the last [`Tree`] of each window, and the events [`diff`] finds. The module docs above say why
//! and what it costs.

use super::*;
use crate::dbus::{head, Conn, Sender};
use std::os::fd::RawFd;
use zbus::message::Type;
use zbus::{ObjectPath, OwnedObjectPath, Variant as Value};
use zbus::Message;

const BUS: &str = "org.a11y.Bus";
const BUS_PATH: &str = "/org/a11y/bus";
const STATUS: &str = "org.a11y.Status";
const PROPS: &str = "org.freedesktop.DBus.Properties";
const REGISTRY: &str = "org.a11y.atspi.Registry";
const ROOT: &str = "/org/a11y/atspi/accessible/root";
const NULL: &str = "/org/a11y/atspi/null";
const PREFIX: &str = "/org/a11y/atspi/accessible/";
const EV_OBJECT: &str = "org.a11y.atspi.Event.Object";
const EV_WINDOW: &str = "org.a11y.atspi.Event.Window";

type Ref = (String, OwnedObjectPath);

fn path(p: &str) -> OwnedObjectPath {
    OwnedObjectPath::try_from(p.to_string()).unwrap_or_else(|_| OwnedObjectPath::try_from(NULL).expect("a valid path"))
}

/// One window the bridge serves.
struct Win {
    id: u32,
    tree: Tree,
    /// key -> object number in the paths (`/org/a11y/atspi/accessible/<n>`), kept for the window's life, so a
    /// screen reader's reference to a button stays valid while the window is redrawn.
    paths: HashMap<String, u32>,
    /// Whether GrabFocus may give it the keyboard (the engine window, the panel); the pill and its menu never.
    focusable: bool,
}

struct Live {
    conn: Conn,
    out: Sender,
    /// The registry's root (the desktop), our application's parent; ("", null) until Embed answers.
    parent: Ref,
    embed_serial: Option<std::num::NonZeroU32>,
    app_id: i32,
}

/// The accessibility layer of one process (module docs).
pub struct Bridge {
    app: String,
    log: fn(&str),
    session: Option<Conn>,
    live: Option<Live>,
    bus_owned: bool,
    enabled: bool,
    screen_reader: bool,
    wins: Vec<Win>,
    next_path: u32,
    requests: Vec<Request>,
    /// `DICTATION_ATSPI=on|off`: on connects whatever the status says (the tests' client sets no status), off
    /// never connects.
    force: Option<bool>,
}

impl Bridge {
    /// The bridge for an application named `app` (the window titles' product name). Watches the session bus; does
    /// nothing more until a screen reader is wanted. Without a session bus it stays inert.
    pub fn new(app: &str, log: fn(&str)) -> Bridge {
        // DICTATION_ATSPI_TRACE=1: every line of the bridge's log on standard error too (the tests' sessions).
        fn trace(m: &str) {
            eprintln!("{m}");
        }
        let log: fn(&str) = if dictation_core::env::var_os("DICTATION_ATSPI_TRACE").is_some_and(|v| v == "1") { trace } else { log };
        let force = match dictation_core::env::var_os("DICTATION_ATSPI").as_deref().and_then(|v| v.to_str()) {
            Some("on") => Some(true),
            Some("off") => Some(false),
            _ => None,
        };
        let mut b = Bridge { app: app.to_string(), log, session: None, live: None, bus_owned: false, enabled: false, screen_reader: false, wins: vec![], next_path: 1, requests: vec![], force };
        if force == Some(false) {
            return b;
        }
        match Conn::session() {
            Ok(mut c) => {
                let watch = c.add_match(&format!("type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0='{BUS}'"));
                let status = c.add_match(&format!("type='signal',interface='{PROPS}',member='PropertiesChanged',path='{BUS_PATH}',arg0='{STATUS}'"));
                if let Err(e) = watch.and(status) {
                    (b.log)(&format!("[a11y] cannot watch for a screen reader: {e}"));
                    return b;
                }
                b.bus_owned = c.call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "NameHasOwner", &(BUS,)).ok().and_then(|m| m.body().deserialize::<bool>().ok()).unwrap_or(false);
                b.session = Some(c);
                if b.bus_owned {
                    b.read_status();
                }
                b.reconcile();
            }
            Err(e) => (b.log)(&format!("[a11y] no session bus, so no screen reader can read these windows: {e}")),
        }
        b
    }

    /// Whether it is connected to the accessibility bus now.
    pub fn live(&self) -> bool {
        self.live.is_some()
    }

    /// The sockets to add to the window's poll (read them with [`Bridge::pump`] when one is readable).
    pub fn fds(&self) -> Vec<RawFd> {
        self.session.iter().map(|c| c.fd()).chain(self.live.iter().map(|l| l.conn.fd())).collect()
    }

    /// Whether messages are already read and waiting (pump before polling again).
    pub fn pending(&self) -> bool {
        self.session.as_ref().is_some_and(|c| c.pending()) || self.live.as_ref().is_some_and(|l| l.conn.pending())
    }

    fn read_status(&mut self) {
        let Some(c) = self.session.as_mut() else { return };
        let get = |c: &mut Conn, name: &str| -> bool {
            let Ok(m) = c.call(BUS, BUS_PATH, PROPS, "Get", &(STATUS, name)) else { return false };
            let body = m.body();
            body.deserialize::<Value>().ok().and_then(|v| bool::try_from(v).ok()).unwrap_or(false)
        };
        self.enabled = get(c, "IsEnabled");
        self.screen_reader = get(c, "ScreenReaderEnabled");
    }

    fn wanted(&self) -> bool {
        match self.force {
            Some(f) => f,
            None => self.bus_owned && (self.enabled || self.screen_reader),
        }
    }

    /// Connects or disconnects to match what is wanted.
    fn reconcile(&mut self) {
        match (self.wanted(), self.live.is_some()) {
            (true, false) => match self.connect() {
                Ok(l) => {
                    (self.log)("[a11y] a screen reader is on: these windows are readable");
                    self.live = Some(l);
                    for i in 0..self.wins.len() {
                        let t = self.wins[i].tree.clone();
                        self.send(self.wins[i].id, &diff(None, Some(&t)));
                    }
                }
                Err(e) => (self.log)(&format!("[a11y] cannot reach the accessibility bus: {e}")),
            },
            (false, true) => {
                (self.log)("[a11y] no screen reader: left the accessibility bus");
                if let Some(l) = self.live.take() {
                    l.out.shutdown();
                }
            }
            _ => {}
        }
    }

    fn connect(&mut self) -> Result<Live, String> {
        let s = self.session.as_mut().ok_or("no session bus")?;
        let addr = s.call(BUS, BUS_PATH, BUS, "GetAddress", &())?.body().deserialize::<String>().map_err(|e| e.to_string())?;
        let conn = Conn::open(&addr)?;
        let out = conn.sender();
        // Embed is sent without waiting: the registry may ask us questions before it answers.
        let me = (conn.unique_name().to_string(), ObjectPath::try_from(ROOT).map_err(|e| e.to_string())?);
        let m = Message::method_call(ROOT, "Embed").destination(REGISTRY).interface("org.a11y.atspi.Socket").build(&(me,)).map_err(|e| e.to_string())?;
        let serial = m.primary_header().serial_num();
        out.send(&m).map_err(|e| e.to_string())?;
        Ok(Live { conn, out, parent: (String::new(), path(NULL)), embed_serial: Some(serial), app_id: 0 })
    }

    /// Reads every message that is waiting (it never blocks for long: call it when a socket is readable, or while
    /// [`Bridge::pending`]) and answers it; returns what the screen reader asked the windows to do.
    pub fn pump(&mut self) -> Vec<Request> {
        let mut status_changed = false;
        if let Some(c) = self.session.as_mut() {
            while c.ready() {
                match c.try_message() {
                    Ok(Some(m)) => {
                        let h = head(&m);
                        if h.kind != Type::Signal {
                            continue;
                        }
                        match h.member.as_str() {
                            "NameOwnerChanged" => {
                                if let Ok((name, _, new)) = m.body().deserialize::<(String, String, String)>() {
                                    if name == BUS {
                                        self.bus_owned = !new.is_empty();
                                        status_changed = true;
                                    }
                                }
                            }
                            "PropertiesChanged" => {
                                if let Ok((iface, changed, _)) = m.body().deserialize::<(String, HashMap<String, Value>, Vec<String>)>() {
                                    if iface == STATUS {
                                        for (k, v) in changed {
                                            let on = bool::try_from(v).unwrap_or(false);
                                            match k.as_str() {
                                                "IsEnabled" => self.enabled = on,
                                                "ScreenReaderEnabled" => self.screen_reader = on,
                                                _ => {}
                                            }
                                        }
                                        status_changed = true;
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    Ok(None) => break,
                    // A message zbus refuses (any program on the bus can send one) is skipped: only a broken connection
                    // ends the watch, which nothing opens again (2026-12-29).
                    Err(_) if !c.is_broken() => {}
                    Err(e) => {
                        (self.log)(&format!("[a11y] the session bus went away: {e}"));
                        self.session = None;
                        self.bus_owned = false;
                        status_changed = true;
                        break;
                    }
                }
            }
        }
        if status_changed {
            if self.bus_owned && self.live.is_none() {
                self.read_status();
            }
            self.reconcile();
        }
        let mut broken = false;
        loop {
            let Some(l) = self.live.as_mut() else { break };
            if !l.conn.ready() {
                break;
            }
            match l.conn.try_message() {
                Ok(Some(m)) => self.answer(&m),
                Ok(None) => break,
                Err(_) if !l.conn.is_broken() => {}
                Err(e) => {
                    (self.log)(&format!("[a11y] the accessibility bus went away: {e}"));
                    broken = true;
                    break;
                }
            }
        }
        if broken {
            self.live = None;
        }
        std::mem::take(&mut self.requests)
    }

    /// The window `id`'s tree now (it appears when first set). Sends the changes since the last one.
    pub fn set(&mut self, id: u32, tree: Tree, focusable: bool) {
        let i = match self.wins.iter().position(|w| w.id == id) {
            Some(i) => i,
            None => {
                self.wins.push(Win { id, tree: Tree::default(), paths: HashMap::new(), focusable });
                self.wins.len() - 1
            }
        };
        for o in &tree.objs {
            if !self.wins[i].paths.contains_key(&o.key) {
                self.wins[i].paths.insert(o.key.clone(), self.next_path);
                self.next_path += 1;
            }
        }
        let fresh = self.wins[i].tree.objs.is_empty();
        let changes = diff(if fresh { None } else { Some(&self.wins[i].tree) }, Some(&tree));
        self.wins[i].tree = tree;
        self.wins[i].focusable = focusable;
        if self.live.is_some() {
            self.send(id, &changes);
        }
    }

    /// The window `id` closed (one that held the keyboard deactivates first: [`diff`]).
    pub fn remove(&mut self, id: u32) {
        if let Some(i) = self.wins.iter().position(|w| w.id == id) {
            if self.live.is_some() {
                let t = self.wins[i].tree.clone();
                self.send(id, &diff(Some(&t), None));
            }
            self.wins.remove(i);
        }
    }

    /// Says `text` once (`object:announcement`; polite, or assertive for an error). Only the window's own short
    /// sentences, never dictated text.
    pub fn announce(&mut self, id: u32, text: &str, assertive: bool) {
        let Some(w) = self.wins.iter().find(|w| w.id == id) else { return };
        let Some(l) = self.live.as_ref() else { return };
        let p = self.obj_path(w, 0);
        let _ = l.out.signal(&p, EV_OBJECT, "Announcement", &("", if assertive { 2i32 } else { 1i32 }, 0i32, Value::from(text), HashMap::<&str, Value>::new()));
    }

    fn obj_path(&self, w: &Win, i: usize) -> String {
        format!("{PREFIX}{}", w.paths.get(&w.tree.objs[i].key).copied().unwrap_or(0))
    }

    fn reference(&self, w: &Win, i: usize) -> Ref {
        let name = self.live.as_ref().map(|l| l.conn.unique_name().to_string()).unwrap_or_default();
        (name, path(&self.obj_path(w, i)))
    }

    fn root_ref(&self) -> Ref {
        let name = self.live.as_ref().map(|l| l.conn.unique_name().to_string()).unwrap_or_default();
        (name, path(ROOT))
    }

    fn send(&self, id: u32, changes: &[Change]) {
        let Some(l) = self.live.as_ref() else { return };
        let Some(w) = self.wins.iter().find(|w| w.id == id) else { return };
        let none = || HashMap::<&str, Value>::new();
        let p_of = |key: &str| w.paths.get(key).map(|n| format!("{PREFIX}{n}"));
        let win_path = self.obj_path(w, 0);
        for c in changes {
            let r = match c {
                Change::WindowAdded => {
                    let idx = self.wins.iter().position(|x| x.id == id).unwrap_or(0) as i32;
                    let child = self.reference(w, 0);
                    let _ = l.out.signal(ROOT, EV_OBJECT, "ChildrenChanged", &("add", idx, 0i32, Value::from(child), none()));
                    l.out.signal(&win_path, EV_WINDOW, "Create", &("", 0i32, 0i32, Value::from(""), none()))
                }
                Change::WindowRemoved => {
                    let child = self.reference(w, 0);
                    let _ = l.out.signal(&win_path, EV_WINDOW, "Destroy", &("", 0i32, 0i32, Value::from(""), none()));
                    l.out.signal(ROOT, EV_OBJECT, "ChildrenChanged", &("remove", 0i32, 0i32, Value::from(child), none()))
                }
                Change::Activate(on) => {
                    let _ = l.out.signal(&win_path, EV_OBJECT, "StateChanged", &("active", i32::from(*on), 0i32, Value::from(0i32), none()));
                    l.out.signal(&win_path, EV_WINDOW, if *on { "Activate" } else { "Deactivate" }, &("", 0i32, 0i32, Value::from(""), none()))
                }
                Change::State { key, state: s, on } => match p_of(key) {
                    Some(p) => l.out.signal(&p, EV_OBJECT, "StateChanged", &(state::name(*s), i32::from(*on), 0i32, Value::from(0i32), none())),
                    None => Ok(()),
                },
                Change::Name { key, name } => match p_of(key) {
                    Some(p) => l.out.signal(&p, EV_OBJECT, "PropertyChange", &("accessible-name", 0i32, 0i32, Value::from(name.as_str()), none())),
                    None => Ok(()),
                },
                Change::Description { key, description } => match p_of(key) {
                    Some(p) => l.out.signal(&p, EV_OBJECT, "PropertyChange", &("accessible-description", 0i32, 0i32, Value::from(description.as_str()), none())),
                    None => Ok(()),
                },
                Change::Value { key, value } => match p_of(key) {
                    Some(p) => l.out.signal(&p, EV_OBJECT, "PropertyChange", &("accessible-value", 0i32, 0i32, Value::from(*value), none())),
                    None => Ok(()),
                },
                Change::Children { key } => match (p_of(key), w.tree.find(key)) {
                    (Some(p), Some(i)) => {
                        let child = w.tree.objs[i].children.first().map(|&c| self.reference(w, c)).unwrap_or_else(|| (String::new(), path(NULL)));
                        l.out.signal(&p, EV_OBJECT, "ChildrenChanged", &("add", 0i32, 0i32, Value::from(child), none()))
                    }
                    _ => Ok(()),
                },
                Change::TextDeleted { key, at, text } => match p_of(key) {
                    Some(p) => l.out.signal(&p, EV_OBJECT, "TextChanged", &("delete", *at as i32, text.chars().count() as i32, Value::from(text.as_str()), none())),
                    None => Ok(()),
                },
                Change::TextInserted { key, at, text } => match p_of(key) {
                    Some(p) => l.out.signal(&p, EV_OBJECT, "TextChanged", &("insert", *at as i32, text.chars().count() as i32, Value::from(text.as_str()), none())),
                    None => Ok(()),
                },
                Change::Caret { key, at } => match p_of(key) {
                    Some(p) => l.out.signal(&p, EV_OBJECT, "TextCaretMoved", &("", *at as i32, 0i32, Value::from(0i32), none())),
                    None => Ok(()),
                },
            };
            if let Err(e) = r {
                (self.log)(&format!("[a11y] an event was not sent: {e}"));
            }
        }
    }

    /// The window and object a path names; None for the application root.
    fn locate(&self, p: &str) -> Option<Option<(usize, usize)>> {
        if p == ROOT {
            return Some(None);
        }
        let n: u32 = p.strip_prefix(PREFIX)?.parse().ok()?;
        for (wi, w) in self.wins.iter().enumerate() {
            if let Some(k) = w.paths.iter().find(|(_, v)| **v == n).map(|(k, _)| k) {
                if let Some(i) = w.tree.find(k) {
                    return Some(Some((wi, i)));
                }
            }
        }
        None
    }

    fn answer(&mut self, m: &Message) {
        let h = head(m);
        match h.kind {
            Type::MethodReturn | Type::Error => {
                let l = self.live.as_mut().expect("answer is called while live");
                let hd = m.header();
                if hd.reply_serial().is_some() && hd.reply_serial() == l.embed_serial {
                    l.embed_serial = None;
                    if h.kind == Type::MethodReturn {
                        if let Ok(r) = m.body().deserialize::<(String, OwnedObjectPath)>() {
                            l.parent = r;
                        }
                    } else {
                        drop(hd);
                        (self.log)("[a11y] the accessibility registry refused this application");
                    }
                }
                return;
            }
            Type::Signal => return,
            Type::MethodCall => {}
        }
        let out = self.live.as_ref().expect("live").out.clone();
        // The registry pings every application at "/" every 30 s and hides one that answers with an error
        // (at-spi2-core registryd/registry.c, ping_applications), so Peer is answered on any path.
        if h.interface == "org.freedesktop.DBus.Peer" {
            let r = match h.member.as_str() {
                "Ping" => out.reply(m, &()),
                "GetMachineId" => out.reply(m, &(std::fs::read_to_string("/etc/machine-id").unwrap_or_default().trim().to_string(),)),
                _ => out.reply_error(m, "org.freedesktop.DBus.Error.UnknownMethod", &h.member),
            };
            if let Err(e) = r {
                (self.log)(&format!("[a11y] a reply was not sent: {e}"));
            }
            return;
        }
        // libatspi asks every new application for its cache of objects; we keep none (each call is answered from the
        // tree), so the answer is an empty list of its type.
        if h.path == "/org/a11y/atspi/cache" && h.member == "GetItems" {
            type Item = (Ref, Ref, Ref, i32, i32, Vec<String>, String, u32, String, Vec<u32>);
            if let Err(e) = out.reply(m, &(Vec::<Item>::new(),)) {
                (self.log)(&format!("[a11y] a reply was not sent: {e}"));
            }
            return;
        }
        let r = match self.locate(&h.path) {
            Some(None) => self.answer_root(&out, m, &h.interface, &h.member),
            Some(Some((wi, i))) => self.answer_obj(&out, m, wi, i, &h.interface, &h.member),
            None => {
                if h.interface == "org.freedesktop.DBus.Introspectable" {
                    out.reply(m, &("<node/>",))
                } else {
                    out.reply_error(m, "org.freedesktop.DBus.Error.UnknownObject", &format!("no object at {}", h.path))
                }
            }
        };
        if let Err(e) = r {
            (self.log)(&format!("[a11y] a reply was not sent: {e}"));
        }
    }

    fn answer_root(&mut self, out: &Sender, m: &Message, iface: &str, member: &str) -> Result<(), String> {
        let children: Vec<Ref> = self.wins.iter().map(|w| self.reference(w, 0)).collect();
        let parent = self.live.as_ref().map(|l| l.parent.clone()).unwrap_or((String::new(), path(NULL)));
        let prop = |name: &str, s: &Bridge| -> Option<Value<'static>> {
            Some(match name {
                "Name" => Value::from(s.app.clone()),
                "Description" | "HelpText" => Value::from(""),
                "Parent" => Value::from(parent.clone()),
                "ChildCount" => Value::from(children.len() as i32),
                "Locale" => Value::from(locale()),
                "AccessibleId" => Value::from(""),
                "ToolkitName" => Value::from(dictation_core::identity_name!()),
                "Version" => Value::from(env!("CARGO_PKG_VERSION")),
                "AtspiVersion" => Value::from("2.1"),
                "Id" => Value::from(s.live.as_ref().map(|l| l.app_id).unwrap_or(0)),
                "InterfaceVersion" => Value::from(1u32),
                _ => return None,
            })
        };
        match (iface, member) {
            (PROPS, "Get") => match m.body().deserialize::<(String, String)>() {
                Ok((_, name)) => match prop(&name, self) {
                    Some(v) => out.reply(m, &(v,)),
                    None => out.reply_error(m, "org.freedesktop.DBus.Error.UnknownProperty", &name),
                },
                Err(e) => out.reply_error(m, "org.freedesktop.DBus.Error.InvalidArgs", &e.to_string()),
            },
            (PROPS, "Set") => {
                if let Ok((_, name, v)) = m.body().deserialize::<(String, String, Value)>() {
                    if name == "Id" {
                        if let (Some(l), Ok(id)) = (self.live.as_mut(), i32::try_from(v)) {
                            l.app_id = id;
                        }
                    }
                }
                out.reply(m, &())
            }
            (PROPS, "GetAll") => {
                let names: &[&str] = match m.body().deserialize::<String>().unwrap_or_default().as_str() {
                    ACCESSIBLE => &["Name", "Description", "Parent", "ChildCount", "Locale", "AccessibleId", "HelpText"],
                    APPLICATION => &["ToolkitName", "Version", "AtspiVersion", "Id"],
                    _ => &[],
                };
                let all: HashMap<&str, Value> = names.iter().filter_map(|n| prop(n, self).map(|v| (*n, v))).collect();
                out.reply(m, &(all,))
            }
            (_, "GetChildren") => out.reply(m, &(children,)),
            (_, "GetChildAtIndex") => {
                let i = m.body().deserialize::<i32>().unwrap_or(-1);
                out.reply(m, &(children.get(i.max(0) as usize).cloned().unwrap_or((String::new(), path(NULL))),))
            }
            (_, "GetIndexInParent") => out.reply(m, &(-1i32,)),
            (_, "GetRelationSet") => out.reply(m, &(Vec::<(u32, Vec<Ref>)>::new(),)),
            (_, "GetRole") => out.reply(m, &(role::APPLICATION,)),
            (_, "GetRoleName") | (_, "GetLocalizedRoleName") => out.reply(m, &("application",)),
            (_, "GetState") => out.reply(m, &(vec![0u32, 0u32],)),
            (_, "GetAttributes") => out.reply(m, &(HashMap::<String, String>::new(),)),
            (_, "GetApplication") => out.reply(m, &(self.root_ref(),)),
            (_, "GetInterfaces") => out.reply(m, &(vec![ACCESSIBLE, APPLICATION],)),
            (_, "GetLocale") => out.reply(m, &(locale(),)),
            (_, "RegisterEventListener") | (_, "DeregisterEventListener") => out.reply(m, &()),
            ("org.freedesktop.DBus.Introspectable", "Introspect") => out.reply(m, &(INTROSPECT,)),
            _ => out.reply_error(m, "org.freedesktop.DBus.Error.UnknownMethod", &format!("{iface}.{member}")),
        }
    }

    fn answer_obj(&mut self, out: &Sender, m: &Message, wi: usize, i: usize, iface: &str, member: &str) -> Result<(), String> {
        let w = &self.wins[wi];
        let o = &w.tree.objs[i];
        let id = w.id;
        let parent = match o.parent {
            Some(p) => self.reference(w, p),
            None => self.root_ref(),
        };
        let children: Vec<Ref> = o.children.iter().map(|&c| self.reference(w, c)).collect();
        let index = match o.parent {
            Some(p) => w.tree.objs[p].children.iter().position(|&c| c == i).map(|x| x as i32).unwrap_or(-1),
            None => self.wins.iter().position(|x| x.id == id).map(|x| x as i32).unwrap_or(-1),
        };
        let (ox, oy) = w.tree.origin;
        let extents = |coord: u32| -> (i32, i32, i32, i32) {
            let (x, y, ww, hh) = o.rect.unwrap_or((0, 0, 0, 0));
            // Screen: the window's origin added; window and parent: as kept (the window's own frame).
            if coord == 0 && i != 0 {
                (x + ox, y + oy, ww, hh)
            } else if coord != 0 && i == 0 {
                (0, 0, ww, hh)
            } else {
                (x, y, ww, hh)
            }
        };
        let text = o.text.clone();
        let chars: Vec<char> = text.as_ref().map(|t| t.content.chars().collect()).unwrap_or_default();
        let slice = |a: i32, b: i32| -> String {
            let n = chars.len() as i32;
            let a = a.clamp(0, n) as usize;
            let b = if b < 0 { n } else { b.clamp(0, n) } as usize;
            chars[a.min(b)..b.max(a)].iter().collect()
        };
        let key = o.key.clone();
        let prop = |name: &str| -> Option<Value<'static>> {
            Some(match name {
                "Name" => Value::from(o.name.clone()),
                "Description" => Value::from(o.description.clone()),
                "HelpText" => Value::from(""),
                "Parent" => Value::from(parent.clone()),
                "ChildCount" => Value::from(o.children.len() as i32),
                "Locale" => Value::from(locale()),
                "AccessibleId" => Value::from(o.key.clone()),
                "NActions" => Value::from(o.actions.len() as i32),
                "MinimumValue" => Value::from(o.value.map(|v| v.0).unwrap_or(0.0)),
                "MaximumValue" => Value::from(o.value.map(|v| v.1).unwrap_or(0.0)),
                "CurrentValue" => Value::from(o.value.map(|v| v.2).unwrap_or(0.0)),
                "MinimumIncrement" => Value::from(0.0f64),
                "Text" => Value::from(o.value_text.clone()),
                "CharacterCount" => Value::from(chars.len() as i32),
                "CaretOffset" => Value::from(text.as_ref().map(|t| t.caret as i32).unwrap_or(0)),
                _ => return None,
            })
        };
        let at = |offset: i32, boundary: u32| -> (String, i32, i32) {
            let n = chars.len();
            if n == 0 {
                return (String::new(), 0, 0);
            }
            let off = (offset.max(0) as usize).min(n);
            let (s, e) = match boundary {
                0 => (off.min(n - 1), (off + 1).min(n)),
                1 | 2 => word_at(&chars, off),
                _ => (0, n),
            };
            (chars[s..e].iter().collect(), s as i32, e as i32)
        };
        let editable = text.as_ref().is_some_and(|t| t.editable);
        let mut set_text = |new: String, caret: usize| {
            if editable {
                self.requests.push(Request::SetText { window: id, key: key.clone(), text: new, caret });
                true
            } else {
                false
            }
        };
        match (iface, member) {
            (PROPS, "Get") => match m.body().deserialize::<(String, String)>() {
                Ok((_, name)) => match prop(&name) {
                    Some(v) => out.reply(m, &(v,)),
                    None => out.reply_error(m, "org.freedesktop.DBus.Error.UnknownProperty", &name),
                },
                Err(e) => out.reply_error(m, "org.freedesktop.DBus.Error.InvalidArgs", &e.to_string()),
            },
            (PROPS, "GetAll") => {
                let names: &[&str] = match m.body().deserialize::<String>().unwrap_or_default().as_str() {
                    ACCESSIBLE => &["Name", "Description", "Parent", "ChildCount", "Locale", "AccessibleId", "HelpText"],
                    ACTION => &["NActions"],
                    VALUE => &["MinimumValue", "MaximumValue", "CurrentValue", "MinimumIncrement", "Text"],
                    TEXT => &["CharacterCount", "CaretOffset"],
                    _ => &[],
                };
                let all: HashMap<&str, Value> = names.iter().filter_map(|n| prop(n).map(|v| (*n, v))).collect();
                out.reply(m, &(all,))
            }
            (PROPS, "Set") => out.reply(m, &()),
            (ACCESSIBLE, "GetChildren") => out.reply(m, &(children,)),
            (ACCESSIBLE, "GetChildAtIndex") => {
                let k = m.body().deserialize::<i32>().unwrap_or(-1);
                out.reply(m, &(children.get(k.max(0) as usize).cloned().unwrap_or((String::new(), path(NULL))),))
            }
            (ACCESSIBLE, "GetIndexInParent") => out.reply(m, &(index,)),
            (ACCESSIBLE, "GetRelationSet") => {
                let mut rel: Vec<(u32, Vec<Ref>)> = vec![];
                if !o.labelled_by.is_empty() {
                    rel.push((2, o.labelled_by.iter().map(|&x| self.reference(w, x)).collect()));
                }
                let fors: Vec<Ref> = w.tree.objs.iter().enumerate().filter(|(_, x)| x.labelled_by.contains(&i)).map(|(j, _)| self.reference(w, j)).collect();
                if !fors.is_empty() {
                    rel.push((1, fors));
                }
                out.reply(m, &(rel,))
            }
            (ACCESSIBLE, "GetRole") => out.reply(m, &(o.role,)),
            (ACCESSIBLE, "GetRoleName") | (ACCESSIBLE, "GetLocalizedRoleName") => out.reply(m, &(role::name(o.role),)),
            (ACCESSIBLE, "GetState") => {
                let mut s = o.states;
                if i == 0 && w.tree.active {
                    s |= state::bit(state::ACTIVE);
                }
                if w.tree.focus == Some(i) {
                    s |= state::bit(state::FOCUSED);
                }
                out.reply(m, &(vec![s as u32, (s >> 32) as u32],))
            }
            (ACCESSIBLE, "GetAttributes") => out.reply(m, &(o.attributes.iter().map(|(k, v)| (k.to_string(), v.clone())).collect::<HashMap<String, String>>(),)),
            (ACCESSIBLE, "GetApplication") => out.reply(m, &(self.root_ref(),)),
            (ACCESSIBLE, "GetInterfaces") => out.reply(m, &(o.interfaces(),)),
            (COMPONENT, "GetExtents") => out.reply(m, &(extents(m.body().deserialize::<u32>().unwrap_or(0)),)),
            (COMPONENT, "GetPosition") => {
                let (x, y, _, _) = extents(m.body().deserialize::<u32>().unwrap_or(0));
                out.reply(m, &(x, y))
            }
            (COMPONENT, "GetSize") => {
                let (_, _, ww, hh) = extents(1);
                out.reply(m, &(ww, hh))
            }
            (COMPONENT, "Contains") => {
                let (x, y, c) = m.body().deserialize::<(i32, i32, u32)>().unwrap_or((-1, -1, 0));
                let (ex, ey, ew, eh) = extents(c);
                out.reply(m, &(x >= ex && y >= ey && x < ex + ew && y < ey + eh,))
            }
            (COMPONENT, "GetAccessibleAtPoint") => {
                let (x, y, c) = m.body().deserialize::<(i32, i32, u32)>().unwrap_or((-1, -1, 0));
                let (x, y) = if c == 0 { (x - ox, y - oy) } else { (x, y) };
                out.reply(m, &(self.reference(w, w.tree.at(x, y)),))
            }
            (COMPONENT, "GetLayer") => out.reply(m, &(if w.tree.objs[0].role == role::POPUP_MENU { 5u32 } else { 3u32 },)),
            (COMPONENT, "GetMDIZOrder") => out.reply(m, &(0i16,)),
            (COMPONENT, "GetAlpha") => out.reply(m, &(1.0f64,)),
            (COMPONENT, "GrabFocus") => {
                let ok = w.focusable && o.has(state::FOCUSABLE);
                if ok {
                    self.requests.push(Request::Focus { window: id, key: key.clone() });
                }
                out.reply(m, &(ok,))
            }
            (COMPONENT, "SetExtents" | "SetPosition" | "SetSize" | "ScrollTo" | "ScrollToPoint") => out.reply(m, &(false,)),
            (ACTION, "GetName") | (ACTION, "GetLocalizedName") => {
                let k = m.body().deserialize::<i32>().unwrap_or(-1);
                out.reply(m, &(o.actions.get(k.max(0) as usize).copied().unwrap_or(""),))
            }
            (ACTION, "GetDescription") | (ACTION, "GetKeyBinding") => out.reply(m, &("",)),
            (ACTION, "GetActions") => out.reply(m, &(o.actions.iter().map(|a| (*a, "", "")).collect::<Vec<_>>(),)),
            (ACTION, "DoAction") => {
                let k = m.body().deserialize::<i32>().unwrap_or(-1);
                let ok = k >= 0 && (k as usize) < o.actions.len() && o.has(state::SENSITIVE);
                if ok {
                    self.requests.push(Request::Act { window: id, key: key.clone(), action: k as usize });
                }
                out.reply(m, &(ok,))
            }
            (VALUE, _) => out.reply_error(m, "org.freedesktop.DBus.Error.UnknownMethod", member),
            (TEXT, "GetText") => {
                let (a, b) = m.body().deserialize::<(i32, i32)>().unwrap_or((0, -1));
                out.reply(m, &(slice(a, b),))
            }
            (TEXT, "GetTextAtOffset" | "GetTextBeforeOffset" | "GetTextAfterOffset") => {
                let (off, b) = m.body().deserialize::<(i32, u32)>().unwrap_or((0, 0));
                let off = match member {
                    "GetTextBeforeOffset" => at(off, b).1 - 1,
                    "GetTextAfterOffset" => at(off, b).2,
                    _ => off,
                };
                if off < 0 || (off as usize >= chars.len() && member != "GetTextAtOffset") {
                    out.reply(m, &(String::new(), 0i32, 0i32))
                } else {
                    out.reply(m, &at(off, b))
                }
            }
            (TEXT, "GetStringAtOffset") => {
                let (off, g) = m.body().deserialize::<(i32, u32)>().unwrap_or((0, 0));
                // Granularity: 0 character, 1 word, then sentence, line and paragraph, all the whole one-line text.
                out.reply(m, &at(off, match g {
                    0 => 0,
                    1 => 1,
                    _ => 9,
                }))
            }
            (TEXT, "GetCharacterAtOffset") => {
                let k = m.body().deserialize::<i32>().unwrap_or(-1);
                out.reply(m, &(chars.get(k.max(0) as usize).map(|c| *c as i32).unwrap_or(0),))
            }
            (TEXT, "GetNSelections") => out.reply(m, &(text.as_ref().and_then(|t| t.selection).map(|_| 1i32).unwrap_or(0),)),
            (TEXT, "GetSelection") => {
                let (a, b) = text.as_ref().and_then(|t| t.selection).unwrap_or((0, 0));
                out.reply(m, &(a as i32, b as i32))
            }
            (TEXT, "SetCaretOffset") => {
                let k = m.body().deserialize::<i32>().unwrap_or(0).clamp(0, chars.len() as i32) as usize;
                self.requests.push(Request::Caret { window: id, key: key.clone(), caret: k, selection: None });
                out.reply(m, &(true,))
            }
            (TEXT, "SetSelection" | "AddSelection") => {
                let (a, b) = if member == "SetSelection" {
                    let (_, a, b) = m.body().deserialize::<(i32, i32, i32)>().unwrap_or((0, 0, 0));
                    (a, b)
                } else {
                    m.body().deserialize::<(i32, i32)>().unwrap_or((0, 0))
                };
                let n = chars.len() as i32;
                let (a, b) = (a.clamp(0, n) as usize, b.clamp(0, n) as usize);
                self.requests.push(Request::Caret { window: id, key: key.clone(), caret: b, selection: (a != b).then_some((a.min(b), a.max(b))) });
                out.reply(m, &(true,))
            }
            (TEXT, "RemoveSelection") => {
                let caret = text.as_ref().map(|t| t.caret).unwrap_or(0);
                self.requests.push(Request::Caret { window: id, key: key.clone(), caret, selection: None });
                out.reply(m, &(true,))
            }
            (TEXT, "GetAttributes" | "GetAttributeRun") => out.reply(m, &(HashMap::<String, String>::new(), 0i32, chars.len() as i32)),
            (TEXT, "GetDefaultAttributes" | "GetDefaultAttributeSet") => out.reply(m, &(HashMap::<String, String>::new(),)),
            (TEXT, "GetAttributeValue") => out.reply(m, &("",)),
            (TEXT, "GetCharacterExtents" | "GetRangeExtents") => {
                let c = if member == "GetCharacterExtents" { m.body().deserialize::<(i32, u32)>().map(|x| x.1).unwrap_or(0) } else { m.body().deserialize::<(i32, i32, u32)>().map(|x| x.2).unwrap_or(0) };
                out.reply(m, &(extents(c),))
            }
            (TEXT, "GetOffsetAtPoint") => out.reply(m, &(-1i32,)),
            (TEXT, "GetBoundedRanges") => out.reply(m, &(Vec::<(i32, i32, String, Value)>::new(),)),
            (EDITABLE_TEXT, "SetTextContents") => {
                let s = m.body().deserialize::<String>().unwrap_or_default();
                let n = s.chars().count();
                out.reply(m, &(set_text(s, n),))
            }
            (EDITABLE_TEXT, "InsertText") => {
                let (pos, s, len) = m.body().deserialize::<(i32, String, i32)>().unwrap_or((0, String::new(), 0));
                let ins: String = s.chars().take(if len < 0 { usize::MAX } else { len as usize }).collect();
                let p = (pos.max(0) as usize).min(chars.len());
                let new: String = chars[..p].iter().copied().chain(ins.chars()).chain(chars[p..].iter().copied()).collect();
                let caret = p + ins.chars().count();
                out.reply(m, &(set_text(new, caret),))
            }
            (EDITABLE_TEXT, "DeleteText" | "CutText") => {
                let (a, b) = m.body().deserialize::<(i32, i32)>().unwrap_or((0, 0));
                let n = chars.len() as i32;
                let (a, b) = (a.clamp(0, n) as usize, b.clamp(0, n) as usize);
                let (a, b) = (a.min(b), a.max(b));
                let new: String = chars[..a].iter().chain(&chars[b..]).collect();
                out.reply(m, &(set_text(new, a),))
            }
            (EDITABLE_TEXT, "CopyText") => out.reply(m, &()),
            (EDITABLE_TEXT, "PasteText") => out.reply(m, &(false,)),
            ("org.freedesktop.DBus.Introspectable", "Introspect") => out.reply(m, &(INTROSPECT,)),
            _ => out.reply_error(m, "org.freedesktop.DBus.Error.UnknownMethod", &format!("{iface}.{member}")),
        }
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        if let Some(l) = self.live.take() {
            l.out.shutdown();
        }
    }
}

fn locale() -> String {
    for k in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Some(v) = dictation_core::env::var_os(k).filter(|v| !v.is_empty()) {
            return v.to_string_lossy().split('.').next().unwrap_or("C").to_string();
        }
    }
    "C".into()
}

const INTROSPECT: &str = r#"<node><interface name="org.a11y.atspi.Accessible"/><interface name="org.freedesktop.DBus.Properties"/></node>"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dbus::fake_bus;

    fn quiet(_: &str) {}

    /// Pumps until `done` or 5 s.
    fn pump_until(b: &mut Bridge, done: impl Fn(&Bridge) -> bool) -> bool {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < end {
            b.pump();
            if done(b) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        false
    }

    /// A message zbus refuses, from any program on either bus, leaves the bridge connected and answering; a bus that
    /// closes the connection still ends it.
    #[test]
    fn a_refused_message_leaves_the_bridge_connected() {
        let (session, mut session_bus) = fake_bus::connect("a11y-session");
        let (conn, mut a11y_bus) = fake_bus::connect("a11y-bus");
        let out = conn.sender();
        let live = Live { conn, out, parent: (String::new(), path(NULL)), embed_serial: None, app_id: 0 };
        // force: connected whatever the status says, so the bridge asks the fake session bus nothing.
        let mut b = Bridge { app: "test".into(), log: quiet, session: Some(session), live: Some(live), bus_owned: false, enabled: false, screen_reader: false, wins: vec![], next_path: 1, requests: vec![], force: Some(true) };

        session_bus.send_refused();
        let owner = Message::signal("/org/freedesktop/DBus", "org.freedesktop.DBus", "NameOwnerChanged").build(&(BUS, "", ":1.9")).unwrap();
        session_bus.send(&owner);
        assert!(pump_until(&mut b, |b| b.bus_owned), "the signal after the refused message was not read");
        assert!(b.session.is_some(), "the session bus was given up");

        a11y_bus.send_refused();
        let ask = Message::method_call(ROOT, "Get").interface(PROPS).build(&("org.a11y.atspi.Accessible", "Name")).unwrap();
        a11y_bus.send(&ask);
        let reader = std::thread::spawn(move || {
            let r = a11y_bus.next();
            (a11y_bus, r)
        });
        pump_until(&mut b, |b| b.live.is_none() || reader.is_finished());
        assert!(b.live(), "the accessibility bus was given up");
        let (a11y_bus, r) = reader.join().unwrap();
        assert_eq!(r.header().reply_serial(), Some(ask.primary_header().serial_num()));

        b.force = Some(false); // so a lost connection is not opened again below
        drop(session_bus);
        drop(a11y_bus);
        assert!(pump_until(&mut b, |b| b.session.is_none() && b.live.is_none()), "a closed connection was kept");
    }
}
