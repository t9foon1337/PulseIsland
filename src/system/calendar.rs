mod picker;
mod reminders;
use super::flip;
use crate::{paint::*, player::write_atomic};
use chrono::{Datelike, Local, NaiveDate};
use picker::Picker;
use reminders::{Alarm, Change, Entries};
use std::{
    collections::BTreeMap,
    env, fs, io,
    path::Path,
    ptr::{null, null_mut},
    thread::{self, JoinHandle},
    time::Instant,
};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::HWND,
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::{EM_GETSEL, EM_SETLIMITTEXT, EM_SETSEL},
            Input::KeyboardAndMouse::{
                GetFocus, GetKeyState, SetFocus, VK_A, VK_CONTROL, VK_ESCAPE, VK_RETURN, VK_SHIFT,
            },
            WindowsAndMessaging::*,
        },
    },
};

const COLORS: [(&str, u32); 5] = [
    ("Мята", 0xff79e4bd),
    ("Небо", 0xff8ec6ff),
    ("Манго", 0xffffc979),
    ("Коралл", 0xffff9a99),
    ("Сирень", 0xffc8a9ff),
];
const MONTHS: [&str; 12] = [
    "Январь",
    "Февраль",
    "Март",
    "Апрель",
    "Май",
    "Июнь",
    "Июль",
    "Август",
    "Сентябрь",
    "Октябрь",
    "Ноябрь",
    "Декабрь",
];
const WEEKDAYS: [&str; 7] = [
    "Понедельник",
    "Вторник",
    "Среда",
    "Четверг",
    "Пятница",
    "Суббота",
    "Воскресенье",
];
const LIMIT: usize = 120;
// Old calendars use 0..4. Custom colors always carry an opaque alpha byte.
type Mark = (u32, String);
fn color_of(code: u32) -> u32 {
    COLORS.get(code as usize).map_or(code, |c| c.1)
}

fn ink_on(color: u32) -> u32 {
    let [_, r, g, b] = color.to_be_bytes().map(|n| {
        let v = n as f32 / 255.;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    });
    if 0.2126 * r + 0.7152 * g + 0.0722 * b > 0.179 {
        0xff000000
    } else {
        0xffffffff
    }
}
type Dates = BTreeMap<NaiveDate, Mark>;

#[cfg(test)]
fn dates(path: &Path, change: Option<(NaiveDate, Option<Mark>)>) -> io::Result<Dates> {
    let change = change.map(|(day, mark)| (day, mark, None));
    Ok(reminders::store(path, change, &[])?.marks)
}

const LEFT: f32 = 17.;
const TOP: f32 = 264.;
const COL: f32 = 58.;
const ROW: f32 = 29.5;
const FOOT: f32 = 446.;

fn day_at(month: NaiveDate, x: f32, y: f32) -> Option<NaiveDate> {
    if !(LEFT..LEFT + 7. * COL).contains(&x) || !(TOP..TOP + 6. * ROW).contains(&y) {
        return None;
    }
    let slot = ((y - TOP) / ROW) as u32 * 7 + ((x - LEFT) / COL) as u32;
    month.with_day(slot.checked_sub(month.weekday().num_days_from_monday())? + 1)
}

#[derive(Default)]
pub struct Calendar {
    entries: Option<Entries>,
    job: Option<JoinHandle<io::Result<Entries>>>,
    saving: bool,
    queued: Option<Change>,
    fired: Vec<Alarm>,
    retry: Option<Instant>,
    next_notice: Option<Instant>,
    music_day: Option<NaiveDate>,
    notice: Option<&'static str>,
    selected: Option<NaiveDate>,
    shown: Option<NaiveDate>,
    hot: Option<NaiveDate>,
    hover: [f32; 31],
    turn: f32,
    pulse: f32,
    draft: Option<Draft>,
    reveal: f32,
}

impl Calendar {
    pub fn take_music_day(&mut self) -> Option<NaiveDate> {
        self.music_day.take()
    }

    pub fn editing(&self) -> bool {
        self.draft.as_ref().is_some_and(|d| !d.closing)
    }

    pub fn blur(&mut self) {
        if let Some(d) = &mut self.draft {
            d.blur();
        }
    }

