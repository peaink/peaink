//! The Mac delivery tier, as phase 0 specifies it: the text goes on a transient clipboard whose
//! previous contents a keeper child holds, a tagged Cmd+V is posted at the HID point from a
//! private event source, then Return only if the same app (and, through Accessibility, the
//! same window) is still frontmost, and the keeper puts the clipboard back. It joins the
//! bridge's two Mac paths: the snippet delivery's keeper (MacSnippetDelivery.swift) and the
//! voice-send takeover's Return rule (VoiceSend.swift deliverMacTakeover).
//!
//! Key posting and focus reading are traits, so `--probe-mac-deliver` runs the whole tier on a
//! private pasteboard with a recorder that builds the real events and posts none.

use super::keeper::{Keeper, Save};
use super::pasteboard::{self, SAVE_CAP_BYTES};
use super::tap::DICTATION_EVENT_TAG;
use objc2_app_kit::{NSPasteboard, NSWorkspace};
use objc2_application_services::AXUIElement;
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::{CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation};
use std::time::Duration;

pub const KC_V: u16 = 9;
pub const KC_RETURN: u16 = 36;
/// After a Cmd+V, before the clipboard may change again: the app reads it asynchronously.
const PASTE_SETTLE: Duration = Duration::from_millis(120);
/// Espanso's restore_clipboard_delay, as the bridge.
const RESTORE_DELAY: Duration = Duration::from_millis(300);

/// One key press, down and up, from a private source (a held modifier cannot leak in), tagged
/// so our own taps pass it.
pub fn key_events(keycode: u16, flags: CGEventFlags) -> Option<[CFRetained<CGEvent>; 2]> {
    let src = CGEventSource::new(CGEventSourceStateID::Private)?;
    let down = CGEvent::new_keyboard_event(Some(&src), keycode, true)?;
    let up = CGEvent::new_keyboard_event(Some(&src), keycode, false)?;
    for e in [&down, &up] {
        CGEvent::set_flags(Some(e), flags);
        CGEvent::set_integer_value_field(Some(e), CGEventField::EventSourceUserData, DICTATION_EVENT_TAG);
    }
    Some([down, up])
}

pub trait Poster {
    fn press(&mut self, keycode: u16, flags: CGEventFlags) -> bool;
}

/// Posts at the HID point: real keys into the frontmost app. Only `--probe-mac-deliver --post`
/// (the operator's checklist) and the daemon ever construct it.
pub struct HidPoster;

impl Poster for HidPoster {
    fn press(&mut self, keycode: u16, flags: CGEventFlags) -> bool {
        let Some(evs) = key_events(keycode, flags) else { return false };
        for e in &evs {
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(e));
        }
        true
    }
}

/// Builds the same events and posts none; records what each would have carried.
#[derive(Default)]
pub struct Recorder(pub Vec<String>);

impl Poster for Recorder {
    fn press(&mut self, keycode: u16, flags: CGEventFlags) -> bool {
        let Some(evs) = key_events(keycode, flags) else { return false };
        for (e, dir) in evs.iter().zip(["down", "up"]) {
            let f = |x| CGEvent::integer_value_field(Some(e), x);
            self.0.push(format!(
                "key={} {dir} flags=0x{:x} tag={} source={}",
                f(CGEventField::KeyboardEventKeycode),
                CGEvent::flags(Some(e)).0,
                if f(CGEventField::EventSourceUserData) == DICTATION_EVENT_TAG { "inkwire" } else { "NONE" },
                // A private source carries a state id of its own: neither the combined session (0) nor the HID system (1).
                { let id = f(CGEventField::EventSourceStateID); if id != CGEventSourceStateID::CombinedSessionState.0 as i64 && id != CGEventSourceStateID::HIDSystemState.0 as i64 { "private".to_string() } else { format!("state-id={id}") } },
            ));
        }
        true
    }
}

pub trait Focus {
    fn front_pid(&self) -> Option<i32>;
    fn window(&self, pid: Option<i32>) -> Option<CFRetained<AXUIElement>>;
}

