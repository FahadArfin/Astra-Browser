//! Native browser chrome. All layout geometry, including hit targets and WebView
//! bounds, is in physical client pixels for the current monitor.
mod compositor;
pub mod controls;
pub mod dialog;
pub mod home;
pub mod icons;
mod layout;
pub mod menu;
mod paint;
pub mod popup_motion;
pub mod previews;
pub mod text;
pub mod theme;
pub mod vector;

pub use layout::{
    layout, layout_with_privacy, layout_with_tools, tab_speaker_bounds, BookmarkButton, Layout,
    LayoutTools,
};

/// Tab offsets are transient physical pixels along the visible strip.
/// The immutable hit layout remains the reference for drop positions.
pub struct TabMotion {
    pub dragged: u64,
    pub plus_shift: i32,
    pub squeeze: Option<(u64, i32)>,
    /// Target, tint intensity (0–100), and whether release will group.
    pub group_preview: Option<(u64, u32, bool)>,
    /// Outgoing and incoming group IDs with their current highlight strength.
    pub group_tints: [Option<(u64, u32)>; 2],
    pub runs: Vec<(u64, i32, i32)>,
    pub offsets: Vec<(u64, i32)>,
}
pub use paint::{
    address_colors, dark, high_contrast, paint, release_paint_cache, site_tooltip, system_dark,
    AddressPaintStats, ChromeSurface, TabDormancy,
};

use windows_sys::Win32::Foundation::RECT;

/// Honor the Windows animation and contrast preferences for native chrome.
pub fn animations_enabled() -> bool {
    use windows_sys::{
        core::BOOL,
        Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION},
    };
    let mut enabled: BOOL = 0;
    let result = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            std::ptr::from_mut(&mut enabled).cast(),
            0,
        )
    };
    result != 0 && enabled != 0 && !high_contrast()
}

fn px(dip: i32, dpi: u32) -> i32 {
    ((dip as i64 * dpi.max(1) as i64 + 48) / 96) as i32
}

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
    RECT {
        left,
        top,
        right: right.max(left),
        bottom: bottom.max(top),
    }
}