    pub fn input(&mut self, hwnd: HWND, msg: Option<&MSG>) -> bool {
        let Some(d) = self.draft.as_mut().filter(|d| !d.closing) else {
            return false;
        };
        let Some(msg) = msg else {
            d.attach(hwnd);
            return false;
        };
        if d.edit.is_null() || msg.hwnd != d.edit {
            return false;
        }
        if self.saving || unsafe { GetForegroundWindow() } != hwnd {
            return (WM_KEYFIRST..=WM_KEYLAST).contains(&msg.message)
                || matches!(msg.message, WM_PASTE | WM_CUT | WM_CLEAR | WM_UNDO);
        }
        if msg.message != WM_KEYDOWN {
            return false;
        }
        match msg.wParam as u16 {
            VK_ESCAPE => self.cancel(),
            VK_RETURN => self.submit(),
            VK_A if unsafe { GetKeyState(VK_CONTROL as i32) } < 0 => unsafe {
                SendMessageW(d.edit, EM_SETSEL, 0, -1);
            },
            _ => return false,
        }
        true
    }

    fn close(&mut self) {
        self.blur();
        self.draft.as_mut().unwrap().closing = true;
        self.notice = None;
        self.pulse = 1.;
    }

    fn cancel(&mut self) {
        let d = self.draft.as_mut().unwrap();
        if d.picker.is_some() {
            d.blur();
            d.picker = None;
        } else if d.confirm {
            d.confirm = false;
        } else {
            self.close();
        }
    }

    fn submit(&mut self) {
        let d = self.draft.as_mut().unwrap();
        d.sync();
        if let Some(p) = &d.picker {
            if p.valid() {
                d.color = p.color();
                d.blur();
                d.picker = None;
            }
            return;
        }
        let day = self.selected.unwrap();
        let mark = if d.confirm {
            None
        } else {
            if char::decode_utf16(d.raw[..d.len()].iter().copied()).any(|ch| ch.is_err()) {
                self.notice = Some("Последний символ не поместился. Сократите заметку.");
                return;
            }
            if d.text.contains(['\n', '\r']) {
                self.notice = Some("Уберите переносы строк из заметки.");
                return;
            }
            if d.time
                .is_some_and(|t| (day, t) < reminders::local_minute(Local::now().naive_local()))
            {
                self.notice = Some("Время уже прошло. Выберите другое или снимите напоминание.");
                return;
            }
            Some((d.color, d.text.trim().to_owned()))
        };
        let time = d.time;
        self.start(Some((day, mark, time)));
    }

