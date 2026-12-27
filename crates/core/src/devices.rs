//! Device profiles (item 474, owner's decisions of 2026-12-11): a button on one USB device, named by
//! its vendor and product ids and the HID usage it sends, runs one of the app's dictation actions
//! directly, never a fake key.
//!
//! - **The catalog** is `inkwire/examples/devices.toml`: public, reviewed data, compiled in as the
//!   built-in layer of the `devices` customization ([`crate::layers::Kind::Devices`]). A person's
//!   own `devices.toml` (and its drop-ins, host overlay and local file) changes a profile field by
//!   field: `action = "start"` remaps it. **Every catalog profile is off by default** (owner,
//!   2026-12-11): one line turns one on, the same on every system,
//!   `device = [{ id = "dji-mic-mini-2s", enabled = true }]` (an inline form of `[[device]]`).
//!   The Linux packages build their hwdb remap from the same file (`release/device-hwdb.ts`), for
//!   every profile on or off: with the profile off its button sends a spare key nothing acts on.
//! - **The adapters** (each system's shell) open a device only while an enabled profile names it
//!   and it is connected ([`wanted`] is empty: nothing is registered at all), and feed every value
//!   the device reports to its [`Buttons`], which answers the action of a press, once per press.
//!   [`Buttons`] allocates nothing per value, so a device that sends a value a millisecond costs no
//!   memory over time.
//!
//! A device's button has one gesture, `press`: the receivers this was written for send a single down
//! and up for a press and a hold alike, and a double press can unlink a transmitter, so nothing is
//! ever put on a double press or a hold.
//!
//! The trackpad's three-finger click (2026-12-26) is a profile too, so it is switched on and off the
//! same way: `gesture = "three-finger-click"`, no device named (it works on every trackpad), and
//! either a dictation action or `hotkey`, the id of a `hotkeys.toml` entry it presses exactly as
//! that entry's chord does. The gesture itself is [`crate::trackpad`]; only the Mac reads it so far.

use crate::layers::Problem;
use std::collections::BTreeSet;
use toml::{Table, Value};

/// The list's name in `devices.toml` (`[[device]]`).
pub const LIST: &str = "device";

/// The dictation action a button runs: item 473's named actions ([`crate::actions`]), by the same names.
pub use crate::actions::Action;

/// How the button is pressed: `press` for a USB device's button (see the module's notes), or
/// `three-finger-click` for the trackpad.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gesture {
    /// One press runs the action once, on the press (the value going from 0 to non-zero).
    Press,
    /// Three fingers press any trackpad down until it clicks ([`crate::trackpad`], macOS): the action
    /// runs on the release, and the click never reaches the app under the pointer. The profile names
    /// no device, usage or Linux key.
    ThreeFingerClick,
}

impl Gesture {
    pub fn name(self) -> &'static str {
        match self {
            Gesture::Press => "press",
            Gesture::ThreeFingerClick => "three-finger-click",
        }
    }
}

/// The spare Linux key a profile's usage is remapped to by the packages' hwdb file, on that device
/// only. Program keys: no desktop binds them by default, and no keyboard we know of sends them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum LinuxKey {
    Prog1,
    Prog2,
    Prog3,
    Prog4,
}

impl LinuxKey {
    pub const ALL: [LinuxKey; 4] = [LinuxKey::Prog1, LinuxKey::Prog2, LinuxKey::Prog3, LinuxKey::Prog4];

    /// The name in `devices.toml` and in a hwdb `KEYBOARD_KEY_` line (systemd's lowercase key names).
    pub fn name(self) -> &'static str {
        match self {
            LinuxKey::Prog1 => "prog1",
            LinuxKey::Prog2 => "prog2",
            LinuxKey::Prog3 => "prog3",
            LinuxKey::Prog4 => "prog4",
        }
    }

    /// The evdev key code (`linux/input-event-codes.h`: KEY_PROG1 148, KEY_PROG2 149, KEY_PROG3 202, KEY_PROG4 203).
    pub fn code(self) -> u16 {
        match self {
            LinuxKey::Prog1 => 148,
            LinuxKey::Prog2 => 149,
            LinuxKey::Prog3 => 202,
            LinuxKey::Prog4 => 203,
        }
    }

    /// The X keysym the desktop names it by (xkeyboard-config's evdev map), for a GNOME keybinding.
    pub fn keysym(self) -> &'static str {
        match self {
            LinuxKey::Prog1 => "XF86Launch1",
            LinuxKey::Prog2 => "XF86Launch2",
            LinuxKey::Prog3 => "XF86Launch3",
            LinuxKey::Prog4 => "XF86Launch4",
        }
    }

    pub fn from_name(s: &str) -> Option<LinuxKey> {
        LinuxKey::ALL.into_iter().find(|k| k.name() == s)
    }
}

