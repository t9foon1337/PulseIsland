use super::{After, Cmd, Repeat, Source, Track};
use rand::Rng;

// The engine exposes only the next 30 rows, never its back stack. Keep the
// complete local list in playback order, independent of the open library page.
#[derive(Default)]
pub(super) struct Queue {
    pub(super) source: Source,
    pub(super) rows: Vec<Track>,
    pub(super) at: usize,
    pub(super) start: usize,
    pub(super) repeat: Repeat,
    // Shuffled row -> original slot. IDs alone cannot distinguish duplicates.
    pub(super) order: Vec<usize>,
}

pub(super) fn same(a: &Track, b: &Track) -> bool {
    a.id == b.id && a.album_id == b.album_id
}

impl Queue {
    pub(super) fn begin(&mut self, command: &Cmd) {
        *self = Self::default();
        if let Cmd::PlayList {
            source,
            tracks,
            start,
            ..
        } = command
        {
            self.source = source.clone();
            self.rows = tracks.clone();
            self.start = *start;
            self.rows.rotate_left(*start);
        }
    }

    pub(super) fn list(&self) -> bool {
        matches!(self.source, Source::List { .. })
    }

    pub(super) fn mix(&mut self, from_start: bool) {
        let n = self.rows.len();
        self.order.clear();
        self.order.extend(0..n);
        let first = if from_start { 0 } else { self.at + 1 };
        let mut rng = rand::rng();
        for i in (first + 1..n).rev() {
            let j = rng.random_range(first..=i);
            self.rows.swap(i, j);
            self.order.swap(i, j);
        }
    }

    pub(super) fn unmix(&mut self) {
        self.at = self.order[self.at];
        for i in 0..self.order.len() {
            while self.order[i] != i {
                let j = self.order[i];
                self.rows.swap(i, j);
                self.order.swap(i, j);
            }
        }
        self.order.clear();
    }

    // PlayList rotates the first pass; Repeat::All then uses the supplied order.
    // Jump over the already played prefix instead of moving it to the tail.
    pub(super) fn playback(&self) -> (Cmd, Option<usize>) {
        let (tracks, start, after, jump) = if self.list() {
            let mut tracks = self.rows.clone();
            let start = if self.order.is_empty() { self.start } else { 0 };
            tracks.rotate_right(start);
            (
                tracks,
                start,
                After::Wave(Source::Wave),
                self.at.checked_sub(1),
            )
        } else {
            let station = if self.source.station().is_some() {
                self.source.clone()
            } else {
                Source::Wave
            };
            (self.rows[self.at..].to_vec(), 0, After::Wave(station), None)
        };
        (
            Cmd::PlayList {
                source: self.source.clone(),
                tracks,
                start,
                after,
            },
            jump,
        )
    }

