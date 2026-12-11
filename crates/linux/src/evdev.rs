//! Every keyboard under `/dev/input`, read without root and without a grab (ported from the
//! Python client's `keys.py`). The seat's account is in group `input`; nothing calls
//! EVIOCGRAB, so Alt keeps working as a modifier everywhere. Key codes are physical, so the
//! layout does not matter: Left Alt 56, Right Alt 100.
//!
//! A keyboard is a device whose handlers include `kbd` and whose key bitmap has the letter
//! keys; devices whose name contains an ignored string (`ydotoold virtual device`, so automation
//! typing Alt never starts a recording) are skipped. Hot-plugged keyboards are found through
//! inotify on `/dev/input` (create, delete and attribute changes: udev grants access just after
//! the node appears), not by the Python client's rescan every 2 s: an idle reader wakes for
//! nothing but keys.

#[cfg(target_os = "linux")]
use std::ffi::CString;
#[cfg(target_os = "linux")]
use std::os::fd::RawFd;

pub const EV_KEY: u16 = 1;
const EVENT_SIZE: usize = 24; // struct input_event on 64-bit Linux
#[cfg(target_os = "linux")]
const KEY_MAX: usize = 0x2ff;
#[cfg(target_os = "linux")]
const DEVICES_FILE: &str = "/proc/bus/input/devices";
/// A device to hold open: (event path, name, the (vendor, product) of the profile that wants it, None for a keyboard).
type Wanted = (String, String, Option<(u16, u16)>);

/// Q..P, A..L, Z..M: a device with all of them is a keyboard.
fn letter_keys() -> impl Iterator<Item = usize> {
    (16..26).chain(30..39).chain(44..51)
}

#[derive(Debug, Clone, PartialEq)]
pub struct KeyEvent {
    /// The event's own timestamp, seconds.
    pub t: f64,
    pub code: u16,
    /// 1 press, 0 release, 2 autorepeat.
    pub value: i32,
}

/// Does the `B: KEY=` bitmap (hex longs, most significant first) have every bit?
fn has_bits(words: &[&str], bits: impl Iterator<Item = usize>) -> bool {
    let longs: Vec<u64> = words.iter().rev().map(|w| u64::from_str_radix(w, 16).unwrap_or(0)).collect();
    bits.into_iter().all(|b| longs.get(b / 64).is_some_and(|l| (l >> (b % 64)) & 1 == 1))
}

/// (event path, name) of every real keyboard in a `/proc/bus/input/devices` text.
pub fn parse_keyboards(text: &str, ignore: &[String]) -> Vec<(String, String)> {
    let mut found = Vec::new();
    for block in text.trim().split("\n\n") {
        let mut name = None;
        let mut handlers = None;
        let mut keys = None;
        for line in block.lines() {
            if let Some(n) = line.strip_prefix("N: Name=") {
                name = Some(n.trim_matches('"').to_string());
            } else if let Some(h) = line.strip_prefix("H: Handlers=") {
                handlers = Some(h.split_whitespace().map(str::to_string).collect::<Vec<_>>());
            } else if let Some(k) = line.strip_prefix("B: KEY=") {
                keys = Some(k.split_whitespace().map(str::to_string).collect::<Vec<_>>());
            }
        }
        let (Some(name), Some(hs), Some(keys)) = (name, handlers, keys) else { continue };
        let Some(ev) = hs.iter().find(|h| h.starts_with("event")) else { continue };
        if !hs.iter().any(|h| h == "kbd") {
            continue;
        }
        let words: Vec<&str> = keys.iter().map(String::as_str).collect();
        if !has_bits(&words, letter_keys()) {
            continue;
        }
        let lower = name.to_lowercase();
        if ignore.iter().any(|i| lower.contains(&i.to_lowercase())) {
            continue;
        }
        found.push((format!("/dev/input/{ev}"), name));
    }
    found
}

/// (event path, name, vendor, product) of every input device in a `/proc/bus/input/devices` text whose USB ids are in
/// `wanted`: a device profile's device (item 474), its button remapped by the packages' hwdb file to a spare key. Not a
/// keyboard (no letter keys), so [`parse_keyboards`] never lists it; read without a grab like the keyboards.
pub fn parse_profile_devices(text: &str, wanted: &std::collections::BTreeSet<(u16, u16)>) -> Vec<(String, String, u16, u16)> {
    let mut found = Vec::new();
    if wanted.is_empty() {
        return found;
    }
    for block in text.trim().split("\n\n") {
        let (mut name, mut id, mut ev) = (None, None, None);
        for line in block.lines() {
            if let Some(n) = line.strip_prefix("N: Name=") {
                name = Some(n.trim_matches('"').to_string());
            } else if let Some(i) = line.strip_prefix("I: ") {
                let field = |k: &str| i.split_whitespace().find_map(|f| f.strip_prefix(k)).and_then(|v| u16::from_str_radix(v, 16).ok());
                id = field("Vendor=").zip(field("Product="));
            } else if let Some(h) = line.strip_prefix("H: Handlers=") {
                ev = h.split_whitespace().find(|h| h.starts_with("event")).map(str::to_string);
            }
        }
        if let (Some(name), Some((v, p)), Some(ev)) = (name, id, ev) {
            if wanted.contains(&(v, p)) {
                found.push((format!("/dev/input/{ev}"), name, v, p));
            }
        }
    }
    found
}

