mod queue;
mod snapshot;

use queue::Queue;
pub(crate) use snapshot::public_cover;
use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender, TryRecvError},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    },
};
use yamusic_core::{
    api::{auth, target, Api, Track, WheelItem, WAVE},
    config,
    player::{After, Cmd, ListKind, Player, Repeat, Source, Status},
};

#[derive(Clone, Copy)]
pub enum Action {
    Login,
    Logout,
    Wave,
    ResetWave,
    Shake,
    TrackWave,
    ArtistWave,
    Wheel(usize),
    Playlist(usize),
    PlayTrack(usize),
    MixPlaylist,
    Shuffle,
    Repeat,
    Jump(usize),
    Like,
    Refresh,
    Toggle,
    Next,
    Prev,
    Seek(f32),
    Volume(f32),
}

type Result<T, E = &'static str> = std::result::Result<T, E>;
pub(crate) type Job<T> = Option<Receiver<Result<T>>>;

pub(crate) fn background<T: Send + 'static>(
    f: impl FnOnce() -> Result<T> + Send + 'static,
) -> Job<T> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(f());
    });
    Some(rx)
}

pub(crate) fn completed<T>(job: &mut Job<T>) -> Option<Result<T>> {
    let result = match job.as_ref()?.try_recv() {
        Ok(result) => result,
        Err(TryRecvError::Empty) => return None,
        Err(TryRecvError::Disconnected) => Err("Операция прервана. Повторите ещё раз"),
    };
    *job = None;
    Some(result)
}

