use crate::{
    lyrics::Line,
    paint::{Canvas, HOT, WHITE},
};
use std::{ops::Range, time::Instant};

const WIDTH: f32 = 382.;
const SIZE: f32 = 21.;
const TOP: f32 = 225.;
const MID: f32 = 342.;
const BOTTOM: f32 = 459.;
const STEP: f32 = 39.;
const FADE: f32 = 10.;
// Leave the strip under the tabs clear even while a wrapped row is scrolling out.
const TOP_FADE: f32 = 5.;
const COUNT: f32 = 3.;
// With starts alone, leave five seconds for a sung phrase before inferring a rest.
const UNMARKED_GAP: f32 = 5. + COUNT;

#[derive(Default)]
struct Cue {
    on: Option<usize>,
    next: usize,
    remaining: Option<f32>,
}

fn cue(lines: &[Line], sec: f32) -> Cue {
    let next = lines.partition_point(|l| l.start().is_some_and(|t| t <= sec));
    let previous = next.checked_sub(1);
    let upcoming = lines.get(next).and_then(Line::start);
    let between = upcoming.and_then(|start| {
        if let Some(i) = previous {
            let line = &lines[i];
            let last = line.marks.last().map(|m| m.0).or(line.at)?;
            let earliest = line.end.map_or(last + UNMARKED_GAP, |end| end + COUNT);
            if start < earliest {
                return None;
            }
        }
        (sec >= 0. && start - sec <= COUNT).then_some(start - sec)
    });
    let on = previous.filter(|&i| between.is_none() && lines[i].end.is_none_or(|t| sec < t));
    let within = on.and_then(|i| {
        let marks = &lines[i].marks;
        let word = marks.partition_point(|m| m.0 <= sec);
        let &(start, byte) = marks.get(word)?;
        if marks.get(word + 1).is_some_and(|m| m.1 == byte) {
            return None; // This stamp ends a sustained word, it doesn't start the next one.
        }
        let &(last, from) = marks.get(word.checked_sub(1)?)?;
        // A repeated byte offset is a known rest, not an extra sung word.
        let gap = if byte == from { COUNT } else { UNMARKED_GAP };
        (start - last >= gap && start - sec <= COUNT && upcoming.is_none_or(|t| start < t))
            .then_some(start - sec)
    });
    Cue {
        on,
        next,
        remaining: between.or(within),
    }
}

fn line_end(lines: &[Line], i: usize) -> Option<f32> {
    lines[i].end.or_else(|| lines.get(i + 1)?.start())
}

fn digit(left: f32) -> &'static str {
    if left > 2. {
        "3"
    } else if left > 1. {
        "2"
    } else {
        "1"
    }
}

fn count_in(c: &mut Canvas, left: f32) {
    // Both the beat and the draining ticks follow the player, never the UI clock.
    let fade = (left / 0.15).min(1.) * (0.6 + (COUNT - left) * 3.).min(1.);
    let alpha = c.opacity * fade;
    let phase = left.fract();
    let beat = (phase.min(1. - phase) / 0.16).min(1.);
    c.opacity = alpha * (0.65 + 0.35 * beat * beat * (3. - 2. * beat));
    c.center(1, 17., digit(left), 207., 197., 26., WHITE);
    c.opacity = alpha;
    for i in 0..3 {
        let x = 14. + i as f32 * 14.;
        let width = 10. * (left - i as f32).clamp(0., 1.);
        c.pill(220. + x, 196., 10., 2.5, HOT);
        c.pill(220. - x - 10., 196., 10., 2.5, HOT);
        c.pill(220. + x, 196., width, 2.5, WHITE);
        c.pill(220. - x - width, 196., width, 2.5, WHITE);
    }
}

struct Row {
    line: usize,
    bytes: Range<usize>,
    y: f32,
    offset: f32,
    width: f32,
}

#[derive(Default)]
struct LineLayout {
    rows: Range<usize>,
    // Advances along the whole line, so a marked span wraps without lighting both rows at once.
    marks: Vec<f32>,
    width: f32,
    bright: f32,
    focus: f32,
}

