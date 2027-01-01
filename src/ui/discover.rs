mod field;

use super::{clock, ease, tracks_back_at};
use crate::{
    glass::Art,
    paint::{Canvas, FOG, HOT, SOFT, WHITE},
    player::{background, completed, Backend, Job},
};
use field::Field;
use std::collections::HashMap;
use windows_sys::Win32::{Foundation::HWND, UI::WindowsAndMessaging::MSG};
use yamusic_core::{
    api::{album_card, artist_card, Api, Card, Named, Track},
    fmt::tracks_word,
    player::{ListKind, Source},
};

const VISIBLE: usize = 5;
const TOP: f32 = 266.;
const STEP: f32 = 42.;
pub(super) const ARTIST_X: f32 = 378.;
const PERSON: &str = "\u{e77b}";

#[derive(Clone, Copy, Default, PartialEq)]
enum Page {
    #[default]
    Search,
    Artist,
    Album,
    Credits,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Tab {
    #[default]
    Tracks,
    Artists,
    Albums,
}

impl Tab {
    fn label(self) -> &'static str {
        match self {
            Self::Tracks => "Треки",
            Self::Artists => "Исполнители",
            Self::Albums => "Альбомы",
        }
    }
}

fn numeric(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())
}

fn artists(track: &Track) -> impl Iterator<Item = &Named> {
    track
        .artist_list
        .iter()
        .flat_map(|a| std::iter::once(a).chain(&a.decomposed))
        .filter(|a| !a.various && numeric(&a.id) && !a.name.trim().is_empty())
}

pub(super) fn artist_icon(track: &Track, current: Option<&str>) -> Option<&'static str> {
    let mut names = artists(track);
    let first = names.next()?;
    if names.any(|a| a.id != first.id) {
        Some("people")
    } else {
        (current != Some(first.id.as_str())).then_some(PERSON)
    }
}

pub(super) fn artist_button(c: &mut Canvas, icon: &str, y: f32, hover: f32) {
    c.pill(383., y - 14., 28., 28., FOG);
    c.glow(383., y - 14., 28., 28., hover);
    c.icon(
        icon,
        397.,
        y,
        if icon == PERSON { 14. } else { 18. } + hover,
        WHITE,
    );
}

fn target(card: &Card) -> Option<(Page, &str)> {
    let (kind, id) = card.target.split_once(':')?;
    let page = match kind {
        "artist" => Page::Artist,
        "album" => Page::Album,
        _ => return None,
    };
    numeric(id).then_some((page, id))
}

#[derive(Default)]
enum Rows {
    #[default]
    Waiting,
    Failed(&'static str),
    Tracks(Vec<Track>),
    Cards(Vec<Card>),
}

fn load(api: Api, page: Page, key: &str, tab: Tab) -> Result<Rows, &'static str> {
    if page != Page::Search && !numeric(key) {
        return Err("Этот раздел недоступен");
    }
    let mut rows = match page {
        Page::Search => match tab {
            Tab::Tracks => api.search(key, "track").map(|s| Rows::Tracks(s.tracks)),
            Tab::Artists => api
                .search(key, "artist")
                .map(|s| Rows::Cards(s.artists.iter().map(artist_card).collect())),
            Tab::Albums => api
                .search(key, "album")
                .map(|s| Rows::Cards(s.albums.iter().map(album_card).collect())),
        },
        Page::Artist if tab == Tab::Albums => {
            api.artist_albums(key, "direct-albums").map(Rows::Cards)
        }
        Page::Artist => api.artist_tracks(key).map(Rows::Tracks),
        Page::Album => api.album(key).map(|(_, tracks)| Rows::Tracks(tracks)),
        Page::Credits => unreachable!("Performer choices are local"),
    }
    .map_err(|_| "Не удалось загрузить музыку")?;
    match &mut rows {
        Rows::Tracks(tracks) => tracks.retain(|t| numeric(&t.id) && !t.is_nonmusic()),
        Rows::Cards(cards) => cards.retain(|c| target(c).is_some()),
        _ => unreachable!(),
    }
    Ok(rows)
}

// A receiver belongs to one query and tab. Replacing the view drops its replies;
// returning to a cached tab never restarts a long artist discography request.
#[derive(Default)]
struct Panel {
    job: Job<Rows>,
    rows: Rows,
    at: usize,
}

