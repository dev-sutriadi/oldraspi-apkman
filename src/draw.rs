//! Software canvas, NT-style bevels and text. Shared origin with rcontrol (oldraspi-cpanel).

use ab_glyph::{Font, FontRef, Glyph, PxScale, ScaleFont};
use std::collections::HashMap;

pub const FACE: u32 = 0xced7c5;
pub const LIGHT: u32 = 0xffffff;
pub const SHADOW: u32 = 0x73866b;
pub const DARK: u32 = 0x000000;
pub const HILITE: u32 = 0x296931;

/// Font size in pixels per em.
const EM: f32 = 12.0;
/// Rasterized glyphs kept before the cache is emptied.
const MAX_GLYPHS: usize = 512;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Rect { x, y, w, h }
    }
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

#[derive(Clone)]
pub struct Canvas {
    pub w: i32,
    pub h: i32,
    pub px: Vec<u32>,
}

impl Canvas {
    pub fn new(w: i32, h: i32) -> Self {
        let (w, h) = (w.max(1), h.max(1));
        Canvas { w, h, px: vec![FACE; (w * h) as usize] }
    }

    pub fn fill(&mut self, r: Rect, c: u32) {
        let (x0, x1) = (r.x.clamp(0, self.w), (r.x + r.w).clamp(0, self.w));
        for y in r.y.max(0)..(r.y + r.h).min(self.h) {
            let row = (y * self.w) as usize;
            if x0 < x1 {
                self.px[row + x0 as usize..row + x1 as usize].fill(c);
            }
        }
    }

    fn edge(&mut self, r: Rect, top_left: u32, bottom_right: u32) {
        self.fill(Rect::new(r.x, r.y, r.w - 1, 1), top_left);
        self.fill(Rect::new(r.x, r.y, 1, r.h - 1), top_left);
        self.fill(Rect::new(r.x, r.y + r.h - 1, r.w, 1), bottom_right);
        self.fill(Rect::new(r.x + r.w - 1, r.y, 1, r.h), bottom_right);
    }

    fn inner(r: Rect) -> Rect {
        Rect::new(r.x + 1, r.y + 1, r.w - 2, r.h - 2)
    }

    /// Raised button border.
    pub fn raised(&mut self, r: Rect) {
        self.edge(r, LIGHT, DARK);
        self.edge(Self::inner(r), FACE, SHADOW);
    }

    /// Pressed button border.
    pub fn pressed(&mut self, r: Rect) {
        self.edge(r, DARK, LIGHT);
        self.edge(Self::inner(r), SHADOW, FACE);
    }

    /// Thin sunken border of status bars and sliders.
    pub fn sunken(&mut self, r: Rect) {
        self.edge(r, SHADOW, LIGHT);
    }

    /// Sunken border of text fields and lists.
    pub fn field(&mut self, r: Rect, inside: u32) {
        self.fill(r, inside);
        self.edge(r, SHADOW, LIGHT);
        self.edge(Self::inner(r), DARK, FACE);
    }

    /// Check box of 13x13 pixels.
    pub fn check(&mut self, x: i32, y: i32, on: bool, inside: u32, color: u32) {
        self.field(Rect::new(x, y, 13, 13), inside);
        if on {
            for i in 0..7 {
                let dy = if i < 3 { 5 + i } else { 9 - i };
                self.fill(Rect::new(x + 3 + i, y + dy, 1, 3), color);
            }
        }
    }

    /// Copy a picture of the size of `r`, cut off at the edges.
    pub fn paste(&mut self, r: Rect, px: &[u32]) {
        for (y, row) in (r.y..).zip(px.chunks(r.w.max(1) as usize)) {
            for (x, &p) in (r.x..).zip(row) {
                if x >= 0 && y >= 0 && x < self.w && y < self.h {
                    self.px[(y * self.w + x) as usize] = p;
                }
            }
        }
    }

    fn blend(&mut self, x: i32, y: i32, c: u32, a: u8) {
        if a == 0 || x < 0 || y < 0 || x >= self.w || y >= self.h {
            return;
        }
        let d = &mut self.px[(y * self.w + x) as usize];
        let a = a as u32;
        let mix = |s: u32| {
            let (f, b) = (c >> s & 255, *d >> s & 255);
            ((f * a + b * (255 - a) + 127) / 255) << s
        };
        *d = mix(16) | mix(8) | mix(0);
    }
}

struct Bitmap {
    left: i32,
    top: i32,
    w: i32,
    adv: i32,
    data: Vec<u8>,
}

