use image::RgbaImage;
use std::{io::Read, time::Duration};
use tiny_skia::Pixmap;

pub type Palette = [[f32; 3]; 3];
pub const DEFAULT: Palette = [[52., 170., 191.], [103., 92., 191.], [236., 151., 98.]];

pub struct Art {
    pub pixels: RgbaImage,
    pub colors: Palette,
}

pub fn cover(uri: &str) -> Option<Art> {
    let url = yamusic_core::api::pic(uri, 200);
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(8))
        .build()
        .ok()?;
    let mut bytes = Vec::new();
    client
        .get(url)
        .send()
        .ok()?
        .error_for_status()
        .ok()?
        .take(2_000_000)
        .read_to_end(&mut bytes)
        .ok()?;
    let pixels = image::load_from_memory(&bytes)
        .ok()?
        .thumbnail(160, 160)
        .into_rgba8();
    Some(Art {
        colors: palette(&pixels),
        pixels,
    })
}

// Rank colour clusters by population, chroma and distance from earlier selections.
fn palette(img: &RgbaImage) -> Palette {
    let mut bins = [[0u32; 4]; 512];
    for &image::Rgba([r, g, b, a]) in img.pixels().step_by(3) {
        if a < 100 {
            continue;
        }
        let i = (r as usize / 32) * 64 + (g as usize / 32) * 8 + b as usize / 32;
        let bin = &mut bins[i];
        for (sum, v) in bin.iter_mut().zip([r, g, b, 1]) {
            *sum += v as u32;
        }
    }
    let mut colors = [[0f32; 3]; 3];
    for i in 0..3 {
        let mut best = -1.;
        for &[r, g, b, n] in &bins {
            if n == 0 {
                continue;
            }
            let c = [r, g, b].map(|s| s as f32 / n as f32);
            let hi = c[0].max(c[1]).max(c[2]);
            let lo = c[0].min(c[1]).min(c[2]);
            let distance = colors[..i]
                .iter()
                .map(|p| (p[0] - c[0]).powi(2) + (p[1] - c[1]).powi(2) + (p[2] - c[2]).powi(2))
                .fold(28000., f32::min);
            let score = (n as f32).sqrt() * (hi - lo + 24.) * (distance + 1.).sqrt() * (hi + 35.);
            if score > best {
                best = score;
                colors[i] = c;
            }
        }
    }
    colors
}

