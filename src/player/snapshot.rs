use super::{queue::Queue, write_atomic, ListKind, Repeat, Result, Source, Track};
use serde_json::{json, Value};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};
use yamusic_core::api::{parse_track, Named};

const VERSION: u8 = 1;
const MAX_BYTES: usize = 16 * 1024 * 1024;
const INVALID: &str = "Сохранённая очередь повреждена";
const UNREADABLE: &str = "Не удалось прочитать очередь";

fn source_json(source: &Source) -> Value {
    match source {
        Source::Wave => json!({"kind": "wave"}),
        Source::Seed {
            station,
            header,
            title,
        } => {
            json!({"kind": "seed", "station": station, "header": header, "title": title})
        }
        Source::List { kind, id, title } => {
            let kind = match kind {
                ListKind::Playlist => "playlist",
                ListKind::Likes => "likes",
                ListKind::Album => "album",
                ListKind::Artist => "artist",
                ListKind::Tracks => "tracks",
            };
            json!({"kind": kind, "id": id, "title": title})
        }
    }
}

fn source_from(v: &Value) -> Result<Source> {
    let text = |key: &str| v[key].as_str().map(str::to_owned).ok_or(INVALID);
    let kind = match v["kind"].as_str().ok_or(INVALID)? {
        "wave" => return Ok(Source::Wave),
        "seed" => {
            return Ok(Source::Seed {
                station: text("station")?,
                header: text("header")?,
                title: text("title")?,
            })
        }
        "playlist" => ListKind::Playlist,
        "likes" => ListKind::Likes,
        "album" => ListKind::Album,
        "artist" => ListKind::Artist,
        "tracks" => ListKind::Tracks,
        _ => return Err(INVALID),
    };
    Ok(Source::List {
        kind,
        id: text("id")?,
        title: text("title")?,
    })
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_:".contains(&b))
}

fn valid_artist(a: &Named) -> bool {
    (a.id.is_empty() || valid_id(&a.id)) && a.decomposed.iter().all(valid_artist)
}

fn valid(queue: &Queue, position: f32) -> bool {
    let Some(current) = queue.rows.get(queue.at) else {
        return false;
    };
    let source_ok = match &queue.source {
        Source::Wave => queue.start == 0,
        Source::Seed { station, .. } => {
            queue.start == 0
                && station.split(',').all(|seed| {
                    seed.split_once(':')
                        .is_some_and(|(kind, id)| valid_id(kind) && valid_id(id))
                })
        }
        Source::List { id, .. } => valid_id(id) && queue.start < queue.rows.len(),
    };
    if queue.repeat == Repeat::All && !queue.list() {
        return false;
    }
    if !queue.order.is_empty() {
        if !queue.list() || queue.order.len() != queue.rows.len() || queue.order.len() < 2 {
            return false;
        }
        let mut seen = vec![false; queue.order.len()];
        for &i in &queue.order {
            if i >= seen.len() || std::mem::replace(&mut seen[i], true) {
                return false;
            }
        }
    }
    source_ok
        && position.is_finite()
        && position >= 0.0
        && (current.duration_ms == 0 || position <= current.duration_ms as f32 / 1000.0)
        && queue.rows.iter().all(|t| {
            valid_id(&t.id)
                && !t.title.trim().is_empty()
                && t.album_id.as_deref().is_none_or(valid_id)
                && t.artist_list.iter().all(valid_artist)
                && t.stream_progress.is_none_or(|p| p.is_finite() && p >= 0.0)
        })
}

