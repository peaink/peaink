//! The Windows pill drawn into PNGs on any host, with the drawing code the resident runs
//! (pill_draw.rs `layout` and `paint`; only the canvas differs: GDI on Windows, this software
//! rasterizer here). For the design rounds and as a regression screenshot; proof on a real
//! screen is a live run on a Windows PC.
//!
//!   DICTATION_RENDER_DIR=<folder> [DICTATION_RENDER_FONTS=<folder>] cargo test -p dictation-win --test pill_render
//!
//! writes one contact sheet per appearance and scale (`pill-dark-100.png`, `pill-light-150.png`,
//! ...): every state stacked on a desktop-coloured backdrop, each composited as Windows shows it
//! (the window region's corners, 240/255 opacity). Without DICTATION_RENDER_DIR it only checks
//! that every state draws inside its window.
//!
//! Fonts: Segoe UI is Windows' own and not redistributable, so the text is set in Selawik, the
//! open metric-compatible stand-in Microsoft publishes for it (github.com/microsoft/Selawik,
//! OFL: selawk.ttf, selawksb.ttf, selawkb.ttf in DICTATION_RENDER_FONTS); CJK falls back to the
//! Mac's Hiragino Sans GB and emoji to Noto Emoji (monochrome, as GDI draws them), standing in
//! for Windows' font linking to Microsoft YaHei UI and Segoe UI Emoji. Widths are close, not
//! identical; the layout reads every width from the canvas, so it adapts either way.

use ab_glyph::{Font as _, FontVec, PxScale, ScaleFont};
use dictation_win::pill_draw::*;
use std::path::{Path, PathBuf};

// ── The rasterizer ──────────────────────────────────────────────────────────────

struct Fonts {
    regular: Option<FontVec>,
    semibold: Option<FontVec>,
    bold: Option<FontVec>,
    fallbacks: Vec<FontVec>,
}

fn load(p: &Path, index: u32) -> Option<FontVec> {
    // (index: a face within a collection)
    let data = std::fs::read(p).ok()?;
    FontVec::try_from_vec_and_index(data, index).ok()
}

impl Fonts {
    fn find() -> Option<Fonts> {
        let dir = PathBuf::from(dictation_core::env::var("DICTATION_RENDER_FONTS").unwrap_or_else(|_| "/tmp/dictation-win-fonts/zip".into()));
        let regular = load(&dir.join("selawk.ttf"), 0);
        regular.as_ref()?;
        let mut fallbacks = Vec::new();
        for (p, i) in [
            (dir.join("../NotoEmoji.ttf"), 0),
            (PathBuf::from("/System/Library/Fonts/Hiragino Sans GB.ttc"), 0),
            (PathBuf::from("/System/Library/Fonts/STHeiti Medium.ttc"), 0),
            (PathBuf::from("/System/Library/Fonts/Apple Symbols.ttf"), 0),
            (PathBuf::from("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc"), 0),
        ] {
            if let Some(f) = load(&p, i) {
                fallbacks.push(f);
            }
        }
        Some(Fonts { regular, semibold: load(&dir.join("selawksb.ttf"), 0), bold: load(&dir.join("selawkb.ttf"), 0), fallbacks })
    }

    fn primary(&self, weight: u16) -> &FontVec {
        let pick = match weight {
            0..=500 => &self.regular,
            501..=650 => &self.semibold,
            _ => &self.bold,
        };
        pick.as_ref().or(self.regular.as_ref()).unwrap()
    }

    /// The face that has `ch`: the primary, else the first fallback with a glyph.
    fn face(&self, weight: u16, ch: char) -> &FontVec {
        let p = self.primary(weight);
        if p.glyph_id(ch).0 != 0 || ch.is_whitespace() {
            return p;
        }
        // CJK: Hiragino Sans GB W3 for regular, STHeiti Medium for semibold and bold (YaHei UI's
        // Regular and Bold under GDI's font linking); the bold face follows the regular one.
        let found: Vec<&FontVec> = self.fallbacks.iter().filter(|f| f.glyph_id(ch).0 != 0).collect();
        let cjk_bold = weight > 500 && found.len() >= 2 && ('\u{2E80}'..='\u{9FFF}').contains(&ch);
        if cjk_bold { found[1] } else { found.first().copied().unwrap_or(p) }
    }
}

