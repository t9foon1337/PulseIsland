use reqwest::blocking::{Client, RequestBuilder};
use serde_json::Value;
use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use yamusic_core::api::{Api, SyncLine, Track};

#[derive(Debug)]
pub struct Line {
    pub at: Option<f32>,
    pub end: Option<f32>,
    pub text: String,
    pub marks: Vec<(f32, usize)>,
}

impl Line {
    pub fn start(&self) -> Option<f32> {
        // A line header may precede the first sung word by several seconds.
        self.at.map(|at| self.marks.first().map_or(at, |m| m.0))
    }
}

fn synced(rows: &[SyncLine]) -> Vec<Line> {
    let mut out = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        if row.from.is_finite() && row.from >= 0.0 {
            // The core derives `to` from the next tag, dropping empty tags from its output.
            // Only a distinct `to` carries extra information (e.g. a timed silence).
            let end = row
                .to
                .filter(|&t| rows.get(i + 1).is_none_or(|r| r.from != t));
            push_row(&mut out, row.from, &row.text, 0.0, end);
        }
    }
    finish_timed(out)
}

pub fn load(api: Api, track: Track) -> Result<Vec<Line>, String> {
    let original = api.lyrics(&track.id);
    let mut failed = original.is_err();
    let lyrics = original.unwrap_or_default();
    let mut best = synced(&lyrics.synced);
    if best.is_empty() {
        best = lyrics
            .text
            .into_iter()
            .filter(|s| !s.trim().is_empty())
            .map(plain)
            .collect();
    }

    let duration = (track.duration_ms as f64 / 1000.0).round() as u64;
    if quality(&best) < 3
        && (1..=3600).contains(&duration)
        && !track.title.trim().is_empty()
        && !track.artists.trim().is_empty()
        && (track.kind.is_empty() || track.kind == "music")
    {
        // Never forward the authenticated Yandex client, track ID or download URL.
        let contact = std::env::var("PULSE_ISLAND_LYRICS_CONTACT").unwrap_or_default();
        let agent = concat!("PulseIsland/", env!("CARGO_PKG_VERSION"));
        let client = Client::builder()
            .user_agent(agent)
            .https_only(true)
            .timeout(Duration::from_secs(3))
            .build();
        if let Ok(client) = client {
            let title = if track.version.trim().is_empty() {
                track.title
            } else {
                format!("{} ({})", track.title, track.version.trim())
            };
            let artist = track.artists.trim();
            let album = track.album_title.trim();
            let seconds = duration.to_string();
            let matches = |name: &Value, by: &Value, length: &Value| {
                name.as_str().is_some_and(|s| same(s, &title))
                    && by.as_str().is_some_and(|s| same(s, artist))
                    && length
                        .as_f64()
                        .is_some_and(|s| (s * 1000.0 - track.duration_ms as f64).abs() <= 2000.0)
            };
            static LRCLIB: AtomicU64 = AtomicU64::new(0);
            static KARALYR: AtomicU64 = AtomicU64::new(0);
            static RED: AtomicU64 = AtomicU64::new(0);
            let identified = format!("{agent} ({})", contact.trim());
            for (endpoint, cooldown) in [
                ("https://lrclib.net/api/get", &LRCLIB),
                ("https://karalyr.com/api/get", &KARALYR),
            ] {
                let mut request = client.get(endpoint).query(&[
                    ("track_name", title.as_str()),
                    ("artist_name", artist),
                    ("duration", &seconds),
                ]);
                if !album.is_empty() {
                    request = request.query(&[("album_name", album)]);
                }
                if endpoint.contains("lrclib") && !contact.trim().is_empty() {
                    request = request.header(reqwest::header::USER_AGENT, &identified);
                }
                let Some(body) = fetch(request, cooldown, &mut failed) else {
                    continue;
                };
                let Ok(doc) = serde_json::from_str::<Value>(&body) else {
                    failed = true;
                    continue;
                };
                if doc["instrumental"] == true
                    || !matches(&doc["trackName"], &doc["artistName"], &doc["duration"])
                {
                    continue;
                }
                let mut lines = if doc["hasWordSync"] == true {
                    doc["lyricsfile"]
                        .as_str()
                        .map(lyricsfile)
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                if quality(&lines) < 3 {
                    if let Some(lrc) = doc["syncedLyrics"].as_str() {
                        prefer(&mut lines, parse_lrc(lrc));
                    }
                }
                if lines.is_empty() && best.is_empty() {
                    if let Some(text) = doc["plainLyrics"].as_str() {
                        lines = text
                            .lines()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(|s| plain(s.to_owned()))
                            .collect();
                    }
                }
                prefer(&mut best, lines);
                if quality(&best) == 3 {
                    return Ok(best);
                }
            }
            // lrc.red requires both a public project URL and an email in User-Agent.
            if contact.contains("https://") && contact.contains('@') {
                let request = client
                    .get("https://lrc.red/search.json")
                    .query(&[("q", format!("{title} {artist}"))])
                    .header(reqwest::header::USER_AGENT, &identified);
                let result = fetch(request, &RED, &mut failed)
                    .and_then(|s| serde_json::from_str::<Value>(&s).ok());
                if let Some(hits) = result.as_ref().and_then(|d| d["hits"].as_array()) {
                    let isrc = hits
                        .iter()
                        .filter(|h| matches(&h["title"], &h["artist"], &h["duration"]))
                        .filter_map(|h| h["isrc"].as_str())
                        .find(|id| id.len() == 12 && id.bytes().all(|b| b.is_ascii_alphanumeric()));
                    if let Some(id) = isrc {
                        let request = client
                            .get(format!("https://lrc.red/s/{id}.lrc"))
                            .header(reqwest::header::USER_AGENT, &identified);
                        if let Some(lrc) = fetch(request, &RED, &mut failed) {
                            prefer(&mut best, parse_lrc(&lrc));
                        }
                    }
                }
            }
        } else {
            failed = true;
        }
    }
    if !best.is_empty() {
        Ok(best)
    } else if failed {
        Err("Не удалось загрузить текст. Попробуйте ещё раз.".into())
    } else {
        Err("Для этого трека текст не найден".into())
    }
}

fn same(a: &str, b: &str) -> bool {
    a.trim()
        .chars()
        .flat_map(char::to_lowercase)
        .eq(b.trim().chars().flat_map(char::to_lowercase))
}

fn fetch(request: RequestBuilder, cooldown: &AtomicU64, failed: &mut bool) -> Option<String> {
    let now = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    };
    if now() < cooldown.load(Relaxed) {
        *failed = true;
        return None;
    }
    let response = request.send().inspect_err(|_| *failed = true).ok()?;
    if response.status().as_u16() == 429 {
        let wait = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok()?.parse().ok())
            .unwrap_or(60);
        cooldown.fetch_max(now().saturating_add(wait), Relaxed);
    }
    if !response.status().is_success() {
        *failed |= response.status().as_u16() != 404;
        return None;
    }
    let mut body = String::new();
    const MAX: u64 = 1024 * 1024;
    if response.take(MAX + 1).read_to_string(&mut body).is_err() || body.len() as u64 > MAX {
        *failed = true;
        return None;
    }
    Some(body)
}

