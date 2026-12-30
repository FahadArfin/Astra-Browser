//! Recognize fullscreen foreground apps from their windows and monitor bounds.

use std::{mem::size_of, ptr::from_mut};
use windows_sys::Win32::{
    Foundation::RECT,
    Globalization::{CompareStringOrdinal, CSTR_EQUAL},
    Graphics::{
        Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS},
        Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONULL},
    },
    System::Threading::GetCurrentProcessId,
    UI::WindowsAndMessaging::{
        GetClassNameW, GetDesktopWindow, GetForegroundWindow, GetShellWindow, GetWindowLongW,
        GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible, IsZoomed, GWL_STYLE,
        WS_CAPTION,
    },
};

pub(super) fn foreign_fullscreen_is_foreground() -> bool {
    unsafe {
        let window = GetForegroundWindow();
        if window.is_null()
            || window == GetDesktopWindow()
            || window == GetShellWindow()
            || IsIconic(window) != 0
            || IsWindowVisible(window) == 0
        {
            return false;
        }
        let mut process = 0;
        if GetWindowThreadProcessId(window, &mut process) == 0 || process == GetCurrentProcessId() {
            return false;
        }
        // A captioned maximized window can fill a monitor with an auto-hidden taskbar.
        if IsZoomed(window) != 0
            && GetWindowLongW(window, GWL_STYLE) as u32 & WS_CAPTION == WS_CAPTION
        {
            return false;
        }
        let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONULL);
        let Some(info) = crate::frame::monitor_info(monitor) else {
            return false;
        };
        let mut bounds = RECT::default();
        if DwmGetWindowAttribute(
            window,
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            from_mut(&mut bounds).cast(),
            size_of::<RECT>() as u32,
        ) < 0
            && GetWindowRect(window, &mut bounds) == 0
        {
            return false;
        }
        if !matches_monitor(bounds, info.rcMonitor) {
            return false;
        }
        // A separate Astra profile has its own process and shares the frame class.
        let mut class = [0; 256];
        GetClassNameW(window, class.as_mut_ptr(), class.len() as i32) > 0
            && CompareStringOrdinal(class.as_ptr(), -1, crate::frame::CLASS, -1, 0) != CSTR_EQUAL
            && GetForegroundWindow() == window
    }
}

fn matches_monitor(window: RECT, monitor: RECT) -> bool {
    const TOLERANCE_PX: u32 = 2;
    window.left.abs_diff(monitor.left) <= TOLERANCE_PX
        && window.top.abs_diff(monitor.top) <= TOLERANCE_PX
        && window.right.abs_diff(monitor.right) <= TOLERANCE_PX
        && window.bottom.abs_diff(monitor.bottom) <= TOLERANCE_PX
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fullscreen_matches_each_edge_of_its_own_monitor() {
        let monitor = RECT {
            left: -1920,
            top: 120,
            right: 0,
            bottom: 1200,
        };
        assert!(matches_monitor(monitor, monitor));
        assert!(matches_monitor(
            RECT {
                left: monitor.left - 1,
                top: monitor.top + 2,
                ..monitor
            },
            monitor
        ));
        assert!(!matches_monitor(
            RECT {
                bottom: monitor.bottom - 48,
                ..monitor
            },
            monitor
        ));
        assert!(!matches_monitor(
            RECT {
                right: 1920,
                ..monitor
            },
            monitor
        ));
    }
}
