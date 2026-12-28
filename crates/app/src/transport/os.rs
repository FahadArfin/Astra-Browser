use std::{marker::PhantomData, rc::Rc};

use windows::{
    core::{factory, Result, HSTRING},
    Foundation::TypedEventHandler,
    Media::{
        MediaPlaybackStatus, MediaPlaybackType, SystemMediaTransportControls,
        SystemMediaTransportControlsButton, SystemMediaTransportControlsButtonPressedEventArgs,
        SystemMediaTransportControlsDisplayUpdater,
    },
    Win32::{
        Foundation::HWND as WinHwnd,
        System::WinRT::{
            ISystemMediaTransportControlsInterop, RoInitialize, RoUninitialize,
            RO_INIT_SINGLETHREADED,
        },
    },
};
use windows_sys::Win32::{Foundation::HWND, UI::WindowsAndMessaging::PostMessageW};

pub(super) struct Controls {
    controls: SystemMediaTransportControls,
    display: SystemMediaTransportControlsDisplayUpdater,
    button_token: Option<i64>,
    // Drop the WinRT objects before balancing apartment initialization.
    _apartment: WinRtApartment,
}

impl Controls {
    pub(super) fn new(hwnd: HWND, cookie: usize) -> Result<Self> {
        // The top-level window and WebView2 run on the app's OLE STA.
        let apartment = WinRtApartment::initialize()?;
        let controls = {
            let factory =
                factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>()?;
            // SAFETY: The top-level frame belongs to this STA and its identity was checked.
            unsafe { factory.GetForWindow::<SystemMediaTransportControls>(WinHwnd(hwnd))? }
        };
        let display = controls.DisplayUpdater()?;
        let mut session = Self {
            controls,
            display,
            button_token: None,
            _apartment: apartment,
        };

        session.controls.SetIsEnabled(false)?;
        session.controls.SetIsStopEnabled(false)?;
        session.controls.SetIsRecordEnabled(false)?;
        session.controls.SetIsFastForwardEnabled(false)?;
        session.controls.SetIsRewindEnabled(false)?;
        session.controls.SetIsPreviousEnabled(false)?;
        session.controls.SetIsNextEnabled(false)?;
        session.controls.SetIsChannelUpEnabled(false)?;
        session.controls.SetIsChannelDownEnabled(false)?;
        session.controls.SetIsPlayEnabled(true)?;
        session.controls.SetIsPauseEnabled(true)?;

        // Keep only the window address and cookie in the callback. The window thread
        // validates the cookie before acting on a queued button press.
        let window_address = hwnd as usize;
        let handler = TypedEventHandler::<
            SystemMediaTransportControls,
            SystemMediaTransportControlsButtonPressedEventArgs,
        >::new(move |_, args| {
            let action = match args.ok()?.Button()? {
                SystemMediaTransportControlsButton::Play => 1,
                SystemMediaTransportControlsButton::Pause => 2,
                _ => return Ok(()),
            };
            // SAFETY: The message carries only scalar values and is validated on receipt.
            unsafe { PostMessageW(window_address as HWND, super::BUTTON, cookie, action) };
            Ok(())
        });
        session.button_token = Some(session.controls.ButtonPressed(&handler)?);
        Ok(session)
    }

    pub(super) fn update(&self, title: &str, artist: &str, playing: bool) -> Result<()> {
        // Register the top-level window before publishing the initial
        // play state. Windows can ignore changes sent while disabled.
        if !self.controls.IsEnabled()? {
            self.controls.SetIsEnabled(true)?;
        }
        self.display.SetType(MediaPlaybackType::Music)?;
        let music = self.display.MusicProperties()?;
        music.SetTitle(&HSTRING::from(title))?;
        music.SetArtist(&HSTRING::from(artist))?;
        self.display.Update()?;
        self.controls.SetPlaybackStatus(if playing {
            MediaPlaybackStatus::Playing
        } else {
            MediaPlaybackStatus::Paused
        })
    }
}

impl Drop for Controls {
    fn drop(&mut self) {
        if let Some(token) = self.button_token.take() {
            let _ = self.controls.RemoveButtonPressed(token);
        }
        let _ = self.controls.SetIsEnabled(false);
        let _ = self.controls.SetPlaybackStatus(MediaPlaybackStatus::Closed);
        let _ = self.display.ClearAll();
        let _ = self.display.Update();
    }
}

struct WinRtApartment(PhantomData<Rc<()>>);

impl WinRtApartment {
    fn initialize() -> Result<Self> {
        // SAFETY: Enter the existing OLE STA on the UI thread.
        unsafe { RoInitialize(RO_INIT_SINGLETHREADED)? };
        Ok(Self(PhantomData))
    }
}

impl Drop for WinRtApartment {
    fn drop(&mut self) {
        // SAFETY: Each successful RoInitialize owns exactly one balance on this thread.
        unsafe { RoUninitialize() };
    }
}

#[cfg(test)]
mod tests;
