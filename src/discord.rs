use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::PathBuf,
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicU8, Ordering::Relaxed},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::System::Pipes::{PeekNamedPipe, SetNamedPipeHandleState, PIPE_NOWAIT};
use yamusic_core::api::Track;

// Public application ID from yamusic-rs/src/platform/discord.rs, not a credential.
const APP_ID: &str = "1570815647133474856";
const APP_NAME: &str = "Pulse Island";
// https://docs.discord.com/developers/developer-tools/game-sdk#updateactivity
const RATE_MAX: usize = 5;
const WINDOW: Duration = Duration::from_secs(20);
// Loading the next song also briefly reports playing=false. Don't spend two slots on it.
const SETTLE: Duration = Duration::from_millis(450);
const POLL: Duration = Duration::from_millis(40);
const HEARTBEAT: Duration = Duration::from_secs(1);
const IDLE: u8 = 0;
const CONNECTING: u8 = 1;
const OFFLINE: u8 = 2;
const UPDATING: u8 = 3;
const LIVE: u8 = 4;
const REJECTED: u8 = 5;
const LIMITED: u8 = 6;
const CLEARING: u8 = 7;
const INVALID_APP: u8 = 8;

fn application_id(input: &str) -> &str {
    let id = input.trim_start_matches('\u{feff}').trim();
    if (17..=20).contains(&id.len())
        && !id.starts_with('0')
        && id.bytes().all(|b| b.is_ascii_digit())
        && id.parse::<u64>().is_ok()
    {
        id
    } else {
        APP_ID
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

struct LastActivity {
    id: String,
    cover: Option<String>,
    album_title: String,
    start: u64,
    length: u64,
}

pub struct Presence {
    last: Option<LastActivity>,
    tx: Option<Sender<Value>>,
    status: Arc<AtomicU8>,
    worker: Option<JoinHandle<()>>,
}

impl Presence {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        let status = Arc::new(AtomicU8::new(IDLE));
        let state = status.clone();
        let worker = thread::Builder::new()
            .name("discord-ipc".into())
            .spawn(move || run(rx, &state))
            .ok();
        Self {
            last: None,
            tx: Some(tx),
            status,
            worker,
        }
    }

    pub fn status(&self) -> &'static str {
        if self.worker.as_ref().is_none_or(JoinHandle::is_finished) {
            return "Недоступен";
        }
        match self.status.load(Relaxed) {
            IDLE => "Ожидание музыки",
            CONNECTING => "Подключение…",
            OFFLINE => "Нет соединения",
            UPDATING => "Обновление статуса…",
            LIVE => "Статус отправлен",
            REJECTED => "Статус отклонён",
            LIMITED => "Лимит Discord, ждём…",
            CLEARING => "Снятие статуса…",
            INVALID_APP => "Discord не принял ID приложения",
            _ => unreachable!(),
        }
    }

    pub fn update(&mut self, song: Option<&Track>, playing: bool, position: f32, duration: f32) {
        let song = song.filter(|_| playing);
        let now = if song.is_some() { now_ms() } else { 0 };
        self.update_at(song, position, duration, now);
    }

    fn update_at(&mut self, song: Option<&Track>, position: f32, duration: f32, now: u64) {
        let Some(tx) = &self.tx else { return };
        let Some(song) = song else {
            if self.last.take().is_some() {
                let _ = tx.send(Value::Null);
            }
            return;
        };
        let length = if duration > 0.0 && duration.is_finite() {
            (duration * 1000.0).round() as u64
        } else {
            song.duration_ms
        };
        let elapsed = (position * 1000.0).round() as u64;
        let start = now.saturating_sub(if length > 0 {
            elapsed.min(length)
        } else {
            elapsed
        });
        // Discord advances its own clock, but artwork can arrive after playback starts.
        if self.last.as_ref().is_some_and(|last| {
            last.id == song.id
                && last.cover == song.cover
                && last.album_title == song.album_title
                && last.start.abs_diff(start) < 750
                && (last.length == length
                    || (last.length != 0 && length != 0 && last.length.abs_diff(length) < 100))
        }) {
            return;
        }
        self.last = Some(LastActivity {
            id: song.id.clone(),
            cover: song.cover.clone(),
            album_title: song.album_title.clone(),
            start,
            length,
        });
        let _ = tx.send(activity(song, start, length));
    }
}