/// GDI's CreateFont with a negative height asks for an em of that many pixels; ab_glyph scales
/// by ascent - descent, so convert.
fn scale_for(f: &FontVec, em_px: f32) -> PxScale {
    PxScale::from(em_px * f.height_unscaled() / f.units_per_em().unwrap_or(1000.0))
}

struct Raster<'a> {
    w: usize,
    h: usize,
    px: Vec<[f32; 3]>,
    dpi: i32,
    fonts: &'a Fonts,
}

fn rgbf(c: Rgb) -> [f32; 3] {
    [((c >> 16) & 0xFF) as f32 / 255.0, ((c >> 8) & 0xFF) as f32 / 255.0, (c & 0xFF) as f32 / 255.0]
}

impl<'a> Raster<'a> {
    fn new(w: usize, h: usize, dpi: i32, fonts: &'a Fonts) -> Self {
        Raster { w, h, px: vec![[0.0; 3]; w * h], dpi, fonts }
    }
    fn blend(&mut self, x: i32, y: i32, c: [f32; 3], a: f32) {
        if x < 0 || y < 0 || x as usize >= self.w || y as usize >= self.h || a <= 0.0 {
            return;
        }
        let a = a.min(1.0);
        let p = &mut self.px[y as usize * self.w + x as usize];
        for i in 0..3 {
            p[i] = p[i] * (1.0 - a) + c[i] * a;
        }
    }
    fn em(&self, f: Font) -> f32 {
        (f.size * self.dpi / 96) as f32
    }
    /// Coverage of a rounded box (corner radius `rr`) at pixel (x, y), anti-aliased.
    fn cover_rrect(r: Rect, rr: f32, x: i32, y: i32) -> f32 {
        let (cx, cy) = (x as f32 + 0.5, y as f32 + 0.5);
        let (l, t, rt, b) = (r.left as f32, r.top as f32, r.right as f32, r.bottom as f32);
        let (hx, hy) = ((rt - l) / 2.0, (b - t) / 2.0);
        let rr = rr.min(hx).min(hy);
        let (qx, qy) = ((cx - (l + rt) / 2.0).abs() - (hx - rr), (cy - (t + b) / 2.0).abs() - (hy - rr));
        let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - rr;
        (0.5 - outside).clamp(0.0, 1.0)
    }
}

