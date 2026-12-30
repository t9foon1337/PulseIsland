use crate::MEDIA_KEY;
use std::marker::PhantomData;
use windows::{
    core::{factory, Result, HSTRING},
    Foundation::{EventRegistrationToken, TypedEventHandler},
    Media::{
        MediaPlaybackStatus as Status, MediaPlaybackType, SystemMediaTransportControls as Controls,
        SystemMediaTransportControlsButton as Button,
        SystemMediaTransportControlsButtonPressedEventArgs as ButtonArgs,
    },
    Win32::{
        Foundation::HWND as WindowHandle,
        System::WinRT::{
            ISystemMediaTransportControlsInterop, RoInitialize, RoUninitialize,
            RO_INIT_SINGLETHREADED,
        },
    },
};
use windows_sys::Win32::{
    Foundation::HWND,
    UI::{
        Input::KeyboardAndMouse::{
            VIRTUAL_KEY, VK_MEDIA_NEXT_TRACK, VK_MEDIA_PREV_TRACK, VK_MEDIA_STOP, VK_PAUSE, VK_PLAY,
        },
        WindowsAndMessaging::PostMessageW,
    },
};
use yamusic_core::api::Track;

// The mixer also uses STA. Balance only our own successful RoInitialize, on this thread.
struct Apartment(PhantomData<*mut ()>);

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() }
    }
}

pub struct Media {
    controls: Controls,
    token: EventRegistrationToken,
    track: Option<String>,
    status: Status,
    _apartment: Apartment, // Fields drop in declaration order: release controls first.
}

fn key(button: Button) -> Option<VIRTUAL_KEY> {
    // Windows resolves a headset toggle using PlaybackStatus. Don't toggle again.
    match button {
        Button::Play => Some(VK_PLAY),
        Button::Pause => Some(VK_PAUSE),
        Button::Next => Some(VK_MEDIA_NEXT_TRACK),
        Button::Previous => Some(VK_MEDIA_PREV_TRACK),
        Button::Stop => Some(VK_MEDIA_STOP),
        _ => None,
    }
}

impl Media {
    pub fn new(hwnd: HWND) -> Option<Self> {
        unsafe { RoInitialize(RO_INIT_SINGLETHREADED) }.ok()?;
        let apartment = Apartment(PhantomData);
        let interop = factory::<Controls, ISystemMediaTransportControlsInterop>().ok()?;
        let target = hwnd as isize;
        let controls: Controls = unsafe { interop.GetForWindow(WindowHandle(target)) }.ok()?;
        controls.SetIsEnabled(false).ok()?;
        controls.SetIsPlayEnabled(true).ok()?;
        controls.SetIsPauseEnabled(true).ok()?;
        controls.SetIsPreviousEnabled(true).ok()?;
        controls.SetIsNextEnabled(true).ok()?;
        controls.SetIsStopEnabled(true).ok()?;
        let handler = TypedEventHandler::<Controls, ButtonArgs>::new(move |sender, args| {
            // WinRT invokes this off the window thread. Ignore a late event after release.
            if let (Some(sender), Some(args)) = (sender, args) {
                if sender.IsEnabled()? {
                    if let Some(vk) = key(args.Button()?) {
                        unsafe { PostMessageW(target as HWND, MEDIA_KEY, vk as usize, 0) };
                    }
                }
            }
            Ok(())
        });
        let token = controls.ButtonPressed(&handler).ok()?;
        Some(Self {
            controls,
            token,
            track: None,
            status: Status::Closed,
            _apartment: apartment,
        })
    }

    fn metadata(&self, song: Option<&Track>) -> Result<()> {
        let display = self.controls.DisplayUpdater()?;
        display.ClearAll()?;
        if let Some(song) = song {
            display.SetType(MediaPlaybackType::Music)?;
            let music = display.MusicProperties()?;
            music.SetTitle(&HSTRING::from(&song.title))?;
            music.SetArtist(&HSTRING::from(&song.artists))?;
            music.SetAlbumTitle(&HSTRING::from(&song.album_title))?;
        }
        display.Update()
    }