impl LineLayout {
    fn highlight(&self, line: &Line, end: Option<f32>, sec: f32) -> f32 {
        if self.marks.is_empty() {
            return self.width;
        }
        let next = line.marks.partition_point(|&(at, _)| at <= sec);
        if next == 0 {
            return 0.;
        }
        let start = line.marks[next - 1].0;
        let from = self.marks[next - 1];
        let to = self.marks.get(next).copied().unwrap_or(self.width);
        let until = line.marks.get(next).map(|m| m.0).or(end);
        match until {
            Some(t) if t > start => from + (to - from) * ((sec - start) / (t - start)).min(1.),
            _ => to,
        }
    }
}
#[derive(Default)]
pub struct Captions {
    rows: Vec<Row>,
    scale: f32,
    layout: Vec<LineLayout>,
    cue: Cue,
    fading: Vec<usize>,
    y: f32,
    velocity: f32,
    moving: bool,
    manual: Option<(f32, Instant)>,
    position: f32,
}

// Keep offsets in the original UTF-8 string: timing markers can split a word across rows.
fn wrap(text: &str, mut advance: impl FnMut(char) -> f32) -> Vec<Range<usize>> {
    let mut ranges = vec![];
    let mut start = 0;
    while start < text.len() {
        let mut width = 0.;
        let mut end = text.len();
        let mut whitespace = None;
        for (off, ch) in text[start..].char_indices() {
            width += advance(ch);
            if width > WIDTH && off > 0 {
                end = whitespace.unwrap_or(start + off);
                break;
            }
            if ch.is_whitespace() {
                whitespace = Some(start + off + ch.len_utf8());
            }
        }
        ranges.push(start..end);
        start = end;
    }
    ranges
}
impl Captions {
    fn layout(&mut self, lines: &[Line], mut advance: impl FnMut(char) -> f32) {
        self.rows.clear();
        self.layout.clear();
        self.fading.clear();
        self.cue = cue(lines, self.position);
        let mut y = 0.;
        for (i, line) in lines.iter().enumerate() {
            let first = self.rows.len();
            let mut width = 0.;
            let mut marks = Vec::with_capacity(line.marks.len());
            for bytes in wrap(&line.text, &mut advance) {
                let offset = width;
                let text = line.text[bytes.clone()].trim_end();
                for (j, ch) in text.char_indices() {
                    while line
                        .marks
                        .get(marks.len())
                        .is_some_and(|m| m.1 <= bytes.start + j)
                    {
                        marks.push(width);
                    }
                    width += advance(ch);
                }
                self.rows.push(Row {
                    line: i,
                    bytes: bytes.start..bytes.start + text.len(),
                    y,
                    offset,
                    width: width - offset,
                });
                y += 27.;
            }
            y += STEP - 27.;
            let mut data = LineLayout {
                rows: first..self.rows.len(),
                marks,
                width,
                ..Default::default()
            };
            if self.cue.on == Some(i) {
                data.focus = 1.;
                data.bright = data.highlight(line, line_end(lines, i), self.position);
            }
            self.layout.push(data);
        }
        self.velocity = 0.;
        self.y = self.target(lines);
    }

    fn limit(&self) -> f32 {
        self.rows
            .last()
            .map_or(0., |r| (r.y - (BOTTOM - TOP)).max(0.))
    }

    fn target(&self, lines: &[Line]) -> f32 {
        if let Some((y, _)) = self.manual {
            return y.min(self.limit());
        }
        // In a rest, bring the upcoming words into view without lighting them early.
        let i = self.cue.on.unwrap_or(self.cue.next);
        let Some(data) = self.layout.get(i) else {
            return self.limit();
        };
        let rows = &self.rows[data.rows.clone()];
        let (Some(first), Some(last)) = (rows.first(), rows.last()) else {
            return 0.;
        };
        let center = if self.cue.on.is_none() {
            first.y
        } else if !data.marks.is_empty() {
            let next = rows.partition_point(|r| r.offset <= data.bright);
            rows[next.saturating_sub(1)].y
        } else if last.y - first.y <= BOTTOM - TOP {
            (first.y + last.y) * 0.5
        } else {
            // Pan oversized unmarked lines only between real line timestamps.
            let start = lines[i].start().unwrap_or_default();
            let progress = line_end(lines, i)
                .filter(|&t| t > start)
                .map_or(0., |end| (self.position - start) / (end - start));
            first.y + progress * (last.y - first.y)
        };
        (center - (MID - TOP)).clamp(0., self.limit())
    }

    pub fn moving(&self) -> bool {
        self.moving
    }

