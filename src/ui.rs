mod discover;
mod extras;
mod updates;

use crate::system;
use crate::{captions::Captions, discord::Presence};
use crate::{
    glass::{self, Art, Glass},
    journal::Journal,
    lyrics::{self, Line},
    paint::*,
    player::{Action, Backend},
    Mode,
};
use extras::Extras;
use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::{
    path::PathBuf,
    sync::mpsc::{channel, Receiver, Sender},
    thread,
};
use tiny_skia::Pixmap;
use updates::{Status, Updates};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::HWND,
        UI::{
            Shell::ShellExecuteW,
            WindowsAndMessaging::{MSG, SW_SHOWNORMAL},
        },
    },
};
use yamusic_core::{api::Track, audio::output::TAP, player::Repeat};

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Home,
    Wave,
    Lists,
    Discover,
    Tracks,
    Queue,
    Text,
    Mixer,
    Calendar,
    Journal,
    Settings,
}
const TABS: [(Page, &str, &str); 6] = [
    (Page::Lists, "lists", "Плейлисты"),
    (Page::Text, "lyrics", "Текст"),
    (Page::Queue, "queue", "Очередь"),
    (Page::Mixer, "mixer", "Микшер"),
    (Page::Calendar, "calendar", "Календарь"),
    (Page::Journal, "journal", "Журнал"),
];
const TAB_W: f32 = 420. / TABS.len() as f32;
const TOOLS: [f32; 5] = [274., 309., 344., 379., 414.];
const TRANSPORT_X: [f32; 8] = [13., 75., 103., 146., 194., 246., 294., 338.];
const VOLUME_X: f32 = 345.;
const VOLUME_W: f32 = 80.;
pub(crate) const EFFECTS: [&str; 5] = ["Пульс", "Орбиты", "Волна", "Спокойный", "Выкл"];
const EFFECT_X: [f32; EFFECTS.len() + 1] = [100., 156., 222., 278., 368., 416.];
const EFFECT_Y: f32 = 255.;
const UPDATE_Y: f32 = 262.;
const FILL_X: f32 = 200.;
const FILL_Y: f32 = 288.;
const FILL_W: f32 = 160.;
const HEART: &str = "\u{eb52}";
const OUTLINE: &str = "\u{eb51}";
const SHUFFLE: &str = "\u{e8b1}";

fn tool_at(x: f32, y: f32) -> Option<usize> {
    if !(8.0..45.).contains(&y) {
        return None;
    }
    TOOLS
        .iter()
        .position(|&cx| (cx - 17.5..cx + 17.5).contains(&x))
}
fn tab_at(x: f32, y: f32) -> Option<usize> {
    ((10.0..430.).contains(&x) && (149.0..186.).contains(&y)).then(|| ((x - 10.) / TAB_W) as usize)
}
fn effect_at(x: f32, y: f32) -> Option<usize> {
    if (y - EFFECT_Y).abs() > 15. {
        return None;
    }
    EFFECT_X
        .windows(2)
        .position(|edge| (edge[0]..edge[1]).contains(&x))
}
fn update_at(x: f32, y: f32, status: &Status) -> bool {
    !status.busy() && (244.0..416.).contains(&x) && (UPDATE_Y - 16.0..UPDATE_Y + 16.).contains(&y)
}
fn enabled(page: Page, ready: bool) -> bool {
    ready || matches!(page, Page::Mixer | Page::Calendar | Page::Journal)
}
fn tab(page: Page) -> Page {
    if matches!(page, Page::Tracks | Page::Discover) {
        Page::Lists
    } else {
        page
    }
}
fn row(y: f32) -> Option<usize> {
    if (236.0..476.).contains(&y) {
        Some(((y - 236.) / 48.) as usize)
    } else {
        None
    }
}
fn search_at(x: f32, y: f32) -> bool {
    (187.0..288.).contains(&x) && (199.0..230.).contains(&y)
}
fn tracks_back_at(x: f32, y: f32) -> bool {
    (13.0..54.).contains(&x) && (198.0..235.).contains(&y)
}
fn can_mix(b: &Backend) -> bool {
    b.ready && b.opened.is_some() && !b.loading_list && b.tracks.len() > 1
}
fn header_action_at(x: f32, y: f32) -> bool {
    (295.0..416.).contains(&x) && (199.0..230.).contains(&y)
}
fn transport_at(x: f32, y: f32) -> Option<usize> {
    if !(92.0..140.).contains(&y) {
        return None;
    }
    TRANSPORT_X
        .windows(2)
        .position(|edge| (edge[0]..edge[1]).contains(&x))
}
fn volume_hover(x: f32, y: f32) -> bool {
    (340.0..430.).contains(&x) && (92.0..143.).contains(&y)
}
fn volume(x: f32) -> f32 {
    fraction(x, VOLUME_X, VOLUME_W)
}
#[derive(Clone, Copy, PartialEq)]
enum Drag {
    Seek,
    Volume,
    Fill,
    System,
    Color { hue: bool },
}
enum Update {
    Art(String, Option<String>, Option<Art>),
    Thumbnail(String, Option<Art>),
    Lines(String, Result<Vec<Line>, String>),
}

fn prefs() -> PathBuf {
    PathBuf::from(std::env::var_os("APPDATA").unwrap()).join("PulseIsland/fill")
}
fn clock(t: f32) -> String {
    let s = t as u32;
    format!("{}:{:02}", s / 60, s % 60)
}
fn link(url: *const u16) {
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            w!("open"),
            url,
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        );
    }
}
fn fraction(x: f32, left: f32, len: f32) -> f32 {
    ((x - left) / len).clamp(0., 1.)
}
fn spring(value: &mut f32, speed: &mut f32, target: f32, dt: f32) {
    let steps = (dt / 0.006).ceil().max(1.);
    let d = dt / steps;
    for _ in 0..steps as i32 {
        *speed += ((target - *value) * 430. - *speed * 32.) * d;
        *value += *speed * d;
    }
    if (*value - target).abs() < 0.001 && speed.abs() < 0.03 {
        *value = target;
        *speed = 0.;
    }
}

struct Card {
    icon: &'static str,
    text: Cow<'static, str>,
    left: f32,
}

#[derive(Default)]
struct Cards {
    queue: VecDeque<Card>,
    reveal: f32,
    last_notice: Option<&'static str>,
}

impl Cards {
    fn show(&mut self, icon: &'static str, text: impl Into<Cow<'static, str>>, left: f32) {
        // A slider can produce hundreds of updates. Keep the last reading, not a backlog.
        if icon != "bell" {
            self.queue.retain(|c| c.icon != icon);
        }
        let card = Card {
            icon,
            text: text.into(),
            left,
        };
        if icon == "bell" || icon == "headphones" {
            self.queue.push_back(card);
        } else {
            // Give direct actions immediate feedback without losing a reminder behind them.
            self.queue.push_front(card);
        }
    }

    fn feedback(&mut self, reaction: Option<Result<bool, ()>>, notice: Option<&'static str>) {
        if let Some(result) = reaction {
            self.queue.retain(|c| c.icon != HEART && c.icon != OUTLINE);
            match result {
                Ok(true) => self.show(HEART, "Добавлено в «Мне нравится»", 1.7),
                Ok(false) => self.show(OUTLINE, "Убрано из «Мне нравится»", 1.7),
                Err(()) => self.show(
                    "bell",
                    notice.unwrap_or("Лайк не сохранился. Повторите ещё раз"),
                    3.5,
                ),
            }
        }
        if notice != self.last_notice && !matches!(reaction, Some(Err(()))) {
            if let Some(text) = notice {
                self.show("bell", text, 3.5);
            }
        }
        self.last_notice = notice;
    }

    fn tick(&mut self, dt: f32) -> bool {
        let last = self.queue.len() == 1;
        let Some(card) = self.queue.front_mut() else {
            return false;
        };
        card.left -= dt;
        self.reveal = (self.reveal + dt * 8.).min(1.);
        if last {
            self.reveal = self.reveal.min((card.left * 6.).max(0.));
        }
        if card.left <= 0. {
            self.queue.pop_front();
        }
        self.reveal < 1.
    }

    fn paint(&self, c: &mut Canvas, x: f32, y: f32, max: f32, compact: bool) {
        let Some(card) = self.queue.front() else {
            return;
        };
        let alpha = c.opacity;
        c.opacity *= if compact {
            fraction(self.reveal, 0.78, 0.22)
        } else {
            self.reveal
        };
        if c.opacity == 0. {
            c.opacity = alpha;
            return;
        }
        let width = (c.width(1, 12., &card.text) + 40.).min(max);
        let x = if compact { x + (max - width) / 2. } else { x };
        c.pill(x, y - 10.5, width, 21., FOG);
        c.icon(card.icon, x + 14., y, 14., WHITE);
        c.text(1, 12., &card.text, x + 27., y, width - 37., WHITE);
        c.opacity = alpha;
    }
}

#[derive(Default)]
struct Motion {
    tools: [f32; TOOLS.len()],
    transport: [f32; TRANSPORT_X.len() - 1],
    shuffle: f32,
    repeat: f32,
    mix: f32,
    search: f32,
    tabs: [f32; TABS.len()],
    hint: Option<usize>,
    dwell: f32,
    details: f32,
    update: f32,
    heart: f32,
    adding: bool,
    rows: [f32; 6],
    footer: [f32; 3],
    cover: f32,
    seek: f32,
    action: f32,
    change: f32,
    art: f32,
    shake: f32,
    pulse: f32,
    login: [f32; 2],
    link: f32,
    wheel: f32,
    goal: i32,
}
fn ease(v: &mut f32, on: bool, dt: f32) -> bool {
    let dest = on as u8 as f32;
    if *v == dest {
        return false;
    }
    *v += (dest - *v) * (1. - (-dt * if on { 22. } else { 14. }).exp());
    if (dest - *v).abs() < 0.005 {
        *v = dest;
    }
    *v != dest
}
const WHEEL_Y: f32 = 342.;
const STEP: f32 = 54.;
fn wheel_row(y: f32, position: f32) -> Option<i32> {
    (207.0..477.)
        .contains(&y)
        .then(|| ((y - WHEEL_Y) / STEP + position).round() as i32)
}
fn wheel_index(i: i32, count: usize) -> i32 {
    if count == 0 {
        i
    } else {
        (i + 1).rem_euclid(count as i32 + 4) - 1
    }
}
impl Motion {
    fn advance(&mut self, dt: f32, (x, y): (f32, f32), page: Page) -> bool {
        let mut moving = false;
        let tool = tool_at(x, y);
        for (i, v) in self.tools.iter_mut().enumerate() {
            moving |= ease(v, tool == Some(i), dt);
        }
        moving |= ease(
            &mut self.details,
            page == Page::Settings && (244.0..416.).contains(&x) && (199.0..235.).contains(&y),
            dt,
        );
        let transport = transport_at(x, y);
        for (i, v) in self.transport.iter_mut().enumerate() {
            moving |= ease(v, transport == Some(i), dt);
        }
        let hint = tab_at(x, y);
        if hint != self.hint {
            self.hint = hint;
            self.dwell = 0.;
        } else if hint.is_some() {
            self.dwell += dt;
        }
        for (i, v) in self.tabs.iter_mut().enumerate() {
            moving |= ease(v, hint == Some(i), dt);
        }
        let hot = match page {
            Page::Mixer if (199.0..481.).contains(&y) => Some(((y - 199.) / 47.) as usize),
            Page::Settings => effect_at(x, y),
            Page::Wave => wheel_row(y, self.wheel).map(|i| i.rem_euclid(6) as usize),
            Page::Lists | Page::Tracks | Page::Queue => row(y),
            _ => None,
        };
        for (i, v) in self.rows.iter_mut().enumerate() {
            moving |= ease(v, hot == Some(i) && (8.0..430.).contains(&x), dt);
        }
        for (i, v) in self.footer.iter_mut().enumerate() {
            let over = match page {
                Page::Settings => {
                    (427.0..469.).contains(&y)
                        && i == if x < 191. {
                            0
                        } else if x < 322. {
                            1
                        } else {
                            2
                        }
                }
                Page::Calendar => {
                    (198.0..243.).contains(&y)
                        && i == if x < 76. {
                            0
                        } else if x < 364. {
                            1
                        } else {
                            2
                        }
                }
                _ => false,
            };
            moving |= ease(v, over, dt);
        }
        moving |= ease(
            &mut self.action,
            page == Page::Queue && header_action_at(x, y)
                || page == Page::Lists && (198.0..235.).contains(&y) && x > 292.
                || page == Page::Tracks && tracks_back_at(x, y),
            dt,
        );
        moving |= ease(
            &mut self.mix,
            page == Page::Tracks && header_action_at(x, y),
            dt,
        );
        moving |= ease(&mut self.search, page == Page::Lists && search_at(x, y), dt);
        moving |= ease(
            &mut self.cover,
            (13.0..69.).contains(&x) && (10.0..64.).contains(&y),
            dt,
        );
        moving |= ease(&mut self.seek, (66.0..92.).contains(&y), dt);
        for (value, rate) in [
            (&mut self.change, 3.8),
            (&mut self.art, 4.5),
            (&mut self.shake, 2.),
            (&mut self.pulse, 3.),
            (&mut self.heart, 2.35),
            (&mut self.shuffle, 3.6),
            (&mut self.repeat, 3.),
        ] {
            *value = (*value - dt * rate).max(0.);
            moving |= *value > 0.;
        }
        self.wheel += (self.goal as f32 - self.wheel) * (1. - (-dt * 16.).exp());
        if (self.goal as f32 - self.wheel).abs() < 0.003 {
            self.wheel = self.goal as f32;
        } else {
            moving = true;
        }
        moving
    }