/// Decode a buffer of `struct input_event`s; keys only (codes below 0x100: not mouse buttons).
pub fn decode(buf: &[u8]) -> Vec<KeyEvent> {
    buf.as_chunks::<EVENT_SIZE>()
        .0
        .iter()
        .filter_map(|c| {
            let sec = i64::from_ne_bytes(c[0..8].try_into().unwrap());
            let usec = i64::from_ne_bytes(c[8..16].try_into().unwrap());
            let typ = u16::from_ne_bytes(c[16..18].try_into().unwrap());
            let code = u16::from_ne_bytes(c[18..20].try_into().unwrap());
            let value = i32::from_ne_bytes(c[20..24].try_into().unwrap());
            (typ == EV_KEY && code < 0x100).then(|| KeyEvent { t: sec as f64 + usec as f64 / 1e6, code, value })
        })
        .collect()
}

#[cfg(target_os = "linux")]
pub struct Device {
    pub fd: RawFd,
    pub path: String,
    pub name: String,
    /// A device profile's device (its USB vendor and product), not a keyboard: its keys go to the profile's buttons,
    /// never to the double tap.
    pub profile: Option<(u16, u16)>,
}

#[cfg(target_os = "linux")]
/// The open keyboards; the caller polls [`KeyReader::fds`] and calls [`KeyReader::read`].
pub struct KeyReader {
    pub ignore: Vec<String>,
    /// The enabled device profiles' devices (vendor, product); empty: none is opened.
    pub wanted: std::collections::BTreeSet<(u16, u16)>,
    pub devices: Vec<Device>,
    pub errors: Vec<String>,
}

#[cfg(target_os = "linux")]
impl KeyReader {
    pub fn new(ignore: Vec<String>) -> Self {
        KeyReader { ignore, wanted: Default::default(), devices: Vec::new(), errors: Vec::new() }
    }

    /// Open new keyboards, close vanished ones: (added (path, name), removed paths).
    pub fn rescan(&mut self) -> (Vec<(String, String)>, Vec<String>) {
        let text = std::fs::read_to_string(DEVICES_FILE).unwrap_or_default();
        let mut want: Vec<Wanted> = parse_keyboards(&text, &self.ignore).into_iter().map(|(p, n)| (p, n, None)).collect();
        for (p, n, v, pr) in parse_profile_devices(&text, &self.wanted) {
            if !want.iter().any(|(wp, _, _)| *wp == p) {
                want.push((p, n, Some((v, pr))));
            }
        }
        let mut removed = Vec::new();
        self.devices.retain(|d| {
            let keep = want.iter().any(|(p, _, id)| *p == d.path && *id == d.profile);
            if !keep {
                unsafe { libc::close(d.fd) };
                removed.push(d.path.clone());
            }
            keep
        });
        let mut added = Vec::new();
        for (p, n, profile) in want {
            if self.devices.iter().any(|d| d.path == p) {
                continue;
            }
            let c = CString::new(p.clone()).unwrap();
            let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC) };
            if fd < 0 {
                let e = format!("{p}: {}", std::io::Error::last_os_error());
                if !self.errors.contains(&e) {
                    self.errors.push(e);
                }
                continue;
            }
            self.devices.push(Device { fd, path: p.clone(), name: n.clone(), profile });
            added.push((p, n));
        }
        (added, removed)
    }

    /// The device profile's device `fd` is, if it is one (else a keyboard).
    pub fn profile_of(&self, fd: RawFd) -> Option<(u16, u16)> {
        self.devices.iter().find(|d| d.fd == fd).and_then(|d| d.profile)
    }

    pub fn fds(&self) -> Vec<RawFd> {
        self.devices.iter().map(|d| d.fd).collect()
    }

    pub fn names(&self) -> Vec<String> {
        self.devices.iter().map(|d| d.name.clone()).collect()
    }

    /// Key events from one device; None if it went away (it is closed then).
    pub fn read(&mut self, fd: RawFd) -> Option<Vec<KeyEvent>> {
        let mut buf = [0u8; EVENT_SIZE * 64];
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::Interrupted {
                return Some(Vec::new());
            }
        }
        if n <= 0 {
            self.close(fd);
            return None;
        }
        Some(decode(&buf[..n as usize]))
    }

    fn close(&mut self, fd: RawFd) {
        self.devices.retain(|d| d.fd != fd);
        unsafe { libc::close(fd) };
    }

    /// Is the key physically down right now on any keyboard (EVIOCGKEY)?
    pub fn pressed(&self) -> Vec<u16> {
        let mut down = Vec::new();
        for d in &self.devices {
            let mut bits = [0u8; KEY_MAX / 8 + 1];
            // EVIOCGKEY(len) = _IOC(_IOC_READ, 'E', 0x18, len)
            let req = (2u64 << 30) | ((bits.len() as u64) << 16) | ((b'E' as u64) << 8) | 0x18;
            if unsafe { libc::ioctl(d.fd, req as _, bits.as_mut_ptr()) } < 0 {
                continue;
            }
            for (i, byte) in bits.iter().enumerate() {
                for b in 0..8 {
                    if byte >> b & 1 == 1 {
                        let k = (i * 8 + b) as u16;
                        if !down.contains(&k) {
                            down.push(k);
                        }
                    }
                }
            }
        }
        down
    }

    pub fn close_all(&mut self) {
        for d in self.devices.drain(..) {
            unsafe { libc::close(d.fd) };
        }
    }
}