impl Panel {
    fn len(&self) -> usize {
        match &self.rows {
            Rows::Tracks(tracks) => tracks.len(),
            Rows::Cards(cards) => cards.len(),
            _ => 0,
        }
    }

    fn row_at(&self, x: f32, y: f32) -> Option<usize> {
        if !(14.0..426.).contains(&x) || y < TOP {
            return None;
        }
        let n = ((y - TOP) / STEP) as usize;
        (n < VISIBLE && self.at + n < self.len()).then_some(n)
    }
}

#[derive(Default)]
struct View {
    page: Page,
    key: String, // Trimmed search text or a numeric catalog id.
    title: String,
    tab: Tab,
    panels: [Panel; 3],
}

impl View {
    fn tabs(&self) -> &'static [Tab] {
        match self.page {
            Page::Search => &[Tab::Tracks, Tab::Artists, Tab::Albums],
            Page::Artist => &[Tab::Tracks, Tab::Albums],
            Page::Album | Page::Credits => &[],
        }
    }

    fn tab_at(&self, x: f32, y: f32) -> Option<Tab> {
        if !(24.0..416.).contains(&x) || !(236.0..263.).contains(&y) {
            return None;
        }
        let tabs = self.tabs();
        tabs.get(((x - 24.) * tabs.len() as f32 / 392.) as usize)
            .copied()
    }

    fn panel(&self) -> &Panel {
        &self.panels[self.tab as usize]
    }

    fn panel_mut(&mut self) -> &mut Panel {
        &mut self.panels[self.tab as usize]
    }

    fn request(&mut self, api: Option<Api>) {
        let Some(api) = api else {
            self.panel_mut().rows = Rows::Failed("Нет подключения к Яндекс Музыке");
            return;
        };
        let (page, key, tab) = (self.page, self.key.clone(), self.tab);
        self.panel_mut().job = background(move || load(api, page, &key, tab));
    }

    fn artist_id(&self) -> Option<&str> {
        (self.page == Page::Artist).then_some(&self.key)
    }

    fn performers(track: &Track) -> Option<Self> {
        let mut names = artists(track);
        let first = names.next()?;
        if !names.any(|a| a.id != first.id) {
            return Some(Self {
                page: Page::Artist,
                key: first.id.clone(),
                title: first.name.clone(),
                ..Self::default()
            });
        }
        let mut seen = std::collections::HashSet::new();
        let cards = artists(track)
            .filter(|a| seen.insert(&a.id))
            .map(|a| Card {
                title: a.name.clone(),
                target: yamusic_core::api::target::artist(&a.id),
                covers: a.cover.iter().cloned().collect(),
                ..Card::default()
            })
            .collect();
        let mut view = Self {
            page: Page::Credits,
            key: track.id.clone(),
            title: track.title.clone(),
            tab: Tab::Artists,
            ..Self::default()
        };
        view.panel_mut().rows = Rows::Cards(cards);
        Some(view)
    }

    fn source(&self, first: &Track) -> Source {
        let (kind, id, title) = match self.page {
            Page::Search => (ListKind::Tracks, &first.id, format!("Поиск: {}", self.key)),
            Page::Artist => (ListKind::Artist, &self.key, self.title.clone()),
            Page::Album => (ListKind::Album, &self.key, self.title.clone()),
            Page::Credits => unreachable!("Performer choices have no playable rows"),
        };
        Source::List {
            kind,
            id: id.clone(),
            title,
        }
    }
}

#[derive(Default)]
pub(super) struct Discover {
    field: Field,
    view: View,
    history: Vec<View>,
    debounce: f32,
    fade: f32,
    back: f32,
    focus: f32,
    clear: f32,
    retry: f32,
    tabs: [f32; 3],
    rows: [f32; VISIBLE],
    artists: [f32; VISIBLE],
}

fn field_at(x: f32, y: f32) -> bool {
    (60.0..414.).contains(&x) && (199.0..231.).contains(&y)
}

fn retry_at(x: f32, y: f32) -> bool {
    (158.0..282.).contains(&x) && (372.0..404.).contains(&y)
}

impl Discover {
    pub(super) fn open(&mut self) {
        self.blur();
        *self = Self::default();
        self.field.focus();
    }