impl Drop for Presence {
    fn drop(&mut self) {
        self.tx.take(); // wakes the worker even during reconnect backoff
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn text(s: &str, fallback: &str) -> String {
    let s = s.trim();
    let s = s[..s.floor_char_boundary(128)].trim_end();
    match s.chars().nth(1) {
        None if s.is_empty() => fallback.into(),
        None => format!("«{s}»"),
        Some(_) => s.into(),
    }
}

fn activity(song: &Track, start: u64, length: u64) -> Value {
    let mut value = json!({
        "name": APP_NAME,
        "type": 2, // Listening
        "status_display_type": 0, // Name in the member list; details and state on the card.
        "details": text(&song.title, "Без названия"),
        "state": text(&song.artists, "Неизвестный исполнитель"),
        "timestamps": { "start": start },
    });
    if length > 0 {
        value["timestamps"]["end"] = json!(start.saturating_add(length));
    }
    if let Some(url) = song
        .cover_url(400)
        .filter(|url| url.len() <= 256 && crate::player::public_cover(url))
    {
        value["assets"] = json!({
            "large_image": url,
            "large_text": text(&song.album_title, APP_NAME),
        });
    }
    value
}

// Only simplify the rejected activity. One bad image must not disable art on later songs.
fn simplify_activity(activity: &mut Value, message: &str) -> bool {
    let Some(fields) = activity.as_object_mut() else {
        return false;
    };
    if message.contains("assets")
        || message.contains("large_image")
        || message.contains("large_text")
    {
        return fields.remove("assets").is_some();
    }
    if message.contains("status_display_type") {
        return fields.remove("status_display_type").is_some();
    }
    // Older clients may reject the name overrides without naming the offending field.
    let name = fields.remove("name");
    let display = fields.remove("status_display_type");
    name.is_some() || display.is_some() || fields.remove("assets").is_some()
}

#[derive(Default)]
struct Outbox {
    latest: Value,
    due: Option<Instant>,
    sends: VecDeque<Instant>,
    // A disconnected pipe doesn't prove that Discord cleared our process's presence.
    active: bool,
}

impl Outbox {
    fn replace(&mut self, value: Value, now: Instant) {
        self.latest = value;
        self.due = Some(now + SETTLE);
    }

    fn slot(&mut self, now: Instant, clear: bool) -> Duration {
        while self
            .sends
            .front()
            .is_some_and(|t| now.duration_since(*t) >= WINDOW)
        {
            self.sends.pop_front();
        }
        // Keep one SET_ACTIVITY available for pause, even after rapid seeks/reconnects.
        let limit = if clear { RATE_MAX } else { RATE_MAX - 1 };
        if self.sends.len() < limit {
            Duration::ZERO
        } else {
            (self.sends[self.sends.len() - limit] + WINDOW).saturating_duration_since(now)
        }
    }

    // None means send the current value now, never replay a queue of intermediate songs.
    fn wait(&mut self, now: Instant, wall_ms: u64) -> Option<(u8, Duration)> {
        if self.latest["timestamps"]["end"]
            .as_u64()
            .is_some_and(|end| end <= wall_ms)
        {
            self.latest = Value::Null;
            self.due = Some(now);
        }
        if self.latest.is_null() && !self.active {
            return Some((IDLE, Duration::from_secs(3600)));
        }
        let Some(due) = self.due else {
            return Some((LIVE, HEARTBEAT));
        };
        let clear = self.latest.is_null();
        let delay = self.slot(now, clear);
        if !delay.is_zero() {
            return Some((LIMITED, delay.min(HEARTBEAT)));
        }
        if now < due {
            return Some((if clear { CLEARING } else { UPDATING }, due - now));
        }
        None
    }

    fn sent(&mut self, now: Instant) {
        self.sends.push_back(now);
        self.active |= !self.latest.is_null();
        self.due = None;
    }
}

struct Pipe {
    file: File,
    nonce: u64,
    pending: Option<Instant>,
    clearing: bool,
}

impl Pipe {
    fn open(app_id: &str) -> io::Result<Self> {
        let file = (0..10)
            .find_map(|i| {
                OpenOptions::new()
                    .read(true)
                    .write(true)
                    .security_qos_flags(0) // SECURITY_ANONYMOUS
                    .open(format!(r"\\.\pipe\discord-ipc-{i}"))
                    .ok()
            })
            .ok_or(io::ErrorKind::NotFound)?;
        // No blocking reads or writes even if the desktop client hangs during shutdown.
        if unsafe { SetNamedPipeHandleState(file.as_raw_handle(), &PIPE_NOWAIT, null(), null()) }
            == 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut pipe = Self {
            file,
            nonce: 0,
            pending: None,
            clearing: false,
        };
        pipe.send(0, &json!({"v": 1, "client_id": app_id}))?;
        Ok(pipe)
    }

    fn send(&mut self, opcode: u32, body: &Value) -> io::Result<()> {
        let mut frame = Vec::with_capacity(512);
        frame.extend_from_slice(&opcode.to_le_bytes());
        frame.extend_from_slice(&[0; 4]);
        serde_json::to_writer(&mut frame, body)?;
        let len = (frame.len() - 8) as u32;
        frame[4..8].copy_from_slice(&len.to_le_bytes());
        self.file.write_all(&frame)?;
        self.pending = Some(Instant::now());
        Ok(())
    }

    fn publish(&mut self, activity: &Value) -> io::Result<()> {
        self.nonce += 1;
        self.clearing = activity.is_null();
        let cmd = json!({
            "cmd": "SET_ACTIVITY",
            "args": {"pid": std::process::id(), "activity": activity},
            "nonce": self.nonce.to_string(),
        });
        self.send(1, &cmd)
    }

    fn receive(&mut self) -> io::Result<Option<(u32, Value)>> {
        let mut header = [0u8; 8];
        let mut read = 0;
        let mut available = 0;
        // Peek also detects a closed pipe while the same track keeps playing.
        let ok = unsafe {
            PeekNamedPipe(
                self.file.as_raw_handle(),
                header.as_mut_ptr().cast(),
                8,
                &mut read,
                &mut available,
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        if read < 8 {
            return Ok(None);
        }
        let op = u32::from_le_bytes(header[..4].try_into().unwrap());
        let len = u32::from_le_bytes(header[4..].try_into().unwrap());
        if len > 1024 * 1024 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if available < len + 8 {
            return Ok(None);
        }
        let mut frame = vec![0; len as usize + 8];
        self.file.read_exact(&mut frame)?;
        match op {
            1 | 2 => Ok(Some((op, serde_json::from_slice(&frame[8..])?))),
            3 => {
                frame[..4].copy_from_slice(&4u32.to_le_bytes()); // ping → pong, same payload
                self.file.write_all(&frame)?;
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    fn step(&mut self, out: &mut Outbox) -> Result<(u8, Duration), u8> {
        if let Some((op, reply)) = self.receive().map_err(|_| OFFLINE)? {
            if op == 2 {
                // RPC CLOSE codes differ from ERROR codes on command responses.
                return Err(match reply["code"].as_u64() {
                    Some(4000) => INVALID_APP,
                    Some(4002) => LIMITED,
                    _ => OFFLINE,
                });
            }
            if self.pending.is_some() && self.nonce == 0 {
                if reply["evt"] != "READY" {
                    return Err(if reply["data"]["code"] == 4007 {
                        INVALID_APP
                    } else {
                        REJECTED
                    });
                }
                self.pending = None;
            } else if self.pending.is_some() && reply["nonce"] == self.nonce.to_string() {
                self.pending = None;
                if reply["evt"] == "ERROR" {
                    // A late rejection of a superseded song must not downgrade its replacement.
                    if out.due.is_none() {
                        let error = &reply["data"];
                        if error["code"] != 4000
                            || !simplify_activity(
                                &mut out.latest,
                                error["message"].as_str().unwrap_or_default(),
                            )
                        {
                            return Err(REJECTED);
                        }
                        out.due = Some(Instant::now());
                    }
                } else if self.clearing {
                    out.active = false;
                }
            }
        }
        let now = Instant::now();
        if let Some(at) = self.pending {
            if now.duration_since(at) >= Duration::from_secs(5) {
                return Err(OFFLINE);
            }
            if self.nonce == 0 {
                return Ok((CONNECTING, POLL));
            }
            if out.due.is_none() {
                return Ok((if self.clearing { CLEARING } else { UPDATING }, POLL));
            }
        }
        // A new nonce supersedes a slow ACK. Never wait five seconds to clear on pause.
        if let Some(wait) = out.wait(now, now_ms()) {
            return Ok(wait);
        }
        self.publish(&out.latest).map_err(|_| OFFLINE)?;
        out.sent(Instant::now());
        Ok((if self.clearing { CLEARING } else { UPDATING }, POLL))
    }
}

fn run(rx: Receiver<Value>, status: &AtomicU8) {
    let config = std::env::var_os("APPDATA")
        .and_then(|root| {
            let path = PathBuf::from(root).join("PulseIsland/discord-app-id.txt");
            std::fs::read_to_string(path).ok()
        })
        .unwrap_or_default();
    let mut app_id = application_id(&config);
    let mut pipe: Option<Pipe> = None;
    let mut out = Outbox::default();
    let mut retry = (Instant::now(), OFFLINE);
    let mut timeout = Duration::from_secs(3600);
    loop {
        let event = rx.recv_timeout(timeout);
        let now = Instant::now();
        match event {
            Ok(value) => out.replace(rx.try_iter().last().unwrap_or(value), now),
            Err(RecvTimeoutError::Disconnected) => {
                if let Some(mut p) = pipe {
                    if out.active && p.nonce != 0 && !p.clearing && out.slot(now, true).is_zero() {
                        let _ = p.publish(&Value::Null);
                    }
                }
                return;
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        if out.latest.is_null() && !out.active {
            pipe = None;
            status.store(IDLE, Relaxed);
            timeout = Duration::from_secs(3600);
            continue;
        }
        if pipe.is_none() {
            if now < retry.0 {
                timeout = retry.0 - now;
                status.store(retry.1, Relaxed);
                continue;
            }
            status.store(CONNECTING, Relaxed);
            pipe = Pipe::open(app_id).ok();
        }
        let state;
        match pipe.as_mut().ok_or(OFFLINE).and_then(|p| p.step(&mut out)) {
            Ok((next, wait)) => {
                if next == IDLE {
                    pipe = None;
                }
                state = next;
                timeout = wait;
            }
            Err(error) => {
                pipe = None;
                out.due.get_or_insert(now); // resync the latest song or unacknowledged clear
                state = error;
                timeout = match error {
                    INVALID_APP if app_id != APP_ID => {
                        app_id = APP_ID;
                        Duration::ZERO
                    }
                    OFFLINE => Duration::from_secs(3),
                    _ => WINDOW,
                };
                retry = (Instant::now() + timeout, state);
            }
        }
        status.store(state, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yamusic_core::api::parse_track;

    #[test]
    #[ignore = "Requires a running desktop Discord client"]
    fn desktop_accepts_application_handshake() {
        let mut ipc = Pipe::open(APP_ID).unwrap();
        let start = Instant::now();
        loop {
            if let Some((_, reply)) = ipc.receive().unwrap() {
                assert_eq!(reply["evt"], "READY");
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "Discord handshake timed out"
            );
            thread::sleep(Duration::from_millis(40));
        }
    }

    #[test]
    fn only_a_decimal_application_snowflake_overrides_the_default() {
        let own = "1234567890123456789";
        assert_eq!(application_id(&format!("\u{feff} {own}\r\n")), own);
        for invalid in [
            "",
            "0",
            "123",
            "01234567890123456",
            "+12345678901234567",
            "18446744073709551616",
            "12345678901234567\n42",
        ] {
            assert_eq!(application_id(invalid), APP_ID);
        }
    }

    #[test]
    fn loading_and_skips_coalesce_without_clearing_or_replaying_intermediate_songs() {
        let mut out = Outbox::default();
        let now = Instant::now();
        out.replace(json!({"details": "first"}), now);
        out.sent(now + SETTLE);
        let skip = now + HEARTBEAT;
        out.replace(Value::Null, skip);
        assert_eq!(out.wait(skip, 0), Some((CLEARING, SETTLE)));
        out.replace(json!({"details": "intermediate"}), skip + POLL);
        let last = skip + POLL * 2;
        out.replace(json!({"details": "last"}), last);
        assert_eq!(out.wait(skip + SETTLE, 0), Some((UPDATING, POLL * 2)));
        assert_eq!(out.wait(last + SETTLE, 0), None);
        assert_eq!(out.latest["details"], "last");
    }

    #[test]
    fn pause_uses_reserved_slot_and_resume_waits_for_the_rolling_window() {
        let mut out = Outbox::default();
        let now = Instant::now();
        for i in 0..4 {
            let at = now + HEARTBEAT * i;
            out.replace(json!({"track": i}), at);
            assert_eq!(out.wait(at + SETTLE, 0), None);
            out.sent(at + SETTLE);
        }
        let skip = now + HEARTBEAT * 4;
        out.replace(json!({"track": 5}), skip);
        assert_eq!(out.wait(skip + SETTLE, 0).unwrap().0, LIMITED);
        out.replace(Value::Null, skip + HEARTBEAT);
        let pause = skip + HEARTBEAT + SETTLE;
        assert_eq!(out.wait(pause, 0), None);
        out.sent(pause);
        assert_eq!(out.slot(pause, true), WINDOW - HEARTBEAT * 5);
        out.replace(json!({"track": 6}), pause + HEARTBEAT);
        let release = now + SETTLE + WINDOW + HEARTBEAT;
        assert_eq!(out.wait(release - POLL, 0), Some((LIMITED, POLL)));
        assert_eq!(out.wait(release, 0), None);
        assert_eq!(out.latest["track"], 6);
    }

    #[test]
    fn an_expired_song_is_never_republished_after_reconnect() {
        let mut out = Outbox::default();
        let now = Instant::now();
        out.replace(json!({"timestamps": {"end": 5000}}), now);
        assert_eq!(out.wait(now + SETTLE, 5000).unwrap().0, IDLE);
        assert!(out.latest.is_null());
    }

    fn offline_presence() -> (Presence, Receiver<Value>) {
        let (tx, rx) = mpsc::channel();
        let presence = Presence {
            tx: Some(tx),
            last: None,
            status: Arc::new(AtomicU8::new(IDLE)),
            worker: None,
        };
        (presence, rx)
    }

    #[test]
    fn listening_shows_song_artist_album_and_clock_after_seek() {
        let song = parse_track(&json!({
            "id": 12, "title": "Север", "artists": [{"name": "Шум"}],
            "albums": [{"title": "Зима"}], "durationMs": 180000,
            "coverUri": "avatars.yandex.net/get-music-content/42/%%"
        }))
        .unwrap();
        let (mut presence, rx) = offline_presence();
        presence.update_at(Some(&song), 10.0, 0.0, 1_000_000);
        let a = rx.try_recv().unwrap();
        assert_eq!(a["type"], 2);
        assert_eq!(a["name"], "Pulse Island");
        assert_eq!(a["status_display_type"], 0);
        assert_eq!(a["details"], "Север");
        assert_eq!(a["state"], "Шум");
        assert_eq!(a["assets"]["large_text"], "Зима");
        assert_eq!(
            a["assets"]["large_image"],
            "https://avatars.yandex.net/get-music-content/42/400x400"
        );
        assert_eq!(a["timestamps"], json!({"start": 990000, "end": 1170000}));
        presence.update_at(Some(&song), 10.1, 180.001, 1_000_100);
        assert!(rx.try_recv().is_err());
        presence.update_at(Some(&song), 60.0, 180.0, 1_000_500);
        let seek = rx.try_recv().unwrap();
        assert_eq!(seek["timestamps"], json!({"start": 940500, "end": 1120500}));
        presence.update(Some(&song), false, 60.0, 180.0);
        assert!(rx.try_recv().unwrap().is_null());
    }

    #[test]
    fn late_cover_and_album_refresh_the_same_song_without_a_seek() {
        let mut song = parse_track(&json!({"id": 12, "title": "Север"})).unwrap();
        let (mut presence, rx) = offline_presence();
        presence.update_at(Some(&song), 1.0, 180.0, 10_000);
        let first = rx.try_recv().unwrap();
        assert!(first.get("assets").is_none());

        song.cover = Some("music-avatars.music.yandex.net/get-music-content/42/%%".into());
        presence.update_at(Some(&song), 2.0, 180.0, 11_000);
        let art = rx.try_recv().unwrap();
        assert_eq!(art["timestamps"], first["timestamps"]);
        assert_eq!(art["assets"]["large_text"], "Pulse Island");
        assert_eq!(
            art["assets"]["large_image"],
            "https://music-avatars.music.yandex.net/get-music-content/42/400x400"
        );

        song.album_title = "Зима".into();
        presence.update_at(Some(&song), 3.0, 180.0, 12_000);
        assert_eq!(rx.try_recv().unwrap()["assets"]["large_text"], "Зима");
        presence.update_at(Some(&song), 4.0, 180.0, 13_000);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn invalid_fields_do_not_discard_unrelated_listening_details() {
        let song = parse_track(&json!({
            "id": 12, "title": "Север", "artists": [{"name": "Шум"}],
            "coverUri": "avatars.mds.yandex.net/get-music-content/42/%%"
        }))
        .unwrap();
        let mut a = activity(&song, 1000, 5000);
        assert!(simplify_activity(&mut a, "activity.status_display_type"));
        assert!(a.get("status_display_type").is_none());
        assert!(a["assets"]["large_image"].is_string());
        assert!(simplify_activity(&mut a, "activity.assets.large_image"));
        assert!(a.get("assets").is_none());
        assert_eq!(a["name"], "Pulse Island");
        assert!(!simplify_activity(&mut a, "activity.assets.large_image"));

        let mut legacy = activity(&song, 1000, 5000);
        assert!(simplify_activity(&mut legacy, "Invalid payload"));
        assert!(legacy.get("name").is_none());
        assert!(legacy["assets"]["large_image"].is_string());
        assert!(simplify_activity(&mut legacy, "Invalid payload"));
        assert!(!simplify_activity(&mut legacy, "Invalid payload"));
        assert_eq!(legacy["type"], 2);
        assert_eq!(legacy["details"], "Север");
        assert_eq!(legacy["state"], "Шум");
        assert_eq!(legacy["timestamps"], json!({"start": 1000, "end": 6000}));
    }

    #[test]
    fn unknown_duration_and_private_or_oversized_covers_are_not_published() {
        let mut song = parse_track(&json!({
            "id": 14, "title": format!("а{}", "界".repeat(60)),
            "coverUri": "avatars.yandex.net/get-music-content/42/%%?private=1"
        }))
        .unwrap();
        let a = activity(&song, 1000, 0);
        assert_eq!(a["timestamps"], json!({"start": 1000}));
        assert!(a.get("assets").is_none());
        assert_eq!(a["details"], format!("а{}", "界".repeat(42)));
        song.cover = Some(format!("avatars.yandex.net/{}/%%", "a".repeat(224)));
        assert!(activity(&song, 1000, 0).get("assets").is_none());
    }
}
