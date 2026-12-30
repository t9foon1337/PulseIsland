use crate::{
    glass::Art,
    paint::{Canvas, FOG, HOT, SOFT, SUB, WHITE},
    player::{write_atomic, Backend},
};
use chrono::{Datelike, Local, NaiveDate, NaiveDateTime};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, HashMap, VecDeque},
    fmt::Write,
    fs, io,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, Sender},
    thread::{self, JoinHandle},
    time::Instant,
};
use yamusic_core::api::Track;

// Local wall time preserves the calendar day even after a time-zone change.
// A bookmark has a position (including 0.0); only actual plays have None.
type Entry = (
    NaiveDateTime,
    String,
    String,
    Vec<(String, String)>,
    Option<u32>,
    Option<f32>,
);
type History = BTreeMap<NaiveDate, Day>;
type Reply = io::Result<History>;

#[derive(Default)]
struct Day {
    entries: Vec<Entry>,
    color: Option<u32>,
}

impl Day {
    fn rank(&mut self) {
        let mut counts = HashMap::new();
        let mut best = 0;
        for (_, id, _, _, color, moment) in &self.entries {
            if moment.is_some() {
                continue;
            }
            let (n, cover) = counts.entry(id).or_insert((0, None));
            *n += 1;
            *cover = color.or(*cover);
            // Ties go to the most recently played track.
            if *n >= best {
                best = *n;
                self.color = *cover;
            }
        }
    }
}

fn valid(entry: &Entry) -> bool {
    let (_, id, title, _, color, moment) = entry;
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_:".contains(&b))
        && !title.trim().is_empty()
        && color.is_none_or(|c| c >> 24 == 255)
        && moment.is_none_or(|s| s.is_finite() && s >= 0.)
}

fn month_file(dir: &Path, at: NaiveDateTime) -> PathBuf {
    dir.join(format!("{}.json", at.format("%Y-%m")))
}

