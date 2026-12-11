//! Drawing for the pill and its menu: a pixel buffer (0x00RRGGBB, the X server's 24-bit
//! TrueColor layout), filled shapes, and text from system font files rasterized in-process by
//! ab_glyph. Fonts are memory-mapped, so only the pages of the glyphs drawn become resident;
//! a glyph is rasterized once per size and kept. No fontconfig, cairo or pango.
//!
//! Font chain, first file found wins, then per glyph the next font that has it: Noto Sans CJK
//! SC (the Python pill's CSS font; index 2 of the collection), Droid Sans Fallback, WenQuanYi
//! Micro Hei, then DejaVu Sans for symbols. `DICTATION_FONT` puts another file first.
//!
//! Emoji (a display name may hold them, 2026-11-29): a character no outline font has is drawn
//! from Noto Color Emoji when it is installed (Xubuntu's default), whose glyphs are PNG bitmaps:
//! the strike is decoded and scaled down to the text's size. That font is mapped only the first
//! time such a character is drawn, so a pill that never shows an emoji never touches it. Joiners
//! and variation selectors draw nothing (no shaping here: a joined sequence shows its parts).

use ab_glyph::{Font, FontRef, GlyphId, PxScale, ScaleFont};
use std::collections::HashMap;

pub type Rgb = u32;

pub const fn rgb(r: u8, g: u8, b: u8) -> Rgb {
    (r as u32) << 16 | (g as u32) << 8 | b as u32
}

pub struct Canvas {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u32>,
}

fn mix(dst: u32, src: u32, a: f32) -> u32 {
    let ch = |s: u32| -> u32 {
        let d = (dst >> s) & 0xff;
        let c = (src >> s) & 0xff;
        ((d as f32) + ((c as f32) - (d as f32)) * a).round().clamp(0.0, 255.0) as u32
    };
    ch(16) << 16 | ch(8) << 8 | ch(0)
}

impl Canvas {
    pub fn new(w: usize, h: usize, bg: Rgb) -> Canvas {
        Canvas { w, h, px: vec![bg; w * h] }
    }

    pub fn blend(&mut self, x: i32, y: i32, c: Rgb, a: f32) {
        if x < 0 || y < 0 || x as usize >= self.w || y as usize >= self.h || a <= 0.0 {
            return;
        }
        let i = y as usize * self.w + x as usize;
        self.px[i] = if a >= 1.0 { c } else { mix(self.px[i], c, a) };
    }

    pub fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: Rgb) {
        for yy in y.max(0)..(y + h).min(self.h as i32) {
            for xx in x.max(0)..(x + w).min(self.w as i32) {
                self.px[yy as usize * self.w + xx as usize] = c;
            }
        }
    }

    /// A one-pixel frame.
    pub fn frame(&mut self, x: i32, y: i32, w: i32, h: i32, c: Rgb) {
        self.rect(x, y, w, 1, c);
        self.rect(x, y + h - 1, w, 1, c);
        self.rect(x, y, 1, h, c);
        self.rect(x + w - 1, y, 1, h, c);
    }

    /// A filled rectangle with round ends (radius r), antialiased.
    pub fn round_rect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, c: Rgb) {
        for py in (y.floor() as i32)..((y + h).ceil() as i32) {
            for px in (x.floor() as i32)..((x + w).ceil() as i32) {
                let (cx, cy) = (px as f32 + 0.5, py as f32 + 0.5);
                let qx = (cx - (x + w / 2.0)).abs() - (w / 2.0 - r);
                let qy = (cy - (y + h / 2.0)).abs() - (h / 2.0 - r);
                let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r;
                self.blend(px, py, c, (0.5 - outside).clamp(0.0, 1.0));
            }
        }
    }

    pub fn circle(&mut self, cx: f32, cy: f32, r: f32, c: Rgb) {
        self.round_rect(cx - r, cy - r, 2.0 * r, 2.0 * r, r, c);
    }

    /// A line of width `w`, antialiased (the check mark and the cross).
    pub fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, w: f32, c: Rgb) {
        let (minx, maxx) = (x0.min(x1) - w, x0.max(x1) + w);
        let (miny, maxy) = (y0.min(y1) - w, y0.max(y1) + w);
        let (dx, dy) = (x1 - x0, y1 - y0);
        let len2 = (dx * dx + dy * dy).max(1e-6);
        for py in (miny.floor() as i32)..(maxy.ceil() as i32) {
            for px in (minx.floor() as i32)..(maxx.ceil() as i32) {
                let (cx, cy) = (px as f32 + 0.5, py as f32 + 0.5);
                let t = (((cx - x0) * dx + (cy - y0) * dy) / len2).clamp(0.0, 1.0);
                let d = ((cx - x0 - t * dx).powi(2) + (cy - y0 - t * dy).powi(2)).sqrt();
                self.blend(px, py, c, (w / 2.0 + 0.5 - d).clamp(0.0, 1.0));
            }
        }
    }

    /// Bytes for PutImage (ZPixmap, 32 bits per pixel, the server's byte order: little endian).
    pub fn bytes(&self) -> Vec<u8> {
        self.px.iter().flat_map(|p| p.to_le_bytes()).collect()
    }
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

