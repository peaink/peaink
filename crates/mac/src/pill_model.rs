//! The recording pill's pure parts (GPTRecordingPill.swift), pinned by the bridge's own
//! `--probe-gpt-pill-model`, `--probe-ambient-vector` and `--probe-meter-replay` vectors: the m:ss
//! clock, the meter's colours (an OKLab spectrum, grey for ambient, white for clipping), the
//! ambient tracker (a port of tool/meter-ambient/ref.ts: the room's own floor, speech 14 dB above
//! it on two ticks, an onset look-back, a decaying word kept), the transcribing model (expected
//! wait, progress, when each bar lights, when it counts as stalled), the recording's overview,
//! what Done says, and the pill's saved state (where it was left, whether it stays on screen).

use std::path::{Path, PathBuf};

pub const PILL_W: f64 = 420.0;
pub const PILL_H: f64 = 88.0;
pub const LEGACY_H: f64 = 50.0;
pub const IDLE_H: f64 = 30.0;
pub const BARS: usize = 48;
pub const FAIL_S: f64 = 4.0;
pub const CAP_WARN_S: f64 = 60.0;
pub const PROGRESS_MIN_WAIT_S: f64 = 4.0;
pub const METER_HZ: f64 = 20.0;

// The recording pill's lower half (2026-11-29, the polish styles): under the meter, the styles as
// chips (as many rows as they need), the stop line, the quick keys, and the input's name.
pub const STYLE_ROW_Y: f64 = 70.0;
pub const STYLE_ROW_H: f64 = 18.0;
pub const STYLE_ROW_GAP: f64 = 4.0;
pub const STYLE_CHIP_GAP: f64 = 5.0;
pub const STYLE_MARGIN: f64 = 14.0;
pub const LINE_H: f64 = 15.0;

/// Where each chip goes: (row, x from the pill's left edge), left to right, a new row when the
/// next chip would cross the right margin. A chip wider than the row gets a row of its own.
pub fn flow(widths: &[f64], pill_w: f64) -> Vec<(usize, f64)> {
    let (left, right) = (STYLE_MARGIN, pill_w - STYLE_MARGIN);
    let mut out = Vec::with_capacity(widths.len());
    let (mut row, mut x) = (0usize, left);
    for &w in widths {
        if x > left && x + w > right {
            row += 1;
            x = left;
        }
        out.push((row, x));
        x += w + STYLE_CHIP_GAP;
    }
    out
}

/// The top of style row `row`.
pub fn style_row_y(row: usize) -> f64 {
    STYLE_ROW_Y + row as f64 * (STYLE_ROW_H + STYLE_ROW_GAP)
}

/// The recording pill's text lines under `rows` style rows: their tops and the pill's height.
/// `lines` are the measured heights of the stop line, the quick keys and the input's name (0 for
/// an empty one, which takes no room), each its own line since 2026-11-29 (the owner: the input's
/// name was cut off when it shared the quick keys' line), each as tall as it wrapped to.
pub fn recording_layout(rows: usize, lines: [f64; 3]) -> ([f64; 3], f64) {
    let mut tops = [0.0; 3];
    let mut y = style_row_y(rows.max(1)) + 1.0;
    for (top, h) in tops.iter_mut().zip(lines) {
        *top = y;
        // An empty line (no polish.toml: no quick keys) takes no room.
        if h > 0.0 {
            y += h.max(LINE_H) + 3.0;
        }
    }
    (tops, y - 3.0 + 9.0)
}

/// Every other state's detail line: its top, and the pill's height for a detail `h` tall (one
/// line keeps the pill at PILL_H; a wrapped detail grows it).
pub const DETAIL_Y: f64 = 68.0;
pub fn detail_layout(h: f64) -> f64 {
    (DETAIL_Y + h.max(LINE_H) + 5.0).max(PILL_H)
}

/// The failed pill has no meter, so its message sits right under the header (2026-11-29: it
/// floated under 40 empty points where the bars had been).
pub const FAIL_DETAIL_Y: f64 = 32.0;
pub fn failed_layout(h: f64) -> f64 {
    FAIL_DETAIL_Y + h.max(LINE_H) + 11.0
}

