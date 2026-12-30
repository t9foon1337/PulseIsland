use super::*;
use chrono::{NaiveDateTime, Timelike};
use std::time::Duration;

pub(super) type Alarm = (NaiveDate, u16);
pub(super) type Change = (NaiveDate, Option<Mark>, Option<u16>);

#[derive(Default)]
pub(super) struct Entries {
    pub marks: Dates,
    pub times: BTreeMap<NaiveDate, u16>,
}

// A reminder is an optional third element of a mark, in local minutes since midnight.
// Read again before replacing the file: never overwrite unreadable data or a rescheduled alarm.
pub(super) fn store(path: &Path, change: Option<Change>, fired: &[Alarm]) -> io::Result<Entries> {
    let rows: BTreeMap<NaiveDate, serde_json::Value> = match fs::read(path) {
        Ok(data) => serde_json::from_slice(&data)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
        Err(e) => return Err(e),
    };
    let mut entries = Entries::default();
    for (day, mut row) in rows {
        if let Some(fields) = row.as_array_mut().filter(|v| v.len() == 3) {
            let minute: u16 = serde_json::from_value(fields.pop().unwrap())?;
            if minute >= 1440 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            entries.times.insert(day, minute);
        }
        let (color, note): Mark = serde_json::from_value(row)?;
        if (color >= COLORS.len() as u32 && color >> 24 != 255)
            || note.contains(['\0', '\n', '\r'])
            || note.encode_utf16().count() > LIMIT
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        entries.marks.insert(day, (color, note));
    }
    let mut dirty = false;
    for &(day, minute) in fired {
        if entries.times.get(&day) == Some(&minute) {
            entries.times.remove(&day);
            dirty = true;
        }
    }
    if let Some((day, mark, time)) = change {
        entries.times.remove(&day);
        if let Some(mark) = mark {
            entries.marks.insert(day, mark);
            if let Some(minute) = time {
                entries.times.insert(day, minute);
            }
        } else {
            entries.marks.remove(&day);
        }
        dirty = true;
    }
    if dirty {
        let mut rows = serde_json::to_value(&entries.marks)?;
        for (day, &minute) in &entries.times {
            rows[day.to_string()]
                .as_array_mut()
                .unwrap()
                .push(minute.into());
        }
        write_atomic(path, &serde_json::to_vec(&rows)?)?;
    }
    Ok(entries)
}

pub(super) fn local_minute(now: NaiveDateTime) -> Alarm {
    (now.date(), (now.num_seconds_from_midnight() / 60) as u16)
}

impl Entries {
    // Compare wall-clock minutes, not elapsed ticks: also catches a skipped hour or a sleeping PC.
    fn due(&mut self, now: Alarm) -> Option<Alarm> {
        let (&day, &minute) = self.times.first_key_value()?;
        if (day, minute) > now {
            return None;
        }
        self.times.pop_first()
    }
}

#[cfg(test)]
fn test_file(id: thread::ThreadId) -> std::path::PathBuf {
    env::temp_dir().join(format!(
        "PulseIsland-{}-{id:?}-reminders.json",
        std::process::id()
    ))
}

impl Calendar {
    pub fn take_reminder(&mut self) -> Option<String> {
        let entries = self.entries.as_mut()?;
        if entries.times.is_empty()
            || self.job.is_some()
            || self.next_notice.is_some_and(|at| Instant::now() < at)
        {
            return None;
        }
        let now = local_minute(Local::now().naive_local());
        let Some((day, minute)) = entries.due(now) else {
            self.next_notice = Some(Instant::now() + Duration::from_secs(1));
            return None;
        };
        let note = &entries.marks[&day].1;
        let mut message = format!(
            "{} {:02}:{:02} · ",
            day.format("%d.%m"),
            minute / 60,
            minute % 60
        );
        if note.is_empty() {
            message.push_str("Напоминание");
        } else if let Some((end, _)) = note.char_indices().nth(32) {
            message.push_str(&note[..end]);
            message.push('…');
        } else {
            message.push_str(note);
        }
        if let Some(d) = &mut self.draft {
            if self.selected == Some(day) && d.time == Some(minute) {
                d.time = None;
            }
        }
        // Space out missed notices, and keep failed acknowledgements out of the live schedule.
        self.next_notice = Some(Instant::now() + Duration::from_secs(6));
        self.fired.push((day, minute));
        self.start(None);
        Some(message)
    }

