mod icons;

use crate::glass::Art;
use fontdue::{Font, FontSettings, Metrics};
use std::collections::HashMap;
use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, Rect, Transform};

pub const WHITE: u32 = 0xfffafbff;
pub const SOFT: u32 = 0xc6e5e9f4;
pub const SUB: u32 = 0x9bd5deed;
pub const FOG: u32 = 0x19ffffff;
pub const HOT: u32 = 0x38ffffff;
pub const INK: u32 = 0xff19202c;
pub struct Fonts {
    text: [Font; 2],
    cache: HashMap<(usize, char, u16), (Metrics, Vec<u8>)>,
}
impl Fonts {
    pub fn new() -> Self {
        let dir = std::path::PathBuf::from(std::env::var_os("WINDIR").unwrap()).join("Fonts");
        let text = [
            ("Rubik-Regular.ttf", "segoeui.ttf"),
            ("Rubik-Bold.ttf", "segoeuib.ttf"),
        ]
        .map(|(name, fallback)| {
            let font = std::fs::read(dir.join(name))
                .or_else(|_| std::fs::read(dir.join(fallback)))
                .unwrap();
            Font::from_bytes(font, FontSettings::default()).unwrap()
        });
        Self {
            text,
            cache: HashMap::new(),
        }
    }
}