fn plain(text: String) -> Line {
    Line {
        at: None,
        end: None,
        text,
        marks: Vec::new(),
    }
}

fn quality(lines: &[Line]) -> u8 {
    if lines.iter().any(|l| l.marks.len() > 1) {
        3
    } else if lines.first().is_some_and(|l| l.at.is_some()) {
        2
    } else {
        u8::from(!lines.is_empty())
    }
}

fn prefer(best: &mut Vec<Line>, other: Vec<Line>) {
    if quality(&other) > quality(best) {
        *best = other;
    }
}

// Fold a timed blank into the preceding line, not a clickable, scrollable lyric row.
fn finish_timed(mut lines: Vec<Line>) -> Vec<Line> {
    lines.sort_by(|a, b| a.start().partial_cmp(&b.start()).unwrap());
    let mut blank = None;
    for line in lines.iter_mut().rev() {
        if line.text.trim().is_empty() {
            blank = line.at;
            continue;
        }
        let last = line.marks.last().map(|m| m.0).or(line.at).unwrap();
        line.end = [line.end, blank.take()]
            .into_iter()
            .flatten()
            .filter(|&t| t.is_finite() && t > last)
            .min_by(f32::total_cmp);
    }
    lines.retain(|l| !l.text.trim().is_empty());
    lines
}

fn segment_end(segment: &Value) -> Option<f32> {
    let start = segment["start_ms"].as_u64()?;
    let end = segment["end_ms"]
        .as_u64()
        .or_else(|| start.checked_add(segment["duration_ms"].as_u64()?))?;
    (end > start).then_some(end as f32 / 1000.)
}

