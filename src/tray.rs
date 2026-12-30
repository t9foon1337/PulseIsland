use std::{
    env, fs, io,
    mem::{size_of, size_of_val},
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{
            ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS, HWND, MAX_PATH, POINT,
        },
        System::{LibraryLoader::GetModuleHandleW, Registry::*},
        UI::{Shell::*, WindowsAndMessaging::*},
    },
};

const CALLBACK: u32 = WM_APP + 0x34;
const EVENT: u32 = WM_APP + 0x35;
const RESTORE: u32 = WM_APP + 0x36;
const RETRY: usize = RESTORE as usize;
const NIN_KEYSELECT: u32 = NIN_SELECT | NINF_KEY;

// Explorer can send notifications synchronously. Keep the mutable Tray exclusively
// in the message loop, including while TrackPopupMenu pumps nested messages.
pub unsafe fn forward(hwnd: HWND, msg: u32, wp: usize, lp: isize) -> bool {
    if msg == CALLBACK {
        let event = lp as u16 as u32;
        if matches!(event, NIN_SELECT | NIN_KEYSELECT | WM_CONTEXTMENU)
            || matches!(lp as u32, WM_LBUTTONUP | WM_RBUTTONUP)
        {
            PostMessageW(hwnd, EVENT, wp, lp);
        }
    } else if msg >= 0xc000 && msg == RegisterWindowMessageW(w!("TaskbarCreated")) {
        PostMessageW(hwnd, RESTORE, 0, 0);
    } else {
        return false;
    }
    true
}

pub enum Command {
    Reveal,
    Settings,
    Interactive,
    Changed,
    Quit,
}

pub struct Tray {
    hwnd: HWND,
    pub compact: u32,
    pub expanded: u32,
    pub effect: u32,
    pub auto_hide: bool,
}

const OPEN: usize = 1;
const SETTINGS: usize = 2;
const INTERACTIVE: usize = 3;
const STARTUP: usize = 4;
const QUIT: usize = 5;
const AUTO_HIDE: usize = 6;
// A submenu occupies one block of 256 IDs; the low byte is the actual setting.
const COMPACT: usize = 0x100;
const EXPANDED: usize = 0x200;
const EFFECT: usize = 0x300;
const SCALES: &[(u32, *const u16)] = &[
    (80, w!("80 %")),
    (90, w!("90 %")),
    (100, w!("100 %")),
    (110, w!("110 %")),
    (125, w!("125 %")),
    (150, w!("150 %")),
];
const EFFECTS: &[(u32, *const u16)] = &[
    (0, w!("Пульс")),
    (1, w!("Орбиты")),
    (2, w!("Волна")),
    (3, w!("Спокойный")),
    (4, w!("Выключено")),
];

fn prefs_path() -> io::Result<PathBuf> {
    env::var_os("APPDATA")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("PulseIsland/tray"))
        .ok_or_else(|| io::Error::other("Папка AppData недоступна"))
}

fn parse_prefs(text: &str) -> (u32, u32, u32, bool) {
    let mut fields = text.split_whitespace();
    let mut read = |options: &[(u32, *const u16)], default| {
        fields
            .next()
            .and_then(|s| s.parse().ok())
            .filter(|n| options.iter().any(|(value, _)| value == n))
            .unwrap_or(default)
    };
    let (compact, expanded, effect) = (read(SCALES, 100), read(SCALES, 100), read(EFFECTS, 0));
    // Legacy files only have the two scales and effect. Opt out explicitly.
    (compact, expanded, effect, fields.next() != Some("0"))
}