/// The idle strip's hint line under its top row (2026-11-29), and the strip's height for a hint
/// `h` tall (no hint: the 30-point strip).
pub const IDLE_HINT_Y: f64 = IDLE_H - 4.0;
pub fn idle_layout(h: f64) -> f64 {
    if h <= 0.0 {
        IDLE_H
    } else {
        IDLE_HINT_Y + h.max(LINE_H) + 6.0
    }
}

/// The most lines one text line may wrap to before its end is cut with "…" (the last resort).
pub const MAX_LINES: usize = 3;

pub const WORK_FROM: u32 = 0x64D2FF;
pub const WORK_TO: u32 = 0xBF5AF2;
pub const UNLIT: u32 = 0x3A3A3C;
pub const DONE_GREEN: u32 = 0x30D158;
pub const FAIL_RED: u32 = 0xFF453A;
pub const STALL_AMBER: u32 = 0xFF9F0A;
pub const METER_AMBIENT: u32 = 0x696969;
pub const METER_CLIP: u32 = 0xFFFFFF;
const METER_STOPS: [(f32, u32); 7] = [(-50.0, 0x5C84E3), (-42.0, 0x1AAFE9), (-34.0, 0x0ACDD2), (-26.0, 0x6EED87), (-18.0, 0xF1ED41), (-10.0, 0xFE9730), (-4.0, 0xF93534)];

/// What Done says: green Done, or amber "Raw text" and the polish's failure, held 2.5 s.
pub fn done_label(raw_because: Option<&str>) -> (String, Option<String>, u32, f64) {
    match raw_because {
        None => ("Done".into(), None, DONE_GREEN, 0.3),
        Some(why) => {
            let short = if why.chars().count() > 64 { why.chars().take(63).collect::<String>() + "…" } else { why.to_string() };
            ("Raw text".into(), Some(format!("polish failed: {short}")), STALL_AMBER, 2.5)
        }
    }
}

/// A switch-file change rests the pill only when gpt-dictate's mode changed and nothing is in flight.
pub fn rests_on_refresh(mode_changed: bool, busy: bool) -> bool {
    mode_changed && !busy
}

/// m:ss
pub fn clock(t: f64) -> String {
    let s = t.floor().max(0.0) as i64;
    format!("{}:{:02}", s / 60, s % 60)
}

/// Ambient or speech, tick by tick (20 Hz), from the room's own floor.
#[derive(Clone)]
pub struct Ambient {
    pub floor: Option<f64>,
    pub speech: bool,
    pending: u32,
    prev: Option<f64>,
    ring: [f64; 40],
    ring_count: usize,
    ring_head: usize,
    hist: Vec<(f64, bool)>,
    pub ticks: u64,
    pub speech_ticks: u64,
    pub loudest: f32,
}

impl Default for Ambient {
    fn default() -> Self {
        Ambient { floor: None, speech: false, pending: 0, prev: None, ring: [0.0; 40], ring_count: 0, ring_head: 0, hist: Vec::with_capacity(6), ticks: 0, speech_ticks: 0, loudest: -160.0 }
    }
}

impl Ambient {
    /// One meter reading: whether it is speech, and how many ticks just before it became speech too.
    pub fn add(&mut self, reading: f32) -> (bool, usize) {
        self.ticks += 1;
        self.loudest = self.loudest.max(reading);
        let db = reading as f64;
        if db <= -120.0 {
            self.speech = false;
            self.pending = 0;
            self.prev = None;
            self.ring_count = 0;
            self.push(db, false);
            return (false, 0);
        }
        let v = db.max(-90.0);
        self.floor = Some(match self.floor {
            Some(f) if v < f => f + 0.5 * (v - f),
            Some(f) if !self.speech => (f + 0.1).min(v),
            Some(f) => f,
            None => v,
        });
        self.ring[self.ring_head] = v;
        self.ring_head = (self.ring_head + 1) % self.ring.len();
        if self.ring_count < self.ring.len() {
            self.ring_count += 1;
        }
        if self.speech && self.ring_count == self.ring.len() {
            let lo = self.ring.iter().cloned().fold(f64::INFINITY, f64::min);
            let hi = self.ring.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
            if let Some(f) = self.floor {
                if hi - lo < 6.0 && lo > f {
                    self.floor = Some(lo);
                }
            }
        }
        let f = self.floor.unwrap_or(v).clamp(-75.0, -40.0);
        let fresh = self.prev.is_none_or(|p| db > p - 1.2);
        let mut recolour = 0;
        if !self.speech {
            if db >= f + 14.0 {
                self.pending = if self.pending == 0 { 1 } else if fresh { self.pending + 1 } else { self.pending };
                if self.pending >= 2 {
                    self.speech = true;
                    self.pending = 0;
                    let mut k = self.hist.len() as isize - 1;
                    while k >= 0 && recolour < 5 && !self.hist[k as usize].1 && self.hist[k as usize].0 > f + 3.0 {
                        self.hist[k as usize].1 = true;
                        recolour += 1;
                        k -= 1;
                    }
                }
            } else {
                self.pending = 0;
            }
        } else if db < f + 7.0 {
            let decaying = self.prev.is_some_and(|p| db <= p - 1.0 && db > f + 3.0);
            if !decaying {
                self.speech = false;
            }
        }
        self.prev = Some(db);
        self.push(db, self.speech);
        if self.speech {
            self.speech_ticks += 1;
        }
        self.speech_ticks += recolour as u64;
        (self.speech, recolour)
    }

