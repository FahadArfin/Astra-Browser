use windows_sys::{
    core::BOOL,
    Win32::{
        Foundation::HWND,
        Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_TRANSITIONS_FORCEDISABLED},
        UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION},
    },
};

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
    result != 0 && enabled != 0
}

pub(super) unsafe fn apply_popup_preference(hwnd: HWND) {
    if !animations_enabled() {
        let disabled: BOOL = 1;
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED as u32,
            std::ptr::from_ref(&disabled).cast(),
            std::mem::size_of::<BOOL>() as u32,
        );
    }
}