    pub(super) fn performers(&mut self, track: &Track, nested: bool) -> bool {
        let Some(view) = View::performers(track) else {
            return false;
        };
        self.blur();
        if nested {
            self.push(view);
        } else {
            *self = Self {
                view,
                ..Self::default()
            };
        }
        true
    }

    fn push(&mut self, view: View) {
        if view.page == self.view.page && view.key == self.view.key {
            return;
        }
        if self.view.page == Page::Credits
            && self
                .history
                .last()
                .is_some_and(|prev| prev.page == view.page && prev.key == view.key)
        {
            self.view = self.history.pop().unwrap();
        } else {
            self.history.push(std::mem::replace(&mut self.view, view));
        }
        self.fade = 0.;
    }

    pub(super) fn editing(&self) -> bool {
        self.field.editing()
    }

    pub(super) fn blur(&mut self) {
        self.field.blur();
    }

    fn sync_query(&mut self) {
        let text = self.field.text().trim();
        if self.view.page == Page::Search && text != self.view.key {
            self.view.key.clear();
            self.view.key.push_str(text);
            self.view.panels = Default::default();
            self.debounce = if text.is_empty() { 0. } else { 0.28 };
        }
    }

    pub(super) fn input(&mut self, hwnd: HWND, msg: Option<&MSG>) -> bool {
        let consumed = self.field.input(hwnd, msg);
        self.sync_query();
        consumed
    }

    pub(super) fn tick(&mut self, dt: f32, mouse: (f32, f32), b: &Backend) -> bool {
        if !b.ready {
            self.blur();
            *self = Self::default();
            return false;
        }
        self.sync_query();
        self.debounce = (self.debounce - dt).max(0.);
        let panel = self.view.panel();
        if !self.view.key.is_empty()
            && self.debounce == 0.
            && matches!(panel.rows, Rows::Waiting)
            && panel.job.is_none()
        {
            self.view.request(b.api());
        }
        let panel = self.view.panel_mut();
        if let Some(reply) = completed(&mut panel.job) {
            panel.rows = reply.unwrap_or_else(Rows::Failed);
            self.fade = 0.;
        }
        let (x, y) = mouse;
        let row = panel.row_at(x, y);
        let failed = matches!(panel.rows, Rows::Failed(_));
        let tab = self.view.tab_at(x, y);
        let field = self.view.page == Page::Search && field_at(x, y);
        let focus = self.editing() || field;
        let mut moving = ease(&mut self.fade, true, dt);
        moving |= ease(&mut self.back, tracks_back_at(x, y), dt);
        moving |= ease(&mut self.focus, focus, dt);
        moving |= ease(&mut self.clear, field && x >= 380., dt);
        moving |= ease(&mut self.retry, failed && retry_at(x, y), dt);
        for (i, h) in self.tabs.iter_mut().enumerate() {
            moving |= ease(h, tab.map(|t| t as usize) == Some(i), dt);
        }
        for i in 0..VISIBLE {
            moving |= ease(&mut self.rows[i], row == Some(i), dt);
            moving |= ease(&mut self.artists[i], row == Some(i) && x >= ARTIST_X, dt);
        }
        moving
    }

    pub(super) fn cover(&self, n: usize) -> Option<&String> {
        let panel = self.view.panel();
        let i = panel.at + n;
        match &panel.rows {
            Rows::Tracks(tracks) => tracks.get(i)?.cover.as_ref(),
            Rows::Cards(cards) => cards.get(i)?.covers.first(),
            _ => None,
        }
    }

    pub(super) fn scroll(&mut self, d: i32) {
        let panel = self.view.panel_mut();
        panel.at = panel
            .at
            .saturating_add_signed(-(d as isize))
            .min(panel.len().saturating_sub(VISIBLE));
    }

