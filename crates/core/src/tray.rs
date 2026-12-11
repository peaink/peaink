//! The tray icon's shared half (item 184, `[pill] placement = "tray"`): what the icon says on every
//! system, so the menu bar (Mac), the notification area (Windows) and the panel's tray (Linux) agree.
//!
//! - [`Status`]: the app's state as the icon shows it, one of five.
//! - [`tooltip`]: the words over the icon, led by the display name.
//! - [`icon_rgba`]: the icon itself for the systems that take pixels (Windows' HICON, the
//!   StatusNotifierItem's `IconPixmap`): a disc in the state's colour with a ring, drawn here once
//!   at any size, antialiased, so both look the same.
//! - [`template_alpha`]: the Mac's menu-bar icon, one shape per state as a template image (the menu
//!   bar colours it, light or dark).
//!
//! In the tray the icon is the app between dictations; a small pill still shows while a dictation
//! runs (`placement::idle_pill`).

/// What the icon says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Idle,
    Recording,
    /// Transcribing or polishing.
    Busy,
    Done,
    Failed,
}

impl Status {
    /// Its words after the display name.
    pub fn words(self) -> &'static str {
        match self {
            Status::Idle => "Ready",
            Status::Recording => "Recording",
            Status::Busy => "Working",
            Status::Done => "Done",
            Status::Failed => "Failed",
        }
    }

    /// The disc's colour (sRGB); idle is a neutral grey that reads on light and dark panels.
    pub fn rgb(self) -> (u8, u8, u8) {
        match self {
            Status::Idle => (0x8E, 0x8E, 0x93),
            Status::Recording => (0xE5, 0x48, 0x4D),
            Status::Busy => (0xF5, 0xA5, 0x24),
            Status::Done => (0x30, 0xA4, 0x6C),
            Status::Failed => (0xC0, 0x2B, 0x2B),
        }
    }
}

/// The words over the icon: "Name: Ready", or with a detail "Name: Failed (no sign-in)".
pub fn tooltip(name: &str, status: Status, detail: &str) -> String {
    let d = detail.trim();
    if d.is_empty() {
        format!("{name}: {}", status.words())
    } else {
        format!("{name}: {} ({d})", status.words())
    }
}

/// The icon as `size` x `size` straight (not premultiplied) RGBA, rows top to bottom: a disc in the
/// state's colour inside a white ring with a thin dark edge, transparent outside; failed has a white
/// bar across, idle a white dot in the middle (a microphone's head, reduced).
pub fn icon_rgba(status: Status, size: u32) -> Vec<u8> {
    let n = size.max(8) as usize;
    let (r, g, b) = status.rgb();
    let c = n as f32 / 2.0;
    let outer = c - 0.5;
    let ring = outer * 0.84;
    let mut px = vec![0u8; n * n * 4];
    // Coverage of a pixel by a disc of radius `rad`, 4 x 4 samples (antialiasing without a library).
    let cover = |x: usize, y: usize, rad: f32, test: &dyn Fn(f32, f32) -> bool| -> f32 {
        let mut hit = 0;
        for sy in 0..4 {
            for sx in 0..4 {
                let fx = x as f32 + (sx as f32 + 0.5) / 4.0 - c;
                let fy = y as f32 + (sy as f32 + 0.5) / 4.0 - c;
                if fx * fx + fy * fy <= rad * rad && test(fx, fy) {
                    hit += 1;
                }
            }
        }
        hit as f32 / 16.0
    };
    let all = |_: f32, _: f32| true;
    let mark = move |fx: f32, fy: f32| match status {
        Status::Failed => fy.abs() <= ring * 0.18 && fx.abs() <= ring * 0.62,
        Status::Idle => fx * fx + fy * fy <= (ring * 0.34) * (ring * 0.34),
        _ => false,
    };
    for y in 0..n {
        for x in 0..n {
            let edge = cover(x, y, outer, &all);
            if edge == 0.0 {
                continue;
            }
            let disc = cover(x, y, ring, &all);
            let white = cover(x, y, ring, &mark);
            // Layers from the outside in: a dark edge, the white ring, the coloured disc, the white mark.
            let rim = (edge - cover(x, y, outer - 1.0, &all)).max(0.0);
            let ring_w = (edge - disc - rim).max(0.0);
            let fill = (disc - white).max(0.0);
            let (cr, cg, cb) = (
                rim * 40.0 + ring_w * 255.0 + fill * r as f32 + white * 255.0,
                rim * 40.0 + ring_w * 255.0 + fill * g as f32 + white * 255.0,
                rim * 40.0 + ring_w * 255.0 + fill * b as f32 + white * 255.0,
            );
            let a = edge;
            let i = (y * n + x) * 4;
            px[i] = (cr / a).round().clamp(0.0, 255.0) as u8;
            px[i + 1] = (cg / a).round().clamp(0.0, 255.0) as u8;
            px[i + 2] = (cb / a).round().clamp(0.0, 255.0) as u8;
            px[i + 3] = (a * 255.0).round() as u8;
        }
    }
    px
}