    pub fn tick(&mut self, lines: &[Line], sec: f32, dt: f32) {
        // The player already interpolates the clock; smooth the visuals, not the timestamps.
        self.position = sec;
        if self.layout.len() != lines.len() {
            return;
        }
        if lines.first().is_some_and(|l| l.at.is_some())
            && self
                .manual
                .is_some_and(|(_, at)| at.elapsed().as_secs_f32() > 4.)
        {
            self.manual = None;
        }
        let current = cue(lines, sec);
        let on = current.on;
        if self.cue.on != on {
            if let Some(i) = self.cue.on {
                self.fading.push(i);
            }
        }
        let counting = current.remaining != self.cue.remaining;
        self.cue = current;
        // Freeze outgoing word fills during backward seeks. Only live fades need a tick.
        let step = dt / 0.26;
        self.fading.retain(|&i| {
            if Some(i) == on {
                return false;
            }
            let value = &mut self.layout[i].focus;
            *value = (*value - step).max(0.);
            *value > 0.
        });
        self.moving = counting || !self.fading.is_empty();
        if let Some(i) = on {
            let data = &mut self.layout[i];
            data.focus = (data.focus + step).min(1.);
            let bright = data.highlight(&lines[i], line_end(lines, i), sec);
            self.moving |= data.focus < 1. || data.bright != bright;
            data.bright = bright;
        }

        // Exact critically damped spring: preserve velocity on another click or wheel notch.
        let target = self.target(lines);
        let distance = self.y - target;
        if distance.abs() < 0.03 && self.velocity.abs() < 0.5 {
            self.y = target;
            self.velocity = 0.;
        } else {
            let decay = (-18. * dt).exp();
            let shift = (self.velocity + 18. * distance) * dt;
            self.y = (target + (distance + shift) * decay).clamp(0., self.limit());
            self.velocity = (self.velocity - 18. * shift) * decay;
            self.moving = true;
        }
    }

    pub fn scroll(&mut self, d: i32) {
        let limit = self.limit();
        if limit == 0. || d == 0 {
            return;
        }
        let y = self.manual.map_or(self.y, |(y, _)| y);
        let target = (y - d as f32 * STEP).clamp(0., limit);
        self.manual = Some((target, Instant::now()));
        self.moving |= target != self.y;
    }

    pub fn seek(&mut self, lines: &[Line], y: f32) -> Option<f32> {
        let at = self.y + y - TOP;
        let index = self.rows.partition_point(|r| r.y < at - 13.5);
        let row = self.rows.get(index)?;
        let center = TOP + row.y - self.y;
        if (at - row.y).abs() > 13.5 || !(TOP - TOP_FADE..BOTTOM + FADE).contains(&center) {
            return None;
        }
        let sec = lines.get(row.line)?.start()?;
        self.manual = None;
        Some(sec)
    }