    pub(super) fn start(&mut self, change: Option<Change>) {
        self.saving = change.is_some();
        if self.saving {
            self.notice = None;
        }
        // A user save can arrive while a reminder is being dismissed. Serialize both writes.
        if self.job.is_some() {
            self.queued = change;
            return;
        }
        let fired = self.fired.clone();
        #[cfg(test)]
        let scope = thread::current().id();
        let job = thread::Builder::new()
            .name("calendar".into())
            .spawn(move || {
                #[cfg(not(test))]
                let path = {
                    let root = env::var_os("APPDATA").ok_or(io::ErrorKind::NotFound)?;
                    Path::new(&root).join("PulseIsland/calendar.json")
                };
                #[cfg(test)]
                let path = test_file(scope);
                store(&path, change, &fired)
            });
        match job {
            Ok(job) => self.job = Some(job),
            Err(_) => self.failed(),
        }
    }

    fn failed(&mut self) {
        if self.saving {
            self.saving = false;
            if let Some(d) = &mut self.draft {
                d.confirm = false;
            }
            self.notice = Some("Не сохранено. Проверьте доступ к calendar.json и повторите.");
        }
        if self.entries.is_none() || !self.fired.is_empty() {
            self.retry = Some(Instant::now() + Duration::from_secs(30));
        }
    }

    pub(super) fn finish(&mut self) {
        let queued = self.queued.take();
        if queued.is_some() {
            self.saving = false;
        }
        match self.job.take().unwrap().join() {
            Ok(Ok(entries)) => {
                self.entries = Some(entries);
                self.fired.clear();
                self.retry = None;
                if self.saving {
                    self.saving = false;
                    self.close();
                }
            }
            _ => self.failed(),
        }
        if queued.is_some() {
            self.start(queued);
        }
    }
}

// Keep hour and minute controls independent; crossing midnight must not move the note.
const STEPS: [(f32, f32, &str, i16); 6] = [
    (114., 36., "−ч", -60),
    (152., 36., "+ч", 60),
    (260., 40., "−10м", -10),
    (302., 37., "−1м", -1),
    (341., 37., "+1м", 1),
    (380., 40., "+10м", 10),
];
pub(super) const END: usize = ALARM + 1 + STEPS.len();

impl Draft {
    pub(super) fn time_hit(&self, x: f32) -> Option<usize> {
        if self.time.is_none() || x < 110. {
            return Some(ALARM);
        }
        STEPS
            .iter()
            .position(|&(left, w, _, _)| (left..left + w).contains(&x))
            .map(|i| ALARM + 1 + i)
    }

    pub(super) fn change_time(&mut self, button: usize, day: NaiveDate, now: Alarm) {
        self.confirm = false;
        if button == ALARM {
            self.time = match self.time {
                Some(_) => None,
                None if day == now.0 => Some((now.1 + 5).min(1439)),
                None => Some(9 * 60),
            };
        } else if let Some(time) = &mut self.time {
            let delta = STEPS[button - ALARM - 1].3;
            let t = *time as i16;
            *time = (if delta.abs() == 60 {
                (t + delta).rem_euclid(1440)
            } else {
                t / 60 * 60 + (t % 60 + delta).rem_euclid(60)
            }) as u16;
        }
    }