/// One profile, as merged from the catalog and the person's layers.
#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub vendor: u16,
    pub product: u16,
    /// The HID usage page and usage of the button's event.
    pub page: u16,
    pub usage: u16,
    pub gesture: Gesture,
    pub action: Action,
    /// The id of a `hotkeys.toml` entry the gesture presses instead of `action`, exactly as that
    /// entry's chord and its trigger notification do (macOS; `three-finger-click` only so far).
    pub hotkey: Option<String>,
    /// Which press of that entry one gesture stands for: 1 (the default) presses it as its chord does once, so
    /// repeated gestures go through the entry's multi-press; 2 or more runs that press's command at once (the
    /// owner's Option-S, S, S: `presses = 3`), without the earlier presses' commands.
    pub presses: u8,
    pub linux_key: Option<LinuxKey>,
    pub enabled: bool,
    pub notes: String,
}

impl Profile {
    /// `0x2CA3:0x4011`, for logs.
    pub fn device_label(&self) -> String {
        format!("0x{:04X}:0x{:04X}", self.vendor, self.product)
    }
}

/// The fields a `[[device]]` entry may hold (the layers' merge drops and reports any other).
pub const FIELDS: [&str; 14] = ["id", "name", "vendor", "product", "page", "usage", "gesture", "action", "hotkey", "presses", "linux_key", "enabled", "notes", "origin"];

/// Every profile of a merged `devices.toml`, the disabled ones included (in file order), or every
/// problem found. A profile must name its device, usage, gesture and action; ids are unique; two
/// enabled profiles never claim the same button or share a Linux key (as release/device-hwdb.ts).
pub fn parse(text: &str) -> Result<Vec<Profile>, Vec<String>> {
    let t: Table = text.parse().map_err(|e: toml::de::Error| vec![e.message().trim().to_string()])?;
    let mut errors = Vec::new();
    let mut out = Vec::new();
    for (k, v) in &t {
        if k != LIST && k != "schema" && k != "version" {
            errors.push(format!("unknown key `{k}`"));
        }
        if k == LIST && !v.is_array() {
            errors.push(format!("{LIST} must be a list of tables ([[{LIST}]])"));
        }
    }
    let items = t.get(LIST).and_then(Value::as_array).cloned().unwrap_or_default();
    for (i, item) in items.iter().enumerate() {
        let Some(e) = item.as_table() else {
            errors.push(format!("{LIST} {} is not a table", i + 1));
            continue;
        };
        match profile(e) {
            Ok(p) => out.push(p),
            Err(m) => {
                let id = e.get("id").and_then(Value::as_str).map(|s| format!(" \"{s}\"")).unwrap_or_default();
                errors.extend(m.into_iter().map(|m| format!("{LIST} {}{id}: {m}", i + 1)));
            }
        }
    }
    let mut ids = BTreeSet::new();
    let mut buttons = BTreeSet::new();
    let mut keys = BTreeSet::new();
    let mut trackpad = None;
    for p in &out {
        if !ids.insert(p.id.as_str()) {
            errors.push(format!("{LIST} \"{}\": the id is listed twice", p.id));
        }
        if p.enabled && p.gesture == Gesture::ThreeFingerClick {
            if let Some(other) = trackpad.replace(p.id.as_str()) {
                errors.push(format!("{LIST} \"{}\": the enabled profile \"{other}\" already uses the three-finger click", p.id));
            }
            continue;
        }
        if p.enabled && !buttons.insert((p.vendor, p.product, p.page, p.usage)) {
            errors.push(format!("{LIST} \"{}\": another enabled profile already uses {} page 0x{:02X} usage 0x{:02X}", p.id, p.device_label(), p.page, p.usage));
        }
        if let Some(k) = p.linux_key.filter(|_| p.enabled) {
            if !keys.insert(k) {
                errors.push(format!("{LIST} \"{}\": linux_key {} is already another profile's", p.id, k.name()));
            }
        }
    }
    if errors.is_empty() {
        Ok(out)
    } else {
        Err(errors)
    }
}

