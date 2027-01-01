use super::{bar, clock, ease, Action, Backend, Canvas, Line, FOG, INK, SOFT, SUB, WHITE};
use crate::player::write_atomic;
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq)]
enum View {
    Meter,
    Progress,
    Transport,
}

const VIEWS: [(View, &str, &str); 3] = [
    (View::Meter, "meter", "Трек"),
    (View::Progress, "progress", "Прогресс"),
    (View::Transport, "transport", "Кнопки"),
];
const TIMERS: [(u64, &str); 4] = [
    (15, "15 мин"),
    (30, "30 мин"),
    (60, "60 мин"),
    (0, "Отмена"),
];
const VIEW_Y: f32 = 321.;
const TIMER_Y: f32 = 354.;
const KARAOKE_Y: f32 = 387.;
const LEFT: f32 = 148.;
const RIGHT: f32 = 416.;
const FADE_SECS: u128 = 30;

pub(super) struct Extras {
    path: Option<PathBuf>,
    view: View,
    save_error: bool,
    timer: Option<(u64, Instant)>,
    gain: f32,
    karaoke: bool,
    stretch: f32,
    id: String,
    title: String,
}

impl Default for Extras {
    fn default() -> Self {
        let path = (!cfg!(test)).then(|| super::prefs().with_file_name("compact"));
        Self::load(path)
    }
}

impl Extras {
    fn load(path: Option<PathBuf>) -> Self {
        let saved = path.as_ref().and_then(|p| std::fs::read_to_string(p).ok());
        let view = VIEWS
            .iter()
            .find(|&&(_, key, _)| Some(key) == saved.as_deref())
            .map_or(View::Meter, |v| v.0);
        Self {
            path,
            view,
            save_error: false,
            timer: None,
            gain: 1.,
            karaoke: false,
            stretch: 0.,
            id: String::new(),
            title: String::new(),
        }
    }

    pub fn tick(&mut self, b: &mut Backend, dt: f32) {
        ease(&mut self.stretch, self.karaoke, dt);
        if (self.karaoke || self.view != View::Meter) && self.id != b.id {
            if let Some(track) = b.track() {
                self.id.clone_from(&track.id);
                self.title.clone_from(&track.title);
            } else {
                self.id.clear();
                self.title.clear();
            }
        }
        if self.timer.is_none() && self.gain == 1. {
            return;
        }
        // Frame dt is capped for animation. A stall must not extend the sleep timer.
        match self.timer_gain(Instant::now()) {
            None => {
                b.sleep_pause();
                self.gain = 1.;
            }
            Some(gain) if self.gain != gain => {
                b.sleep_gain(gain);
                self.gain = gain;
            }
            _ => {}
        }
    }

    fn timer_gain(&mut self, now: Instant) -> Option<f32> {
        let Some((_, until)) = self.timer else {
            return Some(1.);
        };
        if until <= now {
            self.timer = None;
            return None;
        }
        // Send at most ten volume changes per second, independent of the frame rate.
        let steps = (until - now).as_millis().div_ceil(100);
        Some((steps as f32 / (FADE_SECS * 10) as f32).min(1.))
    }

    pub fn karaoke(&self) -> bool {
        self.karaoke
    }

    pub fn controls(&self) -> bool {
        self.karaoke || self.view == View::Transport
    }

    pub fn size(&self) -> (f32, f32) {
        let base = if self.view == View::Transport {
            300.
        } else {
            250.
        };
        (
            base + (440. - base) * self.stretch,
            40. + 22. * self.stretch,
        )
    }

    pub fn over_control(&self, x: f32, y: f32) -> bool {
        let (w, h) = self.size();
        let width = if self.karaoke { 40. } else { 108. };
        self.controls() && (0.0..h).contains(&y) && (w - 6. - width..w - 6.).contains(&x)
    }

    pub fn compact_click(&mut self, x: f32, y: f32, b: &mut Backend) -> bool {
        if !self.over_control(x, y) {
            return false;
        }
        if self.karaoke {
            self.karaoke = false;
            return true;
        }
        if !b.ready {
            return false;
        }
        let from_right = self.size().0 - x;
        let action = if from_right > 78. {
            Action::Prev
        } else if from_right > 42. {
            Action::Toggle
        } else {
            Action::Next
        };
        if b.id.is_empty() && !matches!(action, Action::Toggle) {
            return false;
        }
        b.action(action);
        true
    }