/// The real focus: NSWorkspace's frontmost app, Accessibility's focused window (None without
/// the grant, and then the app-level rule alone decides, as in the bridge).
pub struct SystemFocus;

impl Focus for SystemFocus {
    fn front_pid(&self) -> Option<i32> {
        NSWorkspace::sharedWorkspace().frontmostApplication().map(|a| a.processIdentifier())
    }
    fn window(&self, pid: Option<i32>) -> Option<CFRetained<AXUIElement>> {
        super::sys::focused_window(pid?)
    }
}

/// Both windows known and different -> Some(false); equal -> Some(true); either unknown -> None.
fn same_window(a: &Option<CFRetained<AXUIElement>>, b: &Option<CFRetained<AXUIElement>>) -> Option<bool> {
    Some(**a.as_ref()? == **b.as_ref()?)
}

pub struct Start {
    pub pid: Option<i32>,
    pub window: Option<CFRetained<AXUIElement>>,
}

pub fn start_of(focus: &dyn Focus) -> Start {
    let pid = focus.front_pid();
    Start { window: focus.window(pid), pid }
}

#[derive(Debug, Default)]
pub struct Report {
    pub pasted: bool,
    pub returned: bool,
    pub lines: Vec<String>,
}

/// What to deliver: the text, whether to press Return after it, and how long after the Cmd+V.
pub struct Request<'a> {
    pub text: &'a str,
    pub send_return: bool,
    pub return_delay: Duration,
}

/// Delivers `req.text`; fail-closed: no saved clipboard, nothing pasted.
pub fn deliver(req: &Request, pb: &NSPasteboard, keeper: &Keeper, poster: &mut dyn Poster, focus: &dyn Focus, start: &Start) -> Report {
    let Request { text, send_return, return_delay } = *req;
    let mut r = Report::default();
    let hold = match keeper.save(SAVE_CAP_BYTES) {
        Save::Held(h) => h,
        Save::OverCap(sizes) => {
            r.lines.push(format!("abort: the clipboard is over the cap [{sizes}]; nothing pasted"));
            return r;
        }
        Save::Failed(why) => {
            r.lines.push(format!("abort: {why}; nothing pasted"));
            return r;
        }
    };
    r.lines.push(format!("saved {} bytes in the keeper", hold.bytes));
    let cc = hold.write_paste_item(text, pb);
    if !poster.press(KC_V, CGEventFlags::MaskCommand) {
        r.lines.push(format!("could not post Cmd+V; clipboard {}", hold.restore(cc).map_or("restored".into(), |w| format!("not restored: {w}"))));
        return r;
    }
    r.pasted = true;
    r.lines.push(format!("pasted {} chars", text.chars().count()));
    std::thread::sleep(PASTE_SETTLE);
    if send_return {
        let now_pid = focus.front_pid();
        if start.pid.is_none() || now_pid != start.pid {
            r.lines.push("Return NOT sent: the frontmost app changed since the start".into());
        } else if same_window(&start.window, &focus.window(now_pid)) == Some(false) {
            r.lines.push("Return NOT sent: a different window of the same app has focus now".into());
        } else {
            std::thread::sleep(return_delay.saturating_sub(PASTE_SETTLE));
            let pid_then = focus.front_pid();
            if pid_then != start.pid || same_window(&start.window, &focus.window(pid_then)) == Some(false) {
                r.lines.push("Return NOT sent: focus moved during the paste".into());
            } else {
                r.returned = poster.press(KC_RETURN, CGEventFlags::empty());
                let how = if start.window.is_some() { "same app, same window (AX)" } else { "same app; window unknown (no AX)" };
                r.lines.push(format!("Return {} ({how})", if r.returned { "sent" } else { "could not be posted" }));
            }
        }
    }
    std::thread::sleep(RESTORE_DELAY);
    r.lines.push(match hold.restore(cc) {
        None => "clipboard restored by the keeper".into(),
        Some(why) => format!("clipboard not restored: {why}"),
    });
    let _ = pasteboard::change_count(pb);
    r
}