    fn mode_hint(&self, b: &Backend, page: Page) -> Option<&'static str> {
        if self.transport[2] > 0.94 {
            Some(if !b.can_shuffle() {
                "Включите плейлист хотя бы с двумя треками"
            } else if b.shuffle_on() {
                "Вернуть порядок плейлиста"
            } else {
                "Перемешать плейлист"
            })
        } else if self.transport[6] > 0.94 {
            Some(match b.repeat() {
                _ if b.id.is_empty() => "Выберите трек для повтора",
                Repeat::Off if b.can_repeat_list() => "Повторять плейлист",
                Repeat::Off | Repeat::All => "Повторять трек",
                Repeat::One => "Выключить повтор",
            })
        } else if page == Page::Tracks && self.mix > 0.94 {
            Some(if can_mix(b) {
                "Слушать вперемешку со случайного трека"
            } else {
                "Для перемешивания нужны хотя бы два трека"
            })
        } else {
            None
        }
    }

    fn paint_modes(&self, c: &mut Canvas, b: &Backend, accent: u32) {
        // Let the arrows turn before revealing the upright numeral.
        let repeat = b.repeat();
        let glyph = if matches!(repeat, Repeat::One) && self.repeat < 0.35 {
            "repeat-one"
        } else {
            "repeat"
        };
        for (i, x, key, enabled, active, t) in [
            (
                2,
                124.,
                SHUFFLE,
                b.can_shuffle(),
                b.shuffle_on(),
                self.shuffle,
            ),
            (
                6,
                316.,
                glyph,
                !b.id.is_empty(),
                !matches!(repeat, Repeat::Off),
                self.repeat,
            ),
        ] {
            let hover = if enabled { self.transport[i] } else { 0. };
            let pop = 4. * t * (1. - t);
            let angle = if i == 2 {
                1.5 * (0.5 - t) * pop
            } else {
                -std::f32::consts::PI * t * t * (3. - 2. * t)
            };
            let alpha = c.opacity;
            let ink = if !enabled {
                c.opacity *= 0.65;
                SUB
            } else if active {
                c.pill(x - 2., 132., 4., 4., accent);
                accent
            } else {
                WHITE
            };
            c.glow(x - 17., 99., 34., 34., 0.65 * hover);
            c.rotated_icon(key, x, 116., 19. + 2. * hover + 4. * pop, ink, angle);
            c.opacity = alpha;
        }
    }

    fn paint_heart(&self, c: &mut Canvas, liked: bool) {
        let x = TOOLS[1];
        let t = 1. - self.heart;
        let mut size = 19. + 2. * self.tools[1];
        if self.heart > 0. {
            let alpha = c.opacity;
            let beat = (t * std::f32::consts::TAU).sin() * self.heart;
            size += if self.adding { 8. * beat } else { -6. * beat };
            let distance = 10. + 10. * (1. - self.heart * self.heart);
            let fall = if self.adding { -2. } else { 6. } * t * t;
            let r = 0.6 + self.heart;
            c.opacity *= (t * 6.).min(1.) * self.heart;
            for (dx, dy) in [
                (-0.9, -0.4),
                (0., -0.86),
                (0.9, -0.4),
                (-0.9, 0.3),
                (0., 0.62),
                (0.9, 0.3),
            ] {
                c.pill(
                    x + dx * distance - r,
                    27. + dy * distance + fall - r,
                    2. * r,
                    2. * r,
                    WHITE,
                );
            }
            c.opacity = alpha;
        }
        // The core optimistically updates this value and restores it on failure.
        c.icon(if liked { HEART } else { OUTLINE }, x, 27., size, WHITE);
    }
}