    pub fn overlay(&self, c: &mut Canvas, b: &Backend, lines: &[Line], notice: &str) -> bool {
        if self.view == View::Meter && !self.karaoke {
            return false;
        }
        let (w, h) = self.size();
        let cy = h * 0.5;
        let title = if !self.title.is_empty() {
            self.title.as_str()
        } else if !b.message.is_empty() {
            b.message.as_str()
        } else if !b.ready {
            "Войти в Яндекс Музыку"
        } else if !self.karaoke && self.view == View::Transport {
            "Моя волна"
        } else {
            "Выберите трек"
        };
        if self.karaoke {
            c.icon("karaoke", 25., cy, 18., SOFT);
            c.pill(w - 40., cy - 14., 28., 28., FOG);
            c.icon("close", w - 26., cy, 13., WHITE);
            let (current, next) = lyric_pair(lines, b.position);
            let sub = if let Some(next) = next {
                next.text.as_str()
            } else if !notice.is_empty() {
                notice
            } else if lines.first().is_some_and(|l| l.start().is_none()) {
                "Текст без синхронизации"
            } else if b.id.is_empty() {
                "Караоке"
            } else if lines.is_empty() {
                "Текст недоступен"
            } else {
                ""
            };
            let top = if sub.is_empty() { cy } else { h * 0.32 };
            let width = w - 92.;
            if let Some(line) = current {
                let size = (17. * width / c.width(1, 17., &line.text)).clamp(14., 17.);
                let word = line.marks.partition_point(|m| m.0 <= b.position);
                if let Some(&(_, byte)) = line.marks.get(word) {
                    c.text(1, size, &line.text, 46., top, width, SOFT);
                    c.text(1, size, &line.text[..byte], 46., top, width, WHITE);
                } else {
                    c.text(1, size, &line.text, 46., top, width, WHITE);
                }
            } else {
                c.text(1, 16., title, 46., top, width, WHITE);
            }
            c.text(0, 13., sub, 46., h * 0.69, width, SOFT);
        } else if !b.ready {
            c.center(1, 14., title, 14., cy, w - 28., WHITE);
        } else if self.view == View::Progress {
            c.text(1, 14., title, 17., cy - 5., w - 84., WHITE);
            c.center(1, 12., &clock(b.position), w - 62., cy - 5., 48., SOFT);
            bar(
                c,
                18.,
                cy + 9.,
                w - 36.,
                b.position / b.duration.max(1.),
                0.,
            );
        } else {
            c.text(1, 14., title, 17., cy, w - 136., WHITE);
            let ink = if b.id.is_empty() { SUB } else { WHITE };
            c.icon("\u{e892}", w - 96., cy, 16., ink);
            c.icon("\u{e893}", w - 24., cy, 16., ink);
            c.pill(w - 75., cy - 15., 30., 30., WHITE);
            if b.playing {
                for x in [w - 65., w - 59.] {
                    c.pill(x, cy - 6., 4., 12., INK);
                }
            } else {
                c.icon("\u{e768}", w - 59., cy, 14., INK);
            }
        }
        true
    }

    pub fn settings(&self, c: &mut Canvas) {
        c.icon("\u{e8d6}", 33., VIEW_Y, 15., SOFT);
        let caption = if self.save_error {
            "Не сохранено"
        } else {
            "Островок"
        };
        c.text(1, 13., caption, 49., VIEW_Y, 96., WHITE);
        for (i, (view, _, label)) in VIEWS.into_iter().enumerate() {
            segment(c, VIEW_Y, i, VIEWS.len(), label, self.view == view, true);
        }
        c.icon("timer", 33., TIMER_Y, 16., SOFT);
        if let Some((_, until)) = self.timer {
            let left = until
                .saturating_duration_since(Instant::now())
                .as_secs_f32()
                .ceil();
            let state = if left <= FADE_SECS as f32 {
                "Тише"
            } else {
                "Сон"
            };
            c.text(
                1,
                13.,
                &format!("{state} · {}", clock(left)),
                49.,
                TIMER_Y,
                96.,
                WHITE,
            );
        } else {
            c.text(1, 13., "Таймер сна", 49., TIMER_Y, 96., WHITE);
        }
        for (i, (minutes, label)) in TIMERS.into_iter().enumerate() {
            let active = self.timer.is_some_and(|(m, _)| m == minutes);
            segment(
                c,
                TIMER_Y,
                i,
                TIMERS.len(),
                label,
                active,
                minutes != 0 || self.timer.is_some(),
            );
        }
        c.icon("karaoke", 33., KARAOKE_Y, 16., SOFT);
        c.text(1, 13., "Караоке", 49., KARAOKE_Y, 96., WHITE);
        c.text(
            0,
            13.,
            "Строки песни в островке",
            LEFT + 6.,
            KARAOKE_Y,
            188.,
            SOFT,
        );
        let (label, fill, ink) = if self.karaoke {
            ("Вкл", WHITE, INK)
        } else {
            ("Выкл", FOG, WHITE)
        };
        c.pill(350., KARAOKE_Y - 12., 65., 24., fill);
        c.center(1, 13., label, 350., KARAOKE_Y, 65., ink);
    }

