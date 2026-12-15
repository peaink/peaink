//! The key-term panel's pure parts on Windows (item 571), built and tested on every host: where the
//! panel goes beside the pill, the lines the resident sends its helper, and the reopen grace. The
//! window itself is `keyterm_panel.rs` (cfg(windows)); the panel's rules are dictation-core's
//! `keyterm_panel`, the same on every system.

use crate::pill_draw::Rect;

/// The panel's least width and its height, in logical pixels (96 dpi): the Mac's 480 x 380 points
/// plus room for Windows' larger control metrics. It is at least as wide as the pill.
pub const MIN_W: i32 = 520;
pub const H: i32 = 400;
/// The gap between the pill and the panel (logical pixels).
pub const GAP: i32 = 6;
/// The margin kept from the work area's edges (logical pixels).
const EDGE: i32 = 4;
/// A click this soon after the panel closed does not open it again: a click on the pill
/// deactivates the panel, which closes itself, before the resident sees the click (the Mac's
/// `REOPEN_GRACE_S`).
pub const REOPEN_GRACE_MS: u128 = 400;
/// A panel nobody touched for this long closes itself.
pub const IDLE_TIMEOUT_S: u64 = 900;
/// How long a close waits for a commit in flight.
pub const COMMIT_WAIT_S: u64 = 30;
/// The longest a delivery waits for an open panel's window to go (item 644).
pub const HIDE_WAIT_MS: u64 = 1500;
/// The commit's source (the `Edited-By:` trailer), the Mac's.
pub const SOURCE: &str = "keyterm-panel";
/// The helper's command, as the Mac's (`dictation --keyterms-panel`).
pub const HELPER_ARG: &str = "--keyterms-panel";

/// Where the panel goes for a pill at `pill` (screen pixels) inside its monitor's work area
/// `work`, at `dpi`: under the pill when it fits, else above it (the pill's default spot is the
/// bottom centre, so usually above), its left edge at the pill's, slid inside the work area.
pub fn place(pill: Rect, work: Rect, dpi: i32) -> Rect {
    let s = |v: i32| v * dpi / 96;
    let (w, h) = (pill.width().max(s(MIN_W)), s(H));
    let below = pill.bottom + s(GAP);
    let top = if below + h <= work.bottom - s(EDGE) {
        below
    } else {
        let above = pill.top - s(GAP) - h;
        if above >= work.top + s(EDGE) {
            above
        } else {
            // Neither fits (a short screen): the side with more room, kept on screen.
            (if work.bottom - pill.bottom >= pill.top - work.top { below } else { above }).clamp(work.top, (work.bottom - h).max(work.top))
        }
    };
    let left = pill.left.clamp(work.left + s(EDGE), (work.right - w - s(EDGE)).max(work.left + s(EDGE)));
    Rect::new(left, top, left + w, top + h)
}

/// One line from the resident to the helper.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Line {
    /// `pill L T R B`: the pill's window (screen pixels); the first line, and again when it moves.
    Pill(Rect),
    Close,
}

pub fn pill_line(r: Rect) -> String {
    format!("pill {} {} {} {}", r.left, r.top, r.right, r.bottom)
}

/// A line the resident sent (`pill L T R B` or `close`); anything else is a test command or nothing.
pub fn parse_line(line: &str) -> Option<Line> {
    let line = line.trim_end_matches(['\r', '\n']);
    if line == "close" {
        return Some(Line::Close);
    }
    let rest = line.strip_prefix("pill ")?;
    let n: Vec<i32> = rest.split(' ').map(str::parse).collect::<Result<_, _>>().ok()?;
    match n.as_slice() {
        [l, t, r, b] if r > l && b > t => Some(Line::Pill(Rect::new(*l, *t, *r, *b))),
        _ => None,
    }
}

/// Whether a click may open the panel, `since_close_ms` after the last one closed (None: never).
pub fn may_open(since_close_ms: Option<u128>) -> bool {
    since_close_ms.is_none_or(|ms| ms >= REOPEN_GRACE_MS)
}