/// Regular and bold faces, mapped from disk so their pages can be dropped by the kernel.
pub struct Fonts {
    face: [FontRef<'static>; 2],
    scale: [PxScale; 2],
    cache: HashMap<(char, bool), Bitmap>,
    /// Distance from the top of a text line to its baseline.
    ascent: i32,
}

pub const LINE_H: i32 = 14;

impl Fonts {
    pub fn load() -> Result<Self, String> {
        const DIRS: [&str; 3] =
            ["/usr/share/fonts/dejavu", "/usr/share/fonts/truetype/dejavu", "/usr/share/fonts/TTF"];
        let find = |names: &[&str]| {
            names
                .iter()
                .flat_map(|n| DIRS.iter().map(move |d| format!("{d}/{n}.ttf")))
                .find_map(|p| Self::map(&p))
        };
        let regular = find(&["DejaVuSans", "DejaVuSansCondensed"])
            .ok_or("DejaVu Sans font not found (Alpine: apk add font-dejavu)")?;
        let bold = find(&["DejaVuSans-Bold", "DejaVuSansCondensed-Bold"])
            .unwrap_or_else(|| regular.clone());
        let scale = |f: &FontRef| {
            PxScale::from(EM * f.height_unscaled() / f.units_per_em().unwrap_or(2048.0))
        };
        let scale = [scale(&regular), scale(&bold)];
        Ok(Fonts { face: [regular, bold], scale, cache: HashMap::new(), ascent: 11 })
    }

    fn map(path: &str) -> Option<FontRef<'static>> {
        let file = std::fs::File::open(path).ok()?;
        // SAFETY: system font files are replaced, not rewritten in place, by the package manager.
        let map = unsafe { memmap2::Mmap::map(&file) }.ok()?;
        // Fonts live as long as the process.
        FontRef::try_from_slice(Box::leak(Box::new(map))).ok()
    }

    fn glyph(&mut self, ch: char, bold: bool) -> &Bitmap {
        if self.cache.len() >= MAX_GLYPHS && !self.cache.contains_key(&(ch, bold)) {
            self.cache.clear();
        }
        let (face, scale) = (&self.face[bold as usize], self.scale[bold as usize]);
        self.cache.entry((ch, bold)).or_insert_with(|| {
            let id = face.glyph_id(ch);
            let adv = face.as_scaled(scale).h_advance(id).round() as i32;
            let glyph: Glyph = id.with_scale(scale);
            let mut bmp = Bitmap { left: 0, top: 0, w: 0, adv, data: Vec::new() };
            if let Some(o) = face.outline_glyph(glyph) {
                let b = o.px_bounds();
                bmp.left = b.min.x as i32;
                bmp.top = b.min.y as i32;
                bmp.w = b.width() as i32;
                bmp.data = vec![0; bmp.w as usize * b.height() as usize];
                o.draw(|x, y, v| {
                    let i = y as usize * bmp.w as usize + x as usize;
                    if let Some(d) = bmp.data.get_mut(i) {
                        *d = (v.clamp(0.0, 1.0) * 255.0) as u8;
                    }
                });
            }
            bmp
        })
    }

    pub fn width(&mut self, s: &str, bold: bool) -> i32 {
        s.chars().map(|c| self.glyph(c, bold).adv).sum()
    }

    /// Shorten `s` with an ellipsis so that it fits in `max` pixels.
    pub fn fit(&mut self, s: &str, bold: bool, max: i32) -> String {
        if self.width(s, bold) <= max {
            return s.to_string();
        }
        // In a very narrow space a few letters say more than an ellipsis.
        let dots = if max < 48 { "" } else { "..." };
        let mut left = max - self.width(dots, bold);
        let mut out = String::new();
        for c in s.chars() {
            left -= self.glyph(c, bold).adv;
            if left < 0 {
                break;
            }
            out.push(c);
        }
        out.push_str(dots);
        out
    }

    /// Break text into lines of at most `max` pixels.
    pub fn wrap(&mut self, text: &str, max: i32) -> Vec<String> {
        let mut out = Vec::new();
        for l in text.lines() {
            let mut cur = String::new();
            for w in l.split(' ') {
                let longer = if cur.is_empty() { w.to_string() } else { format!("{cur} {w}") };
                if cur.is_empty() || self.width(&longer, false) <= max {
                    cur = longer;
                } else {
                    out.push(std::mem::replace(&mut cur, w.to_string()));
                }
            }
            out.push(self.fit(&cur, false, max));
        }
        out
    }

    /// Draw one line whose top-left corner is at (x, y).
    pub fn text(&mut self, c: &mut Canvas, x: i32, y: i32, s: &str, bold: bool, color: u32) {
        let base = y + self.ascent;
        let mut pen = x;
        for ch in s.chars() {
            let g = self.glyph(ch, bold);
            for (i, &a) in g.data.iter().enumerate() {
                let i = i as i32;
                c.blend(pen + g.left + i % g.w, base + g.top + i / g.w, color, a);
            }
            pen += g.adv;
        }
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drawing_outside_the_canvas_is_clipped() {
        let mut c = Canvas::new(4, 4);
        c.fill(Rect::new(-5, -5, 100, 100), 1);
        assert!(c.px.iter().all(|&p| p == 1));
        c.fill(Rect::new(10, 10, 5, 5), 2);
        c.raised(Rect::new(-2, -2, 9, 9));
    }

    #[test]
    fn blending_uses_alpha() {
        let mut c = Canvas::new(1, 1);
        c.px[0] = 0;
        c.blend(0, 0, 0xffffff, 0);
        assert_eq!(c.px[0], 0);
        c.blend(0, 0, 0xffffff, 255);
        assert_eq!(c.px[0], 0xffffff);
    }
}