    fn status(&self) -> Option<&'static str> {
        self.notice.or_else(|| {
            self.retry.map(|_| {
                if self.entries.is_none() {
                    "Ошибка чтения calendar.json. Нажмите день для повтора."
                } else {
                    "Не удалось снять напоминание на диске. Повторим через 30 с."
                }
            })
        })
    }

    pub fn tick(&mut self, dt: f32, mouse: (f32, f32), visible: bool) -> bool {
        if self.job.as_ref().is_some_and(JoinHandle::is_finished) {
            self.finish();
        }
        if self.job.is_none()
            && (self.retry.is_some_and(|at| Instant::now() >= at)
                || (self.entries.is_none() && self.retry.is_none()))
        {
            self.start(None);
        }
        let mut moving = self.job.is_some();
        if let Some(d) = &mut self.draft {
            let goal = if d.closing { 0. } else { 1. };
            if !visible {
                self.reveal = goal;
            } else {
                self.reveal += (goal - self.reveal).clamp(-dt * 5.5, dt * 5.5);
                moving |= self.reveal != goal;
                let hit = d.hit(mouse.0, mouse.1);
                for (i, v) in d.hover.iter_mut().enumerate() {
                    let target = (hit == Some(i) && !d.closing && !self.saving) as u8 as f32;
                    *v += (target - *v).clamp(-dt * 7., dt * 10.);
                    moving |= *v != target;
                }
            }
            if d.closing && self.reveal == 0. {
                self.draft = None;
            }
        }
        if !visible {
            self.shown = None;
            self.hot = None;
            self.hover.fill(0.);
            return moving;
        }
        self.hot = if self.editing() {
            None
        } else {
            self.shown.and_then(|m| day_at(m, mouse.0, mouse.1))
        };
        let hot = self.hot.map(|d| d.day0() as usize);
        for (i, value) in self.hover.iter_mut().enumerate() {
            let target = if hot == Some(i) { 1. } else { 0. };
            if *value != target {
                *value += (target - *value).clamp(-dt * 6., dt * 9.);
                moving = true;
            }
        }
        self.turn = (self.turn - dt * 4.5).max(0.);
        self.pulse = (self.pulse - dt * 2.8).max(0.);
        moving || self.turn > 0. || self.pulse > 0.
    }

    pub fn drag_color(&mut self, hue: bool, x: f32, y: f32) {
        if let Some(d) = &mut self.draft {
            if let Some(p) = &mut d.picker {
                p.drag(hue, x, y);
                if !d.edit.is_null() {
                    let mut raw = [0u16; 7];
                    for (dst, b) in raw.iter_mut().zip(p.hex.bytes()) {
                        *dst = b as u16;
                    }
                    unsafe {
                        SetWindowTextW(d.edit, raw.as_ptr());
                        SendMessageW(d.edit, EM_SETSEL, 0, -1);
                    }
                }
            }
        }
    }

    pub fn click(&mut self, month: &mut NaiveDate, x: f32, y: f32) -> Option<bool> {
        if let Some(d) = &mut self.draft {
            if self.saving || d.closing {
                return None;
            }
            match d.hit(x, y) {
                Some(CUSTOM) => {
                    d.blur();
                    d.picker = Some(Picker::new(color_of(d.color)));
                }
                Some(SQUARE) => return Some(false),
                Some(HUE) => return Some(true),
                Some(HEX) => {
                    if !d.edit.is_null() {
                        unsafe {
                            SetForegroundWindow(GetParent(d.edit));
                            SetFocus(d.edit);
                            SendMessageW(d.edit, EM_SETSEL, 0, -1);
                        }
                    }
                }
                Some(FIELD) => d.place(x),
                Some(MUSIC) => {
                    d.blur();
                    self.music_day = self.selected;
                }
                Some(CANCEL) => self.cancel(),
                Some(SAVE) => self.submit(),
                Some(DELETE) => {
                    d.sync();
                    d.confirm = !d.confirm;
                    self.notice = None;
                }
                Some(i) if i >= ALARM => {
                    self.notice = None;
                    d.change_time(
                        i,
                        self.selected.unwrap(),
                        reminders::local_minute(Local::now().naive_local()),
                    );
                }
                Some(i) => {
                    d.color = i as u32;
                    d.confirm = false;
                }
                None => {}
            }
            return None;
        }
        if (198.0..243.).contains(&y) {
            flip(month, x);
            return None;
        }
        let Some(day) = day_at(*month, x, y) else {
            return None;
        };
        let Some(entries) = &self.entries else {
            if self.job.is_none() {
                self.start(None);
            }
            return None;
        };
        self.selected = Some(day);
        self.notice = None;
        let mut draft = Draft::new(day, entries.marks.get(&day));
        draft.time = entries.times.get(&day).copied();
        self.draft = Some(draft);
        None
    }

    pub fn paint(&mut self, c: &mut Canvas, month: NaiveDate, journal: &crate::journal::Journal) {
        let alpha = c.opacity;
        let t = self.reveal * self.reveal * (3. - 2. * self.reveal);
        if t < 1. {
            c.opacity = alpha * (1. - t) * (1. - t);
            self.grid(c, month, journal);
        }
        let status = self.status();
        if let Some(d) = &mut self.draft {
            c.opacity = alpha * t * t;
            d.paint(c, 8. * (1. - t), self.saving, status);
        }
        c.opacity = alpha;
    }

    fn grid(&mut self, c: &mut Canvas, month: NaiveDate, journal: &crate::journal::Journal) {
        if self.shown != Some(month) {
            self.shown = Some(month);
            self.turn = 1.;
            self.hot = None;
            self.hover.fill(0.);
        }
        let today = Local::now().date_naive();
        let name = MONTHS[month.month0() as usize];
        c.icon("\u{e76b}", 46., 220., 15., WHITE);
        c.icon("\u{e76c}", 394., 220., 15., WHITE);
        c.center(
            1,
            20.,
            &format!("{} {}", name, month.year()),
            76.,
            220.,
            288.,
            WHITE,
        );
        for (i, label) in ["Пн", "Вт", "Ср", "Чт", "Пт", "Сб", "Вс"]
            .iter()
            .enumerate()
        {
            c.center(
                1,
                13.,
                label,
                LEFT + COL * i as f32,
                252.,
                COL,
                if i < 5 { SOFT } else { SUB },
            );
        }
        let alpha = c.opacity;
        let first = month.weekday().num_days_from_monday();
        for i in 0..31 {
            let Some(day) = month.with_day(i + 1) else {
                break;
            };
            let slot = first + i;
            let row = (slot / 7) as f32;
            let x = LEFT + COL * ((slot % 7) as f32 + 0.5);
            let t = (self.turn * 1.35 - 0.07 * (5. - row)).max(0.).min(1.);
            let y = TOP + ROW * (row + 0.5) + 4. * t * t;
            c.opacity = alpha * (1. - 0.8 * t * t);
            let hover = self.hover[i as usize];
            let selected = self.selected == Some(day);
            let pulse = if selected {
                (self.pulse * std::f32::consts::PI).sin()
            } else {
                0.
            };
            let width = 39. + 8. * hover + pulse * 5.;
            c.glow(
                x - width * 0.5,
                y - 14.,
                width,
                28.,
                hover + pulse + if selected { 0.65 } else { 0. },
            );
            let mark = self.entries.as_ref().and_then(|e| e.marks.get(&day));
            let rgb = mark.map(|m| color_of(m.0)).or_else(|| journal.color(day));
            let timed = self
                .entries
                .as_ref()
                .is_some_and(|e| e.times.contains_key(&day));
            let w = if timed { 42. } else { 34. };
            let mut ink = if slot % 7 < 5 { WHITE } else { SOFT };
            if day == today {
                let w = if rgb.is_some() { w + 4. } else { 27. };
                c.pill(x - w * 0.5, y - 13.5, w, 27., WHITE);
                ink = INK;
            }
            if let Some(rgb) = rgb {
                c.swatch(x - w / 2., y - 11.5, w, 23., rgb);
                ink = ink_on(rgb);
                if timed {
                    c.icon("bell", x + 12., y, 10., ink);
                } else if mark.is_some_and(|m| !m.1.is_empty()) {
                    c.pill(x + 11., y - 6., 3., 3., ink);
                }
            }
            let x = if timed { x - 5. } else { x };
            c.center(1, 16., &day.day().to_string(), x - COL / 2., y, COL, ink);
        }
        c.opacity = alpha;
        c.pill(LEFT, FOOT, COL * 7., 33., FOG);
        let focus = self
            .hot
            .or(self.selected)
            .filter(|d| d.with_day(1) == Some(month));
        if let Some(notice) = self.status() {
            c.center(0, 12., notice, 26., FOOT + 16., 388., WHITE);
        } else if let Some(day) = focus {
            let mark = self.entries.as_ref().and_then(|e| e.marks.get(&day));
            let (dot, text) = match mark {
                Some((i, note)) if !note.is_empty() => (Some(color_of(*i)), note.as_str()),
                Some((i, _)) => (Some(color_of(*i)), "Добавить заметку"),
                None => match journal.color(day) {
                    Some(rgb) => (Some(rgb), "Прослушивания за день"),
                    None => (None, "Добавить цвет и заметку"),
                },
            };
            if let Some(dot) = dot {
                c.swatch(31., FOOT + 12., 9., 9., dot);
            } else {
                c.pill(31., FOOT + 12., 9., 9., SUB);
            }
            c.text(
                1,
                14.,
                &day.format("%d.%m").to_string(),
                49.,
                FOOT + 16.,
                51.,
                WHITE,
            );
            if let Some(t) = self.entries.as_ref().and_then(|e| e.times.get(&day)) {
                c.text(0, 14., text, 105., FOOT + 16., 217., SOFT);
                c.icon("bell", 340., FOOT + 16., 14., WHITE);
                c.center(
                    1,
                    14.,
                    &format!("{:02}:{:02}", t / 60, t % 60),
                    352.,
                    FOOT + 16.,
                    56.,
                    WHITE,
                );
            } else {
                c.text(0, 14., text, 105., FOOT + 16., 303., SOFT);
            }
        } else {
            let hint = if self.entries.is_none() {
                "Загрузка отметок…"
            } else {
                "Нажмите день: заметка, напоминание или прослушивания"
            };
            c.center(0, 13., hint, 26., FOOT + 16., 388., SOFT);
        }
    }
}

