use reqwest::{blocking::Client, redirect::Policy, StatusCode};
use sha2::{Digest, Sha256};
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{self, Command},
    ptr,
    time::Duration,
};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::CloseHandle,
        System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE},
        UI::WindowsAndMessaging::{
            MessageBoxW, IDYES, MB_DEFBUTTON2, MB_ICONQUESTION, MB_TOPMOST, MB_YESNO,
        },
    },
};

const NETWORK: &str = "Не удалось скачать. Проверьте подключение и повторите";
const DISK: &str = "Проверьте свободное место и права на папку плеера";
const INVALID: &str = "Файл не прошёл проверку. Скачайте его заново";
const RESTART: &str = "--pulse-restart";

pub fn confirm(tag: &str) -> bool {
    let prompt: Vec<u16> = format!("Скачать и установить Pulse Island {tag} с GitHub?\n\nПлеер перезапустится и восстановит очередь и позицию трека.")
        .encode_utf16().chain([0]).collect();
    unsafe {
        MessageBoxW(
            ptr::null_mut(),
            prompt.as_ptr(),
            w!("Обновление Pulse Island"),
            MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION | MB_TOPMOST,
        ) == IDYES
    }
}

// Wait before the single-instance check, otherwise the new window just wakes the old one.
pub fn wait_for_previous() {
    let mut args = env::args_os().skip(1);
    if args.next().is_none_or(|arg| arg != RESTART) {
        return;
    }
    let Some(pid) = args.next().and_then(|v| v.to_str()?.parse().ok()) else {
        return;
    };
    unsafe {
        let parent = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if !parent.is_null() {
            WaitForSingleObject(parent, 15_000);
            CloseHandle(parent);
        }
    }
}

#[derive(Clone)]
pub struct Asset {
    pub tag: String,
    url: String,
    size: u64,
    digest: String,
}

impl Asset {
    pub fn new(tag: &str, url: String, size: u64, digest: &str) -> Option<Self> {
        if !(1..=64 * 1024 * 1024).contains(&size)
            || digest.len() != 64
            || !digest.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return None;
        }
        Some(Self {
            tag: tag.into(),
            url,
            size,
            digest: digest.to_ascii_lowercase(),
        })
    }

    pub fn download(self) -> Result<Staged, &'static str> {
        let response = Client::builder()
            .https_only(true)
            .redirect(Policy::custom(|attempt| {
                let url = attempt.url();
                if attempt.previous().len() <= 4
                    && url.scheme() == "https"
                    && matches!(
                        url.host_str(),
                        Some(
                            "github.com"
                                | "release-assets.githubusercontent.com"
                                | "objects.githubusercontent.com"
                        )
                    )
                {
                    attempt.follow()
                } else {
                    attempt.stop()
                }
            }))
            .user_agent(concat!("PulseIsland/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(120))
            .build()
            .and_then(|client| client.get(&self.url).send())
            .map_err(|_| NETWORK)?;
        if response.status() != StatusCode::OK {
            return Err(NETWORK);
        }
        self.stage(env::current_exe().map_err(|_| DISK)?, response)
    }

    fn stage(&self, exe: PathBuf, input: impl Read) -> Result<Staged, &'static str> {
        let path = exe.with_extension(format!("pulse-{}.part", process::id()));
        // Deny concurrent writers; allow deletion so a failed staging attempt cleans up.
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .share_mode(4)
            .open(&path)
            .map_err(|_| DISK)?;
        let mut staged = Staged {
            exe,
            path,
            verified: None,
        };
        let mut input = input.take(self.size + 1);
        let mut buf = [0; 65536];
        let mut size = 0;
        loop {
            let n = input.read(&mut buf).map_err(|_| NETWORK)?;
            if n == 0 {
                break;
            }
            size += n as u64;
            file.write_all(&buf[..n]).map_err(|_| DISK)?;
        }
        if size != self.size {
            return Err(INVALID);
        }
        file.sync_all().map_err(|_| DISK)?;
        drop(file);
        // Hash the on-disk image. Keep the read handle through rename and spawn,
        // allowing FILE_SHARE_READ | FILE_SHARE_DELETE but never FILE_SHARE_WRITE.
        let mut image = OpenOptions::new()
            .read(true)
            .share_mode(5)
            .open(&staged.path)
            .map_err(|_| DISK)?;
        let mut hash = Sha256::new();
        if io::copy(&mut (&mut image).take(self.size + 1), &mut hash).map_err(|_| DISK)?
            != self.size
            || format!("{:x}", hash.finalize()) != self.digest
        {
            return Err(INVALID);
        }
        staged.verified = Some(image);
        Ok(staged)
    }
}

pub struct Staged {
    exe: PathBuf,
    path: PathBuf,
    verified: Option<File>,
}

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

impl Staged {
    pub fn restart(self) -> Result<(), &'static str> {
        self.replace(|path| {
            Command::new(path)
                .arg(RESTART)
                .arg(process::id().to_string())
                .spawn()
                .map(|_| ())
        })
    }

    fn replace(self, launch: impl FnOnce(&Path) -> io::Result<()>) -> Result<(), &'static str> {
        // Windows locks an executing image against overwriting, but allows a rename.
        let backup = self.exe.with_extension("pulse-island.bak");
        fs::rename(&self.exe, &backup).map_err(|_| DISK)?;
        let result = fs::rename(&self.path, &self.exe).and_then(|_| launch(&self.exe));
        if result.is_err() {
            fs::rename(&backup, &self.exe)
                .map_err(|_| "Верните файлу .pulse-island.bak расширение .exe")?;
            return Err("Не удалось запустить обновление. Повторите позже");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corrupted_downloads_and_failed_launch_leave_original_intact() {
        let dir = env::temp_dir().join(format!("pulse-upgrade-{}", process::id()));
        fs::create_dir(&dir).unwrap();
        let exe = dir.join("Плеер test.exe");
        fs::write(&exe, b"old").unwrap();
        let asset = Asset::new(
            "v1.0.0",
            String::new(),
            3,
            &format!("{:x}", Sha256::digest(b"new")),
        )
        .unwrap();
        for bytes in [&b"ne"[..], b"bad", b"new!"] {
            assert!(matches!(asset.stage(exe.clone(), bytes), Err(INVALID)));
            assert_eq!(fs::read(&exe).unwrap(), b"old");
        }
        let stage = || asset.stage(exe.clone(), &b"new"[..]).unwrap();
        let locked = stage();
        assert!(fs::write(&locked.path, b"bad").is_err());
        drop(locked);
        assert!(stage()
            .replace(|_| Err(io::ErrorKind::PermissionDenied.into()))
            .is_err());
        assert_eq!(fs::read(&exe).unwrap(), b"old");
        stage()
            .replace(|path| {
                assert_eq!(fs::read(path)?, b"new");
                Ok(())
            })
            .unwrap();
        assert_eq!(
            fs::read(exe.with_extension("pulse-island.bak")).unwrap(),
            b"old"
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