/// A PNG of 8-bit RGB rows, each led by its filter byte (0), written by hand: stored deflate
/// blocks, so no image crate (the screenshots of the pill and of a test session).
pub fn png(w: u32, h: u32, raw: &[u8]) -> Vec<u8> {
    let chunk = |out: &mut Vec<u8>, kind: &[u8], data: &[u8]| {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut body = kind.to_vec();
        body.extend_from_slice(data);
        out.extend_from_slice(&body);
        out.extend_from_slice(&crc32(&body).to_be_bytes());
    };
    let mut z = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = raw.chunks(65535).collect();
    for (i, b) in blocks.iter().enumerate() {
        z.push(u8::from(i + 1 == blocks.len()));
        z.extend_from_slice(&(b.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(b.len() as u16)).to_le_bytes());
        z.extend_from_slice(b);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &v in raw {
        a = (a + v as u32) % 65521;
        b = (b + a) % 65521;
    }
    z.extend_from_slice(&(b << 16 | a).to_be_bytes());
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = w.to_be_bytes().to_vec();
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}

impl Canvas {
    /// The canvas as a PNG.
    pub fn png(&self) -> Vec<u8> {
        let mut raw = Vec::with_capacity((self.w * 3 + 1) * self.h);
        for row in self.px.chunks(self.w.max(1)) {
            raw.push(0);
            for p in row {
                raw.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, *p as u8]);
            }
        }
        png(self.w as u32, self.h as u32, &raw)
    }
}

struct Face {
    // The font borrows the mapping, which lives as long as the process (leaked once at start).
    font: FontRef<'static>,
}

pub struct Fonts {
    faces: Vec<Face>,
    /// The colour emoji font: None until a character needs it, then Some(the face, if found).
    emoji: Option<Option<Face>>,
    /// (char, size in 1/10 px) -> (face, advance, left, top, w, h, coverage)
    cache: HashMap<(char, u32), Glyph>,
    pub names: Vec<String>,
}

struct Glyph {
    advance: f32,
    left: i32,
    top: i32,
    w: usize,
    h: usize,
    cov: Vec<u8>,
    /// A colour glyph (emoji): RGB and alpha per pixel, drawn as is instead of `cov`.
    color: Option<Vec<(Rgb, u8)>>,
}

const EMOJI_FONTS: &[&str] = &["/usr/share/fonts/truetype/noto/NotoColorEmoji.ttf", "/usr/share/fonts/noto/NotoColorEmoji.ttf", "/usr/share/fonts/google-noto-color-emoji/NotoColorEmoji.ttf"];

/// Characters that draw nothing and take no room: joiners, variation selectors, tag characters.
fn invisible(ch: char) -> bool {
    matches!(ch as u32, 0x200B..=0x200D | 0x2060 | 0xFE00..=0xFE0F | 0xE0020..=0xE007F | 0xE0100..=0xE01EF)
}

