//! The pill's remembered spot: one schema and one placement rule for every system (item 184,
//! 2026-12-03). The person drags the pill where it blocks nothing; the app remembers that spot in
//! its own state folder (never the settings folder, which may be shared between computers whose
//! screens differ) and puts the pill back there at the next start, on the same monitor.
//!
//! THE SCHEMA. One key, `pill_spot`, in the system's pill state file (a JSON object the app
//! already keeps there): `{"pill_spot": {"x": <left edge>, "top": <top edge>}}`, in the system's
//! own desktop coordinates with the y axis pointing down (Windows' virtual screen in physical
//! pixels, X11's root window; a Mac converts AppKit's upward y before it calls in). The anchor is
//! the top-left corner, so a view that grows (the idle strip to the recording view) grows right and
//! down and the corner the person placed stays put.
//!
//! THE RULE ([`fit`]). The pill at the spot must still show enough of itself on some monitor's
//! work area (at least `min_visible`, 60 x 30 points as the Mac has always required): the monitor
//! it overlaps most is its monitor, and the pill is moved fully inside that monitor's work area (a
//! view wider than the strip that was placed near the right edge slides left, the spot itself is
//! unchanged). A spot that shows less, such as one on a monitor that was unplugged, gives `None`:
//! the caller's default place (the work area's centre line) applies and the spot is kept for when
//! that monitor comes back.

use serde_json::{Map, Value};
use std::path::Path;

/// The key in the pill state file.
pub const KEY: &str = "pill_spot";

/// How much of the pill must stay on a monitor for the spot to count, in points (logical pixels;
/// a caller working in physical pixels scales it by its DPI).
pub const MIN_VISIBLE: (f64, f64) = (60.0, 30.0);

/// The pill's top-left corner, y pointing down.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spot {
    pub x: f64,
    pub top: f64,
}

/// A rectangle, y pointing down (`y` is the top edge).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    fn overlap(&self, o: &Rect) -> (f64, f64) {
        let w = (self.x + self.w).min(o.x + o.w) - self.x.max(o.x);
        let h = (self.y + self.h).min(o.y + o.h) - self.y.max(o.y);
        (w.max(0.0), h.max(0.0))
    }
}

/// Each monitor's work area where the desktop gives one rectangle for the whole screen (X11's `_NET_WORKAREA`, the
/// root window less every panel's strut): the monitor's intersection with it. A monitor the work area misses keeps its
/// whole rectangle, and with no work area every monitor does. Linux used the monitors themselves before 6.13.7, so
/// the default place (6 pixels from the monitor's top) was under a top panel such as Xfce's, and xfwm4 moved the pill
/// below it.
pub fn work_areas(monitors: &[Rect], work: Option<Rect>) -> Vec<Rect> {
    monitors
        .iter()
        .map(|m| {
            let Some(a) = work else { return *m };
            let (x0, y0) = (m.x.max(a.x), m.y.max(a.y));
            let (x1, y1) = ((m.x + m.w).min(a.x + a.w), (m.y + m.h).min(a.y + a.h));
            if x1 > x0 && y1 > y0 {
                Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
            } else {
                *m
            }
        })
        .collect()
}

/// Where a pill of `w` x `h` goes for `spot`, given every monitor's work area: inside the work area
/// it overlaps most, or `None` when it would show less than `min_visible` on every one.
pub fn fit(spot: Spot, w: f64, h: f64, work_areas: &[Rect], min_visible: (f64, f64)) -> Option<(f64, f64)> {
    let r = Rect { x: spot.x, y: spot.top, w, h };
    let (area, best) = work_areas.iter().map(|a| {
        let (ow, oh) = r.overlap(a);
        (ow * oh, (a, ow, oh))
    }).fold((0.0, None), |(best_area, best), (area, cand)| if area > best_area { (area, Some(cand)) } else { (best_area, best) });
    let (a, ow, oh) = best?;
    if area <= 0.0 || ow < min_visible.0.min(w) || oh < min_visible.1.min(h) {
        return None;
    }
    let x = r.x.min(a.x + a.w - w).max(a.x);
    let y = r.y.min(a.y + a.h - h).max(a.y);
    Some((x, y))
}