// Holding the same byte offset between release and onset pauses the highlight,
// including when the next word wraps onto another row.
fn word_mark(marks: &mut Vec<(f32, usize)>, start: f32, offset: usize, release: Option<f32>) {
    if let Some(end) =
        release.filter(|&t| offset != 0 && t < start && marks.last().is_none_or(|m| m.0 < t))
    {
        marks.push((end, offset));
    }
    marks.push((start, offset));
}

// Lyricsfile 1.0 uses absolute milliseconds; each segment includes its own spaces.
fn lyricsfile(yaml: &str) -> Vec<Line> {
    let Ok(data) = serde_yaml_ng::from_str::<Value>(yaml) else {
        return Vec::new();
    };
    let Some(rows) = data["lines"].as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for row in rows {
        let (Some(ms), Some(text)) = (row["start_ms"].as_u64(), row["text"].as_str()) else {
            continue;
        };
        let mut line = Line {
            at: Some(ms as f32 / 1000.0),
            end: segment_end(row),
            text: text.to_owned(),
            marks: Vec::new(),
        };
        if let Some(words) = row["words"].as_array() {
            let mut cursor = 0;
            let mut word_end = None;
            for word in words {
                let (Some(start), Some(part)) = (word["start_ms"].as_u64(), word["text"].as_str())
                else {
                    break;
                };
                let part = part.trim();
                if part.is_empty() {
                    continue;
                }
                let rest = text[cursor..].trim_start();
                if !rest.starts_with(part) {
                    break;
                }
                let offset = text.len() - rest.len();
                word_mark(&mut line.marks, start as f32 / 1000., offset, word_end);
                word_end = segment_end(word);
                cursor = offset + part.len();
            }
            if !text[cursor..].trim().is_empty() || !line.marks.windows(2).all(|p| p[0].0 <= p[1].0)
            {
                line.marks.clear();
            } else {
                line.end = word_end.or(line.end);
            }
        }
        out.push(line);
    }
    finish_timed(out)
}

fn stamp(tag: &str) -> Option<f32> {
    let (minutes, seconds) = tag.split_once(':')?;
    let minutes = minutes.parse::<u32>().ok()?;
    let seconds = seconds.parse::<f32>().ok()?;
    (0.0..60.0)
        .contains(&seconds)
        .then_some(minutes as f32 * 60.0 + seconds)
}

fn bracket(s: &str) -> Option<(f32, &str)> {
    let (tag, rest) = s.strip_prefix('[')?.split_once(']')?;
    Some((stamp(tag)?, rest.trim_start()))
}

fn parse_lrc(lrc: &str) -> Vec<Line> {
    let offset = lrc
        .lines()
        .find_map(|s| {
            s.trim()
                .strip_prefix("[offset:")?
                .strip_suffix(']')?
                .trim()
                .parse::<i32>()
                .ok()
        })
        .unwrap_or(0) as f32
        / 1000.0;
    let mut out = Vec::new();
    for row in lrc.lines() {
        if let Some((at, text)) = bracket(row.trim().trim_start_matches('\u{feff}')) {
            push_row(&mut out, at, text, offset, None);
        }
    }
    finish_timed(out)
}