/// A PNG bitmap glyph decoded to straight RGBA and box-filtered down to `w` x `h`.
fn decode_scaled(data: &[u8], w: usize, h: usize) -> Option<Vec<(Rgb, u8)>> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(data));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16 | png::Transformations::ALPHA);
    let mut r = dec.read_info().ok()?;
    let mut buf = vec![0; r.output_buffer_size()?];
    let info = r.next_frame(&mut buf).ok()?;
    let (sw, sh) = (info.width as usize, info.height as usize);
    let ch = info.color_type.samples();
    if sw == 0 || sh == 0 || w == 0 || h == 0 || ch == 0 || ch > 4 {
        return None;
    }
    let mut out = Vec::with_capacity(w * h);
    for y in 0..h {
        let (y0, y1) = (y * sh / h, ((y + 1) * sh / h).max(y * sh / h + 1));
        for x in 0..w {
            let (x0, x1) = (x * sw / w, ((x + 1) * sw / w).max(x * sw / w + 1));
            let (mut r_, mut g, mut b, mut a, mut n) = (0u32, 0u32, 0u32, 0u32, 0u32);
            for yy in y0..y1.min(sh) {
                for xx in x0..x1.min(sw) {
                    let i = (yy * sw + xx) * ch;
                    let (pr, pg, pb, pa) = match ch {
                        4 => (buf[i], buf[i + 1], buf[i + 2], buf[i + 3]),
                        3 => (buf[i], buf[i + 1], buf[i + 2], 255),
                        2 => (buf[i], buf[i], buf[i], buf[i + 1]),
                        _ => (buf[i], buf[i], buf[i], 255),
                    };
                    let pa = pa as u32;
                    r_ += pr as u32 * pa;
                    g += pg as u32 * pa;
                    b += pb as u32 * pa;
                    a += pa;
                    n += 1;
                }
            }
            let px = match (r_.checked_div(a), g.checked_div(a), b.checked_div(a)) {
                (Some(rr), Some(gg), Some(bb)) => (rgb(rr as u8, gg as u8, bb as u8), (a / n.max(1)) as u8),
                _ => (0, 0), // a fully transparent pixel
            };
            out.push(px);
        }
    }
    Some(out)
}

const CANDIDATES: &[(&str, u32)] = &[
    ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", 2),
    ("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc", 2),
    ("/usr/share/fonts/opentype/noto/NotoSansCJKsc-Regular.otf", 0),
    ("/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf", 0),
    ("/usr/share/fonts/truetype/wqy/wqy-microhei.ttc", 0),
    ("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", 0),
];

fn map(path: &str, index: u32) -> Option<Face> {
    let file = std::fs::File::open(path).ok()?;
    let mm = unsafe { memmap2::Mmap::map(&file) }.ok()?;
    let data: &'static [u8] = Box::leak(Box::new(mm));
    let font = FontRef::try_from_slice_and_index(data, index).ok()?;
    Some(Face { font })
}

impl Fonts {
    pub fn load() -> Fonts {
        let mut faces = Vec::new();
        let mut names = Vec::new();
        let first = dictation_core::env::var("DICTATION_FONT").ok().filter(|p| !p.is_empty());
        for (p, i) in first.iter().map(|p| (p.as_str(), 0)).chain(CANDIDATES.iter().copied()) {
            if let Some(f) = map(p, i) {
                faces.push(f);
                names.push(p.to_string());
            }
        }
        Fonts { faces, emoji: None, cache: HashMap::new(), names }
    }

    pub fn has_any(&self) -> bool {
        !self.faces.is_empty()
    }

    fn glyph(&mut self, ch: char, size: f32) -> Option<&Glyph> {
        let key = (ch, (size * 10.0) as u32);
        if !self.cache.contains_key(&key) && invisible(ch) {
            self.cache.insert(key, Glyph { advance: 0.0, left: 0, top: 0, w: 0, h: 0, cov: Vec::new(), color: None });
        }
        if !self.cache.contains_key(&key) && !self.faces.iter().any(|f| f.font.glyph_id(ch) != GlyphId(0)) {
            if let Some(g) = self.emoji_glyph(ch, size) {
                self.cache.insert(key, g);
            }
        }
        if !self.cache.contains_key(&key) {
            let face = self.faces.iter().find(|f| f.font.glyph_id(ch) != GlyphId(0)).or(self.faces.first())?;
            let scale = PxScale::from(size);
            let sf = face.font.as_scaled(scale);
            let id = face.font.glyph_id(ch);
            let advance = sf.h_advance(id);
            let g = id.with_scale_and_position(scale, ab_glyph::point(0.0, sf.ascent()));
            let glyph = match face.font.outline_glyph(g) {
                Some(o) => {
                    let b = o.px_bounds();
                    let (w, h) = (b.width() as usize, b.height() as usize);
                    let mut cov = vec![0u8; w * h];
                    o.draw(|x, y, c| {
                        if (x as usize) < w && (y as usize) < h {
                            cov[y as usize * w + x as usize] = (c * 255.0) as u8;
                        }
                    });
                    Glyph { advance, left: b.min.x as i32, top: b.min.y as i32, w, h, cov, color: None }
                }
                None => Glyph { advance, left: 0, top: 0, w: 0, h: 0, cov: Vec::new(), color: None },
            };
            self.cache.insert(key, glyph);
        }
        self.cache.get(&key)
    }