/// The spot in a pill state object (finite numbers only; anything else is no spot).
pub fn read(state: &Map<String, Value>) -> Option<Spot> {
    let o = state.get(KEY)?.as_object()?;
    let num = |k: &str| o.get(k).and_then(Value::as_f64).filter(|v| v.is_finite());
    Some(Spot { x: num("x")?, top: num("top")? })
}

/// Writes the spot into a pill state object, keeping every other key.
pub fn write(state: &mut Map<String, Value>, spot: Spot) {
    let mut o = Map::new();
    o.insert("x".into(), round(spot.x));
    o.insert("top".into(), round(spot.top));
    state.insert(KEY.into(), Value::Object(o));
}

/// Whole pixels stay integers in the file (`812`, not `812.0`); fractions keep one decimal place.
fn round(v: f64) -> Value {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        Value::from(v as i64)
    } else {
        Value::from((v * 10.0).round() / 10.0)
    }
}

/// The pill state file's object (missing or unreadable: empty).
pub fn load_state(path: &Path) -> Map<String, Value> {
    std::fs::read(path).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).and_then(|v| v.as_object().cloned()).unwrap_or_default()
}

/// The spot saved in the pill state file at `path`.
pub fn load(path: &Path) -> Option<Spot> {
    read(&load_state(path))
}

