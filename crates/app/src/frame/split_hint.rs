//! A native drop preview drawn over the page while its frame holds tab capture.

use super::*;
use ui::{theme::Theme, vector};

const CLASS: PCWSTR = w!("AstraSplitDropHint");
const CLEAR: u32 = 0x00fd_01fe;
const MIN_CONTENT_WIDTH: i32 = 480;
const MAX_EDGE_WIDTH: i32 = 80;
const PANE_GAP: i32 = 6;

#[derive(Clone, Copy)]
struct Hint {
    owner: HWND,
    popup: HWND,
    bounds: RECT,
    dpi: u32,
    left: bool,
}

thread_local! {
    static HINT: Cell<Option<Hint>> = const { Cell::new(None) };
}

pub(super) unsafe fn class() -> WNDCLASSEXW {
    WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(window_proc),
        hInstance: GetModuleHandleW(null()),
        lpszClassName: CLASS,
        ..Default::default()
    }
}

struct Panes {
    left: RECT,
    right: RECT,
}

fn panes(layout: &ui::Layout, dpi: u32) -> Option<Panes> {
    let mut left = layout.content;
    let right = if let Some(second) = layout.second {
        second
    } else {
        let gap = pixels(PANE_GAP, dpi);
        left.right = left.left + (left.right - left.left - gap) / 2;
        RECT {
            left: left.right + gap,
            ..layout.content
        }
    };
    (right.right - left.left >= pixels(MIN_CONTENT_WIDTH, dpi)
        && left.right > left.left
        && right.right > right.left
        && left.bottom > left.top
        && right.bottom > right.top)
        .then_some(Panes { left, right })
}

pub(super) fn side(layout: &ui::Layout, dpi: u32, at: POINT) -> Option<bool> {
    let Panes { left, right } = panes(layout, dpi)?;
    let edge = pixels(MAX_EDGE_WIDTH, dpi).min((right.right - left.left) / 8);
    if (left.left..(left.left + edge).min(left.right)).contains(&at.x)
        && (left.top..left.bottom).contains(&at.y)
    {
        Some(true)
    } else if ((right.right - edge).max(right.left)..right.right).contains(&at.x)
        && (right.top..right.bottom).contains(&at.y)
    {
        Some(false)
    } else {
        None
    }
}

pub(super) unsafe fn show(hwnd: HWND, layout: &ui::Layout, dpi: u32, on_left: bool) {
    let Some(panes) = panes(layout, dpi) else {
        hide(hwnd);
        return;
    };
    let mut bounds = if on_left { panes.left } else { panes.right };
    MapWindowPoints(hwnd, null_mut(), (&mut bounds as *mut RECT).cast(), 2);

    let current = HINT.get();
    let popup = if let Some(hint) = current.filter(|hint| hint.owner == hwnd) {
        if hint.left == on_left && hint.dpi == dpi && same_rect(hint.bounds, bounds) {
            return;
        }
        hint.popup
    } else {
        if let Some(hint) = current {
            hide(hint.owner);
        }
        // A disabled layered popup is skipped by WindowFromPoint. Its
        // transparent style also passes mouse input through to child HWNDs.
        let popup = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            CLASS,
            w!(""),
            WS_POPUP | WS_DISABLED,
            bounds.left,
            bounds.top,
            bounds.right - bounds.left,
            bounds.bottom - bounds.top,
            hwnd,
            null_mut(),
            GetModuleHandleW(null()),
            null(),
        );
        if popup.is_null() {
            return;
        }
        if SetLayeredWindowAttributes(popup, CLEAR, 255, LWA_COLORKEY) == 0 {
            DestroyWindow(popup);
            return;
        }
        // Make the preview follow the drag immediately under every motion setting.
        let disabled = 1i32;
        DwmSetWindowAttribute(
            popup,
            DWMWA_TRANSITIONS_FORCEDISABLED as u32,
            std::ptr::from_ref(&disabled).cast(),
            size_of::<i32>() as u32,
        );
        popup
    };

    HINT.set(Some(Hint {
        owner: hwnd,
        popup,
        bounds,
        dpi,
        left: on_left,
    }));
    if SetWindowPos(
        popup,
        null_mut(),
        bounds.left,
        bounds.top,
        bounds.right - bounds.left,
        bounds.bottom - bounds.top,
        SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
    ) == 0
    {
        hide(hwnd);
        return;
    }
    InvalidateRect(popup, null(), 0);
    UpdateWindow(popup);
}