    pub fn paint(&mut self, c: &mut Canvas, lines: &[Line], mouse: (f32, f32)) {
        if self.scale != c.scale || self.layout.len() != lines.len() {
            self.scale = c.scale;
            self.layout(lines, |ch| c.advance(1, SIZE, ch));
        }
        let opacity = c.opacity;
        if let Some(left) = self.cue.remaining {
            count_in(c, left);
        }
        let start = self.rows.partition_point(|r| r.y <= self.y - TOP_FADE);
        for row in &self.rows[start..] {
            let y = TOP + row.y - self.y;
            if y >= BOTTOM + FADE {
                break;
            }
            let data = &self.layout[row.line];
            let line = &lines[row.line];
            let text = &line.text[row.bytes.clone()];
            let fade = (1. + ((y - TOP) / TOP_FADE).min((BOTTOM - y) / FADE)).min(1.);
            // Canvas rounds font sizes to whole pixels. Animate alpha instead of jumping sizes.
            let f = data.focus * data.focus * (3. - 2. * data.focus);
            let hover = if (0.0..440.).contains(&mouse.0) {
                (1. - (mouse.1 - y).abs() / 14.).max(0.)
            } else {
                0.
            };
            let base = if line.at.is_none() {
                0.84
            } else {
                0.49 + (0.35 * hover).max(0.15 * f)
            };
            let x = (440. - row.width) * 0.5;
            let bright = data.bright - row.offset;
            let full = bright >= row.width;
            c.opacity = opacity * fade * if full { base + (1. - base) * f } else { base };
            c.run(1, SIZE, text, x, y, row.width + 1., WHITE);
            if !full && bright > 0. && f > 0. {
                c.opacity = opacity * fade * f;
                c.run(1, SIZE, text, x, y, bright, WHITE);
            }
        }
        c.opacity = opacity;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn long_cyrillic_lines_keep_all_text_and_byte_boundaries() {
        let text = "Широкая строка без потери слов и оченьдлинноесловобезпробелов";
        let parts = wrap(text, |_| 42.);
        assert!(parts.iter().all(|r| text[r.clone()].chars().count() <= 9));
        assert_eq!(
            parts.into_iter().map(|r| &text[r]).collect::<String>(),
            text
        );
    }
    fn timed() -> Vec<Line> {
        (1..=12)
            .map(|t| Line {
                at: Some(t as f32),
                end: None,
                text: "текст".into(),
                marks: vec![],
            })
            .collect()
    }
    #[test]
    fn countdown_is_visible_under_tabs_then_clears_on_entry() {
        let mut lines = timed();
        lines.truncate(1);
        lines[0].at = Some(5.);
        let mut fonts = crate::paint::Fonts::new();
        for scale in [0.8, 1.5] {
            let mut captions = Captions::default();
            let mut bars = vec![];
            for position in [2.25, 3.25, 4.25, 5.0] {
                let mut buf =
                    tiny_skia::Pixmap::new((440. * scale) as u32, (490. * scale) as u32).unwrap();
                captions.tick(&lines, position, 0.016);
                let mut c = Canvas {
                    buf: &mut buf,
                    scale,
                    fonts: &mut fonts,
                    opacity: 1.,
                    light: false,
                };
                captions.paint(&mut c, &lines, (-1., -1.));
                let active = |a: f32, b: f32| {
                    ((a * scale) as u32..(b * scale) as u32)
                        .filter(|&x| {
                            ((189. * scale) as u32..(206. * scale) as u32)
                                .any(|y| buf.pixel(x, y).unwrap().alpha() > 110)
                        })
                        .count()
                };
                assert_eq!(active(210., 230.) > 0, position < 5.);
                bars.push(active(233., 280.));
            }
            assert!(bars.windows(2).all(|p| p[0] > p[1]) && bars[3] == 0);
        }
    }
    #[test]
    fn countdown_follows_first_word_through_pause_and_seeks() {
        let mut lines = timed();
        lines.truncate(1);
        lines[0].at = Some(0.);
        lines[0].marks = vec![(6.5, 0), (7., 6)];
        let mut c = Captions::default();
        c.layout(&lines, |_| 120.);
        for (sec, expected) in [
            (3.49, None),
            (3.5, Some("3")),
            (4.5, Some("2")),
            (4.5, Some("2")),
            (5.5, Some("1")),
            (6.49, Some("1")),
            (6.5, None),
            (3.8, Some("3")),
            (2., None),
        ] {
            c.tick(&lines, sec, 0.02);
            assert_eq!(c.cue.remaining.map(digit), expected);
            assert_eq!(c.cue.on, (sec >= 6.5).then_some(0));
        }
        c.tick(&lines, 4.5, 0.5);
        c.tick(&lines, 4.5, 0.5);
        assert_eq!(c.cue.remaining, Some(2.));
        assert!(!c.moving());
        assert_eq!(c.seek(&lines, TOP + 27.), Some(6.5));
    }

    #[test]
    fn short_intro_uses_only_available_seconds_and_plain_text_stays_quiet() {
        let mut lines = timed();
        lines.truncate(1);
        lines[0].at = Some(1.4);
        assert_eq!(cue(&lines, 0.).remaining.map(digit), Some("2"));
        assert_eq!(cue(&lines, 0.9).remaining.map(digit), Some("1"));
        assert_eq!(cue(&lines, 1.4).remaining, None);
        lines[0].at = None;
        assert_eq!(cue(&lines, 0.).remaining, None);
    }

    #[test]
    fn interlude_respects_last_word_and_explicit_release() {
        let mut lines = timed();
        lines.truncate(2);
        lines[1].at = Some(6.);
        assert_eq!(cue(&lines, 4.).remaining, None);
        lines[1].at = Some(12.);
        assert_eq!(cue(&lines, 10.).remaining, Some(2.));
        lines[0].marks = vec![(1., 0), (8., 4)];
        assert_eq!(cue(&lines, 10.).remaining, None);
        lines[0].end = Some(9.1);
        assert_eq!(cue(&lines, 10.).remaining, None);
        lines[0].end = Some(9.);
        let mut c = Captions::default();
        c.layout(&lines, |_| 10.);
        c.tick(&lines, 8.5, 0.3);
        assert!((c.layout[0].bright - 35.).abs() < 0.001);
        c.tick(&lines, 9., 0.3);
        assert_eq!(c.cue.remaining, Some(3.));
        assert_eq!(c.cue.on, None);
        assert_eq!(c.layout[0].focus, 0.);
        c.tick(&lines, 12., 0.3);
        assert_eq!(c.cue.on, Some(1));
        assert_eq!(c.cue.remaining, None);
    }

    #[test]
    fn count_in_previews_wrapped_row_without_stealing_manual_scroll() {
        let mut lines = timed();
        for line in &mut lines[6..] {
            line.at = line.at.map(|at| at + 10.);
        }
        let mut c = Captions {
            position: 15.,
            ..Default::default()
        };
        c.layout(&lines, |_| 120.);
        assert_eq!(c.cue.remaining, Some(2.));
        assert_eq!(c.seek(&lines, MID), Some(17.));
        c.scroll(99);
        c.tick(&lines, 15.5, 0.02);
        assert_eq!(c.target(&lines), 0.);
        assert_eq!(c.cue.remaining, Some(1.5));
    }

    #[test]
    fn word_release_holds_the_highlight_until_the_wrapped_word_starts() {
        let mut lines = timed();
        lines.truncate(1);
        lines[0].marks = vec![(1., 0), (2., 6), (6., 6)];
        let mut c = Captions::default();
        c.layout(&lines, |_| 120.);
        c.tick(&lines, 2.5, 0.3);
        assert_eq!(c.cue.remaining, None);
        c.tick(&lines, 4., 0.3);
        assert_eq!(c.cue.remaining, Some(2.));
        assert_eq!(c.layout[0].bright, c.rows[1].offset);
        c.tick(&lines, 6., 0.3);
        assert_eq!(c.cue.remaining, None);
        assert!(c.layout[0].bright > c.rows[1].offset);

        lines[0].marks = vec![(1., 0), (12., 6), (13., 6)];
        assert_eq!(cue(&lines, 10.).remaining, None);
        assert_eq!(cue(&lines, 12.5).remaining, None);
    }

    #[test]
    fn playback_advances_smoothly_at_exact_timestamp() {
        let lines = timed();
        let mut c = Captions {
            position: 2.96,
            ..Default::default()
        };
        c.layout(&lines, |_| 10.);
        c.tick(&lines, 3., 0.016);
        assert!(c.layout[1].focus > 0.5 && c.layout[2].focus > 0. && c.layout[2].focus < 0.5);
        assert!(c.moving());
        assert_eq!(c.y, 0.);
    }

    #[test]
    fn focus_crossfades_after_click_instead_of_jumping() {
        let lines = timed();
        let mut c = Captions {
            position: 1.,
            ..Default::default()
        };
        c.layout(&lines, |_| 10.);
        assert_eq!(c.seek(&lines, TOP), Some(1.));
        let sec = c.seek(&lines, BOTTOM).unwrap();
        assert_eq!(sec, 7.);
        c.tick(&lines, sec, 0.02);
        assert!(c.layout[0].focus > c.layout[6].focus && c.layout[6].focus > 0.);
        assert!(c.y > 0. && c.y < c.target(&lines));
        for _ in 0..40 {
            c.tick(&lines, sec, 0.02);
        }
        assert!(c.layout[6].focus > 0.99 && c.layout[0].focus < 0.01);
        assert_eq!(c.seek(&lines, MID), Some(sec));
        assert!(!c.moving());
    }

    #[test]
    fn wheel_moves_from_both_edges_without_empty_padding() {
        let lines = timed();
        let mut c = Captions::default();
        c.layout(&lines, |_| 10.);
        c.scroll(-1);
        c.tick(&lines, 0., 0.016);
        assert!(c.y > 0. && c.y < STEP);
        c.scroll(-99);
        for _ in 0..60 {
            c.tick(&lines, 0., 0.016);
        }
        assert_eq!(c.seek(&lines, BOTTOM), Some(12.));
        c.tick(&lines, 12., 0.016);
        assert_eq!(c.y, c.limit());
        c.scroll(1);
        c.tick(&lines, 12., 0.016);
        assert!(c.y < c.limit());
    }

    #[test]
    fn only_real_marks_sweep_across_wrapped_rows() {
        let mut lines = timed();
        lines[0].marks = vec![(1., 0), (1.8, 8)];
        let mut c = Captions::default();
        c.layout(&lines, |_| 120.);
        c.tick(&lines, 1.4, 0.016);
        assert!((c.layout[0].bright - 240.).abs() < 0.01);
        assert!(c.layout[0].bright < c.rows[1].offset);
        c.tick(&lines, 1.7, 0.016);
        assert!(c.layout[0].bright > c.rows[1].offset);
        c.tick(&lines, 2., 0.016);
        assert_eq!(c.layout[1].bright, c.layout[1].width);
    }
}
