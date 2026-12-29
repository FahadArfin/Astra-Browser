//! Share the first row with the native Windows frame. The window still has
//! WS_CAPTION, a system menu and a resize frame. Windows owns dragging, Snap,
//! double-click, the taskbar title and the standard window commands.
use super::*;

pub(super) unsafe fn suppress_native_paint(hwnd: HWND) {
    let flags = WTNCA_NODRAWCAPTION | WTNCA_NODRAWICON;
    let options = WTA_OPTIONS {
        dwFlags: flags,
        dwMask: flags,
    };
    SetWindowThemeAttribute(
        hwnd,
        WTA_NONCLIENT,
        std::ptr::from_ref(&options).cast(),
        size_of::<WTA_OPTIONS>() as u32,
    );
}

unsafe fn resize_frame(dpi: u32) -> SIZE {
    let padding = GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
    SIZE {
        cx: GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi) + padding,
        cy: GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + padding,
    }
}

pub(super) unsafe fn calculate(hwnd: HWND, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if IsIconic(hwnd) != 0 {
        return DefWindowProcW(hwnd, WM_NCCALCSIZE, wp, lp);
    }
    // Both forms start with the proposed window rectangle. Use it in full
    // while restored so Astra's client paint reaches all four edges.
    if IsZoomed(hwnd) == 0 {
        return 0;
    }
    // The maximized resize frame extends past the work area. Retain Windows'
    // side and bottom insets and replace the caption with just the top inset.
    let rect = lp as *mut RECT;
    let top = (*rect).top;
    DefWindowProcW(hwnd, WM_NCCALCSIZE, wp, lp);
    let extra = resize_frame(floating::window_dpi(hwnd)).cy;
    (*rect).top = (top + extra).min((*rect).bottom);
    0
}

fn contains(rect: RECT, at: POINT) -> bool {
    (rect.left..rect.right).contains(&at.x) && (rect.top..rect.bottom).contains(&at.y)
}

pub(super) fn resize_gutter(dpi: u32) -> i32 {
    // Leave most of the client area available to the toolbar and the page.
    pixels(4, dpi)
}

fn resize_hit(client: RECT, at: POINT, frame: SIZE, gutter: i32) -> Option<u32> {
    let half_width = (client.right - client.left) / 2;
    let half_height = (client.bottom - client.top) / 2;
    let side = gutter.min(half_width);
    let bottom = gutter.min(half_height);
    let vertical_corner = frame.cy.max(gutter).min(half_height);
    let edges = if at.y < client.top + frame.cy.min(half_height) {
        [HTTOPLEFT, HTTOP, HTTOPRIGHT]
    } else if at.y >= client.bottom - bottom {
        [HTBOTTOMLEFT, HTBOTTOM, HTBOTTOMRIGHT]
    } else if at.x < client.left + side {
        return Some(if at.y >= client.bottom - vertical_corner {
            HTBOTTOMLEFT
        } else {
            HTLEFT
        });
    } else if at.x >= client.right - side {
        return Some(if at.y >= client.bottom - vertical_corner {
            HTBOTTOMRIGHT
        } else {
            HTRIGHT
        });
    } else {
        return None;
    };
    let corner = frame.cx.max(gutter).min(half_width);
    Some(if at.x < client.left + corner {
        edges[0]
    } else if at.x >= client.right - corner {
        edges[2]
    } else {
        edges[1]
    })
}

pub(super) unsafe fn hit(
    hwnd: HWND,
    layout: &ui::Layout,
    layout_dpi: u32,
    fullscreen: bool,
    mut at: POINT,
) -> u32 {
    let mut window = RECT::default();
    if GetWindowRect(hwnd, &mut window) == 0 || !contains(window, at) {
        return HTNOWHERE;
    }
    if fullscreen {
        return HTCLIENT;
    }
    let mut client = RECT::default();
    if ScreenToClient(hwnd, &mut at) == 0 || GetClientRect(hwnd, &mut client) == 0 {
        return HTNOWHERE;
    }
    if !contains(client, at) {
        return HTNOWHERE;
    }
    let dpi = floating::window_dpi(hwnd);
    let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
    if style & WS_THICKFRAME != 0 && IsZoomed(hwnd) == 0 {
        if let Some(hit) = resize_hit(client, at, resize_frame(dpi), resize_gutter(dpi)) {
            return hit;
        }
    }
    // The close button ends at the client width used for this layout.
    // Reject targets until either the resize preview or full layout catches up.
    let (close, _) = layout.controls[2];
    if close.right != client.right || layout_dpi != dpi {
        return HTCLIENT;
    }
    let hit = layout.frame_hit(at.x, at.y);
    if hit == HTMAXBUTTON && style & WS_MAXIMIZEBOX == 0 {
        return HTCLIENT;
    }
    hit
}

pub(super) unsafe fn hit_client(
    hwnd: HWND,
    layout: &ui::Layout,
    dpi: u32,
    fullscreen: bool,
    mut at: POINT,
) -> u32 {
    if ClientToScreen(hwnd, &mut at) == 0 {
        return HTNOWHERE;
    }
    hit(hwnd, layout, dpi, fullscreen, at)
}

pub(super) fn button(hit: u32) -> bool {
    matches!(hit, HTMINBUTTON | HTMAXBUTTON | HTCLOSE)
}