    fn push(&mut self, db: f64, s: bool) {
        self.hist.push((db, s));
        if self.hist.len() > 5 {
            self.hist.remove(0);
        }
    }

    /// 0...1 bar height measured from the floor, linear in dB.
    pub fn height(&self, db: f32) -> f64 {
        let base = self.floor.unwrap_or(-50.0).clamp(-75.0, -40.0) + 3.0;
        ((db as f64 - base) / (-6.0 - base)).clamp(0.0, 1.0)
    }

    pub fn summary(&self) -> String {
        format!(
            "floor {} dB, speech {}% of {} ticks, loudest {:.1} dB",
            self.floor.map(|f| format!("{f:.1}")).unwrap_or_else(|| "?".into()),
            (100 * self.speech_ticks).checked_div(self.ticks).unwrap_or(0),
            self.ticks,
            self.loudest
        )
    }
}

pub fn meter_hex(db: f32) -> u32 {
    let stops = METER_STOPS;
    if db <= stops[0].0 {
        return stops[0].1;
    }
    let last = stops[stops.len() - 1];
    if db >= last.0 {
        return last.1;
    }
    match stops.iter().position(|s| s.0 >= db) {
        Some(k) if k > 0 => oklab_blend(stops[k - 1].1, stops[k].1, ((db - stops[k - 1].0) / (stops[k].0 - stops[k - 1].0)) as f64),
        _ => last.1,
    }
}

pub fn recording_bar_hex(db: f32, peak: f32, speech: bool) -> u32 {
    if !speech {
        METER_AMBIENT
    } else if peak >= -1.0 {
        METER_CLIP
    } else {
        meter_hex(db)
    }
}

/// Two sRGB colours blended in OKLab (Ottosson 2020), as 0xRRGGBB.
pub fn oklab_blend(a: u32, b: u32, t: f64) -> u32 {
    fn lin(c: f64) -> f64 {
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    }
    fn to_lab(hex: u32) -> (f64, f64, f64) {
        let (r, g, b) = (lin(((hex >> 16) & 0xFF) as f64 / 255.0), lin(((hex >> 8) & 0xFF) as f64 / 255.0), lin((hex & 0xFF) as f64 / 255.0));
        let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
        let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
        let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
        (0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s, 1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s, 0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s)
    }
    fn enc(c: f64) -> u32 {
        let v = if c <= 0.0031308 { 12.92 * c } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
        (v.clamp(0.0, 1.0) * 255.0).round() as u32
    }
    let u = t.clamp(0.0, 1.0);
    let ((l1, a1, b1), (l2, a2, b2)) = (to_lab(a), to_lab(b));
    let (ll, aa, bb) = (l1 + (l2 - l1) * u, a1 + (a2 - a1) * u, b1 + (b2 - b1) * u);
    let l = (ll + 0.3963377774 * aa + 0.2158037573 * bb).powi(3);
    let m = (ll - 0.1055613458 * aa - 0.0638541728 * bb).powi(3);
    let s = (ll - 0.0894841775 * aa - 1.2914855480 * bb).powi(3);
    enc(4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s) << 16 | enc(-1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s) << 8 | enc(-0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s)
}