    /// A character from the colour emoji font, as tall as the text's capital letters plus a
    /// little, centred in the line; None when the font is missing or lacks it.
    fn emoji_glyph(&mut self, ch: char, size: f32) -> Option<Glyph> {
        if self.emoji.is_none() {
            self.emoji = Some(EMOJI_FONTS.iter().find_map(|p| map(p, 0)));
        }
        let line = self.height(size);
        let face = self.emoji.as_ref()?.as_ref()?;
        let id = face.font.glyph_id(ch);
        if id == GlyphId(0) {
            return None;
        }
        let img = face.font.glyph_raster_image2(id, 128)?;
        if !matches!(img.format, ab_glyph::GlyphImageFormat::Png) || img.pixels_per_em == 0 {
            return None;
        }
        let px = (size * 0.95).round();
        let scale = px / img.pixels_per_em as f32;
        let (w, h) = (((img.width as f32) * scale).round().max(1.0) as usize, ((img.height as f32) * scale).round().max(1.0) as usize);
        let color = decode_scaled(img.data, w, h)?;
        Some(Glyph { advance: w as f32 + size * 0.1, left: (size * 0.05).round() as i32, top: ((line - h as f32) / 2.0).round() as i32, w, h, cov: Vec::new(), color: Some(color) })
    }

    /// Line metrics (ascent + descent) of the first face at `size`.
    pub fn height(&self, size: f32) -> f32 {
        self.faces.first().map(|f| {
            let s = f.font.as_scaled(PxScale::from(size));
            s.ascent() - s.descent()
        }).unwrap_or(size)
    }

    pub fn width(&mut self, text: &str, size: f32) -> f32 {
        text.chars().map(|c| self.glyph(c, size).map(|g| g.advance).unwrap_or(0.0)).sum()
    }

    /// Draw `text` with its top at `y` (line box of [`Fonts::height`]); the x after it.
    pub fn draw(&mut self, cv: &mut Canvas, x: f32, y: f32, text: &str, size: f32, color: Rgb) -> f32 {
        let mut pen = x;
        for ch in text.chars() {
            let Some(g) = self.glyph(ch, size) else { continue };
            if let Some(color) = &g.color {
                for gy in 0..g.h {
                    for gx in 0..g.w {
                        let (c, a) = color[gy * g.w + gx];
                        cv.blend(pen.round() as i32 + g.left + gx as i32, y.round() as i32 + g.top + gy as i32, c, a as f32 / 255.0);
                    }
                }
                pen += g.advance;
                continue;
            }
            for gy in 0..g.h {
                for gx in 0..g.w {
                    let c = g.cov[gy * g.w + gx];
                    if c > 0 {
                        cv.blend(pen.round() as i32 + g.left + gx as i32, y.round() as i32 + g.top + gy as i32, color, c as f32 / 255.0);
                    }
                }
            }
            pen += g.advance;
        }
        pen
    }

    /// Cut `text` to fit `max` px, ending in "…".
    pub fn ellipsize(&mut self, text: &str, size: f32, max: f32) -> String {
        if self.width(text, size) <= max {
            return text.to_string();
        }
        let ell = self.width("…", size);
        let mut out = String::new();
        let mut w = 0.0;
        for c in text.chars() {
            let cw = self.width(&c.to_string(), size);
            if w + cw + ell > max {
                break;
            }
            w += cw;
            out.push(c);
        }
        out.push('…');
        out
    }

    /// Break `text` into lines of at most `max` px (CJK breaks anywhere, others at spaces).
    pub fn wrap(&mut self, text: &str, size: f32, max: f32) -> Vec<String> {
        let mut lines = Vec::new();
        for para in text.split('\n') {
            let mut line = String::new();
            let mut w = 0.0;
            for c in para.chars() {
                let cw = self.width(&c.to_string(), size);
                if w + cw > max && !line.is_empty() {
                    // Break at the last space for Latin words.
                    if let Some(i) = line.rfind(' ').filter(|_| c.is_ascii_alphanumeric()) {
                        let rest = line[i + 1..].to_string();
                        line.truncate(i);
                        lines.push(std::mem::take(&mut line));
                        line = rest;
                        w = self.width(&line, size);
                    } else {
                        lines.push(std::mem::take(&mut line));
                        w = 0.0;
                    }
                }
                line.push(c);
                w += cw;
            }
            lines.push(line);
        }
        lines
    }
}
