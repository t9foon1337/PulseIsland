use crate::paint::*;
use chrono::{Datelike, Local, Months, NaiveDate};
use image::RgbaImage;
use std::{
    collections::HashMap,
    mem::size_of,
    path::Path,
    ptr::null,
    sync::{Arc, OnceLock},
    thread,
    time::{Duration, Instant},
};
use windows::{
    core::{Interface, Result, HSTRING, PWSTR},
    Win32::{
        Devices::FunctionDiscovery::PKEY_Device_FriendlyName,
        Foundation::{SIZE, S_OK},
        Graphics::Gdi::{
            CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
            BITMAPINFOHEADER, DIB_RGB_COLORS, HBITMAP, HDC,
        },
        Media::Audio::{Endpoints::IAudioEndpointVolume, *},
        Storage::EnhancedStorage::{PKEY_FileDescription, PKEY_Software_ProductName},
        System::Com::*,
        UI::Shell::{
            IShellItem2, IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_ICONONLY,
            SIIGBF_SCALEUP,
        },
    },
};
use windows_sys::Win32::{
    Foundation::CloseHandle,
    System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    },
};

fn process_path(pid: u32) -> Option<String> {
    let mut path = [0u16; 1024];
    let mut len = path.len() as u32;
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if !handle.is_null() {
            let ok = QueryFullProcessImageNameW(handle, 0, path.as_mut_ptr(), &mut len);
            CloseHandle(handle);
            if ok != 0 {
                return String::from_utf16(&path[..len as usize]).ok();
            }
        }
    }
    None
}

// Strings returned by Core Audio are owned by the caller, including empty ones.
unsafe fn take_string(s: PWSTR) -> Option<String> {
    if s.is_null() {
        return None;
    }
    let text = s.to_string().ok();
    CoTaskMemFree(Some(s.0.cast()));
    text.filter(|v| !v.trim().is_empty())
}