/// The kind the add row's choice `i` (`keyterm_panel::ADD_KINDS`: Auto, Name, Term, Email) means.
pub fn add_kind(i: usize) -> Option<dictation_core::keyterms::Kind> {
    use dictation_core::keyterms::Kind;
    match i {
        1 => Some(Kind::Name),
        2 => Some(Kind::Term),
        3 => Some(Kind::Email),
        _ => None,
    }
}

/// The bottom button's title: Remove, or "Drop and add “X”" while a full list waits for a drop
/// (the Mac's words).
pub fn remove_title(pending: Option<&str>) -> String {
    match pending {
        Some(t) => {
            let t: String = if t.chars().count() <= 24 { t.to_string() } else { format!("{}…", t.chars().take(23).collect::<String>()) };
            format!("Drop and add \u{201C}{t}\u{201D}")
        }
        None => "Remove".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORK: Rect = Rect::new(0, 0, 1920, 1040);

    #[test]
    fn the_panel_opens_under_the_pill_when_it_fits_else_above() {
        // A pill near the top: under it, its left edge at the pill's.
        let p = Rect::new(700, 40, 1100, 90);
        let r = place(p, WORK, 96);
        assert_eq!((r.left, r.top, r.width(), r.height()), (700, 96, MIN_W, H));
        // The default spot, bottom centre: above, a gap clear of the pill.
        let p = Rect::new(760, 950, 1160, 1016);
        let r = place(p, WORK, 96);
        assert_eq!(r.bottom, p.top - GAP);
        // At 144 dpi everything scales; a pill wider than the least width gives its width.
        let p = Rect::new(100, 40, 1000, 120);
        let r = place(p, WORK, 144);
        assert_eq!((r.width(), r.height(), r.top), (900, H * 3 / 2, 120 + GAP * 3 / 2));
    }

    #[test]
    fn the_panel_stays_inside_the_work_area() {
        // At the right edge: slid left.
        let r = place(Rect::new(1700, 40, 1900, 90), WORK, 96);
        assert!(r.right <= WORK.right - 4 && r.left >= WORK.left, "{r:?}");
        // At the left edge of a second monitor.
        let second = Rect::new(1920, 0, 3840, 1040);
        let r = place(Rect::new(1900, 500, 2100, 560), second, 96);
        assert!(r.left >= second.left + 4, "{r:?}");
        // A screen too short for either side: on screen all the same.
        let short = Rect::new(0, 0, 1280, 600);
        let r = place(Rect::new(400, 250, 800, 300), short, 96);
        assert!(r.top >= short.top && r.bottom <= short.bottom, "{r:?}");
    }

    #[test]
    fn lines_round_trip_and_junk_is_not_a_line() {
        let r = Rect::new(-1200, 10, -800, 76);
        assert_eq!(parse_line(&pill_line(r)), Some(Line::Pill(r)));
        assert_eq!(parse_line("close\r\n"), Some(Line::Close));
        for junk in ["", "pill 1 2 3", "pill 5 5 1 1", "pill a b c d", "add X", "closed"] {
            assert_eq!(parse_line(junk), None, "{junk:?}");
        }
    }

    #[test]
    fn a_click_right_after_a_close_does_not_reopen() {
        assert!(may_open(None));
        assert!(!may_open(Some(0)) && !may_open(Some(REOPEN_GRACE_MS - 1)));
        assert!(may_open(Some(REOPEN_GRACE_MS)) && may_open(Some(700)));
    }

    #[test]
    fn the_add_kinds_and_the_button_follow_the_core() {
        use dictation_core::keyterm_panel::ADD_KINDS;
        assert_eq!(ADD_KINDS.len(), 4);
        assert_eq!((add_kind(0), add_kind(4)), (None, None));
        for (i, k) in [(1, "name"), (2, "term"), (3, "email")] {
            assert_eq!(add_kind(i).map(dictation_core::keyterm_panel::kind_label), Some(k));
            assert!(ADD_KINDS[i].eq_ignore_ascii_case(k));
        }
        assert_eq!(remove_title(None), "Remove");
        assert_eq!(remove_title(Some("Zstd")), "Drop and add \u{201C}Zstd\u{201D}");
        assert!(remove_title(Some(&"x".repeat(40))).ends_with("…\u{201D}"));
    }
}