impl Drop for Calendar {
    fn drop(&mut self) {
        if self.editing() {
            self.blur();
        }
        // Let accepted edits and reminder acknowledgements reach disk on a normal exit.
        while self.job.is_some() && (self.saving || !self.fired.is_empty()) {
            self.finish();
        }
    }
}

const MARK_INK: u32 = 0xff172332;
const CUSTOM: usize = COLORS.len();
const SWATCH: f32 = 400. / (CUSTOM + 1) as f32;
const SQUARE: usize = CUSTOM + 1;
const HUE: usize = SQUARE + 1;
const HEX: usize = HUE + 1;
const FIELD: usize = HEX + 1;
const DELETE: usize = FIELD + 1;
const MUSIC: usize = DELETE + 1;
const ALARM: usize = MUSIC + 1;
const CANCEL: usize = reminders::END;
const SAVE: usize = CANCEL + 1;
const NOTE_X: f32 = 38.;
const NOTE_W: f32 = 296.;
const NOTE_SIZE: f32 = 16.;

// EDIT indexes UTF-16 units. Canvas needs UTF-8 boundaries and logical pixels.
struct Stop {
    unit: usize,
    byte: usize,
    x: f32,
}

struct Draft {
    day: String,
    weekday: &'static str,
    month: String,
    existing: bool,
    color: u32,
    time: Option<u16>,
    picker: Option<Picker>,
    confirm: bool,
    closing: bool,
    hover: [f32; SAVE + 1],
    edit: HWND,
    attach_pending: bool,
    focused: bool,
    blink: Instant,
    raw: Vec<u16>,
    text: String,
    counter: String,
    selection: (usize, usize),
    caret: usize,
    stops: Vec<Stop>,
    scale: f32,
    scroll: f32,
}