    pub(super) fn click(&mut self, x: f32, y: f32, b: &mut Backend) -> bool {
        if b.ready && self.view.page == Page::Search && field_at(x, y) {
            self.field.focus();
            if x >= 380. && !self.field.text().is_empty() {
                self.field.clear();
                self.sync_query();
            } else {
                self.field.place(x);
            }
            return true;
        }
        if tracks_back_at(x, y) {
            self.blur();
            let Some(view) = self.history.pop() else {
                return false;
            };
            self.view = view;
            self.fade = 0.;
            return true;
        }
        if !b.ready {
            return true;
        }
        if let Some(tab) = self.view.tab_at(x, y) {
            if tab != self.view.tab {
                if self.view.page == Page::Search && self.view.key.is_empty() {
                    self.field.focus();
                }
                self.view.tab = tab;
                self.fade = 0.;
            }
            return true;
        }
        self.blur();
        let panel = self.view.panel();
        if matches!(panel.rows, Rows::Failed(_)) && retry_at(x, y) {
            self.view.request(b.api());
            if self.view.panel().job.is_some() {
                self.view.panel_mut().rows = Rows::Waiting;
            }
            self.fade = 0.;
            return true;
        }
        let Some(n) = panel.row_at(x, y) else {
            return true;
        };
        let i = panel.at + n;
        let view = match &panel.rows {
            Rows::Tracks(tracks) => {
                let track = &tracks[i];
                if x < ARTIST_X || artist_icon(track, self.view.artist_id()).is_none() {
                    b.play_catalog(self.view.source(&tracks[0]), tracks, i);
                    return true;
                }
                View::performers(track).unwrap()
            }
            Rows::Cards(cards) => {
                let card = &cards[i];
                let Some((page, id)) = target(card) else {
                    return true;
                };
                View {
                    page,
                    key: id.to_owned(),
                    title: card.title.clone(),
                    ..View::default()
                }
            }
            _ => return true,
        };
        self.push(view);
        true
    }

