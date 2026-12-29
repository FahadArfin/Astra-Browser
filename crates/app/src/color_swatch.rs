//! Shared color radio painting for the tab-group editor and Appearance.
use std::mem::size_of;
use ui::theme::Theme;
use windows_sys::Win32::{
    Foundation::RECT,
    Graphics::Gdi::{
        DrawFocusRect, FillRect, GetStockObject, RestoreDC, SaveDC, SelectObject, SetBkColor,
        SetDCBrushColor, SetTextColor, StretchDIBits, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
        DC_BRUSH, DIB_RGB_COLORS, NULL_PEN, SRCCOPY,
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

    let disc = |radius: i32, color, base| {
        let (x, y) = center;
        ui::controls::smooth_round(
            dc,
            RECT {
                left: x - radius,
                top: y - radius,
                right: x + radius,
                bottom: y + radius,
            },
            radius,
            color,
            base,
        );
    };
    let color = rgb.map_or(theme.accent, |rgb| rgb.swap_bytes() >> 8);
    if checked {
        disc(px(11), ink, background);
        disc(px(9), background, ink);
    }
    disc(px(7), color, background);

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

pub(crate) unsafe fn draw_theme(draw: &NMCUSTOMDRAW, rgb: u32) -> bool {
    if draw.dwDrawStage != CDDS_PREPAINT || draw.hdc.is_null() {
        return false;
    }
    let button = draw.hdr.hwndFrom;
    let theme = Theme::for_window(button);
    let dpi = match GetDpiForWindow(button) {
        0 => 96,
        dpi => dpi,
    };
    let scale = dpi as f32 / 96.0;
    let rect = draw.rc;
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    let side = ((38.0 * scale).ceil() as i32).min(width).min(height);
    if side <= 0 {
        return false;
    }
    let scale = scale.min(side as f32 / 38.0);
    let checked = SendMessageW(button, BM_GETCHECK, 0, 0) as u32 == BST_CHECKED;
    let state = SendMessageW(button, BM_GETSTATE, 0, 0) as u32;
    let hot = state & (BST_HOT | BST_PUSHED) != 0 || draw.uItemState & CDIS_HOT != 0;
    let (surface, text) = if theme.high && hot {
        (theme.hover, theme.hover_text)
    } else {
        (theme.surface, theme.text)
    };

    // A 32-bit BI_RGB DIB expects BGR bytes, so use 0xRRGGBB for its pixel words.
    let background = surface.swap_bytes() >> 8;
    let ink = text.swap_bytes() >> 8;
    let keyline = mix(background, ink, if theme.high { 1.0 } else { 0.18 });
    let keyline_width = if theme.high { 1.5 } else { 0.75 } * scale;
    let show_ring = checked || (hot && !theme.high);
    let ring = mix(background, ink, if checked { 1.0 } else { 0.46 });
    let top = mix(0x11151e, rgb, 0.55);
    let pale = mix(rgb, 0xffffff, 0.66);

    let radius = 16.0 * scale;
    let ring_outer = 18.5 * scale;
    let ring_inner = 17.0 * scale;
    let center = (side as f32 - 1.0) / 2.0;
    let mut pixels = Vec::with_capacity(side as usize * side as usize);
    for row in 0..side {
        let y = row as f32 - center;
        for col in 0..side {
            let x = col as f32 - center;
            let distance = (x * x + y * y).sqrt();
            let coverage = |edge: f32| (edge + 0.5 - distance).clamp(0.0, 1.0);
            let swatch = coverage(radius);
            let pixel = if swatch > 0.0 {
                let bottom = mix(pale, rgb, (x + 0.5).clamp(0.0, 1.0));
                let fill = mix(top, bottom, (y + 0.5).clamp(0.0, 1.0));
                mix(
                    mix(background, keyline, swatch),
                    fill,
                    coverage(radius - keyline_width),
                )
            } else if show_ring {
                mix(
                    background,
                    ring,
                    coverage(ring_outer) - coverage(ring_inner),
                )
            } else {
                background
            };
            pixels.push(pixel);
        }
    }

    let dc = draw.hdc;
    let saved = SaveDC(dc);
    if saved == 0 {
        return false;
    }
    let brush = GetStockObject(DC_BRUSH);
    SelectObject(dc, brush);
    SetDCBrushColor(dc, surface);
    FillRect(dc, &rect, brush);
    let bitmap = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: side,
            biHeight: -side,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    let painted = StretchDIBits(
        dc,
        rect.left + (width - side) / 2,
        rect.top + (height - side) / 2,
        side,
        side,
        0,
        0,
        side,
        side,
        pixels.as_ptr().cast(),
        &bitmap,
        DIB_RGB_COLORS,
        SRCCOPY,
    ) > 0;

    if GetFocus() == button
        && SendMessageW(button, WM_QUERYUISTATE, 0, 0) as u32 & UISF_HIDEFOCUS == 0
    {
        let inset = (dpi as f32 / 96.0).round() as i32;
        let focus = RECT {
            left: rect.left + inset,
            top: rect.top + inset,
            right: rect.right - inset,
            bottom: rect.bottom - inset,
        };
        SetBkColor(dc, surface);
        SetTextColor(dc, text);
        DrawFocusRect(dc, &focus);
    }
    RestoreDC(dc, saved);
    painted
}

fn mix(from: u32, to: u32, amount: f32) -> u32 {
    if amount <= 0.0 {
        return from;
    }
    if amount >= 1.0 {
        return to;
    }
    let channel = |shift: u32| {
        let start = ((from >> shift) & 255) as f32;
        let end = ((to >> shift) & 255) as f32;
        ((start + (end - start) * amount).round() as u32) << shift
    };
    channel(0) | channel(8) | channel(16)
}