impl Canvas for Raster<'_> {
    fn dpi(&self) -> i32 {
        self.dpi
    }
    fn text_width(&mut self, f: Font, s: &str) -> i32 {
        let em = self.em(f);
        s.chars()
            .map(|ch| {
                let face = self.fonts.face(f.weight, ch);
                face.as_scaled(scale_for(face, em)).h_advance(face.glyph_id(ch))
            })
            .sum::<f32>()
            .round() as i32
    }
    fn line_height(&mut self, f: Font) -> i32 {
        let p = self.fonts.primary(f.weight);
        let s = p.as_scaled(scale_for(p, self.em(f)));
        (s.ascent() - s.descent()).ceil() as i32
    }
    fn text(&mut self, f: Font, s: &str, x: i32, y: i32, color: Rgb) {
        let em = self.em(f);
        let p = self.fonts.primary(f.weight);
        let base = y as f32 + p.as_scaled(scale_for(p, em)).ascent();
        let mut pen = x as f32;
        let c = rgbf(color);
        for ch in s.chars() {
            let face = self.fonts.face(f.weight, ch);
            let sf = face.as_scaled(scale_for(face, em));
            let g = face.glyph_id(ch).with_scale_and_position(scale_for(face, em), ab_glyph::point(pen, base));
            pen += sf.h_advance(face.glyph_id(ch));
            if let Some(o) = face.outline_glyph(g) {
                let b = o.px_bounds();
                let mut hits = Vec::new();
                o.draw(|gx, gy, cov| hits.push((b.min.x as i32 + gx as i32, b.min.y as i32 + gy as i32, cov)));
                for (hx, hy, cov) in hits {
                    self.blend(hx, hy, c, cov);
                }
            }
        }
    }
    fn fill(&mut self, r: Rect, color: Rgb) {
        let c = rgbf(color);
        for y in r.top..r.bottom {
            for x in r.left..r.right {
                self.blend(x, y, c, 1.0);
            }
        }
    }
    fn round_rect(&mut self, r: Rect, radius: i32, fill: Rgb, edge: Rgb) {
        let rr = radius as f32 / 2.0;
        let (f, e) = (rgbf(fill), rgbf(edge));
        let inner = r.inset(1);
        for y in r.top..r.bottom {
            for x in r.left..r.right {
                let outer = Self::cover_rrect(r, rr, x, y);
                let inn = Self::cover_rrect(inner, (rr - 1.0).max(0.0), x, y);
                self.blend(x, y, e, outer - inn);
                self.blend(x, y, f, inn);
            }
        }
    }
    fn line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, color: Rgb, pen: i32) {
        let c = rgbf(color);
        let (ax, ay, bx, by) = (x0 as f32, y0 as f32, x1 as f32, y1 as f32);
        let (dx, dy) = (bx - ax, by - ay);
        let len2 = (dx * dx + dy * dy).max(1e-6);
        let half = pen as f32 / 2.0;
        for y in y0.min(y1) - pen..=y0.max(y1) + pen {
            for x in x0.min(x1) - pen..=x0.max(x1) + pen {
                let (px_, py_) = (x as f32 + 0.5, y as f32 + 0.5);
                let t = (((px_ - ax) * dx + (py_ - ay) * dy) / len2).clamp(0.0, 1.0);
                let (qx, qy) = (ax + t * dx - px_, ay + t * dy - py_);
                let d = (qx * qx + qy * qy).sqrt() - half;
                self.blend(x, y, c, (0.5 - d).clamp(0.0, 1.0));
            }
        }
    }
    fn ellipse(&mut self, r: Rect, fill: Option<Rgb>, edge: Rgb, pen: i32) {
        let (cx, cy) = ((r.left + r.right) as f32 / 2.0, (r.top + r.bottom) as f32 / 2.0);
        let (a, b) = (r.width() as f32 / 2.0, r.height() as f32 / 2.0);
        let e = rgbf(edge);
        for y in r.top - 1..r.bottom + 1 {
            for x in r.left - 1..r.right + 1 {
                let (dx, dy) = ((x as f32 + 0.5 - cx) / a, (y as f32 + 0.5 - cy) / b);
                let d = ((dx * dx + dy * dy).sqrt() - 1.0) * a.min(b);
                let outer = (0.5 - d).clamp(0.0, 1.0);
                let inner = (0.5 - (d + pen as f32)).clamp(0.0, 1.0);
                if let Some(fc) = fill {
                    self.blend(x, y, rgbf(fc), inner);
                }
                self.blend(x, y, e, outer - inner);
            }
        }
    }
}

// ── PNG (stored deflate: no compression crate) ──────────────────────────────────

fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