#[cfg(target_os = "linux")]
/// inotify on `/dev/input`: readable when a device node appears, goes or changes access.
#[cfg(target_os = "linux")]
pub struct Hotplug {
    pub fd: RawFd,
    /// The config folder's watch on the same inotify (the display name, 2026-11-29): no poll of
    /// its own, a wakeup only when a file there is written, renamed in or removed.
    config_wd: Option<i32>,
    config_file: &'static str,
}

/// What a drain of the watch saw.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Changes {
    /// An `event*` node under `/dev/input` came, went or changed its access.
    pub input: bool,
    /// The config folder's named file was written, renamed in or removed.
    pub config: bool,
    /// Another settings file at the top of that folder (`*.toml`, a drop-in or `hosts` folder made or removed): the
    /// device profiles are read again (item 474). A file edited inside a drop-in folder raises nothing here.
    pub settings: bool,
}

/// Whether a name at the top of the settings folder is one of the settings' own (a TOML file, a drop-in folder, hosts).
pub fn is_settings_name(name: &[u8]) -> bool {
    !name.starts_with(b".") && (name.ends_with(b".toml") || name.ends_with(b".d") || name == b"hosts")
}

#[cfg(target_os = "linux")]
impl Hotplug {
    pub fn new() -> std::io::Result<Hotplug> {
        let h = Hotplug::config_only()?;
        let dir = CString::new("/dev/input").unwrap();
        if unsafe { libc::inotify_add_watch(h.fd, dir.as_ptr(), libc::IN_CREATE | libc::IN_DELETE | libc::IN_ATTRIB) } < 0 {
            let e = std::io::Error::last_os_error();
            unsafe { libc::close(h.fd) };
            return Err(e);
        }
        Ok(h)
    }

    /// No watch on `/dev/input`, only what [`Hotplug::watch_config`] adds: the GNOME daemon reads no
    /// keyboard, so a keyboard plugged in or out must not wake it.
    pub fn config_only() -> std::io::Result<Hotplug> {
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Hotplug { fd, config_wd: None, config_file: "" })
    }

    /// Watch a config folder too (it must exist): a file written there (closed after writing),
    /// renamed in or out, or removed, is reported by [`Hotplug::drain`] when its name is `file`.
    pub fn watch_config(&mut self, dir: &std::path::Path, file: &'static str) -> std::io::Result<()> {
        use std::os::unix::ffi::OsStrExt;
        let c = CString::new(dir.as_os_str().as_bytes()).map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
        let wd = unsafe { libc::inotify_add_watch(self.fd, c.as_ptr(), libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_MOVED_FROM | libc::IN_DELETE) };
        if wd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        self.config_wd = Some(wd);
        self.config_file = file;
        Ok(())
    }

    /// Drain the queued notifications: whether any named an `event*` node, or the config file.
    pub fn drain(&self) -> Changes {
        let mut any = Changes::default();
        let mut buf = [0u8; 4096];
        loop {
            let n = unsafe { libc::read(self.fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                return any;
            }
            let mut off = 0usize;
            while off + 16 <= n as usize {
                let wd = i32::from_ne_bytes(buf[off..off + 4].try_into().unwrap());
                let len = u32::from_ne_bytes(buf[off + 12..off + 16].try_into().unwrap()) as usize;
                let name = &buf[off + 16..(off + 16 + len).min(n as usize)];
                let name = &name[..name.iter().position(|&b| b == 0).unwrap_or(name.len())];
                if Some(wd) == self.config_wd {
                    any.config |= name == self.config_file.as_bytes();
                    any.settings |= is_settings_name(name);
                } else if name.starts_with(b"event") {
                    any.input = true;
                }
                off += 16 + len;
            }
        }
    }
}