pub(crate) fn public_cover(uri: &str) -> bool {
    let uri = uri
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    (uri.starts_with("avatars.yandex.net/")
        || uri.starts_with("avatars.mds.yandex.net/")
        || uri.starts_with("music-avatars.music.yandex.net/"))
        && !uri.contains(['?', '#', '\\'])
        && !uri.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn artist_json(a: &Named) -> Value {
    let mut v = json!({"id": a.id, "name": a.name, "various": a.various});
    if let Some(uri) = a.cover.as_deref().filter(|s| public_cover(s)) {
        v["cover"] = json!({"uri": uri});
    }
    if let Some(uri) = a.cutout.as_deref().filter(|s| public_cover(s)) {
        v["cutoutCover"] = json!({"uri": uri});
    }
    if !a.decomposed.is_empty() {
        // The API expects a separator before each component artist.
        v["decomposed"] = Value::Array(
            a.decomposed
                .iter()
                .flat_map(|part| [Value::from(" & "), artist_json(part)])
                .collect(),
        );
    }
    v
}

// Only public metadata, in the API's own shape. parse_track creates a detached
// track without a playlist revision, engine index or expired wave batch ID.
fn track_json(t: &Track) -> Value {
    let mut v = json!({
        "id": t.id, "title": t.title, "version": t.version,
        "durationMs": t.duration_ms, "explicit": t.explicit,
        "coverUri": t.cover.as_deref().filter(|s| public_cover(s)),
        "albums": [{"id": t.album_id, "title": t.album_title, "year": t.year}],
        "type": t.kind, "rememberPosition": t.remember_position,
    });
    v["artists"] = Value::Array(t.artist_list.iter().map(artist_json).collect());
    if let Some(uri) = t.cutout.as_deref().filter(|s| public_cover(s)) {
        v["cutoutCover"] = json!({"uri": uri});
    }
    if let Some(index) = t.position {
        v["albums"][0]["trackPosition"] = json!({"index": index});
    }
    if t.best {
        v["albums"][0]["bests"] = json!([t.id]);
    }
    if t.lyrics {
        v["lyricsInfo"] = json!({"hasAvailableTextLyrics": true});
    }
    if let Some([r, g, b]) = t.color {
        v["derivedColors"] = json!({"average": format!("{r:02x}{g:02x}{b:02x}")});
    }
    if let Some(m) = t.mood {
        v["trackParameters"] = json!({"hue": m.hue, "energy": m.energy});
    }
    if let Some(disk) = t.disk {
        v["disk"] = json!(disk);
    }
    if let Some(date) = t.pub_date {
        v["pubDate"] = json!(date);
    }
    if let Some(sec) = t.stream_progress {
        v["streamProgress"] = json!({"endPositionSec": sec});
    }
    v
}

fn track_from(v: Value) -> Result<Track> {
    if !v["durationMs"].is_u64() || !v["explicit"].is_boolean() || !v["artists"].is_array() {
        return Err(INVALID);
    }
    let mut t = parse_track(&v).ok_or(INVALID)?;
    if let Some(disk) = v.get("disk") {
        t.disk = Some(
            disk.as_u64()
                .and_then(|d| d.try_into().ok())
                .ok_or(INVALID)?,
        );
    }
    fn safe_images(artist: &Named) -> bool {
        artist.cover.as_deref().is_none_or(public_cover)
            && artist.cutout.as_deref().is_none_or(public_cover)
            && artist.decomposed.iter().all(safe_images)
    }
    if !t.cover.as_deref().is_none_or(public_cover)
        || !t.cutout.as_deref().is_none_or(public_cover)
        || !t.artist_list.iter().all(safe_images)
    {
        return Err(INVALID);
    }
    Ok(t)
}

// JSON array: one versioned header, then one API object per queue occurrence.
// Write one row at a time instead of building another copy of a large library.
type Header = (
    u8,
    String,
    Value,
    usize,
    usize,
    f32,
    bool,
    String,
    Option<String>,
);

pub(super) fn save(
    path: &Path,
    uid: &str,
    queue: &Queue,
    position: f32,
    playing: bool,
) -> io::Result<()> {
    if uid.trim().is_empty() || !valid(queue, position) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let current = &queue.rows[queue.at];
    let mut source = source_json(&queue.source);
    source["repeat"] = json!(match queue.repeat {
        Repeat::Off => "off",
        Repeat::One => "one",
        Repeat::All => "all",
    });
    if !queue.order.is_empty() {
        source["order"] = json!(queue.order);
    }
    let mut bytes = vec![b'['];
    serde_json::to_writer(
        &mut bytes,
        &(
            VERSION,
            uid,
            source,
            queue.at,
            queue.start,
            position,
            playing,
            &current.id,
            &current.album_id,
        ),
    )?;
    for track in &queue.rows {
        bytes.push(b',');
        serde_json::to_writer(&mut bytes, &track_json(track))?;
        if bytes.len() >= MAX_BYTES {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
    bytes.push(b']');
    write_atomic(path, &bytes)
}

pub(super) fn read(path: &Path, uid: &str) -> Result<Option<(Queue, f32, bool)>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(UNREADABLE),
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| UNREADABLE)?;
    if bytes.len() > MAX_BYTES {
        return Err(INVALID);
    }
    let mut values = serde_json::from_slice::<Vec<Value>>(&bytes)
        .map_err(|_| INVALID)?
        .into_iter();
    let (version, owner, source, at, start, position, playing, id, album): Header =
        serde_json::from_value(values.next().ok_or(INVALID)?).map_err(|_| INVALID)?;
    if owner.trim().is_empty() {
        return Err(INVALID);
    }
    if owner != uid {
        return Ok(None);
    }
    if version != VERSION {
        return Err(INVALID);
    }
    let queue = Queue {
        source: source_from(&source)?,
        rows: values.map(track_from).collect::<Result<_>>()?,
        at,
        start,
        repeat: match source.get("repeat").map(Value::as_str) {
            None | Some(Some("off")) => Repeat::Off,
            Some(Some("one")) => Repeat::One,
            Some(Some("all")) => Repeat::All,
            _ => return Err(INVALID),
        },
        order: match source.get("order") {
            Some(value) => value
                .as_array()
                .ok_or(INVALID)?
                .iter()
                .map(|v| {
                    v.as_u64()
                        .and_then(|i| usize::try_from(i).ok())
                        .ok_or(INVALID)
                })
                .collect::<Result<_>>()?,
            None => Vec::new(),
        },
    };
    if !valid(&queue, position) || queue.rows[at].id != id || queue.rows[at].album_id != album {
        return Err(INVALID);
    }
    Ok(Some((queue, position, playing)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn restart_preserves_account_rotation_duplicates_and_track_metadata() -> io::Result<()> {
        let path = std::env::temp_dir().join(format!("pulse-playback-{}.json", std::process::id()));
        let mut song = parse_track(&json!({
            "id": 7, "title": "Север", "version": "Live", "durationMs": 135000,
            "explicit": true, "coverUri": "music-avatars.music.yandex.net/get-music-content/42/%%",
            "albums": [{"id": 12, "title": "Зима", "year": 2025, "trackPosition": {"index": 3}}],
            "artists": [{"id": 32, "name": "Шум", "decomposed": [" & ", {"id": 33, "name": "Снег"}]},
                        {"id": 34, "name": "Ветер"}],
            "derivedColors": {"average": "#01abff"}, "lyricsInfo": {"hasAvailableSyncLyrics": true}
        })).unwrap();
        song.batch_id = "expired-batch".into();
        let mut other = song.clone();
        other.album_id = Some("13".into());
        other.cover = Some("avatars.yandex.net/private/%%?token=secret".into());
        let mut queue = Queue {
            source: Source::List {
                kind: ListKind::Playlist,
                id: "2:3".into(),
                title: "Песни".into(),
            },
            rows: vec![other, song.clone(), song.clone()],
            at: 1,
            start: 2,
            repeat: Repeat::All,
            order: vec![2, 0, 1],
        };
        save(&path, "A", &queue, 19.875, false)?;
        assert!(read(&path, "a").unwrap().is_none());
        assert!(save(&path, "A", &queue, f32::NAN, true).is_err());
        let raw = fs::read_to_string(&path)?;
        assert!(!raw.contains("expired-batch") && !raw.contains("secret"));
        let (restored, position, playing) = read(&path, "A").unwrap().unwrap();
        assert_eq!((position, playing), (19.875, false));
        assert_eq!(restored.source, queue.source);
        assert_eq!((restored.start, restored.at), (2, 1));
        assert_eq!(restored.repeat, Repeat::All);
        assert_eq!(restored.order, queue.order);
        assert_eq!(
            restored.rows.iter().map(Track::full_id).collect::<Vec<_>>(),
            ["7:13", "7:12", "7:12"]
        );
        let t = &restored.rows[1];
        assert!(t.batch_id.is_empty() && t.explicit && t.lyrics);
        assert_eq!(t.artist_list, song.artist_list);
        assert_eq!(t.artists, "Шум, Ветер");
        assert_eq!(
            (&t.title, &t.version, &t.album_title),
            (&song.title, &song.version, &song.album_title)
        );
        assert_eq!(
            (t.duration_ms, t.year, t.position),
            (135000, Some(2025), Some(3))
        );
        assert_eq!(t.cover, song.cover);
        assert_eq!(t.color, Some([1, 171, 255]));
        for (index, bad) in [(0, 2), (3, 0), (3, 3), (4, 3), (5, -1), (5, 136)] {
            let mut snapshot: Value = serde_json::from_str(&raw)?;
            snapshot[0][index as usize] = json!(bad);
            fs::write(&path, serde_json::to_vec(&snapshot)?)?;
            assert!(read(&path, "A").is_err());
        }
        let mut old: Value = serde_json::from_str(&raw)?;
        old[0][2]["order"] = json!([0, 0, 2]);
        fs::write(&path, serde_json::to_vec(&old)?)?;
        assert!(read(&path, "A").is_err());
        old[0][2] = source_json(&queue.source);
        fs::write(&path, serde_json::to_vec(&old)?)?;
        let legacy = read(&path, "A").unwrap().unwrap().0;
        assert!(legacy.order.is_empty() && legacy.repeat == Repeat::Off);
        queue.order.clear();
        queue.repeat = Repeat::One;
        queue.start = 0;
        for source in [
            Source::Wave,
            Source::Seed {
                station: "artist:32".into(),
                header: "Моя волна".into(),
                title: "Шум".into(),
            },
        ] {
            queue.source = source;
            save(&path, "A", &queue, 0.0, true)?;
            let (wave, position, playing) = read(&path, "A").unwrap().unwrap();
            assert_eq!(wave.source, queue.source);
            assert_eq!(wave.repeat, Repeat::One);
            assert_eq!((wave.at, position, playing), (1, 0.0, true));
        }
        fs::remove_file(&path)?;
        assert!(read(&path, "A").unwrap().is_none());
        Ok(())
    }
}