// The tap holds only the latest 32 samples, not a continuous stream. Detect
// changes in output energy relative to the song rather than guessing a BPM.
#[derive(Default)]
pub struct Pulse {
    average: f32,
    level: f32,
    impact: f32,
    hold: f32,
    stale: f32,
    texture: f32,
    cursor: [f32; 3], // Normalized position and attraction strength.
    following: bool,
    origin: [f32; 2],
    ripple: f32,
    demo: f32,
    pub effect: u32,
}
impl Pulse {
    pub fn spectrum(&mut self, samples: &[f32]) {
        // The size of adjacent changes relative to the signal separates smooth
        // and bright, noisy passages. Never difference across gaps between taps.
        let mut change = 0.;
        let mut signal = samples.len().max(1) as f32 * (0.004 + 0.4 * self.average);
        for pair in samples.windows(2) {
            change += (pair[1] - pair[0]).abs();
            signal += pair[0].abs() + pair[1].abs();
        }
        if change.is_finite() {
            let sharpness = (5. * change / signal).min(1.);
            self.texture += (sharpness - self.texture) * 0.16;
        }
    }
    fn hit(&self, x: f32, y: f32, w: f32, h: f32) -> bool {
        self.effect < 3 && (0.0..w).contains(&x) && (0.0..h).contains(&y)
    }
    pub fn pointer(&mut self, x: f32, y: f32, w: f32, h: f32, dt: f32) {
        let [cx, cy, strength] = self.cursor;
        let target = if self.hit(x, y, w, h) {
            if strength == 0. {
                self.cursor = [x / w, y / h, 0.];
            }
            [x / w, y / h, 1.]
        } else {
            [cx, cy, 0.]
        };
        let k = 1. - (-dt * 15.).exp();
        self.following = false;
        for (v, goal) in self.cursor.iter_mut().zip(target) {
            *v += (goal - *v) * k;
            if (goal - *v).abs() < 0.001 {
                *v = goal;
            } else {
                self.following = true;
            }
        }
    }
    pub fn press(&mut self, x: f32, y: f32, w: f32, h: f32) {
        if self.hit(x, y, w, h) {
            // Opening a page grows the island downward from its top centre.
            self.origin = [x - 0.5 * w, y];
            self.ripple = 1.;
        }
    }
    pub fn preview(&mut self) {
        if self.effect < 3 {
            self.demo = 1.;
        }
    }
    pub fn moving(&self) -> bool {
        self.effect < 3
            && (self.following || self.ripple > 0. || self.demo > 0. || self.power() > 0.002)
    }
    pub fn step(&mut self, dt: f32, fresh: Option<f32>, playing: bool) {
        self.ripple = (self.ripple - dt * 1.9).max(0.);
        self.demo = (self.demo - dt * 0.75).max(0.);
        self.impact *= (-dt * 5.6).exp();
        self.hold = (self.hold - dt).max(0.);
        self.stale += dt;
        if let Some(rms) = fresh.filter(|rms| playing && rms.is_finite()) {
            let ratio = rms / (self.average + 0.0015);
            let gain = (ratio * 0.52).min(1.);
            self.level += (gain - self.level)
                * (1. - (-self.stale * if gain > self.level { 28. } else { 7. }).exp());
            if self.hold == 0. && ratio > 1.55 && rms > 0.002 {
                self.impact = self.impact.max(((ratio - 1.45) * 0.67).min(1.));
                self.hold = 0.15;
            }
            self.average += (rms - self.average) * (1. - (-self.stale * 1.65).exp());
            self.stale = 0.;
        } else if !playing || self.stale > 0.10 {
            let decay = (-dt * 9.).exp();
            self.level *= decay;
            self.texture *= decay;
            self.average *= (-dt * 1.65).exp();
            self.stale = 0.10;
        }
    }
    fn power(&self) -> f32 {
        if self.effect >= 3 {
            return 0.;
        }
        let drive = (0.48 * self.level + 0.88 * self.impact) * (0.68 + 0.74 * self.texture);
        drive.max(0.8 * self.demo).min(1.)
    }
    pub fn speed(&self) -> f32 {
        match self.effect {
            0..=2 => 4.8 * self.power() + 1.5 * self.impact,
            3 => 1.,
            _ => 0.,
        }
    }
}