    pub(super) fn paint_time(&self, c: &mut Canvas, dy: f32) {
        let y = 380. + dy;
        let w = if self.time.is_some() { 90. } else { 400. };
        c.pill(20., y - 17., w, 34., FOG);
        c.glow(20., y - 17., w, 34., self.hover[ALARM]);
        if let Some(t) = self.time {
            c.icon("bell", 40., y, 16., WHITE);
            c.text(1, 13., "Снять", 55., y, 51., WHITE);
            c.center(
                1,
                18.,
                &format!("{:02}:{:02}", t / 60, t % 60),
                188.,
                y,
                72.,
                WHITE,
            );
            for (i, &(x, w, label, _)) in STEPS.iter().enumerate() {
                c.pill(x, y - 17., w, 34., FOG);
                c.glow(x, y - 17., w, 34., self.hover[ALARM + 1 + i]);
                c.center(1, 12., label, x, y, w, WHITE);
            }
        } else {
            c.icon("bell", 41., y, 16., SOFT);
            c.text(1, 14., "Добавить напоминание", 60., y, 266., WHITE);
            c.center(0, 13., "Выкл.", 344., y, 68., SOFT);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_controls_wrap_without_moving_the_note_to_another_day() {
        let day = NaiveDate::from_ymd_opt(2024, 2, 29).unwrap();
        let now = (day, 1438);
        let mut d = Draft::new(day, None);
        for (x, expected) in [(50., 1439), (168., 59), (359., 0), (320., 59), (400., 9)] {
            d.change_time(d.hit(x, 380.).unwrap(), day, now);
            assert_eq!(d.time, Some(expected));
        }
    }

    #[test]
    fn due_at_exact_minute_or_after_sleep_only_once() {
        let today = NaiveDate::from_ymd_opt(2024, 3, 1).unwrap();
        let yesterday = today.pred_opt().unwrap();
        let mut entries = Entries::default();
        entries.times.insert(yesterday, 1439);
        entries.times.insert(today, 61);
        assert_eq!(entries.due((today, 60)), Some((yesterday, 1439)));
        assert_eq!(entries.due((today, 60)), None);
        assert_eq!(entries.due((today, 61)), Some((today, 61)));
        assert_eq!(entries.due((today, 61)), None);
    }

    #[test]
    fn hidden_calendar_dismisses_overdue_alarm_without_closing_a_draft() -> io::Result<()> {
        let file = test_file(thread::current().id());
        let day = NaiveDate::from_ymd_opt(2000, 1, 1).unwrap();
        let mark = (0xff123456, "Встреча".to_owned());
        fs::write(&file, r#"{"1999-12-31":[4,"Старая заметка"]}"#)?;
        store(&file, Some((day, Some(mark.clone()), Some(1))), &[])?;
        let mut cal = Calendar::default();
        cal.tick(0., (-1., -1.), false);
        cal.finish();
        let mut month = day;
        cal.click(&mut month, 336., 278.);
        assert_eq!(
            cal.take_reminder().as_deref(),
            Some("01.01 00:01 · Встреча")
        );
        cal.finish();
        assert!(cal.editing());
        assert_eq!(cal.draft.as_ref().unwrap().time, None);
        let after = store(&file, None, &[])?;
        assert!(after.times.is_empty());
        assert_eq!(after.marks[&day], mark);
        assert_eq!(after.marks[&day.pred_opt().unwrap()].1, "Старая заметка");
        fs::remove_file(file)
    }

    #[test]
    fn stale_ack_does_not_clear_new_time_and_invalid_data_is_not_replaced() -> io::Result<()> {
        let file = test_file(thread::current().id());
        let day = NaiveDate::from_ymd_opt(2024, 2, 29).unwrap();
        fs::write(&file, r#"{"2024-02-29":[3,"",1439]}"#)?;
        assert_eq!(store(&file, None, &[(day, 10)])?.times[&day], 1439);
        store(&file, Some((day, None, None)), &[])?;
        let after = store(&file, None, &[])?;
        assert!(after.times.is_empty() && after.marks.is_empty());
        let bad = r#"{"2024-02-29":[3,"",1440]}"#;
        fs::write(&file, bad)?;
        assert!(store(&file, Some((day, None, None)), &[]).is_err());
        assert_eq!(fs::read_to_string(&file)?, bad);
        fs::remove_file(file)
    }
}