/// Saves the spot into the pill state file at `path`, every other key kept: written to a
/// temporary file beside it and renamed over it, so a reader never sees half a file.
pub fn save(path: &Path, spot: Spot) -> std::io::Result<()> {
    let mut o = load_state(path);
    write(&mut o, spot);
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, Value::Object(o).to_string())?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRIMARY: Rect = Rect { x: 0.0, y: 0.0, w: 1920.0, h: 1040.0 };
    const RIGHT: Rect = Rect { x: 1920.0, y: -200.0, w: 2560.0, h: 1400.0 };

    #[test]
    fn x11s_one_work_area_clips_each_monitor() {
        // A 1920x1080 screen with Xfce's top panel, 27 pixels high.
        let screen = Rect { x: 0.0, y: 0.0, w: 1920.0, h: 1080.0 };
        let work = Rect { x: 0.0, y: 27.0, w: 1920.0, h: 1053.0 };
        assert_eq!(work_areas(&[screen], Some(work)), vec![work]);
        assert_eq!(work_areas(&[screen], None), vec![screen]);
        // Two monitors side by side, one work area over both: each keeps its own width.
        let right = Rect { x: 1920.0, y: 0.0, w: 1280.0, h: 1024.0 };
        let both = Rect { x: 0.0, y: 27.0, w: 3200.0, h: 997.0 };
        assert_eq!(work_areas(&[screen, right], Some(both)), vec![Rect { x: 0.0, y: 27.0, w: 1920.0, h: 997.0 }, Rect { x: 1920.0, y: 27.0, w: 1280.0, h: 997.0 }]);
        // A monitor the work area misses keeps its whole rectangle.
        assert_eq!(work_areas(&[right], Some(work)), vec![right]);
        // A spot mostly under the panel shows too little of the pill: the default place (in the work area) applies; one
        // half under it slides down below it.
        let areas = work_areas(&[screen], Some(work));
        assert_eq!(fit(Spot { x: 800.0, top: 6.0 }, 118.0, 26.0, &areas, MIN_VISIBLE), None);
        assert_eq!(fit(Spot { x: 800.0, top: 20.0 }, 420.0, 106.0, &areas, MIN_VISIBLE), Some((800.0, 27.0)));
    }

    #[test]
    fn a_spot_inside_a_work_area_is_kept_exactly() {
        assert_eq!(fit(Spot { x: 300.0, top: 200.0 }, 247.0, 28.0, &[PRIMARY, RIGHT], MIN_VISIBLE), Some((300.0, 200.0)));
        assert_eq!(fit(Spot { x: 2500.0, top: -150.0 }, 247.0, 28.0, &[PRIMARY, RIGHT], MIN_VISIBLE), Some((2500.0, -150.0)), "a monitor left of or above the primary has negative coordinates");
    }

    #[test]
    fn a_wider_view_slides_inside_its_monitor_and_the_corner_stays_otherwise() {
        // The strip was placed near the right edge; the recording view is wider.
        assert_eq!(fit(Spot { x: 1600.0, top: 900.0 }, 540.0, 147.0, &[PRIMARY, RIGHT], MIN_VISIBLE), Some((1920.0 - 540.0, 1040.0 - 147.0)));
        // Wider than the work area itself: its left edge on the work area's.
        assert_eq!(fit(Spot { x: 100.0, top: 10.0 }, 3000.0, 20.0, &[PRIMARY], MIN_VISIBLE), Some((0.0, 10.0)));
    }

    #[test]
    fn the_monitor_it_overlaps_most_is_its_monitor() {
        // Straddling the two monitors, mostly on the right one: pulled fully onto the right one.
        let got = fit(Spot { x: 1880.0, top: 100.0 }, 247.0, 28.0, &[PRIMARY, RIGHT], MIN_VISIBLE).unwrap();
        assert_eq!(got, (1920.0, 100.0));
        let got = fit(Spot { x: 1750.0, top: 100.0 }, 247.0, 28.0, &[PRIMARY, RIGHT], MIN_VISIBLE).unwrap();
        assert_eq!(got, (1920.0 - 247.0, 100.0), "mostly on the primary: pulled back onto it");
    }

    #[test]
    fn a_spot_that_shows_too_little_or_is_on_a_missing_monitor_gives_none() {
        assert_eq!(fit(Spot { x: 2500.0, top: 100.0 }, 247.0, 28.0, &[PRIMARY], MIN_VISIBLE), None, "the right monitor was unplugged");
        assert_eq!(fit(Spot { x: 1890.0, top: 100.0 }, 247.0, 28.0, &[PRIMARY], MIN_VISIBLE), None, "30 px on screen is less than 60");
        assert_eq!(fit(Spot { x: 1860.0, top: 100.0 }, 247.0, 28.0, &[PRIMARY], MIN_VISIBLE), Some((1920.0 - 247.0, 100.0)), "60 px on screen is enough");
        assert_eq!(fit(Spot { x: 100.0, top: 100.0 }, 247.0, 28.0, &[], MIN_VISIBLE), None, "no monitors known");
    }

    #[test]
    fn a_pill_lower_than_the_minimum_needs_only_its_own_height_on_screen() {
        // The idle strip is 28 high, under the 30 asked for: fully on screen vertically is enough.
        assert_eq!(fit(Spot { x: 100.0, top: 1012.0 }, 247.0, 28.0, &[PRIMARY], MIN_VISIBLE), Some((100.0, 1012.0)));
    }

    #[test]
    fn the_spot_round_trips_through_the_state_file_and_keeps_other_keys() {
        let d = std::env::temp_dir().join(format!("pill-spot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let p = d.join("pill.json");
        assert_eq!(load(&p), None, "no file: no spot");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(&p, r#"{"presence":"dictation","idle_keys":false}"#).unwrap();
        save(&p, Spot { x: 812.0, top: -40.5 }).unwrap();
        assert_eq!(load(&p), Some(Spot { x: 812.0, top: -40.5 }));
        let o = load_state(&p);
        assert_eq!(o.get("presence").and_then(Value::as_str), Some("dictation"));
        assert_eq!(o.get("idle_keys").and_then(Value::as_bool), Some(false));
        assert!(std::fs::read_to_string(&p).unwrap().contains(r#""x":812"#), "whole pixels stay integers: {}", std::fs::read_to_string(&p).unwrap());
        assert!(!p.with_extension("json.tmp").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_damaged_spot_is_no_spot() {
        for bad in [r#"{"pill_spot":{"x":"1","top":2}}"#, r#"{"pill_spot":{"x":1}}"#, r#"{"pill_spot":[1,2]}"#, r#"{"pill_spot":{"x":1e400,"top":2}}"#, "not json"] {
            let o = serde_json::from_str::<Value>(bad).ok().and_then(|v| v.as_object().cloned()).unwrap_or_default();
            assert_eq!(read(&o), None, "{bad}");
        }
    }
}