/// Human names for the keys `--learn` may pick (the Python client's words).
pub fn key_name(code: u16) -> String {
    match code {
        56 => "左 Alt".into(),
        100 => "右 Alt".into(),
        29 => "左 Ctrl".into(),
        97 => "右 Ctrl".into(),
        42 => "左 Shift".into(),
        54 => "右 Shift".into(),
        125 => "左 Win".into(),
        126 => "右 Win".into(),
        58 => "Caps Lock".into(),
        57 => "空格".into(),
        1 => "Esc".into(),
        70 => "Scroll Lock".into(),
        119 => "Pause".into(),
        99 => "Print Screen".into(),
        c => format!("键 {c}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEVICES: &str = "I: Bus=0011 Vendor=0001 Product=0001 Version=ab83\nN: Name=\"AT Translated Set 2 keyboard\"\nH: Handlers=sysrq kbd leds event3 \nB: KEY=402000000 3803078f800d001 feffffdfffefffff fffffffffffffffe\n\nI: Bus=0019\nN: Name=\"Power Button\"\nH: Handlers=kbd event1 \nB: KEY=10000000000000 0\n\nI: Bus=0006\nN: Name=\"ydotoold virtual device\"\nH: Handlers=sysrq kbd event9 \nB: KEY=402000000 3803078f800d001 feffffdfffefffff fffffffffffffffe\n\nI: Bus=0003\nN: Name=\"Logitech mouse\"\nH: Handlers=mouse0 event5 \nB: KEY=1f0000 0 0 0 0\n";

    #[test]
    fn only_real_keyboards_and_not_the_ignored_ones() {
        let k = parse_keyboards(DEVICES, &["ydotoold virtual device".into()]);
        assert_eq!(k, vec![("/dev/input/event3".to_string(), "AT Translated Set 2 keyboard".to_string())]);
        assert_eq!(parse_keyboards(DEVICES, &[]).len(), 2);
    }

    #[test]
    fn events_decode_keys_only() {
        let mut buf = Vec::new();
        for (typ, code, value) in [(1u16, 56u16, 1i32), (0, 0, 0), (1, 0x110, 1), (1, 56, 0)] {
            buf.extend(5i64.to_ne_bytes());
            buf.extend(250_000i64.to_ne_bytes());
            buf.extend(typ.to_ne_bytes());
            buf.extend(code.to_ne_bytes());
            buf.extend(value.to_ne_bytes());
        }
        let e = decode(&buf);
        assert_eq!(e, vec![KeyEvent { t: 5.25, code: 56, value: 1 }, KeyEvent { t: 5.25, code: 56, value: 0 }]);
    }

    #[test]
    fn settings_names_are_the_toml_files_and_their_folders() {
        for n in ["devices.toml", "devices.local.toml", "config.toml", "devices.d", "hosts"] {
            assert!(is_settings_name(n.as_bytes()), "{n}");
        }
        for n in ["display-name", ".devices.toml.swp", "gpt-dictate", "devices.toml~"] {
            assert!(!is_settings_name(n.as_bytes()), "{n}");
        }
    }

    #[test]
    fn a_profile_device_is_found_by_its_usb_ids_and_only_when_wanted() {
        let text = "I: Bus=0003 Vendor=2ca3 Product=4011 Version=0100\nN: Name=\"Wireless Mic Rx Consumer Control\"\nH: Handlers=kbd event7 \nB: KEY=1000000000 0 0 0\n\nI: Bus=0003 Vendor=046d Product=c52b Version=0111\nN: Name=\"Logitech USB Receiver\"\nH: Handlers=sysrq kbd event3 \nB: KEY=ffff ffffffffffffffff\n";
        let wanted = std::collections::BTreeSet::from([(0x2ca3, 0x4011)]);
        assert_eq!(parse_profile_devices(text, &wanted), vec![("/dev/input/event7".to_string(), "Wireless Mic Rx Consumer Control".to_string(), 0x2ca3, 0x4011)]);
        assert!(parse_profile_devices(text, &Default::default()).is_empty(), "no profile: nothing opened");
        assert!(parse_keyboards(text, &[]).iter().all(|(p, _)| p != "/dev/input/event7"), "never a keyboard");
    }
}