pub struct Canvas<'a> {
    pub buf: &'a mut Pixmap,
    pub scale: f32,
    pub fonts: &'a mut Fonts,
    pub opacity: f32,
    pub light: bool,
}
impl Canvas<'_> {
    pub fn glow(&mut self, x: f32, y: f32, w: f32, h: f32, strength: f32) {
        if strength <= 0. {
            return;
        }
        let alpha = self.opacity;
        self.opacity *= strength;
        self.pill(x, y, w, h, HOT);
        self.opacity = alpha;
    }
    fn tint(&self, color: u32) -> u32 {
        if !self.light {
            return color;
        }
        match color {
            WHITE => 0xff141923,
            SOFT => 0xe0333946,
            SUB => 0xc24a5261,
            FOG => 0x160f2136,
            HOT => 0x340f2136,
            INK => 0xfffafbff,
            _ => color,
        }
    }
    pub fn pill(&mut self, x: f32, y: f32, w: f32, h: f32, color: u32) {
        self.swatch(x, y, w, h, self.tint(color));
    }

    // User-selected colors must not be remapped by the light theme.
    pub fn swatch(&mut self, x: f32, y: f32, w: f32, h: f32, color: u32) {
        if w <= 0. || h <= 0. {
            return;
        }
        self.rounded(x, y, w, h, w.min(h) * 0.5, &self.brush(color));
    }

    fn brush(&self, color: u32) -> Paint<'static> {
        let mut p = Paint::default();
        p.set_color_rgba8(
            (color >> 16) as u8,
            (color >> 8) as u8,
            color as u8,
            ((color >> 24) as f32 * self.opacity) as u8,
        );
        p
    }

    pub fn rounded(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, p: &Paint) {
        let s = self.scale;
        let (x, y, w, h) = (x * s, y * s, w * s, h * s);
        let r = radius * s;
        if r < 0.7 {
            if let Some(rect) = Rect::from_xywh(x, y, w, h) {
                self.buf.fill_rect(rect, p, Transform::identity(), None);
            }
            return;
        }
        let mut b = PathBuilder::new();
        let d = r * 0.4477;
        b.move_to(x + r, y);
        b.line_to(x + w - r, y);
        b.cubic_to(x + w - d, y, x + w, y + d, x + w, y + r);
        b.line_to(x + w, y + h - r);
        b.cubic_to(x + w, y + h - d, x + w - d, y + h, x + w - r, y + h);
        b.line_to(x + r, y + h);
        b.cubic_to(x + d, y + h, x, y + h - d, x, y + h - r);
        b.line_to(x, y + r);
        b.cubic_to(x, y + d, x + d, y, x + r, y);
        b.close();
        if let Some(path) = b.finish() {
            self.buf
                .fill_path(&path, p, FillRule::Winding, Transform::identity(), None);
        }
    }
    pub fn advance(&self, face: usize, size: f32, ch: char) -> f32 {
        self.fonts.text[face]
            .metrics(glyph(ch), (size * self.scale).round())
            .advance_width
            / self.scale
    }
    pub fn width(&self, face: usize, size: f32, text: &str) -> f32 {
        let px = (size * self.scale).round();
        text.chars()
            .map(|ch| self.fonts.text[face].metrics(glyph(ch), px).advance_width)
            .sum::<f32>()
            / self.scale
    }
    pub fn text(
        &mut self,
        face: usize,
        size: f32,
        txt: &str,
        x: f32,
        cy: f32,
        max: f32,
        color: u32,
    ) {
        if self.width(face, size, txt) <= max {
            self.run(face, size, txt, x, cy, max, color);
            return;
        }
        let mut tail = String::new();
        let mut used = self.width(face, size, "…");
        for c in txt.chars() {
            used += self.fonts.text[face]
                .metrics(glyph(c), (size * self.scale).round())
                .advance_width
                / self.scale;
            if used > max {
                break;
            }
            tail.push(c);
        }
        tail.push('…');
        self.run(face, size, &tail, x, cy, max, color);
    }
    pub fn center(
        &mut self,
        face: usize,
        size: f32,
        txt: &str,
        x: f32,
        cy: f32,
        w: f32,
        color: u32,
    ) {
        let dx = (w - self.width(face, size, txt)).max(0.) / 2.;
        self.text(face, size, txt, x + dx, cy, w, color);
    }
    pub fn icon(&mut self, txt: &str, x: f32, cy: f32, size: f32, color: u32) {
        self.rotated_icon(txt, x, cy, size, color, 0.);
    }

    #[inline]
    pub fn rotated_icon(&mut self, key: &str, x: f32, cy: f32, size: f32, color: u32, angle: f32) {
        if size <= 0. || self.opacity <= 0. {
            return;
        }
        let Some(path) = icons::path(key) else { return };
        let s = size * self.scale / 24.;
        let (dx, dy) = if angle == 0. {
            (s, 0.)
        } else {
            let (sin, cos) = angle.sin_cos();
            (s * cos, s * sin)
        };
        // Keep the 24-unit viewbox centered on (x, cy) throughout the turn.
        let transform = Transform::from_row(
            dx,
            dy,
            -dy,
            dx,
            x * self.scale - 12. * (dx - dy),
            cy * self.scale - 12. * (dx + dy),
        );
        let paint = self.brush(self.tint(color));
        self.buf
            .fill_path(path, &paint, FillRule::EvenOdd, transform, None);
    }
    pub fn run(
        &mut self,
        face: usize,
        size: f32,
        txt: &str,
        x: f32,
        cy: f32,
        clip: f32,
        color: u32,
    ) {
        let color = self.tint(color);
        let s = self.scale;
        let px = (size * s).round() as u16;
        let base = (cy * s + px as f32 * 0.35).round() as i32;
        let mut left = x * s;
        let w = self.buf.width() as i32;
        let h = self.buf.height() as i32;
        let right = ((x + clip) * s).round() as i32;
        let data = self.buf.data_mut();
        let alpha = (color >> 24) as f32 * self.opacity / 255.;
        if self.fonts.cache.len() > 4096 {
            self.fonts.cache.clear();
        }
        for ch in txt.chars().map(glyph) {
            if left >= right as f32 {
                break;
            }
            let (m, bitmap) = self
                .fonts
                .cache
                .entry((face, ch, px))
                .or_insert_with(|| self.fonts.text[face].rasterize(ch, px as f32));
            let x0 = left.round() as i32 + m.xmin;
            let top = base - m.ymin - m.height as i32;
            for j in 0..m.height {
                let y = top + j as i32;
                if y < 0 || y >= h {
                    continue;
                }
                for i in 0..m.width {
                    let x = x0 + i as i32;
                    if x < 0 || x >= w || x >= right {
                        continue;
                    }
                    let a = (bitmap[j * m.width + i] as f32 * alpha) as u32;
                    if a == 0 {
                        continue;
                    }
                    let n = ((y * w + x) * 4) as usize;
                    for (k, c) in [color >> 16, color >> 8, color, 255]
                        .into_iter()
                        .enumerate()
                    {
                        data[n + k] =
                            (((c & 255) * a + data[n + k] as u32 * (255 - a) + 127) / 255) as u8;
                    }
                }
            }
            left += m.advance_width;
        }
    }
    pub fn art(&mut self, art: Option<&Art>, x: f32, y: f32, size: f32) {
        let Some(art) = art else {
            self.pill(x, y, size, size, FOG);
            for (i, len) in [0.24, 0.44, 0.31, 0.53, 0.22].iter().enumerate() {
                self.pill(
                    x + size * (0.245 + i as f32 * 0.11),
                    y + size * (1. - len) / 2.,
                    size * 0.065,
                    size * len,
                    WHITE,
                );
            }
            return;
        };
        self.picture(art, x, y, size, false);
    }
    pub fn picture(&mut self, art: &Art, x: f32, y: f32, size: f32, sticker: bool) {
        let img = &art.pixels;
        let key_black = sticker
            && [
                (0, 0),
                (0, img.height() - 1),
                (img.width() - 1, 0),
                (img.width() - 1, img.height() - 1),
            ]
            .into_iter()
            .all(|(x, y)| {
                let [r, g, b, a] = img.get_pixel(x, y).0;
                a == 255 && r.max(g).max(b) < 18
            });
        let s = self.scale;
        let n = (size * s).round() as i32;
        let r = if sticker { 0. } else { n as f32 * 0.27 };
        let w = self.buf.width() as i32;
        let h = self.buf.height() as i32;
        let data = self.buf.data_mut();
        for j in 0..n {
            for i in 0..n {
                let (xx, yy) = ((x * s).round() as i32 + i, (y * s).round() as i32 + j);
                if xx < 0 || yy < 0 || xx >= w || yy >= h {
                    continue;
                }
                let d = |v: i32| (r - v.min(n - 1 - v) as f32 - 0.5).max(0.);
                let edge = if sticker {
                    1.
                } else {
                    (r + 0.5 - (d(i) * d(i) + d(j) * d(j)).sqrt()).clamp(0., 1.)
                };
                let c = art.pixels.get_pixel(
                    i as u32 * art.pixels.width() / n as u32,
                    j as u32 * art.pixels.height() / n as u32,
                );
                let coverage = if key_black {
                    ((c[0].max(c[1]).max(c[2]) as f32 - 12.) / 34.).clamp(0., 1.)
                } else {
                    1.
                };
                let a = edge * self.opacity * coverage * c[3] as f32 / 255.;
                let idx = ((yy * w + xx) * 4) as usize;
                for (k, v) in [c[0], c[1], c[2], 255].iter().enumerate() {
                    data[idx + k] = (data[idx + k] as f32 * (1. - a) + *v as f32 * a) as u8;
                }
            }
        }
    }
    pub fn image(&mut self, img: &image::RgbaImage, x: f32, y: f32, size: f32) {
        let n = (size * self.scale).round() as u32;
        let (x0, y0) = (
            (x * self.scale).round() as i32,
            (y * self.scale).round() as i32,
        );
        let (w, h) = (self.buf.width() as i32, self.buf.height() as i32);
        let data = self.buf.data_mut();
        for j in 0..n {
            for i in 0..n {
                let (xx, yy) = (x0 + i as i32, y0 + j as i32);
                if !(0..w).contains(&xx) || !(0..h).contains(&yy) {
                    continue;
                }
                let [r, g, b, a] = img.get_pixel(i * img.width() / n, j * img.height() / n).0;
                let alpha = a as f32 / 255. * self.opacity;
                let idx = ((yy * w + xx) * 4) as usize;
                for (dst, src) in data[idx..idx + 4].iter_mut().zip([r, g, b, 255]) {
                    *dst = (*dst as f32 * (1. - alpha) + src as f32 * alpha) as u8;
                }
            }
        }
    }
}

