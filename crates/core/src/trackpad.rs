//! The trackpad's three-finger click (the owner's request of 2026-12-26): three fingers press the
//! trackpad down until it clicks, and a device profile's action runs in place of the click.
//!
//! One pure state machine, fed three streams by the shell:
//!
//! - **Touch frames**, each the whole set of contacts on one trackpad at that moment (the Mac reads
//!   them from the MultitouchSupport framework: tens of frames a second while a finger touches, none
//!   while nothing does). [`Clicks::frame`] keeps, per trackpad, which contacts touch, where each was
//!   when the current set of fingers formed, and how far they have moved since.
//! - **The trackpad's own button** ([`Clicks::button`]): the physical click, as the trackpad reports
//!   it (the Mac: MultitouchSupport's button state). Only this tells a press apart from "three finger
//!   drag", which makes its own left mouse down and up from fingers that merely touch and move, the
//!   same events a click makes (MiddleClick's maintainer: "there's no difference between a mouse event
//!   emulated by Three Finger Drag, and a real user input"). A shell without it says so
//!   ([`Clicks::new`]'s `button_known = false`): then the left mouse down itself is taken for the
//!   press, which is right only while three finger drag is off, and the shell must not run the
//!   gesture while it is on.
//! - **The left mouse down and up** the system makes, from a click or from three finger drag
//!   ([`Clicks::mouse_down`], [`Clicks::mouse_up`]). A down while three still fingers touch is held
//!   ([`Down::Hold`]): the shell keeps it from the app under the pointer, so the selection is still
//!   there to be copied, until the gesture is decided: [`Fire`] (from [`Clicks::button`]) or
//!   [`Up::Fire`], and the shell runs the action and keeps the release from the app as well; or the
//!   click is given back as it came, at once ([`Frame::replay`]) or with its release ([`Up::Replay`]).
//!
//! The gesture: a physical click while exactly three fingers touch, none of them a palm, none moved
//! more than [`Tuning::still_mm`] (their centre) or [`Tuning::spread_mm`] (one alone) since those
//! three formed, released within [`Tuning::max_hold_ms`] of the press while they still touch, with
//! no fourth contact meanwhile. Everything else is given back as it came:
//!
//! - a light three-finger tap: no physical click. A mouse down the system makes for it (three finger
//!   drag, or a tap that clicks) is held and given back with its release ([`Up::Replay`]);
//! - a three-finger swipe or drag: the fingers moved before the down ([`Down::Pass`]) or while it is
//!   held ([`Frame::replay`]: given back at once, and the drag goes on from there);
//! - one-, two-, four- and five-finger clicks: the count is not three ([`Down::Pass`]); a fourth
//!   finger landing while a click is held gives it back ([`Frame::replay`]);
//! - a resting palm: a contact longer than [`Tuning::palm_mm`] ([`Down::Pass`]);
//! - a press that then moves as a drag: the movement gives the click back ([`Frame::replay`]), and
//!   the release finds nothing held.
//!
//! The action runs on the release, not the press: only then is it known that the press did not turn
//! into a drag. The haptic is the trackpad's own click, which its firmware makes on the press.
//!
//! No allocation and no I/O: fixed arrays, so a frame every few milliseconds costs nothing over
//! time. The caller owns the clock (milliseconds on any monotonic scale).

/// The most contacts one frame may hold that are tracked one by one; more are only counted.
pub const MAX_TRACKED: usize = 5;

/// The most trackpads tracked at once (the built-in one and an external one, with room to spare).
pub const MAX_PADS: usize = 4;

/// How many contacts touching arm the shell's tap ([`Clicks::armed`]).
pub const ARM_AT: usize = 2;

/// One contact in a frame, in millimetres from the trackpad's corner.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Contact {
    /// The framework's id for this contact, stable from landing to lifting.
    pub id: i32,
    pub x_mm: f32,
    pub y_mm: f32,
    /// The contact's longer axis, in millimetres: a fingertip is about 8 to 15, a resting palm more.
    pub major_mm: f32,
    /// Whether the contact touches the surface (a hovering, lingering or lifting one does not count).
    pub touching: bool,
    /// How hard it presses, in the framework's own units (0 where the shell has none). The contacts' sum is how
    /// a Force Touch trackpad's click shows (the owner's MacBook Pro, two try-outs on 2026-12-26): six three-finger
    /// clicks peaked at 264 to 575 (one's own down came at 163, on the way up), while three resting fingers, three
    /// finger drag's own down held, stayed at 89 to 120 and drifted to 154 at most before a press.
    pub pressure: f32,
}

/// The numbers the gesture is decided by.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tuning {
    /// How far the three fingers' centre may move from where they formed before they are a swipe or
    /// a drag, not a press. A press rolls the fingertips by about a millimetre.
    pub still_mm: f32,
    /// How far one finger may move on its own (a pinch or spread) before the press is not one.
    pub spread_mm: f32,
    /// A contact whose longer axis exceeds this is a palm, not a finger.
    pub palm_mm: f32,
    /// A click held down longer than this is not the gesture: it is given back as it came.
    pub max_hold_ms: u64,
    /// Three still fingers pressing with a pressure sum of at least this are the physical press (see
    /// [`Contact::pressure`]: 46 above the most a resting hand reached, 64 below the lowest peak of a click). A
    /// press too light to reach it is missed, which is better than reading aloud for a resting hand.
    pub press_sum: f32,
    /// After a press, a sum at or below this is its release (above a resting hand's 100 or so, so a hand that
    /// relaxes onto the trackpad after the press releases it).
    pub release_sum: f32,
}

impl Default for Tuning {
    fn default() -> Self {
        Tuning { still_mm: 3.0, spread_mm: 5.0, palm_mm: 30.0, max_hold_ms: 1500, press_sum: 200.0, release_sum: 130.0 }
    }
}