// Config::save can fall back to plaintext. Keep the entire session in one user-bound DPAPI blob.
fn dpapi(input: &mut [u8], protect: bool) -> io::Result<Vec<u8>> {
    let data = CRYPT_INTEGER_BLOB {
        cbData: input
            .len()
            .try_into()
            .map_err(|_| io::ErrorKind::InvalidData)?,
        pbData: input.as_mut_ptr(),
    };
    let mut out = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: null_mut(),
    };
    // SAFETY: the input lives through the call. DPAPI owns the output until LocalFree below.
    unsafe {
        let ok = if protect {
            CryptProtectData(
                &data,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &data,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let bytes = if out.cbData == 0 {
            Vec::new()
        } else {
            let buf = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
            let copy = buf.to_vec();
            buf.fill(0);
            copy
        };
        LocalFree(out.pbData.cast());
        Ok(bytes)
    }
}

fn store(token: Option<auth::Token>) -> io::Result<()> {
    let path = config::dir().join("session.dpapi");
    let Some(token) = token else {
        let remove = |path| match fs::remove_file(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        };
        let session = remove(path);
        let playback = remove(config::dir().join("playback.json"));
        return session.and(playback);
    };
    let expires = token
        .expires_in
        .map(|n| config::now_secs().saturating_add(n));
    let mut plain = serde_json::to_vec(&(token.access, token.refresh, expires))?;
    let sealed = dpapi(&mut plain, true);
    plain.fill(0);
    let sealed = sealed?;
    write_atomic(&path, &sealed)
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    fs::create_dir_all(path.parent().unwrap())?;
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let result = fs::write(&temp, bytes).and_then(|_| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

enum Login {
    Empty,
    Code(auth::DeviceCode),
    Account(
        Api,
        String,
        Option<auth::Token>,
        Result<Option<(Queue, f32, bool)>>,
    ),
}

fn connect(token: auth::Token, save: bool) -> Result<Login> {
    let api = Api::new(&token.access);
    let account = api.account().map_err(|e| {
        if e.starts_with("сеть") {
            "Проверьте сеть и повторите вход"
        } else {
            "Не удалось подтвердить вход. Войдите заново"
        }
    })?;
    let playback = snapshot::read(&config::dir().join("playback.json"), &account.uid);
    Ok(Login::Account(
        api,
        account.uid,
        save.then_some(token),
        playback,
    ))
}

fn restore() -> Result<Login> {
    const INVALID: &str = "Сеанс недоступен. Войдите заново";
    let mut sealed = match fs::read(config::dir().join("session.dpapi")) {
        Ok(data) => data,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Login::Empty),
        Err(_) => return Err(INVALID),
    };
    let mut plain = dpapi(&mut sealed, false).map_err(|_| INVALID)?;
    let decoded = serde_json::from_slice(&plain);
    plain.fill(0);
    let (access, refresh, expires): (String, Option<String>, Option<u64>) =
        decoded.map_err(|_| INVALID)?;
    let now = config::now_secs();
    if expires.is_some_and(|at| at <= now + 300) {
        if let Some(key) = &refresh {
            if let Ok(mut updated) = auth::refresh(key) {
                updated.refresh = updated.refresh.or(refresh);
                return connect(updated, true);
            }
        }
        if expires.is_some_and(|at| at <= now) {
            return Err("Сеанс истёк. Войдите заново");
        }
    }
    connect(
        auth::Token {
            access,
            refresh,
            expires_in: None,
        },
        false,
    )
}

fn poll(code: auth::DeviceCode, cancel: Receiver<()>) -> Result<Login> {
    let start = Instant::now();
    let lifetime = Duration::from_secs(code.expires_in);
    let interval = Duration::from_secs(code.interval);
    loop {
        let left = lifetime.saturating_sub(start.elapsed());
        if !matches!(
            cancel.recv_timeout(interval.min(left)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ) {
            return Ok(Login::Empty);
        }
        if start.elapsed() >= lifetime {
            return Err("Код истёк. Запросите новый");
        }
        match auth::poll(&code.device_code) {
            auth::Poll::Pending => continue,
            auth::Poll::Failed(_) => return Err("Вход отклонён. Запросите новый код"),
            auth::Poll::Done(token) => return connect(token, true),
        }
    }
}

// The collection landing page caps results at 500. Use both unbounded user lists instead.
type Rows = Vec<(String, String, Option<String>)>;

fn liked_playlists(data: &serde_json::Value) -> Result<Rows> {
    let mut rows = Vec::new();
    for item in data.as_array().ok_or("Обновите список плейлистов")? {
        let p = &item["playlist"];
        let number = |v: &serde_json::Value| v.as_u64().or_else(|| v.as_str()?.parse().ok());
        let owner = number(&p["uid"]).or_else(|| number(&p["owner"]["uid"]));
        if let (Some(uid), Some(kind)) = (owner, number(&p["kind"])) {
            let name = p["title"].as_str().unwrap_or("Без названия");
            let cover = p["cover"]["uri"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    p["cover"]["itemsUri"]
                        .as_array()?
                        .iter()
                        .find_map(|v| v.as_str().filter(|s| !s.is_empty()))
                })
                .or_else(|| p["ogImage"].as_str().filter(|s| !s.is_empty()));
            rows.push((
                format!("{uid}:{kind}"),
                name.to_owned(),
                cover.map(str::to_owned),
            ));
        }
    }
    Ok(rows)
}

fn library(api: Api, uid: String) -> Result<(Rows, bool)> {
    let own = api.playlists(&uid);
    let liked = api
        .get_raw(&format!("/users/{uid}/likes/playlists"))
        .map_err(|_| "Не удалось загрузить плейлисты")
        .and_then(|data| liked_playlists(&data));
    if own.is_err() && liked.is_err() {
        return Err("Плейлисты недоступны. Обновите список");
    }
    let partial = own.is_err() || liked.is_err();
    let mut rows = vec![(format!("{uid}:3"), "Мне нравится".to_owned(), None)];
    let own = own.into_iter().flatten().map(|p| {
        let cover = p.covers.into_iter().find(|s| !s.is_empty());
        (format!("{}:{}", p.uid, p.kind), p.title, cover)
    });
    let mut seen = HashSet::new();
    for (key, title, cover) in own.chain(liked.into_iter().flatten()) {
        if key == rows[0].0 {
            if rows[0].2.is_none() {
                rows[0].2 = cover;
            }
        } else if seen.insert(key.clone()) {
            rows.push((key, title, cover));
        }
    }
    if rows[0].2.is_none() {
        rows[0].2 = api.likes_cover(&uid);
    }
    Ok((rows, partial))
}

fn playlist(api: Api, id: String, likes: bool) -> Result<Vec<Track>> {
    let (uid, number) = id.split_once(':').ok_or("Обновите список плейлистов")?;
    let tracks = if likes {
        api.liked_tracks(uid)
    } else {
        api.playlist(uid, number).map(|(_, tracks)| tracks)
    };
    tracks.map_err(|_| "Не удалось открыть плейлист. Повторите выбор")
}

fn read_volume(path: &Path) -> Option<f32> {
    fs::read_to_string(path)
        .ok()?
        .trim()
        .parse::<f32>()
        .ok()
        .filter(|value| (0.0..=1.0).contains(value))
}

enum Save {
    Session(Option<auth::Token>),
    Volume(f32),
}

type WriteRequest = (Save, Sender<Result<()>>);

// Serialize writes so that a late save can never undo logout or a newer volume.
fn writer(volume_path: PathBuf) -> Sender<WriteRequest> {
    let (tx, rx) = mpsc::channel::<WriteRequest>();
    thread::spawn(move || {
        for (request, done) in rx {
            let result = match request {
                Save::Session(token) => {
                    let error = if token.is_some() {
                        "Вход не сохранён. Проверьте доступ к AppData"
                    } else {
                        "Сеанс не удалён. Повторите выход"
                    };
                    store(token).map_err(|_| error)
                }
                Save::Volume(v) => write_atomic(&volume_path, v.to_string().as_bytes())
                    .map_err(|_| "Громкость не сохранена. Проверьте доступ к AppData"),
            };
            let _ = done.send(result);
        }
    });
    tx
}

const SHAKE: &str = "diversity:reshuffle";

// Some wheel responses use a non-breaking space or an inline separator
// in the localized control label and a different seed than the offline action.
fn shake_label(name: &str) -> bool {
    name.chars()
        .filter(|ch| ch.is_alphabetic())
        .flat_map(char::to_lowercase)
        .eq("встряхнутьмоюволну".chars())
}

fn primary_artist(track: &Track) -> Option<&yamusic_core::api::Named> {
    track
        .artist_list
        .iter()
        .flat_map(|a| std::iter::once(a).chain(&a.decomposed))
        .find(|a| !a.various && !a.id.trim().is_empty())
}

fn song_wave(track: Option<&Track>, by_artist: bool) -> Result<Source> {
    let track = track.ok_or("Сначала включите трек")?;
    if track.is_nonmusic() || track.id.trim().is_empty() {
        return Err("Волна недоступна. Выберите музыкальный трек");
    }
    if by_artist {
        let artist = primary_artist(track).ok_or("Исполнитель недоступен. Выберите другой трек")?;
        Ok(Source::Seed {
            station: target::artist(&artist.id),
            header: "Моя волна по исполнителю".into(),
            title: artist.name.clone(),
        })
    } else {
        Ok(Source::Seed {
            station: format!("track:{}", track.id),
            header: "Моя волна по треку".into(),
            title: track.title.clone(),
        })
    }
}

type Reaction = Result<(Track, bool)>;
const LIKE_ERROR: &str = "Лайк не сохранился. Повторите ещё раз";

#[derive(Default)]
pub struct Backend {
    pub ready: bool,
    pub code: String,
    pub message: String,
    pub playlists: Vec<String>,
    pub covers: Vec<Option<String>>,
    pub tracks: Vec<Track>,
    pub opened: Option<usize>,
    pub loading_list: bool,
    pub current_list: Option<usize>,
    queue: Queue,
    pending_jump: Option<usize>,
    stay_paused: bool,
    jump_target: Option<String>,
    pub liked: bool,
    pub wave: bool,
    pub wave_label: String,
    pub wheel: Vec<WheelItem>,
    pub id: String,
    pub playing: bool,
    pub position: f32,
    pub duration: f32,
    pub volume: f32,
    api: Option<Api>,
    uid: String,
    keys: Vec<String>,
    login: Job<Login>,
    cancel: Option<Sender<()>>,
    writer: Option<Sender<WriteRequest>>,
    saving: Job<()>,
    pending_volume: Option<(Instant, f32)>,
    saving_volume: Job<()>,
    sleep_gain: Option<f32>,
    sleep_pausing: bool,
    requested_pause: Option<bool>,
    wheel_station: Option<String>,
    wheel_job: Job<Vec<WheelItem>>,
    lists: Job<(Rows, bool)>,
    selection: Job<Vec<Track>>,
    lookup: Job<(String, f32, Vec<Track>)>,
    moment: Option<(String, f32)>,
    reactions: Option<(Sender<Reaction>, Receiver<Reaction>)>,
    last_reaction: Option<Result<bool, ()>>,
    player: Option<Player>,
    pending: Option<Cmd>,
    switching: Option<Source>,
    current: Option<Track>,
    dirty: Arc<AtomicBool>,
    sampled: Option<(Instant, f32)>,
    last_error: Option<Instant>,
    loading: bool,
    notice: Option<(&'static str, Instant)>,
}

impl Backend {
    pub fn new() -> Self {
        let mut backend = Self::default();
        backend.volume = 0.6;
        let Some(dir) = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
        else {
            backend.message = "Папка AppData недоступна".into();
            return backend;
        };
        let dir = dir.join("PulseIsland");
        config::init(dir.clone(), dir.join("cache"), config::Secrets::noop());
        let volume_path = dir.join("volume");
        if let Some(volume) = read_volume(&volume_path) {
            backend.volume = volume;
        }
        backend.writer = Some(writer(volume_path));
        backend.login = background(restore);
        backend.message = "Проверяем вход…".into();
        backend
    }

    pub fn api(&self) -> Option<Api> {
        self.api.clone()
    }

    pub fn account(&self) -> &str {
        &self.uid
    }

    pub fn take_reaction(&mut self) -> Option<Result<bool, ()>> {
        self.last_reaction.take()
    }

    pub fn notification(&self) -> Option<&'static str> {
        self.notice
            .filter(|(_, at)| !self.ready || at.elapsed() < Duration::from_secs(8))
            .map(|(text, _)| text)
    }

    pub fn track(&self) -> Option<&Track> {
        self.current.as_ref()
    }

    pub fn remember_cover(&mut self, uri: String) {
        let Some(track) = &mut self.current else {
            return;
        };
        if let Some(row) = self
            .queue
            .rows
            .get_mut(self.queue.at)
            .filter(|row| queue::same(row, track))
        {
            row.cover = Some(uri.clone());
        }
        track.cover = Some(uri);
    }

    pub fn queue(&self) -> &[Track] {
        &self.queue.rows
    }

    pub fn queue_index(&self) -> usize {
        self.queue.at
    }

    pub fn queue_title(&self) -> &str {
        match &self.queue.source {
            Source::List { title, .. } => title,
            Source::Seed { title, header, .. } => {
                if title.is_empty() {
                    header
                } else {
                    title
                }
            }
            Source::Wave => "Моя волна",
        }
    }

    pub fn can_repeat_list(&self) -> bool {
        self.queue.list()
            && (!matches!(
                self.queue.source,
                Source::List {
                    kind: ListKind::Tracks,
                    ..
                }
            ) || self.queue.rows.len() > 1)
    }

    pub fn can_shuffle(&self) -> bool {
        self.queue.list() && self.queue.rows.len() > 1
    }

    pub fn shuffle_on(&self) -> bool {
        !self.queue.order.is_empty()
    }

    pub fn repeat(&self) -> Repeat {
        self.queue.repeat
    }

    #[cfg(test)]
    pub fn test_playlist(&mut self, tracks: Vec<Track>, at: usize) {
        self.ready = true;
        self.wave = false;
        self.keys = vec!["1:3".into()];
        self.playlists = vec!["Мне нравится".into()];
        self.opened = Some(0);
        self.current_list = Some(0);
        self.id = tracks[at].id.clone();
        self.current = Some(tracks[at].clone());
        self.tracks = tracks;
        self.queue.begin(&self.play_track(0).unwrap());
        self.queue.at = at;
    }

    #[cfg(test)]
    pub fn test_queue(&mut self, tracks: Vec<Track>, at: usize) {
        self.ready = true;
        self.wave = true;
        self.id = tracks[at].id.clone();
        self.current = Some(tracks[at].clone());
        self.queue = Queue {
            rows: tracks,
            at,
            ..Queue::default()
        };
    }

    fn restore_queue(&mut self, queue: Queue, at: f32, playing: bool) {
        let id = queue.rows[queue.at].id.clone();
        let (command, jump) = queue.playback();
        self.queue = queue;
        self.pending_jump = jump;
        self.begin_playback(command);
        self.moment = Some((id, at));
        self.stay_paused = !playing;
    }

    fn save(&self, request: Save) -> Job<()> {
        let writer = self.writer.as_ref()?;
        let (done, rx) = mpsc::channel();
        let _ = writer.send((request, done));
        Some(rx)
    }

    fn flush_volume(&mut self) {
        if let Some((_, value)) = self.pending_volume.take() {
            self.saving_volume = self.save(Save::Volume(value));
        }
    }

    fn notice(&mut self, text: &'static str) {
        self.notice = Some((text, Instant::now()));
    }

    fn feedback(&mut self) {
        if self.writer.is_none() {
            return;
        }
        let text = if !self.code.is_empty() {
            "Подтвердите вход на ya.ru/device"
        } else if self.login.is_some() {
            "Подключаемся…"
        } else if let Some(text) = self.notification() {
            text
        } else if self.loading_list {
            "Открываем плейлист…"
        } else if self.lookup.is_some() || self.pending.is_some() || self.loading {
            "Загружаем трек…"
        } else if self.lists.is_some() {
            "Обновляем плейлисты…"
        } else if !self.ready && self.saving.is_some() {
            "Выходим…"
        } else {
            ""
        };
        if text != self.message {
            self.message.clear();
            self.message.push_str(text);
        }
    }

    fn refresh(&mut self) {
        if let Some(api) = self.api() {
            let uid = self.uid.clone();
            self.lists = background(move || library(api, uid));
            self.refresh_wheel();
        }
    }

    fn refresh_wheel(&mut self) {
        let Some(api) = self.api() else { return };
        let station = self.wheel_station.clone();
        // Replacing the receiver discards late results for the previous station.
        self.wheel_job = background(move || {
            let mut items = api
                .wheel(station.as_slice())
                .map_err(|_| "Варианты волны недоступны. Обновите список")?;
            // These controls are always available, even when the wheel is offline.
            items.retain(|w| {
                !w.name.trim().is_empty()
                    && !shake_label(&w.name)
                    && w.seeds.first().is_some_and(|s| {
                        !s.trim().is_empty() && s.trim() != WAVE && s.trim() != SHAKE
                    })
            });
            Ok(items)
        });
    }

    fn close_list(&mut self) {
        self.selection = None;
        self.loading_list = false;
        self.opened = None;
        self.tracks.clear();
    }

    fn replace_library(&mut self, rows: Rows) {
        // A refresh may reorder the library while a playlist request is in flight.
        let remap = |index: usize| {
            let key = self.keys.get(index)?;
            rows.iter().position(|row| row.0 == *key)
        };
        let opened = self.opened.and_then(remap);
        self.current_list = self.current_list.and_then(remap);
        if self.opened.is_some() && opened.is_none() {
            self.close_list();
            self.notice("Плейлист больше недоступен. Выберите другой");
        }
        self.opened = opened;
        (self.keys, self.playlists, self.covers) = rows.into_iter().collect();
        self.dirty.store(true, Ordering::Relaxed);
    }

    fn play_track(&self, start: usize) -> Result<Cmd> {
        let list = self.opened.ok_or("Сначала откройте плейлист")?;
        if self.loading_list || start >= self.tracks.len() {
            return Err("Выберите трек из открытого плейлиста");
        }
        let source = Source::List {
            kind: if list == 0 {
                ListKind::Likes
            } else {
                ListKind::Playlist
            },
            id: self.keys[list].clone(),
            title: self.playlists[list].clone(),
        };
        // The engine owns its queue; only copy the open list when starting playback.
        Ok(Cmd::PlayList {
            source,
            tracks: self.tracks.clone(),
            start,
            after: After::Wave(Source::Wave),
        })
    }

    pub fn play_catalog(&mut self, source: Source, tracks: &[Track], start: usize) {
        if !self.ready || start >= tracks.len() {
            return;
        }
        self.cancel_replay();
        self.finish_sleep_pause();
        self.start(Cmd::PlayList {
            source,
            tracks: tracks.to_vec(),
            start,
            after: After::Wave(Source::Wave),
        });
        self.feedback();
    }

    fn shuffle(&mut self) {
        // The native Shuffle command publishes only 30 rows, not its permutation.
        // Keep one full order for playback, scrolling, jumps and restart.
        if self.shuffle_on() {
            self.queue.unmix();
        } else {
            self.queue.mix(false);
        }
        let (cmd, jump) = self.queue.playback();
        self.pending_jump = jump;
        if self.pending.is_some() {
            self.pending = Some(cmd);
            return;
        }
        let Some(player) = &self.player else { return };
        let state = player.state();
        let paused = self.requested_pause.unwrap_or(state.paused);
        if self.moment.is_none() {
            self.moment = Some((self.queue.rows[self.queue.at].id.clone(), state.position));
            self.stay_paused = paused;
        }
        self.begin_playback(cmd);
    }

    pub fn replay(&mut self, id: &str, at: f32) {
        if !self.ready {
            return;
        }
        self.cancel_replay();
        if !at.is_finite() || id.trim().is_empty() || id.contains(',') {
            self.notice("Запись недоступна. Выберите другой трек");
            self.feedback();
            return;
        }
        self.finish_sleep_pause();
        self.pending = None;
        self.notice = None;
        let at = at.max(0.0);
        if self.id == id && self.player.is_some() && self.switching.is_none() {
            // Sample the engine even on pause: the last UI snapshot can be stale.
            self.moment = Some((id.to_owned(), at));
            self.dirty.store(true, Ordering::Relaxed);
        } else if let Some(api) = self.api() {
            let id = id.to_owned();
            self.lookup = background(move || {
                let tracks = api
                    .tracks(std::slice::from_ref(&id))
                    .map_err(|_| "Не удалось загрузить трек. Проверьте сеть и повторите выбор")?;
                Ok((id, at, tracks))
            });
        }
        self.feedback();
    }

    fn cancel_replay(&mut self) {
        self.lookup = None;
        self.stay_paused = false;
        if self.moment.take().is_some() {
            self.pending = None;
            self.pending_jump = None;
            self.switching = None;
        }
    }

    fn play_lookup(&mut self, id: String, at: f32, tracks: Vec<Track>) {
        if !matches!(tracks.as_slice(), [t] if t.id == id
            && (!t.explicit || yamusic_core::api::allow_explicit()))
        {
            self.notice("Трек недоступен. Выберите другой");
            return;
        }
        self.start(Cmd::PlayList {
            source: Source::List {
                kind: ListKind::Tracks,
                id: id.clone(),
                title: "История".into(),
            },
            tracks,
            start: 0,
            after: After::Wave(Source::Wave),
        });
        self.moment = Some((id, at));
    }

    fn take_moment(&mut self) -> Option<(f32, bool)> {
        let (id, _) = self.moment.as_ref()?;
        if *id != self.id {
            self.moment = None;
            self.stay_paused = false;
            self.notice("Трек изменился. Выберите момент заново");
            return None;
        }
        if self.loading {
            return None;
        }
        self.moment
            .take()
            .map(|(_, at)| (at, !std::mem::take(&mut self.stay_paused)))
    }

    fn seek(&mut self, seconds: f32) -> bool {
        let Some(pos) = self.player.as_ref().and_then(|p| p.seek(seconds)) else {
            return false;
        };
        self.position = pos;
        self.sampled = Some((Instant::now(), pos));
        true
    }

    pub fn sleep_gain(&mut self, gain: f32) {
        if !self.ready || !gain.is_finite() || self.sleep_pausing {
            return;
        }
        let gain = gain.clamp(0.0, 1.0);
        let level = (gain < 1.0).then_some(gain);
        if self.sleep_gain == level {
            return;
        }
        self.sleep_gain = level;
        // A flat local preamp leaves the slider, saved volume and Ynison untouched.
        if let Some(player) = &self.player {
            player.eq.set(level.is_some(), gain, &[0.0; 10]);
        }
    }

    pub fn sleep_pause(&mut self) {
        if self.sleep_pausing {
            return;
        }
        self.cancel_replay();
        self.pending = None;
        self.dirty.store(true, Ordering::Relaxed);
        if let Some(player) = &self.player {
            let state = player.state();
            if state.status == Status::Ready {
                self.sleep_pausing = true;
                self.observe_pause(state.paused);
                return;
            }
        }
        self.sleep_gain(1.0);
    }

    fn observe_pause(&mut self, paused: bool) {
        // A hotkey or Resume may still be queued. Wait for its acknowledgement:
        // the core has a toggle but no unconditional Pause command.
        if self.requested_pause == Some(paused) {
            self.requested_pause = None;
        }
        if self.sleep_pausing && self.requested_pause.is_none() {
            if paused {
                self.finish_sleep_pause();
            } else if let Some(player) = &self.player {
                self.requested_pause = Some(true);
                player.send(Cmd::PlayPause);
            }
        }
    }

    fn finish_sleep_pause(&mut self) {
        // Don't bring the sound back up before the audio thread releases its sink.
        if std::mem::take(&mut self.sleep_pausing) {
            self.sleep_gain(1.0);
        }
    }

    fn jump(&mut self, index: usize) {
        if self.pending.is_some()
            || self.switching.is_some()
            || self.jump_target.is_some()
            || index >= self.queue.rows.len()
        {
            return;
        }
        if self.dirty.load(Ordering::Relaxed) {
            let shown = self.queue.rows[index].clone();
            self.sample();
            if !self
                .queue
                .rows
                .get(index)
                .is_some_and(|t| queue::same(t, &shown))
            {
                self.notice("Очередь изменилась. Выберите трек заново");
                return;
            }
        }
        let Some(player) = &self.player else { return };
        self.notice = None;
        let previous = self.queue.at;
        self.queue.at = index;
        self.jump_target = Some(self.queue.rows[index].id.clone());
        if index > previous {
            player.send(Cmd::Jump(index - previous - 1));
        } else if index < previous {
            // Prev rewinds the current song past 4 s. Rebuild once instead of
            // issuing a burst of Prev commands that load every skipped track.
            let (command, jump) = self.queue.playback();
            player.send(command);
            if let Some(i) = jump {
                player.send(Cmd::Jump(i));
            }
        }
        player.send(Cmd::Resume);
        self.requested_pause = Some(false);
    }

    fn apply_reactions(&mut self) {
        // A successful write can arrive before an older snapshot of «Мне нравится».
        // Apply the writes in core order after that snapshot, not to the playback queue.
        if self.opened == Some(0) && self.loading_list {
            return;
        }
        let Some((_, rx)) = &self.reactions else {
            return;
        };
        let mut failed = false;
        for result in rx.try_iter() {
            self.last_reaction = Some(result.as_ref().map(|(_, liked)| *liked).map_err(|_| ()));
            let Ok((track, liked)) = result else {
                failed = true;
                continue;
            };
            if self.opened != Some(0) {
                continue;
            }
            if !liked {
                self.tracks.retain(|t| t.id != track.id);
            } else if !self.tracks.iter().any(|t| t.id == track.id) {
                self.tracks.insert(0, track);
            }
        }
        if failed {
            self.notice(LIKE_ERROR);
        }
    }

    pub fn action(&mut self, a: Action) {
        let cancel_start =
            self.pending.is_some() || (self.lookup.is_some() && self.player.is_none());
        if !matches!(
            a,
            Action::Login
                | Action::Logout
                | Action::Playlist(_)
                | Action::Refresh
                | Action::Like
                | Action::Shuffle
                | Action::Repeat
                | Action::Volume(_)
        ) {
            self.cancel_replay();
            if !matches!(a, Action::Next | Action::Prev | Action::Seek(_)) {
                self.finish_sleep_pause();
            }
        }
        match a {
            Action::Login if self.writer.is_some() && !self.ready => {
                self.cancel = None;
                self.code.clear();
                self.notice = None;
                self.login = background(|| {
                    auth::device_code("Pulse Island", None)
                        .map(Login::Code)
                        .map_err(|_| "Нет кода. Проверьте сеть и повторите вход")
                });
            }
            Action::Logout => {
                self.stop();
                self.cancel = None;
                self.login = None;
                self.lists = None;
                self.wheel_job = None;
                self.wheel_station = None;
                self.wheel.clear();
                self.close_list();
                self.ready = false;
                self.code.clear();
                self.notice = None;
                self.uid.clear();
                self.playlists.clear();
                self.covers.clear();
                self.keys.clear();
                self.saving = self.save(Save::Session(None));
                if let Some(api) = self.api.take() {
                    thread::spawn(move || {
                        let _ = auth::revoke(api.token());
                    });
                }
            }
            Action::Volume(v) if v.is_finite() => {
                self.volume = v.clamp(0.0, 1.0);
                self.pending_volume = Some((Instant::now(), self.volume));
                if let Some(player) = &self.player {
                    player.send(Cmd::Volume(self.volume));
                }
            }
            _ if !self.ready => return,
            Action::Refresh if self.lists.is_none() => {
                self.notice = None;
                self.refresh();
            }
            Action::Playlist(index) => {
                if self.opened == Some(index) && self.loading_list {
                    return;
                }
                self.close_list();
                if let (Some(id), Some(api)) = (self.keys.get(index).cloned(), self.api()) {
                    self.opened = Some(index);
                    self.loading_list = true;
                    self.notice = None;
                    self.selection = background(move || playlist(api, id, index == 0));
                } else {
                    self.notice("Обновите список плейлистов");
                }
            }
            Action::PlayTrack(index) => match self.play_track(index) {
                Ok(cmd) => self.start(cmd),
                Err(error) => self.notice(error),
            },
            Action::MixPlaylist if self.tracks.len() > 1 => match self.play_track(0) {
                Ok(cmd) => {
                    let Cmd::PlayList { source, tracks, .. } = cmd else {
                        unreachable!()
                    };
                    self.queue = Queue {
                        source,
                        rows: tracks,
                        ..Queue::default()
                    };
                    self.queue.mix(true);
                    self.pending_jump = None;
                    self.begin_playback(self.queue.playback().0);
                }
                Err(error) => self.notice(error),
            },
            Action::Shuffle if self.can_shuffle() => self.shuffle(),
            Action::Repeat if !self.id.is_empty() => {
                self.queue.repeat = match self.queue.repeat {
                    Repeat::Off if self.can_repeat_list() => Repeat::All,
                    Repeat::Off | Repeat::All => Repeat::One,
                    Repeat::One => Repeat::Off,
                };
                if let Some(player) = &self.player {
                    player.send(Cmd::Repeat(self.queue.repeat));
                }
            }
            Action::Jump(index) => self.jump(index),
            Action::Like => {
                if let (Some(player), Some(track)) = (&self.player, &self.current) {
                    let (tx, _) = self.reactions.get_or_insert_with(mpsc::channel);
                    let tx = tx.clone();
                    self.notice = None;
                    player.send(Cmd::LikeTrack(
                        track.clone(),
                        Some(Box::new(move |track, liked, result| {
                            let _ = tx.send(
                                result
                                    .as_ref()
                                    .map(|_| (track.clone(), liked))
                                    .map_err(|_| LIKE_ERROR),
                            );
                        })),
                    ));
                }
            }
            Action::Wave if !self.wave => self.start(Cmd::Wave(Source::Wave)),
            Action::ResetWave if !self.wave_label.is_empty() => self.start(Cmd::Wave(Source::Wave)),
            Action::Shake => self.start(Cmd::Wave(Source::Seed {
                station: SHAKE.into(),
                header: "Моя волна".into(),
                title: "Встряхнуть Мою волну".into(),
            })),
            Action::TrackWave | Action::ArtistWave => {
                match song_wave(self.current.as_ref(), matches!(a, Action::ArtistWave)) {
                    Ok(source) => self.start(Cmd::Wave(source)),
                    Err(error) => self.notice(error),
                }
            }
            Action::Wheel(index) => {
                if let Some(item) = self.wheel.get(index) {
                    let source = match item.station() {
                        Some(station) => Source::Seed {
                            station,
                            header: "Моя волна".into(),
                            title: item.name.clone(),
                        },
                        None => Source::Wave,
                    };
                    self.start(Cmd::Wave(source));
                } else {
                    self.notice("Варианты волны изменились. Выберите заново");
                }
            }
            Action::Toggle if cancel_start => {
                self.pending = None;
                if self.id.is_empty() {
                    self.stop();
                }
            }
            Action::Toggle if self.player.is_none() => self.start(Cmd::Wave(Source::Wave)),
            Action::Toggle | Action::Next | Action::Prev => {
                if matches!(a, Action::Next | Action::Prev) {
                    self.jump_target = None;
                }
                if matches!(a, Action::Prev) && self.queue.at > 0 && self.position <= 4.0 {
                    self.jump(self.queue.at - 1);
                    return;
                }
                self.notice = None;
                if let Some(player) = &self.player {
                    player.send(match a {
                        Action::Next => Cmd::Next,
                        Action::Prev => Cmd::Prev,
                        _ => {
                            let paused = self
                                .requested_pause
                                .unwrap_or_else(|| player.state().paused);
                            self.requested_pause = Some(!paused);
                            Cmd::PlayPause
                        }
                    });
                }
            }
            Action::Seek(seconds) => {
                self.seek(seconds);
            }
            _ => return,
        }
        self.feedback();
    }

    fn start(&mut self, command: Cmd) {
        self.queue.begin(&command);
        self.pending_jump = None;
        self.begin_playback(command);
    }

    fn begin_playback(&mut self, command: Cmd) {
        self.jump_target = None;
        // Cmd::Login itself preloads a track, even paused. Only create the engine on Play.
        if self.player.is_none() {
            let Some(api) = &self.api else { return };
            let dirty = self.dirty.clone();
            let player = Player::spawn(Arc::new(move || dirty.store(true, Ordering::Relaxed)));
            // Apply the local choice after login resets the engine, before playback.
            player.send(Cmd::Login(api.token().to_owned()));
            player.send(Cmd::Volume(self.volume));
            if let Some(gain) = self.sleep_gain {
                player.eq.set(true, gain, &[0.0; 10]);
            }
            self.player = Some(player);
        }
        self.notice = None;
        if let Cmd::Wave(source) | Cmd::PlayList { source, .. } = &command {
            self.show_wave(source);
        }
        self.pending = Some(command);
        self.dirty.store(true, Ordering::Relaxed);
    }

    fn stop(&mut self) {
        if let Some(player) = self.player.take() {
            player.send(Cmd::Logout);
            player.send(Cmd::Leave(mpsc::channel().0));
        }
        self.current = None;
        self.pending = None;
        self.switching = None;
        self.lookup = None;
        self.moment = None;
        self.sleep_gain = None;
        self.sleep_pausing = false;
        self.requested_pause = None;
        self.last_reaction = None;
        self.reactions = None;
        self.current_list = None;
        self.queue = Queue::default();
        self.pending_jump = None;
        self.stay_paused = false;
        self.jump_target = None;
        self.wave = false;
        self.wave_label.clear();
        self.liked = false;
        self.sampled = None;
        self.id.clear();
        self.playing = false;
        self.loading = false;
        self.position = 0.0;
        self.duration = 0.0;
        self.last_error = None;
    }

    fn show_wave(&mut self, source: &Source) {
        self.wave = source.station().is_some();
        let label = match source {
            Source::Seed { title, header, .. } if title.is_empty() => header.as_str(),
            Source::Seed { title, .. } => title.as_str(),
            _ => "",
        };
        if self.wave_label != label {
            self.wave_label.clear();
            self.wave_label.push_str(label);
        }
    }

    fn accept_source(&mut self, source: &Source) -> bool {
        // Repeat/Shuffle may notify us before the following source change is processed.
        if self
            .switching
            .as_ref()
            .is_some_and(|target| target != source)
        {
            return false;
        }
        self.switching = None;
        self.show_wave(source);
        if self.wheel_station.as_deref() != source.station() {
            self.wheel_station = source.station().map(str::to_owned);
            self.wheel.clear();
            self.refresh_wheel();
        }
        self.current_list = match source {
            Source::List {
                kind: ListKind::Likes | ListKind::Playlist,
                id,
                ..
            } => self.keys.iter().position(|key| key == id),
            _ => None,
        };
        true
    }

    fn sample(&mut self) {
        let Some(player) = &self.player else { return };
        // state() clones the queue. Interpolate between notifications, resync once a second.
        if !self.dirty.swap(false, Ordering::Relaxed) {
            if !self.playing {
                return;
            }
            if let Some((at, pos)) = self.sampled {
                let elapsed = at.elapsed();
                if elapsed < Duration::from_secs(1) {
                    self.position = (pos + elapsed.as_secs_f32()).min(self.duration);
                    return;
                }
            }
        }
        let state = player.state();
        match state.status {
            Status::Failed(_) => {
                self.stop();
                self.notice("Плеер не подключился. Повторите выбор");
                return;
            }
            Status::Ready => {}
            _ => return,
        }
        if let Some(command) = self.pending.take() {
            self.last_error = state.error.as_ref().map(|(_, at)| *at);
            // Pause and replace in the same command batch; never seek the previous stream.
            if self.moment.is_some() && !self.requested_pause.unwrap_or(state.paused) {
                player.send(Cmd::PlayPause);
                self.requested_pause = Some(true);
            }
            // An earlier device may have left native shuffle enabled at login.
            if state.shuffle {
                player.send(Cmd::Shuffle(false));
            }
            let wave = matches!(command, Cmd::Wave(_));
            // Login can finish restoring the normal wave before our first Play.
            // Starting it again would discard the cloned session and its queue.
            let restored = matches!(command, Cmd::Wave(Source::Wave))
                && self.switching.is_none()
                && self.current.is_none()
                && state.source == Source::Wave
                && state.track.is_some();
            self.switching = match &command {
                Cmd::PlayList { source, .. } | Cmd::Wave(source) => Some(source.clone()),
                _ => None,
            };
            if !restored {
                player.send(command);
                if let Some(index) = self.pending_jump.take() {
                    player.send(Cmd::Jump(index));
                }
            }
            // The core rejects All while still on a station, so apply it after PlayList.
            player.send(Cmd::Repeat(self.queue.repeat));
            if wave && !restored && state.track.is_some() {
                // Wave fetches asynchronously; discard the old paused track before Resume.
                player.send(Cmd::Next);
            }
            // A replay seeks the loaded stream before resuming a paused player.
            if self.moment.is_none() {
                player.send(Cmd::Resume);
                self.requested_pause = Some(false);
            }
            self.loading = true;
            return;
        }
        let liked = state.track.as_ref().is_some_and(|t| player.is_liked(&t.id));
        if let Some((error, at)) = state.error {
            if self.last_error != Some(at) {
                self.last_error = Some(at);
                if error.starts_with("Лайк") {
                    self.notice(LIKE_ERROR);
                } else {
                    // A failed single-track list can fall through to Wave before we
                    // ever observe its source. Don't wait for it or seek a successor.
                    self.moment = None;
                    self.stay_paused = false;
                    self.jump_target = None;
                    self.switching = None;
                    if self.requested_pause == Some(false) {
                        self.requested_pause = None;
                    }
                    self.notice(if error.contains("аудиоустройство") {
                        "Проверьте устройство вывода звука"
                    } else {
                        "Нет воспроизведения. Проверьте сеть и подписку"
                    });
                }
            }
        }
        self.observe_pause(state.paused);
        if let Some(target) = &self.jump_target {
            if state.track.as_ref().is_none_or(|t| t.id != *target) {
                return;
            }
            self.jump_target = None;
        }
        if self.switching.is_some()
            && self
                .moment
                .as_ref()
                .is_some_and(|(id, _)| state.track.as_ref().is_none_or(|track| track.id != *id))
        {
            return;
        }
        if !self.accept_source(&state.source) {
            return;
        }
        self.liked = liked;
        if let Some(track) = &state.track {
            self.queue.observe(&state.source, track, state.upcoming);
        }
        self.sampled = Some((Instant::now(), state.position));
        self.playing = state.playing;
        self.loading = state.loading || (!state.paused && state.track.is_none());
        self.position = state.position;
        self.duration = if state.track.is_some() {
            state.duration
        } else {
            0.0
        };
        // The engine also receives remote volume events. Never persist those or let
        // a stale snapshot pull the slider back while the user is dragging it.
        if self.pending_volume.is_none() {
            self.volume = state.volume;
        }
        if self.current.as_ref().map(|t| (&t.id, &t.album_id))
            != state.track.as_ref().map(|t| (&t.id, &t.album_id))
        {
            self.current = state.track;
            if let Some(t) = &mut self.current {
                if t.cover.is_none() {
                    t.cover.clone_from(&self.queue.rows[self.queue.at].cover);
                }
            }
            self.id.clear();
            if let Some(t) = &self.current {
                self.id.push_str(&t.id);
            }
        }
        if let Some((at, resume)) = self.take_moment() {
            if self.seek(at) {
                if let Some(player) = self.player.as_ref().filter(|_| resume) {
                    player.send(Cmd::Resume);
                    self.requested_pause = Some(false);
                }
            } else {
                self.notice("Не удалось перейти к моменту. Повторите выбор");
            }
        }
    }

    pub fn tick(&mut self) {
        if let Some(result) = completed(&mut self.login) {
            self.cancel = None;
            self.code.clear();
            match result {
                Ok(Login::Empty) => {}
                Ok(Login::Code(mut device)) => {
                    self.code = std::mem::take(&mut device.user_code);
                    let (tx, cancel) = mpsc::channel();
                    self.cancel = Some(tx);
                    self.login = background(move || poll(device, cancel));
                }
                Ok(Login::Account(api, uid, save, playback)) => {
                    if save.is_some() {
                        self.saving = self.save(Save::Session(save));
                    }
                    self.api = Some(api);
                    self.uid = uid;
                    self.ready = true;
                    self.wheel_station = Some(WAVE.into());
                    self.playlists.push("Мне нравится".into());
                    self.covers.push(None);
                    self.keys.push(format!("{}:3", self.uid));
                    self.refresh();
                    match playback {
                        Ok(Some((queue, position, playing))) => {
                            self.restore_queue(queue, position, playing)
                        }
                        Ok(None) => {}
                        Err(error) => self.notice(error),
                    }
                }
                Err(error) => self.notice(error),
            }
        }
        if let Some(Err(error)) = completed(&mut self.saving) {
            self.notice(error);
        }
        if self
            .pending_volume
            .is_some_and(|(at, _)| at.elapsed() >= Duration::from_millis(350))
        {
            self.flush_volume();
        }
        if let Some(Err(error)) = completed(&mut self.saving_volume) {
            self.notice(error);
        }
        if let Some(result) = completed(&mut self.wheel_job) {
            match result {
                Ok(items) => self.wheel = items,
                Err(error) => self.notice(error),
            }
        }
        if let Some(result) = completed(&mut self.lists) {
            match result {
                Ok((rows, partial)) => {
                    self.replace_library(rows);
                    if partial {
                        self.notice("Загружена часть плейлистов. Обновите список");
                    }
                }
                Err(error) => self.notice(error),
            }
        }
        if let Some(result) = completed(&mut self.selection) {
            self.loading_list = false;
            match result {
                Ok(tracks) => {
                    self.tracks = tracks;
                    if self.tracks.is_empty() {
                        self.notice("В плейлисте нет доступных треков");
                    }
                }
                Err(error) => {
                    self.close_list();
                    self.notice(error);
                }
            }
        }
        if let Some(result) = completed(&mut self.lookup) {
            match result {
                Ok((id, at, tracks)) => self.play_lookup(id, at, tracks),
                Err(error) => self.notice(error),
            }
        }
        self.apply_reactions();
        self.sample();
        self.feedback();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn alternate_shake_labels_do_not_duplicate_the_local_control() {
        for label in [
            "Встряхнуть Мою\u{a0}волну",
            "Встряхнуть Мою✝волну",
            "Встряхнуть Мою+волну",
        ] {
            assert!(shake_label(label));
        }
        assert!(!shake_label("Встряхнуть плейлист"));
    }

    fn track(id: &str) -> Track {
        yamusic_core::api::parse_track(&json!({"id": id, "title": id})).unwrap()
    }

    fn library_rows() -> Rows {
        vec![
            ("1:3".into(), "Мне нравится".into(), None),
            ("2:3".into(), "Два".into(), Some("cover".into())),
            ("1:7".into(), "Семь".into(), None),
        ]
    }

    #[test]
    fn liked_playlists_keep_owner_and_cover_when_kinds_coincide() {
        let data = json!([
            {"playlist": {"uid": 45, "kind": "3", "title": "Один", "cover": {"uri": "one/%%"}}},
            {"playlist": {"owner": {"uid": "67"}, "kind": 3, "title": "Два", "cover": {"itemsUri": [null, "two/%%"]}}},
            {"playlist": {"uid": 89, "kind": 3, "title": "Три", "ogImage": "three/%%"}},
            {"playlist": null}
        ]);
        assert_eq!(
            liked_playlists(&data).unwrap(),
            [
                ("45:3".into(), "Один".into(), Some("one/%%".into())),
                ("67:3".into(), "Два".into(), Some("two/%%".into())),
                ("89:3".into(), "Три".into(), Some("three/%%".into())),
            ]
        );
    }

    #[test]
    fn catalog_and_live_modes_keep_the_selected_song_and_reset_on_wave() {
        let mut b = Backend::default();
        b.test_playlist(vec![track("a"), track("b"), track("c")], 1);
        b.action(Action::Repeat);
        b.action(Action::Shuffle);
        assert!(b.shuffle_on() && b.repeat() == Repeat::All);
        assert_eq!(b.queue()[b.queue_index()].id, "b");
        b.action(Action::Shuffle);
        assert_eq!(b.queue()[2].id, "c");
        b.action(Action::Repeat);
        assert_eq!(b.repeat(), Repeat::One);
        let source = Source::List {
            kind: ListKind::Artist,
            id: "2".into(),
            title: "Два".into(),
        };
        b.play_catalog(source, &[track("d"), track("e")], 1);
        assert_eq!((b.queue_title(), b.queue()[0].id.as_str()), ("Два", "e"));
        assert_eq!(b.tracks[0].id, "a");
        b.action(Action::Repeat);
        assert_eq!(b.repeat(), Repeat::All);
        b.action(Action::Wave);
        assert!(!b.can_shuffle() && b.repeat() == Repeat::Off);
    }

    #[test]
    fn opening_after_reorder_does_not_replace_playback_or_turn_foreign_likes_into_own() {
        let mut b = Backend::default();
        b.replace_library(library_rows());
        b.current_list = Some(2);
        b.opened = Some(1);
        b.loading_list = true;
        let (tx, rx) = mpsc::channel();
        b.selection = Some(rx);
        let mut rows = library_rows();
        rows.swap(1, 2);
        b.replace_library(rows);
        tx.send(Ok(vec![track("a"), track("b")])).unwrap();
        b.tick();
        assert_eq!((b.current_list, b.opened), (Some(1), Some(2)));
        assert_eq!(b.covers[2].as_deref(), Some("cover"));
        assert!(b.pending.is_none() && !b.loading_list);
        assert!(b.play_track(2).is_err());
        let Cmd::PlayList {
            source,
            tracks,
            start,
            ..
        } = b.play_track(1).unwrap()
        else {
            panic!()
        };
        assert!(matches!(source, Source::List { kind: ListKind::Playlist, id, .. } if id == "2:3"));
        assert_eq!(tracks[start].id, "b");
    }

    #[test]
    fn removed_list_discards_late_snapshot_even_if_index_is_reused() {
        let mut b = Backend::default();
        b.replace_library(library_rows());
        b.opened = Some(1);
        b.loading_list = true;
        let (tx, rx) = mpsc::channel();
        b.selection = Some(rx);
        tx.send(Ok(vec![track("old")])).unwrap();
        let mut rows = library_rows();
        rows.remove(1);
        b.replace_library(rows);
        b.tick();
        assert_eq!(b.opened, None);
        assert!(!b.loading_list && b.tracks.is_empty() && b.play_track(0).is_err());
    }

    #[test]
    fn stale_source_cannot_reset_wave_during_handoff() {
        let mut b = Backend::default();
        b.wave = true;
        b.switching = Some(Source::Wave);
        let list = Source::List {
            kind: ListKind::Playlist,
            id: "2:3".into(),
            title: "Два".into(),
        };
        assert!(!b.accept_source(&list));
        assert!(b.wave);
        assert!(b.accept_source(&Source::Wave));
        assert!(b.wave && b.switching.is_none());
    }

    #[test]
    fn repeated_wave_keeps_playback_and_pending_source() {
        let mut b = Backend::default();
        b.ready = true;
        b.wave = true;
        b.position = 42.;
        b.current = Some(track("playing"));
        b.queue.rows.push(track("next"));
        b.pending = Some(Cmd::Wave(Source::Wave));
        b.notice("Сохранено");
        b.action(Action::Wave);
        assert!(matches!(b.pending, Some(Cmd::Wave(Source::Wave))));
        assert_eq!(b.position, 42.);
        assert_eq!(b.queue()[0].id, "next");
        assert_eq!(b.current.as_ref().unwrap().id, "playing");
        assert_eq!(b.notice.unwrap().0, "Сохранено");
    }

    #[test]
    fn song_waves_use_the_track_not_its_album_and_skip_missing_artists() {
        let song = yamusic_core::api::parse_track(&json!({
            "id": 71, "title": "Песня", "albums": [{"id": 88}],
            "artists": [{"name": "Нет ID"}, {"id": 1, "name": "Сборник", "various": true},
                        {"id": 42, "name": "Первый"}, {"id": 7, "name": "Второй"}]
        }))
        .unwrap();
        let mut b = Backend::default();
        b.ready = true;
        let seed = song_wave(Some(&song), false).unwrap();
        assert_eq!(seed.station(), Some("track:71"));
        assert!(b.accept_source(&seed));
        assert_eq!(b.wave_label, "Песня");
        let artist = song_wave(Some(&song), true).unwrap();
        assert_eq!(artist.station(), Some("artist:42"));
        assert!(b.accept_source(&artist));
        b.action(Action::Wave);
        assert!(b.wave && b.wave_label == "Первый");
        b.action(Action::TrackWave);
        assert!(b.notice.is_some());
        b.current = Some(track("no-artist"));
        b.notice = None;
        b.action(Action::ArtistWave);
        assert!(b.notice.is_some() && b.wave_label == "Первый");
        assert!(b.accept_source(&Source::Wave));
        assert!(b.wave && b.wave_label.is_empty());
    }

    #[test]
    fn moment_waits_for_audio_and_never_seeks_a_different_track() {
        let mut b = Backend::default();
        b.id = "saved".into();
        b.loading = true;
        b.moment = Some((b.id.clone(), 42.5));
        assert_eq!(b.take_moment(), None);
        b.loading = false;
        assert_eq!(b.take_moment(), Some((42.5, true)));
        assert_eq!(b.take_moment(), None);
        b.moment = Some(("previous".into(), 17.0));
        assert_eq!(b.take_moment(), None);
        b.id = "previous".into();
        assert_eq!(b.take_moment(), None);
    }

    #[test]
    fn restart_seeks_only_when_loaded_and_preserves_play_intent() {
        for playing in [true, false] {
            let mut b = Backend::default();
            let queue = Queue {
                rows: vec![track("past"), track("saved"), track("next")],
                at: 1,
                ..Queue::default()
            };
            b.restore_queue(queue, 42.75, playing);
            b.id = "saved".into();
            b.loading = true;
            assert_eq!(b.take_moment(), None);
            b.loading = false;
            assert_eq!(b.take_moment(), Some((42.75, playing)));
            assert_eq!(b.take_moment(), None);
            assert_eq!(b.queue_index(), 1);
            assert_eq!(b.queue()[0].id, "past");
            assert_eq!(b.queue()[2].id, "next");
        }
    }

    #[test]
    fn transport_and_logout_discard_late_lookups_and_pending_seeks() {
        let mut b = Backend::default();
        b.ready = true;
        b.uid = "listener".into();
        assert_eq!(b.account(), "listener");
        for action in [
            Action::Toggle,
            Action::Seek(12.),
            Action::Next,
            Action::Logout,
        ] {
            let (tx, rx) = mpsc::channel();
            b.lookup = Some(rx);
            b.action(action);
            assert!(tx.send(Err("late")).is_err());
            assert!(b.pending.is_none());
        }
        assert_eq!(b.account(), "");
        assert_eq!(b.notification(), None);
    }

    #[test]
    fn sleep_fade_preserves_volume_edits_and_cancels_replay_on_expiry() {
        let mut b = Backend::default();
        b.ready = true;
        b.sleep_gain(0.5);
        b.action(Action::Volume(0.8));
        b.sleep_gain(-1.0);
        assert_eq!(b.sleep_gain, Some(0.0));
        b.moment = Some(("saved".into(), 7.0));
        b.sleep_pause();
        b.sleep_pause();
        assert!(b.moment.is_none() && b.sleep_gain.is_none() && !b.playing);
        assert_eq!(b.volume, 0.8);
        assert_eq!(b.pending_volume.unwrap().1, 0.8);
    }

    #[test]
    fn unavailable_or_replaced_track_cannot_arm_a_late_seek() {
        let mut b = Backend::default();
        b.ready = true;
        for tracks in [vec![], vec![track("different")]] {
            let (tx, rx) = mpsc::channel();
            b.lookup = Some(rx);
            tx.send(Ok(("saved".into(), 12., tracks))).unwrap();
            b.tick();
            assert!(b.notification().is_some());
            assert!(b.pending.is_none() && b.moment.is_none());
        }
        b.moment = Some(("saved".into(), 12.));
        b.action(Action::Seek(8.));
        assert!(b.moment.is_none());
    }

    #[test]
    fn queued_hotkey_pause_must_be_acknowledged_before_restoring_gain() {
        let mut b = Backend::default();
        b.ready = true;
        b.sleep_gain(0.0);
        b.requested_pause = Some(true);
        b.sleep_pausing = true;
        b.observe_pause(false);
        assert_eq!(b.sleep_gain, Some(0.0));
        b.observe_pause(true);
        assert!(!b.sleep_pausing && b.sleep_gain.is_none());
    }

    #[test]
    fn close_flushes_last_volume_even_when_muted_before_login() {
        let path = std::env::temp_dir().join(format!("pulse-volume-test-{}", std::process::id()));
        write_atomic(&path, b"NaN").unwrap();
        assert_eq!(read_volume(&path), None);
        let mut b = Backend::default();
        b.writer = Some(writer(path.clone()));
        b.action(Action::Volume(0.8));
        b.action(Action::Volume(0.0));
        b.action(Action::Volume(f32::NAN));
        assert_eq!(read_volume(&path), None);
        drop(b);
        assert_eq!(read_volume(&path), Some(0.0));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn confirmed_likes_outlive_stale_list_response_but_not_logout() {
        let mut b = Backend::default();
        b.replace_library(library_rows());
        b.opened = Some(0);
        b.loading_list = true;
        let (tx, rx) = mpsc::channel();
        b.selection = Some(rx);
        let (likes, replies) = mpsc::channel();
        b.reactions = Some((likes.clone(), replies));
        likes.send(Ok((track("old"), false))).unwrap();
        likes.send(Ok((track("new"), true))).unwrap();
        b.tick();
        tx.send(Ok(vec![track("old"), track("kept")])).unwrap();
        b.tick();
        assert_eq!(
            b.tracks.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            ["new", "kept"]
        );
        assert_eq!(b.take_reaction(), Some(Ok(true)));
        assert_eq!(b.take_reaction(), None);
        likes.send(Ok((track("new"), false))).unwrap();
        b.tick();
        b.queue.rows.push(track("next"));
        b.liked = true;
        b.wave = true;
        b.action(Action::Logout);
        assert_eq!(b.take_reaction(), None);
        assert!(likes.send(Ok((track("late"), true))).is_err());
        assert!(b.opened.is_none() && b.tracks.is_empty() && b.covers.is_empty());
        assert!(!b.wave && !b.liked && b.queue().is_empty());
    }

    #[test]
    fn rejected_like_preserves_the_saved_list_and_reports_failure() {
        let mut b = Backend::default();
        b.opened = Some(0);
        b.tracks.push(track("kept"));
        let (tx, rx) = mpsc::channel();
        tx.send(Err(LIKE_ERROR)).unwrap();
        b.reactions = Some((tx, rx));
        b.tick();
        assert_eq!(b.tracks[0].id, "kept");
        assert_eq!(b.take_reaction(), Some(Err(())));
        assert_eq!(b.notification(), Some(LIKE_ERROR));
        assert_eq!(b.notice.unwrap().0, LIKE_ERROR);
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        self.flush_volume();
        if self.player.is_some()
            && self.pending.is_none()
            && self.switching.is_none()
            && self.moment.is_none()
        {
            self.dirty.store(true, Ordering::Relaxed);
            self.sample();
            if !self.uid.is_empty()
                && self.current.is_some()
                && self.jump_target.is_none()
                && !self.loading
            {
                let playing = !self.requested_pause.unwrap_or(!self.playing) && !self.sleep_pausing;
                if let Err(error) = snapshot::save(
                    &config::dir().join("playback.json"),
                    &self.uid,
                    &self.queue,
                    self.position,
                    playing,
                ) {
                    eprintln!("Не удалось сохранить очередь: {error}");
                }
            }
        }
        if let Some(player) = self.player.take() {
            player.leave();
        }
        if let Some(done) = self.saving.take() {
            let _ = done.recv_timeout(Duration::from_secs(2));
        }
        if let Some(done) = self.saving_volume.take() {
            let _ = done.recv_timeout(Duration::from_secs(2));
        }
    }
}
