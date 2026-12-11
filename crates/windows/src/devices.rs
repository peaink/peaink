//! Device profiles on Windows (item 474; the owner's decision of 2026-12-11; the rules are dictation-core's `devices`).
//!
//! Windows cannot consume one device's key: Raw Input names the device a press came from but cannot stop the key
//! (`RIDEV_NOLEGACY` "is only for the mouse and keyboard"), and a consumer-control button such as the DJI receiver's
//! Volume Up reaches applications as the virtual key `VK_VOLUME_UP` with no device on it. So, while a profile's device
//! is connected and its profile is on, the keyboard hook swallows that virtual key from every keyboard and a press
//! runs the profile's action. A real keyboard's Volume Up does nothing during that time (the catalog's notes say so),
//! and the output volume is never changed to make up for it. With no enabled profile, or the device not connected,
//! nothing is armed and every key passes; Raw Input's arrival and removal notices are asked for only while a profile
//! is on. Every catalog profile is off by default (owner, 2026-12-11), so out of the box neither happens; one line in
//! the person's devices.toml turns one on (examples/devices.toml).
//!
//! [`Armed`] is the pure part (built on every host, tested on the Mac and under Wine): which virtual keys are bound
//! while armed, and the press edge. The Windows part (`os`) registers for the notices and lists the connected HID
//! devices by vendor and product.

use dictation_core::devices::{self, Action, Buttons, Profile};
use std::collections::BTreeSet;
use std::sync::Mutex;

/// What the keyboard hook's thread reads (the main thread sets it on a device's arrival or removal and at the start).
static ARMED: Mutex<Armed> = Mutex::new(Armed { buttons: Vec::new() });

/// Arms (or disarms) the hook; returns the devices armed before.
pub fn set_armed(a: Armed) -> Vec<(u16, u16)> {
    let mut g = ARMED.lock().unwrap_or_else(|e| e.into_inner());
    let before = g.devices();
    *g = a;
    before
}

/// The hook's question for one key event: never waits (a contended lock passes the key), allocates nothing.
pub fn hook_key(vk: u16, down: bool) -> Verdict {
    match ARMED.try_lock() {
        Ok(mut a) if a.is_armed() => a.key(vk, down),
        _ => Verdict::Pass,
    }
}

/// The consumer-control virtual keys Windows makes from a HID Consumer page usage (page 0x0C), and that usage.
pub const VK_USAGES: [(u16, u16); 7] = [
    (0xAD, 0xE2), // VK_VOLUME_MUTE      Mute
    (0xAE, 0xEA), // VK_VOLUME_DOWN      Volume Decrement
    (0xAF, 0xE9), // VK_VOLUME_UP        Volume Increment
    (0xB0, 0xB5), // VK_MEDIA_NEXT_TRACK Scan Next Track
    (0xB1, 0xB6), // VK_MEDIA_PREV_TRACK Scan Previous Track
    (0xB2, 0xB7), // VK_MEDIA_STOP       Stop
    (0xB3, 0xCD), // VK_MEDIA_PLAY_PAUSE Play/Pause
];
const CONSUMER: u16 = 0x0C;

/// The Consumer page usage of a virtual key, if Windows makes that key from one.
pub fn usage_of(vk: u16) -> Option<(u16, u16)> {
    VK_USAGES.iter().find(|(v, _)| *v == vk).map(|(_, u)| (CONSUMER, *u))
}

/// What the hook does with a key while armed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Not a bound key: Windows gets it.
    Pass,
    /// A bound key: nobody gets it (its release, a repeat).
    Swallow,
    /// A bound key's press: nobody gets it, and the action runs.
    Run(Action),
}

/// The buttons of every connected device whose profile is on; empty: nothing armed.
#[derive(Debug, Default, Clone)]
pub struct Armed {
    buttons: Vec<Buttons>,
}

impl Armed {
    /// Armed for the connected devices among the enabled profiles' (`connected`: vendor and product of each HID
    /// device present).
    pub fn new(profiles: &[Profile], connected: &BTreeSet<(u16, u16)>) -> Armed {
        let buttons = devices::wanted(profiles).into_iter().filter(|d| connected.contains(d)).filter_map(|(v, p)| Buttons::for_device(profiles, v, p)).collect();
        Armed { buttons }
    }

    pub fn is_armed(&self) -> bool {
        !self.buttons.is_empty()
    }

    /// The armed devices, for the log.
    pub fn devices(&self) -> Vec<(u16, u16)> {
        self.buttons.iter().map(Buttons::device).collect()
    }

    /// One key event from the hook (`down` false: its release). Allocates nothing.
    pub fn key(&mut self, vk: u16, down: bool) -> Verdict {
        let Some((page, usage)) = usage_of(vk) else { return Verdict::Pass };
        let Some(b) = self.buttons.iter_mut().find(|b| b.binds(page, usage)) else { return Verdict::Pass };
        match b.hid(page, usage, down as i64) {
            Some(a) => Verdict::Run(a),
            None => Verdict::Swallow,
        }
    }
}

/// The dictation action's code in a posted message (`WM_DEVICE`'s wParam), and back.
pub fn action_code(a: Action) -> usize {
    Action::ALL.iter().position(|x| *x == a).unwrap_or(0)
}

pub fn action_from_code(c: usize) -> Option<Action> {
    Action::ALL.get(c).copied()
}