/// A one-colour icon for the Mac's menu bar, as coverage (0-255) per pixel, rows top to bottom: a
/// template image takes only its alpha, so the menu bar draws it in its own colour, light or dark.
/// Each status is a shape, not a colour: a ring with a dot (ready), a filled disc (recording), a ring
/// with three dots (working), a ring with a check (done), a ring with "!" (failed). Drawn here rather
/// than taken from SF Symbols: the symbol catalog cost the bridge about 0.7 MB for good (measured on
/// a Mac, 2026-12-03: 12.5 MB idle with SF Symbols, 11.8 MB with a text title).
pub fn template_alpha(status: Status, size: u32) -> Vec<u8> {
    let n = size.max(8) as usize;
    let c = n as f32 / 2.0;
    let r = c - 0.5;
    let seg = |px: f32, py: f32, a: (f32, f32), b: (f32, f32)| -> f32 {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let t = (((px - a.0) * dx + (py - a.1) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
        let (qx, qy) = (a.0 + t * dx - px, a.1 + t * dy - py);
        (qx * qx + qy * qy).sqrt()
    };
    let inside = |fx: f32, fy: f32| -> bool {
        let d = (fx * fx + fy * fy).sqrt();
        let ring = d <= r && d >= r * 0.76;
        let dot = |x: f32, y: f32, rad: f32| ((fx - x) * (fx - x) + (fy - y) * (fy - y)).sqrt() <= rad;
        match status {
            Status::Idle => ring || dot(0.0, 0.0, r * 0.3),
            Status::Recording => d <= r * 0.86,
            Status::Busy => ring || dot(-r * 0.36, 0.0, r * 0.13) || dot(0.0, 0.0, r * 0.13) || dot(r * 0.36, 0.0, r * 0.13),
            Status::Done => ring || seg(fx, fy, (-r * 0.38, 0.0), (-r * 0.1, r * 0.3)) <= r * 0.1 || seg(fx, fy, (-r * 0.1, r * 0.3), (r * 0.4, -r * 0.3)) <= r * 0.1,
            Status::Failed => ring || (fx.abs() <= r * 0.1 && fy >= -r * 0.45 && fy <= r * 0.12) || dot(0.0, r * 0.34, r * 0.11),
        }
    };
    let mut out = vec![0u8; n * n];
    for y in 0..n {
        for x in 0..n {
            let mut hit = 0;
            for sy in 0..4 {
                for sx in 0..4 {
                    if inside(x as f32 + (sx as f32 + 0.5) / 4.0 - c, y as f32 + (sy as f32 + 0.5) / 4.0 - c) {
                        hit += 1;
                    }
                }
            }
            out[y * n + x] = (hit * 255 / 16) as u8;
        }
    }
    out
}

/// The same icon as the StatusNotifierItem's `IconPixmap` wants it: ARGB32 in network byte order.
pub fn icon_argb_be(status: Status, size: u32) -> Vec<u8> {
    let rgba = icon_rgba(status, size);
    let mut out = Vec::with_capacity(rgba.len());
    for p in rgba.as_chunks::<4>().0 {
        out.extend_from_slice(&[p[3], p[0], p[1], p[2]]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(px: &[u8], n: usize, x: usize, y: usize) -> [u8; 4] {
        let i = (y * n + x) * 4;
        [px[i], px[i + 1], px[i + 2], px[i + 3]]
    }

    #[test]
    fn the_tooltip_leads_with_the_name() {
        assert_eq!(tooltip("Speak", Status::Idle, ""), "Speak: Ready");
        assert_eq!(tooltip("Speak", Status::Failed, " no sign-in "), "Speak: Failed (no sign-in)");
    }

    #[test]
    fn the_icon_is_a_disc_in_the_state_colour_transparent_outside() {
        for s in [Status::Idle, Status::Recording, Status::Busy, Status::Done, Status::Failed] {
            for n in [16u32, 32, 64] {
                let px = icon_rgba(s, n);
                let n = n as usize;
                assert_eq!(px.len(), n * n * 4);
                assert_eq!(at(&px, n, 0, 0)[3], 0, "a corner is transparent");
                assert!(at(&px, n, n / 2, 1)[3] > 0, "the top edge is drawn");
                // Halfway between the centre and the ring: the state's colour, opaque.
                let p = at(&px, n, n / 2 + n / 5, n / 2 + n / 5);
                let (r, g, b) = s.rgb();
                assert_eq!(p, [r, g, b, 255], "{s:?} at {n}");
            }
        }
        // The marks: idle's dot and failed's bar are white at the centre, recording's centre is red.
        let n = 32;
        assert_eq!(at(&icon_rgba(Status::Idle, 32), n, 16, 16), [255, 255, 255, 255]);
        assert_eq!(at(&icon_rgba(Status::Failed, 32), n, 16, 16), [255, 255, 255, 255]);
        assert_eq!(at(&icon_rgba(Status::Recording, 32), n, 16, 16), [0xE5, 0x48, 0x4D, 255]);
    }

    #[test]
    fn the_template_shapes_differ_where_they_should() {
        let n = 36;
        let at = |s: Status, x: usize, y: usize| template_alpha(s, n as u32)[y * n + x];
        for s in [Status::Idle, Status::Recording, Status::Busy, Status::Done, Status::Failed] {
            let a = template_alpha(s, n as u32);
            assert_eq!(a.len(), n * n);
            assert_eq!(a[0], 0, "{s:?}: a corner is clear");
            // The ring reaches the top edge; recording's disc sits a little inside it.
            assert_eq!(at(s, n / 2, if s == Status::Recording { 4 } else { 1 }), 255, "{s:?}: drawn at the top");
        }
        // The centre: ready's dot, recording's disc, working's middle dot are solid; done's and
        // failed's centres are clear; between the ring and the centre only recording is filled.
        assert_eq!(at(Status::Idle, 18, 18), 255);
        assert_eq!(at(Status::Recording, 18, 18), 255);
        assert_eq!(at(Status::Busy, 18, 18), 255);
        assert_eq!(at(Status::Failed, 18, 13), 255, "the bar of the !");
        assert_eq!(at(Status::Recording, 18, 8), 255);
        assert_eq!(at(Status::Idle, 18, 8), 0);
        // No two statuses draw the same picture.
        let all: Vec<Vec<u8>> = [Status::Idle, Status::Recording, Status::Busy, Status::Done, Status::Failed].iter().map(|s| template_alpha(*s, 36)).collect();
        for i in 0..all.len() {
            for j in i + 1..all.len() {
                assert_ne!(all[i], all[j], "statuses {i} and {j} look the same");
            }
        }
    }

    #[test]
    fn the_pixmap_is_argb_in_network_order() {
        let rgba = icon_rgba(Status::Recording, 16);
        let argb = icon_argb_be(Status::Recording, 16);
        let i = (8 * 16 + 12) * 4;
        assert_eq!(&argb[i..i + 4], &[rgba[i + 3], rgba[i], rgba[i + 1], rgba[i + 2]]);
    }
}
