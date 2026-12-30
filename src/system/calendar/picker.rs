use crate::paint::*;
use tiny_skia::{Color, GradientStop, LinearGradient, Paint, Point, SpreadMode, Transform};

const SPECTRUM: [u32; 7] = [
    0xffff0040, 0xffffb000, 0xff70ec65, 0xff36e3df, 0xff467dff, 0xffcb58ff, 0xffff0040,
];
const HUES: [u32; 7] = [
    0xffff0000, 0xffffff00, 0xff00ff00, 0xff00ffff, 0xff0000ff, 0xffff00ff, 0xffff0000,
];
const X: f32 = 32.;
const W: f32 = 376.;
const Y: f32 = 268.;
const H: f32 = 98.;
const BAR: f32 = 398.;

pub(super) struct Picker {
    hue: f32,
    sat: f32,
    value: f32,
    pub hex: String,
    pub selection: (usize, usize),
}

fn rgb(hue: f32, sat: f32, value: f32) -> u32 {
    let channel = |n: f32| {
        let k = (n + hue * 6.) % 6.;
        (255. * value * (1. - sat * k.min(4. - k).clamp(0., 1.))).round() as u32
    };
    0xff000000 | channel(5.) << 16 | channel(3.) << 8 | channel(1.)
}

impl Picker {
    pub fn new(color: u32) -> Self {
        let [_, r, g, b] = color.to_be_bytes().map(|v| v as f32);
        let max = r.max(g).max(b);
        let delta = max - r.min(g).min(b);
        let sector = if delta == 0. {
            0.
        } else if max == r {
            ((g - b) / delta).rem_euclid(6.)
        } else if max == g {
            2. + (b - r) / delta
        } else {
            4. + (r - g) / delta
        };
        Self {
            hue: sector / 6.,
            sat: if max == 0. { 0. } else { delta / max },
            value: max / 255.,
            hex: format!("{:06X}", color & 0xffffff),
            selection: (0, 6),
        }
    }

    pub fn color(&self) -> u32 {
        rgb(self.hue, self.sat, self.value)
    }

    pub fn valid(&self) -> bool {
        let digits = self.hex.strip_prefix('#').unwrap_or(&self.hex);
        digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_hexdigit())
    }

    pub fn input(&mut self, hex: String) {
        self.hex = hex;
        if self.valid() {
            let digits = self.hex.strip_prefix('#').unwrap_or(&self.hex);
            let color = u32::from_str_radix(digits, 16).unwrap();
            let next = Self::new(color);
            self.hue = next.hue;
            self.sat = next.sat;
            self.value = next.value;
        }
    }

    pub fn drag(&mut self, hue: bool, x: f32, y: f32) {
        let f = ((x - X) / W).clamp(0., 1.);
        if hue {
            self.hue = f;
        } else {
            self.sat = f;
            self.value = 1. - ((y - Y) / H).clamp(0., 1.);
        }
        self.hex = format!("{:06X}", self.color() & 0xffffff);
        self.selection = (0, 6);
    }

    pub fn paint(&self, c: &mut Canvas, dy: f32, focused: bool, caret: bool) {
        c.pill(291., 207. + dy, 129., 38., FOG);
        if !self.valid() {
            c.pill(291., 207. + dy, 129., 38., 0x55ff5544);
        }
        let text = self.hex.strip_prefix('#').unwrap_or(&self.hex);
        if focused {
            let pos = |n: usize| {
                let count = n.saturating_sub((text.len() != self.hex.len()) as usize);
                324. + text
                    .chars()
                    .take(count)
                    .map(|ch| c.advance(1, 15., ch))
                    .sum::<f32>()
                    .min(84.)
            };
            let (lo, hi) = self.selection;
            let (a, b) = (pos(lo), pos(hi));
            if lo != hi {
                c.pill(a - 2., 215. + dy, b - a + 4., 22., HOT);
            } else if caret {
                c.pill(a, 217. + dy, 1.5, 18., WHITE);
            }
        }
        c.text(1, 15., "#", 305., 226. + dy, 17., SOFT);
        c.text(1, 15., text, 324., 226. + dy, 88., WHITE);
        let top = Y - 10. + dy;
        let pure = rgb(self.hue, 1., 1.);
        let horizontal = gradient(c, (X, 0.), (X + W, 0.), &[0xffffffff, pure]);
        c.rounded(20., top, 400., H + 20., 15., &horizontal);
        let shade = gradient(c, (0., Y + dy), (0., Y + H + dy), &[0, 0xff000000]);
        c.rounded(20., top, 400., H + 20., 15., &shade);
        let rainbow = gradient(c, (X, 0.), (X + W, 0.), &HUES);
        c.rounded(20., BAR - 9. + dy, 400., 18., 9., &rainbow);
        for (x, y, color) in [
            (X + W * self.sat, Y + H * (1. - self.value), self.color()),
            (X + W * self.hue, BAR, pure),
        ] {
            c.swatch(x - 11., y - 11. + dy, 22., 22., 0x80000000);
            c.swatch(x - 10., y - 10. + dy, 20., 20., 0xffffffff);
            c.swatch(x - 7., y - 7. + dy, 14., 14., color);
        }
    }
}

pub(super) fn button(c: &mut Canvas, x: f32, y: f32, r: f32) {
    let paint = gradient(c, (x - r, y - r * 0.4), (x + r, y + r * 0.4), &SPECTRUM);
    c.rounded(x - r, y - r, r * 2., r * 2., r, &paint);
    c.icon("\u{e710}", x, y, 15., 0xff172332);
}

fn gradient(c: &Canvas, from: (f32, f32), to: (f32, f32), colors: &[u32]) -> Paint<'static> {
    let point = |(x, y)| Point::from_xy(x * c.scale, y * c.scale);
    let stops = colors
        .iter()
        .enumerate()
        .map(|(i, col)| {
            let [a, r, g, b] = col.to_be_bytes();
            GradientStop::new(
                i as f32 / (colors.len() - 1) as f32,
                Color::from_rgba8(r, g, b, (a as f32 * c.opacity) as u8),
            )
        })
        .collect();
    Paint {
        shader: LinearGradient::new(
            point(from),
            point(to),
            stops,
            SpreadMode::Pad,
            Transform::identity(),
        )
        .unwrap(),
        ..Paint::default()
    }
}