fn bitmap_pixels(bitmap: HBITMAP) -> Option<RgbaImage> {
    let mut bm = BITMAP::default();
    let mut info = BITMAPINFO::default();
    unsafe {
        let size = size_of::<BITMAP>() as i32;
        if GetObjectW(bitmap, size, Some((&mut bm as *mut BITMAP).cast())) != size {
            return None;
        }
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: bm.bmWidth,
            biHeight: -bm.bmHeight,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        };
        let mut pixels = RgbaImage::new(bm.bmWidth as u32, bm.bmHeight as u32);
        let dc = CreateCompatibleDC(HDC::default());
        if dc.is_invalid() {
            return None;
        }
        let lines = GetDIBits(
            dc,
            bitmap,
            0,
            pixels.height(),
            Some(pixels.as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        );
        let _ = DeleteDC(dc);
        if lines != bm.bmHeight {
            return None;
        }
        // Shell bitmaps use premultiplied BGRA, Canvas::image expects straight RGBA.
        for pixel in pixels.pixels_mut() {
            pixel.0.swap(0, 2);
            let a = pixel[3] as u16;
            if a > 0 && a < 255 {
                for channel in &mut pixel.0[..3] {
                    *channel = ((*channel as u16 * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
        Some(pixels)
    }
}

struct ShellInfo {
    name: Option<String>,
    icon: Option<RgbaImage>,
}

fn shell_info(path: &str) -> Result<ShellInfo> {
    unsafe {
        let item: IShellItem2 = SHCreateItemFromParsingName(&HSTRING::from(path), None)?;
        let name = [PKEY_FileDescription, PKEY_Software_ProductName]
            .iter()
            .filter_map(|key| item.GetProperty(key).ok().map(|s| s.to_string()))
            .find(|s| !s.trim().is_empty());
        let icon = item
            .cast::<IShellItemImageFactory>()
            .and_then(|factory| {
                factory.GetImage(SIZE { cx: 48, cy: 48 }, SIIGBF_ICONONLY | SIIGBF_SCALEUP)
            })
            .ok()
            .and_then(|bitmap| {
                let pixels = bitmap_pixels(bitmap);
                let _ = DeleteObject(bitmap);
                pixels
            });
        Ok(ShellInfo { name, icon })
    }
}

#[derive(Hash, PartialEq, Eq)]
enum AppId {
    System,
    File(String),
    Process(u32),
}

struct App {
    label: String,
    system: bool,
    shell: OnceLock<ShellInfo>,
}

#[derive(Default)]
struct Apps {
    cache: HashMap<AppId, Arc<App>>,
    pending: Vec<(String, Arc<App>)>,
}

// Steam routes web audio through a separate Chromium executable under its installation.
fn audio_owner(path: String) -> String {
    let exe = Path::new(&path);
    if exe
        .file_name()
        .is_some_and(|s| s.eq_ignore_ascii_case("steamwebhelper.exe"))
    {
        if let Some(bin) = exe
            .ancestors()
            .find(|p| p.file_name().is_some_and(|s| s.eq_ignore_ascii_case("bin")))
        {
            if let Some(root) = bin.parent() {
                return root.join("steam.exe").to_string_lossy().into_owned();
            }
        }
    }
    path
}

impl Apps {
    fn identify(&mut self, session: &IAudioSessionControl2) -> Result<Arc<App>> {
        let pid = unsafe {
            if session.IsSystemSoundsSession() == S_OK {
                0
            } else {
                session.GetProcessId()?
            }
        };
        let path = (pid != 0)
            .then(|| process_path(pid))
            .flatten()
            .map(audio_owner);
        let id = match &path {
            _ if pid == 0 => AppId::System,
            Some(path) => AppId::File(path.to_ascii_lowercase()),
            None => AppId::Process(pid),
        };
        let app = self.cache.entry(id).or_insert_with(|| {
            let label = if pid == 0 {
                "Системные звуки".into()
            } else if let Some(path) = &path {
                Path::new(path)
                    .file_stem()
                    .and_then(|v| v.to_str())
                    .unwrap_or(path)
                    .to_owned()
            } else {
                unsafe { session.GetDisplayName().ok().and_then(|s| take_string(s)) }
                    .filter(|s| !s.starts_with('@'))
                    .unwrap_or_else(|| format!("Процесс {pid}"))
            };
            let app = Arc::new(App {
                label,
                system: pid == 0,
                shell: OnceLock::new(),
            });
            if let Some(path) = path {
                self.pending.push((path, app.clone()));
            }
            app
        });
        Ok(app.clone())
    }

    fn update(&mut self) {
        self.cache.retain(|_, app| Arc::strong_count(app) > 1);
        if self.pending.is_empty() {
            return;
        }
        // The shell may read executable resources from disk. Keep extraction off the UI thread.
        let pending = std::mem::take(&mut self.pending);
        thread::spawn(move || unsafe {
            if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_err() {
                return;
            }
            for (path, app) in pending {
                if let Ok(info) = shell_info(&path) {
                    let _ = app.shell.set(info);
                }
            }
            CoUninitialize();
        });
    }
}

enum Control {
    Master(String, IAudioEndpointVolume),
    App(Arc<App>, Vec<ISimpleAudioVolume>),
}

struct Row {
    control: Control,
    value: f32,
    muted: bool,
    failed: bool,
}

// A mixed group shows its loudest unmuted stream; a fully muted group keeps its level.
fn combined((a, muted_a): (f32, bool), (b, muted_b): (f32, bool)) -> (f32, bool) {
    match (muted_a, muted_b) {
        (true, false) => (b, false),
        (false, true) => (a, false),
        _ => (a.max(b), muted_a),
    }
}

impl Row {
    fn master(&self) -> bool {
        matches!(self.control, Control::Master(..))
    }

    fn adjust(&mut self, level: Option<f32>) {
        let muted = !self.muted;
        self.failed = unsafe {
            match &self.control {
                Control::Master(_, v) => match level {
                    Some(f) => v.SetMasterVolumeLevelScalar(f, null()),
                    None => v.SetMute(muted, null()),
                }
                .is_err(),
                Control::App(_, sessions) => {
                    let mut failed = false;
                    for v in sessions {
                        // A session can disappear mid-drag; still apply to every surviving one.
                        failed |= match level {
                            Some(f) => v.SetMasterVolume(f, null()),
                            None => v.SetMute(muted, null()),
                        }
                        .is_err();
                    }
                    failed
                }
            }
        };
        if !self.failed {
            if let Some(f) = level {
                self.value = f;
            } else {
                self.muted = muted;
            }
        }
    }
}

fn add_session(
    rows: &mut Vec<Row>,
    start: usize,
    s: IAudioSessionControl,
    apps: &mut Apps,
) -> Result<()> {
    unsafe {
        if s.GetState()? == AudioSessionStateExpired {
            return Ok(());
        }
        let v = s.cast::<ISimpleAudioVolume>()?;
        let value = v.GetMasterVolume()?;
        let muted = v.GetMute()?.as_bool();
        let app = apps.identify(&s.cast()?)?;
        for row in &mut rows[start..] {
            if let Control::App(existing, sessions) = &mut row.control {
                if Arc::ptr_eq(existing, &app) {
                    sessions.push(v);
                    (row.value, row.muted) = combined((row.value, row.muted), (value, muted));
                    return Ok(());
                }
            }
        }
        rows.push(Row {
            control: Control::App(app, vec![v]),
            value,
            muted,
            failed: false,
        });
        Ok(())
    }
}

fn add_device(rows: &mut Vec<Row>, dev: &IMMDevice, apps: &mut Apps) -> Result<()> {
    unsafe {
        let name = dev
            .OpenPropertyStore(STGM_READ)
            .and_then(|store| store.GetValue(&PKEY_Device_FriendlyName))
            .ok()
            .map(|s| s.to_string())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "Вывод по умолчанию".into());
        let master: IAudioEndpointVolume = dev.Activate(CLSCTX_ALL, None)?;
        rows.push(Row {
            value: master.GetMasterVolumeLevelScalar()?,
            muted: master.GetMute()?.as_bool(),
            control: Control::Master(name, master),
            failed: false,
        });
        let start = rows.len();
        let mgr: IAudioSessionManager2 = dev.Activate(CLSCTX_ALL, None)?;
        let list = mgr.GetSessionEnumerator()?;
        for i in 0..list.GetCount()? {
            if let Ok(session) = list.GetSession(i) {
                let _ = add_session(rows, start, session, apps);
            }
        }
        Ok(())
    }
}

fn sessions(apps: &mut Apps) -> Result<Vec<Row>> {
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let dev = devices.GetDefaultAudioEndpoint(eRender, eMultimedia)?;
        let mut rows = Vec::new();
        // A driver may expose master volume but no session manager.
        if let Err(e) = add_device(&mut rows, &dev, apps) {
            if rows.is_empty() {
                return Err(e);
            }
        }
        Ok(rows)
    }
}

const TOP: f32 = 199.;
const ROW: f32 = 47.;
const VISIBLE: usize = 6;
const TRACK: f32 = 58.;
const END: f32 = 322.;

pub struct Mixer {
    rows: Vec<Row>,
    apps: Apps,
    offset: usize,
    last: Option<Instant>,
    drag: Option<usize>,
    com: bool,
    error: bool,
}
impl Default for Mixer {
    fn default() -> Self {
        let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
        Self {
            rows: vec![],
            apps: Apps::default(),
            offset: 0,
            last: None,
            drag: None,
            com,
            error: false,
        }
    }
}
impl Drop for Mixer {
    fn drop(&mut self) {
        self.rows.clear();
        if self.com {
            unsafe {
                CoUninitialize();
            }
        }
    }
}
impl Mixer {
    pub fn clear(&mut self) {
        self.rows.clear();
        self.last = None;
        self.drag = None;
        self.offset = 0;
    }
    pub fn refresh(&mut self) {
        if self.drag.is_some()
            || self
                .last
                .is_some_and(|t| t.elapsed() < Duration::from_secs(2))
        {
            return;
        }
        self.last = Some(Instant::now());
        let result = sessions(&mut self.apps);
        self.error = result.is_err();
        self.rows = result.unwrap_or_default();
        self.apps.update();
        self.scroll(0);
    }
    pub fn scroll(&mut self, d: i32) {
        if self.drag.is_some() {
            return;
        }
        self.offset = self
            .offset
            .saturating_add_signed(-d as isize)
            .min(self.rows.len().saturating_sub(VISIBLE));
    }

    // Keep the current endpoint pinned above its apps, including during hit testing.
    fn index(&self, slot: usize) -> Option<usize> {
        let index = self.offset + slot;
        if index >= self.rows.len() || slot >= VISIBLE {
            None
        } else if slot == 0 {
            Some(0)
        } else {
            Some(index)
        }
    }
    pub fn click(&mut self, x: f32, y: f32) -> bool {
        if !(TOP..TOP + ROW * VISIBLE as f32).contains(&y) {
            return false;
        }
        let slot = ((y - TOP) / ROW) as usize;
        let Some(idx) = self.index(slot) else {
            return false;
        };
        if (16.0..51.).contains(&x) || (333.0..368.).contains(&x) {
            self.rows[idx].adjust(None);
        } else if (TRACK - 7.0..END + 8.).contains(&x) && y - TOP - slot as f32 * ROW >= 22. {
            self.drag = Some(idx);
            return true;
        }
        false
    }
    pub fn drag(&mut self, x: f32) {
        if let Some(row) = self.drag.and_then(|i| self.rows.get_mut(i)) {
            row.adjust(Some(((x - TRACK) / (END - TRACK)).clamp(0., 1.)));
        }
    }
    pub fn release(&mut self) {
        self.drag = None;
    }
    pub fn paint(&self, c: &mut Canvas, hover: &[f32; VISIBLE]) {
        if self.rows.is_empty() {
            let message = if self.error {
                "Устройство вывода по умолчанию недоступно"
            } else {
                "Нет активных устройств вывода"
            };
            c.center(1, 15., message, 16., 340., 408., SOFT);
            return;
        }
        for slot in 0..VISIBLE {
            let Some(idx) = self.index(slot) else { break };
            let row = &self.rows[idx];
            let y = TOP + ROW * (slot as f32 + 0.5);
            c.glow(13., y - 21.5, 404., 43., 0.42 * hover[slot]);
            match &row.control {
                Control::Master(name, _) => {
                    c.icon("\u{e7f5}", 34., y, 22., WHITE);
                    c.text(1, 16., name, TRACK, y - 9., END - TRACK + 6., WHITE);
                }
                Control::App(app, _) => {
                    let info = app.shell.get();
                    if let Some(image) = info.and_then(|s| s.icon.as_ref()) {
                        c.image(image, 22., y - 12., 24.);
                    } else {
                        let glyph = if app.system { "\u{e770}" } else { "\u{ecaa}" };
                        c.icon(glyph, 34., y, 20., SOFT);
                    }
                    let name = if app.label.eq_ignore_ascii_case("steam") {
                        "Steam"
                    } else {
                        info.and_then(|s| s.name.as_deref()).unwrap_or(&app.label)
                    };
                    c.text(1, 14., name, TRACK, y - 9., END - TRACK + 6., SOFT);
                }
            }
            let len = (END - TRACK) * row.value;
            let ink = if row.muted { SUB } else { WHITE };
            c.pill(TRACK, y + 9., END - TRACK, 4., HOT);
            c.pill(TRACK, y + 9., len, 4., ink);
            let r = if self.drag == Some(idx) { 7. } else { 5.5 };
            c.pill(TRACK + len - r, y + 11. - r, r * 2., r * 2., ink);
            let speaker = if row.muted { "\u{e74f}" } else { "\u{e767}" };
            c.icon(speaker, 350., y, 17., WHITE);
            let value = if row.failed {
                "Сбой".into()
            } else {
                format!("{:.0}%", row.value * 100.)
            };
            let size = if row.master() { 16. } else { 14. };
            c.text(
                1,
                size,
                &value,
                414. - c.width(1, size, &value),
                y,
                48.,
                ink,
            );
        }
        if self.rows.len() > VISIBLE {
            let step = ROW * VISIBLE as f32 / self.rows.len() as f32;
            c.pill(
                421.,
                TOP + step * self.offset as f32,
                3.,
                VISIBLE as f32 * step,
                SUB,
            );
        }
    }
}

pub fn month() -> NaiveDate {
    Local::now().date_naive().with_day(1).unwrap()
}
pub fn flip(date: &mut NaiveDate, x: f32) {
    *date = if x < 76. {
        date.checked_sub_months(Months::new(1)).unwrap_or(*date)
    } else if x >= 364. {
        date.checked_add_months(Months::new(1)).unwrap_or(*date)
    } else {
        month()
    };
}

mod calendar;
pub use calendar::Calendar;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grouped_volume_ignores_muted_streams_until_all_are_muted() {
        let audible = (0.32, false);
        let muted = (0.94, true);
        assert_eq!(combined(audible, muted), audible);
        assert_eq!(combined(muted, audible), audible);
        assert_eq!(combined((0.42, true), muted), muted);
        assert_eq!(combined(audible, (0.65, false)), (0.65, false));
    }

    #[test]
    fn calendar_arrows_cross_year_boundary() {
        let mut date = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        flip(&mut date, 394.);
        assert_eq!(date, NaiveDate::from_ymd_opt(2027, 1, 1).unwrap());
        flip(&mut date, 46.);
        assert_eq!(date, NaiveDate::from_ymd_opt(2026, 12, 1).unwrap());
    }
}