    pub(super) fn paint(
        &mut self,
        c: &mut Canvas,
        b: &Backend,
        thumbnails: &HashMap<String, Option<Art>>,
    ) {
        c.pill(18., 199., 32., 32., FOG);
        c.glow(18., 199., 32., 32., self.back);
        c.icon("\u{e72b}", 34., 215., 15., WHITE);
        if !b.ready {
            c.center(0, 15., "Войдите в Яндекс Музыку", 20., 346., 400., SOFT);
            return;
        }
        if self.view.page == Page::Search {
            c.pill(60., 199., 354., 32., FOG);
            c.glow(60., 199., 354., 32., self.focus * 0.55);
            self.field.paint(c);
            if !self.field.text().is_empty() {
                c.glow(383., 202., 26., 26., self.clear);
                c.icon("close", 396., 215., 11. + self.clear, SOFT);
            }
        } else {
            c.text(1, 18., &self.view.title, 61., 215., 353., WHITE);
        }
        let panel = self.view.panel();
        let count = panel.len();
        let tabs = self.view.tabs();
        if self.view.page == Page::Credits {
            c.text(0, 14., "Выберите исполнителя", 61., 249., 350., SOFT);
        } else if tabs.is_empty() {
            c.text(0, 14., "Альбом", 61., 249., 120., SOFT);
            if count > 0 {
                c.text(0, 14., &tracks_word(count as u64), 132., 249., 280., SOFT);
            }
        } else {
            let w = 392. / tabs.len() as f32;
            for (i, &tab) in tabs.iter().enumerate() {
                let x = 24. + i as f32 * w;
                let active = tab == self.view.tab;
                if active {
                    c.pill(x + 1., 236., w - 2., 27., HOT);
                } else {
                    c.glow(x + 1., 236., w - 2., 27., self.tabs[tab as usize] * 0.65);
                }
                c.center(
                    1,
                    13.,
                    tab.label(),
                    x,
                    249.5,
                    w,
                    if active { WHITE } else { SOFT },
                );
            }
        }
        let alpha = c.opacity;
        c.opacity *= self.fade;
        if count == 0 {
            let message = match panel.rows {
                Rows::Waiting if self.view.key.is_empty() => "Введите название или имя исполнителя",
                Rows::Waiting if self.view.page == Page::Search => "Ищем музыку…",
                Rows::Waiting if self.view.tab == Tab::Albums => "Загружаем альбомы…",
                Rows::Waiting => "Загружаем треки…",
                Rows::Failed(message) => {
                    c.pill(158., 372., 124., 32., FOG);
                    c.glow(158., 372., 124., 32., self.retry);
                    c.center(1, 14., "Повторить", 158., 388., 124., WHITE);
                    message
                }
                _ if self.view.page == Page::Search => "Ничего не найдено. Измените запрос",
                _ if self.view.tab == Tab::Albums => "У исполнителя пока нет альбомов",
                _ => "Нет доступных треков",
            };
            c.center(0, 15., message, 20., 346., 400., SOFT);
        }
        for i in panel.at..(panel.at + VISIBLE).min(count) {
            let n = i - panel.at;
            let y = TOP + (n as f32 + 0.5) * STEP;
            let hover = self.rows[n];
            let on = matches!(&panel.rows, Rows::Tracks(tracks) if tracks[i].id == b.id);
            c.glow(
                14.,
                y - 20.,
                412.,
                40.,
                if on {
                    0.73 + 0.27 * hover
                } else {
                    0.64 * hover
                },
            );
            let art = self
                .cover(n)
                .and_then(|uri| thumbnails.get(uri))
                .and_then(Option::as_ref);
            if self.view.tab == Tab::Artists && art.is_none() {
                c.pill(25., y - 16., 32., 32., FOG);
                c.icon(PERSON, 41., y, 16., WHITE);
            } else {
                c.art(art, 25. - hover, y - 16. - hover, 32. + 2. * hover);
            }
            match &panel.rows {
                Rows::Cards(cards) => {
                    let card = &cards[i];
                    let sub = if self.view.tab == Tab::Artists {
                        &card.lines[0]
                    } else {
                        &card.subtitle
                    };
                    let width = if card.year.is_empty() { 306. } else { 208. };
                    c.text(
                        1,
                        14.,
                        &card.title,
                        70.,
                        if sub.is_empty() { y } else { y - 8. },
                        width,
                        WHITE,
                    );
                    c.text(0, 12., sub, 70., y + 9., width, SOFT);
                    if !card.year.is_empty() {
                        c.center(0, 12., &card.year, 282., y, 102., SOFT);
                    }
                    let current = self.view.page == Page::Credits
                        && self.history.last().is_some_and(|prev| {
                            target(card).is_some_and(|(_, id)| prev.artist_id() == Some(id))
                        });
                    c.icon(
                        if current { "\u{e73e}" } else { "\u{e76c}" },
                        398. + hover,
                        y,
                        13.,
                        SOFT,
                    );
                }
                Rows::Tracks(tracks) => {
                    let t = &tracks[i];
                    let artist = artist_icon(t, self.view.artist_id());
                    let end = if artist.is_some() { 370. } else { 410. };
                    let width = end - 70. - if on { 26. } else { 0. };
                    c.text(1, 14., &t.title, 70., y - 8., width, WHITE);
                    let time = !on && hover > 0.1 && t.duration_ms > 0;
                    c.text(
                        0,
                        12.,
                        &t.artists,
                        70.,
                        y + 9.,
                        if time { width - 52. } else { width },
                        SOFT,
                    );
                    if on {
                        c.icon(
                            if b.playing { "wave" } else { "pause" },
                            end - 10.,
                            y,
                            16.,
                            WHITE,
                        );
                    } else if time {
                        let opacity = c.opacity;
                        c.opacity *= hover;
                        c.center(
                            0,
                            12.,
                            &clock(t.duration_ms as f32 / 1000.),
                            end - 48.,
                            y + 9.,
                            48.,
                            SOFT,
                        );
                        c.opacity = opacity;
                    }
                    if let Some(icon) = artist {
                        artist_button(c, icon, y, self.artists[n]);
                    }
                }
                _ => unreachable!(),
            }
        }
        if count > VISIBLE {
            let h = (202. * VISIBLE as f32 / count as f32).max(5.);
            let progress = panel.at as f32 / (count - VISIBLE) as f32;
            c.pill(428., TOP + 4. + (202. - h) * progress, 2.5, h, SOFT);
        }
        c.opacity = alpha;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    fn cards(kind: &str) -> Rows {
        Rows::Cards(
            (1..=8)
                .map(|id| Card {
                    target: format!("{kind}:{id}"),
                    title: format!("{kind} {id}"),
                    covers: vec![format!("cover-{id}")],
                    ..Default::default()
                })
                .collect(),
        )
    }

    #[test]
    fn album_back_restores_artist_and_scrolled_search() {
        let mut b = Backend::default();
        b.ready = true;
        let mut d = Discover::default();
        d.view.key = "кино".into();
        d.click(220., 249., &mut b);
        d.view.panel_mut().rows = cards("artist");
        d.scroll(-2);
        d.click(110., 287., &mut b);
        assert!(d.view.page == Page::Artist && d.view.key == "3");
        d.click(320., 249., &mut b);
        d.view.panel_mut().rows = cards("album");
        d.scroll(-10);
        d.click(110., 329., &mut b);
        assert!(d.view.page == Page::Album && d.view.key == "5");
        assert!(d.click(34., 215., &mut b));
        assert!(d.view.tab == Tab::Albums && d.view.key == "3");
        assert_eq!(d.cover(0).map(String::as_str), Some("cover-4"));
        assert!(d.click(34., 215., &mut b));
        assert!(d.view.tab == Tab::Artists && d.view.key == "кино");
        assert_eq!(d.cover(0).map(String::as_str), Some("cover-3"));
        assert!(!d.click(34., 215., &mut b));
    }

    #[test]
    fn clearing_query_discards_even_a_queued_reply() {
        let mut b = Backend::default();
        b.ready = true;
        let mut d = Discover::default();
        d.view.key = "старый запрос".into();
        let (tx, rx) = channel();
        d.view.panel_mut().job = Some(rx);
        tx.send(Ok(cards("album"))).unwrap();
        d.tick(0.5, (0., 0.), &b);
        assert!(d.view.key.is_empty());
        assert!(d.cover(0).is_none());
        assert!(d.view.panel().job.is_none());
    }

    #[test]
    fn direct_artist_does_not_inherit_search_or_swap_late_tab_results() {
        let mut b = Backend::default();
        b.ready = true;
        let mut d = Discover::default();
        d.view.panel_mut().rows = cards("artist");
        d.click(100., 287., &mut b);
        let solo = yamusic_core::api::parse_track(&serde_json::json!({
            "id": 9, "title": "Песня", "artists": [{"id": 8, "name": "Артист"}]
        }))
        .unwrap();
        assert!(d.performers(&solo, false));
        let (tx, rx) = channel();
        d.view.panel_mut().job = Some(rx);
        d.click(320., 249., &mut b);
        d.view.panel_mut().rows = cards("album");
        tx.send(Err("Ошибка загрузки треков")).unwrap();
        d.tick(0.1, (0., 0.), &b);
        assert_eq!(d.cover(0).map(String::as_str), Some("cover-1"));
        d.click(120., 249., &mut b);
        d.tick(0.1, (0., 0.), &b);
        assert!(matches!(
            d.view.panel().rows,
            Rows::Failed("Ошибка загрузки треков")
        ));
        assert!(!d.click(34., 215., &mut b));
    }

    #[test]
    fn collaborations_keep_each_artist_once_and_restore_origin() {
        let song = yamusic_core::api::parse_track(&serde_json::json!({
            "id": 9, "title": "Свет", "artists": [
                {"id": 2, "name": "Дуэт", "decomposed": [" & ", {"id": 3, "name": "Маяк"}]},
                {"id": 3, "name": "Маяк"}, {"id": 4, "name": "Ветер"},
                {"id": "", "name": "Другой"}, {"id": 7, "name": "Сборник", "various": true}
            ]
        }))
        .unwrap();
        let mut b = Backend::default();
        b.ready = true;
        for page in [Page::Search, Page::Album, Page::Artist] {
            let mut d = Discover::default();
            d.view.page = page;
            d.view.key = "2".into();
            d.view.panel_mut().rows = Rows::Tracks(vec![song.clone(); 8]);
            d.scroll(-2);
            d.click(397., 287., &mut b);
            assert!(d.view.page == Page::Credits && d.view.panel().len() == 3);
            d.click(110., 371., &mut b);
            assert!(d.view.page == Page::Artist && d.view.key == "4");
            assert!(d.click(34., 215., &mut b));
            assert!(d.view.page == Page::Credits);
            if page == Page::Artist {
                d.click(110., 287., &mut b);
            } else {
                assert!(d.click(34., 215., &mut b));
            }
            assert!(d.view.page == page && d.view.panel().at == 2 && d.history.is_empty());
        }
    }
}
