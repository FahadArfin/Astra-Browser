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
    // Both forms of WM_NCCALCSIZE start with the proposed window rectangle.
    // Retain native side and bottom insets. A maximized window extends beyond
    // the work area by the size of the invisible resize frame on all sides.
    let rect = lp as *mut RECT;
    let top = (*rect).top;
    DefWindowProcW(hwnd, WM_NCCALCSIZE, wp, lp);
    let extra = if IsZoomed(hwnd) != 0 {
        resize_frame(GetDpiForWindow(hwnd)).cy
    } else {
        0
    };
    (*rect).top = (top + extra).min((*rect).bottom);
    0
}

fn contains(rect: RECT, at: POINT) -> bool {
    (rect.left..rect.right).contains(&at.x) && (rect.top..rect.bottom).contains(&at.y)
}

fn resize_hit(client: RECT, at: POINT, frame: SIZE) -> Option<u32> {
    // The side and bottom borders are outside the client rectangle. Only
    // the top border occupies client pixels because the title row starts there.
    let height = client.bottom - client.top;
    let edges = if at.y < client.top + frame.cy.min(height / 2) {
        [HTTOPLEFT, HTTOP, HTTOPRIGHT]
    } else if at.y >= client.bottom {
        [HTBOTTOMLEFT, HTBOTTOM, HTBOTTOMRIGHT]
    } else if at.x < client.left {
        return Some(HTLEFT);
    } else if at.x >= client.right {
        return Some(HTRIGHT);
    } else {
        return None;
    };
    let corner = frame.cx.min((client.right - client.left) / 2);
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
    let dpi = GetDpiForWindow(hwnd);
    if IsZoomed(hwnd) == 0 {
        if let Some(hit) = resize_hit(client, at, resize_frame(dpi)) {
            return hit;
        }
    }
    if !contains(client, at) {
        return HTNOWHERE;
    }
    // The close button ends at the client width used for this layout.
    // Reject targets until either the resize preview or full layout catches up.
    let (close, _) = layout.controls[2];
    if close.right != client.right || layout_dpi != dpi {
        return HTCLIENT;
    }
    let hit = layout.frame_hit(at.x, at.y);
    if hit == HTMAXBUTTON && GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_MAXIMIZEBOX == 0 {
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
    highlight(hwnd, state, layout, 0);
    state.caption_pressed.set(code);
    highlight(hwnd, state, layout, code);
    SetCapture(hwnd);
}

pub(super) unsafe fn release(hwnd: HWND, state: &Host, layout: &ui::Layout, code: u32) {
    let down = state.caption_pressed.replace(0);
    highlight(hwnd, state, layout, 0);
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
        for (x, y, expected) in [
            (13, 15, Some(HTTOPLEFT)),
            (14, 15, Some(HTTOP)),
            (705, 15, Some(HTTOP)),
            (706, 15, Some(HTTOPRIGHT)),
            (650, 16, None),
            (-1, 240, Some(HTLEFT)),
            (720, 240, Some(HTRIGHT)),
            (-1, 480, Some(HTBOTTOMLEFT)),
            (360, 480, Some(HTBOTTOM)),
            (720, 480, Some(HTBOTTOMRIGHT)),
        ] {
            assert_eq!(resize_hit(client, POINT { x, y }, frame), expected);
        }
    }

    #[test]
    fn small_client_keeps_resize_edges_from_overlapping() {
        let client = RECT {
            right: 9,
            bottom: 8,
            ..Default::default()
        };
        let frame = SIZE { cx: 14, cy: 16 };
        assert_eq!(
            resize_hit(client, POINT { x: 3, y: 3 }, frame),
            Some(HTTOPLEFT)
        );
        assert_eq!(resize_hit(client, POINT { x: 4, y: 3 }, frame), Some(HTTOP));
        assert_eq!(
            resize_hit(client, POINT { x: 5, y: 3 }, frame),
            Some(HTTOPRIGHT)
        );
        assert_eq!(resize_hit(client, POINT { x: 4, y: 4 }, frame), None);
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