fn profile(e: &Table) -> Result<Profile, Vec<String>> {
    let mut errs = Vec::new();
    let s = |k: &str, need: bool, errs: &mut Vec<String>| -> String {
        match e.get(k) {
            Some(Value::String(v)) => v.clone(),
            Some(other) => {
                errs.push(format!("{k} must be text (found {})", other.type_str()));
                String::new()
            }
            None => {
                if need {
                    errs.push(format!("{k} is missing"));
                }
                String::new()
            }
        }
    };
    let n16 = |k: &str, errs: &mut Vec<String>| -> u16 {
        match e.get(k) {
            Some(Value::Integer(v)) if (0..=0xFFFF).contains(v) => *v as u16,
            Some(Value::Integer(v)) => {
                errs.push(format!("{k} = {v} is not a 16-bit number (0 to 65535)"));
                0
            }
            Some(other) => {
                errs.push(format!("{k} must be a whole number (found {})", other.type_str()));
                0
            }
            None => {
                errs.push(format!("{k} is missing"));
                0
            }
        }
    };
    let id = s("id", true, &mut errs);
    if !id.is_empty() && !(id.chars().next().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit()) && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')) {
        errs.push(format!("id \"{id}\" must be lowercase letters, digits and dashes"));
    }
    let name = s("name", false, &mut errs);
    let notes = s("notes", false, &mut errs);
    let gesture = match s("gesture", true, &mut errs).as_str() {
        "press" => Some(Gesture::Press),
        "three-finger-click" => Some(Gesture::ThreeFingerClick),
        "" => None,
        g => {
            errs.push(format!("gesture \"{g}\" is not known: \"press\" (a device's button: a hold sends the same event, and a double press can unlink a wireless transmitter) or \"three-finger-click\" (the trackpad)"));
            None
        }
    };
    // A trackpad gesture works on every trackpad: it names no device, usage or Linux key.
    let on_device = gesture != Some(Gesture::ThreeFingerClick);
    let (mut vendor, mut product, mut page, mut usage) = (0, 0, 0, 0);
    if on_device {
        vendor = n16("vendor", &mut errs);
        product = n16("product", &mut errs);
        page = n16("page", &mut errs);
        usage = n16("usage", &mut errs);
    } else {
        for k in ["vendor", "product", "page", "usage", "linux_key"] {
            if e.contains_key(k) {
                errs.push(format!("{k} does not apply to the three-finger click, which works on every trackpad"));
            }
        }
    }
    let hotkey = match s("hotkey", false, &mut errs) {
        h if h.is_empty() => {
            if e.contains_key("hotkey") {
                errs.push("hotkey must name a hotkeys.toml entry by its id".to_string());
            }
            None
        }
        h => {
            if on_device {
                errs.push(format!("hotkey \"{h}\": only the three-finger click can press a hotkey so far; a device's button runs a dictation action"));
            }
            Some(h)
        }
    };
    let presses = match e.get("presses") {
        None => 1,
        Some(Value::Integer(n)) if (1..=9).contains(n) => {
            if hotkey.is_none() {
                errs.push("presses applies only with hotkey: which press of that entry the gesture stands for".to_string());
            }
            *n as u8
        }
        Some(Value::Integer(n)) => {
            errs.push(format!("presses = {n}: one of 1 to 9 (which press of the hotkey the gesture stands for)"));
            1
        }
        Some(other) => {
            errs.push(format!("presses must be a whole number (found {})", other.type_str()));
            1
        }
    };
    // With a hotkey the action is not used, so it may be left out (the catalog's stays).
    let action = match s("action", hotkey.is_none(), &mut errs).as_str() {
        "" if hotkey.is_some() => Some(Action::Toggle),
        "" => None,
        a => Action::parse(a).or_else(|| {
            errs.push(format!("action \"{a}\" is not known: one of {}", Action::ALL.map(Action::name).join(", ")));
            None
        }),
    };
    let linux_key = match s("linux_key", false, &mut errs).as_str() {
        "" => None,
        k => LinuxKey::from_name(k).or_else(|| {
            errs.push(format!("linux_key \"{k}\" is not a spare key: one of {}", LinuxKey::ALL.map(LinuxKey::name).join(", ")));
            None
        }),
    };
    let enabled = match e.get("enabled") {
        None => true,
        Some(Value::Boolean(b)) => *b,
        Some(other) => {
            errs.push(format!("enabled must be true or false (found {})", other.type_str()));
            true
        }
    };
    match (gesture, action, errs.is_empty()) {
        (Some(gesture), Some(action), true) => Ok(Profile { id, name, vendor, product, page, usage, gesture, action, hotkey, presses, linux_key, enabled, notes }),
        _ => Err(errs),
    }
}