pub struct Island {
    backend: Backend,
    rpc: Presence,
    thumbnails: HashMap<String, Option<Art>>,
    discover: discover::Discover,
    discover_back: Page,
    artist_end: f32,
    fetching: usize,
    save_error: bool,
    effect_save_error: bool,
    mixer: system::Mixer,
    calendar: system::Calendar,
    journal: Journal,
    devices: Option<crate::devices::Devices>,
    extras: Extras,
    cards: Cards,
    preview: f32,
    settings_info: bool,
    updates: Updates,
    download_error_shown: bool,
    month: chrono::NaiveDate,
    fonts: Fonts,
    glass: Glass,
    art: Option<Art>,
    last_art: Option<Art>,
    motion: Motion,
    song: Option<Track>,
    tx: Sender<Update>,
    rx: Receiver<Update>,
    lines: Vec<Line>,
    notice: String,
    requested: bool,
    page: Page,
    shown: Page,
    fade: f32,
    tab_x: f32,
    tab_w: f32,
    volume_open: f32,
    volume_speed: f32,
    mouse: (f32, f32),
    drag: Option<Drag>,
    open: f32,
    velocity: f32,
    extra: f32,
    extra_v: f32,
    folded: bool,
    hover: f32,
    linger: f32,
    pin: bool,
    list_at: usize,
    track_at: usize,
    queue_at: usize,
    captions: Captions,
    meter: [f32; 6],
    tapped: bool,
    writes: u32,
    hotkey: bool,
    pause_key: bool,
    seek: f32,
    pub mode: Option<Mode>,
    pub quit: bool,
}
impl Island {
    pub fn new(hotkey: bool, pause_key: bool) -> Self {
        let fill = std::fs::read_to_string(prefs())
            .ok()
            .and_then(|v| v.parse::<f32>().ok())
            .filter(|v| (0.0..=1.0).contains(v))
            .unwrap_or(0.52);
        let mut island = Self::with_backend(hotkey, pause_key, Backend::new(), fill);
        island.devices = Some(crate::devices::Devices::default());
        island.updates.start();
        island
    }
    fn with_backend(hotkey: bool, pause_key: bool, backend: Backend, fill: f32) -> Self {
        let (tx, rx) = channel();
        Self {
            rpc: Presence::new(),
            thumbnails: HashMap::new(),
            discover: discover::Discover::default(),
            discover_back: Page::Lists,
            artist_end: 0.,
            fetching: 0,
            save_error: false,
            effect_save_error: false,
            shown: Page::Home,
            fade: 0.,
            tab_x: 0.,
            tab_w: 0.,
            volume_open: 0.,
            volume_speed: 0.,
            mixer: system::Mixer::default(),
            calendar: system::Calendar::default(),
            journal: Journal::default(),
            devices: None,
            extras: Extras::default(),
            cards: Cards::default(),
            preview: 0.,
            settings_info: false,
            updates: Updates::default(),
            download_error_shown: false,
            month: system::month(),
            backend,
            fonts: Fonts::new(),
            glass: Glass {
                colors: glass::DEFAULT,
                fill,
                phase: 0.,
                pulse: glass::Pulse::default(),
            },
            art: None,
            last_art: None,
            motion: Motion::default(),
            song: None,
            tx,
            rx,
            lines: vec![],
            notice: String::new(),
            requested: false,
            page: Page::Home,
            mouse: (0., 0.),
            drag: None,
            open: 0.,
            velocity: 0.,
            extra: 0.,
            extra_v: 0.,
            folded: false,
            hover: 0.,
            linger: 0.,
            pin: false,
            list_at: 0,
            track_at: 0,
            queue_at: 0,
            captions: Captions::default(),
            meter: [0.; 6],
            writes: 0,
            tapped: false,
            hotkey,
            pause_key,
            seek: 0.,
            mode: None,
            quit: false,
        }
    }
    pub fn pause(&mut self) {
        if self.song.is_some() {
            self.backend.action(Action::Toggle);
        }
    }
    pub fn playback(&self) -> (Option<&Track>, bool) {
        (self.song.as_ref(), self.backend.playing)
    }
    pub fn transport(&mut self, key: u16) {
        if self.song.is_some() {
            if let Some(action) = media_action(key, self.backend.playing) {
                self.backend.action(action);
            }
        }
    }
    pub fn appearance(&mut self, effect: u32) {
        self.glass.pulse.effect = effect;
    }
    pub fn effect(&self) -> u32 {
        self.glass.pulse.effect
    }
    pub fn effect_saved(&mut self, ok: bool) {
        self.effect_save_error = !ok;
    }
    fn preview_effect(&mut self) {
        self.glass.pulse.preview();
        self.preview = if self.effect() == 4 { 0. } else { 2.2 };
    }
    pub fn can_tuck(&self) -> bool {
        self.open == 0.
            && self.velocity == 0.
            && self.extra == 0.
            && self.extra_v == 0.
            && !self.pin
            && self.drag.is_none()
            && self.linger == 0.
            && self.hover == 0.
            && !self.extras.over_control(self.mouse.0, self.mouse.1)
            && self.preview == 0.
            && self.cards.queue.is_empty()
            && !self.extras.karaoke()
            && self.backend.code.is_empty()
            && !self.editing()
    }
    pub fn openness(&self) -> f32 {
        self.open.clamp(0., 1.)
    }
    pub fn editing(&self) -> bool {
        match self.page {
            Page::Calendar => self.calendar.editing(),
            Page::Discover => self.discover.editing(),
            _ => false,
        }
    }
    pub fn input(&mut self, hwnd: HWND, msg: Option<&MSG>) -> bool {
        match self.page {
            Page::Calendar => self.calendar.input(hwnd, msg),
            Page::Discover => self.discover.input(hwnd, msg),
            _ => false,
        }
    }
    pub fn blur_editor(&mut self) {
        self.discover.blur();
        self.calendar.blur();
    }
    pub fn show_settings(&mut self) {
        self.settings_info = self.updates.has_offer();
        self.page = Page::Settings;
        self.reveal();
    }
    pub fn reveal(&mut self) {
        self.folded = false;
        self.linger = 2.;
    }
    pub fn collapse(&mut self) {
        self.pin = false;
        self.linger = 0.;
        self.hover = 0.;
        self.open = 0.;
        self.extra = 0.;
        self.velocity = 0.;
        self.extra_v = 0.;
        self.shown = Page::Home;
        self.fade = 0.;
        self.volume_open = 0.;
        self.volume_speed = 0.;
        self.folded = false;
        self.page = Page::Home;
    }
    pub fn settings(&mut self) {
        if self.page == Page::Settings {
            self.page = Page::Home;
            self.reveal();
        } else {
            self.show_settings();
        }
    }
    fn update_click(&mut self) {
        if self.updates.has_offer() {
            self.updates.confirm_update();
        } else {
            self.updates.check();
            if matches!(self.updates.status(), Status::Failed) {
                self.cards.show("\u{e72c}", "Повторите проверку позже", 3.);
            }
        }
    }
    pub fn size(&self) -> (f32, f32) {
        let (w, h) = self.extras.size();
        let h = h + 28. * self.cards.reveal;
        (
            w + (440. - w) * self.open,
            h + (194. - h) * self.open + 296. * self.extra,
        )
    }
    fn lyrics(&mut self) {
        if self.requested {
            return;
        }
        if let (Some(api), Some(track)) = (self.backend.api(), self.song.clone()) {
            self.requested = true;
            self.notice = "Ищем текст…".into();
            let tx = self.tx.clone();
            thread::spawn(move || {
                let id = track.id.clone();
                let result = lyrics::load(api, track);
                let _ = tx.send(Update::Lines(id, result));
            });
        }
    }
    fn queue_limit(&self) -> usize {
        self.backend.queue().len().saturating_sub(5)
    }
    fn queue_home(&self) -> usize {
        self.backend
            .queue_index()
            .saturating_sub(2)
            .min(self.queue_limit())
    }
    fn queue_action(&self, y: f32) -> Option<Action> {
        let i = self.queue_at + row(y)?;
        self.backend.queue().get(i)?;
        Some(if i == self.backend.queue_index() {
            Action::Toggle
        } else {
            Action::Jump(i)
        })
    }
    fn fetch_thumbnails(&mut self) {
        if self.fetching >= 3 {
            return;
        }
        let b = &self.backend;
        for n in 0..5 {
            let uri = match self.page {
                Page::Wave => {
                    let idx = wheel_index(
                        self.motion.wheel.round() as i32 + n as i32 - 2,
                        b.wheel.len(),
                    );
                    if idx < 3 {
                        continue;
                    }
                    b.wheel
                        .get((idx - 3) as usize)
                        .and_then(|item| item.cover.as_ref())
                }
                Page::Discover => self.discover.cover(n),
                Page::Lists => b.covers.get(self.list_at + n).and_then(Option::as_ref),
                Page::Tracks => b
                    .tracks
                    .get(self.track_at + n)
                    .and_then(|t| t.cover.as_ref()),
                Page::Queue if self.queue_at + n == b.queue_index() => continue,
                Page::Queue => b
                    .queue()
                    .get(self.queue_at + n)
                    .and_then(|t| t.cover.as_ref()),
                _ => return,
            };
            let Some(uri) = uri else { continue };
            if self.thumbnails.contains_key(uri) {
                continue;
            }
            if self.thumbnails.len() >= 64 {
                self.thumbnails.clear();
            }
            self.thumbnails.insert(uri.clone(), None);
            self.fetching += 1;
            let uri = uri.clone();
            let tx = self.tx.clone();
            thread::spawn(move || {
                let art = glass::cover(&uri);
                let _ = tx.send(Update::Thumbnail(uri, art));
            });
            if self.fetching >= 3 {
                break;
            }
        }
    }
    pub fn tick(&mut self, dt: f32, mouse: (f32, f32), mode: Mode) -> u64 {
        // Follow a growing wave at its tail, but don't move rows under a browsing pointer.
        let queue_index = self.backend.queue_index();
        let following = self.queue_at == self.queue_home();
        let signed_in = self.backend.ready;
        self.backend.tick();
        if signed_in && !self.backend.ready {
            self.discover = discover::Discover::default();
            if self.page == Page::Discover {
                self.page = Page::Home;
            }
        }
        let discovering =
            self.page == Page::Discover && self.discover.tick(dt, mouse, &self.backend);
        self.extras.tick(&mut self.backend, dt);
        self.preview = (self.preview - dt).max(0.);
        let reaction = self.backend.take_reaction();
        if matches!(reaction, Some(Err(()))) {
            self.motion.heart = 0.;
        }
        self.cards.feedback(reaction, self.backend.notification());
        if let Some(message) = self.devices.as_mut().and_then(|devices| devices.poll()) {
            let level = message.starts_with("Громкость") || message.starts_with("Без звука");
            if level {
                self.cards.show("\u{e767}", message, 1.25);
            } else {
                self.cards.show("headphones", message, 3.);
            }
        }
        self.mouse = mouse;
        let changed = match (&self.song, self.backend.track()) {
            (Some(old), Some(new)) => old.id != new.id || old.album_id != new.album_id,
            (None, None) => false,
            _ => true,
        };
        if changed {
            self.song = self.backend.track().cloned();
            self.last_art = self.art.take();
            self.motion.change = 1.;
            self.motion.art = 0.;
            self.motion.heart = 0.;
            self.lines.clear();
            self.notice.clear();
            self.requested = false;
            self.captions = Captions::default();
            if let Some(t) = &self.song {
                let id = t.full_id();
                let has_album = t.album_id.is_some();
                let missing = t.cover.is_none();
                let cover = t.cover.clone();
                let api = if missing { self.backend.api() } else { None };
                if cover.is_some() || api.is_some() {
                    let tx = self.tx.clone();
                    thread::spawn(move || {
                        // Older saved queues omitted the desktop CDN. Recover only the current track.
                        let uri = cover.or_else(|| {
                            api?.tracks(std::slice::from_ref(&id))
                                .ok()?
                                .into_iter()
                                .find(|t| {
                                    if has_album {
                                        t.full_id() == id
                                    } else {
                                        t.id == id
                                    }
                                })?
                                .cover
                                .filter(|s| crate::player::public_cover(s))
                        });
                        if let Some(uri) = uri {
                            let art = glass::cover(&uri);
                            let _ = tx.send(Update::Art(id, missing.then_some(uri), art));
                        }
                    });
                }
            }
        }
        self.rpc.update(
            self.song.as_ref(),
            self.backend.playing,
            self.backend.position,
            self.backend.duration,
        );
        self.list_at = self
            .list_at
            .min(self.backend.playlists.len().saturating_sub(5));
        self.track_at = self
            .track_at
            .min(self.backend.tracks.len().saturating_sub(5));
        self.queue_at = if following || changed || queue_index != self.backend.queue_index() {
            self.queue_home()
        } else {
            self.queue_at.min(self.queue_limit())
        };
        self.fetch_thumbnails();
        if self.page == Page::Text || self.extras.karaoke() {
            self.lyrics();
        }
        while let Ok(update) = self.rx.try_recv() {
            match update {
                Update::Thumbnail(uri, a) => {
                    self.fetching -= 1;
                    if let Some(slot) = self.thumbnails.get_mut(&uri) {
                        *slot = a;
                    }
                }
                Update::Art(id, recovered, a) => {
                    let Some(song) = self.song.as_mut().filter(|t| t.full_id() == id) else {
                        continue;
                    };
                    if let Some(uri) = recovered {
                        song.cover = Some(uri.clone());
                        self.backend.remember_cover(uri);
                    }
                    self.art = a;
                    self.motion.art = 1.;
                }
                Update::Lines(id, res) if id == self.backend.id => match res {
                    Ok(v) if !v.is_empty() => {
                        self.lines = v;
                        self.notice.clear();
                        self.captions = Captions::default();
                    }
                    Err(s) => self.notice = s,
                    _ => self.notice = "Текст не найден".into(),
                },
                _ => {}
            }
        }
        self.journal
            .tick(&self.backend, self.song.as_ref(), self.art.as_ref());
        if self.shown == Page::Mixer {
            self.mixer.refresh();
        } else {
            self.mixer.clear();
        }
        let listen = self.backend.playing;
        let reactive = self.glass.pulse.effect < 3 && self.glass.fill > 0.;
        let tapped = listen && (self.open < 1. || reactive);
        if self.tapped != tapped {
            TAP.listen(tapped);
            self.tapped = tapped;
        }
        let fresh = tapped
            .then(|| TAP.snapshot())
            .and_then(|(writes, samples, _)| {
                if writes == self.writes {
                    return None;
                }
                self.writes = writes;
                self.glass.pulse.spectrum(&samples);
                Some((samples.iter().map(|x| x * x).sum::<f32>() / samples.len() as f32).sqrt())
            });
        self.glass.pulse.step(dt, fresh, listen);
        if self.open < 1. && (fresh.is_some() || !listen) {
            self.meter.rotate_left(1);
            self.meter[5] = fresh.map_or(0., |rms| rms.sqrt().min(0.65) / 0.65);
        }
        self.glass.phase += dt * self.glass.pulse.speed();
        let calendar_motion = self.calendar.tick(dt, mouse, self.shown == Page::Calendar);
        if let Some(reminder) = self.calendar.take_reminder() {
            self.cards.show("bell", reminder, 5.);
        }
        if let Some(version) = self.updates.tick() {
            self.cards
                .show("bell", format!("Обновление {version} · Настройки"), 5.);
        }
        match self.updates.status() {
            Status::Restarting => self.quit = true,
            Status::InstallFailed(_) if !self.download_error_shown => {
                self.cards.show("bell", "Ошибка обновления · Настройки", 5.);
                self.download_error_shown = true;
            }
            Status::Downloading => self.download_error_shown = false,
            _ => {}
        }
        let card_motion = self.cards.tick(dt);
        let goal = self.art.as_ref().map_or(glass::DEFAULT, |a| a.colors);
        for (c, target) in self.glass.colors.iter_mut().zip(goal) {
            for (v, t) in c.iter_mut().zip(target) {
                *v += (t - *v) * (1. - (-dt * 3.4).exp());
            }
        }
        let (w, h) = self.size();
        let (x, y) = mouse;
        self.glass.pulse.pointer(x, y, w, h, dt);
        self.linger = (self.linger - dt).max(0.);
        if x >= 0. && x < w && y >= 0. && y < h {
            let buttons = self.open == 0.
                && self.extras.controls()
                && (self.backend.ready || self.extras.karaoke());
            if buttons && self.extras.over_control(x, y) {
                self.hover = 0.;
            } else {
                self.hover += dt;
            }
            let delay = if buttons { 0.35 } else { 0.07 };
            if !self.folded && (self.hover >= delay || self.open > 0.1) {
                self.linger = 0.28;
            }
        } else {
            self.hover = 0.;
            self.folded = false;
        }
        let target = if mode == Mode::Desktop
            && (self.linger > 0.
                || self.pin
                || self.editing()
                || self.drag.is_some()
                || !self.backend.code.is_empty())
        {
            1.
        } else {
            0.
        };
        spring(&mut self.open, &mut self.velocity, target, dt);
        spring(
            &mut self.extra,
            &mut self.extra_v,
            if self.page != Page::Home { target } else { 0. },
            dt,
        );
        if self.open == 0. && self.extra == 0. && target == 0. {
            self.page = Page::Home;
            self.shown = Page::Home;
            self.fade = 0.;
        }
        if self.shown != self.page {
            self.fade = (self.fade - dt * 7.5).max(0.);
            if self.fade == 0. {
                self.shown = self.page;
                self.motion.rows.fill(0.);
            }
        } else if self.page != Page::Home {
            self.fade = (self.fade + dt * 4.8).min(1.);
        }
        let tab_target = TABS.iter().position(|t| t.0 == tab(self.page));
        let k = 1. - (-dt * 17.).exp();
        if let Some(i) = tab_target {
            let x = 10. + i as f32 * TAB_W;
            if self.tab_w < 1. {
                self.tab_x = x;
            }
            self.tab_x += (x - self.tab_x) * k;
            self.tab_w += (TAB_W - self.tab_w) * k;
        } else {
            self.tab_w *= 1. - k;
        }
        let show_volume =
            self.backend.ready && (volume_hover(x, y) || self.drag == Some(Drag::Volume));
        spring(
            &mut self.volume_open,
            &mut self.volume_speed,
            if show_volume { 1. } else { 0. },
            dt,
        );
        if self.shown == Page::Text && !self.lines.is_empty() {
            self.captions.tick(&self.lines, self.backend.position, dt);
        }
        if self.backend.wheel.is_empty() {
            self.motion.goal = self.motion.goal.clamp(0, 1);
        }
        let mut moving = self.motion.advance(
            dt,
            if self.open > 0.85 {
                mouse
            } else {
                (-999., -999.)
            },
            self.shown,
        );
        for (i, v) in self.motion.login.iter_mut().enumerate() {
            let over = if self.backend.code.is_empty() {
                i == 0 && (98.0..342.).contains(&x)
            } else {
                (x >= 300.) == (i == 1)
            };
            moving |= ease(
                v,
                !self.backend.ready && over && (68.0..130.).contains(&y),
                dt,
            );
        }
        moving |= ease(
            &mut self.motion.link,
            self.shown == Page::Text && x > 331. && (194.0..217.).contains(&y),
            dt,
        );
        moving |= ease(
            &mut self.motion.update,
            self.shown == Page::Settings
                && self.settings_info
                && update_at(x, y, self.updates.status()),
            dt,
        );
        if self.motion.change == 0. {
            self.last_art = None;
        }
        if self.open != target
            || self.extra_v != 0.
            || self.shown != self.page
            || (self.fade > 0. && self.fade < 1.)
            || self.volume_speed != 0.
            || self.drag.is_some()
            || moving
            || calendar_motion
            || discovering
            || card_motion
            || self.glass.pulse.moving()
            || self.shown == Page::Text && (listen || self.captions.moving())
        {
            10
        } else if reactive && listen {
            16
        } else if self.open > 0. || listen {
            33
        } else {
            48
        }
    }
    fn set_volume(&mut self, value: f32) {
        if !self.backend.ready || value == self.backend.volume {
            return;
        }
        let old = (self.backend.volume * 100.).round();
        self.backend.action(Action::Volume(value));
        let level = (self.backend.volume * 100.).round();
        if level != old {
            self.cards
                .show("volume", format!("Музыка · {level:.0}%"), 1.25);
        }
    }
    pub fn scroll(&mut self, d: i32) {
        let level = (self.backend.volume + 0.04 * d as f32).clamp(0., 1.);
        if self.backend.ready && volume_hover(self.mouse.0, self.mouse.1) {
            self.set_volume(level);
            return;
        }
        match self.shown {
            Page::Wave => self.motion.goal -= d,
            Page::Mixer => self.mixer.scroll(d),
            Page::Calendar if !self.calendar.editing() => {
                system::flip(&mut self.month, if d > 0 { 0. } else { 400. })
            }
            Page::Calendar => {}
            Page::Journal => self.journal.scroll(d),
            Page::Discover => self.discover.scroll(d),
            Page::Lists => {
                self.list_at = self
                    .list_at
                    .saturating_add_signed(-d as isize)
                    .min(self.backend.playlists.len().saturating_sub(5))
            }
            Page::Text => self.captions.scroll(d),
            Page::Queue => {
                self.queue_at = self
                    .queue_at
                    .saturating_add_signed(-(d as isize))
                    .min(self.queue_limit())
            }
            Page::Tracks => {
                self.track_at = self
                    .track_at
                    .saturating_add_signed(-d as isize)
                    .min(self.backend.tracks.len().saturating_sub(5))
            }
            _ => self.set_volume(level),
        }
    }
    pub fn drag(&mut self, x: f32, y: f32) {
        match self.drag {
            Some(Drag::Color { hue }) => self.calendar.drag_color(hue, x, y),
            Some(Drag::System) => self.mixer.drag(x),
            Some(Drag::Seek) => self.seek = fraction(x, 64., 312.) * self.backend.duration,
            Some(Drag::Fill) => {
                self.glass.fill = fraction(x, FILL_X, FILL_W);
                self.glass.pulse.preview();
            }
            Some(Drag::Volume) => self.set_volume(volume(x)),
            None => {}
        }
    }
    pub fn release(&mut self) {
        match self.drag.take() {
            Some(Drag::System) => self.mixer.release(),
            Some(Drag::Seek) => self.backend.action(Action::Seek(self.seek)),
            Some(Drag::Fill) => {
                let path = prefs();
                self.save_error =
                    crate::player::write_atomic(&path, self.glass.fill.to_string().as_bytes())
                        .is_err();
            }
            _ => {}
        }
    }
    pub fn click(&mut self, x: f32, y: f32) -> bool {
        let (w, h) = self.size();
        self.glass.pulse.press(x, y, w, h);
        if self.open == 0. && self.extras.compact_click(x, y, &mut self.backend) {
            self.hover = 0.;
            return false;
        }
        if self.open < 0.92 {
            self.reveal();
            return false;
        }
        if let Some(tool) = tool_at(x, y) {
            match tool {
                0 => {
                    if let Some(song) = &self.song {
                        let at = self.backend.position;
                        if self.journal.save_moment(song, at) {
                            self.cards.show(
                                "bookmark",
                                format!("Момент отмечен · {}", clock(at)),
                                1.8,
                            );
                        } else {
                            self.cards.show(
                                "bookmark",
                                "Не удалось отметить. Откройте журнал",
                                3.5,
                            );
                        }
                    }
                }
                1 => {
                    if self.song.is_some() {
                        self.motion.heart = 1.;
                        self.motion.adding = !self.backend.liked;
                        self.backend.action(Action::Like);
                    }
                }
                2 => {
                    self.page = Page::Home;
                    self.pin = false;
                    self.folded = true;
                    self.linger = 0.;
                }
                3 => self.pin = !self.pin,
                _ => self.settings(),
            }
        } else if (42.0..64.).contains(&y)
            && (74.0..self.artist_end).contains(&x)
            && self.backend.ready
        {
            let nested = self.page == Page::Discover;
            if self
                .song
                .as_ref()
                .is_some_and(|t| self.discover.performers(t, nested))
            {
                if !nested {
                    self.discover_back = self.page;
                }
                self.page = Page::Discover;
            }
        } else if let Some(i) = tab_at(x, y) {
            let page = TABS[i].0;
            if enabled(page, self.backend.ready) {
                self.page = if self.page == page { Page::Home } else { page };
                if self.page == Page::Lists && self.backend.playlists.is_empty() {
                    self.backend.action(Action::Refresh);
                }
                if self.page == Page::Text && self.lines.is_empty() && self.notice != "Ищем текст…"
                {
                    self.requested = false;
                }
                if self.page == Page::Queue {
                    self.queue_at = self.queue_home();
                }
                if self.page == Page::Journal {
                    self.journal.home();
                }
            }
        } else if y >= 194. && self.shown == self.page && self.fade > 0.45 && self.extra > 0.9 {
            if (discover::ARTIST_X..426.).contains(&x) && self.backend.ready {
                let track = row(y).and_then(|i| match self.page {
                    Page::Tracks => self.backend.tracks.get(self.track_at + i),
                    Page::Queue => self.backend.queue().get(self.queue_at + i),
                    _ => None,
                });
                if track.is_some_and(|t| self.discover.performers(t, false)) {
                    self.discover_back = self.page;
                    self.page = Page::Discover;
                    return false;
                }
            }
            match self.page {
                Page::Wave => {
                    if let Some(i) = wheel_row(y, self.motion.wheel) {
                        let index = wheel_index(i, self.backend.wheel.len());
                        let action = match index {
                            -1 => Action::ResetWave,
                            0 => {
                                self.motion.shake = 1.;
                                Action::Shake
                            }
                            1 => Action::TrackWave,
                            2 => Action::ArtistWave,
                            n if n >= 3 && !self.backend.wheel.is_empty() => {
                                Action::Wheel((n - 3) as usize)
                            }
                            _ => return false,
                        };
                        self.motion.goal = i;
                        self.motion.pulse = 1.;
                        self.backend.action(action);
                    }
                }
                Page::Mixer => {
                    if self.mixer.click(x, y) {
                        self.drag = Some(Drag::System);
                    }
                }
                Page::Calendar => {
                    self.drag = self
                        .calendar
                        .click(&mut self.month, x, y)
                        .map(|hue| Drag::Color { hue });
                    if let Some(day) = self.calendar.take_music_day() {
                        self.journal.open_day(day);
                        self.page = Page::Journal;
                    }
                }
                Page::Journal => {
                    if let Some((id, at)) = self.journal.click(x, y) {
                        self.backend.replay(&id, at);
                    }
                }
                Page::Settings => {
                    if (199.0..235.).contains(&y) && (244.0..416.).contains(&x) {
                        self.settings_info = !self.settings_info;
                    } else if (427.0..469.).contains(&y) {
                        if x < 191. {
                            self.mode = Some(Mode::Pass);
                        } else if x < 322. {
                            if self.backend.ready {
                                self.backend.action(Action::Logout);
                                self.thumbnails.clear();
                                self.page = Page::Home;
                                self.pin = false;
                            }
                        } else {
                            self.quit = true;
                        }
                    } else if self.settings_info {
                        if update_at(x, y, self.updates.status()) {
                            self.update_click();
                        }
                    } else if let Some(i) = effect_at(x, y) {
                        self.appearance(i as u32);
                        self.preview_effect();
                    } else if (y - FILL_Y).abs() <= 15.
                        && (FILL_X - 8.0..FILL_X + FILL_W + 8.).contains(&x)
                    {
                        self.drag = Some(Drag::Fill);
                    } else {
                        self.extras.settings_click(x, y);
                    }
                }
                Page::Discover => {
                    if !self.discover.click(x, y, &mut self.backend) {
                        self.page = self.discover_back;
                    }
                }
                Page::Lists => {
                    if search_at(x, y) {
                        self.discover_back = Page::Lists;
                        self.discover.open();
                        self.page = Page::Discover;
                    } else if header_action_at(x, y) {
                        self.backend.action(Action::Refresh);
                        self.list_at = 0;
                        self.thumbnails.clear();
                    } else if let Some(i) = row(y)
                        .map(|i| i + self.list_at)
                        .filter(|&i| i < self.backend.playlists.len())
                    {
                        self.backend.action(Action::Playlist(i));
                        self.track_at = 0;
                        self.page = Page::Tracks;
                    }
                }
                Page::Tracks => {
                    if header_action_at(x, y) && can_mix(&self.backend) {
                        self.backend.action(Action::MixPlaylist);
                        self.motion.shuffle = 1.;
                    } else if tracks_back_at(x, y) {
                        self.page = Page::Lists;
                    } else if let Some(i) = row(y)
                        .map(|i| i + self.track_at)
                        .filter(|&i| i < self.backend.tracks.len())
                    {
                        self.backend.action(Action::PlayTrack(i));
                    }
                }
                Page::Queue => {
                    if header_action_at(x, y) {
                        self.queue_at = self.queue_home();
                    } else if let Some(action) = self.queue_action(y) {
                        self.backend.action(action);
                    }
                }
                Page::Text => {
                    if y < 217. && x > 331. && has_red() {
                        link(w!("https://lrc.red"));
                    } else if let Some(sec) = self.captions.seek(&self.lines, y) {
                        self.backend.action(Action::Seek(sec));
                    }
                }
                _ => {}
            }
        } else if !self.backend.ready {
            if (68.0..130.0).contains(&y) {
                if self.backend.code.is_empty() {
                    self.backend.action(Action::Login);
                    self.reveal();
                } else if x < 300. {
                    link(w!("https://ya.ru/device"));
                } else {
                    self.backend.action(Action::Logout);
                }
            }
        } else if (66.0..92.0).contains(&y) && self.backend.duration > 0. {
            self.drag = Some(Drag::Seek);
        } else if volume_hover(x, y) && y >= 114. && self.volume_open > 0.55 {
            self.drag = Some(Drag::Volume);
        } else {
            match transport_at(x, y) {
                Some(0) => {
                    self.backend.action(Action::Wave);
                    self.motion.pulse = 1.;
                    self.page = Page::Wave;
                }
                Some(1) => {
                    self.page = if self.page == Page::Wave {
                        Page::Home
                    } else {
                        Page::Wave
                    };
                }
                Some(2) if self.backend.can_shuffle() => {
                    self.backend.action(Action::Shuffle);
                    self.motion.shuffle = 1.;
                    let text = if self.backend.shuffle_on() {
                        "Треки вперемешку"
                    } else {
                        "Треки по порядку"
                    };
                    self.cards.show(SHUFFLE, text, 1.25);
                }
                Some(3) => self.backend.action(Action::Prev),
                Some(4) => self.backend.action(Action::Toggle),
                Some(5) => self.backend.action(Action::Next),
                Some(6) if !self.backend.id.is_empty() => {
                    self.backend.action(Action::Repeat);
                    self.motion.repeat = 1.;
                    let text = match self.backend.repeat() {
                        Repeat::Off => "Повтор выключен",
                        Repeat::All => "Повтор плейлиста",
                        Repeat::One => "Повтор трека",
                    };
                    self.cards.show("repeat", text, 1.25);
                }
                _ => {}
            }
        }
        self.drag(x, y);
        self.drag.is_some()
    }
    pub fn paint(&mut self, buf: &mut Pixmap, s: f32, mode: Mode, light: [bool; 2]) {
        self.glass.draw(buf, s, light);
        let anim = &self.motion;
        let shake = anim.shake * (anim.shake * std::f32::consts::TAU * 4.).sin() * 6.;
        let pulse = (anim.pulse * std::f32::consts::PI).sin();
        let (w, _) = self.size();
        let o = self.open.clamp(0., 1.);
        let b = &self.backend;
        let browsing = self.shown == Page::Queue && self.queue_at != self.queue_home();
        let mut c = Canvas {
            buf,
            scale: s,
            fonts: &mut self.fonts,
            opacity: 1.,
            light: light[0],
        };
        if o < 0.25 && !self.cards.queue.is_empty() {
            c.opacity = 1. - 4. * o;
            self.cards
                .paint(&mut c, 12., self.extras.size().1 + 10., w - 24., true);
            c.opacity = 1.;
        }
        self.artist_end = 0.;
        if o == 0. && self.extras.overlay(&mut c, b, &self.lines, &self.notice) {
            return;
        }
        let title = self
            .song
            .as_ref()
            .map_or("Pulse Island", |t| t.title.as_str());
        let sub = if !b.message.is_empty() {
            b.message.as_str()
        } else if !b.ready {
            "Яндекс Музыка"
        } else {
            self.song
                .as_ref()
                .map_or("Выберите музыку", |t| t.artists.as_str())
        };
        let shift = anim.change * anim.change;
        let z = anim.cover * 2. * o - 2. * shift;
        let (ax, ay, sz) = (6. + 11. * o - z, 6. + 7. * o - z, 28. + 20. * o + 2. * z);
        if self.last_art.is_some() {
            c.opacity = shift;
            c.art(self.last_art.as_ref(), ax, ay, sz);
        }
        c.opacity = (1. - shift) * (1. - anim.art * anim.art);
        c.art(self.art.as_ref(), ax, ay, sz);
        c.opacity = 1. - shift;
        let tx = 42. + 36. * o + shift * 12.;
        c.text(
            1,
            14. + 4. * o,
            title,
            tx,
            20. + 7. * o,
            (w - 88.).min(if self.song.is_some() { 251. } else { 321. }) - tx,
            WHITE,
        );
        c.opacity = 1.;
        if o < 0.25 {
            c.opacity = 1. - 4. * o;
            let status = if !b.ready {
                "Вход".into()
            } else {
                clock(b.position)
            };
            c.center(1, 12., &status, w - 84., 20., 46., SOFT);
            for (i, &v) in self.meter.iter().enumerate() {
                let h = 3. + v * 16.;
                c.pill(
                    w - 33. + i as f32 * 4.,
                    20. - h * 0.5,
                    2.4,
                    h,
                    if mode == Mode::Pass { SOFT } else { WHITE },
                );
            }
            if mode == Mode::Pass && self.cards.queue.is_empty() {
                c.pill(w / 2. - 15., 36., 30., 1.5, SOFT);
            }
        }
        if o < 0.25 {
            return;
        }
        c.opacity = fraction(o, 0.25, 0.69);
        let alpha = c.opacity;
        if self.cards.queue.is_empty() {
            c.opacity *= 1. - shift;
            let sub = if self.song.is_some() && anim.tools[0] > 0.94 {
                "Отметить момент в журнале"
            } else if b.ready && b.message.is_empty() {
                anim.mode_hint(b, self.shown).unwrap_or(sub)
            } else {
                sub
            };
            let artist = self
                .song
                .as_ref()
                .filter(|t| b.ready && b.message.is_empty() && t.artists == sub)
                .and_then(|t| discover::artist_icon(t, None));
            if let Some(icon) = artist {
                self.artist_end = (tx + c.width(0, 14., sub)).min(399.) + 19.;
                let over = (74.0..self.artist_end).contains(&self.mouse.0)
                    && (42.0..64.).contains(&self.mouse.1);
                let ink = if over { WHITE } else { SOFT };
                c.text(0, 14., sub, tx, 50., 399. - tx, ink);
                let arrow = if icon == "people" {
                    "\u{e70d}"
                } else {
                    "\u{e76c}"
                };
                c.icon(arrow, self.artist_end - 9., 50., 9., ink);
            } else {
                c.text(0, 14., sub, tx, 50., 418. - tx, SOFT);
            }
            c.opacity = alpha;
        } else {
            self.cards.paint(&mut c, 76., 52., w - 94., false);
        }
        for (i, x) in TOOLS.into_iter().enumerate() {
            if i >= 2 || self.song.is_some() {
                c.glow(x - 15., 12., 30., 30., anim.tools[i] * 0.75);
            }
        }
        if self.song.is_some() {
            c.icon("bookmark", TOOLS[0], 27., 17. + 2. * anim.tools[0], SOFT);
            anim.paint_heart(&mut c, b.liked);
        }
        c.icon("\u{e70e}", TOOLS[2], 27., 14., SOFT);
        c.icon(
            if self.pin { "\u{e77a}" } else { "\u{e718}" },
            TOOLS[3],
            27.,
            16.,
            if self.pin { WHITE } else { SOFT },
        );
        if self.page == Page::Settings {
            c.pill(399., 12., 30., 30., FOG);
        }
        c.icon("\u{e713}", TOOLS[4], 27., 18., WHITE);
        let accent = if c.light { 0xff1657bd } else { 0xffffd840 };
        if self.updates.has_offer() {
            c.pill(421., 12., 7., 7., accent);
        }
        if !b.ready {
            if b.code.is_empty() {
                let z = anim.login[0] * 2.;
                c.pill(98. - z, 78. - z, 244. + 2. * z, 44. + 2. * z, WHITE);
                c.center(1, 15., "Войти через Яндекс ID", 98., 100., 244., INK);
            } else {
                c.pill(20., 77., 272., 44., HOT);
                c.glow(20., 77., 272., 44., anim.login[0]);
                c.glow(303., 77., 105., 44., anim.login[1]);
                c.center(
                    1,
                    16.,
                    &format!("ya.ru/device    {}", b.code),
                    20.,
                    99.,
                    272.,
                    WHITE,
                );
                c.center(0, 14., "Отмена", 303., 99., 105., SOFT);
            }
        } else {
            let pos = if self.drag == Some(Drag::Seek) {
                self.seek
            } else {
                b.position
            };
            c.center(0, 13., &clock(pos), 12., 79., 46., SOFT);
            c.center(0, 13., &clock(b.duration), 382., 79., 46., SOFT);
            bar(&mut c, 64., 79., 312., pos / b.duration.max(1.), anim.seek);
            let z = anim.transport[0] + 2. * pulse;
            let ink = if b.wave { INK } else { WHITE };
            c.pill(
                13.,
                99. - z,
                90.,
                34. + 2. * z,
                if b.wave { WHITE } else { FOG },
            );
            c.glow(13., 99., 90., 34., anim.transport[0] * 0.6);
            c.center(1, 13., "Волна", 13. + shake * 0.5, 116., 62., ink);
            c.opacity *= 0.28;
            c.pill(75., 108., 1., 16., ink);
            c.opacity = alpha;
            c.glow(77., 104., 24., 24., anim.transport[1]);
            c.icon(
                if self.page == Page::Wave {
                    "\u{e70e}"
                } else {
                    "\u{e70d}"
                },
                89.,
                116.,
                11. + 2. * anim.transport[1],
                ink,
            );
            anim.paint_modes(&mut c, b, accent);
            for (i, x, glyph) in [(3, 168., "\u{e892}"), (5, 272., "\u{e893}")] {
                c.glow(x - 19., 97., 38., 38., 0.65 * anim.transport[i]);
                c.icon(glyph, x, 116., 19. + 2. * anim.transport[i], WHITE);
            }
            let grow = 2. * anim.transport[4];
            c.pill(
                198. - grow,
                94. - grow,
                44. + 2. * grow,
                44. + 2. * grow,
                WHITE,
            );
            if b.playing {
                c.pill(213., 108., 5., 16., INK);
                c.pill(222., 108., 5., 16., INK);
            } else {
                c.icon("\u{e768}", 221., 116., 18., INK);
            }
            let v = self.volume_open.clamp(0., 1.);
            let level_y = 116. - 10. * v;
            c.icon(
                if b.volume < 0.001 {
                    "\u{e74f}"
                } else {
                    "\u{e767}"
                },
                362.,
                level_y,
                17.,
                WHITE,
            );
            c.center(
                1,
                13.,
                &format!("{:.0}%", b.volume * 100.),
                374.,
                level_y,
                46.,
                SOFT,
            );
            if v > 0.01 {
                c.opacity = alpha * v;
                bar(&mut c, VOLUME_X, 126., VOLUME_W, b.volume, v);
            }
            c.opacity = alpha;
        }
        c.pill(10., 149., 420., 37., FOG);
        if self.tab_w > 4. {
            c.pill(
                self.tab_x + (TAB_W - self.tab_w) / 2. + 2.,
                151.,
                self.tab_w - 4.,
                33.,
                HOT,
            );
        }
        for (i, (page, icon, label)) in TABS.into_iter().enumerate() {
            let x = 10. + i as f32 * TAB_W;
            let available = enabled(page, b.ready);
            let active = page == tab(self.page);
            if available && !active {
                c.glow(x + 2., 151., TAB_W - 4., 33., anim.tabs[i] * 0.7);
            }
            let ink = if active {
                WHITE
            } else if available {
                SOFT
            } else {
                SUB
            };
            if anim.hint == Some(i) && (0.32..1.65).contains(&anim.dwell) {
                c.center(1, 11., label, x + 1., 167.5, TAB_W - 2., ink);
            } else {
                c.icon(icon, x + TAB_W / 2., 167.5, 19. + anim.tabs[i], ink);
            }
        }
        if self.extra <= 0.05 || self.fade <= 0.01 {
            return;
        }
        c.opacity = self.extra.clamp(0., 1.) * self.fade * self.fade * (3. - 2. * self.fade);
        c.light = light[1];
        match self.shown {
            Page::Wave => {
                let alpha = c.opacity;
                let center = anim.wheel.round() as i32;
                for i in center - 3..=center + 3 {
                    let d = i as f32 - anim.wheel;
                    let y = WHEEL_Y + d * STEP;
                    let f = ((2.51 - d.abs()) * 1.9).clamp(0., 1.);
                    if f <= 0. {
                        continue;
                    }
                    let idx = wheel_index(i, b.wheel.len());
                    let (name, sub, glyph, art) = match idx {
                        -1 => ("Моя волна", "Все рекомендации", "\u{e8d6}", None),
                        0 => ("Встряхнуть Мою волну", "", SHUFFLE, None),
                        1 => (
                            "По треку",
                            self.song
                                .as_ref()
                                .map_or("Выберите трек", |t| t.title.as_str()),
                            "\u{e8d6}",
                            self.art.as_ref(),
                        ),
                        2 => (
                            "По артисту",
                            self.song
                                .as_ref()
                                .map_or("Выберите трек", |t| t.artists.as_str()),
                            "\u{e77b}",
                            None,
                        ),
                        n if n >= 3 && !b.wheel.is_empty() => {
                            let item = &b.wheel[(n - 3) as usize];
                            let art = item
                                .cover
                                .as_ref()
                                .and_then(|uri| self.thumbnails.get(uri))
                                .and_then(Option::as_ref);
                            (
                                item.name.as_str(),
                                item.description.as_str(),
                                "\u{e93c}",
                                art,
                            )
                        }
                        _ => continue,
                    };
                    let focus = (1. - d.abs()).max(0.);
                    let hover = anim.rows[i.rem_euclid(6) as usize];
                    let x = 22. + d * d * 6. + if idx == 0 { shake } else { 0. };
                    c.opacity = alpha * f * (0.78 + 0.22 * focus.max(hover));
                    c.glow(13., y - 24., 413., 48., 0.28 * focus + 0.64 * hover);
                    let size = 34. + 6. * focus + 2. * hover;
                    if let Some(art) = art {
                        let sticker = idx >= 3 && !b.wheel[(idx - 3) as usize].round;
                        c.picture(art, x, y - size / 2., size, sticker);
                    } else {
                        c.pill(
                            x,
                            y - size / 2.,
                            size,
                            size,
                            if idx == 0 { 0xffffd840 } else { FOG },
                        );
                        c.icon(
                            glyph,
                            x + size / 2.,
                            y,
                            18. + 2. * focus,
                            if idx == 0 { 0xff201a14 } else { WHITE },
                        );
                    }
                    let tx = x + 53.;
                    let color = if idx == 0 && !c.light {
                        0xffffe66a
                    } else {
                        WHITE
                    };
                    c.text(
                        1,
                        15. + focus,
                        name,
                        tx,
                        if sub.is_empty() { y } else { y - 9. },
                        404. - tx,
                        color,
                    );
                    if !sub.is_empty() {
                        c.text(0, 13., sub, tx, y + 10., 404. - tx, SOFT);
                    }
                }
            }
            Page::Discover => self.discover.paint(&mut c, b, &self.thumbnails),
            Page::Mixer => self.mixer.paint(&mut c, &anim.rows),
            Page::Calendar => {
                if !self.calendar.editing() {
                    for (i, (x, w)) in [(28., 36.), (84., 272.), (376., 36.)]
                        .into_iter()
                        .enumerate()
                    {
                        c.glow(x, 202., w, 36., anim.footer[i] * 0.56);
                    }
                }
                self.calendar.paint(&mut c, self.month, &self.journal);
            }
            Page::Journal => self.journal.paint(&mut c),
            Page::Settings => {
                let (title, switch) = if self.settings_info {
                    (
                        concat!("Pulse Island ", env!("CARGO_PKG_VERSION")),
                        "К оформлению",
                    )
                } else {
                    ("Жидкое стекло", "Обновления и клавиши")
                };
                c.text(1, 18., title, 24., 217., 212., WHITE);
                c.pill(244., 201., 172., 32., FOG);
                c.glow(244., 201., 172., 32., anim.details * 0.7);
                c.center(1, 13., switch, 244., 217., 172., WHITE);
                if self.settings_info {
                    paint_updates(&mut c, self.updates.status(), anim.update);
                    c.pill(24., 306., 392., 1., FOG);
                    c.text(1, 15., "Discord", 24., 324., 86., WHITE);
                    c.text(0, 14., self.rpc.status(), 114., 324., 302., SOFT);
                    for (y, key, label, ok) in [
                        (354., "Ctrl + Alt + I", "Пропуск кликов", self.hotkey),
                        (
                            389.,
                            "Ctrl + Alt + P",
                            "Пауза и продолжение",
                            self.pause_key,
                        ),
                    ] {
                        c.text(0, 14., label, 24., y, 242., SOFT);
                        c.pill(284., y - 14., 132., 28., FOG);
                        c.center(
                            1,
                            13.,
                            if ok { key } else { "Занято" },
                            284.,
                            y,
                            132.,
                            WHITE,
                        );
                    }
                } else {
                    c.text(1, 13., "Анимация", 24., EFFECT_Y, 74., WHITE);
                    for (i, label) in EFFECTS.into_iter().enumerate() {
                        let x = EFFECT_X[i] + 1.;
                        let w = EFFECT_X[i + 1] - x - 1.;
                        let active = self.glass.pulse.effect == i as u32;
                        let (fill, ink) = if active { (WHITE, INK) } else { (FOG, WHITE) };
                        c.pill(x, EFFECT_Y - 12., w, 24., fill);
                        if !active {
                            c.glow(x, EFFECT_Y - 12., w, 24., anim.rows[i] * 0.7);
                        }
                        c.center(1, 13., label, x, EFFECT_Y, w, ink);
                    }
                    c.text(0, 13., "Площадь цвета обложки", 24., FILL_Y, 168., SOFT);
                    bar(&mut c, FILL_X, FILL_Y, FILL_W, self.glass.fill, 1.);
                    c.center(
                        1,
                        13.,
                        &format!("{:.0}%", self.glass.fill * 100.),
                        368.,
                        FILL_Y,
                        48.,
                        WHITE,
                    );
                    self.extras.settings(&mut c);
                }
                for (i, (x, w, t)) in [
                    (18., 171., "Пропускать клики"),
                    (194., 123., "Выйти из ID"),
                    (322., 100., "Закрыть"),
                ]
                .into_iter()
                .enumerate()
                {
                    c.pill(x, 428., w, 38., FOG);
                    c.glow(x, 428., w, 38., anim.footer[i] * 0.7);
                    c.center(
                        1,
                        13.,
                        t,
                        x,
                        447.,
                        w,
                        if x == 194. && !b.ready { SUB } else { WHITE },
                    );
                }
                let effect_error = self.effect_save_error && !self.settings_info;
                if self.save_error || effect_error {
                    c.center(
                        0,
                        12.,
                        if effect_error {
                            "Анимация не сохранена. Смените режим и верните нужный"
                        } else {
                            "Не удалось сохранить настройки"
                        },
                        25.,
                        416.,
                        390.,
                        WHITE,
                    );
                }
            }
            Page::Lists | Page::Tracks | Page::Queue => {
                let lists = self.shown == Page::Lists;
                let queue = self.shown == Page::Queue;
                let (offset, count) = if lists {
                    (self.list_at, b.playlists.len())
                } else if queue {
                    (self.queue_at, b.queue().len())
                } else {
                    (self.track_at, b.tracks.len())
                };
                if lists {
                    c.text(1, 18., "Мои плейлисты", 24., 214., 158., WHITE);
                    c.pill(187., 199., 101., 31., FOG);
                    c.glow(187., 199., 101., 31., anim.search);
                    c.icon("search", 209., 214., 16. + anim.search, WHITE);
                    c.text(1, 13., "Поиск", 225., 214., 59., WHITE);
                    c.pill(295., 199., 121., 31., FOG);
                    c.glow(295., 199., 121., 31., anim.action);
                    c.icon("\u{e72c}", 313., 214., 14., WHITE);
                    c.text(1, 13., "Обновить", 329., 214., 82., WHITE);
                } else if queue {
                    c.text(1, 18., "Очередь", 24., 214., 92., WHITE);
                    let width = if browsing { 160. } else { 294. };
                    c.text(0, 14., b.queue_title(), 122., 214., width, SOFT);
                    if browsing {
                        c.pill(295., 199., 121., 31., FOG);
                        c.glow(295., 199., 121., 31., anim.action);
                        c.center(1, 13., "К текущему", 295., 214., 121., WHITE);
                    }
                } else {
                    c.pill(18., 199., 31., 31., FOG);
                    c.glow(18., 199., 31., 31., anim.action);
                    c.icon("\u{e72b}", 33., 214., 15., WHITE);
                    let name = b
                        .opened
                        .and_then(|i| b.playlists.get(i))
                        .map_or("Плейлист", String::as_str);
                    let count = count.to_string();
                    let width = c.width(0, 14., &count);
                    c.text(1, 17., name, 61., 214., 212. - width, WHITE);
                    c.text(0, 14., &count, 283. - width, 214., width, SOFT);
                    let enabled = can_mix(b);
                    let ink = if enabled { WHITE } else { SUB };
                    c.pill(295., 199., 121., 31., FOG);
                    if enabled {
                        c.glow(295., 199., 121., 31., anim.mix);
                    }
                    c.icon(SHUFFLE, 311., 214., 16., ink);
                    c.center(1, 13., "Перемешать", 322., 214., 88., ink);
                }
                if count == 0 {
                    let t = if queue {
                        "Очередь пока пуста"
                    } else if b.loading_list {
                        "Загружаем треки…"
                    } else if !b.message.is_empty() {
                        &b.message
                    } else {
                        "Здесь пока нет музыки"
                    };
                    c.center(0, 15., t, 22., 336., 396., SOFT);
                }
                for i in offset..(offset + 5).min(count) {
                    let y = 260. + (i - offset) as f32 * 48.;
                    let hover = anim.rows[i - offset];
                    let alpha = c.opacity;
                    let track = if lists {
                        None
                    } else if queue {
                        b.queue().get(i)
                    } else {
                        b.tracks.get(i)
                    };
                    let on = if lists {
                        b.current_list == Some(i)
                    } else if queue {
                        i == b.queue_index()
                    } else {
                        b.current_list == b.opened && track.is_some_and(|t| t.id == b.id)
                    };
                    c.glow(
                        14.,
                        y - 22.,
                        412.,
                        44.,
                        if on {
                            0.73 + 0.27 * hover
                        } else {
                            0.64 * hover
                        },
                    );
                    let art = if lists {
                        b.covers.get(i).and_then(Option::as_ref)
                    } else {
                        track.and_then(|t| t.cover.as_ref())
                    }
                    .and_then(|uri| self.thumbnails.get(uri))
                    .and_then(Option::as_ref);
                    let art = if queue && on {
                        self.art.as_ref().or(art)
                    } else {
                        art
                    };
                    if art.is_some() {
                        c.art(art, 24. - hover, y - 18. - hover, 36. + 2. * hover);
                    } else if lists && i == 0 {
                        c.pill(24., y - 18., 36., 36., FOG);
                        c.icon(HEART, 42., y, 17., WHITE);
                    } else {
                        c.pill(24., y - 18., 36., 36., FOG);
                        if lists {
                            c.center(
                                1,
                                16.,
                                &b.playlists[i].chars().take(1).collect::<String>(),
                                24.,
                                y,
                                36.,
                                WHITE,
                            );
                        } else {
                            c.center(1, 13., &(i + 1).to_string(), 24., y, 36., SOFT);
                        }
                    }
                    let artist = track.and_then(|t| discover::artist_icon(t, None));
                    let reserve = if artist.is_some() { 42. } else { 0. };
                    if let Some(icon) = artist {
                        let over = self.mouse.0 >= discover::ARTIST_X;
                        discover::artist_button(&mut c, icon, y, if over { hover } else { 0. });
                    }
                    let width = if on { 252. } else { 336. } - reserve;
                    if let Some(t) = track {
                        c.text(1, 15., &t.title, 72., y - 9., width, WHITE);
                        let time = !on && hover > 0.1;
                        c.text(
                            0,
                            13.,
                            &t.artists,
                            72.,
                            y + 10.,
                            if time { 276. - reserve } else { width },
                            SOFT,
                        );
                        if time {
                            c.opacity = alpha * hover;
                            c.center(
                                0,
                                13.,
                                &clock(t.duration_ms as f32 / 1000.),
                                356. - reserve,
                                y + 10.,
                                56.,
                                SOFT,
                            );
                        }
                    } else {
                        c.text(1, 16., &b.playlists[i], 72., y, width, WHITE);
                    }
                    if on {
                        c.center(
                            1,
                            12.,
                            if b.playing {
                                "Играет"
                            } else {
                                "На паузе"
                            },
                            332. - reserve,
                            y,
                            80.,
                            WHITE,
                        );
                    }
                    c.opacity = alpha;
                }
                if count > 5 {
                    let k = 231. / count as f32;
                    c.pill(428., 239. + k * offset as f32, 2.5, (5. * k).max(4.), SOFT);
                }
            }
            Page::Text => {
                if has_red() {
                    c.glow(340., 194., 75., 22., anim.link);
                    c.center(0, 12., "lrc.red", 340., 205., 75., SOFT);
                }
                if self.lines.is_empty() {
                    c.center(
                        0,
                        15.,
                        if self.song.is_none() {
                            "Выберите трек"
                        } else {
                            &self.notice
                        },
                        19.,
                        336.,
                        402.,
                        SOFT,
                    );
                } else {
                    self.captions.paint(&mut c, &self.lines, self.mouse);
                }
            }
            Page::Home => {}
        }
    }
}
fn paint_updates(c: &mut Canvas, status: &Status, hover: f32) {
    let download;
    let (label, hint) = match status {
        Status::Idle | Status::Checking => (
            if matches!(status, Status::Checking) {
                "Проверяем…"
            } else {
                "Проверить"
            },
            "Автоматическая проверка при запуске и во время работы",
        ),
        Status::Current => ("Проверить", "Установлена последняя версия Pulse Island"),
        Status::Failed => (
            "Повторить",
            "Не удалось проверить обновления. Попробуйте позже",
        ),
        Status::Available(version) => {
            download = format!("Обновить до {version}");
            (
                download.as_str(),
                "После подтверждения плеер обновится и перезапустится",
            )
        }
        Status::Downloading => (
            "Загружаем…",
            "Проверим файл перед перезапуском. Не закрывайте плеер",
        ),
        Status::Restarting => ("Перезапуск…", "Обновление установлено"),
        Status::InstallFailed(message) => ("Повторить", *message),
    };
    c.text(1, 14., "Обновления на GitHub", 24., UPDATE_Y, 212., WHITE);
    c.text(0, 12., hint, 24., 290., 392., SOFT);
    c.pill(244., UPDATE_Y - 16., 172., 32., HOT);
    let ink = if status.busy() {
        SUB
    } else {
        c.glow(244., UPDATE_Y - 16., 172., 32., hover * 0.7);
        WHITE
    };
    c.center(1, 13., label, 244., UPDATE_Y, 172., ink);
}
fn media_action(key: u16, playing: bool) -> Option<Action> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
    match key {
        VK_MEDIA_PLAY_PAUSE => Some(Action::Toggle),
        VK_PLAY if !playing => Some(Action::Toggle),
        VK_PAUSE | VK_MEDIA_STOP if playing => Some(Action::Toggle),
        VK_MEDIA_NEXT_TRACK => Some(Action::Next),
        VK_MEDIA_PREV_TRACK => Some(Action::Prev),
        _ => None,
    }
}
fn has_red() -> bool {
    std::env::var_os("PULSE_ISLAND_LYRICS_CONTACT").is_some()
}
fn bar(c: &mut Canvas, x: f32, y: f32, w: f32, val: f32, handle: f32) {
    let filled = w * val.clamp(0., 1.);
    c.pill(x, y - 2., w, 4., HOT);
    c.pill(x, y - 2., filled, 4., WHITE);
    if handle > 0. {
        let r = 4.5 * handle;
        c.pill(x + filled - r, y - r, 2. * r, 2. * r, WHITE);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tab_edges_and_signed_out_navigation_match_the_strip() {
        assert_eq!(tab_at(9.9, 167.), None);
        assert_eq!(tab_at(430., 167.), None);
        assert_eq!(tab_at(220., 186.), None);
        assert_eq!(tab_at(79.9, 149.), Some(0));
        assert_eq!(tab_at(80., 149.), Some(1));
        let mut app = Island::with_backend(false, false, Backend::default(), 0.5);
        app.open = 1.;
        app.click(185., 167.);
        assert!(app.page == Page::Home);
        app.click(255., 167.);
        assert!(app.page == Page::Mixer);
        app.click(325., 167.);
        assert!(app.page == Page::Calendar);
        app.click(395., 167.);
        assert!(app.page == Page::Journal);
        app.click(395., 167.);
        assert!(app.page == Page::Home);
    }
    fn tracks() -> Vec<Track> {
        [
            "Утро",
            "Дорога",
            "Высота",
            "Огни",
            "Ветер",
            "Огни",
            "Север",
            "Море",
            "Вечер",
            "Город",
            "Возвращение",
        ]
        .into_iter()
        .map(|title| {
            yamusic_core::api::parse_track(&serde_json::json!({
                "id": title, "title": title, "artists": [{"id": "1", "name": "Маяк"}],
                "durationMs": 180000
            }))
            .unwrap()
        })
        .collect()
    }
    #[test]
    fn search_and_artist_keep_player_and_return_to_their_entry_page() {
        let mut app = Island::with_backend(false, false, Backend::default(), 0.5);
        app.backend.test_queue(tracks(), 2);
        app.open = 1.;
        app.pin = true;
        app.click(44., 167.);
        for _ in 0..50 {
            app.tick(0.016, (236., 214.), Mode::Desktop);
        }
        app.click(236., 214.);
        assert!(app.page == Page::Discover && app.editing());
        for _ in 0..50 {
            app.tick(0.016, (236., 214.), Mode::Desktop);
        }
        app.click(33., 214.);
        assert!(app.page == Page::Lists && !app.editing());
        app.click(185., 167.);
        for _ in 0..50 {
            app.tick(0.016, (90., 50.), Mode::Desktop);
        }
        let mut img = Pixmap::new(440, 490).unwrap();
        app.paint(&mut img, 1., Mode::Desktop, [false; 2]);
        app.click(90., 50.);
        assert!(app.page == Page::Discover && !app.editing());
        for _ in 0..50 {
            app.tick(0.016, (33., 214.), Mode::Desktop);
        }
        app.click(33., 214.);
        assert!(app.page == Page::Queue && app.backend.queue_index() == 2);
    }

    #[test]
    fn artist_choices_do_not_start_or_jump_tracks() {
        let mut app = Island::with_backend(false, false, Backend::default(), 0.5);
        let mut songs = tracks();
        songs[2] = yamusic_core::api::parse_track(&serde_json::json!({
            "id": 88, "title": "Высота", "artists": [{"id": 1, "name": "Маяк"}, {"id": 2, "name": "Шум"}]
        })).unwrap();
        app.backend.test_playlist(songs, 2);
        app.open = 1.;
        app.pin = true;
        let mut img = Pixmap::new(440, 490).unwrap();
        for (page, x, y) in [
            (Page::Home, 90., 50.),
            (Page::Tracks, 397., 356.),
            (Page::Queue, 397., 356.),
        ] {
            app.page = page;
            for _ in 0..50 {
                app.tick(0.016, (x, y), Mode::Desktop);
            }
            app.paint(&mut img, 1., Mode::Desktop, [false; 2]);
            app.click(x, y);
            assert!(app.page == Page::Discover);
            for _ in 0..50 {
                app.tick(0.016, (110., 329.), Mode::Desktop);
            }
            app.click(110., 329.);
            app.click(33., 214.);
            assert!(app.page == Page::Discover);
            app.click(33., 214.);
            assert!(app.page == page && app.backend.queue_index() == 2 && !app.backend.playing);
        }
    }

    #[test]
    fn recovered_artwork_only_updates_the_matching_release_and_saved_row() {
        let mut app = Island::with_backend(false, false, Backend::default(), 0.5);
        let mut songs = tracks();
        songs[2].id = "88".into();
        songs[2].album_id = Some("12".into());
        app.backend.test_queue(songs, 2);
        let uri = "music-avatars.music.yandex.net/get-music-content/42/%%";
        for id in ["88:13", "88:12"] {
            app.tx
                .send(Update::Art(id.into(), Some(uri.into()), None))
                .unwrap();
            app.tick(0.016, (0., 0.), Mode::Desktop);
            let expected = (id == "88:12").then_some(uri);
            assert_eq!(app.song.as_ref().unwrap().cover.as_deref(), expected);
            assert_eq!(app.backend.queue()[2].cover.as_deref(), expected);
        }
    }

    #[test]
    fn playlist_modes_animate_and_wave_only_repeats_one_track() {
        let mut app = Island::with_backend(false, false, Backend::default(), 0.5);
        app.open = 1.;
        app.pin = true;
        app.backend.test_queue(tracks(), 1);
        app.click(124., 116.);
        assert!(app.page == Page::Home && !app.backend.shuffle_on());
        assert_eq!(app.motion.shuffle, 0.);
        app.click(316., 116.);
        assert!(matches!(app.backend.repeat(), Repeat::One));
        app.click(316., 116.);
        assert!(matches!(app.backend.repeat(), Repeat::Off));

        app.backend.test_playlist(tracks(), 0);
        app.tick(0.02, (124., 116.), Mode::Desktop);
        assert!(!app.click(124., 116.));
        assert!(app.backend.shuffle_on());
        assert!(!app.click(316., 116.));
        assert!(matches!(app.backend.repeat(), Repeat::All));
        app.tick(0.08, (316., 116.), Mode::Desktop);
        assert_eq!(app.volume_open, 0.);
        for t in [app.motion.shuffle, app.motion.repeat] {
            assert!(t > 0. && t < 1.);
        }
        let mut img = Pixmap::new(440, 194).unwrap();
        app.paint(&mut img, 1., Mode::Desktop, [false; 2]);
        for x in [124, 316] {
            let dot = img.pixel(x, 134).unwrap();
            assert!(dot.red() > 220 && dot.blue() < 100);
        }
        app.click(316., 116.);
        assert!(matches!(app.backend.repeat(), Repeat::One));
        for _ in 0..30 {
            app.tick(0.016, (316., 116.), Mode::Desktop);
        }
        assert_eq!((app.motion.shuffle, app.motion.repeat), (0., 0.));
        app.paint(&mut img, 1., Mode::Desktop, [true; 2]);
        for x in [124, 316] {
            let dot = img.pixel(x, 134).unwrap();
            assert!(dot.blue() > 160 && dot.red() < 60);
        }
        app.click(316., 116.);
        app.click(124., 116.);
        assert!(matches!(app.backend.repeat(), Repeat::Off));
        assert!(!app.backend.shuffle_on());
    }
    #[test]
    fn playlist_header_mixes_only_loaded_tracks_without_going_back() {
        let mut app = Island::with_backend(false, false, Backend::default(), 0.5);
        app.open = 1.;
        app.page = Page::Tracks;
        app.shown = app.page;
        app.fade = 1.;
        app.extra = 1.;
        app.backend.test_playlist(tracks(), 0);
        app.backend.loading_list = true;
        app.click(355., 214.);
        assert!(app.page == Page::Tracks && !app.backend.shuffle_on());
        app.backend.loading_list = false;
        app.click(355., 214.);
        assert!(app.page == Page::Tracks && app.backend.shuffle_on());
        app.click(33., 214.);
        assert!(app.page == Page::Lists);
    }
    #[test]
    fn queue_centers_current_and_routes_absolute_rows_while_browsing() {
        let mut app = Island::with_backend(false, false, Backend::default(), 0.5);
        app.backend.test_queue(tracks(), 5);
        app.open = 1.;
        app.pin = true;
        app.click(185., 167.);
        for _ in 0..50 {
            app.tick(0.012, (185., 167.), Mode::Desktop);
        }
        assert!(app.shown == Page::Queue);
        assert!(matches!(app.queue_action(260.), Some(Action::Jump(3))));
        assert!(matches!(app.queue_action(356.), Some(Action::Toggle)));
        assert!(matches!(app.queue_action(452.), Some(Action::Jump(7))));
        let mut img = Pixmap::new(440, 490).unwrap();
        app.paint(&mut img, 1., Mode::Desktop, [false; 2]);
        // Only the current occurrence of «Огни» should carry the playback badge.
        let badge = |y: u32| {
            (y - 10..y + 10).any(|y| (290..370).any(|x| img.pixel(x, y).unwrap().alpha() > 180))
        };
        assert!(!badge(260) && badge(356));
        app.scroll(20);
        app.tick(0.012, (200., 260.), Mode::Desktop);
        assert!(matches!(app.queue_action(260.), Some(Action::Jump(0))));
        app.click(355., 214.);
        assert!(matches!(app.queue_action(356.), Some(Action::Toggle)));
        app.scroll(-20);
        assert!(matches!(app.queue_action(452.), Some(Action::Jump(10))));
        app.click(185., 167.);
        app.click(185., 167.);
        assert!(matches!(app.queue_action(356.), Some(Action::Toggle)));
        app.scroll(2);
        app.backend.test_queue(tracks(), 10);
        app.tick(0.012, (200., 260.), Mode::Desktop);
        assert!(matches!(app.queue_action(452.), Some(Action::Toggle)));
    }
    #[test]
    fn settings_preview_each_effect_while_paused_and_stop_on_off() {
        let mut app = Island::with_backend(false, false, Backend::default(), 0.5);
        app.open = 1.;
        app.click(414., 27.);
        app.shown = app.page;
        app.fade = 1.;
        app.extra = 1.;
        app.appearance(4);
        for (i, x) in [128., 189., 250., 323., 392.].into_iter().enumerate() {
            assert!(!app.click(x, 255.));
            assert_eq!(app.effect(), i as u32);
            assert_eq!(app.glass.pulse.speed() > 0., i != 4);
        }
        assert!(!app.glass.pulse.moving());
        assert_eq!(app.preview, 0.);
        app.click(330., 217.);
        app.click(128., 255.);
        assert!(!app.click(200., 288.));
        assert_eq!(app.effect(), 4);
        assert_eq!(app.glass.fill, 0.5);
        app.click(330., 217.);
        assert!(!app.click(120., 288.));
        assert!(app.click(200., 288.));
        assert_eq!(app.glass.fill, 0.);
        app.drag(360., 288.);
        assert_eq!(app.glass.fill, 1.);
    }
    #[test]
    fn update_action_excludes_busy_state_switch_and_guidance() {
        let offer = Status::Available("1.2.3".into());
        for state in [&Status::Idle, &Status::Current, &Status::Failed, &offer] {
            assert!(update_at(330., 262., state));
            for (x, y) in [(330., 217.), (243., 262.), (416., 262.), (330., 290.)] {
                assert!(!update_at(x, y, state));
            }
        }
        for state in [Status::Checking, Status::Downloading, Status::Restarting] {
            assert!(!update_at(330., 262., &state));
        }
        assert!(update_at(330., 262., &Status::InstallFailed("Сбой")));
    }
    #[test]
    fn effect_hits_exclude_header_fill_and_compact_controls() {
        assert_eq!(effect_at(99., 255.), None);
        assert_eq!(effect_at(100., 255.), Some(0));
        assert_eq!(effect_at(156., 255.), Some(1));
        assert_eq!(effect_at(416., 255.), None);
        for y in [234., 273., 321.] {
            assert_eq!(effect_at(330., y), None);
        }
    }
    #[test]
    fn transient_cards_preserve_reminders_and_replace_stale_feedback() {
        let mut cards = Cards::default();
        cards.feedback(Some(Ok(true)), None);
        cards.feedback(Some(Err(())), Some("Не сохранено"));
        cards.feedback(None, Some("Не сохранено"));
        cards.show("bell", "Встреча", 5.);
        cards.show("volume", "20%", 1.);
        cards.show("volume", "25%", 1.);
        assert_eq!(cards.queue[0].text, "25%");
        cards.tick(1.1);
        assert_eq!(cards.queue[0].text, "Не сохранено");
        cards.tick(3.6);
        assert_eq!(cards.queue[0].text, "Встреча");
        cards.tick(5.1);
        assert!(cards.queue.is_empty());
    }
    #[test]
    fn compact_actions_keep_controls_reachable_and_prevent_tucking() {
        let mut app = Island::with_backend(false, false, Backend::default(), 0.5);
        assert!(app.can_tuck());
        app.extras.settings_click(390., 387.);
        for _ in 0..30 {
            app.tick(0.02, (-1., -1.), Mode::Desktop);
        }
        assert!(!app.can_tuck());
        app.cards.show("bell", "Встреча", 5.);
        for _ in 0..30 {
            app.tick(0.02, (414., 30.), Mode::Desktop);
        }
        assert_eq!(app.size(), (440., 90.));
        app.click(414., 30.);
        assert!(!app.extras.karaoke() && app.linger == 0. && !app.can_tuck());
        for _ in 0..100 {
            app.tick(0.05, (-1., -1.), Mode::Desktop);
        }
        assert!(app.can_tuck());
        assert_eq!(app.size(), (250., 40.));
        app.preview_effect();
        assert!(!app.can_tuck() && app.open == 0.);
    }
    #[test]
    fn headset_routes_distinct_play_and_pause_without_toggling_twice() {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
        assert!(matches!(media_action(VK_PLAY, false), Some(Action::Toggle)));
        assert!(media_action(VK_PLAY, true).is_none());
        for key in [VK_PAUSE, VK_MEDIA_STOP] {
            assert!(matches!(media_action(key, true), Some(Action::Toggle)));
            assert!(media_action(key, false).is_none());
        }
        assert!(matches!(
            media_action(VK_MEDIA_NEXT_TRACK, true),
            Some(Action::Next)
        ));
        assert!(matches!(
            media_action(VK_MEDIA_PREV_TRACK, false),
            Some(Action::Prev)
        ));
        assert!(matches!(
            media_action(VK_MEDIA_PLAY_PAUSE, true),
            Some(Action::Toggle)
        ));
    }
    #[test]
    fn open_player_renders_lyrics_from_top_and_animates_volume_and_wave() {
        let mut app = Island::with_backend(false, false, Backend::default(), 0.55);
        app.backend.ready = true;
        app.backend.volume = 0.4;
        app.open = 1.;
        app.pin = true;
        app.lines = (0..12)
            .map(|i| Line {
                at: Some(i as f32),
                end: None,
                text: format!("Строка номер {}", i + 1),
                marks: vec![],
            })
            .collect();
        app.click(115., 167.);
        for _ in 0..50 {
            app.tick(0.012, (115., 167.), Mode::Desktop);
        }
        let mut img = Pixmap::new(440, 490).unwrap();
        app.paint(&mut img, 1., Mode::Desktop, [false; 2]);
        let top = |p: &Pixmap| {
            (212..239).any(|y| (25..415).any(|x| p.pixel(x, y).unwrap().alpha() > 180))
        };
        assert!(top(&img));
        assert!(app.tick(0.012, (350., 116.), Mode::Desktop) <= 16);
        assert!(app.volume_open > 0. && app.volume_open < 1.);
        for _ in 0..30 {
            app.tick(0.012, (350., 116.), Mode::Desktop);
        }
        assert!(app.volume_open > 0.95);
        app.scroll(-1);
        assert!((app.backend.volume - 0.36).abs() < 0.001);
        assert!(app.click(385., 126.));
        assert_eq!(app.backend.volume, 0.5);
        app.drag(425., 126.);
        app.release();
        assert_eq!(app.backend.volume, 1.);
        app.tick(0.012, (316., 116.), Mode::Desktop);
        assert!(app.volume_open > 0. && app.volume_open < 1.);
        app.click(89., 116.);
        for _ in 0..50 {
            app.tick(0.012, (89., 116.), Mode::Desktop);
        }
        assert!(app.shown == Page::Wave && !app.backend.wave);
        app.click(160., 342.);
        app.tick(0.025, (160., 342.), Mode::Desktop);
        app.paint(&mut img, 1., Mode::Desktop, [false; 2]);
        let yellow = |p: &Pixmap| {
            (10..80)
                .filter(|&x| {
                    let v = p.pixel(x, 334).unwrap();
                    v.red() > 220 && v.blue() < 90
                })
                .collect::<Vec<_>>()
        };
        let first = yellow(&img);
        assert!(first.len() > 10);
        app.tick(0.06, (160., 342.), Mode::Desktop);
        app.paint(&mut img, 1., Mode::Desktop, [false; 2]);
        assert_ne!(yellow(&img), first);
    }
    #[test]
    fn quick_pointer_crossing_keeps_both_fades() {
        let mut a = Motion::default();
        a.advance(0.04, (100., 260.), Page::Queue);
        let peak = a.rows[0];
        assert!(a.advance(0.016, (100., 308.), Page::Queue));
        assert!(peak < 1. && a.rows[0] > 0. && a.rows[0] < peak && a.rows[1] > 0.);
        for _ in 0..50 {
            a.advance(0.016, (-1., -1.), Page::Queue);
        }
        assert_eq!(a.rows, [0.; 6]);
    }
    #[test]
    fn wheel_wraps_in_both_directions_and_hits_visible_row() {
        assert_eq!(wheel_index(-2, 3), 5);
        assert_eq!(wheel_index(6, 3), -1);
        assert_eq!(wheel_row(WHEEL_Y + STEP, 0.3), Some(1));
        assert_eq!(wheel_row(201., 0.), None);
    }
    #[test]
    fn spring_reverses_without_snapping() {
        let (mut p, mut v) = (0., 0.);
        for _ in 0..8 {
            spring(&mut p, &mut v, 1., 0.016);
        }
        assert!(p > 0.6 && p < 1.);
        for _ in 0..70 {
            spring(&mut p, &mut v, 0., 0.016);
        }
        assert_eq!((p, v), (0., 0.));
    }
    #[test]
    fn volume_stays_open_between_speaker_and_handle() {
        for x in 340..430 {
            assert!(volume_hover(x as f32, 116.));
        }
        assert!(!volume_hover(316., 116.));
        assert!(!volume_hover(430., 116.));
        assert!(!volume_hover(348., 79.));
    }
    #[test]
    fn clamps_drag_outside_window() {
        assert_eq!(volume(20.), 0.);
        assert_eq!(volume(385.), 0.5);
        assert_eq!(volume(450.), 1.);
        assert_eq!(row(235.), None);
        assert_eq!(row(236.), Some(0));
        assert_eq!(row(475.), Some(4));
        assert_eq!(row(476.), None);
    }
}