unsafe fn load_icon() -> HICON {
    let size = GetSystemMetrics(SM_CXSMICON);
    let icon = LoadImageW(
        GetModuleHandleW(null()),
        1 as _,
        IMAGE_ICON,
        size,
        size,
        LR_DEFAULTCOLOR,
    );
    if !icon.is_null() {
        return icon;
    }
    // Builds without the SDK resource compiler still have a self-contained icon.
    #[repr(align(4))]
    struct Aligned<T>(T);
    let png = &Aligned(*include_bytes!("../assets/tray.png"));
    CreateIconFromResourceEx(
        png.0.as_ptr(),
        png.0.len() as u32,
        1,
        0x30000,
        size,
        size,
        LR_DEFAULTCOLOR,
    )
}

impl Tray {
    pub unsafe fn new(hwnd: HWND) -> Self {
        let text = prefs_path()
            .and_then(fs::read_to_string)
            .unwrap_or_default();
        let (compact, expanded, effect, auto_hide) = parse_prefs(&text);
        let tray = Self {
            hwnd,
            compact,
            expanded,
            effect,
            auto_hide,
        };
        tray.install();
        tray
    }

    fn icon_data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            ..Default::default()
        }
    }

    unsafe fn install(&self) {
        let mut data = self.icon_data();
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        data.uCallbackMessage = CALLBACK;
        data.hIcon = load_icon();
        let mut tip = [0; 128];
        for (slot, unit) in tip.iter_mut().zip("Pulse Island".encode_utf16()) {
            *slot = unit;
        }
        data.szTip = tip;
        // TaskbarCreated is also broadcast after a DPI change; the icon may still exist.
        if Shell_NotifyIconW(NIM_ADD, &data) != 0 || Shell_NotifyIconW(NIM_MODIFY, &data) != 0 {
            KillTimer(self.hwnd, RETRY);
            data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            Shell_NotifyIconW(NIM_SETVERSION, &data);
        } else {
            // Explorer may not yet be ready during sign-in.
            SetTimer(self.hwnd, RETRY, 3000, None);
        }
        DestroyIcon(data.hIcon);
    }

    pub unsafe fn handle(&mut self, msg: u32, wp: usize, lp: isize, pass: bool) -> Option<Command> {
        if msg == RESTORE || (msg == WM_TIMER && wp == RETRY) {
            self.install();
        } else if msg == EVENT {
            match lp as u16 as u32 {
                NIN_SELECT | NIN_KEYSELECT | WM_LBUTTONUP => return Some(Command::Reveal),
                WM_CONTEXTMENU | WM_RBUTTONUP => {
                    let mut pos = POINT {
                        x: wp as i16 as i32,
                        y: (wp >> 16) as i16 as i32,
                    };
                    if lp == WM_RBUTTONUP as isize || wp as u32 == u32::MAX {
                        GetCursorPos(&mut pos);
                    }
                    return self.menu(pos, pass);
                }
                _ => {}
            }
        }
        None
    }

    unsafe fn menu(&mut self, pos: POINT, pass: bool) -> Option<Command> {
        let root = CreatePopupMenu();
        if root.is_null() {
            return None;
        }
        AppendMenuW(root, MF_STRING, OPEN, w!("&Открыть островок"));
        SetMenuDefaultItem(root, OPEN as u32, 0);
        AppendMenuW(root, MF_STRING, SETTINGS, w!("&Настройки…"));
        if pass {
            AppendMenuW(
                root,
                MF_STRING,
                INTERACTIVE,
                w!("Включить &управление мышью"),
            );
        } else {
            AppendMenuW(
                root,
                MF_CHECKED | MF_GRAYED,
                INTERACTIVE,
                w!("Управление мышью включено"),
            );
        }
        AppendMenuW(root, MF_SEPARATOR, 0, null());
        for (title, group, options, current) in [
            (
                w!("Масштаб &свёрнутого островка"),
                COMPACT,
                SCALES,
                self.compact,
            ),
            (
                w!("Масштаб &развёрнутого островка"),
                EXPANDED,
                SCALES,
                self.expanded,
            ),
            (w!("&Анимация"), EFFECT, EFFECTS, self.effect),
        ] {
            let sub = CreatePopupMenu();
            if sub.is_null() {
                continue;
            }
            if AppendMenuW(root, MF_POPUP, sub as usize, title) == 0 {
                DestroyMenu(sub);
                continue;
            }
            for &(value, label) in options {
                AppendMenuW(sub, MF_STRING, group | value as usize, label);
            }
            CheckMenuRadioItem(
                sub,
                group as u32 | options[0].0,
                group as u32 | options[options.len() - 1].0,
                group as u32 | current,
                MF_BYCOMMAND,
            );
        }
        AppendMenuW(
            root,
            if self.auto_hide {
                MF_CHECKED
            } else {
                MF_STRING
            },
            AUTO_HIDE,
            w!("&Скрывать у верхнего края"),
        );
        AppendMenuW(root, MF_SEPARATOR, 0, null());
        let startup = env::current_exe().and_then(|exe| {
            let cmd = run_command(&exe);
            startup_enabled(RUN, &cmd).map(|enabled| (cmd, enabled))
        });
        let flags = match &startup {
            Ok((_, true)) => MF_CHECKED,
            Ok((_, false)) => MF_STRING,
            Err(_) => MF_GRAYED,
        };
        AppendMenuW(root, flags, STARTUP, w!("&Запускать при входе в Windows"));
        AppendMenuW(root, MF_SEPARATOR, 0, null());
        AppendMenuW(root, MF_STRING, QUIT, w!("&Выход"));

        let mut flags = TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON;
        if GetSystemMetrics(SM_MENUDROPALIGNMENT) != 0 {
            flags |= TPM_RIGHTALIGN;
        }
        SetForegroundWindow(self.hwnd);
        let id = TrackPopupMenu(root, flags, pos.x, pos.y, 0, self.hwnd, null()) as usize;
        PostMessageW(self.hwnd, WM_NULL, 0, 0);
        DestroyMenu(root);
        match id {
            0 => {
                Shell_NotifyIconW(NIM_SETFOCUS, &self.icon_data());
                None
            }
            OPEN => Some(Command::Reveal),
            SETTINGS => Some(Command::Settings),
            INTERACTIVE => Some(Command::Interactive),
            QUIT => Some(Command::Quit),
            STARTUP => {
                let (cmd, enabled) = startup.ok()?;
                if set_startup(RUN, (!enabled).then_some(cmd.as_slice())).is_err() {
                    MessageBoxW(
                        self.hwnd,
                        w!("Не удалось изменить автозапуск. Проверьте права доступа и длину пути к приложению."),
                        w!("Pulse Island"),
                        MB_ICONWARNING,
                    );
                }
                None
            }
            _ => self.change(id),
        }
    }

    unsafe fn change(&mut self, id: usize) -> Option<Command> {
        let value = (id & 0xff) as u32;
        match id & !0xff {
            0 if id == AUTO_HIDE => self.auto_hide = !self.auto_hide,
            COMPACT => self.compact = value,
            EXPANDED => self.expanded = value,
            EFFECT => self.effect = value,
            _ => return None,
        }
        let text = format!(
            "{} {} {} {}\n",
            self.compact,
            self.expanded,
            self.effect,
            u8::from(self.auto_hide)
        );
        if prefs_path()
            .and_then(|p| crate::player::write_atomic(&p, text.as_bytes()))
            .is_err()
        {
            MessageBoxW(
                self.hwnd,
                w!("Настройки применены до перезапуска. Проверьте доступ к папке AppData и повторите выбор."),
                w!("Pulse Island"),
                MB_ICONWARNING,
            );
        }
        Some(Command::Changed)
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            KillTimer(self.hwnd, RETRY);
            Shell_NotifyIconW(NIM_DELETE, &self.icon_data());
        }
    }
}