impl Draft {
    fn new(day: NaiveDate, mark: Option<&Mark>) -> Self {
        let text = mark.map_or("", |m| m.1.as_str());
        let raw: Vec<_> = text.encode_utf16().chain([0]).collect();
        let len = raw.len() - 1;
        Self {
            day: day.day().to_string(),
            weekday: WEEKDAYS[day.weekday().num_days_from_monday() as usize],
            month: format!("{} {}", MONTHS[day.month0() as usize], day.year()),
            existing: mark.is_some(),
            color: mark.map_or(0, |m| m.0),
            time: None,
            picker: None,
            confirm: false,
            closing: false,
            hover: [0.; SAVE + 1],
            edit: null_mut(),
            attach_pending: true,
            focused: false,
            blink: Instant::now(),
            raw,
            text: text.to_owned(),
            counter: format!("{len} / {LIMIT}"),
            selection: (0, len),
            caret: len,
            stops: Vec::new(),
            scale: 0.,
            scroll: 0.,
        }
    }

    fn len(&self) -> usize {
        self.raw.len() - 1 // The buffer stays NUL-terminated across tab switches.
    }

    fn hit(&self, x: f32, y: f32) -> Option<usize> {
        if !(20.0..420.).contains(&x) {
            return None;
        }
        if self.picker.is_some() && y < 430. {
            return match y as i32 {
                207..=245 if x >= 291. => Some(HEX),
                258..=377 => Some(SQUARE),
                381..=416 => Some(HUE),
                _ => None,
            };
        }
        if (248.0..292.).contains(&y) {
            Some(FIELD)
        } else if (298.0..358.).contains(&y) {
            Some((((x - 20.) / SWATCH) as usize).min(CUSTOM))
        } else if (363.0..397.).contains(&y) {
            self.time_hit(x)
        } else if (430.0..474.).contains(&y) {
            if x < 196. {
                Some(CANCEL)
            } else if x >= 208. {
                Some(SAVE)
            } else {
                None
            }
        } else if (202.0..338.).contains(&x) && (201.0..241.).contains(&y) {
            Some(MUSIC)
        } else if self.existing && x >= 341. && (201.0..241.).contains(&y) {
            Some(DELETE)
        } else {
            None
        }
    }

    // The child has no WS_VISIBLE. Windows handles IME, clipboard, undo and navigation;
    // the island draws every visible pixel, including the caret and selection.
    fn attach(&mut self, parent: HWND) {
        unsafe {
            if self.attach_pending {
                self.attach_pending = false;
                let hex = self
                    .picker
                    .as_ref()
                    .map(|p| p.hex.encode_utf16().chain([0]).collect::<Vec<_>>());
                self.edit = CreateWindowExW(
                    0,
                    w!("EDIT"),
                    hex.as_deref().unwrap_or(&self.raw).as_ptr(),
                    WS_CHILD | ES_AUTOHSCROLL as u32,
                    0,
                    0,
                    1,
                    1,
                    parent,
                    null_mut(),
                    GetModuleHandleW(null()),
                    null(),
                );
                if self.edit.is_null() {
                    return;
                }
                if hex.is_some() {
                    SendMessageW(self.edit, EM_SETLIMITTEXT, 8, 0);
                    SendMessageW(self.edit, EM_SETSEL, 0, -1);
                } else {
                    SendMessageW(self.edit, EM_SETLIMITTEXT, LIMIT, 0);
                    SendMessageW(self.edit, EM_SETSEL, self.anchor(), self.caret as isize);
                }
            }
            if GetForegroundWindow() != parent {
                self.focused = false;
                return;
            }
            if !self.edit.is_null() && GetFocus() != self.edit {
                SetFocus(self.edit);
            }
            let focused = !self.edit.is_null() && GetFocus() == self.edit;
            if focused && !self.focused {
                self.blink = Instant::now();
            }
            self.focused = focused;
        }
        self.sync();
    }

    fn anchor(&self) -> usize {
        if self.caret == self.selection.0 {
            self.selection.1
        } else {
            self.selection.0
        }
    }