pub(super) unsafe fn nonclient_pointer(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // DWM sees Snap hover and leave while Astra's layout still defines the
    // hit targets and handles captured caption-button clicks.
    let mut result = 0;
    if DwmDefWindowProc(hwnd, msg, wp, lp, &mut result) != 0 {
        return result;
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

unsafe fn track_nonclient(hwnd: HWND, flags: TRACKMOUSEEVENT_FLAGS) {
    TrackMouseEvent(&mut TRACKMOUSEEVENT {
        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_NONCLIENT | flags,
        hwndTrack: hwnd,
        dwHoverTime: HOVER_DEFAULT,
    });
}

pub(super) unsafe fn highlight(hwnd: HWND, state: &Host, layout: &ui::Layout, hit: u32) {
    let next = if button(hit) { hit } else { 0 };
    let old = state.caption_hover.replace(next);
    if old == next {
        return;
    }
    if state.caption_pressed.get() == 0 {
        state.transitions.caption_changed(hwnd, layout, old, next);
    }
    if old == HTMAXBUTTON {
        track_nonclient(hwnd, TME_CANCEL | TME_HOVER);
    }
    if state.caption_pressed.get() == 0 {
        if next == HTMAXBUTTON {
            track_nonclient(hwnd, TME_LEAVE | TME_HOVER);
        } else if next != 0 && old == 0 {
            track_nonclient(hwnd, TME_LEAVE);
        }
    }
    for (r, code) in layout.controls {
        if code != 0 && (code == old || code == next) {
            InvalidateRect(hwnd, &r, 0);
        }
    }
}

pub(super) unsafe fn press(hwnd: HWND, state: &Host, layout: &ui::Layout, code: u32) {
    state.preview.cancel(hwnd);
    state.press.set(None);
    state.caption_pressed.set(code);
    highlight(hwnd, state, layout, 0);
    state.transitions.clear_caption_hover(hwnd, layout);
    highlight(hwnd, state, layout, code);
    SetCapture(hwnd);
}

pub(super) unsafe fn cancel(hwnd: HWND, state: &Host, layout: &ui::Layout) {
    highlight(hwnd, state, layout, 0);
    state.caption_pressed.set(0);
}

pub(super) unsafe fn release(hwnd: HWND, state: &Host, layout: &ui::Layout, code: u32) {
    let down = state.caption_pressed.get();
    cancel(hwnd, state, layout);
    if GetCapture() == hwnd {
        ReleaseCapture();
    }
    if code != down {
        return;
    }
    let command = match code {
        HTMINBUTTON => SC_MINIMIZE,
        HTMAXBUTTON if IsZoomed(hwnd) != 0 => SC_RESTORE,
        HTMAXBUTTON => SC_MAXIMIZE,
        HTCLOSE => SC_CLOSE,
        _ => return,
    };
    // SC_CLOSE still travels through the application's normal WM_CLOSE path.
    PostMessageW(hwnd, WM_SYSCOMMAND, command as usize, 0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resize_band_uses_each_axis_and_preserves_interior_caption_hits() {
        let client = RECT {
            right: 720,
            bottom: 480,
            ..Default::default()
        };
        let frame = SIZE { cx: 14, cy: 16 };
        let gutter = resize_gutter(144);
        for (x, y, expected) in [
            (13, 15, Some(HTTOPLEFT)),
            (14, 15, Some(HTTOP)),
            (705, 15, Some(HTTOP)),
            (706, 15, Some(HTTOPRIGHT)),
            (650, 16, None),
            (5, 240, Some(HTLEFT)),
            (6, 240, None),
            (713, 240, None),
            (714, 240, Some(HTRIGHT)),
            (360, 473, None),
            (0, 473, Some(HTBOTTOMLEFT)),
            (13, 474, Some(HTBOTTOMLEFT)),
            (14, 474, Some(HTBOTTOM)),
            (360, 479, Some(HTBOTTOM)),
            (706, 479, Some(HTBOTTOMRIGHT)),
            (719, 473, Some(HTBOTTOMRIGHT)),
        ] {
            assert_eq!(resize_hit(client, POINT { x, y }, frame, gutter), expected);
        }
    }

    #[test]
    fn resize_gutter_scales_with_monitor_dpi() {
        for (dpi, gutter) in [(96, 4), (120, 5), (144, 6), (192, 8)] {
            assert_eq!(resize_gutter(dpi), gutter);
        }
    }

    #[test]
    fn small_client_keeps_resize_edges_from_overlapping() {
        let client = RECT {
            right: 9,
            bottom: 9,
            ..Default::default()
        };
        let frame = SIZE { cx: 14, cy: 16 };
        let gutter = resize_gutter(192);
        assert_eq!(
            resize_hit(client, POINT { x: 3, y: 3 }, frame, gutter),
            Some(HTTOPLEFT)
        );
        assert_eq!(
            resize_hit(client, POINT { x: 4, y: 3 }, frame, gutter),
            Some(HTTOP)
        );
        assert_eq!(
            resize_hit(client, POINT { x: 5, y: 3 }, frame, gutter),
            Some(HTTOPRIGHT)
        );
        assert_eq!(
            resize_hit(client, POINT { x: 4, y: 4 }, frame, gutter),
            None
        );
        assert_eq!(
            resize_hit(client, POINT { x: 4, y: 5 }, frame, gutter),
            Some(HTBOTTOM)
        );
    }

    #[test]
    fn window_contains_only_its_own_pixels_on_a_negative_origin_monitor() {
        let window = RECT {
            left: -900,
            top: -700,
            right: -180,
            bottom: -220,
        };
        assert!(contains(window, POINT { x: -900, y: -700 }));
        assert!(contains(window, POINT { x: -181, y: -221 }));
        assert!(!contains(window, POINT { x: -901, y: -700 }));
        assert!(!contains(window, POINT { x: -900, y: -701 }));
        assert!(!contains(window, POINT { x: -180, y: -221 }));
        assert!(!contains(window, POINT { x: -181, y: -220 }));
    }
}
