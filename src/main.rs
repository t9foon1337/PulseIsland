#![windows_subsystem = "windows"]
mod captions;
mod devices;
mod discord;
mod glass;
mod install;
mod journal;
mod lyrics;
mod media;
mod paint;
mod player;
mod system;
mod tray;
mod ui;

use std::{
    mem::{size_of, zeroed},
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
use tiny_skia::Pixmap;
use ui::Island;
use windows_sys::{
    core::w,
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{
            LibraryLoader::GetModuleHandleW,
            SystemServices::{
                APPCOMMAND_MEDIA_NEXTTRACK, APPCOMMAND_MEDIA_PAUSE, APPCOMMAND_MEDIA_PLAY,
                APPCOMMAND_MEDIA_PLAY_PAUSE, APPCOMMAND_MEDIA_PREVIOUSTRACK, APPCOMMAND_MEDIA_STOP,
            },
            Threading::{
                CreateWaitableTimerExW, SetWaitableTimer, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            },
        },
        UI::{HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
};

const WAKE: u32 = WM_APP + 1;
const MEDIA_KEY: u32 = WM_APP + 3;
const SCREEN_CHANGED: u32 = WM_APP + 4;
const FALLBACK_KEYS: [u16; 4] = [
    VK_MEDIA_PLAY_PAUSE,
    VK_MEDIA_NEXT_TRACK,
    VK_MEDIA_PREV_TRACK,
    VK_MEDIA_STOP,
];
const CLASS: *const u16 = w!("PulseIsland.Window.1");
const BASE: u32 = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
#[derive(Copy, Clone, PartialEq, Debug)]
enum Mode {
    Desktop,
    Pass,
}
impl Mode {
    fn next(self) -> Self {
        match self {
            Self::Desktop => Self::Pass,
            Self::Pass => Self::Desktop,
        }
    }
    fn style(self) -> u32 {
        BASE | if self == Self::Pass {
            WS_EX_TRANSPARENT
        } else {
            0
        }
    }
    fn allows_approach(self, in_game: bool, manual: Option<Self>, pointer: bool) -> bool {
        // Automatic pass can show the compact pill without enabling hit testing.
        if in_game {
            pointer && (self == Self::Desktop || manual.is_none())
        } else {
            self == Self::Desktop
        }
    }
}

// Measure proximity from the resting pill, never its animated edge. Otherwise
// moving the window under a stationary pointer can toggle hover every frame.
fn near_pill(cursor: POINT, sw: i32, dpi: f32, width: u32, height: u32) -> bool {
    (0..sw).contains(&cursor.x)
        && cursor.y >= 0
        && (cursor.x - sw / 2).abs() as f32 <= width as f32 * 0.5 + 16. * dpi
        && cursor.y as f32 <= height as f32 + 20. * dpi
}

struct Dock {
    hold: Instant,
    tucked: f32,
}

impl Dock {
    fn advance(&mut self, now: Instant, dt: f32, show: bool) -> bool {
        if show {
            self.hold = self.hold.max(now + Duration::from_millis(420));
        }
        // The idle frame can be much longer than an animation frame.
        let dt = dt.min(0.022);
        self.tucked = if now < self.hold {
            (self.tucked - dt / 0.16).max(0.)
        } else {
            (self.tucked + dt / 0.24).min(1.)
        };
        self.tucked > 0. && self.tucked < 1.
    }

    fn placement(&self, height: u32, dpi: f32) -> (i32, u32) {
        let t = self.tucked;
        let y = (12. * dpi - (height as f32 + 9. * dpi) * t * t * (3. - 2. * t)).round() as i32;
        // Crop the source instead of moving a HWND onto a monitor above us.
        (y.max(0), (-y).max(0) as u32)
    }
}

#[derive(Default)]
struct EdgeTap {
    first: Option<Instant>,
    away: bool,
}
impl EdgeTap {
    fn update(&mut self, now: Instant, x: f32, y: f32, allowed: bool) -> bool {
        if !allowed || x.abs() > 125. || !(0.0..=96.).contains(&y) {
            *self = Self::default();
            return false;
        }
        if self
            .first
            .is_some_and(|t| now.duration_since(t) > Duration::from_millis(750))
        {
            *self = Self::default();
        }
        if y >= 18. && self.first.is_some() {
            self.away = true;
        }
        if y <= 2. {
            if self.away {
                *self = Self::default();
                return true;
            }
            self.first.get_or_insert(now);
        }
        false
    }
}
unsafe fn visible_pointer() -> bool {
    let mut info: CURSORINFO = zeroed();
    info.cbSize = size_of::<CURSORINFO>() as u32;
    GetCursorInfo(&mut info) != 0 && info.flags == CURSOR_SHOWING
}
fn media_key(lp: isize) -> Option<u16> {
    match (lp as u32 >> 16) & !FAPPCOMMAND_MASK {
        APPCOMMAND_MEDIA_PLAY_PAUSE => Some(VK_MEDIA_PLAY_PAUSE),
        APPCOMMAND_MEDIA_PLAY => Some(VK_PLAY),
        APPCOMMAND_MEDIA_PAUSE => Some(VK_PAUSE),
        APPCOMMAND_MEDIA_STOP => Some(VK_MEDIA_STOP),
        APPCOMMAND_MEDIA_NEXTTRACK => Some(VK_MEDIA_NEXT_TRACK),
        APPCOMMAND_MEDIA_PREVIOUSTRACK => Some(VK_MEDIA_PREV_TRACK),
        _ => None,
    }
}
unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if tray::forward(hwnd, msg, wp, lp) {
        return 0;
    }
    if msg == WM_APPCOMMAND {
        if let Some(key) = media_key(lp) {
            PostMessageW(hwnd, MEDIA_KEY, key as usize, 0);
            return 1;
        }
    }
    if matches!(msg, WM_DPICHANGED | WM_DISPLAYCHANGE) {
        PostMessageW(hwnd, SCREEN_CHANGED, 0, 0);
    }
    match msg {
        WM_MOUSEACTIVATE if GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_NOACTIVATE != 0 => {
            MA_NOACTIVATE as isize
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        WM_ERASEBKGND => 1,
        WM_SETCURSOR => {
            SetCursor(LoadCursorW(null_mut(), IDC_HAND));
            1
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

// WS_EX_LAYERED keeps the interactive pixels; the compositor blurs the actual
// windows behind them. ACCENT_RESPECT_WINDOW_REGION clips blur to the pill.
unsafe fn blur_behind(hwnd: HWND) {
    #[repr(C)]
    struct Attribute {
        key: u32,
        data: *const u32,
        size: usize,
    }
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    let Some(proc) = GetProcAddress(
        GetModuleHandleW(w!("user32.dll")),
        c"SetWindowCompositionAttribute".as_ptr().cast(),
    ) else {
        return;
    };
    let apply: unsafe extern "system" fn(HWND, *const Attribute) -> i32 = std::mem::transmute(proc);
    let accent = [3u32, 0x10, 0, 0];
    let attr = Attribute {
        key: 19,
        data: accent.as_ptr(),
        size: std::mem::size_of_val(&accent),
    };
    apply(hwnd, &attr);
}

// Sample unpainted margins in the header and content separately. Screen DC
// readback can wait on the compositor, so never do it on the animation thread.
fn contrast(mut levels: [u32; 3], previous: bool) -> bool {
    levels.sort_unstable();
    levels[1] > if previous { 112 } else { 139 }
}
unsafe fn bright_backdrop(pos: POINT, w: u32, h: u32, s: f32, previous: [bool; 2]) -> [bool; 2] {
    let dc = GetDC(null_mut());
    if dc.is_null() {
        return previous;
    }
    let (width, height) = (w as f32 / s, h as f32 / s);
    let sample = |points: [(f32, f32); 3], last| {
        let mut levels = [0; 3];
        for (level, (x, y)) in levels.iter_mut().zip(points) {
            let p = GetPixel(
                dc,
                pos.x + (x * s).round() as i32,
                pos.y + (y * s).round() as i32,
            );
            if p == u32::MAX {
                return last;
            }
            *level = ((p & 255) * 3 + ((p >> 8) & 255) * 6 + ((p >> 16) & 255)) / 10;
        }
        contrast(levels, last)
    };
    let top = sample(
        if height < 160. {
            [
                (width * 0.25, 6.),
                (width * 0.50, height - 7.),
                (width * 0.75, 6.),
            ]
        } else {
            [(95., 64.), (width - 8., 110.), (width * 0.5, 144.)]
        },
        previous[0],
    );
    let body = if height > 260. {
        sample(
            [
                (8., 215.),
                (width - 8., (height + 194.) / 2.),
                (9., height - 38.),
            ],
            previous[1],
        )
    } else {
        top
    };
    ReleaseDC(null_mut(), dc);
    [top, body]
}

unsafe fn clip_glass(hwnd: HWND, w: u32, h: u32, scale: f32, crop: u32) {
    let diameter = ((60. * scale).round() as i32).min(h as i32);
    let region = CreateRoundRectRgn(
        0,
        -(crop as i32),
        w as i32 + 1,
        (h - crop) as i32 + 1,
        diameter,
        diameter,
    );
    if !region.is_null() && SetWindowRgn(hwnd, region, 0) == 0 {
        DeleteObject(region);
    }
}

// A single reusable top-down BGRA surface. UpdateLayeredWindow also makes the
// fully transparent corners non-interactive without a global mouse hook.
struct Surface {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    stride: usize,
    height: usize,
}
impl Surface {
    unsafe fn new(width: i32, height: i32) -> Self {
        let dc = CreateCompatibleDC(null_mut());
        let mut info: BITMAPINFO = zeroed();
        info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = width;
        info.bmiHeader.biHeight = -height;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        let mut bits = null_mut();
        let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        assert!(!bits.is_null());
        let old = SelectObject(dc, bitmap);
        Self {
            dc,
            bitmap,
            old,
            bits: bits.cast(),
            stride: width as usize * 4,
            height: height as usize,
        }
    }
    unsafe fn present(&mut self, hwnd: HWND, pos: POINT, image: &Pixmap, crop: u32) {
        let len = image.width() as usize * 4;
        assert!(len <= self.stride && image.height() as usize <= self.height);
        let visible = &image.data()[crop as usize * len..];
        for (y, row) in visible.chunks_exact(len).enumerate() {
            let dest = std::slice::from_raw_parts_mut(self.bits.add(y * self.stride), len);
            for (p, q) in row.chunks_exact(4).zip(dest.chunks_exact_mut(4)) {
                q.copy_from_slice(&[p[2], p[1], p[0], p[3]]);
            }
        }
        let size = SIZE {
            cx: image.width() as i32,
            cy: (image.height() - crop) as i32,
        };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        UpdateLayeredWindow(
            hwnd,
            null_mut(),
            &pos,
            &size,
            self.dc,
            &POINT { x: 0, y: 0 },
            0,
            &blend,
            ULW_ALPHA,
        );
    }
}
impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}
// Ignore transient foreground owners (Alt+Tab, task view, menus, our own
// editor). They are neither games nor a reason to raise over system UI.
unsafe fn foreground(hwnd: HWND, sw: i32, sh: i32) -> Option<(HWND, bool)> {
    let fg = GetForegroundWindow();
    if fg.is_null() || fg == hwnd || IsIconic(fg) != 0 {
        return None;
    }
    let mut name = [0u16; 64];
    let n = GetClassNameW(fg, name.as_mut_ptr(), name.len() as i32) as usize;
    let is = |classes: &[&str]| {
        classes
            .iter()
            .any(|s| name[..n].iter().copied().eq(s.encode_utf16()))
    };
    // Explorer's desktop can be a full-screen WorkerW sibling of Progman.
    if fg == GetShellWindow()
        || fg == GetDesktopWindow()
        || is(&[
            "WorkerW",
            "Progman",
            "SHELLDLL_DefView",
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
        ])
    {
        return Some((fg, false));
    }
    if n == 0
        || IsWindowVisible(fg) == 0
        || is(&[
            "TaskSwitcherWnd",
            "MultitaskingViewFrame",
            "XamlExplorerHostIslandWindow",
            "Windows.UI.Core.CoreWindow",
            "NotifyIconOverflowWindow",
            "#32768",
        ])
    {
        return None;
    }
    let mut r: RECT = zeroed();
    let mut pt = POINT { x: 0, y: 0 };
    if GetClientRect(fg, &mut r) == 0 || ClientToScreen(fg, &mut pt) == 0 {
        return None;
    }
    let full = pt.x <= 0 && pt.y <= 0 && pt.x + r.right >= sw && pt.y + r.bottom >= sh;
    Some((fg, full))
}

unsafe fn foreground_above(mut hwnd: HWND, fg: HWND) -> bool {
    // Both windows can be topmost. Ignore unrelated overlays and bound the
    // walk in case windows move or disappear while we traverse the Z-order.
    for _ in 0..256 {
        hwnd = GetWindow(hwnd, GW_HWNDPREV);
        if hwnd.is_null() {
            break;
        }
        if hwnd == fg {
            return true;
        }
    }
    false
}

fn scale(dpi: f32, screen: (i32, i32), compact: u32, expanded: u32, open: f32) -> f32 {
    let small = dpi * compact as f32 / 100.;
    let large = (dpi * expanded as f32 / 100.)
        .min(screen.0 as f32 / 450.)
        .min((screen.1 as f32 - 12. * dpi) / 510.);
    small + (large - small) * open
}

unsafe fn input_style(hwnd: HWND, mode: Mode, editing: bool) {
    // Z-order is managed by SetWindowPos, not by writing WS_EX_TOPMOST.
    let old = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
    let mut style = (mode.style() & !WS_EX_TOPMOST) | (old & WS_EX_TOPMOST);
    if editing {
        style &= !WS_EX_NOACTIVATE;
    }
    if old != style {
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style as isize);
        SetWindowPos(
            hwnd,
            null_mut(),
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED,
        );
    }
}

fn main() {
    install::wait_for_previous();
    unsafe { run() }
}
unsafe fn run() {
    SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    let existing = FindWindowW(CLASS, null());
    if !existing.is_null() {
        PostMessageW(existing, WAKE, 0, 0);
        return;
    }
    let module = GetModuleHandleW(null());
    let class = WNDCLASSW {
        lpfnWndProc: Some(procedure),
        hInstance: module,
        lpszClassName: CLASS,
        ..zeroed()
    };
    if RegisterClassW(&class) == 0 {
        return;
    }
    let hwnd = CreateWindowExW(
        BASE,
        CLASS,
        w!("Pulse Island"),
        WS_POPUP,
        0,
        0,
        1,
        1,
        null_mut(),
        null_mut(),
        module,
        null(),
    );
    if hwnd.is_null() {
        return;
    }
    let keys = MOD_CONTROL | MOD_ALT | MOD_NOREPEAT;
    let hotkey = RegisterHotKey(hwnd, 1, keys, 'I' as u32) != 0;
    let pause = RegisterHotKey(hwnd, 2, keys, 'P' as u32) != 0;
    let mut sw = GetSystemMetrics(SM_CXSCREEN);
    let mut sh = GetSystemMetrics(SM_CYSCREEN);
    let mut dpi = GetDpiForWindow(hwnd) as f32 / 96.;
    let mut tray = tray::Tray::new(hwnd);
    let mut s = scale(dpi, (sw, sh), tray.compact, tray.expanded, 0.);
    let mut canvas = Surface::new((250. * s).ceil() as i32, (40. * s).ceil() as i32);
    let mut app = Island::new(hotkey, pause);
    app.appearance(tray.effect);
    let mut media = media::Media::new(hwnd);
    let mut fallback = false;
    let timer = CreateWaitableTimerExW(
        null(),
        null(),
        CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
        TIMER_ALL_ACCESS,
    );
    let mut light = [false; 2];
    let (probe, requests) = std::sync::mpsc::sync_channel(1);
    let (results, samples) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while let Ok((pos, w, h, s, old)) = requests.recv() {
            if results.send(bright_backdrop(pos, w, h, s, old)).is_err() {
                break;
            }
        }
    });
    let mut sample_at = Instant::now();
    let mut img = Pixmap::new(1, 1).unwrap();
    let mut last = Instant::now();
    let mut check = last;
    let mut last_fg = null_mut();
    let mut dock = Dock {
        hold: last + Duration::from_millis(1200),
        tucked: 0.,
    };
    let mut crop = 0;
    let mut manual = None;
    let mut in_game = false;
    let mut hidden = false;
    let mut gesture = EdgeTap::default();
    let mut temporary = None;
    let mut mode = Mode::Desktop;
    let mut pos = POINT { x: sw / 2, y: 0 };
    let mut redraw = true;
    let mut drag = false;
    let mut previous_focus: Option<HWND> = None;
    let mut next = last;
    'window: loop {
        let mut requested = None;
        let mut raise = false;
        let mut msg: MSG = zeroed();
        while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
            if msg.message == WM_QUIT {
                break 'window;
            }
            if previous_focus.is_some()
                && app
                    .note_editor()
                    .is_some_and(|editor| editor.input(hwnd, Some(&msg)))
            {
                redraw = true;
                continue;
            }
            if msg.hwnd != hwnd {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
                continue;
            }
            if let Some(command) =
                tray.handle(msg.message, msg.wParam, msg.lParam, mode == Mode::Pass)
            {
                use tray::Command::*;
                match command {
                    Quit => break 'window,
                    Changed => {
                        let now = Instant::now();
                        dock.hold = now + Duration::from_millis(750);
                        sample_at = now;
                    }
                    Interactive | Reveal | Settings => {
                        requested = Some(Mode::Desktop);
                        if matches!(command, Settings) {
                            app.show_settings();
                        } else {
                            app.reveal();
                        }
                    }
                }
                redraw = true;
                continue;
            }
            let x = (msg.lParam as i16) as f32 / s;
            let y = ((msg.lParam >> 16) as i16) as f32 / s;
            match msg.message {
                WM_CLOSE => break 'window,
                MEDIA_KEY => {
                    app.transport(msg.wParam as u16);
                    redraw = true;
                }
                WM_HOTKEY if fallback && (10..14).contains(&msg.wParam) => {
                    app.transport(FALLBACK_KEYS[msg.wParam - 10]);
                    redraw = true;
                }
                WM_HOTKEY if msg.wParam == 1 => {
                    requested = Some(mode.next());
                    if mode == Mode::Pass {
                        app.reveal();
                    }
                }
                WM_HOTKEY if msg.wParam == 2 => app.pause(),
                WAKE => {
                    requested = Some(Mode::Desktop);
                    app.reveal();
                }
                WM_LBUTTONDOWN => {
                    drag = app.click(x, y);
                    let effect = app.effect();
                    if effect != tray.effect {
                        app.effect_saved(tray.set_effect(effect).is_ok());
                    }
                    if drag {
                        SetCapture(hwnd);
                    }
                    redraw = true;
                }
                WM_LBUTTONUP => {
                    if drag {
                        app.release();
                        drag = false;
                        ReleaseCapture();
                    }
                    redraw = true;
                }
                WM_MOUSEMOVE if drag => {
                    app.drag(x, y);
                    next = next.min(last + Duration::from_millis(8));
                }
                WM_MOUSEMOVE => next = next.min(last + Duration::from_millis(10)),
                WM_RBUTTONUP => {
                    app.settings();
                    redraw = true;
                }
                WM_MOUSEWHEEL => {
                    app.scroll(((msg.wParam >> 16) as i16).signum() as i32);
                    redraw = true;
                }
                SCREEN_CHANGED | WM_DISPLAYCHANGE | WM_DPICHANGED => {
                    sw = GetSystemMetrics(SM_CXSCREEN);
                    sh = GetSystemMetrics(SM_CYSCREEN);
                    dpi = GetDpiForWindow(hwnd) as f32 / 96.;
                    sample_at = Instant::now();
                    redraw = true;
                }
                _ => {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
        if app.quit {
            break;
        }
        let now = Instant::now();
        // WM_CAPTURECHANGED is sent synchronously, not queued by PeekMessage.
        if drag && GetCapture() != hwnd {
            app.release();
            drag = false;
            redraw = true;
        }
        let mut restore = false;
        if now >= check || requested.is_some() {
            if let Some((fg, full)) = foreground(hwnd, sw, sh) {
                raise = fg != last_fg
                    || full != in_game
                    || (full && !hidden && now >= check && foreground_above(hwnd, fg));
                last_fg = fg;
                if full != in_game {
                    manual = None;
                    temporary = None;
                    gesture = EdgeTap::default();
                    in_game = full;
                }
            } else {
                last_fg = null_mut();
            }
            // Win+D can hide, minimize, or demote a layered popup independently.
            let iconic = !hidden && IsIconic(hwnd) != 0;
            if iconic {
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
            restore = iconic || (IsWindowVisible(hwnd) == 0) != hidden;
            // While parked we skip normal presents. Explorer can also restore
            // a stale normal rectangle without changing either visibility flag.
            if !hidden && dock.tucked == 1. && !restore {
                let mut rect: RECT = zeroed();
                restore = GetWindowRect(hwnd, &mut rect) != 0
                    && (rect.left != pos.x
                        || rect.top != pos.y
                        || rect.right - rect.left != img.width() as i32
                        || rect.bottom - rect.top != (img.height() - crop) as i32);
            }
            raise |= (!last_fg.is_null() || GetForegroundWindow() == hwnd)
                && GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST == 0;
            check = now + Duration::from_millis(120);
        }
        // A user command in this batch takes precedence over a foreground switch.
        if let Some(action) = app.mode.take().or(requested) {
            manual = Some(action);
            temporary = None;
            raise |= action == Mode::Desktop;
        }
        let mut cursor: POINT = zeroed();
        if GetCursorPos(&mut cursor) == 0 {
            cursor = POINT { x: -1, y: -1 };
        }
        let default = manual.unwrap_or(if in_game { Mode::Pass } else { Mode::Desktop });
        let pointer = (in_game || default == Mode::Pass) && visible_pointer();
        let interactive = default == Mode::Pass && pointer;
        let edge = gesture.update(
            now,
            (cursor.x - sw / 2) as f32 / s,
            cursor.y as f32 / s,
            interactive && temporary.is_none(),
        );
        if edge {
            raise = true;
            temporary = Some(now + Duration::from_millis(1450));
            app.reveal();
        }
        if let Some(until) = temporary {
            let (w, h) = app.size();
            let inside = (cursor.x - sw / 2).abs() as f32 <= w * s / 2.
                && cursor.y >= 0
                && cursor.y as f32 <= h * s + 12. * dpi;
            if drag || previous_focus.is_some() {
                temporary = Some(now + Duration::from_millis(550));
            } else if !interactive {
                temporary = None;
            } else if inside {
                if cursor.y as f32 <= 12. * dpi {
                    app.reveal();
                }
                temporary = Some(now + Duration::from_millis(550));
            } else if now > until {
                temporary = None;
            }
        }
        let desired = if temporary.is_some() {
            Mode::Desktop
        } else {
            default
        };
        if desired != mode {
            mode = desired;
            if drag {
                drag = false;
                app.release();
                ReleaseCapture();
            }
            if mode != Mode::Desktop {
                app.collapse();
            }
            redraw = true;
        }
        // A locked game cursor should leave no handle, even with auto-hide off.
        let hide = in_game && mode == Mode::Pass && !pointer;
        if hide != hidden {
            hidden = hide;
            restore = true;
            if hidden {
                dock.hold = now;
                dock.tucked = 1.;
            }
        }
        if now >= next || redraw || restore || raise {
            let dt = now.duration_since(last).as_secs_f32().min(0.06);
            last = now;
            let mouse = if mode == Mode::Desktop
                && dock.tucked == 0.
                && (drag || WindowFromPoint(cursor) == hwnd)
            {
                ((cursor.x - pos.x) as f32 / s, (cursor.y - pos.y) as f32 / s)
            } else {
                (-999., -999.)
            };
            let delay = app.tick(dt, mouse, mode);
            if app.quit {
                break 'window;
            }
            // Only a deliberate day click may take keyboard focus. A background
            // save must not reactivate our old window after the user Alt-Tabs.
            if let Some(editor) = app.note_editor() {
                if previous_focus.is_none() {
                    previous_focus = Some(GetForegroundWindow());
                    input_style(hwnd, mode, true);
                    SetForegroundWindow(hwnd);
                }
                editor.input(hwnd, None);
            } else if let Some(previous) = previous_focus.take() {
                app.blur_note();
                input_style(hwnd, mode, false);
                if GetForegroundWindow() == hwnd
                    && previous != hwnd
                    && IsWindow(previous) != 0
                    && IsWindowVisible(previous) != 0
                    && IsIconic(previous) == 0
                {
                    SetForegroundWindow(previous);
                }
            }
            let (song, playing) = app.playback();
            if let Some(controls) = media.as_mut() {
                controls.sync(song, playing);
            } else if fallback != song.is_some() {
                // Older Windows without SMTC: claim only transport keys, only
                // while this player has a song. Leave system volume alone.
                fallback = song.is_some();
                for (i, key) in FALLBACK_KEYS.iter().enumerate() {
                    if fallback {
                        RegisterHotKey(hwnd, 10 + i as i32, MOD_NOREPEAT, *key as u32);
                    } else {
                        UnregisterHotKey(hwnd, 10 + i as i32);
                    }
                }
            }
            s = scale(dpi, (sw, sh), tray.compact, tray.expanded, app.openness());
            let (w, h) = app.size();
            let (w, h) = ((w * s).round() as u32, (h * s).round() as u32);
            let resized = img.width() != w || img.height() != h;
            if resized {
                if w as usize * 4 > canvas.stride || h as usize > canvas.height {
                    let max_scale = scale(dpi, (sw, sh), tray.compact, tray.expanded, 1.).max(s);
                    canvas = Surface::new(
                        (464. * max_scale).ceil() as i32,
                        (524. * max_scale).ceil() as i32,
                    );
                }
                img = Pixmap::new(w, h).unwrap();
            }
            let near = mode.allows_approach(in_game, manual, pointer)
                && near_pill(cursor, sw, dpi, w, h)
                && [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON]
                    .iter()
                    .all(|&key| GetAsyncKeyState(key as i32) >= 0);
            let show = !tray.auto_hide
                || near
                || !app.can_tuck()
                || drag
                || previous_focus.is_some()
                || temporary.is_some();
            let parked = dock.tucked == 1.;
            let moving = !hidden && dock.advance(now, dt, show);
            let (top, clipped) = dock.placement(h, dpi);
            pos = POINT {
                x: (sw - w as i32) / 2,
                y: top,
            };
            // Both the handle and the travelling pill are click-through. Only
            // the fully settled pill can start a hover, click, or wheel action.
            let input = if dock.tucked > 0. { Mode::Pass } else { mode };
            input_style(hwnd, input, previous_focus.is_some());
            if let Ok(value) = samples.try_recv() {
                light = value;
            }
            if now >= sample_at && dock.tucked < 1. {
                let rest = POINT {
                    x: pos.x,
                    y: (12. * dpi).round() as i32,
                };
                let _ = probe.try_send((rest, w, h, s, light));
                sample_at = now + Duration::from_millis(200);
            }
            if !hidden && (!parked || dock.tucked < 1. || resized || redraw || restore || raise) {
                app.paint(&mut img, s, mode, light);
                canvas.present(hwnd, pos, &img, clipped);
                if resized || crop != clipped || restore {
                    clip_glass(hwnd, w, h, s, clipped);
                    crop = clipped;
                }
            }
            if restore || raise {
                // A cursor visibility change alone must not raise us over menus.
                let display = if hidden {
                    SWP_HIDEWINDOW
                } else {
                    SWP_SHOWWINDOW
                };
                let order = if !raise && (last_fg.is_null() || in_game) {
                    SWP_NOZORDER
                } else {
                    0
                };
                SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOOWNERZORDER | display | order,
                );
                if restore && !hidden {
                    blur_behind(hwnd);
                }
            }
            next = now + Duration::from_millis(if moving { delay.min(10) } else { delay });
            redraw = false;
        }
        let mut wait = next.min(check).saturating_duration_since(Instant::now());
        if mode == Mode::Pass {
            wait = wait.min(Duration::from_millis(14));
        }
        if wait.is_zero() {
            continue;
        }
        let due = -((wait.as_nanos() / 100).max(1) as i64);
        let timed = !timer.is_null() && SetWaitableTimer(timer, &due, 0, None, null(), 0) != 0;
        MsgWaitForMultipleObjectsEx(
            timed as u32,
            &timer,
            if timed {
                u32::MAX
            } else {
                wait.as_millis() as u32 + 1
            },
            QS_ALLINPUT,
            MWMO_INPUTAVAILABLE,
        );
    }
    app.blur_note();
    drop(media);
    drop(tray);
    if fallback {
        for i in 10..14 {
            UnregisterHotKey(hwnd, i);
        }
    }
    if !timer.is_null() {
        CloseHandle(timer);
    }
    if hotkey {
        UnregisterHotKey(hwnd, 1);
    }
    if pause {
        UnregisterHotKey(hwnd, 2);
    }
    if IsWindow(hwnd) != 0 {
        DestroyWindow(hwnd);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn headset_device_bits_are_not_part_of_the_command() {
        for (code, vk) in [
            (APPCOMMAND_MEDIA_NEXTTRACK, VK_MEDIA_NEXT_TRACK),
            (APPCOMMAND_MEDIA_PREVIOUSTRACK, VK_MEDIA_PREV_TRACK),
            (APPCOMMAND_MEDIA_STOP, VK_MEDIA_STOP),
            (APPCOMMAND_MEDIA_PLAY_PAUSE, VK_MEDIA_PLAY_PAUSE),
            (APPCOMMAND_MEDIA_PLAY, VK_PLAY),
            (APPCOMMAND_MEDIA_PAUSE, VK_PAUSE),
        ] {
            assert_eq!(media_key(((code | 0x1000) << 16) as isize), Some(vk));
        }
        assert_eq!(media_key(10 << 16), None);
    }
    #[test]
    fn separate_scales_fit_screen_at_high_dpi() {
        assert_eq!(scale(1., (1680, 1050), 80, 125, 0.), 0.8);
        assert_eq!(scale(1., (1680, 1050), 80, 125, 1.), 1.25);
        assert!(scale(1.5, (1366, 768), 100, 150, 1.) * 490. + 18. < 768.);
    }
    #[test]
    fn dock_clips_at_primary_edge_and_waits_for_the_pointer() {
        let start = Instant::now();
        let mut dock = Dock {
            hold: start,
            tucked: 1.,
        };
        assert_eq!(dock.placement(100, 2.), (0, 94));
        assert!(!near_pill(POINT { x: 800, y: -1 }, 1600, 2., 500, 100));
        assert!(!near_pill(POINT { x: 50, y: 0 }, 1600, 2., 500, 100));
        assert!(near_pill(POINT { x: 800, y: 1 }, 1600, 2., 500, 100));
        assert!(dock.advance(start, 0.02, true));
        for step in 1..=15 {
            dock.advance(start + Duration::from_millis(step * 20), 0.02, false);
        }
        assert_eq!(dock.placement(100, 2.), (24, 0));
        assert!(dock.advance(start + Duration::from_millis(500), 0.02, false));
        for step in 1..=15 {
            dock.advance(start + Duration::from_millis(500 + step * 20), 0.02, false);
        }
        assert_eq!(dock.placement(100, 2.), (0, 94));
    }
    #[test]
    fn outlier_and_midtones_dont_flip_the_ink() {
        assert!(!contrast([12, 240, 22], true));
        assert!(contrast([240, 15, 205], false));
        for previous in [false, true] {
            assert_eq!(contrast([112, 125, 168], previous), previous);
        }
    }
    #[test]
    fn click_through_is_reversible() {
        let pass = Mode::Desktop.next();
        assert_ne!(pass.style() & WS_EX_TRANSPARENT, 0);
        assert_eq!(pass.next(), Mode::Desktop);
        assert_eq!(pass.next().style() & WS_EX_TRANSPARENT, 0);
    }
    #[test]
    fn fullscreen_approach_peeks_only_in_automatic_pass_with_visible_cursor() {
        let mode = Mode::Pass;
        assert!(mode.allows_approach(true, None, true));
        assert_ne!(mode.style() & WS_EX_TRANSPARENT, 0);
        assert!(!mode.allows_approach(true, None, false));
        assert!(!mode.allows_approach(true, Some(mode), true));
        assert!(Mode::Desktop.allows_approach(false, None, false));
    }
    #[test]
    fn requires_two_distinct_top_edge_visits_with_visible_cursor() {
        let start = Instant::now();
        let mut edge = EdgeTap::default();
        let mut at =
            |ms, x, y, allowed| edge.update(start + Duration::from_millis(ms), x, y, allowed);
        assert!(!at(0, 0., 0., true));
        assert!(!at(80, 0., 0., true));
        assert!(!at(110, 0., 25., true));
        assert!(at(300, 0., 1., true));
        for (x, y, enabled) in [(0., 8., true), (200., 30., true), (0., 32., false)] {
            assert!(!at(400, 0., 1., true));
            assert!(!at(500, x, y, enabled));
            assert!(!at(600, 0., 0., true));
        }
        assert!(!at(700, 0., 25., true));
        assert!(!at(1500, 0., 0., true));
    }
    #[test]
    #[ignore = "Uses the local Windows output device"]
    fn output_meter_pause_resume() {
        use rodio::{
            cpal::{default_host, traits::HostTrait},
            Source,
        };
        use yamusic_core::audio::output::{Output, TAP};
        let dev = default_host().default_output_device().unwrap();
        let out = Output::open(&dev).unwrap();
        let sink = out.sink();
        TAP.listen(true);
        sink.append(
            rodio::source::SineWave::new(220.)
                .amplify(0.00005)
                .take_duration(Duration::from_secs(3)),
        );
        let mut glass = glass::Glass {
            colors: glass::DEFAULT,
            fill: 0.65,
            phase: 0.,
            pulse: glass::Pulse::default(),
        };
        let mut frame = Pixmap::new(440, 194).unwrap();
        glass.draw(&mut frame, 1., [false; 2]);
        let idle = frame.clone();
        let mut peak = || {
            std::thread::sleep(Duration::from_millis(210));
            let samples = TAP.snapshot().1;
            let level = (samples.iter().map(|x| x * x).sum::<f32>() / samples.len() as f32).sqrt();
            glass.pulse.step(0.016, Some(level), true);
            glass.phase += glass.pulse.speed() * 0.016;
            glass.draw(&mut frame, 1., [false; 2]);
            if level > 0. {
                assert_ne!(idle.data(), frame.data());
            }
            level
        };
        assert!(peak() > 0.);
        sink.pause();
        assert_eq!(peak(), 0.);
        sink.play();
        assert!(peak() > 0.);
        sink.stop();
        TAP.listen(false);
    }
}