    pub fn sync(&mut self, song: Option<&Track>, playing: bool) {
        let Some(song) = song else {
            if self.track.take().is_some() {
                let _ = self.controls.SetIsEnabled(false);
                let _ = self.controls.SetPlaybackStatus(Status::Closed);
                let _ = self.metadata(None);
                self.status = Status::Closed;
            }
            return;
        };
        // Called every frame. Re-announcing unchanged playback can steal the active session.
        if self.track.as_ref() != Some(&song.id) {
            if self.track.is_none() && self.controls.SetIsEnabled(true).is_err() {
                return;
            }
            self.track = Some(song.id.clone());
            let _ = self.metadata(Some(song));
        }
        let status = if playing {
            Status::Playing
        } else {
            Status::Paused
        };
        if self.status != status && self.controls.SetPlaybackStatus(status).is_ok() {
            self.status = status;
        }
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        let _ = self.controls.RemoveButtonPressed(self.token);
        self.sync(None, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::Cell,
        ptr::{null, null_mut},
        time::{Duration, Instant},
    };
    use windows::{
        core::{RuntimeType, GUID},
        Foundation::{AsyncStatus, IAsyncOperation},
        Media::Control::{
            GlobalSystemMediaTransportControlsSession as Session,
            GlobalSystemMediaTransportControlsSessionManager as Manager,
            GlobalSystemMediaTransportControlsSessionPlaybackStatus as Playback,
        },
    };
    use windows_sys::{core::w, Win32::UI::WindowsAndMessaging::*};

    #[test]
    fn unsupported_buttons_never_become_play_or_skip() {
        assert_eq!(key(Button::Record), None);
        assert_eq!(key(Button::FastForward), None);
        assert_eq!(key(Button::Rewind), None);
        assert_eq!(key(Button(-1)), None);
        assert_eq!(key(Button::Play), Some(VK_PLAY));
        assert_eq!(key(Button::Pause), Some(VK_PAUSE));
    }

    struct Window {
        hwnd: HWND,
        key: Cell<Option<usize>>,
    }

    impl Drop for Window {
        fn drop(&mut self) {
            unsafe { DestroyWindow(self.hwnd) };
        }
    }

    impl Window {
        // A blocking .get() on the STA can starve the very window handling the command.
        #[track_caller]
        fn wait<T>(&self, mut poll: impl FnMut() -> Option<T>) -> T {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(value) = poll() {
                    return value;
                }
                assert!(Instant::now() < deadline, "SMTC timeout");
                unsafe {
                    MsgWaitForMultipleObjectsEx(0, null(), 20, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                    let mut msg = MSG::default();
                    while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                        if msg.hwnd == self.hwnd && msg.message == MEDIA_KEY {
                            assert_eq!(self.key.replace(Some(msg.wParam)), None, "duplicate key");
                        } else {
                            DispatchMessageW(&msg);
                        }
                    }
                }
            }
        }

        fn resolve<T: RuntimeType + 'static>(&self, op: IAsyncOperation<T>) -> Result<T> {
            self.wait(|| match op.Status() {
                Ok(AsyncStatus::Started) => None,
                _ => Some(op.GetResults()),
            })
        }
    }

    #[test]
    #[ignore = "Publishes temporary SMTC metadata on an interactive Windows desktop"]
    fn native_headset_controls() -> Result<()> {
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!("Pulse Island — тест"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            )
        };
        assert!(!hwnd.is_null());
        let window = Window {
            hwnd,
            key: Cell::new(None),
        };
        let mut media = Media::new(hwnd).expect("SMTC unavailable");
        assert!(!media.controls.IsEnabled()?);
        let song = yamusic_core::api::parse_track(&serde_json::json!({
            "id": "1", "title": format!("Pulse Island — тест {:?}", GUID::new()?),
            "artists": [{"id": "2", "name": "Тест"}], "albums": [{"title": "Проверка"}]
        }))
        .unwrap();
        media.sync(Some(&song), true);
        let manager = window.resolve(Manager::RequestAsync()?)?;
        // Never use GetCurrentSession: the foreground session may belong to another app.
        let session = window.wait(|| {
            manager.GetSessions().unwrap().into_iter().find(|s| {
                s.TryGetMediaPropertiesAsync()
                    .and_then(|op| window.resolve(op))
                    .and_then(|p| p.Title())
                    .is_ok_and(|t| t == song.title)
            })
        });
        type Command = fn(&Session) -> Result<IAsyncOperation<bool>>;
        for (send, expected, playing) in [
            (Session::TryPauseAsync as Command, VK_PAUSE, true),
            (Session::TryPlayAsync, VK_PLAY, false),
            (Session::TryTogglePlayPauseAsync, VK_PAUSE, true),
            (Session::TryTogglePlayPauseAsync, VK_PLAY, false),
            (Session::TrySkipNextAsync, VK_MEDIA_NEXT_TRACK, true),
            (Session::TrySkipPreviousAsync, VK_MEDIA_PREV_TRACK, true),
            (Session::TryStopAsync, VK_MEDIA_STOP, true),
        ] {
            media.sync(Some(&song), playing);
            let status = if playing {
                Playback::Playing
            } else {
                Playback::Paused
            };
            window.wait(|| {
                let current = session.GetPlaybackInfo().unwrap().PlaybackStatus().unwrap();
                (current == status).then_some(())
            });
            let properties = window.resolve(session.TryGetMediaPropertiesAsync()?)?;
            assert_eq!(properties.Title()?, song.title);
            assert_eq!(properties.Artist()?, song.artists);
            assert_eq!(properties.AlbumTitle()?, song.album_title);
            assert!(
                window.resolve(send(&session)?)?,
                "command rejected: {expected:#x}"
            );
            assert_eq!(window.wait(|| window.key.take()), expected as usize);
        }
        media.sync(None, false);
        assert!(!media.controls.IsEnabled()?);
        Ok(())
    }
}