pub struct Glass {
    pub colors: Palette,
    pub fill: f32,
    pub phase: f32,
    pub pulse: Pulse,
}
impl Glass {
    pub fn draw(&self, buf: &mut Pixmap, scale: f32, light: [bool; 2]) {
        let (w, h) = (buf.width() as usize, buf.height() as usize);
        let (hw, hh) = (w as f32 * 0.5, h as f32 * 0.5);
        let rad = hh.min(30. * scale);
        let t = self.phase;
        let mode = self.pulse.effect;
        let fill = if mode == 4 { 0. } else { self.fill };
        let power = self.pulse.power();
        let energy = power * fill;
        let [cx, cy, strength] = self.pulse.cursor;
        let pull = if mode < 3 { 0.19 * strength } else { 0. };
        let spots = match mode {
            0 => [
                (0.18 + 0.08 * t.sin() + 0.13 * power, 0.42 + 0.23 * t.cos()),
                (
                    0.82 - 0.09 * (0.6 * t).sin() - 0.15 * power,
                    0.50 + 0.28 * (t * 0.84).sin(),
                ),
                (0.48 + 0.14 * (t * 0.82).cos(), 0.74 - 0.42 * power),
            ],
            1 => [0., 2.0944, 4.1888].map(|offset| {
                let angle = offset + t * 1.2;
                (
                    0.5 + (0.27 + power * 0.16) * angle.cos(),
                    0.5 + 0.36 * angle.sin(),
                )
            }),
            2 => [0., 1., 2.].map(|i| {
                (
                    0.17 + 0.33 * i,
                    0.5 + (0.13 + power * 0.26) * (t * 1.9 + i * 1.8).sin(),
                )
            }),
            _ => [
                (0.13 + 0.20 * (t * 0.57).sin(), 0.25 + 0.35 * t.cos()),
                (
                    0.78 + 0.23 * (t * 0.42).cos(),
                    0.65 + 0.36 * (t * 0.61).sin(),
                ),
                (
                    0.45 + 0.26 * (t * 0.36).sin(),
                    0.14 + 0.79 * (t * 0.54).cos(),
                ),
            ],
        }
        .map(|(x, y)| (x + pull * (cx - x), y + pull * (cy - y)));
        let rx = 1. / (0.001 + fill * (0.61 + power * 0.55));
        let ry = if mode == 2 {
            rx * 1.55
        } else {
            rx * (hh / hw).max(0.32)
        };
        let accent = [0, 1, 2]
            .map(|i| self.colors[0][i] + (self.colors[1][i] - self.colors[0][i]) * (0.36 * power));
        let depth = ((6. + 18. * energy) * scale).min(0.75 * hh);
        let lift = power * (2. * fill).min(1.) * (3.2 * scale).min(0.11 * hh);
        let ripple = if mode < 3 { self.pulse.ripple } else { 0. };
        let radius = (1. - ripple) * 104. * scale;
        let origin = hw + self.pulse.origin[0] * scale;
        for (y, row) in buf.data_mut().chunks_exact_mut(4 * w).enumerate() {
            let dy = y as f32 + 0.5 - hh;
            let qy = dy.abs() - hh + rad;
            let lower = lift > 0. && hh - dy < depth + lift;
            let press_y = y as f32 - self.pulse.origin[1] * scale;
            let near_press = ripple > 0. && press_y.abs() < radius + 14. * scale;
            let yy = spots.map(|(_, cy)| ((y as f32 / h as f32 - cy) * ry).powi(2));
            let wave_shift = if mode == 2 {
                0.095 * (dy / hh * 4. + t).sin()
            } else {
                0.
            };
            let blend = ((y as f32 / scale - 182.) / 24.).clamp(0., 1.);
            let tone = light[0] as u8 as f32 * (1. - blend) + light[1] as u8 as f32 * blend;
            let base = [
                12. + 227. * tone,
                16. + 225. * tone,
                22. + 221. * tone,
                0.,
                0.,
            ];
            // Interpolate colour, press strength and inward displacement over
            // eight-pixel spans. Only edge coverage needs per-pixel precision.
            let dye = |x: usize| {
                let mut c = base;
                if fill > 0. {
                    for i in 0..3 {
                        let v = (1.
                            - yy[i]
                            - ((x as f32 / w as f32 - spots[i].0 + wave_shift) * rx).powi(2))
                        .max(0.);
                        for (out, color) in c.iter_mut().zip(self.colors[i]) {
                            *out += (color - *out) * v * v * 0.94;
                        }
                    }
                    if near_press {
                        let d = ((x as f32 - origin).powi(2) + press_y * press_y).sqrt();
                        let ring = (1. - (d - radius).abs() / (14. * scale)).max(0.) * ripple;
                        c[3] = ring * (2. * fill).min(1.);
                        for (out, color) in c.iter_mut().zip(self.colors[2]) {
                            *out += (color - *out) * ring * 0.6;
                        }
                    }
                    if lower {
                        let u = x as f32 / w as f32;
                        let taper =
                            ((hw - (x as f32 - hw).abs() - rad) / (38. * scale)).clamp(0., 1.);
                        let crest = 0.5
                            + 0.32 * (12. * u + 1.3 * t).sin()
                            + 0.18 * (23. * u - 1.7 * t).sin();
                        c[4] = lift * taper * crest;
                    }
                }
                c
            };
            let mut end = dye(0);
            let mut start = 0;
            for block in row.chunks_mut(32) {
                let from = end;
                end = dye(start + 8);
                let step = [0, 1, 2, 3, 4].map(|i| (end[i] - from[i]) * 0.125);
                for (n, px) in block.chunks_exact_mut(4).enumerate() {
                    let dx = (start + n) as f32 + 0.5 - hw;
                    let qx = dx.abs() - hw + rad;
                    let value = |i: usize| from[i] + step[i] * n as f32;
                    let qy = qy + value(4);
                    let mut a = 0.17 + energy * 0.13 + value(3) * 0.06;
                    let mut reflection = 0.;
                    let mut tint = 0.;
                    if qx.max(qy) > rad - depth {
                        let d = rad
                            - if qx > 0. && qy > 0. {
                                (qx * qx + qy * qy).sqrt()
                            } else {
                                qx.max(qy)
                            };
                        if d <= -0.5 {
                            px.fill(0);
                            continue;
                        }
                        let edge = (1. - d.max(0.) / (scale * 6.)).max(0.).powi(3);
                        let aura = (1. - d.max(0.) / depth).powi(2) * energy;
                        let rim = (1. - (d - scale * 0.85).abs() / (scale * 1.1)).max(0.);
                        let shine = (0.45 - 0.29 * dy / hh - 0.22 * dx / hw).clamp(0.08, 1.);
                        tint = 0.4 * fill * rim + 0.55 * aura;
                        a = (d + 0.5).clamp(0., 1.) * (a + 0.05 * edge + 0.13 * rim + 0.05 * aura);
                        reflection = (rim * 0.38 + edge * 0.12) * shine;
                    }
                    for i in 0..3 {
                        let v = value(i) + (accent[i] - value(i)) * tint;
                        px[i] = ((v + (119. + 18. * tone - v) * reflection) * a) as u8;
                    }
                    px[3] = (255. * a) as u8;
                }
                start += 8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn color_coverage_not_opacity() {
        let mut g = Glass {
            colors: DEFAULT,
            fill: 0.,
            phase: 1.,
            pulse: Pulse::default(),
        };
        let mut p = Pixmap::new(280, 44).unwrap();
        g.draw(&mut p, 1., [false; 2]);
        let clear = p.clone();
        let mut changed = vec![];
        for f in [0.2, 0.8] {
            g.fill = f;
            g.draw(&mut p, 1., [false; 2]);
            changed.push(
                p.pixels()
                    .iter()
                    .zip(clear.pixels())
                    .filter(|(a, b)| {
                        assert_eq!(a.alpha(), b.alpha());
                        a != b
                    })
                    .count(),
            );
        }
        assert!(changed[0] > 0 && changed[1] > changed[0] * 2);
    }
    #[test]
    fn glass_transmits_scene_and_keeps_corners_clear() {
        for fill in [0., 1.] {
            let g = Glass {
                colors: DEFAULT,
                fill,
                phase: 0.,
                pulse: Pulse::default(),
            };
            let mut p = Pixmap::new(250, 40).unwrap();
            g.draw(&mut p, 1., [false; 2]);
            assert_eq!(p.pixel(0, 0).unwrap().alpha(), 0);
            for x in 20..230 {
                let px = p.pixel(x, 20).unwrap();
                assert!(px.alpha() > 0 && px.alpha() < 100);
                assert!(px.red().max(px.green()).max(px.blue()) <= px.alpha());
            }
        }
    }
    #[test]
    fn dark_edge_is_not_white_and_body_can_contrast_independently() {
        let g = Glass {
            colors: DEFAULT,
            fill: 0.,
            phase: 0.,
            pulse: Pulse::default(),
        };
        let mut p = Pixmap::new(440, 490).unwrap();
        g.draw(&mut p, 1., [false, true]);
        for y in 0..8 {
            assert!(p.pixel(100, y).unwrap().red() < 25);
        }
        assert!(p.pixel(100, 300).unwrap().red() > 35);
    }
    #[test]
    fn distinct_cover_colors() {
        let img = RgbaImage::from_fn(30, 30, |x, _| {
            image::Rgba(if x < 20 {
                [239, 26, 38, 255]
            } else {
                [15, 208, 33, 255]
            })
        });
        assert_eq!(palette(&img)[..2], [[239., 26., 38.], [15., 208., 33.]]);
    }
    #[test]
    fn equal_level_rough_audio_moves_faster_than_smooth_audio() {
        let mut smooth = Pulse::default();
        let mut rough = Pulse::default();
        let alternating =
            std::array::from_fn::<_, 32, _>(|i| if i % 2 == 0 { 0.04 } else { -0.04 });
        for _ in 0..90 {
            smooth.spectrum(&[0.04; 32]);
            rough.spectrum(&alternating);
            smooth.step(0.016, Some(0.04), true);
            rough.step(0.016, Some(0.04), true);
        }
        assert!(rough.speed() > 1.5 * smooth.speed());
        rough.spectrum(&[f32::NAN; 32]);
        rough.step(0.016, Some(f32::NAN), true);
        assert!(rough.speed().is_finite());
    }
    #[test]
    fn silent_preview_moves_the_lower_silhouette_and_settles() {
        let mut g = Glass {
            colors: [[255., 0., 0.]; 3],
            fill: 1.,
            phase: 0.,
            pulse: Pulse::default(),
        };
        let mut p = Pixmap::new(500, 80).unwrap();
        g.pulse.preview();
        assert!(g.pulse.moving() && g.pulse.speed() > 0.);
        g.draw(&mut p, 2., [false; 2]);
        assert!((60..440).any(|x| p.pixel(x, 79).unwrap().alpha() == 0));
        assert!((60..440).any(|x| p.pixel(x, 79).unwrap().alpha() > 0));
        for px in p.pixels() {
            assert!(px.red().max(px.green()).max(px.blue()) <= px.alpha());
        }
        g.pulse.step(1.5, None, false);
        assert!(!g.pulse.moving());
        g.draw(&mut p, 2., [false; 2]);
        assert!((60..440).all(|x| p.pixel(x, 79).unwrap().alpha() > 0));
    }
    #[test]
    fn press_is_local_and_cursor_releases_offscreen() {
        let mut g = Glass {
            colors: DEFAULT,
            fill: 0.7,
            phase: 0.,
            pulse: Pulse::default(),
        };
        let mut p = Pixmap::new(440, 194).unwrap();
        g.draw(&mut p, 1., [true; 2]);
        let still = p.clone();
        g.pulse.press(80., 64., 440., 194.);
        g.pulse.step(0.1, None, false);
        g.draw(&mut p, 1., [true; 2]);
        assert_ne!(p.pixel(96, 64), still.pixel(96, 64));
        assert_eq!(p.pixel(320, 64), still.pixel(320, 64));
        g.pulse.step(0.6, None, false);
        g.pulse.pointer(24., 44., 440., 194., 0.04);
        assert!(g.pulse.moving());
        g.draw(&mut p, 1., [true; 2]);
        assert_ne!(p.data(), still.data());
        g.pulse.pointer(-1., -1., 440., 194., 0.6);
        assert!(!g.pulse.moving());
        g.draw(&mut p, 1., [true; 2]);
        assert_eq!(p.data(), still.data());
    }
    #[test]
    fn a_drop_moves_each_reactive_background_and_stale_audio_decays() {
        let mut g = Glass {
            colors: DEFAULT,
            fill: 0.65,
            phase: 0.8,
            pulse: Pulse::default(),
        };
        for mode in 0..5 {
            g.pulse = Pulse {
                effect: mode,
                ..Default::default()
            };
            for _ in 0..180 {
                g.pulse.step(0.016, Some(0.01), true);
            }
            let mut p = Pixmap::new(250, 40).unwrap();
            g.draw(&mut p, 1., [false; 2]);
            let quiet = p.clone();
            let speed = g.pulse.speed();
            g.pulse.step(0.016, Some(0.3), true);
            g.draw(&mut p, 1., [false; 2]);
            assert_eq!(quiet.data() != p.data(), mode < 3);
            assert_eq!(g.pulse.speed() > speed, mode < 3);
            for _ in 0..75 {
                g.pulse.step(0.016, None, true);
            }
            assert!(g.pulse.level < 0.01 && g.pulse.impact < 0.01);
            g.pulse.step(0.016, Some(0.4), true);
            for _ in 0..90 {
                g.pulse.step(0.016, None, false);
            }
            assert!(g.pulse.level < 0.01 && g.pulse.impact < 0.01);
        }
    }
}