fn glyph(ch: char) -> char {
    if ch.is_whitespace() {
        ' '
    } else {
        ch
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wheel_stickers_preserve_alpha_and_album_blacks() {
        let mut fonts = Fonts::new();
        let mut buf = Pixmap::new(40, 40).unwrap();
        let mut c = Canvas {
            buf: &mut buf,
            fonts: &mut fonts,
            scale: 1.,
            opacity: 1.,
            light: false,
        };
        let mut art = Art {
            pixels: image::RgbaImage::from_pixel(40, 40, image::Rgba([0, 0, 0, 255])),
            colors: crate::glass::DEFAULT,
        };
        art.pixels
            .put_pixel(20, 20, image::Rgba([254, 180, 22, 171]));
        c.picture(&art, 0., 0., 40., true);
        assert_eq!(c.buf.pixel(5, 20).unwrap().alpha(), 0);
        assert_eq!(c.buf.pixel(20, 20).unwrap().alpha(), 171);
        c.art(Some(&art), 0., 0., 40.);
        assert_eq!(c.buf.pixel(5, 20).unwrap().alpha(), 255);
        assert_eq!(
            c.width(1, 16., "Мою\u{a0}волну"),
            c.width(1, 16., "Мою волну")
        );
    }
    #[test]
    fn play_glyph_is_centered_at_multiple_dpi_scales() {
        let mut fonts = Fonts::new();
        for scale in [1., 1.25, 1.5, 2.] {
            let mut buf = Pixmap::new(100, 100).unwrap();
            let mut c = Canvas {
                buf: &mut buf,
                fonts: &mut fonts,
                scale,
                opacity: 1.,
                light: true,
            };
            c.icon("\u{e768}", 23., 22., 18., WHITE);
            let (mut x0, mut y0, mut x1, mut y1) = (100, 100, 0, 0);
            for (i, p) in buf.pixels().iter().enumerate() {
                if p.alpha() > 30 {
                    x0 = x0.min(i % 100);
                    x1 = x1.max(i % 100);
                    y0 = y0.min(i / 100);
                    y1 = y1.max(i / 100);
                }
            }
            assert!(x1 > x0 && y1 > y0);
            assert!(((x0 + x1 + 1) as f32 / 2. - 23. * scale).abs() <= 1.);
            assert!(((y0 + y1 + 1) as f32 / 2. - 22. * scale).abs() <= 1.);
        }
    }

    #[test]
    fn repeat_one_keeps_a_distinct_digit_through_a_centered_quarter_turn() {
        let mut fonts = Fonts::new();
        for size in [19., 20., 21.] {
            let mut buf = Pixmap::new(72, 24).unwrap();
            let mut c = Canvas {
                buf: &mut buf,
                fonts: &mut fonts,
                scale: 1.,
                opacity: 1.,
                light: false,
            };
            c.icon("repeat", 12., 12., size, WHITE);
            c.icon("repeat-one", 36., 12., size, WHITE);
            c.rotated_icon(
                "repeat-one",
                60.,
                12.,
                size,
                WHITE,
                std::f32::consts::FRAC_PI_2,
            );
            let alpha = |x, y| buf.pixel(x, y).unwrap().alpha();
            // Both shafts and bends stay opposite each other around the pivot.
            for (x, y) in [(11, 6), (12, 17), (4, 11), (19, 12)] {
                assert!(alpha(x, y) > 128);
                assert!(alpha(48 + 23 - y, x) > 128);
            }
            // The flag and stem of the 1, before and after clockwise rotation.
            for (x, y) in [(10, 10), (12, 10), (12, 11), (12, 12), (12, 13)] {
                assert_eq!(alpha(x, y), 0);
                assert!(alpha(24 + x, y) > 128, "digit at {size}px ({x},{y})");
                assert!(
                    alpha(48 + 23 - y, x) > 128,
                    "rotated digit at {size}px ({x},{y})"
                );
            }
            for y in [8, 15] {
                assert!(alpha(36, y) < 96 && alpha(48 + 23 - y, 12) < 96);
            }
        }
    }

    #[test]
    fn hearts_keep_their_cutout_and_light_ink_during_a_fade() {
        let mut fonts = Fonts::new();
        let mut buf = Pixmap::new(48, 24).unwrap();
        let mut c = Canvas {
            buf: &mut buf,
            fonts: &mut fonts,
            scale: 1.,
            opacity: 0.5,
            light: true,
        };
        c.icon("\u{eb51}", 12., 12., 18., WHITE);
        c.icon("\u{eb52}", 36., 12., 18., WHITE);
        assert_eq!(buf.pixel(12, 12).unwrap().alpha(), 0);
        let filled = buf.pixel(36, 12).unwrap();
        assert!((126..=128).contains(&filled.alpha()));
        assert!(filled.red() < 20);
        assert_eq!(buf.pixel(5, 10).unwrap(), filled);
    }
}