/// Linear sRGB blend (the transcribing gradient), 0xRRGGBB.
pub fn blend(a: u32, b: u32, t: f64) -> u32 {
    let u = t.clamp(0.0, 1.0);
    let ch = |v: u32, s: u32| ((v >> s) & 0xFF) as f64;
    let mix = |s: u32| (ch(a, s) + (ch(b, s) - ch(a, s)) * u).round() as u32;
    mix(16) << 16 | mix(8) << 8 | mix(0)
}

pub fn expected_wait(audio_seconds: f64, chunks: usize) -> f64 {
    if chunks <= 1 { 1.0 + 0.8 * audio_seconds / 60.0 } else { 17.0 * chunks.div_ceil(3) as f64 }
}

pub fn progress(t: f64, expected: f64) -> f64 {
    if expected <= 0.0 {
        return 0.95;
    }
    if t <= expected { 0.85 * t / expected } else { 0.85 + 0.10 * (1.0 - (-(t - expected) / expected).exp()) }
}

pub fn light_time(j: usize, n: usize, expected: f64) -> Option<f64> {
    let p = j as f64 / n as f64;
    if p <= 0.85 {
        return Some(p * expected / 0.85);
    }
    if p >= 0.95 {
        return None;
    }
    Some(expected * (1.0 - (1.0 - (p - 0.85) / 0.10).ln()))
}

pub fn stall_after(expected: f64) -> f64 {
    (2.5 * expected).max(expected + 8.0)
}

/// The whole recording's loudness in at most 64 slots.
#[derive(Default, Clone)]
pub struct Overview {
    pub slots: Vec<f64>,
    span: usize,
    acc: f64,
    acc_n: usize,
}

impl Overview {
    pub fn add(&mut self, level: f64) {
        if self.span == 0 {
            self.span = 1;
        }
        self.acc = self.acc.max(level);
        self.acc_n += 1;
        if self.acc_n != self.span {
            return;
        }
        self.slots.push(self.acc);
        self.acc = 0.0;
        self.acc_n = 0;
        if self.slots.len() == 64 {
            self.slots = (0..64).step_by(2).map(|i| self.slots[i].max(self.slots[i + 1])).collect();
            self.span *= 2;
        }
    }

    pub fn bars(&self, n: usize) -> Vec<f64> {
        let mut all = self.slots.clone();
        if self.acc_n > 0 {
            all.push(self.acc);
        }
        if all.is_empty() || n == 0 {
            return vec![0.0; n];
        }
        (0..n).map(|k| {
            let lo = k * all.len() / n;
            let hi = (lo + 1).max((k + 1) * all.len() / n);
            all[lo..hi.min(all.len())].iter().cloned().fold(0.0, f64::max)
        }).collect()
    }
}

// ── the pill's saved state ───────────────────────────────────────────────────

pub fn state_path() -> PathBuf {
    dictation_core::env::var_os("DICTATION_GPT_PILL_STATE").map(PathBuf::from).unwrap_or_else(|| crate::config::get().local_state_dir().join("gpt-pill.json"))
}

pub fn state() -> serde_json::Map<String, serde_json::Value> {
    std::fs::read(state_path()).ok().and_then(|d| serde_json::from_slice(&d).ok()).unwrap_or_default()
}

/// "always" (the idle pill stays between dictations, the default) or "dictation".
pub fn presence() -> &'static str {
    if state().get("presence").and_then(|v| v.as_str()) == Some("dictation") { "dictation" } else { "always" }
}

/// Whether ⌃⌥1–9 and ⌃⌥0 pick the next dictation's style at idle (the pill state's `idle_keys`,
/// default on; the pill menu toggles it; src/mac/idle_keys.rs).
pub fn idle_keys_on() -> bool {
    state().get("idle_keys").and_then(|v| v.as_bool()).unwrap_or(true)
}

pub fn save_idle_keys(on: bool) {
    let mut o = state();
    o.insert("idle_keys".into(), on.into());
    write_state(o);
}

fn write_state(o: serde_json::Map<String, serde_json::Value>) {
    let p = state_path();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tmp = p.with_extension("json.tmp");
    if std::fs::write(&tmp, serde_json::Value::Object(o).to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, &p);
    }
}