/// The merged document's problems, for [`crate::layers::rule_problems`]: every system checks a
/// person's devices.toml the same way, whether or not it reads devices yet.
pub fn problems(m: &crate::layers::Merged) -> Vec<Problem> {
    match parse(&m.text) {
        Ok(_) => Vec::new(),
        Err(e) => vec![crate::layers::parser_problem(m, &e)],
    }
}

/// The (vendor, product) pairs an adapter matches on: the enabled profiles' devices. Empty means the
/// adapter registers nothing (no HID manager, no hook, no device opened).
pub fn wanted(profiles: &[Profile]) -> BTreeSet<(u16, u16)> {
    profiles.iter().filter(|p| p.enabled && p.gesture == Gesture::Press).map(|p| (p.vendor, p.product)).collect()
}

/// The enabled three-finger click profile, if any ([`parse`] allows at most one). The Mac reads the
/// trackpad only while there is one; the other systems do not read it yet.
pub fn trackpad(profiles: &[Profile]) -> Option<&Profile> {
    profiles.iter().find(|p| p.enabled && p.gesture == Gesture::ThreeFingerClick)
}

/// The most buttons one device can bind (a device has a handful; this keeps [`Buttons`] fixed-size).
pub const MAX_BUTTONS: usize = 8;

#[derive(Clone, Copy, Debug)]
struct Row {
    page: u16,
    usage: u16,
    linux_code: Option<u16>,
    action: Action,
    down: bool,
}

/// One opened device's buttons: every value the device reports goes in, a press's action comes
/// out once. Fixed-size, so feeding it values never allocates.
#[derive(Clone, Debug)]
pub struct Buttons {
    vendor: u16,
    product: u16,
    rows: [Option<Row>; MAX_BUTTONS],
}

impl Buttons {
    /// The buttons the enabled profiles bind on the device `vendor:product`, or None when none does
    /// (the adapter then leaves the device alone).
    pub fn for_device(profiles: &[Profile], vendor: u16, product: u16) -> Option<Buttons> {
        let mut rows = [None; MAX_BUTTONS];
        let mut n = 0;
        for p in profiles.iter().filter(|p| p.enabled && p.gesture == Gesture::Press && p.vendor == vendor && p.product == product).take(MAX_BUTTONS) {
            rows[n] = Some(Row { page: p.page, usage: p.usage, linux_code: p.linux_key.map(LinuxKey::code), action: p.action, down: false });
            n += 1;
        }
        (n > 0).then_some(Buttons { vendor, product, rows })
    }

    pub fn device(&self) -> (u16, u16) {
        (self.vendor, self.product)
    }

    /// Whether `page`/`usage` is one of this device's bound buttons (an adapter that cannot read a
    /// value's device, like a Windows keyboard hook, asks this before swallowing a key).
    pub fn binds(&self, page: u16, usage: u16) -> bool {
        self.rows.iter().flatten().any(|r| r.page == page && r.usage == usage)
    }

    /// One HID value from the device: the bound button's action when it goes from up to down, else
    /// None (its release, a repeat of a held value, any other usage).
    pub fn hid(&mut self, page: u16, usage: u16, value: i64) -> Option<Action> {
        let r = self.rows.iter_mut().flatten().find(|r| r.page == page && r.usage == usage)?;
        Self::edge(r, value != 0)
    }

    /// One Linux key event from the device after the hwdb remap (`value` 1 down, 0 up, 2 repeat).
    pub fn linux_key(&mut self, code: u16, value: i32) -> Option<Action> {
        let r = self.rows.iter_mut().flatten().find(|r| r.linux_code == Some(code))?;
        Self::edge(r, value != 0)
    }