    fn sync(&mut self) {
        if self.edit.is_null() {
            return;
        }
        let mut raw = [0; LIMIT + 1];
        let len = unsafe { GetWindowTextW(self.edit, raw.as_mut_ptr(), raw.len() as i32) } as usize;
        if let Some(p) = &mut self.picker {
            if !p.hex.encode_utf16().eq(raw[..len].iter().copied()) {
                p.input(String::from_utf16_lossy(&raw[..len]));
                self.blink = Instant::now();
            }
            let sel = unsafe { SendMessageW(self.edit, EM_GETSEL, 0, 0) } as usize;
            p.selection = (sel & 0xffff, sel >> 16);
            return;
        }
        if self.raw.as_slice() != &raw[..=len] {
            self.raw.clear();
            self.raw.extend_from_slice(&raw[..=len]);
            self.text = String::from_utf16_lossy(&raw[..len]);
            self.counter = format!("{len} / {LIMIT}");
            self.stops.clear();
            self.confirm = false;
            self.blink = Instant::now();
        }
        let sel = unsafe { SendMessageW(self.edit, EM_GETSEL, 0, 0) } as usize;
        let (lo, hi) = (sel & 0xffff, (sel >> 16) & 0xffff);
        if self.selection != (lo, hi) {
            // EM_GETSEL sorts the ends, even when Shift+Left moves the lower one.
            self.caret = if hi == self.selection.1 { lo } else { hi };
            self.selection = (lo, hi);
            self.blink = Instant::now();
        }
    }

    fn blur(&mut self) {
        self.sync();
        if !self.edit.is_null() {
            unsafe { DestroyWindow(self.edit) };
            self.edit = null_mut();
        }
        self.attach_pending = true;
        self.focused = false;
        self.confirm = false;
        self.hover.fill(0.);
    }

    fn place(&mut self, x: f32) {
        self.confirm = false;
        self.blink = Instant::now();
        if self.edit.is_null() {
            self.attach_pending = true;
            return;
        }
        let x = x - NOTE_X + self.scroll;
        let unit = self
            .stops
            .windows(2)
            .find(|pair| x < (pair[0].x + pair[1].x) * 0.5)
            .map_or(self.len(), |pair| pair[0].unit);
        unsafe {
            let parent = GetParent(self.edit);
            if GetForegroundWindow() != parent {
                SetForegroundWindow(parent);
            }
            SetFocus(self.edit);
            let anchor = if GetKeyState(VK_SHIFT as i32) < 0 {
                self.anchor()
            } else {
                unit
            };
            SendMessageW(self.edit, EM_SETSEL, anchor, unit as isize);
        }
        self.sync();
        self.caret = unit;
    }

    fn field(&mut self, c: &mut Canvas, y: f32, active: bool) {
        c.pill(20., y - 22., 400., 44., FOG);
        c.glow(
            20.,
            y - 22.,
            400.,
            44.,
            0.32 * self.hover[FIELD] + if active { 0.43 } else { 0. },
        );
        let count = if self.len() == LIMIT { WHITE } else { SOFT };
        c.center(0, 12., &self.counter, 340., y, 72., count);
        if self.stops.is_empty() || self.scale != c.scale {
            self.scale = c.scale;
            self.stops.clear();
            let (mut unit, mut x) = (0, 0.);
            for (byte, ch) in self.text.char_indices() {
                self.stops.push(Stop { unit, byte, x });
                unit += ch.len_utf16();
                x += c.advance(0, NOTE_SIZE, ch);
            }
            self.stops.push(Stop {
                unit,
                byte: self.text.len(),
                x,
            });
        }
        let stops = &self.stops;
        let at = |unit| stops[stops.partition_point(|s| s.unit <= unit) - 1].x;
        let end = stops.last().unwrap().x;
        let caret = at(self.caret);
        let offset = self
            .scroll
            .min(end - NOTE_W)
            .clamp(caret - NOTE_W, caret)
            .max(0.);
        let first = &stops[stops.partition_point(|s| s.x < offset)];
        self.scroll = first.x;
        let (lo, hi) = self.selection;
        if active && lo != hi {
            let left = (at(lo) - self.scroll).max(0.);
            let right = (at(hi) - self.scroll).min(NOTE_W);
            c.pill(NOTE_X + left - 1., y - 12., right - left + 2., 24., HOT);
        }
        if self.text.is_empty() {
            c.text(
                0,
                15.,
                "Заметка (необязательно)",
                NOTE_X + 2.,
                y,
                NOTE_W,
                SOFT,
            );
        } else {
            c.run(
                0,
                NOTE_SIZE,
                &self.text[first.byte..],
                NOTE_X,
                y,
                NOTE_W,
                WHITE,
            );
        }
        if active && lo == hi && self.blink.elapsed().as_millis() % 1000 < 550 {
            c.pill(NOTE_X + caret - self.scroll - 0.8, y - 10., 1.6, 20., WHITE);
        }
    }