    pub(super) fn observe(&mut self, source: &Source, current: &Track, upcoming: Vec<Track>) {
        if self.source != *source {
            *self = Self {
                source: source.clone(),
                ..Self::default()
            };
        }
        let matches = |t: &Track| same(t, current);
        let first = if self.start == 0 || !self.order.is_empty() {
            0
        } else {
            self.rows.len() - self.start
        };
        let tail = &self.rows[self.at..];
        // Adjacent duplicate entries have the same ID but a shorter remaining queue.
        let advance_duplicate = tail.len() == upcoming.len() + 2
            && tail.first().is_some_and(matches)
            && tail.get(1).is_some_and(matches);
        if self.repeat == Repeat::All
            && tail.len() == 1
            && self.rows.get(first).is_some_and(matches)
            && upcoming.len() == (self.rows.len() - 1).min(30)
        {
            if self.order.is_empty() {
                self.rows.rotate_right(self.start);
                self.start = 0;
            }
            self.at = 0;
        } else if advance_duplicate {
            self.at += 1;
        } else if !tail.first().is_some_and(matches) {
            if let Some(skip) = tail.iter().position(matches) {
                self.at += skip;
            } else if self.list()
                && self.order.is_empty()
                && self.rows.get(first).is_some_and(matches)
            {
                self.rows.rotate_right(self.start);
                self.start = 0;
                self.at = 0;
            } else if self.list() {
                self.order.clear();
                self.rows.clear();
                self.start = 0;
                self.at = 0;
                self.rows.push(current.clone());
            } else {
                // The wave may replace its recommendations on every skip.
                self.rows.truncate(self.at + 1);
                self.at = self.rows.len();
                self.rows.push(current.clone());
            }
        }
        if !self.list() && self.at > 500 {
            self.rows.drain(..self.at - 500);
            self.at = 500;
        }
        let rest = &self.rows[self.at + 1..];
        if rest.len().min(30) == upcoming.len()
            && rest.iter().zip(&upcoming).all(|(a, b)| same(a, b))
        {
            return;
        }
        self.rows.truncate(self.at + 1);
        self.order.clear();
        self.rows.extend(upcoming);
        self.start = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::super::ListKind;
    use super::*;
    fn track(id: &str) -> Track {
        yamusic_core::api::parse_track(&serde_json::json!({"id":id,"title":id})).unwrap()
    }
    fn ids(q: &Queue) -> Vec<&str> {
        q.rows.iter().map(|t| t.id.as_str()).collect()
    }

    #[test]
    fn wave_replaces_only_future_and_returns_to_same_station() {
        let source = Source::Seed {
            station: "artist:7".into(),
            header: "Моя волна".into(),
            title: "Исполнитель".into(),
        };
        let mut q = Queue::default();
        q.observe(&source, &track("a"), vec![track("b"), track("c")]);
        q.observe(&source, &track("b"), vec![track("d")]);
        q.observe(&source, &track("d"), vec![track("e")]);
        assert_eq!(ids(&q), ["a", "b", "d", "e"]);
        assert_eq!(q.at, 2);
        q.at = 1;
        let (
            Cmd::PlayList {
                tracks,
                after: After::Wave(next),
                ..
            },
            None,
        ) = q.playback()
        else {
            panic!()
        };
        assert_eq!(next, source);
        assert_eq!(
            tracks.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            ["b", "d", "e"]
        );
        q.observe(&source, &track("b"), vec![track("d"), track("e")]);
        assert_eq!(q.at, 1);
    }

    #[test]
    fn wave_history_retains_last_500_and_all_future_rows_after_a_long_rewind() {
        let mut q = Queue::default();
        for i in 0..=503 {
            q.observe(&Source::Wave, &track(&i.to_string()), vec![]);
        }
        assert_eq!((q.at, q.rows[0].id.as_str()), (500, "3"));
        q.at = 0;
        q.observe(
            &Source::Wave,
            &track("3"),
            (4..34).map(|id| track(&id.to_string())).collect(),
        );
        assert_eq!(q.rows.last().unwrap().id, "503");
        assert_eq!(q.rows.len(), 501);
    }

    #[test]
    fn rotated_playlist_keeps_unpublished_tail_and_duplicate_rows() {
        let source = Source::List {
            kind: ListKind::Playlist,
            id: "1:3".into(),
            title: "Тест".into(),
        };
        let mut q = Queue::default();
        q.begin(&Cmd::PlayList {
            source: source.clone(),
            tracks: (0..72).map(|i| track(&i.to_string())).collect(),
            start: 20,
            after: After::Wave(Source::Wave),
        });
        q.observe(
            &source,
            &track("21"),
            (22..52).map(|i| track(&i.to_string())).collect(),
        );
        assert_eq!((q.at, q.rows.len()), (1, 72));
        let (
            Cmd::PlayList {
                tracks,
                start,
                after: After::Wave(Source::Wave),
                ..
            },
            jump,
        ) = q.playback()
        else {
            panic!()
        };
        assert_eq!((tracks[0].id.as_str(), start, jump), ("0", 20, Some(0)));
        q.repeat = Repeat::All;
        q.observe(&source, &track("19"), vec![]);
        q.observe(
            &source,
            &track("0"),
            (1..31).map(|i| track(&i.to_string())).collect(),
        );
        assert_eq!((q.at, q.start, q.rows.len()), (0, 0, 72));
        q.begin(&Cmd::PlayList {
            source: source.clone(),
            tracks: vec![track("a"), track("a"), track("b")],
            start: 0,
            after: After::Wave(Source::Wave),
        });
        q.observe(&source, &track("a"), vec![track("b")]);
        assert_eq!(q.at, 1);
    }

    #[test]
    fn mixing_preserves_history_duplicates_and_the_full_unpublished_tail() {
        let mut q = Queue {
            source: Source::List {
                kind: ListKind::Album,
                id: "9".into(),
                title: "A".into(),
            },
            rows: (0..80).map(|i| track(&(i / 2).to_string())).collect(),
            at: 5,
            start: 17,
            repeat: Repeat::All,
            ..Queue::default()
        };
        q.mix(false);
        assert_eq!(&q.order[..6], &[0, 1, 2, 3, 4, 5]);
        let (Cmd::PlayList { tracks, start, .. }, jump) = q.playback() else {
            panic!()
        };
        assert_eq!((start, jump, tracks.len()), (0, Some(4), 80));
        assert!(tracks
            .iter()
            .zip(&q.order)
            .all(|(t, i)| t.id == (i / 2).to_string()));
        q.at = 79;
        q.observe(&q.source.clone(), &tracks[0], tracks[1..31].to_vec());
        assert_eq!((q.at, q.rows.len()), (0, 80));
        q.at = 38;
        let slot = q.order[38];
        q.unmix();
        assert_eq!((q.at, q.start), (slot, 17));
        assert!(q
            .rows
            .iter()
            .enumerate()
            .all(|(i, t)| t.id == (i / 2).to_string()));
    }
}