    pub fn settings_click(&mut self, x: f32, y: f32) -> bool {
        if !(305.0..405.).contains(&y) || !(24.0..RIGHT).contains(&x) {
            return false;
        }
        if (y - KARAOKE_Y).abs() <= 15. {
            self.karaoke = !self.karaoke;
            return true;
        }
        if x < LEFT {
            return false;
        }
        let column = |count: usize| ((x - LEFT) * count as f32 / (RIGHT - LEFT)) as usize;
        if (y - VIEW_Y).abs() <= 15. {
            let (view, key, _) = VIEWS[column(VIEWS.len())];
            self.karaoke = false;
            if self.view != view || self.save_error {
                self.view = view;
                self.save_error = self
                    .path
                    .as_ref()
                    .is_some_and(|p| write_atomic(p, key.as_bytes()).is_err());
            }
        } else if (y - TIMER_Y).abs() <= 15. {
            let (minutes, _) = TIMERS[column(TIMERS.len())];
            self.timer = (minutes != 0)
                .then(|| (minutes, Instant::now() + Duration::from_secs(60 * minutes)));
        } else {
            return false;
        }
        true
    }
}

fn lyric_pair(lines: &[Line], sec: f32) -> (Option<&Line>, Option<&Line>) {
    let next = lines.partition_point(|line| line.start().is_some_and(|at| at <= sec));
    let current = lines[..next]
        .last()
        .filter(|line| line.end.is_none_or(|end| sec < end));
    (current, lines.get(next).filter(|line| line.at.is_some()))
}

fn segment(
    c: &mut Canvas,
    y: f32,
    i: usize,
    count: usize,
    label: &str,
    active: bool,
    enabled: bool,
) {
    let step = (RIGHT - LEFT) / count as f32;
    let x = LEFT + i as f32 * step + 1.;
    let ink = if active {
        INK
    } else if enabled {
        WHITE
    } else {
        SUB
    };
    c.pill(x, y - 12., step - 2., 24., if active { WHITE } else { FOG });
    c.center(1, 13., label, x, y, step - 2., ink);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sleep_fades_only_at_the_end_and_cancel_or_expiry_restores_gain() {
        let mut extras = Extras::default();
        let end = Instant::now() + Duration::from_secs(900);
        extras.timer = Some((15, end));
        assert_eq!(extras.timer_gain(end - Duration::from_secs(60)), Some(1.));
        assert_eq!(extras.timer_gain(end - Duration::from_secs(15)), Some(0.5));
        assert!(extras.settings_click(382., TIMER_Y));
        assert_eq!(extras.timer_gain(end), Some(1.));
        extras.timer = Some((15, end));
        assert_eq!(extras.timer_gain(end + Duration::from_secs(3)), None);
        assert_eq!(extras.timer_gain(end + Duration::from_secs(4)), Some(1.));
    }

    #[test]
    fn strip_waits_for_the_first_word_and_respects_silences_and_seeks() {
        let mut lines = [
            Line {
                at: Some(0.),
                end: Some(4.),
                text: "Раз".into(),
                marks: vec![(2., 0)],
            },
            Line {
                at: Some(7.),
                end: None,
                text: "Два".into(),
                marks: vec![],
            },
        ];
        let pair = |sec| {
            let (on, next) = lyric_pair(&lines, sec);
            (on.map(|l| l.text.as_str()), next.map(|l| l.text.as_str()))
        };
        assert_eq!(pair(1.), (None, Some("Раз")));
        assert_eq!(pair(4.), (None, Some("Два")));
        assert_eq!(pair(7.), (Some("Два"), None));
        assert_eq!(pair(2.), (Some("Раз"), Some("Два")));
        lines[0].at = None;
        assert!(lyric_pair(&lines[..1], 2.).1.is_none());
    }

    #[test]
    fn karaoke_close_returns_to_the_saved_controls_without_intercepting_the_title() {
        let path = std::env::temp_dir().join(format!("pulse-compact-{}", std::process::id()));
        let mut e = Extras::load(Some(path.clone()));
        e.settings_click(182., VIEW_Y);
        e.settings_click(366., VIEW_Y);
        let mut e = Extras::load(Some(path.clone()));
        std::fs::remove_file(path).unwrap();
        let mut b = Backend::default();
        assert!(e.over_control(240., 20.));
        assert!(!e.over_control(80., 20.));
        let base = e.size();
        e.settings_click(380., KARAOKE_Y);
        e.tick(&mut b, 0.02);
        let (w, h) = e.size();
        assert!(w > base.0 && w < 440. && h > base.1 && h < 90.);
        assert!(!e.compact_click(80., 20., &mut b));
        assert!(e.compact_click(w - 26., h / 2., &mut b));
        e.tick(&mut b, 1.);
        assert_eq!(e.size(), base);
        assert!(e.over_control(240., 20.));
    }
}