/// Saves the presence ("always" or "dictation"); the spot is [`save_spot`]'s.
pub fn save_state(presence: Option<&str>) {
    let mut o = state();
    if let Some(p) = presence {
        o.insert("presence".into(), p.into());
    }
    write_state(o);
}

/// A screen's visible frame (AppKit coordinates: origin bottom-left).
#[derive(Clone, Copy, Debug)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn contains(&self, px: f64, py: f64) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
}

/// The primary screen's height: AppKit's y points up from the primary screen's bottom edge, the
/// spot's y down from its top edge (dictation-core `pill_spot`, one schema on every system).
fn primary_h(screens: &[(Rect, Rect)]) -> f64 {
    screens.first().map(|(f, _)| f.y + f.h).unwrap_or(0.0)
}

/// The remembered spot's top-left corner in AppKit points (x, top edge): `pill_spot` (item 184), else
/// the older keys (`x` with `top`, or the oldest `y`, the 50-pt pill's bottom edge).
pub fn spot_appkit(screens: &[(Rect, Rect)]) -> Option<(f64, f64)> {
    let o = state();
    if let Some(s) = dictation_core::pill_spot::read(&o) {
        return Some((s.x, primary_h(screens) - s.top));
    }
    let num = |k: &str| o.get(k).and_then(|v| v.as_f64());
    let top = num("top").or_else(|| num("y").map(|y| y + LEGACY_H));
    Some((num("x")?, top?))
}

/// Saves where the pill was dragged (its top-left corner in AppKit points) as `pill_spot`, and
/// drops the older keys.
pub fn save_spot(x: f64, top: f64, screens: &[(Rect, Rect)]) {
    let mut o = state();
    for k in ["x", "y", "top"] {
        o.remove(k);
    }
    dictation_core::pill_spot::write(&mut o, dictation_core::pill_spot::Spot { x, top: primary_h(screens) - top });
    write_state(o);
}

/// The remembered spot, fitted inside the visible frame of the screen it overlaps most (at least
/// 60 x 30 points of it on a screen, dictation-core's rule), else top centre under the menu bar of
/// the screen holding `mouse` (frames: each screen's full frame and visible frame).
pub fn start_origin(height: f64, screens: &[(Rect, Rect)], mouse: (f64, f64)) -> (f64, f64) {
    if let Some((x, top)) = spot_appkit(screens) {
        let h0 = primary_h(screens);
        let down = |r: &Rect| dictation_core::pill_spot::Rect { x: r.x, y: h0 - (r.y + r.h), w: r.w, h: r.h };
        let works: Vec<_> = screens.iter().map(|(_, vf)| down(vf)).collect();
        let spot = dictation_core::pill_spot::Spot { x, top: h0 - top };
        if let Some((fx, fy)) = dictation_core::pill_spot::fit(spot, PILL_W, height, &works, dictation_core::pill_spot::MIN_VISIBLE) {
            return (fx, h0 - fy - height);
        }
    }
    let screen = screens.iter().find(|(f, _)| f.contains(mouse.0, mouse.1)).or(screens.first());
    match screen {
        Some((_, vf)) => (vf.x + vf.w / 2.0 - PILL_W / 2.0, vf.y + vf.h - height - 10.0),
        None => (100.0, 100.0),
    }
}

// ── meter traces ─────────────────────────────────────────────────────────────

pub const TRACES_KEPT: usize = 40;

/// Each dictation's meter ticks (average, peak), never audio; the newest 40 kept.
pub fn write_trace(dir: &Path, id: &str, ticks: &[(f32, f32)]) {
    if ticks.is_empty() {
        return;
    }
    let _ = std::fs::create_dir_all(dir);
    let _ = std::fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o700));
    let mut out = String::from(concat!("# ", dictation_core::identity_name!(), " meter trace v1: one line per 20 Hz tick, averagePower<TAB>peakPower in dB; levels only, no audio\n"));
    for (a, p) in ticks {
        out += &format!("{a:.1}\t{p:.1}\n");
    }
    let f = dir.join(format!("{id}.tsv"));
    if std::fs::write(&f, out).is_ok() {
        let _ = std::fs::set_permissions(&f, std::os::unix::fs::PermissionsExt::from_mode(0o600));
    }
    let mut dated: Vec<(PathBuf, std::time::SystemTime)> = std::fs::read_dir(dir).into_iter().flatten().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "tsv")).filter_map(|e| Some((e.path(), e.metadata().ok()?.modified().ok()?))).collect();
    dated.sort_by_key(|a| std::cmp::Reverse(a.1));
    for (p, _) in dated.into_iter().skip(TRACES_KEPT) {
        let _ = std::fs::remove_file(p);
    }
}