    fn paint(&mut self, c: &mut Canvas, dy: f32, saving: bool, notice: Option<&str>) {
        let danger = if c.light { 0xff9e2836 } else { 0xffffb1ad };
        let color = self
            .picker
            .as_ref()
            .map_or_else(|| color_of(self.color), Picker::color);
        let ink = ink_on(color);
        c.swatch(20., 199. + dy, 48., 44., color);
        c.center(1, 22., &self.day, 20., 221. + dy, 48., ink);
        if !self.text.trim().is_empty() {
            c.pill(59., 211. + dy, 4., 4., ink);
        }
        c.text(1, 17., self.weekday, 78., 211. + dy, 120., WHITE);
        c.text(0, 13., &self.month, 78., 232. + dy, 120., SOFT);
        if let Some(p) = &self.picker {
            p.paint(
                c,
                dy,
                self.focused,
                self.blink.elapsed().as_millis() % 1000 < 550,
            );
        } else {
            c.pill(202., 201. + dy, 136., 40., FOG);
            c.glow(202., 201. + dy, 136., 40., self.hover[MUSIC]);
            let label = "Музыка дня";
            let x = 270. - (16. + 6. + c.width(1, 12.5, label)) / 2.;
            c.icon("journal", x + 8., 221. + dy, 16., WHITE);
            c.run(1, 12.5, label, x + 22., 221. + dy, 104., WHITE);
            if self.existing {
                let ink = if self.confirm || self.hover[DELETE] > 0.5 {
                    danger
                } else {
                    SOFT
                };
                c.glow(341., 201. + dy, 79., 40., self.hover[DELETE] * 0.65);
                c.icon("\u{e74d}", 353., 221. + dy, 14., ink);
                c.text(1, 12., "Удалить", 365., 221. + dy, 54., ink);
            }
            self.field(c, 270. + dy, self.focused && !saving && !self.confirm);
            for (i, &(name, rgb)) in COLORS.iter().chain([("Свой", color)].iter()).enumerate() {
                let x = 20. + SWATCH * (i as f32 + 0.5);
                let selected = i == (self.color as usize).min(CUSTOM);
                let r = if selected { 15. } else { 12. } + self.hover[i] * 2.;
                if selected {
                    c.pill(x - 20., 298. + dy, 40., 40., HOT);
                }
                if i == CUSTOM && !selected {
                    picker::button(c, x, 318. + dy, r);
                } else {
                    c.swatch(x - r, 318. + dy - r, r * 2., r * 2., rgb);
                }
                if selected {
                    c.icon(
                        if i == CUSTOM { "\u{e70f}" } else { "\u{e73e}" },
                        x,
                        318. + dy,
                        15.,
                        if i == CUSTOM { ink_on(rgb) } else { MARK_INK },
                    );
                }
                let ink = if selected || self.hover[i] > 0.5 {
                    WHITE
                } else {
                    SOFT
                };
                c.center(
                    selected as usize,
                    13.,
                    name,
                    x - SWATCH / 2.,
                    347. + dy,
                    SWATCH,
                    ink,
                );
            }
            self.paint_time(c, dy);
            let (status, ink) = if saving {
                ("Сохранение…", SOFT)
            } else if self.confirm {
                (
                    "Удалить цвет, заметку и напоминание без возможности отмены?",
                    danger,
                )
            } else if let Some(error) = notice {
                (error, danger)
            } else if self.edit.is_null() && !self.attach_pending {
                ("Ввод недоступен. Нажмите на поле ещё раз.", danger)
            } else if !self.focused && !self.closing {
                ("Нажмите на поле, чтобы ввести заметку", SOFT)
            } else {
                ("Enter — сохранить     ·     Esc — отменить", SUB)
            };
            c.center(0, 12., status, 20., 413. + dy, 400., ink);
        }
        let alpha = c.opacity;
        if saving {
            c.opacity *= 0.55;
        }
        c.pill(20., 430. + dy, 176., 44., FOG);
        c.glow(20., 430. + dy, 176., 44., self.hover[CANCEL] * 0.8);
        c.center(1, 15., "Отмена", 20., 452. + dy, 176., WHITE);
        let z = self.hover[SAVE] * 1.5;
        let (label, fill) = if self.confirm {
            ("Да, удалить", danger)
        } else if let Some(p) = &self.picker {
            if !p.valid() {
                c.opacity *= 0.45;
            }
            (
                if p.valid() {
                    "Применить"
                } else {
                    "Нужно 6 цифр HEX"
                },
                WHITE,
            )
        } else {
            ("Сохранить", WHITE)
        };
        c.pill(208. - z, 430. + dy - z, 212. + 2. * z, 44. + 2. * z, fill);
        c.center(1, 15., label, 208., 452. + dy, 212., INK);
        c.opacity = alpha;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_test_excludes_padding_and_handles_leap_day_and_sixth_row() {
        let feb = NaiveDate::from_ymd_opt(2024, 2, 1).unwrap();
        assert_eq!(day_at(feb, LEFT + 3. * COL - 0.1, TOP), None);
        assert_eq!(day_at(feb, LEFT + 3. * COL, TOP), Some(feb));
        assert_eq!(day_at(feb, 220., TOP + ROW * 4.5), feb.with_day(29));
        assert_eq!(day_at(feb, 278., TOP + ROW * 4.5), None);
        let aug = NaiveDate::from_ymd_opt(2026, 8, 1).unwrap();
        assert_eq!(day_at(aug, 46., TOP + ROW * 5.5), aug.with_day(31));
        assert_eq!(day_at(aug, LEFT - 1., TOP + ROW), None);
        assert_eq!(day_at(aug, LEFT + 7. * COL, TOP), None);
        assert_eq!(day_at(aug, 394., TOP - 1.), None);
        assert_eq!(day_at(aug, 46., FOOT), None);
    }

    #[test]
    fn picker_preview_is_reversible_and_handles_black_white_and_hex() {
        let mut month = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let mut cal = Calendar::default();
        cal.draft = Some(Draft::new(month, Some(&(2, "Текст".into()))));
        cal.click(&mut month, 386., 348.);
        cal.drag_color(false, 500., 500.);
        assert_eq!(
            cal.draft.as_ref().unwrap().picker.as_ref().unwrap().color(),
            0xff000000
        );
        cal.cancel();
        assert_eq!(cal.draft.as_ref().unwrap().color, 2);
        cal.click(&mut month, 386., 348.);
        cal.drag_color(false, 0., 0.);
        let p = cal.draft.as_mut().unwrap().picker.as_mut().unwrap();
        assert_eq!(p.color(), 0xffffffff);
        p.input("#12345g".into());
        cal.submit();
        cal.draft
            .as_mut()
            .unwrap()
            .picker
            .as_mut()
            .unwrap()
            .input("#1234ab".into());
        cal.submit();
        let d = cal.draft.as_ref().unwrap();
        assert_eq!((d.color, d.text.as_str()), (0xff1234ab, "Текст"));
        assert_eq!(ink_on(d.color), 0xffffffff);
        assert_eq!(ink_on(0xffffffff), 0xff000000);
    }

    #[test]
    fn listening_history_preserves_unsaved_day_and_reminder() {
        let mut month = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let mut cal = Calendar::default();
        cal.entries = Some(Entries::default());
        cal.click(&mut month, 104., 278.);
        cal.click(&mut month, 186., 318.);
        cal.click(&mut month, 80., 380.);
        let time = cal.draft.as_ref().unwrap().time.unwrap();
        cal.click(&mut month, 250., 221.);
        assert_eq!(cal.take_music_day(), Some(month));
        assert_eq!(cal.take_music_day(), None);
        let d = cal.draft.as_ref().unwrap();
        assert_eq!((d.color, d.time), (2, Some(time)));
        assert!(cal.editing() && cal.entries.as_ref().unwrap().marks.is_empty());
        cal.click(&mut month, 70., 380.);
        assert_eq!(cal.draft.as_ref().unwrap().time, None);
        cal.cancel();
        assert!(!cal.editing());
    }

    #[test]
    fn marks_survive_restart_edit_and_clear_without_overwriting_bad_data() -> io::Result<()> {
        let dir = env::temp_dir().join(format!("PulseIsland-calendar-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let file = dir.join("calendar.json");
        let a = NaiveDate::from_ymd_opt(2024, 2, 29).unwrap();
        let b = NaiveDate::from_ymd_opt(2024, 3, 29).unwrap();
        let mark = (2, "Встреча в 19:00 \u{10437}".to_owned());
        dates(&file, Some((a, Some(mark.clone()))))?;
        dates(&file, Some((b, Some((1, String::new())))))?;
        assert_eq!(dates(&file, None)?[&a], mark);
        assert_eq!(color_of(dates(&file, None)?[&a].0), 0xffffc979);
        dates(&file, Some((a, Some((0xff000002, "Цвет".into())))))?;
        assert_eq!(dates(&file, None)?[&a], (0xff000002, "Цвет".into()));
        dates(&file, Some((a, Some((4, "Новая дата".into())))))?;
        assert_eq!(dates(&file, None)?[&a], (4, "Новая дата".into()));
        dates(&file, Some((a, None)))?;
        assert_eq!(dates(&file, None)?, Dates::from([(b, (1, String::new()))]));
        for bad in ["{", r#"{"2024-02-29":[99,"text"]}"#] {
            fs::write(&file, bad)?;
            assert!(dates(&file, Some((a, None))).is_err());
            assert_eq!(fs::read_to_string(&file)?, bad);
        }
        fs::remove_file(file)?;
        fs::remove_dir(dir)
    }
}