#[cfg(windows)]
pub mod os {
    //! Raw Input's device notices (`RIDEV_DEVNOTIFY` on the resident's message-only window, which gets no
    //! broadcast `WM_DEVICECHANGE`) and the list of connected HID devices.
    use std::collections::BTreeSet;
    use windows_sys::Win32::UI::Input::*;

    /// Asks for `WM_INPUT_DEVICE_CHANGE` on `hwnd` for consumer-control devices (on), or stops (off). Notices only:
    /// no `RIDEV_INPUTSINK`, so no `WM_INPUT` for presses reaches a window that is never in front.
    pub fn notices(hwnd: windows_sys::Win32::Foundation::HWND, on: bool) -> Result<(), u32> {
        let rid = RAWINPUTDEVICE { usUsagePage: 0x0C, usUsage: 0x01, dwFlags: if on { RIDEV_DEVNOTIFY } else { RIDEV_REMOVE }, hwndTarget: if on { hwnd } else { std::ptr::null_mut() } };
        let ok = unsafe { RegisterRawInputDevices(&rid, 1, std::mem::size_of::<RAWINPUTDEVICE>() as u32) };
        if ok == 0 {
            Err(unsafe { windows_sys::Win32::Foundation::GetLastError() })
        } else {
            Ok(())
        }
    }

    /// The vendor and product of every connected HID (not keyboard or mouse) device.
    pub fn connected() -> BTreeSet<(u16, u16)> {
        let mut out = BTreeSet::new();
        let size = std::mem::size_of::<RAWINPUTDEVICELIST>() as u32;
        let mut n: u32 = 0;
        unsafe {
            if GetRawInputDeviceList(std::ptr::null_mut(), &mut n, size) != 0 || n == 0 {
                return out;
            }
            let mut list = vec![std::mem::zeroed::<RAWINPUTDEVICELIST>(); n as usize];
            let got = GetRawInputDeviceList(list.as_mut_ptr(), &mut n, size);
            if got == u32::MAX {
                return out;
            }
            for d in list.iter().take(got as usize).filter(|d| d.dwType == RIM_TYPEHID) {
                let mut info: RID_DEVICE_INFO = std::mem::zeroed();
                info.cbSize = std::mem::size_of::<RID_DEVICE_INFO>() as u32;
                let mut len = info.cbSize;
                let r = GetRawInputDeviceInfoW(d.hDevice, RIDI_DEVICEINFO, (&raw mut info).cast(), &mut len);
                if r != u32::MAX && r > 0 {
                    let h = info.Anonymous.hid;
                    if let (Ok(v), Ok(p)) = (u16::try_from(h.dwVendorId), u16::try_from(h.dwProductId)) {
                        out.insert((v, p));
                    }
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dictation_core::layers::builtin;

    /// The catalog as it ships: every profile off.
    fn shipped() -> Vec<Profile> {
        devices::parse(builtin::DEVICES).unwrap()
    }

    /// The catalog with the DJI profile turned on (the person's one line).
    fn catalog() -> Vec<Profile> {
        let mut c = shipped();
        c.iter_mut().filter(|p| p.id == "dji-mic-mini-2s").for_each(|p| p.enabled = true);
        c
    }

    #[test]
    fn off_by_default_nothing_is_armed_or_watched_even_with_the_receiver_connected() {
        let c = shipped();
        assert!(devices::wanted(&c).is_empty(), "no enabled profile: the resident asks for no Raw Input notices");
        let mut a = Armed::new(&c, &BTreeSet::from([(0x2CA3, 0x4011)]));
        assert!(!a.is_armed());
        assert_eq!(a.key(0xAF, true), Verdict::Pass, "Volume Up is never blocked");
    }

    #[test]
    fn nothing_is_armed_without_the_device_or_the_profile() {
        assert!(!Armed::new(&catalog(), &BTreeSet::new()).is_armed(), "the receiver not connected");
        assert!(!Armed::new(&catalog(), &BTreeSet::from([(0x046D, 0xC52B)])).is_armed(), "another device only");
        let mut off = catalog();
        off.iter_mut().for_each(|p| p.enabled = false);
        assert!(!Armed::new(&off, &BTreeSet::from([(0x2CA3, 0x4011)])).is_armed(), "the profile off");
        let mut a = Armed::new(&catalog(), &BTreeSet::new());
        assert_eq!(a.key(0xAF, true), Verdict::Pass, "unarmed: Volume Up passes");
    }

    #[test]
    fn armed_volume_up_toggles_once_per_press_and_is_always_swallowed() {
        let mut a = Armed::new(&catalog(), &BTreeSet::from([(0x2CA3, 0x4011), (0x046D, 0xC52B)]));
        assert_eq!(a.devices(), vec![(0x2CA3, 0x4011)]);
        assert_eq!(a.key(0xAF, true), Verdict::Run(Action::Toggle));
        assert_eq!(a.key(0xAF, true), Verdict::Swallow, "auto-repeat");
        assert_eq!(a.key(0xAF, false), Verdict::Swallow, "the release");
        assert_eq!(a.key(0xAF, true), Verdict::Run(Action::Toggle), "the next press");
        assert_eq!(a.key(0xAE, true), Verdict::Pass, "Volume Down still works");
        assert_eq!(a.key(0xAD, true), Verdict::Pass, "and mute");
        assert_eq!(a.key(0x41, true), Verdict::Pass, "and every other key");
    }

    #[test]
    fn action_codes_round_trip() {
        for a in Action::ALL {
            assert_eq!(action_from_code(action_code(a)), Some(a));
        }
        assert_eq!(action_from_code(99), None);
    }
}