fn push_row(out: &mut Vec<Line>, at: f32, raw: &str, offset: f32, end: Option<f32>) {
    let mut rest = raw.trim();
    let mut repeats = Vec::new();
    while let Some((time, tail)) = bracket(rest) {
        if repeats.len() >= 32 {
            return;
        }
        repeats.push(time);
        rest = tail;
    }
    let mut text = String::new();
    let mut marks = Vec::new();
    let mut pending = None;
    let mut release = None;
    for segment in rest.split_inclusive('>') {
        let mut part = segment;
        let tag = segment
            .strip_suffix('>')
            .and_then(|s| s.rsplit_once('<'))
            .and_then(|(prefix, tag)| Some((prefix, stamp(tag)?)));
        if let Some((prefix, _)) = tag {
            part = prefix;
        }
        if text.is_empty() {
            part = part.trim_start();
        }
        if !part.trim().is_empty() {
            if let Some(time) = pending.take() {
                let offset = text.len() + part.len() - part.trim_start().len();
                word_mark(&mut marks, time, offset, release.take());
            }
        }
        text.push_str(part);
        if let Some((_, time)) = tag {
            release = release.or(pending);
            pending = Some(time);
        }
    }
    text.truncate(text.trim_end().len());
    let trailing = release.or(pending);
    if marks.first().is_some_and(|m| m.1 != 0) {
        marks.insert(0, (at, 0));
    }
    if !marks.windows(2).all(|p| p[0].0 <= p[1].0) {
        marks.clear();
    }
    for time in repeats {
        out.push(Line {
            at: Some((time - offset).max(0.0)),
            end: trailing.map(|t| (time + (t - at) - offset).max(0.0)),
            text: text.clone(),
            marks: marks
                .iter()
                .map(|&(t, i)| ((time + (t - at) - offset).max(0.0), i))
                .collect(),
        });
    }
    for mark in &mut marks {
        mark.0 = (mark.0 - offset).max(0.0);
    }
    out.push(Line {
        at: Some((at - offset).max(0.0)),
        end: trailing.map(|t| t - offset).or(end),
        text,
        marks,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_enhanced_rows_keep_utf8_boundaries_and_absolute_times() {
        let rows = parse_lrc(
            "[offset:+250]\n[00:08][00:02]<00:08>Фи<00:08.5>кса <00:09>жук<00:10>\n[00:NaN]bad",
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].at, Some(1.75));
        assert_eq!(rows[0].text, "Фикса жук");
        assert_eq!(rows[0].marks, [(1.75, 0), (2.25, 4), (2.75, 11)]);
        assert_eq!(rows[1].marks[2].0, 8.75);
        assert_eq!(rows[0].end, Some(3.75));
        assert_eq!(rows[1].end, Some(9.75));
    }

    #[test]
    fn lyricsfile_words_use_bytes_and_reject_mismatched_segments() {
        let rows = lyricsfile("lines:\n  - start_ms: 4200\n    text: 'Ю эхо'\n    words: [{start_ms: 4250, text: Ю}, {start_ms: 4500, text: ' эхо'}]\n  - start_ms: 5000\n    text: 'пух'\n    words: [{start_ms: 5000, text: пи}]");
        assert_eq!(rows[0].marks, [(4.25, 0), (4.5, 3)]);
        assert!(rows[1].marks.is_empty());
        assert_eq!(rows[1].text, "пух");
    }

    #[test]
    fn line_only_does_not_invent_word_times() {
        let rows = parse_lrc("[ar:Unknown]\n[00:01.50] маяк <3\n[00:03]\n[00:05]хлоп");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].text, "маяк <3");
        assert_eq!(rows[0].end, Some(3.));
        assert!(rows.iter().all(|l| l.marks.is_empty()));
    }

    #[test]
    fn blank_tags_end_the_previous_line_without_becoming_lyrics() {
        let rows = parse_lrc("[00:07]два\n[00:01]один\n[00:04]\n[00:03]\n[00:12]");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].end, Some(3.));
        assert_eq!(rows[1].end, Some(12.));
        assert!(parse_lrc("[00:02]\n[00:06]").is_empty());
    }

    #[test]
    fn core_keeps_an_omitted_blank_but_not_an_inferred_next_start() {
        let row = |from, to| SyncLine {
            from,
            to: Some(to),
            text: "слово".into(),
        };
        let lines = synced(&[row(1., 3.), row(7., 11.), row(11., f32::NAN)]);
        assert_eq!(lines[0].end, Some(3.));
        assert_eq!(lines[1].end, None);
        assert_eq!(lines[2].end, None);
    }

    #[test]
    fn vocal_bounds_use_only_matching_words() {
        let rows = lyricsfile(
            "lines:
  - start_ms: 1000
    end_ms: 6500
    text: 'тест'
    words: [{start_ms: 4000, duration_ms: 500, text: тест}]
  - start_ms: 8000
    end_ms: 9000
    text: 'два'
    words: [{start_ms: 8100, end_ms: 8200, text: три}]",
        );
        assert_eq!((rows[0].start(), rows[0].end), (Some(4.), Some(4.5)));
        assert_eq!((rows[1].start(), rows[1].end), (Some(8.), Some(9.)));
    }

    #[test]
    fn inline_rests_hold_the_same_utf8_offset_in_both_formats() {
        let lrc = parse_lrc("[00:00]<00:01>Я<00:02> <00:06>ты<00:07>");
        let yaml = lyricsfile(
            "lines:
  - start_ms: 0
    text: 'Я ты'
    words:
      - {start_ms: 1000, end_ms: 2000, text: Я}
      - {start_ms: 6000, end_ms: 7000, text: ты}",
        );
        for rows in [lrc, yaml] {
            assert_eq!(rows[0].marks, [(1., 0), (2., 3), (6., 3)]);
            assert_eq!(rows[0].end, Some(7.));
        }
    }
}