    fn edge(r: &mut Row, down: bool) -> Option<Action> {
        let pressed = down && !r.down;
        r.down = down;
        pressed.then_some(r.action)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layers::{self, Kind, Layer};

    fn catalog() -> Vec<Profile> {
        parse(layers::builtin::DEVICES).unwrap_or_else(|e| panic!("{e:?}"))
    }

    /// The one line that turns the DJI profile on (examples/devices.toml and the starter settings document it).
    const ENABLE_DJI: &str = "device = [{ id = \"dji-mic-mini-2s\", enabled = true }]\n";

    /// The catalog with the DJI profile turned on by that one line.
    fn on() -> Vec<Profile> {
        merged(ENABLE_DJI).unwrap_or_else(|e| panic!("{e:?}"))
    }

    fn merged(person: &str) -> Result<Vec<Profile>, Vec<String>> {
        let m = layers::merge(Kind::Devices, &[Layer::builtin(Kind::Devices), Layer { origin: "/s/devices.toml".into(), text: person.to_string().into() }]).map_err(|p| vec![p.to_string()])?;
        parse(&m.text)
    }

    const VOLUME_UP: (u16, u16) = (0x0C, 0xE9);

    #[test]
    fn the_catalog_holds_the_dji_receiver_row() {
        let c = catalog();
        let dji = c.iter().find(|p| p.id == "dji-mic-mini-2s").expect("the DJI row");
        assert_eq!((dji.vendor, dji.product, dji.page, dji.usage), (11427, 16401, 0x0C, 0xE9));
        assert_eq!((dji.gesture, dji.action, dji.linux_key, dji.enabled), (Gesture::Press, Action::Toggle, Some(LinuxKey::Prog1), false));
        assert_eq!(dji.device_label(), "0x2CA3:0x4011");
        for must in ["USB", "single", "double-press", "pair"] {
            assert!(dji.notes.contains(must), "the notes say {must}: {}", dji.notes);
        }
    }

    #[test]
    fn every_catalog_profile_is_off_by_default() {
        let c = catalog();
        assert!(c.iter().all(|p| !p.enabled), "the catalog ships every profile off");
        assert!(wanted(&c).is_empty(), "so no system opens, watches or remaps-in-app any device");
        assert!(Buttons::for_device(&c, 0x2CA3, 0x4011).is_none());
    }

    #[test]
    fn one_line_turns_a_profile_on() {
        let on = on();
        let dji = on.iter().find(|p| p.id == "dji-mic-mini-2s").unwrap();
        assert!(dji.enabled && dji.vendor == 11427 && dji.action == Action::Toggle, "only enabled changes");
        assert_eq!(wanted(&on), BTreeSet::from([(0x2CA3, 0x4011)]));
        let long = merged("schema = 1\n[[device]]\nid = \"dji-mic-mini-2s\"\nenabled = true\n").unwrap();
        assert_eq!(long, on, "the [[device]] form is the same switch");
    }

    #[test]
    fn one_press_is_one_action_and_a_hold_or_release_is_none() {
        let mut b = Buttons::for_device(&on(), 0x2CA3, 0x4011).expect("bound");
        assert_eq!(b.hid(VOLUME_UP.0, VOLUME_UP.1, 1), Some(Action::Toggle));
        assert_eq!(b.hid(VOLUME_UP.0, VOLUME_UP.1, 1), None, "a repeated down value is the same press");
        assert_eq!(b.hid(VOLUME_UP.0, VOLUME_UP.1, 0), None, "the release");
        assert_eq!(b.hid(0x0C, 0xEA, 1), None, "another usage of the device is not bound");
        assert_eq!(b.hid(VOLUME_UP.0, VOLUME_UP.1, 1), Some(Action::Toggle), "the next press");
        assert!(b.binds(0x0C, 0xE9) && !b.binds(0x0C, 0xEA));
        let mut l = Buttons::for_device(&on(), 0x2CA3, 0x4011).unwrap();
        assert_eq!((l.linux_key(148, 1), l.linux_key(148, 2), l.linux_key(148, 0), l.linux_key(115, 1)), (Some(Action::Toggle), None, None, None));
    }

    #[test]
    fn another_device_is_never_bound() {
        assert!(Buttons::for_device(&on(), 0x05AC, 0x024F).is_none(), "a keyboard's Volume Up stays the system's");
        assert_eq!(wanted(&on()), BTreeSet::from([(0x2CA3, 0x4011)]));
    }

    #[test]
    fn synthetic_presses_start_and_stop_a_dictation() {
        use crate::dictation::{Dictation, Effect, Input, Settings};
        let mut d = Dictation::new(Settings::default());
        let t0 = std::time::Instant::now();
        let mut b = Buttons::for_device(&on(), 11427, 16401).unwrap();
        let feed = |b: &mut Buttons, d: &mut Dictation, v: i64| -> Vec<Effect> {
            match b.hid(0x0C, 0xE9, v) {
                Some(Action::Toggle) => d.handle(Input::Press, t0),
                Some(a) => panic!("unexpected {a:?}"),
                None => Vec::new(),
            }
        };
        assert!(feed(&mut b, &mut d, 1).contains(&Effect::StartMic), "the first press starts");
        assert!(feed(&mut b, &mut d, 0).is_empty());
        d.handle(Input::MicStarted, t0);
        assert!(feed(&mut b, &mut d, 1).contains(&Effect::StopMic), "the second press stops");
        assert!(feed(&mut b, &mut d, 0).is_empty());
    }

    #[test]
    fn the_person_turns_a_profile_off_or_remaps_it_field_by_field() {
        // Off is the default; an explicit off still reads as off.
        let off = merged("schema = 1\n[[device]]\nid = \"dji-mic-mini-2s\"\nenabled = false\n").unwrap();
        let dji = off.iter().find(|p| p.id == "dji-mic-mini-2s").unwrap();
        assert!(!dji.enabled && dji.vendor == 11427, "the catalog's fields stay, only enabled changes");
        assert!(wanted(&off).is_empty(), "nothing is opened");
        assert!(Buttons::for_device(&off, 11427, 16401).is_none());
        let start = merged("schema = 1\n[[device]]\nid = \"dji-mic-mini-2s\"\naction = \"start\"\n").unwrap();
        assert_eq!(start[0].action, Action::Start);
        assert_eq!(start[0].usage, 0xE9);
        let new = merged("schema = 1\n[[device]]\nid = \"pedal\"\nvendor = 1\nproduct = 2\npage = 12\nusage = 205\ngesture = \"press\"\naction = \"cancel\"\n").unwrap();
        assert_eq!(new.len(), catalog().len() + 1, "a new id is a new profile");
    }

    const ENABLE_TRACKPAD: &str = "device = [{ id = \"trackpad-three-finger-click\", enabled = true, hotkey = \"read-aloud\" }]\n";

    #[test]
    fn the_catalog_holds_the_trackpad_row_off() {
        let c = catalog();
        let t = c.iter().find(|p| p.id == "trackpad-three-finger-click").expect("the trackpad row");
        assert_eq!((t.gesture, t.action, t.hotkey.as_deref(), t.linux_key, t.enabled), (Gesture::ThreeFingerClick, Action::Toggle, None, None, false));
        assert!(trackpad(&c).is_none(), "off: the Mac reads no trackpad");
        for must in ["haptic", "three finger drag", "selection", "macOS"] {
            assert!(t.notes.contains(must), "the notes say {must}: {}", t.notes);
        }
    }

    #[test]
    fn one_line_turns_the_trackpad_on_with_a_hotkey_and_opens_no_device() {
        let on = merged(ENABLE_TRACKPAD).unwrap();
        let t = trackpad(&on).expect("on");
        assert_eq!((t.hotkey.as_deref(), t.action), (Some("read-aloud"), Action::Toggle));
        assert!(wanted(&on).is_empty(), "no USB device is opened for it");
        assert!(Buttons::for_device(&on, 0, 0).is_none());
        let both = merged("[[device]]\nid = \"trackpad-three-finger-click\"\nenabled = true\n[[device]]\nid = \"dji-mic-mini-2s\"\nenabled = true\n").unwrap();
        assert!(trackpad(&both).is_some() && wanted(&both) == BTreeSet::from([(0x2CA3, 0x4011)]), "both on: each its own way");
        let toggle = merged("device = [{ id = \"trackpad-three-finger-click\", enabled = true }]\n").unwrap();
        assert_eq!(trackpad(&toggle).map(|t| (t.action, t.hotkey.clone())), Some((Action::Toggle, None)), "without a hotkey: the catalog's dictation action");
    }

    #[test]
    fn trackpad_profiles_are_checked() {
        let e = merged("schema = 1\n[[device]]\nid = \"tp\"\ngesture = \"three-finger-click\"\nvendor = 1\nlinux_key = \"prog2\"\nhotkey = \"x\"\n").unwrap_err().join("\n");
        for must in ["vendor does not apply", "linux_key does not apply"] {
            assert!(e.contains(must), "{must}: {e}");
        }
        let e = merged("schema = 1\n[[device]]\nid = \"dji-mic-mini-2s\"\nhotkey = \"x\"\n").unwrap_err().join("\n");
        assert!(e.contains("only the three-finger click can press a hotkey"), "{e}");
        let e = merged("[[device]]\nid = \"trackpad-three-finger-click\"\nenabled = true\n[[device]]\nid = \"tp2\"\ngesture = \"three-finger-click\"\naction = \"toggle\"\n").unwrap_err().join("\n");
        assert!(e.contains("already uses the three-finger click"), "{e}");
        let e = parse("schema = 1\n[[device]]\nid = \"tp\"\ngesture = \"three-finger-click\"\naction = \"toggle\"\n[[device]]\nid = \"tp\"\ngesture = \"three-finger-click\"\naction = \"toggle\"\nenabled = false\n").unwrap_err().join("\n");
        assert!(e.contains("listed twice"), "{e}");
        let own = merged("schema = 1\n[[device]]\nid = \"mine\"\ngesture = \"three-finger-click\"\nhotkey = \"y\"\n").unwrap();
        assert_eq!(trackpad(&own).and_then(|p| p.hotkey.clone()).as_deref(), Some("y"), "a profile of one's own needs no action when it presses a hotkey");
        assert_eq!(trackpad(&own).map(|p| p.presses), Some(1), "one press by default: the entry's own multi-press");
    }

    #[test]
    fn presses_names_which_press_of_the_hotkey_one_gesture_is() {
        let third = merged("device = [{ id = \"trackpad-three-finger-click\", enabled = true, hotkey = \"read-aloud\", presses = 3 }]\n").unwrap();
        assert_eq!(trackpad(&third).map(|p| (p.hotkey.as_deref(), p.presses)), Some((Some("read-aloud"), 3)));
        for (bad, must) in [("presses = 0", "one of 1 to 9"), ("presses = 10", "one of 1 to 9"), ("presses = \"3\"", "whole number")] {
            let e = merged(&format!("device = [{{ id = \"trackpad-three-finger-click\", enabled = true, hotkey = \"x\", {bad} }}]\n")).unwrap_err().join("\n");
            assert!(e.contains(must), "{bad}: {e}");
        }
        let e = merged("device = [{ id = \"trackpad-three-finger-click\", enabled = true, presses = 2 }]\n").unwrap_err().join("\n");
        assert!(e.contains("presses applies only with hotkey"), "{e}");
    }

    #[test]
    fn bad_profiles_are_refused_with_their_reasons() {
        let e = merged("schema = 1\n[[device]]\nid = \"x\"\nvendor = 70000\ngesture = \"double\"\naction = \"explode\"\n").unwrap_err().join("\n");
        for must in ["not a 16-bit number", "product is missing", "gesture \"double\"", "action \"explode\""] {
            assert!(e.contains(must), "{must}: {e}");
        }
        let e = merged("schema = 1\n[[device]]\nid = \"dji-mic-mini-2s\"\nenabled = true\n[[device]]\nid = \"copy\"\nvendor = 11427\nproduct = 16401\npage = 12\nusage = 233\ngesture = \"press\"\naction = \"start\"\n").unwrap_err().join("\n");
        assert!(e.contains("already uses 0x2CA3:0x4011"), "{e}");
        let e = merged("schema = 1\n[[device]]\nid = \"dji-mic-mini-2s\"\nenabled = true\n[[device]]\nid = \"two\"\nvendor = 1\nproduct = 1\npage = 12\nusage = 233\ngesture = \"press\"\naction = \"start\"\nlinux_key = \"prog1\"\n").unwrap_err().join("\n");
        assert!(e.contains("linux_key prog1 is already"), "{e}");
    }
}