fn write_png(path: &Path, w: usize, h: usize, rgb: &[[f32; 3]]) {
    let mut raw = Vec::with_capacity(h * (w * 3 + 1));
    for y in 0..h {
        raw.push(0);
        for p in &rgb[y * w..(y + 1) * w] {
            for v in p {
                raw.push((v.clamp(0.0, 1.0) * 255.0).round() as u8);
            }
        }
    }
    let mut z = vec![0x78, 0x01];
    for (i, chunk) in raw.chunks(65_535).enumerate() {
        let last = (i + 1) * 65_535 >= raw.len();
        z.push(last as u8);
        z.extend_from_slice(&(chunk.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(chunk.len() as u16)).to_le_bytes());
        z.extend_from_slice(chunk);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw {
        a = (a + x as u32) % 65_521;
        b = (b + a) % 65_521;
    }
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |kind: &[u8], data: &[u8]| {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut body = kind.to_vec();
        body.extend_from_slice(data);
        out.extend_from_slice(&body);
        out.extend_from_slice(&crc32(&body).to_be_bytes());
    };
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(w as u32).to_be_bytes());
    ihdr.extend_from_slice(&(h as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(b"IHDR", &ihdr);
    chunk(b"IDAT", &z);
    chunk(b"IEND", &[]);
    std::fs::write(path, out).unwrap();
}

// ── The states ──────────────────────────────────────────────────────────────────

const KEYS: &str = "Ctrl+Alt+1–9 or click: next dictation's style";
const STOP_KEY: &str = "Copilot / Right Ctrl ×2";
const STYLES: [&str; 7] = ["1 Structured", "2 Clean", "3 Message", "4 Email", "5 Bullets", "6 Prompt", "0 Raw"];

fn idle(name: &str, style: &str, hint: &str) -> View {
    View::Idle { name: name.into(), style: style.into(), hint: hint.into() }
}

fn recording(name: &str, lit: usize, seconds: u32, warning: bool) -> View {
    let names = ["Structured", "Clean", "Message", "Email", "Bullets", "Prompt", "Raw"];
    let model = if lit == 6 { String::new() } else { " (terra fast)".into() };
    View::Recording {
        name: name.into(),
        engine: "ChatGPT".into(),
        seconds,
        warning,
        left: 1380u32.saturating_sub(seconds),
        chips: STYLES.iter().enumerate().map(|(i, s)| (s.to_string(), i == lit)).collect(),
        stop: format!("{STOP_KEY} → {}{model}", names[lit]),
        hint: "Alt+1–9 pick · Alt+0 Raw · Alt+← → next/previous".into(),
    }
}

fn levels() -> [f32; BARS] {
    let mut l = [0.0; BARS];
    for (i, v) in l.iter_mut().enumerate() {
        *v = if i < 4 { 0.0 } else { (0.15 + 0.5 * ((i as f32 * 1.7).sin() * 0.5 + 0.5)).powi(2) };
    }
    l
}

fn states() -> Vec<(&'static str, View, Ui)> {
    let hover = |h| Ui { hover: h, ..Default::default() };
    let n = dictation_core::brand::DISPLAY_NAME;
    let mut v = vec![
        ("idle", idle(n, "Prompt", KEYS), Ui::default()),
        ("idle · pointer on the name", idle(n, "Prompt", KEYS), hover(Hit::Name)),
        ("idle · pointer on the style", idle(n, "Prompt", KEYS), hover(Hit::Style)),
        ("renaming", idle(n, "Prompt", KEYS), Ui { editing: true, edit_preview: Some(n.into()), ..Default::default() }),
        ("renaming · refused", idle(n, "Prompt", KEYS), Ui { editing: true, edit_preview: Some("x".repeat(33)), edit_error: Some(dictation_core::display_name::parse(&"x".repeat(33)).unwrap_err().text()), ..Default::default() }),
        ("renaming · a CJK name typed", idle(n, "Prompt", KEYS), Ui { editing: true, edit_preview: Some("语音助手小王".into()), ..Default::default() }),
        ("idle · 32-character name", idle("Acme Dictation Assistant Pro Max", "Prompt", KEYS), Ui::default()),
        ("idle · CJK name", idle("语音助手小王", "Email", KEYS), Ui::default()),
        ("idle · emoji name", idle("🎙️ Dictate", "Clean", KEYS), Ui::default()),
        ("idle · a name cut to fit (32 wide characters)", idle(&"W".repeat(32), "Prompt", KEYS), Ui::default()),
        ("idle · pointer on a cut name", idle(&"W".repeat(32), "Prompt", KEYS), hover(Hit::Name)),
        ("idle · no polish.toml", idle(n, "Raw", "Dictations are delivered as spoken"), Ui::default()),
    ];
    for (i, s) in STYLES.iter().enumerate() {
        let label: &'static str = Box::leak(format!("recording · {s}").into_boxed_str());
        v.push((label, recording(n, i, 12 + i as u32 * 7, false), Ui::default()));
    }
    v.push(("recording · near the limit", recording(n, 5, 22 * 60 + 41, true), Ui::default()));
    v.push(("recording · CJK name", recording("语音助手小王", 1, 5, false), Ui::default()));
    v.push(("recording · a name cut to fit", recording(&"W".repeat(32), 1, 5, false), Ui::default()));
    for (label, text, tone) in [
        ("starting", "Starting…", Tone::Busy),
        ("transcribing", "Transcribing…", Tone::Busy),
        ("polishing", "Polishing · Prompt…", Tone::Busy),
        ("an error", "No internet: the recording is kept for a retry", Tone::Error),
        ("a very quiet recording", dictation_core::transcriber::VERY_QUIET, Tone::Error),
    ] {
        v.push((label, View::Message { name: n.into(), text: text.into(), tone }, Ui::default()));
    }
    v
}

/// Composites each state's window onto a backdrop, as Windows shows it, in one sheet.
fn sheet(fonts: &Fonts, dark: bool, dpi: i32, out: &Path) {
    let th = Theme::for_dark(dark);
    let backdrop = if dark { 0x0F2A44 } else { 0xC8D8EA };
    let label_c = if dark { 0xC9D6E3 } else { 0x23374B };
    let lv = levels();
    // Lay out first, to size the sheet.
    let mut probe = Raster::new(1, 1, dpi, fonts);
    let ls: Vec<_> = states().into_iter().map(|(n, v, ui)| (n, layout(&mut probe, &v, &ui), v, ui)).collect();
    let m = 24 * dpi / 96;
    let label_h = 22 * dpi / 96;
    let sw = ls.iter().map(|(_, l, _, _)| l.w).max().unwrap() + 2 * m;
    let sh: i32 = ls.iter().map(|(_, l, _, _)| l.h + label_h + m).sum::<i32>() + m;
    let mut s = Raster::new(sw as usize, sh as usize, dpi, fonts);
    s.fill(Rect::new(0, 0, sw, sh), backdrop);
    let mut y = m;
    for (name, l, v, ui) in &ls {
        s.text(Font { size: 11, weight: 400 }, name, m, y, label_c);
        y += label_h;
        let mut win = Raster::new(l.w as usize, l.h as usize, dpi, fonts);
        paint(&mut win, Rect::new(0, 0, l.w, l.h), v, ui, &th, &lv);
        // The window region: CreateRoundRectRgn(0, 0, w + 1, h + 1, corner, corner), aliased;
        // the layered window's 240/255 opacity.
        let region = Rect::new(0, 0, l.w + 1, l.h + 1);
        for wy in 0..l.h {
            for wx in 0..l.w {
                if Raster::cover_rrect(region, l.corner as f32 / 2.0, wx, wy) >= 0.5 {
                    let p = win.px[wy as usize * l.w as usize + wx as usize];
                    s.blend(m + wx, y + wy, p, 240.0 / 255.0);
                }
            }
        }
        y += l.h + m;
    }
    write_png(out, sw as usize, sh as usize, &s.px);
}

#[test]
fn every_state_draws_inside_its_window() {
    let Some(fonts) = Fonts::find() else {
        eprintln!("pill_render: no Selawik in DICTATION_RENDER_FONTS; skipped");
        return;
    };
    for dpi in [96, 144] {
        let mut probe = Raster::new(1, 1, dpi, &fonts);
        for (name, v, ui) in states() {
            let l = layout(&mut probe, &v, &ui);
            assert!(l.w <= 760 * dpi / 96, "{name}: {} px wide", l.w);
            if let View::Idle { .. } = v {
                assert!(l.name.right <= l.style.left && l.style.right <= l.w, "{name}");
            }
            if let View::Recording { .. } = v {
                for (_, _, r) in &l.chips {
                    assert!(r.right <= l.w && r.bottom <= l.stop_y, "{name}: chip outside");
                }
            }
        }
    }
    let Ok(dir) = dictation_core::env::var("DICTATION_RENDER_DIR") else { return };
    let dir = PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (dark, tag) in [(true, "dark"), (false, "light")] {
        for (dpi, pct) in [(96, 100), (144, 150)] {
            sheet(&fonts, dark, dpi, &dir.join(format!("pill-{tag}-{pct}.png")));
        }
    }
}
