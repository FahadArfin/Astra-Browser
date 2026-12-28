use std::{mem::size_of, ptr::from_mut};
use windows_sys::{
    core::BOOL,
    Win32::{
        Foundation::HWND,
        Graphics::{
            Dwm::{DwmSetWindowAttribute, DWMWA_TRANSITIONS_FORCEDISABLED},
            Gdi::{
                EnumDisplaySettingsW, GetMonitorInfoW, DEVMODEW, DM_DISPLAYFREQUENCY,
                ENUM_CURRENT_SETTINGS, HMONITOR, MONITORINFOEXW,
            },
        },
        UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION},
    },
};

/// Configured refresh rate for a monitor, used only as a scheduling hint.
pub(super) fn display_frequency(monitor: HMONITOR) -> Option<u32> {
    if monitor.is_null() {
        return None;
    }
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    let mut mode = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    let known = unsafe {
        GetMonitorInfoW(monitor, from_mut(&mut info).cast()) != 0
            && EnumDisplaySettingsW(info.szDevice.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode) != 0
    };
    (known && mode.dmFields & DM_DISPLAYFREQUENCY != 0 && mode.dmDisplayFrequency > 1)
        .then_some(mode.dmDisplayFrequency)
}

pub(super) fn animations_enabled() -> bool {
    let mut enabled: BOOL = 0;
    let result = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            std::ptr::from_mut(&mut enabled).cast(),
            0,
        )
    };
    result != 0 && enabled != 0 && !ui::high_contrast()
}

pub(crate) unsafe fn apply_popup_preference(hwnd: HWND) {
    // Some popups reuse their HWND, so restore DWM transitions when allowed again.
    let disabled = BOOL::from(!animations_enabled());
    DwmSetWindowAttribute(
        hwnd,
        DWMWA_TRANSITIONS_FORCEDISABLED as u32,
        std::ptr::from_ref(&disabled).cast(),
        std::mem::size_of::<BOOL>() as u32,
    );
}