// One atomic file per month. Re-read the affected shard before changing it:
// an unreadable file, a foreign account or an unknown version is never reset.
fn month(path: &Path, uid: &str, change: Option<&Entry>) -> Reply {
    let mut entries = match fs::read(path) {
        Ok(data) => {
            let (version, owner, entries): (u8, String, Vec<Entry>) =
                serde_json::from_slice(&data)?;
            let first = entries.first().map(|e| (e.0.year(), e.0.month()));
            if version != 1
                || owner != uid
                || entries
                    .first()
                    .is_some_and(|e| month_file(path.parent().unwrap(), e.0) != path)
                || entries
                    .iter()
                    .any(|e| !valid(e) || Some((e.0.year(), e.0.month())) != first)
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            entries
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound && change.is_some() => Vec::new(),
        Err(e) => return Err(e),
    };
    if let Some(new) = change {
        // A late cover upgrades its original play, not a second listening.
        if let Some(old) = entries
            .iter_mut()
            .rev()
            .find(|e| e.1 == new.1 && e.5 == new.5 && (e.0 == new.0 || new.5.is_some()))
        {
            old.4 = new.4.or(old.4);
        } else {
            entries.push(new.clone());
        }
        write_atomic(path, &serde_json::to_vec(&(1, uid, &entries))?)?;
        entries.retain(|e| e.0.date() == new.0.date());
    }
    let mut dates = History::new();
    for entry in entries {
        dates.entry(entry.0.date()).or_default().entries.push(entry);
    }
    for day in dates.values_mut() {
        day.rank();
    }
    Ok(dates)
}

fn load(dir: &Path, uid: &str) -> Reply {
    let mut dates = History::new();
    let files = match fs::read_dir(dir) {
        Ok(files) => files,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(dates),
        Err(e) => return Err(e),
    };
    for file in files {
        let path = file?.path();
        if path.extension().is_some_and(|ext| ext == "json") {
            dates.extend(month(&path, uid, None)?);
        }
    }
    Ok(dates)
}

fn worker(root: PathBuf, uid: String, requests: Receiver<Option<Entry>>, replies: Sender<Reply>) {
    // Encode rather than sanitize: no path components or case-insensitive collisions.
    let mut key = String::with_capacity(uid.len() * 2);
    for byte in uid.bytes() {
        let _ = write!(key, "{byte:02x}");
    }
    let dir = root.join(key);
    loop {
        let result = load(&dir, &uid);
        let ready = result.is_ok();
        if replies.send(result).is_err() {
            return;
        }
        if ready {
            break;
        }
        if requests.recv().is_err() {
            return;
        }
    }
    // None is an explicit retry. Keep unsaved changes in order behind the failure.
    let mut pending = VecDeque::new();
    for request in requests {
        if let Some(entry) = request {
            pending.push_back(entry);
            if pending.len() > 1 {
                continue;
            }
        }
        while let Some(entry) = pending.front() {
            let result = month(&month_file(&dir, entry.0), &uid, Some(entry));
            let failed = result.is_err();
            // Drain accepted writes even if the UI has already closed or switched user.
            let _ = replies.send(result);
            if failed {
                break;
            }
            pending.pop_front();
        }
    }
}

#[derive(Default)]
struct Listen {
    id: String,
    sample: Option<(Instant, f32, bool)>,
    heard: f32,
    counted: bool,
    cover: Option<u32>,
    waiting_for_art: Option<NaiveDateTime>,
    progressing: bool,
}

impl Listen {
    fn advance(&mut self, id: &str, now: Instant, pos: f32, duration: f32, playing: bool) -> bool {
        if self.id != id {
            *self = Self {
                id: id.into(),
                ..Self::default()
            };
        }
        if !pos.is_finite() || pos < 0. {
            self.progressing = false;
            self.sample = None;
            return false;
        }
        let Some((then, prev, live)) = self.sample.replace((now, pos, playing)) else {
            return false;
        };
        let elapsed = now.duration_since(then).as_secs_f32();
        if elapsed > 5. {
            self.progressing = false;
            return false;
        }
        // Only a plausible end-to-start wrap arms another play of the same id.
        // Ordinary seeks (including going back to 0:00) and pauses keep the latch.
        if self.progressing
            && (live || playing)
            && duration > 0.
            && prev > duration * 0.75
            && pos < duration * 0.25
            && (duration - prev).abs() + pos <= elapsed + 0.35
        {
            self.heard = 0.;
            self.counted = false;
            self.waiting_for_art = None;
            self.progressing = false;
            return false;
        }
        let progress = pos - prev;
        if !playing || !live {
            if progress.abs() > 0.25 {
                self.progressing = false;
            }
            return false;
        }
        // A stalled backend may repeatedly interpolate the same second before
        // resyncing. Don't charge that interval twice after a small correction.
        if (-1.25..0.).contains(&progress) {
            self.sample = Some((now, prev, playing));
        }
        if progress != 0. {
            self.progressing = progress > 0. && progress <= elapsed + 0.25;
        }
        if self.counted || !self.progressing || progress <= 0. {
            return false;
        }
        // The player interpolates positions and periodically resyncs. Neither a
        // frozen decoder nor a forward seek should buy listening time.
        self.heard += progress.min(elapsed);
        let threshold = if duration > 0. {
            (duration * 0.5).min(10.)
        } else {
            10.
        };
        self.counted = self.heard >= threshold;
        self.counted
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Section {
    #[default]
    History,
    Tracks,
    Artists,
    Moments,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Period {
    #[default]
    All,
    Day,
    Week,
    Month,
}

const SECTIONS: [(Section, &str, f32, f32); 4] = [
    (Section::History, "История", 16., 92.),
    (Section::Tracks, "Топ треков", 108., 104.),
    (Section::Artists, "Топ артистов", 212., 118.),
    (Section::Moments, "Моменты", 330., 94.),
];
const PERIODS: [(Period, &str, f32, f32); 4] = [
    (Period::All, "Все", 16., 42.),
    (Period::Day, "День", 58., 50.),
    (Period::Week, "Неделя", 108., 66.),
    (Period::Month, "Месяц", 174., 62.),
];
const TOP: f32 = 261.;
const ROW: f32 = 44.;
const VISIBLE: usize = 5;

#[derive(Clone, Copy)]
struct Hit {
    day: NaiveDate,
    index: usize,
    artist: Option<usize>,
    plays: usize,
}

#[derive(Default)]
struct View {
    section: Section,
    period: Period,
    selected: Option<NaiveDate>,
    built_for: Option<NaiveDate>,
    caption: String,
    rows: Vec<Hit>,
    offset: usize,
}

impl View {
    fn rebuild<'a>(&mut self, data: &'a History, anchor: NaiveDate) {
        self.rows.clear();
        let mut ranks = HashMap::new();
        let mut total = 0;
        for (&day, items) in data.iter().rev() {
            let included = match self.period {
                Period::All => true,
                Period::Day => day == anchor,
                Period::Week => day.iso_week() == anchor.iso_week(),
                Period::Month => (day.year(), day.month()) == (anchor.year(), anchor.month()),
            };
            if !included {
                continue;
            }
            for (index, (_, id, _, artists, _, sec)) in items.entries.iter().enumerate().rev() {
                if sec.is_some() != (self.section == Section::Moments) {
                    continue;
                }
                total += 1;
                let hit = Hit {
                    day,
                    index,
                    artist: None,
                    plays: 1,
                };
                // The newest track is also the replay target for an artist.
                let mut rank = |key: &'a str, artist| {
                    let slot = *ranks.entry(key).or_insert_with(|| {
                        self.rows.push(Hit {
                            artist,
                            plays: 0,
                            ..hit
                        });
                        self.rows.len() - 1
                    });
                    self.rows[slot].plays += 1;
                };
                match self.section {
                    Section::History | Section::Moments => self.rows.push(hit),
                    Section::Tracks => rank(id, None),
                    Section::Artists => {
                        for (i, (key, _)) in artists.iter().enumerate() {
                            rank(key, Some(i));
                        }
                    }
                }
            }
        }
        if !ranks.is_empty() {
            self.rows.sort_by_key(|row| Reverse(row.plays));
        }
        self.caption = match self.period {
            Period::All if self.section == Section::Moments => format!("Закладок: {total}"),
            Period::All => format!("Прослушиваний: {total}"),
            Period::Day => format!("{}   ·   {total}", anchor.format("%d.%m.%Y")),
            Period::Week => {
                let week = anchor.iso_week();
                format!("Неделя {} / {}   ·   {total}", week.week(), week.year())
            }
            Period::Month => format!("{}   ·   {total}", anchor.format("%m.%Y")),
        };
        self.offset = self.offset.min(self.rows.len().saturating_sub(VISIBLE));
        self.built_for = Some(anchor);
    }
}

#[derive(Default)]
pub struct Journal {
    uid: String,
    requests: Option<Sender<Option<Entry>>>,
    replies: Option<Receiver<Reply>>,
    job: Option<JoinHandle<()>>,
    loaded: bool,
    failed: bool,
    pending: usize,
    data: History,
    listen: Listen,
    view: View,
    label: String,
}

impl Journal {
    fn bind(&mut self, root: PathBuf, uid: &str) {
        let previous = self.job.take();
        *self = Self::default();
        if uid.is_empty() {
            self.job = previous;
            return;
        }
        self.uid = uid.to_owned();
        let user = uid.to_owned();
        let (send, requests) = mpsc::channel();
        let (replies, receive) = mpsc::channel();
        self.requests = Some(send);
        self.replies = Some(receive);
        // New channels isolate stale replies. The next reader waits off-thread
        // for the previous writer, including a fast logout/login to the same uid.
        self.job = Some(thread::spawn(move || {
            if let Some(job) = previous {
                let _ = job.join();
            }
            worker(root, user, requests, replies);
        }));
    }

    fn apply(&mut self, result: Reply) {
        self.failed = result.is_err();
        if let Ok(data) = result {
            if self.loaded {
                self.pending -= 1;
                self.data.extend(data);
            } else {
                self.loaded = true;
                self.data = data;
            }
            self.view.built_for = None;
        }
    }

    fn record(&mut self, song: &Track, time: NaiveDateTime, sec: Option<f32>) -> bool {
        let mut artists: Vec<(String, String)> = Vec::with_capacity(song.artist_list.len());
        for artist in &song.artist_list {
            let key = if artist.id.is_empty() {
                &artist.name
            } else {
                &artist.id
            };
            if !artist.name.is_empty() && !artists.iter().any(|(id, _)| id == key) {
                artists.push((key.clone(), artist.name.clone()));
            }
        }
        if artists.is_empty() && !song.artists.is_empty() {
            artists.push((song.artists.clone(), song.artists.clone()));
        }
        let color = self.listen.cover.or_else(|| {
            song.color
                .map(|[r, g, b]| u32::from_be_bytes([255, r, g, b]))
        });
        let entry = (
            time,
            song.id.clone(),
            song.title.clone(),
            artists,
            color,
            sec,
        );
        if !valid(&entry) {
            return false;
        }
        if self
            .requests
            .as_ref()
            .is_some_and(|tx| tx.send(Some(entry)).is_ok())
        {
            self.pending += 1;
            true
        } else {
            self.failed = true;
            false
        }
    }

    pub fn tick(&mut self, b: &Backend, song: Option<&Track>, art: Option<&Art>) {
        if self.uid != b.account() {
            self.bind(yamusic_core::config::dir().join("journal"), b.account());
        }
        while let Some(reply) = self.replies.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.apply(reply);
        }
        let Some(song) = song.filter(|s| self.loaded && s.id == b.id && !s.id.is_empty()) else {
            self.listen = Listen::default();
            return;
        };
        let duration = if b.duration > 0. {
            b.duration
        } else {
            song.duration_ms as f32 / 1000.
        };
        let heard = self
            .listen
            .advance(&song.id, Instant::now(), b.position, duration, b.playing);
        if let Some(art) = art.filter(|_| self.listen.cover.is_none()) {
            let [r, g, b] = art.colors[0].map(|v| v.round() as u8);
            self.listen.cover = Some(u32::from_be_bytes([255, r, g, b]));
            if let Some(at) = self.listen.waiting_for_art.take() {
                self.record(song, at, None);
            }
        }
        if heard {
            let at = Local::now().naive_local();
            if self.record(song, at, None) && self.listen.cover.is_none() {
                self.listen.waiting_for_art = Some(at);
            }
        }
    }

    pub fn color(&self, day: NaiveDate) -> Option<u32> {
        self.data.get(&day)?.color
    }

    pub fn save_moment(&mut self, song: &Track, sec: f32) -> bool {
        if !self.loaded
            || self.failed
            || song.id != self.listen.id
            || !sec.is_finite()
            || sec < 0.
            || (song.duration_ms != 0 && sec > song.duration_ms as f32 / 1000.)
        {
            return false;
        }
        if self.data.values().rev().any(|day| {
            day.entries
                .iter()
                .rev()
                .any(|e| e.1 == song.id && e.5 == Some(sec))
        }) {
            return true;
        }
        self.record(song, Local::now().naive_local(), Some(sec))
    }

    pub fn open_day(&mut self, day: NaiveDate) {
        self.view = View {
            selected: Some(day),
            period: Period::Day,
            ..View::default()
        };
    }

    pub fn home(&mut self) {
        self.view = View::default();
    }

    pub fn scroll(&mut self, d: i32) {
        let v = &mut self.view;
        v.offset = v
            .offset
            .saturating_add_signed(-(d as isize))
            .min(v.rows.len().saturating_sub(VISIBLE));
    }

    pub fn click(&mut self, x: f32, y: f32) -> Option<(String, f32)> {
        if !(16.0..424.).contains(&x) || !(198.0..486.).contains(&y) {
            return None;
        }
        if self.failed
            && ((!self.loaded && (146.0..294.).contains(&x) && (370.0..404.).contains(&y))
                || (self.loaded && x >= 240. && (232.0..259.).contains(&y)))
        {
            if self
                .requests
                .as_ref()
                .is_some_and(|tx| tx.send(None).is_ok())
            {
                self.failed = false;
            }
            return None;
        }
        if !self.loaded {
            return None;
        }
        let v = &mut self.view;
        if y < 229. {
            v.section = SECTIONS
                .iter()
                .find(|(_, _, left, w)| (*left..left + w).contains(&x))?
                .0;
        } else if (232.0..259.).contains(&y) {
            v.period = PERIODS
                .iter()
                .find(|(_, _, left, w)| (*left..left + w).contains(&x))?
                .0;
            if v.period == Period::All {
                v.selected = None;
            }
        } else if (TOP..TOP + ROW * VISIBLE as f32).contains(&y) && v.built_for.is_some() {
            let hit = v.rows.get(v.offset + ((y - TOP) / ROW) as usize)?;
            let e = &self.data[&hit.day].entries[hit.index];
            return Some((e.1.clone(), e.5.unwrap_or(0.)));
        } else {
            return None;
        }
        v.offset = 0;
        v.built_for = None;
        None
    }

    pub fn paint(&mut self, c: &mut Canvas) {
        if !self.loaded {
            let (title, hint) = if self.uid.is_empty() {
                (
                    "Войдите в Яндекс Музыку",
                    "История и моменты хранятся на этом устройстве",
                )
            } else if self.failed {
                (
                    "Не удалось открыть журнал",
                    "Проверьте файлы и доступ к папке PulseIsland в AppData",
                )
            } else {
                ("Открываем журнал…", "Читаем историю на этом устройстве")
            };
            c.icon("journal", 220., 282., 28., SOFT);
            c.center(1, 16., title, 20., 324., 400., WHITE);
            c.center(0, 12., hint, 20., 347., 400., SOFT);
            if self.failed {
                c.pill(146., 370., 148., 34., HOT);
                c.center(1, 13., "Повторить", 146., 387., 148., WHITE);
            }
            return;
        }
        let v = &mut self.view;
        let anchor = v.selected.unwrap_or_else(|| Local::now().date_naive());
        if v.built_for != Some(anchor) {
            v.rebuild(&self.data, anchor);
        }
        c.pill(16., 198., 408., 31., FOG);
        for (section, label, x, w) in SECTIONS {
            let active = section == v.section;
            if active {
                c.pill(x + 2., 200., w - 4., 27., HOT);
            }
            c.center(
                1,
                12.5,
                label,
                x,
                213.,
                w,
                if active { WHITE } else { SOFT },
            );
        }
        for (period, label, x, w) in PERIODS {
            let active = period == v.period;
            if active {
                c.pill(x, 234., w, 23., FOG);
            }
            c.center(1, 12., label, x, 245., w, if active { WHITE } else { SUB });
        }
        let caption = if self.failed {
            c.pill(240., 232., 184., 27., HOT);
            "Не записано · Повторить"
        } else if self.pending > 0 {
            "Сохраняем…"
        } else {
            &v.caption
        };
        c.center(
            0,
            12.,
            caption,
            240.,
            245.,
            184.,
            if self.failed { WHITE } else { SOFT },
        );
        if v.rows.is_empty() {
            let (title, hint) = if v.period != Period::All {
                (
                    "За этот период записей нет",
                    "Выберите «Все» или другую дату в календаре",
                )
            } else if v.section == Section::Moments {
                (
                    "Здесь будут любимые моменты",
                    "Нажмите на закладку в плеере, чтобы запомнить секунду",
                )
            } else if v.section == Section::Artists && !self.data.is_empty() {
                (
                    "Пока нет исполнителей",
                    "Включите трек с указанным исполнителем",
                )
            } else {
                (
                    "Включите музыку",
                    "Прослушанные треки появятся здесь автоматически",
                )
            };
            c.icon(
                if v.section == Section::Moments {
                    "bookmark"
                } else {
                    "history"
                },
                220.,
                324.,
                25.,
                SOFT,
            );
            c.center(1, 15., title, 20., 365., 400., WHITE);
            c.center(0, 12., hint, 20., 389., 400., SOFT);
            return;
        }
        let ranked = matches!(v.section, Section::Tracks | Section::Artists);
        let buf = &mut self.label;
        for (i, hit) in v.rows.iter().skip(v.offset).take(VISIBLE).enumerate() {
            let (at, _, title, artists, color, sec) = &self.data[&hit.day].entries[hit.index];
            let y = TOP + ROW * (i as f32 + 0.5);
            if ranked {
                buf.clear();
                let _ = write!(buf, "{}", v.offset + i + 1);
                c.center(1, 13., buf, 16., y, 34., SUB);
            } else {
                c.pill(23., y - 7., 14., 14., HOT);
                if let Some(color) = color {
                    c.swatch(25., y - 5., 10., 10., *color);
                }
            }
            let left = if ranked { 54. } else { 46. };
            let width = 339. - left;
            if let Some(artist) = hit.artist {
                c.text(1, 14., &artists[artist].1, left, y - 8., width, WHITE);
                c.text(0, 12., title, left, y + 9., width, SOFT);
            } else {
                c.text(1, 14., title, left, y - 8., width, WHITE);
                buf.clear();
                for (_, name) in artists {
                    if !buf.is_empty() {
                        buf.push_str(", ");
                    }
                    buf.push_str(name);
                }
                c.text(
                    0,
                    12.,
                    if buf.is_empty() {
                        "Без исполнителя"
                    } else {
                        buf
                    },
                    left,
                    y + 9.,
                    width,
                    SOFT,
                );
            }
            buf.clear();
            if ranked {
                let _ = write!(buf, "×{}", hit.plays);
                c.center(1, 14., buf, 343., y, 72., WHITE);
            } else {
                if let Some(sec) = sec {
                    let seconds = *sec as u32;
                    let _ = write!(buf, "{}:{:02}", seconds / 60, seconds % 60);
                } else {
                    let _ = write!(buf, "{}", at.format("%H:%M"));
                }
                c.center(1, 13., buf, 343., y - 8., 72., WHITE);
                buf.clear();
                let _ = write!(buf, "{}", at.format("%d.%m.%y"));
                c.center(0, 11., buf, 343., y + 9., 72., SUB);
            }
        }
        if v.rows.len() > VISIBLE {
            let h = ROW * VISIBLE as f32;
            let size = (h * VISIBLE as f32 / v.rows.len() as f32).max(14.);
            let y = TOP + (h - size) * v.offset as f32 / (v.rows.len() - VISIBLE) as f32;
            c.pill(420., y, 3., size, HOT);
        }
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        self.requests.take();
        if let Some(job) = self.job.take() {
            let _ = job.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn seeks_stalls_and_pauses_are_not_plays_but_a_full_wrap_is() {
        let mut listen = Listen::default();
        let start = Instant::now();
        let mut step =
            |t, pos, live| listen.advance("7", start + Duration::from_secs(t), pos, 60., live);
        for n in 0..=4 {
            assert!(!step(n, n as f32, true));
        }
        assert!(!step(5, 40., true));
        assert!(!step(6, 40., true));
        assert!(!step(7, 40., false));
        assert!(!step(70, 40., true));
        for n in 1..=6 {
            assert_eq!(step(70 + n, 40. + n as f32, true), n == 6);
        }
        for n in 0..=59 {
            assert!(!step(77 + n, n as f32, true));
        }
        assert!(!step(137, 0., false));
        for n in 0..=10 {
            assert_eq!(step(138 + n, n as f32, true), n == 10);
        }
        assert!(!step(149, 60., true));
        for n in 0..=11 {
            assert!(!step(150 + n, n as f32, true));
        }
    }

    fn receive(j: &mut Journal) {
        let reply = j
            .replies
            .as_ref()
            .unwrap()
            .recv_timeout(Duration::from_secs(2))
            .unwrap();
        j.apply(reply);
    }

    #[test]
    fn writes_drain_across_users_and_restart_without_overwriting_corruption() -> io::Result<()> {
        let root = std::env::temp_dir().join(format!("PulseIsland-journal-{}", std::process::id()));
        fs::create_dir(&root)?;
        let song = yamusic_core::api::parse_track(&serde_json::json!({
            "id": 7, "title": "Запись", "artists": [{"id": 1, "name": "Артист"}]
        }))
        .unwrap();
        let mut j = Journal::default();
        j.bind(root.clone(), "A");
        receive(&mut j);
        j.listen.id = song.id.clone();
        assert!(!j.save_moment(&song, f32::NAN));
        assert!(j.save_moment(&song, 19.875));
        j.bind(root.clone(), "a");
        receive(&mut j);
        assert!(j.loaded && j.data.is_empty());
        drop(j);
        let mut j = Journal::default();
        j.bind(root.clone(), "A");
        receive(&mut j);
        let day = *j.data.keys().next().unwrap();
        assert_eq!(j.color(day), None);
        j.click(381., 213.);
        j.view.rebuild(&j.data, day);
        assert_eq!(j.click(50., TOP + 1.), Some((song.id.clone(), 19.875)));
        let file = fs::read_dir(root.join("41"))?.next().unwrap()?.path();
        let at = j.data[&day].entries[0].0;
        for bad in ["{", r#"[1,"a",[]]"#, r#"[2,"A",[]]"#] {
            fs::write(&file, bad)?;
            assert!(month(
                &file,
                "A",
                Some(&(at, "7".into(), "Название".into(), vec![], None, None))
            )
            .is_err());
            assert_eq!(fs::read_to_string(&file)?, bad);
        }
        drop(j);
        fs::remove_dir_all(root)
    }

    #[test]
    fn day_color_ignores_bookmarks_and_artist_rank_crosses_iso_year() {
        let dec = NaiveDate::from_ymd_opt(2026, 12, 31).unwrap();
        let jan = dec.succ_opt().unwrap();
        let mut j = Journal::default();
        for (date, id, tint, moment) in [
            (dec, "1", Some(0xff112233), None),
            (dec, "1", None, None),
            (dec, "2", Some(0xff778899), None),
            (dec, "2", Some(0xff778899), Some(0.)),
            (jan, "2", Some(0xff778899), None),
        ] {
            let day = j.data.entry(date).or_default();
            day.entries.push((
                date.and_hms_opt(1, 0, 0).unwrap(),
                id.into(),
                "Трек".into(),
                vec![("7".into(), "Общий артист".into()), (id.into(), id.into())],
                tint,
                moment,
            ));
            day.rank();
        }
        assert_eq!(j.color(dec), Some(0xff112233));
        j.open_day(dec);
        j.view.rebuild(&j.data, dec);
        assert_eq!(j.view.rows.len(), 3);
        j.view.section = Section::Artists;
        j.view.period = Period::Week;
        j.view.rebuild(&j.data, dec);
        assert_eq!(j.view.rows[0].plays, 4);
        j.view.section = Section::Tracks;
        j.view.period = Period::Month;
        j.view.rebuild(&j.data, dec);
        assert_eq!(j.view.rows[0].plays, 2);
        assert_eq!(j.view.rows[1].plays, 1);
    }
}