/// The answer to a left mouse down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Down {
    /// The gesture may be under way: keep the down from the app until it is decided.
    Hold,
    /// Not the gesture: the down goes on as it came.
    Pass,
}

/// The answer to a left mouse up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Up {
    /// The gesture, decided now: run the action, and keep this release from the app too.
    Fire,
    /// The gesture fired already ([`Fire`] from [`Clicks::button`]): keep this release from the app.
    Swallow,
    /// A held down that was not the gesture: give the held down back, then this release.
    Replay,
    /// Nothing was held (or it was given back already): the release goes on as it came.
    Pass,
}

/// The gesture, decided on the trackpad's own release: run the action. The left mouse up that
/// follows is [`Up::Swallow`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fire;

/// What a frame changed, for the shell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Frame {
    /// [`Clicks::armed`]: the shell needs to see mouse downs and ups only while this is true (the Mac
    /// switches its tap on only then).
    pub armed: bool,
    /// The held down is not the gesture (the fingers moved, or a fourth contact landed): give it back
    /// now; its release goes on as it comes.
    pub replay: bool,
    /// The gesture, decided on this frame (the press's pressure fell back: its release): run the action. The left
    /// mouse up that follows is [`Up::Swallow`].
    pub fire: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct Finger {
    id: i32,
    /// Where it was when the current set of fingers formed, and where it is now.
    x0: f32,
    y0: f32,
    x: f32,
    y: f32,
}

#[derive(Clone, Copy, Debug, Default)]
struct Pad {
    pad: u64,
    used: bool,
    /// Contacts touching in the last frame (all of them, tracked or not).
    touching: usize,
    /// A palm-sized contact was in the last frame.
    palm: bool,
    fingers: [Finger; MAX_TRACKED],
    tracked: usize,
    /// The set moved beyond `still_mm`/`spread_mm` since it formed.
    moved: bool,
    /// The trackpad's own button is down (or the fingers' pressure says it is), since when.
    button: Option<u64>,
    /// The press came from the pressure sum, so its fall is the release.
    by_pressure: bool,
}

impl Pad {
    fn three(&self) -> bool {
        self.touching == 3 && !self.palm
    }