pub fn read_trace(path: &Path) -> Option<Vec<(f32, f32)>> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut out = Vec::new();
    for line in text.split('\n').filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() != 2 {
            return None;
        }
        out.push((f[0].parse().ok()?, f[1].parse().ok()?));
    }
    Some(out)
}

/// Verdicts after look-back recolouring, one char a tick (`yes`/`no`).
pub fn verdicts(ticks: impl IntoIterator<Item = f32>, yes: char, no: char) -> (String, Ambient) {
    let mut tr = Ambient::default();
    let mut out: Vec<char> = Vec::new();
    for x in ticks {
        let (s, recolour) = tr.add(x);
        let n = out.len();
        for k in 0..recolour {
            out[n - 1 - k] = yes;
        }
        out.push(if s { yes } else { no });
    }
    (out.into_iter().collect(), tr)
}

/// How far the pointer may move between a press on the pill and its release for the press to be a
/// click (the key-term panel, item 567), not a drag (moving the pill).
pub const DRAG_SLOP: f64 = 3.0;

/// Whether the pointer at `now` has left the press at `start` far enough to be a drag.
pub fn is_drag(start: (f64, f64), now: (f64, f64)) -> bool {
    (now.0 - start.0).abs() > DRAG_SLOP || (now.1 - start.1).abs() > DRAG_SLOP
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_press_is_a_drag_only_past_the_slop() {
        assert!(!super::is_drag((10.0, 10.0), (10.0, 10.0)));
        assert!(!super::is_drag((10.0, 10.0), (13.0, 7.0)), "3 points either way is still a click");
        assert!(super::is_drag((10.0, 10.0), (13.5, 10.0)));
        assert!(super::is_drag((10.0, 10.0), (10.0, 6.0)));
    }

    use super::*;

    #[test]
    fn style_rows_flow_and_height() {
        // Seven chips of the live polish.toml at 10.5 pt fit two rows in 420 points.
        let w = [80.0, 52.0, 66.0, 54.0, 62.0, 60.0, 44.0];
        let f = flow(&w, PILL_W);
        assert_eq!(f[0], (0, STYLE_MARGIN));
        assert_eq!(f.iter().map(|x| x.0).max(), Some(1));
        assert!(f.iter().zip(w).all(|((_, x), w)| x + w <= PILL_W - STYLE_MARGIN + 0.01));
        assert_eq!(flow(&[500.0, 20.0], PILL_W), vec![(0, STYLE_MARGIN), (1, STYLE_MARGIN)]);
        assert!(flow(&[], PILL_W).is_empty());
        let one = [LINE_H; 3];
        let (tops, h1) = recording_layout(1, one);
        assert_eq!((tops, h1), ([93.0, 111.0, 129.0], 153.0));
        assert_eq!(recording_layout(2, one).1 - h1, STYLE_ROW_H + STYLE_ROW_GAP);
        assert_eq!(recording_layout(0, one), recording_layout(1, one));
        // A wrapped line pushes the lines under it down and the pill grows by as much.
        let (tops2, h2) = recording_layout(1, [LINE_H, 28.0, LINE_H]);
        assert_eq!((tops2[2] - tops[2], h2 - h1), (13.0, 13.0));
        assert_eq!(recording_layout(1, [LINE_H, 0.0, LINE_H]).1, h1 - LINE_H - 3.0);
        assert_eq!(idle_layout(0.0), IDLE_H, "no hint: the 30-point strip");
        assert_eq!(idle_layout(LINE_H), IDLE_HINT_Y + LINE_H + 6.0);
        assert_eq!(detail_layout(LINE_H), PILL_H);
        assert_eq!(detail_layout(28.0), PILL_H + 13.0);
    }

    #[test]
    fn colours_and_clock() {
        assert_eq!(meter_hex(-46.0), 0x489AE6);
        assert_eq!(clock(83.2), "1:23");
        assert_eq!(format!("{:.2}", light_time(1, 32, 10.0).unwrap_or(0.0)), "0.37");
    }
}