const RUN: *const u16 = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const VALUE: *const u16 = w!("PulseIsland");

fn run_command(exe: &Path) -> Vec<u16> {
    let mut quoted = vec![b'"' as u16];
    quoted.extend(exe.as_os_str().encode_wide());
    quoted.extend([b'"' as u16, 0]);
    quoted
}

unsafe fn startup_enabled(key: *const u16, cmd: &[u16]) -> io::Result<bool> {
    let mut data = [0u16; MAX_PATH as usize + 1];
    let mut bytes = size_of_val(&data) as u32;
    match RegGetValueW(
        HKEY_CURRENT_USER,
        key,
        VALUE,
        RRF_RT_REG_SZ,
        null_mut(),
        data.as_mut_ptr().cast(),
        &mut bytes,
    ) {
        ERROR_SUCCESS => Ok(&data[..bytes as usize / 2] == cmd),
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(false),
        code => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

unsafe fn set_startup(key: *const u16, cmd: Option<&[u16]>) -> io::Result<()> {
    let code = if let Some(cmd) = cmd {
        // Run accepts at most 260 UTF-16 code units, excluding the terminator.
        if cmd.len() > MAX_PATH as usize + 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Слишком длинный путь",
            ));
        }
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key,
            VALUE,
            REG_SZ,
            cmd.as_ptr().cast(),
            size_of_val(cmd) as u32,
        )
    } else {
        RegDeleteKeyValueW(HKEY_CURRENT_USER, key, VALUE)
    };
    if code == ERROR_SUCCESS || (cmd.is_none() && code == ERROR_FILE_NOT_FOUND) {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code as i32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_fields_do_not_shift_the_remaining_settings() {
        assert_eq!(parse_prefs("broken 150 4"), (100, 150, 4, true));
        assert_eq!(parse_prefs("80 101 4294967296 0"), (80, 100, 0, false));
        assert_eq!(parse_prefs("125 90\r\n"), (125, 90, 0, true));
        assert_eq!(parse_prefs("110 80 3"), (110, 80, 3, true));
        assert_eq!(parse_prefs("110 80 3 0\r\n"), (110, 80, 3, false));
        assert_eq!(parse_prefs("125 150 4 invalid"), (125, 150, 4, true));
    }

    #[test]
    fn autostart_quotes_unicode_and_toggles_in_a_volatile_scratch_key() {
        struct Scratch(Vec<u16>);
        impl Drop for Scratch {
            fn drop(&mut self) {
                unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, self.0.as_ptr()) };
            }
        }
        let name = format!("Software\\PulseIsland.TrayTest.{}\0", std::process::id());
        let path: Vec<u16> = name.encode_utf16().collect();
        unsafe {
            let mut handle = null_mut();
            let mut state = 0;
            assert_eq!(
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    path.as_ptr(),
                    0,
                    null(),
                    REG_OPTION_VOLATILE,
                    KEY_READ | KEY_WRITE,
                    null(),
                    &mut handle,
                    &mut state,
                ),
                ERROR_SUCCESS,
            );
            RegCloseKey(handle);
            assert_eq!(state, REG_CREATED_NEW_KEY);
            let scratch = Scratch(path);
            let key = scratch.0.as_ptr();
            let cmd = run_command(Path::new(r"C:\Мои программы\Pulse Island.exe"));
            assert_eq!(
                String::from_utf16(&cmd).unwrap(),
                "\"C:\\Мои программы\\Pulse Island.exe\"\0"
            );
            assert!(!startup_enabled(key, &cmd).unwrap());
            set_startup(key, Some(&cmd)).unwrap();
            assert!(startup_enabled(key, &cmd).unwrap());
            assert!(!startup_enabled(key, &run_command(Path::new(r"C:\old.exe"))).unwrap());
            let long = run_command(Path::new(&"a".repeat(259)));
            assert!(set_startup(key, Some(&long)).is_err());
            assert!(startup_enabled(key, &cmd).unwrap());
            set_startup(key, None).unwrap();
            assert!(!startup_enabled(key, &cmd).unwrap());
        }
    }
}