    /// Still the gesture at a release: nothing moved, no palm or fourth contact, a finger still on.
    fn still(&self) -> bool {
        !self.moved && !self.palm && (1..=3).contains(&self.touching)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Held {
    No,
    /// A down is held, on trackpad slot `pad`; `pressed`: when the physical click went down.
    Yes { pad: usize, pressed: Option<u64> },
    /// The gesture fired; the left mouse up still to come is swallowed.
    Fired,
    /// The held down was given back ([`Frame::replay`]); its release goes on as it came.
    GivenBack,
}

/// The gesture's state over every trackpad.
#[derive(Clone, Debug)]
pub struct Clicks {
    pub tuning: Tuning,
    /// Whether the shell feeds [`Clicks::button`]. Without it, a held down is itself the press.
    pub button_known: bool,
    pads: [Pad; MAX_PADS],
    held: Held,
    /// The latest time any input carried.
    last_t: u64,
}

impl Clicks {
    pub fn new(tuning: Tuning, button_known: bool) -> Clicks {
        Clicks { tuning, button_known, pads: [Pad::default(); MAX_PADS], held: Held::No, last_t: 0 }
    }

    fn slot(&mut self, pad: u64) -> usize {
        if let Some(i) = self.pads.iter().position(|p| p.used && p.pad == pad) {
            return i;
        }
        // A new trackpad takes a free slot, else the first one not holding the click.
        let held = match self.held {
            Held::Yes { pad, .. } => Some(pad),
            _ => None,
        };
        let free = self.pads.iter().position(|p| !p.used);
        let i = free.or_else(|| (0..MAX_PADS).find(|i| Some(*i) != held)).unwrap_or_default();
        self.pads[i] = Pad { pad, used: true, ..Pad::default() };
        i
    }

    /// Whether the shell must see mouse downs and ups now: some trackpad has two or more contacts
    /// touching, or a down is held or fired. Two, not three: fingers land a frame or more apart, so
    /// the shell's tap is on before the third lands and before three finger drag's own down, which
    /// it makes as the fingers touch (switching a tap on is a message to the window server, and a down
    /// that passes the tap first would reach the app). One finger, the common case, never arms it.
    pub fn armed(&self) -> bool {
        matches!(self.held, Held::Yes { .. } | Held::Fired) || self.pads.iter().any(|p| p.used && p.touching >= ARM_AT)
    }

    /// One frame from trackpad `pad` (any number that stays the same for that trackpad): every
    /// contact on it now. An empty frame means nothing touches it.
    pub fn frame(&mut self, pad: u64, contacts: &[Contact]) -> Frame {
        self.frame_at(pad, self.last_t, contacts)
    }

    /// [`Clicks::frame`] at `t_ms`: the time a press read from the fingers' pressure starts or ends.
    pub fn frame_at(&mut self, pad: u64, t_ms: u64, contacts: &[Contact]) -> Frame {
        self.last_t = self.last_t.max(t_ms);
        let t = self.tuning;
        let i = self.slot(pad);
        let p = &mut self.pads[i];
        let touching = contacts.iter().filter(|c| c.touching);
        let before = p.touching;
        p.touching = touching.clone().count();
        p.palm = touching.clone().any(|c| c.major_mm > t.palm_mm);
        let grew = p.touching > before;
        let same = p.tracked == p.touching.min(MAX_TRACKED) && touching.clone().take(MAX_TRACKED).all(|c| p.fingers[..p.tracked].iter().any(|f| f.id == c.id));
        if !same {
            // The set of fingers changed. A finger landing starts the set again where they are now; a
            // finger lifting leaves the others their origins, so a drag cannot hide behind it.
            let mut next = [Finger::default(); MAX_TRACKED];
            let mut n = 0;
            for c in touching.clone().take(MAX_TRACKED) {
                let old = p.fingers[..p.tracked].iter().find(|f| f.id == c.id).copied();
                next[n] = Finger { id: c.id, x0: c.x_mm, y0: c.y_mm, x: c.x_mm, y: c.y_mm };
                if let (Some(o), false) = (old, grew) {
                    next[n].x0 = o.x0;
                    next[n].y0 = o.y0;
                }
                n += 1;
            }
            p.fingers = next;
            p.tracked = n;
            if grew {
                p.moved = false;
            }
        } else {
            for c in touching.take(MAX_TRACKED) {
                if let Some(f) = p.fingers[..p.tracked].iter_mut().find(|f| f.id == c.id) {
                    f.x = c.x_mm;
                    f.y = c.y_mm;
                }
            }
        }
        if p.tracked > 0 {
            let n = p.tracked as f32;
            let (mut cx, mut cy, mut spread) = (0.0f32, 0.0f32, false);
            for f in &p.fingers[..p.tracked] {
                let (dx, dy) = (f.x - f.x0, f.y - f.y0);
                cx += dx / n;
                cy += dy / n;
                spread |= dx.hypot(dy) > t.spread_mm;
            }
            if cx.hypot(cy) > t.still_mm || spread {
                p.moved = true;
            }
        }
        // The press from the fingers' pressure: three still fingers summing press_sum or more, released when the
        // sum falls to release_sum.
        let sum: f32 = contacts.iter().filter(|c| c.touching).map(|c| c.pressure).sum();
        let p = &self.pads[i];
        let edge = match (p.button, p.by_pressure) {
            (None, _) if p.three() && !p.moved && sum >= t.press_sum => Some(true),
            (Some(_), true) if sum <= t.release_sum => Some(false),
            _ => None,
        };
        let mut replay = false;
        if let Held::Yes { pad: h, .. } = self.held {
            let hp = &self.pads[h];
            // While held: movement, a fourth contact or a palm gives the down back. Fingers lifting do
            // not: the release decides.
            if h == i && (hp.moved || (grew && hp.touching > 3) || hp.palm) {
                self.held = Held::GivenBack;
                replay = true;
            }
        }
        let mut fire = false;
        if let Some(down) = edge {
            fire = self.button_slot(i, down, t_ms).is_some();
            self.pads[i].by_pressure = down;
        }
        Frame { armed: self.armed(), replay, fire }
    }

    /// The trackpad's own button went down or up at `t_ms` (the physical click).
    pub fn button(&mut self, pad: u64, down: bool, t_ms: u64) -> Option<Fire> {
        self.last_t = self.last_t.max(t_ms);
        let i = self.slot(pad);
        self.pads[i].by_pressure = false;
        self.button_slot(i, down, t_ms)
    }

    fn button_slot(&mut self, i: usize, down: bool, t_ms: u64) -> Option<Fire> {
        self.pads[i].button = down.then_some(t_ms);
        match self.held {
            Held::Yes { pad: h, pressed: None } if h == i && down => {
                self.held = Held::Yes { pad: h, pressed: Some(t_ms) };
                None
            }
            Held::Yes { pad: h, pressed: Some(at) } if h == i && !down => {
                if self.pads[h].still() && t_ms.saturating_sub(at) <= self.tuning.max_hold_ms {
                    self.held = Held::Fired;
                    Some(Fire)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Whether a down is held or the gesture fired and its release is still to come: a drag or a
    /// pressure stage now belongs to that click and stays from the app with it.
    pub fn mouse_held(&self) -> bool {
        matches!(self.held, Held::Yes { .. } | Held::Fired)
    }

    /// The system's left mouse down, at `t_ms`.
    pub fn mouse_down(&mut self, t_ms: u64) -> Down {
        self.last_t = self.last_t.max(t_ms);
        if matches!(self.held, Held::Yes { .. } | Held::Fired) {
            return Down::Pass;
        }
        match self.pads.iter().position(|p| p.used && p.three() && !p.moved) {
            Some(pad) => {
                let pressed = if self.button_known { self.pads[pad].button } else { Some(t_ms) };
                self.held = Held::Yes { pad, pressed };
                Down::Hold
            }
            None => {
                self.held = Held::No;
                Down::Pass
            }
        }
    }

    /// The system's left mouse up, at `t_ms`.
    pub fn mouse_up(&mut self, t_ms: u64) -> Up {
        self.last_t = self.last_t.max(t_ms);
        match std::mem::replace(&mut self.held, Held::No) {
            Held::No | Held::GivenBack => Up::Pass,
            Held::Fired => Up::Swallow,
            Held::Yes { pad, pressed: Some(at) } if self.pads[pad].still() && t_ms.saturating_sub(at) <= self.tuning.max_hold_ms => Up::Fire,
            Held::Yes { .. } => Up::Replay,
        }
    }

    /// The shell gave up on what it held (its tap was switched off, it starts over after sleep):
    /// forget it, so the next release is not taken for the gesture.
    pub fn reset_held(&mut self) {
        self.held = Held::No;
    }

    /// A trackpad went away: forget its fingers (and a down held on it).
    pub fn forget(&mut self, pad: u64) {
        for i in 0..MAX_PADS {
            if self.pads[i].used && self.pads[i].pad == pad {
                self.pads[i] = Pad::default();
                if matches!(self.held, Held::Yes { pad, .. } if pad == i) {
                    self.held = Held::No;
                }
            }
        }
    }
}

/// What a recording does when played through the gesture ([`replay`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Replay {
    /// One line per decision: `<t> down Hold`, `<t> up Swallow`, `<t> button fire`, `<t> replay`.
    pub lines: Vec<String>,
    /// How many times the action ran.
    pub fires: usize,
    /// Held downs given back (at once, or with their release).
    pub given_back: usize,
    /// Held downs that were neither the gesture nor given back: always 0, or a click was lost.
    pub eaten: usize,
}

/// Plays a recording made by the Mac's `dictation trackpad record` (JSON lines: `start`, `frame`,
/// `button`, `mouse`; `verdict` lines and unknown keys are ignored) through the gesture, as the
/// Mac's callbacks feed it. `button_known` defaults to the recording's `start.button_state` (true when absent: the
/// Mac uses the trackpad's button state wherever the framework reports it).
/// The fixtures under `inkwire/tool/fixtures/trackpad/` are recordings in this format.
pub fn replay(jsonl: &str, button_known: Option<bool>) -> Result<Replay, String> {
    use serde_json::Value;
    let mut c: Option<Clicks> = None;
    let mut r = Replay::default();
    let (mut held, mut contacts) = (0usize, Vec::with_capacity(MAX_TRACKED * 2));
    for (n, line) in jsonl.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let v: Value = serde_json::from_str(line).map_err(|e| format!("line {}: {e}", n + 1))?;
        let t = v.get("t").and_then(Value::as_u64).unwrap_or(0);
        if let Some(s) = v.get("start") {
            let button = s.get("button_state").and_then(Value::as_bool).unwrap_or(true);
            c = Some(Clicks::new(Tuning::default(), button_known.unwrap_or(button)));
            continue;
        }
        let c = c.get_or_insert_with(|| Clicks::new(Tuning::default(), button_known.unwrap_or(true)));
        if let Some(f) = v.get("frame") {
            let pad = f.get("pad").and_then(Value::as_u64).unwrap_or(0);
            contacts.clear();
            for x in f.get("touches").and_then(Value::as_array).into_iter().flatten() {
                let num = |k: &str| x.get(k).and_then(Value::as_f64).unwrap_or(0.0) as f32;
                let state = x.get("state").and_then(Value::as_i64).unwrap_or(4);
                contacts.push(Contact { id: x.get("id").and_then(Value::as_i64).unwrap_or(0) as i32, x_mm: num("x_mm"), y_mm: num("y_mm"), major_mm: num("major"), touching: matches!(state, 3 | 4), pressure: num("pressure") });
            }
            let f = c.frame_at(pad, t, &contacts);
            if f.replay {
                r.given_back += 1;
                r.lines.push(format!("{t} replay"));
            }
            if f.fire {
                r.fires += 1;
                r.lines.push(format!("{t} pressure fire"));
            }
        } else if let Some(b) = v.get("button") {
            let pad = b.get("pad").and_then(Value::as_u64).unwrap_or(0);
            let bit = |k: &str| b.get(k).and_then(Value::as_i64).unwrap_or(0) & 1 != 0;
            if bit("pressed") {
                c.button(pad, true, t);
            }
            if bit("released") && c.button(pad, false, t).is_some() {
                r.fires += 1;
                r.lines.push(format!("{t} button fire"));
            }
        } else if let Some(m) = v.get("mouse") {
            match m.get("type").and_then(Value::as_str) {
                Some("down") => {
                    let d = c.mouse_down(t);
                    held += usize::from(d == Down::Hold);
                    r.lines.push(format!("{t} down {d:?}"));
                }
                Some("up") => {
                    let u = c.mouse_up(t);
                    match u {
                        Up::Fire => r.fires += 1,
                        Up::Replay => r.given_back += 1,
                        _ => {}
                    }
                    r.lines.push(format!("{t} up {u:?}"));
                }
                _ => {}
            }
        }
    }
    r.eaten = held.saturating_sub(r.fires + r.given_back);
    Ok(r)
}

/// The gestures a person's check asks for, one at a time (the Mac's `dictation trackpad watch --expect`).
pub const CHECK_CASES: [(&str, &str, bool); 9] = [
    ("press3", "Rest three fingers on the trackpad, press until it clicks, let go.", true),
    ("tap3", "Tap lightly with three fingers, without pressing (no click).", false),
    ("swipe3", "Swipe three fingers left or right across the trackpad.", false),
    ("drag3", "With three fingers resting lightly, slide them a few centimetres (three finger drag), then lift.", false),
    ("press-drag3", "Press three fingers until it clicks, keep pressing and slide them, then let go.", false),
    ("click1", "Click once with one finger (somewhere harmless, such as the desktop).", false),
    ("click2", "Click once with two fingers, then press Escape if a menu opens.", false),
    ("click4", "Press four fingers until it clicks, let go.", false),
    ("palm", "Rest your palm on the trackpad and click with one finger.", false),
];

/// What a recording of one asked-for gesture shows ([`check`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    /// The recording holds the gesture asked for (else its verdict means nothing).
    pub seen: bool,
    /// How many times the action would have run.
    pub fires: usize,
    /// What was seen, for the person: fingers at each click, the pressure peak with three fingers, movement.
    pub what: String,
}

impl Check {
    /// `PASS`, `FAIL` or `NOT-SEEN` for a case that should (`fire`) or should not run the action.
    pub fn verdict(&self, fire: bool) -> &'static str {
        match (self.seen, self.fires == usize::from(fire)) {
            (false, _) => "NOT-SEEN",
            (true, true) => "PASS",
            (true, false) => "FAIL",
        }
    }
}

/// Reads a recording of the gesture `case` ([`CHECK_CASES`]): whether it holds that gesture, and what the
/// three-finger click would have done with it.
pub fn check(jsonl: &str, case: &str) -> Result<Check, String> {
    use serde_json::Value;
    let r = replay(jsonl, None)?;
    let tuning = Tuning::default();
    // Per frame: touching count, pressure sum, centre; per mouse down: the touching count then.
    let (mut n_now, mut downs, mut max_n) = (0usize, Vec::new(), 0usize);
    let (mut start3, mut move3, mut peak3, mut first3, mut last3) = (None::<(f32, f32)>, 0.0f32, 0.0f32, None::<u64>, 0u64);
    let mut pressed_then_moved = false;
    for line in jsonl.lines().filter(|l| !l.trim().is_empty()) {
        let v: Value = serde_json::from_str(line).map_err(|e| e.to_string())?;
        let t = v.get("t").and_then(Value::as_u64).unwrap_or(0);
        if let Some(f) = v.get("frame") {
            let touching: Vec<&Value> = f.get("touches").and_then(Value::as_array).into_iter().flatten().filter(|x| matches!(x.get("state").and_then(Value::as_i64), Some(3 | 4) | None)).collect();
            n_now = touching.len();
            max_n = max_n.max(n_now);
            if n_now == 3 {
                let num = |x: &Value, k: &str| x.get(k).and_then(Value::as_f64).unwrap_or(0.0) as f32;
                let (cx, cy) = touching.iter().fold((0.0, 0.0), |(a, b), x| (a + num(x, "x_mm") / 3.0, b + num(x, "y_mm") / 3.0));
                let sum: f32 = touching.iter().map(|x| num(x, "pressure")).sum();
                peak3 = peak3.max(sum);
                let (x0, y0) = *start3.get_or_insert((cx, cy));
                move3 = move3.max((cx - x0).hypot(cy - y0));
                if peak3 >= tuning.press_sum && move3 >= 10.0 {
                    pressed_then_moved = true;
                }
                first3.get_or_insert(t);
                last3 = t;
            }
        } else if v.get("mouse").and_then(|m| m.get("type")).and_then(Value::as_str) == Some("down") {
            downs.push(n_now);
        }
    }
    let three_ms = first3.map(|f| last3.saturating_sub(f)).unwrap_or(0);
    let seen = match case {
        "press3" => downs.contains(&3),
        "tap3" => first3.is_some() && three_ms <= 400 && peak3 < tuning.press_sum && move3 < 5.0,
        "swipe3" => move3 >= 20.0 && peak3 < tuning.press_sum,
        "drag3" => downs.contains(&3) && move3 >= 10.0 && peak3 < tuning.press_sum,
        "press-drag3" => pressed_then_moved,
        "click1" => downs.contains(&1),
        "click2" => downs.contains(&2),
        "click4" => downs.contains(&4),
        // The trackpad reports no palm (macOS leaves it out of the touches), so only the click is checked.
        "palm" => !downs.is_empty() && !downs.contains(&3),
        other => return Err(format!("unknown case {other}: one of {}", CHECK_CASES.map(|c| c.0).join(", "))),
    };
    let what = format!(
        "fingers at each click {:?}; most fingers {max_n}; with three fingers: pressure peak {peak3:.0} (a press from {:.0}), moved {move3:.0} mm, touching {three_ms} ms; the action would run {} time(s)",
        downs, tuning.press_sum, r.fires
    );
    Ok(Check { seen, fires: r.fires, what })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAD: u64 = 7;

    fn finger(id: i32, x: f32, y: f32) -> Contact {
        Contact { id, x_mm: x, y_mm: y, major_mm: 10.0, touching: true, pressure: 0.0 }
    }

    /// Three fingers side by side, offset by (dx, dy) mm.
    fn three(dx: f32, dy: f32) -> [Contact; 3] {
        [finger(1, 40.0 + dx, 30.0 + dy), finger(2, 60.0 + dx, 32.0 + dy), finger(3, 80.0 + dx, 30.0 + dy)]
    }

    /// One step of a recorded or synthetic sequence.
    enum S<'a> {
        /// A touch frame.
        F(&'a [Contact]),
        /// The trackpad's own button, down or up, at a time.
        B(bool, u64),
        /// The system's left mouse down or up.
        Down(u64),
        Up(u64),
    }

    #[derive(Debug, Default, PartialEq)]
    struct Out {
        downs: Vec<Down>,
        ups: Vec<Up>,
        fired_on_button: usize,
        replays: usize,
        /// How many times the action ran.
        fires: usize,
    }

    impl Out {
        /// How many times the action ran.
        fn fired(&self) -> usize {
            self.fired_on_button + self.ups.iter().filter(|u| **u == Up::Fire).count()
        }
        /// Whether some down the app should have had was kept from it for good.
        fn eaten(&self) -> bool {
            let held = self.downs.iter().filter(|d| **d == Down::Hold).count();
            let given = self.replays + self.ups.iter().filter(|u| **u == Up::Replay).count();
            held != given + self.fired()
        }
    }

    fn run_with(button_known: bool, steps: &[S]) -> Out {
        let mut c = Clicks::new(Tuning::default(), button_known);
        let mut o = Out::default();
        for s in steps {
            match s {
                S::F(f) => o.replays += usize::from(c.frame(PAD, f).replay),
                S::B(d, t) => o.fired_on_button += usize::from(c.button(PAD, *d, *t).is_some()),
                S::Down(t) => o.downs.push(c.mouse_down(*t)),
                S::Up(t) => o.ups.push(c.mouse_up(*t)),
            }
        }
        assert!(!o.eaten(), "every held down is either the gesture or given back: {o:?}");
        o.fires = o.fired();
        o
    }

    /// The trackpad reports its button (the Mac's MultitouchSupport button state).
    fn run(steps: &[S]) -> Out {
        run_with(true, steps)
    }

    #[test]
    fn a_still_three_finger_press_fires_once_on_its_release() {
        let a = three(0.0, 0.0);
        let b = three(0.6, -0.4); // the fingertips roll a little under the press
        // The trackpad's button first, the mouse events after it.
        let o = run(&[S::F(&a[..1]), S::F(&a[..2]), S::F(&a), S::B(true, 95), S::Down(100), S::F(&b), S::B(false, 215), S::Up(220), S::F(&[])]);
        assert_eq!((o.downs, o.ups, o.fired_on_button, o.replays), (vec![Down::Hold], vec![Up::Swallow], 1, 0));
        // The mouse events first: the release decides on the mouse up, and the button's up is late.
        let o = run(&[S::F(&a), S::Down(100), S::B(true, 101), S::Up(220), S::B(false, 221)]);
        assert_eq!((o.ups, o.fires), (vec![Up::Fire], 1));
    }

    #[test]
    fn with_three_finger_drag_a_press_of_resting_fingers_fires() {
        // Three finger drag sends its down as the fingers touch; the physical press comes later.
        let a = three(0.0, 0.0);
        let o = run(&[S::F(&a), S::Down(20), S::F(&a), S::F(&a), S::B(true, 900), S::B(false, 1000), S::F(&a), S::F(&[]), S::Up(1500)]);
        assert_eq!((o.downs, o.ups, o.fires), (vec![Down::Hold], vec![Up::Swallow], 1));
    }

    #[test]
    fn a_light_three_finger_tap_fires_nothing() {
        let a = three(0.0, 0.0);
        // No click at all.
        let o = run(&[S::F(&a), S::F(&a), S::F(&[])]);
        assert_eq!((o.fires, o.downs.len()), (0, 0));
        // Three finger drag's own down and up for the tap: held, then given back with its release.
        let o = run(&[S::F(&a), S::Down(20), S::F(&[]), S::Up(400)]);
        assert_eq!((o.downs, o.ups, o.fires), (vec![Down::Hold], vec![Up::Replay], 0));
        // A click the system makes for a tap after the fingers lifted.
        let o = run(&[S::F(&a), S::F(&[]), S::Down(90), S::Up(95)]);
        assert_eq!((o.downs, o.ups), (vec![Down::Pass], vec![Up::Pass]));
    }

    #[test]
    fn a_three_finger_swipe_or_drag_never_fires() {
        let frames: Vec<[Contact; 3]> = (0..12).map(|i| three(i as f32 * 1.5, 0.0)).collect();
        // A swipe: no click.
        let o = run(&frames.iter().map(|f| S::F(f)).collect::<Vec<_>>());
        assert_eq!(o.fires, 0);
        // Three finger drag, its down as the fingers touch: given back as they move, the drag goes on.
        let mut steps = vec![S::F(&frames[0]), S::Down(10)];
        steps.extend(frames[1..].iter().map(|f| S::F(f)));
        steps.extend([S::F(&[]), S::Up(900)]);
        let o = run(&steps);
        assert_eq!((o.downs, o.replays, o.ups, o.fires), (vec![Down::Hold], 1, vec![Up::Pass], 0));
        // Three finger drag, its down once they move: not held at all.
        let mut steps: Vec<S> = frames.iter().map(|f| S::F(f)).collect();
        steps.extend([S::Down(200), S::Up(400)]);
        let o = run(&steps);
        assert_eq!((o.downs, o.ups), (vec![Down::Pass], vec![Up::Pass]));
        // Three finger drag that moved less than still_mm and lifted: no physical press.
        let small = three(1.2, 0.0);
        let o = run(&[S::F(&frames[0]), S::Down(10), S::F(&small), S::F(&[]), S::Up(500)]);
        assert_eq!((o.ups, o.fires), (vec![Up::Replay], 0));
    }

    #[test]
    fn a_press_that_moves_on_as_a_drag_is_given_back_at_once() {
        let a = three(0.0, 0.0);
        let m: Vec<[Contact; 3]> = (1..8).map(|i| three(i as f32, 0.0)).collect();
        let mut steps = vec![S::F(&a), S::B(true, 95), S::Down(100)];
        steps.extend(m.iter().map(|f| S::F(f)));
        steps.extend([S::B(false, 590), S::Up(600)]);
        let o = run(&steps);
        assert_eq!((o.downs, o.replays, o.ups, o.fires), (vec![Down::Hold], 1, vec![Up::Pass], 0));
    }

    #[test]
    fn one_two_four_and_five_finger_clicks_pass() {
        let five = [finger(1, 10.0, 10.0), finger(2, 30.0, 12.0), finger(3, 50.0, 12.0), finger(4, 70.0, 10.0), finger(5, 90.0, 5.0)];
        for n in [1, 2, 4, 5] {
            let o = run(&[S::F(&five[..n]), S::F(&five[..n]), S::B(true, 95), S::Down(100), S::B(false, 190), S::Up(200)]);
            assert_eq!((o.downs, o.ups, o.fires), (vec![Down::Pass], vec![Up::Pass], 0), "{n} fingers");
        }
    }

    #[test]
    fn a_fourth_finger_landing_while_held_gives_the_click_back() {
        let a = three(0.0, 0.0);
        let four = [a[0], a[1], a[2], finger(4, 100.0, 20.0)];
        let o = run(&[S::F(&a), S::B(true, 95), S::Down(100), S::F(&four), S::B(false, 190), S::Up(200)]);
        assert_eq!((o.replays, o.ups, o.fires), (1, vec![Up::Pass], 0));
    }

    #[test]
    fn a_resting_palm_never_fires() {
        let palm = Contact { id: 9, x_mm: 20.0, y_mm: 5.0, major_mm: 45.0, touching: true, pressure: 0.0 };
        let press = |frame: &[Contact]| run(&[S::F(frame), S::B(true, 95), S::Down(100), S::B(false, 190), S::Up(200)]);
        assert_eq!(press(&[palm]).fires, 0, "a palm alone pressing the pad");
        let edge = Contact { id: 8, x_mm: 30.0, y_mm: 4.0, major_mm: 12.0, touching: true, pressure: 0.0 };
        assert_eq!(press(&[palm, edge, finger(1, 70.0, 40.0)]).downs, vec![Down::Pass], "a palm read as two contacts beside a finger");
        let a = three(0.0, 0.0);
        assert_eq!(press(&[a[0], a[1], a[2], palm]).downs, vec![Down::Pass], "three fingers and a palm: four contacts");
    }

    #[test]
    fn a_hovering_contact_does_not_count() {
        let mut hover = three(0.0, 0.0);
        hover[2].touching = false;
        let o = run(&[S::F(&hover), S::B(true, 95), S::Down(100), S::B(false, 190), S::Up(200)]);
        assert_eq!(o.downs, vec![Down::Pass]);
    }

    #[test]
    fn a_press_held_too_long_is_given_back() {
        let a = three(0.0, 0.0);
        let late = 100 + Tuning::default().max_hold_ms + 1;
        let o = run(&[S::F(&a), S::B(true, 100), S::Down(100), S::F(&a), S::B(false, late), S::Up(late)]);
        assert_eq!((o.ups, o.fires), (vec![Up::Replay], 0));
        // Resting three fingers for a long time before pressing does not count against the press.
        let o = run(&[S::F(&a), S::Down(0), S::F(&a), S::B(true, 5000), S::B(false, 5200), S::Up(5300)]);
        assert_eq!(o.fires, 1);
    }

    #[test]
    fn fingers_lifting_one_by_one_before_the_release_still_fire_but_cannot_hide_a_drag() {
        let a = three(0.0, 0.0);
        let o = run(&[S::F(&a), S::B(true, 95), S::Down(100), S::F(&a[..2]), S::B(false, 200), S::Up(201)]);
        assert_eq!(o.fires, 1, "the third finger lifted a moment before the button");
        let slid = [finger(1, 47.0, 30.0), finger(2, 67.0, 32.0)];
        let o = run(&[S::F(&a), S::B(true, 95), S::Down(100), S::F(&a[..2]), S::F(&slid), S::B(false, 290), S::Up(300)]);
        assert_eq!((o.replays, o.fires), (1, 0), "the two that stay slide from the same origin");
    }

    #[test]
    fn without_the_button_state_the_mouse_down_is_the_press() {
        let a = three(0.0, 0.0);
        let o = run_with(false, &[S::F(&a), S::Down(100), S::F(&three(0.5, 0.0)), S::Up(220)]);
        assert_eq!((o.downs, o.ups), (vec![Down::Hold], vec![Up::Fire]));
        // A release after the fingers lifted is not a physical one.
        let o = run_with(false, &[S::F(&a), S::Down(100), S::F(&[]), S::Up(500)]);
        assert_eq!(o.ups, vec![Up::Replay]);
    }

    #[test]
    fn armed_only_while_three_fingers_touch_or_a_click_is_held() {
        let mut c = Clicks::new(Tuning::default(), true);
        let a = three(0.0, 0.0);
        assert!(!c.frame(PAD, &a[..1]).armed, "one finger never arms the tap");
        assert!(c.frame(PAD, &a[..2]).armed, "two do, before the third lands");
        assert!(c.frame(PAD, &a).armed);
        assert_eq!(c.mouse_down(10), Down::Hold);
        assert!(c.frame(PAD, &[]).armed, "held: armed until the release");
        assert_eq!(c.mouse_up(20), Up::Replay, "no physical press");
        assert!(!c.armed());
        assert_eq!((c.frame(PAD, &a[..2]), c.mouse_down(25), c.mouse_up(26)), (Frame { armed: true, replay: false, fire: false }, Down::Pass, Up::Pass), "two fingers: armed, never held");
        c.frame(PAD, &a);
        c.mouse_down(30);
        c.button(PAD, true, 31);
        assert_eq!(c.button(PAD, false, 40), Some(Fire));
        assert!(c.frame(PAD, &[]).armed, "fired: armed until the mouse up is swallowed");
        assert_eq!(c.mouse_up(41), Up::Swallow);
        assert!(!c.armed());
    }

    #[test]
    fn two_trackpads_are_tracked_apart() {
        let mut c = Clicks::new(Tuning::default(), true);
        let a = three(0.0, 0.0);
        c.frame(1, &a);
        c.frame(2, &a[..1]);
        assert_eq!(c.mouse_down(10), Down::Hold, "the built-in pad has three");
        c.button(2, true, 11);
        c.frame(2, &[finger(1, 90.0, 30.0)]);
        assert_eq!(c.mouse_up(30), Up::Replay, "the other pad's button is not this press");
        c.frame(1, &a);
        c.button(1, true, 40);
        c.mouse_down(41);
        assert_eq!(c.button(1, false, 50), Some(Fire));
        c.forget(1);
        assert_eq!(c.mouse_up(51), Up::Swallow, "a fired gesture still swallows its release");
        assert!(!c.armed());
    }

    /// Three fingers pressing with these pressures each.
    fn pressing(p: [f32; 3]) -> [Contact; 3] {
        let mut a = three(0.0, 0.0);
        for (c, v) in a.iter_mut().zip(p) {
            c.pressure = v;
        }
        a
    }

    #[test]
    fn the_press_is_read_from_the_fingers_pressure() {
        // The owner's recording, 2026-12-26: resting at about 90 in sum, the click at 240, the release below 100.
        let mut c = Clicks::new(Tuning::default(), true);
        for (t, p) in [(0, [20.0, 30.0, 25.0]), (100, [40.0, 30.0, 30.0]), (200, [96.0, 75.0, 66.0])] {
            assert!(!c.frame_at(PAD, t, &pressing(p)).fire);
        }
        assert_eq!(c.mouse_down(210), Down::Hold, "the click's own down, the press already read");
        assert!(!c.frame_at(PAD, 300, &pressing([200.0, 10.0, 100.0])).fire, "still pressed");
        assert!(c.frame_at(PAD, 380, &pressing([26.0, 0.0, 31.0])).fire, "the sum fell to the release: the gesture");
        assert_eq!(c.mouse_up(382), Up::Swallow);
    }

    #[test]
    fn three_finger_drags_own_down_on_resting_fingers_is_no_press() {
        // Three finger drag sent its down while three fingers rested summing 89, then they moved.
        let mut c = Clicks::new(Tuning::default(), true);
        c.frame_at(PAD, 0, &pressing([24.0, 40.0, 25.0]));
        assert_eq!(c.mouse_down(5), Down::Hold);
        assert!(!c.frame_at(PAD, 10, &pressing([26.0, 37.0, 29.0])).fire);
        // Lifted without pressing: given back with the release.
        c.frame_at(PAD, 20, &[]);
        assert_eq!(c.mouse_up(400), Up::Replay);
        // Resting, then a firm press while three finger drag's down is held: the press counts.
        c.frame_at(PAD, 500, &pressing([24.0, 40.0, 25.0]));
        assert_eq!(c.mouse_down(505), Down::Hold);
        c.frame_at(PAD, 900, &pressing([120.0, 60.0, 60.0]));
        assert!(c.frame_at(PAD, 1000, &pressing([30.0, 30.0, 20.0])).fire);
        c.frame_at(PAD, 1010, &[]);
        assert_eq!(c.mouse_up(1400), Up::Swallow, "its up after the lift belongs to the gesture");
    }

    #[test]
    fn a_firm_one_or_four_finger_press_is_never_a_three_finger_press() {
        let mut c = Clicks::new(Tuning::default(), true);
        let mut one = [finger(1, 50.0, 30.0)];
        one[0].pressure = 300.0;
        c.frame_at(PAD, 0, &one);
        assert_eq!(c.mouse_down(5), Down::Pass);
        let mut four = [finger(1, 10.0, 10.0), finger(2, 30.0, 12.0), finger(3, 50.0, 12.0), finger(4, 70.0, 10.0)];
        for f in four.iter_mut() {
            f.pressure = 90.0;
        }
        c.frame_at(PAD, 100, &four);
        assert_eq!(c.mouse_down(105), Down::Pass);
    }

    #[test]
    fn frames_reuse_fixed_slots() {
        let mut c = Clicks::new(Tuning::default(), true);
        for i in 0..10_000u64 {
            c.frame(i % (MAX_PADS as u64 + 2), &three((i % 7) as f32 * 0.1, 0.0));
        }
        assert!(c.pads.iter().all(|p| p.used));
    }

    /// Every fixture under `inkwire/tool/fixtures/trackpad/` (recordings in the recorder's format, synthetic or the
    /// owner's, named `recorded-…`) fires exactly as its name says: `fire-*` once, `nofire-*` never, and none loses
    /// a click.
    #[test]
    fn every_recorded_fixture_fires_as_named() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tool/fixtures/trackpad");
        let mut seen = 0;
        for e in std::fs::read_dir(&dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
            let p = e.unwrap().path();
            if p.extension().and_then(|x| x.to_str()) != Some("jsonl") {
                continue;
            }
            let name = p.file_stem().unwrap().to_string_lossy().to_string();
            let r = replay(&std::fs::read_to_string(&p).unwrap(), None).unwrap_or_else(|e| panic!("{name}: {e}"));
            let want = usize::from(name.trim_start_matches("recorded-").starts_with("fire-"));
            assert_eq!(r.fires, want, "{name}: {:?}", r.lines);
            assert_eq!(r.eaten, 0, "{name} lost a click: {:?}", r.lines);
            seen += 1;
        }
        assert!(seen >= 10, "only {seen} fixtures in {}", dir.display());
    }

    #[test]
    fn the_check_reads_what_the_owners_recordings_hold() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tool/fixtures/trackpad");
        let read = |n: &str| std::fs::read_to_string(dir.join(n)).unwrap();
        let c = check(&read("recorded-fire-three-finger-press.jsonl"), "press3").unwrap();
        assert_eq!((c.seen, c.fires, c.verdict(true)), (true, 1, "PASS"), "{}", c.what);
        let c = check(&read("recorded-nofire-one-finger-click.jsonl"), "click1").unwrap();
        assert_eq!(c.verdict(false), "PASS", "{}", c.what);
        let c = check(&read("recorded-nofire-one-finger-click.jsonl"), "press3").unwrap();
        assert_eq!(c.verdict(true), "NOT-SEEN", "a one-finger click is not the press asked for: {}", c.what);
        let c = check(&read("recorded-nofire-four-finger-click.jsonl"), "click4").unwrap();
        assert_eq!(c.verdict(false), "PASS", "{}", c.what);
        let c = check(&read("recorded-nofire-one-finger-clicks-twice.jsonl"), "click2").unwrap();
        assert_eq!(c.verdict(false), "NOT-SEEN", "the owner clicked with one finger where two were asked: {}", c.what);
        assert!(check("", "nothing").is_err());
    }
}