pub(super) unsafe fn hide(hwnd: HWND) {
    if let Some(hint) = HINT.get().filter(|hint| hint.owner == hwnd) {
        HINT.set(None);
        DestroyWindow(hint.popup);
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => return HTTRANSPARENT as LRESULT,
        WM_MOUSEACTIVATE => return MA_NOACTIVATE as LRESULT,
        WM_ERASEBKGND => return 1,
        WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED => {
            InvalidateRect(hwnd, null(), 0);
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            if let Some(hint) = HINT
                .get()
                .filter(|hint| hint.popup == hwnd && !dc.is_null())
            {
                let mut client = RECT::default();
                if GetClientRect(hwnd, &mut client) != 0 {
                    paint(dc, client, hint);
                }
            }
            EndPaint(hwnd, &ps);
            return 0;
        }
        WM_NCDESTROY if HINT.get().is_some_and(|hint| hint.popup == hwnd) => {
            HINT.set(None);
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

fn inset(rect: RECT, amount: i32) -> RECT {
    RECT {
        left: rect.left + amount,
        top: rect.top + amount,
        right: rect.right - amount,
        bottom: rect.bottom - amount,
    }
}

// Keep the layer's color key reserved even for a custom system or Astra accent.
fn visible(color: u32) -> u32 {
    if color == CLEAR {
        color ^ 1
    } else {
        color
    }
}

unsafe fn round(dc: HDC, rect: RECT, radius: i32, color: u32) {
    SetDCBrushColor(dc, color);
    RoundRect(
        dc,
        rect.left,
        rect.top,
        rect.right,
        rect.bottom,
        radius * 2,
        radius * 2,
    );
}

unsafe fn round_opaque(dc: HDC, rect: RECT, radius: i32, color: u32) {
    if !vector::rounded(dc, rect, radius as f32, color, None) {
        round(dc, rect, radius, color);
    }
}

unsafe fn paint(dc: HDC, client: RECT, hint: Hint) {
    let d = |dip| pixels(dip, hint.dpi);
    let theme = Theme::for_window(hint.owner);
    let brush = GetStockObject(DC_BRUSH);
    let old_brush = SelectObject(dc, brush);
    let old_pen = SelectObject(dc, GetStockObject(NULL_PEN));
    SetDCBrushColor(dc, CLEAR);
    FillRect(dc, &client, brush);

    let frame = inset(client, d(6));
    if frame.bottom - frame.top > d(16) && frame.right - frame.left > d(16) {
        let keyline = d(1).max(1);
        let accent = visible(if theme.high { theme.text } else { theme.accent });
        // Two edges keep the outline legible over both dark and light pages.
        // Pixels on the transparent boundary must keep the exact layer key.
        round(dc, frame, d(8), visible(theme.surface));
        round_opaque(dc, inset(frame, keyline), d(7), accent);
        round(dc, inset(frame, keyline + d(2)), d(5), CLEAR);

        if frame.bottom - frame.top >= d(52) && frame.right - frame.left >= d(146) {
            let middle_x = (frame.left + frame.right) / 2;
            let middle_y = (frame.top + frame.bottom) / 2;
            let badge = RECT {
                left: middle_x - d(66),
                top: middle_y - d(18),
                right: middle_x + d(66),
                bottom: middle_y + d(18),
            };
            round(dc, badge, d(8), visible(theme.surface));
            round_opaque(dc, inset(badge, keyline), d(7), visible(theme.primary));
            paint_label(dc, badge, hint, theme);
        }
    }

    SelectObject(dc, old_pen);
    SelectObject(dc, old_brush);
}

unsafe fn paint_label(dc: HDC, badge: RECT, hint: Hint, theme: Theme) {
    let d = |dip| pixels(dip, hint.dpi);
    let ink = visible(theme.primary_text);
    let icon = RECT {
        left: badge.left + d(16),
        top: badge.top + d(10),
        right: badge.left + d(32),
        bottom: badge.top + d(26),
    };
    round_opaque(dc, icon, d(2), ink);
    let cutout = inset(icon, d(1).max(1));
    let divider = (cutout.left + cutout.right) / 2;
    let cutout = if hint.left {
        RECT {
            left: divider,
            ..cutout
        }
    } else {
        RECT {
            right: divider,
            ..cutout
        }
    };
    round_opaque(dc, cutout, d(1), visible(theme.primary));

    let font = CreateFontW(
        -d(14),
        0,
        0,
        0,
        600,
        0,
        0,
        0,
        DEFAULT_CHARSET.into(),
        0,
        0,
        ANTIALIASED_QUALITY.into(),
        DEFAULT_PITCH.into(),
        w!("Segoe UI"),
    );
    let old_font = if font.is_null() {
        null_mut()
    } else {
        SelectObject(dc, font)
    };
    let mut label = RECT {
        left: badge.left + d(40),
        right: badge.right - d(12),
        ..badge
    };
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, ink);
    DrawTextW(
        dc,
        if hint.left {
            w!("Split left")
        } else {
            w!("Split right")
        },
        -1,
        &mut label,
        DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
    );
    if !font.is_null() {
        SelectObject(dc, old_font);
        DeleteObject(font);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn within(layout: &ui::Layout, dpi: u32, x: i32, y: i32) -> Option<bool> {
        side(layout, dpi, POINT { x, y })
    }

    #[test]
    fn split_drop_uses_only_the_page_edges_at_every_content_height() {
        let settings = Settings {
            vertical: true,
            ..Settings::default()
        };
        let layout = ui::layout(1500, 900, 144, &Window::default(), &settings, false);
        let viewport = layout.content;
        assert!(viewport.left > 0);
        for y in [viewport.top, viewport.bottom - 1] {
            assert_eq!(within(&layout, 144, viewport.left, y), Some(true));
            assert_eq!(within(&layout, 144, viewport.right - 1, y), Some(false));
            assert_eq!(within(&layout, 144, viewport.left - 1, y), None);
            assert_eq!(within(&layout, 144, viewport.right, y), None);
            assert_eq!(
                within(&layout, 144, viewport.left + pixels(80, 144), y),
                None
            );
        }
        for y in [viewport.top - 1, viewport.bottom] {
            assert_eq!(within(&layout, 144, viewport.left, y), None);
        }
    }

    #[test]
    fn narrow_page_rejects_split_drop_even_at_the_edges() {
        let layout = ui::layout(
            719,
            800,
            144,
            &Window::default(),
            &Settings::default(),
            false,
        );
        assert_eq!(
            within(&layout, 144, layout.content.left, layout.content.top),
            None
        );
        assert!(panes(&layout, 144).is_none());
    }

    #[test]
    fn preview_follows_actual_split_panes_and_gutter() {
        let window = Window {
            active: 1,
            split: Some(2),
            tabs: vec![
                Tab {
                    id: 1,
                    ..Tab::default()
                },
                Tab {
                    id: 2,
                    ..Tab::default()
                },
            ],
            ..Window::default()
        };
        let layout = ui::layout(801, 740, 96, &window, &Settings::default(), false);
        let split = panes(&layout, 96).unwrap();
        assert!(same_rect(split.left, layout.content));
        assert!(same_rect(split.right, layout.second.unwrap()));
        assert_eq!(
            within(&layout, 96, split.left.left, split.left.top),
            Some(true)
        );
        assert_eq!(
            within(&layout, 96, split.right.right - 1, split.right.bottom - 1),
            Some(false)
        );
        assert_eq!(within(&layout, 96, split.left.right, split.left.top), None);
    }
}
