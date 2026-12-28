//! Shared color radio painting for the tab-group editor and Appearance.
use ui::theme::Theme;
use windows_sys::Win32::{
    Foundation::{COLORREF, RECT},
    Graphics::Gdi::{
        DrawFocusRect, Ellipse, FillRect, GetStockObject, RestoreDC, SaveDC, SelectObject,
        SetBkColor, SetDCBrushColor, SetTextColor, DC_BRUSH, HDC, NULL_PEN,
    },
    UI::{
        Controls::{BST_CHECKED, BST_HOT, CDDS_PREPAINT, CDIS_HOT, NMCUSTOMDRAW},
        HiDpi::GetDpiForWindow,
        Input::KeyboardAndMouse::GetFocus,
        WindowsAndMessaging::*,
    },
};

pub(crate) unsafe fn draw(draw: &NMCUSTOMDRAW, rgb: Option<u32>) -> bool {
    if draw.dwDrawStage != CDDS_PREPAINT || draw.hdc.is_null() {
        return false;
    }
    let dc = draw.hdc;
    let saved = SaveDC(dc);
    if saved == 0 {
        return false;
    }
    let button = draw.hdr.hwndFrom;
    let theme = Theme::for_window(button);
    let dpi = match GetDpiForWindow(button) {
        0 => 96,
        dpi => dpi,
    };
    let px = |dip: i32| (dip * dpi as i32 + 48) / 96;
    let rect = draw.rc;
    let center = ((rect.left + rect.right) / 2, (rect.top + rect.bottom) / 2);
    let state = SendMessageW(button, BM_GETSTATE, 0, 0) as u32;
    let hot = state & (BST_HOT | BST_PUSHED) != 0 || draw.uItemState & CDIS_HOT != 0;
    let (background, ink) = if hot {
        (theme.hover, theme.hover_text)
    } else {
        (theme.surface, theme.text)
    };
    let checked = SendMessageW(button, BM_GETCHECK, 0, 0) as u32 == BST_CHECKED;
    let brush = GetStockObject(DC_BRUSH);
    SelectObject(dc, brush);
    SelectObject(dc, GetStockObject(NULL_PEN));
    SetDCBrushColor(dc, background);
    FillRect(dc, &rect, brush);

    if checked {
        disc(dc, center, px(11), ink);
        disc(dc, center, px(9), background);
    }
    disc(dc, center, px(8), if theme.high { ink } else { theme.edge });
    let color = rgb.map_or(theme.accent, |rgb| rgb.swap_bytes() >> 8);
    disc(dc, center, px(7), color);

    if GetFocus() == button
        && SendMessageW(button, WM_QUERYUISTATE, 0, 0) as u32 & UISF_HIDEFOCUS == 0
    {
        let inset = px(1);
        let focus = RECT {
            left: rect.left + inset,
            top: rect.top + inset,
            right: rect.right - inset,
            bottom: rect.bottom - inset,
        };
        SetBkColor(dc, background);
        SetTextColor(dc, ink);
        DrawFocusRect(dc, &focus);
    }
    RestoreDC(dc, saved);
    true
}

unsafe fn disc(dc: HDC, (x, y): (i32, i32), radius: i32, color: COLORREF) {
    SetDCBrushColor(dc, color);
    Ellipse(dc, x - radius, y - radius, x + radius, y + radius);
}
