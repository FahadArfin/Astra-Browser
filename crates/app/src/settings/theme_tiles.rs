//! Native theme radios painted as one segmented control.

use super::{layout::px, send, THEME};
use std::{mem::size_of, ptr::null};
use ui::theme::Theme;
use windows_sys::Win32::{
    Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM},
    Graphics::Gdi::*,
    UI::{
        Controls::{
            BST_CHECKED, BST_UNCHECKED, CDDS_PREPAINT, CDRF_SKIPDEFAULT, NMCUSTOMDRAW, NMHDR,
            NM_CUSTOMDRAW, WM_MOUSELEAVE,
        },
        HiDpi::GetDpiForWindow,
        Input::KeyboardAndMouse::{
            GetFocus, IsWindowEnabled, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
            VK_DOWN, VK_LEFT, VK_RIGHT, VK_UP,
        },
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

pub(super) const CHOICES: &[(u16, &str); 3] = &[(166, "System"), (167, "Light"), (168, "Dark")];

fn index(id: u16) -> Option<usize> {
    CHOICES.iter().position(|&(choice, _)| choice == id)
}

pub(super) fn is_tile(id: u16) -> bool {
    index(id).is_some()
}

unsafe fn selection(hwnd: HWND) -> usize {
    usize::try_from(send(hwnd, THEME, CB_GETCURSEL, 0, 0))
        .ok()
        .filter(|&selected| selected < CHOICES.len())
        .unwrap_or_default()
}

pub(super) unsafe fn focus_field(hwnd: HWND) -> u16 {
    let id = CHOICES[selection(hwnd)].0;
    let radio = GetDlgItem(hwnd, i32::from(id));
    if !radio.is_null() && IsWindowVisible(radio) != 0 {
        id
    } else {
        THEME
    }
}

pub(super) unsafe fn install(hwnd: HWND) {
    SetWindowSubclass(hwnd, Some(dialog_proc), 0, 0);
    for (index, &(id, _)) in CHOICES.iter().enumerate() {
        let radio = GetDlgItem(hwnd, i32::from(id));
        if !radio.is_null() {
            SetWindowSubclass(radio, Some(radio_proc), 0, index);
        }
    }
    refresh(hwnd);
}

pub(super) unsafe fn refresh(hwnd: HWND) {
    let selected = selection(hwnd);
    for (index, &(id, _)) in CHOICES.iter().enumerate() {
        let radio = GetDlgItem(hwnd, i32::from(id));
        if radio.is_null() {
            continue;
        }
        let value = if selected == index {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        if SendMessageW(radio, BM_GETCHECK, 0, 0) as u32 != value {
            SendMessageW(radio, BM_SETCHECK, value as WPARAM, 0);
        }
        InvalidateRect(radio, null(), 0);
    }
}

pub(super) unsafe fn command(hwnd: HWND, id: u16, code: u16) -> bool {
    let Some(index) = index(id).filter(|_| u32::from(code) == BN_CLICKED) else {
        return false;
    };
    if index != selection(hwnd) && send(hwnd, THEME, CB_SETCURSEL, index, 0) != CB_ERR as isize {
        refresh(hwnd);
        // Feed the ordinary appearance edit path, including persistence and
        // theme refresh in the owning frame and other Settings tabs.
        PostMessageW(
            hwnd,
            WM_COMMAND,
            usize::from(THEME) | (CBN_SELCHANGE as usize) << 16,
            GetDlgItem(hwnd, i32::from(THEME)) as LPARAM,
        );
    }
    true
}

// A button can ask for custom drawing when it updates its pressed state as
// well as during WM_PAINT. Keep both paths on the same painting code.
unsafe extern "system" fn dialog_proc(
    hwnd: HWND,
    message: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    if message == WM_NCDESTROY {
        RemoveWindowSubclass(hwnd, Some(dialog_proc), id);
    }
    if message == WM_NOTIFY && lp != 0 {
        let header = &*(lp as *const NMHDR);
        if header.code == NM_CUSTOMDRAW {
            if let Some(&(_, _, rgb)) = super::ACCENTS
                .iter()
                .find(|&&(id, _, _)| usize::from(id) == header.idFrom)
            {
                if crate::color_swatch::draw_theme(&*(lp as *const NMCUSTOMDRAW), rgb) {
                    return CDRF_SKIPDEFAULT as LRESULT;
                }
            }
        }
        if let Some(index) = index(header.idFrom as u16).filter(|_| header.code == NM_CUSTOMDRAW) {
            let theme = Theme::for_window(hwnd);
            let draw = &*(lp as *const NMCUSTOMDRAW);
            if !theme.high && draw.dwDrawStage == CDDS_PREPAINT {
                paint(header.hwndFrom, draw.hdc, theme, index);
                return CDRF_SKIPDEFAULT as LRESULT;
            }
        }
    }
    DefSubclassProc(hwnd, message, wp, lp)
}

unsafe extern "system" fn radio_proc(
    hwnd: HWND,
    message: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    index: usize,
) -> LRESULT {
    match message {
        WM_NCDESTROY => {
            RemoveWindowSubclass(hwnd, Some(radio_proc), id);
            return DefSubclassProc(hwnd, message, wp, lp);
        }
        WM_GETDLGCODE => {
            return DefSubclassProc(hwnd, message, wp, lp) | DLGC_WANTARROWS as LRESULT;
        }
        WM_KEYDOWN => {
            let offset = match wp as u16 {
                VK_LEFT | VK_UP => CHOICES.len() - 1,
                VK_RIGHT | VK_DOWN => 1,
                _ => 0,
            };
            if offset != 0 {
                let radio = GetDlgItem(
                    GetParent(hwnd),
                    i32::from(CHOICES[(index + offset) % CHOICES.len()].0),
                );
                if !radio.is_null() && IsWindowVisible(radio) != 0 && IsWindowEnabled(radio) != 0 {
                    SetFocus(radio);
                    SendMessageW(radio, BM_CLICK, 0, 0);
                }
                return 0;
            }
        }
        WM_ERASEBKGND | WM_PAINT | WM_PRINTCLIENT => {
            let theme = Theme::for_window(hwnd);
            if !theme.high {
                if message == WM_ERASEBKGND {
                    return 1;
                }
                if message == WM_PRINTCLIENT {
                    paint(hwnd, wp as HDC, theme, index);
                } else {
                    let mut state = PAINTSTRUCT::default();
                    paint(hwnd, BeginPaint(hwnd, &mut state), theme, index);
                    EndPaint(hwnd, &state);
                }
                return 0;
            }
        }
        WM_MOUSEMOVE => {
            TrackMouseEvent(&mut TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            });
        }
        _ => {}
    }
    let result = DefSubclassProc(hwnd, message, wp, lp);
    if matches!(
        message,
        BM_SETCHECK
            | BM_SETSTATE
            | WM_MOUSEMOVE
            | WM_MOUSELEAVE
            | WM_SETFOCUS
            | WM_KILLFOCUS
            | WM_CAPTURECHANGED
            | WM_ENABLE
            | WM_SIZE
            | WM_UPDATEUISTATE
    ) {
        InvalidateRect(hwnd, null(), 0);
    }
    result
}

fn inset(bounds: RECT, x: i32, y: i32) -> RECT {
    RECT {
        left: bounds.left + x,
        top: bounds.top + y,
        right: bounds.right - x,
        bottom: bounds.bottom - y,
    }
}

fn tint(base: COLORREF, color: COLORREF, amount: u32) -> COLORREF {
    let channel = |shift: u32| {
        let base = (base >> shift) & 255;
        let color = (color >> shift) & 255;
        ((base * (100 - amount) + color * amount + 50) / 100) << shift
    };
    channel(0) | channel(8) | channel(16)
}

unsafe fn rounded(dc: HDC, bounds: RECT, diameter: i32, color: COLORREF, edge: COLORREF) {
    let stroke = (color != edge).then_some((edge, 1.0));
    if ui::vector::rounded(dc, bounds, diameter as f32 / 2.0, color, stroke) {
        return;
    }
    SetDCBrushColor(dc, color);
    SetDCPenColor(dc, edge);
    RoundRect(
        dc,
        bounds.left,
        bounds.top,
        bounds.right,
        bounds.bottom,
        diameter,
        diameter,
    );
}

unsafe fn paint(hwnd: HWND, dc: HDC, theme: Theme, index: usize) {
    let mut bounds = RECT::default();
    if dc.is_null() || GetClientRect(hwnd, &mut bounds) == 0 {
        return;
    }
    let dpi = GetDpiForWindow(hwnd);
    let scale = |dip| px(dip, dpi);
    if bounds.right < scale(26) || bounds.bottom < scale(24) {
        return;
    }
    let saved = SaveDC(dc);
    if saved == 0 {
        return;
    }
    IntersectClipRect(dc, bounds.left, bounds.top, bounds.right, bounds.bottom);
    SelectObject(dc, GetStockObject(DC_BRUSH));
    SelectObject(dc, GetStockObject(DC_PEN));

    SetDCBrushColor(dc, theme.surface);
    FillRect(dc, &bounds, GetStockObject(DC_BRUSH));

    let edge = tint(theme.surface, theme.edge, 65);
    let track = tint(theme.surface, theme.text, if theme.dark { 5 } else { 7 });
    let rail = inset(bounds, 0, scale(3));
    let diameter = scale(16);
    // Extend past the shared edges and let each radio's client clip the track.
    // Only the first and last radios paint rounded outer corners.
    rounded(
        dc,
        RECT {
            left: if index == 0 {
                rail.left
            } else {
                rail.left - diameter
            },
            right: if index + 1 == CHOICES.len() {
                rail.right
            } else {
                rail.right + diameter
            },
            ..rail
        },
        diameter,
        track,
        edge,
    );

    let enabled = IsWindowEnabled(hwnd) != 0;
    let checked = SendMessageW(hwnd, BM_GETCHECK, 0, 0) as u32 == BST_CHECKED;
    let pressed = enabled && SendMessageW(hwnd, BM_GETSTATE, 0, 0) as u32 & BST_PUSHED != 0;
    let mut cursor = POINT::default();
    let hot = enabled && GetCursorPos(&mut cursor) != 0 && WindowFromPoint(cursor) == hwnd;
    let face = inset(rail, scale(3), scale(3));
    let surface = if checked {
        let checked_fill = if theme.dark {
            tint(track, theme.text, 16)
        } else {
            theme.surface
        };
        tint(checked_fill, theme.text, if pressed { 8 } else { 0 })
    } else if pressed || hot {
        tint(track, theme.text, if pressed { 12 } else { 7 })
    } else {
        track
    };
    if checked || pressed || hot {
        let outline = if checked {
            tint(surface, theme.edge, if theme.dark { 18 } else { 45 })
        } else {
            surface
        };
        rounded(dc, face, scale(11), surface, outline);
    }

    let font = SendMessageW(hwnd, WM_GETFONT, 0, 0) as HFONT;
    if !font.is_null() {
        SelectObject(dc, font);
    }
    let text = CHOICES[index].1.encode_utf16().collect::<Vec<_>>();
    let mut text_size = SIZE::default();
    GetTextExtentPoint32W(dc, text.as_ptr(), text.len() as i32, &mut text_size);
    let padding = scale(4);
    let icon_width = scale(14);
    let text_space = bounds.right - 2 * padding - icon_width;
    let gap = (text_space - text_size.cx).clamp(scale(2), scale(6));
    let text_width = text_size.cx.min(text_space - gap);
    let icon = POINT {
        x: (bounds.right - icon_width - gap - text_width) / 2,
        y: (bounds.bottom - icon_width) / 2,
    };
    let mut label = RECT {
        left: icon.x + icon_width + gap,
        right: bounds.right - padding,
        ..bounds
    };
    let ink = if enabled { theme.text } else { theme.muted };
    let glyph_ink = if enabled && !checked {
        tint(theme.muted, theme.text, 28)
    } else {
        ink
    };
    paint_icon(dc, index, icon, dpi, glyph_ink);
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, ink);
    ui::text::label(
        dc,
        &text,
        &mut label,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
    );

    let focused = enabled
        && GetFocus() == hwnd
        && SendMessageW(hwnd, WM_QUERYUISTATE, 0, 0) as u32 & UISF_HIDEFOCUS == 0;
    if focused {
        SetBkColor(dc, surface);
        DrawFocusRect(dc, &inset(face, scale(2), scale(2)));
    }
    RestoreDC(dc, saved);
}

unsafe fn paint_icon(dc: HDC, index: usize, origin: POINT, dpi: u32, ink: COLORREF) {
    use super::visual::{outline_ellipse, stroke};

    let point = |(x, y)| (origin.x + px(x, dpi), origin.y + px(y, dpi));
    let bounds = |a, b| {
        let (left, top) = point(a);
        let (right, bottom) = point(b);
        RECT {
            left,
            top,
            right,
            bottom,
        }
    };
    let width = px(1, dpi).max(1);
    match index {
        0 => {
            let screen = bounds((1, 2), (14, 11));
            let diameter = px(3, dpi);
            if !ui::vector::rounded_outline(dc, screen, diameter as f32 / 2.0, ink, width as f32) {
                let pen = CreatePen(PS_SOLID, width, ink);
                if !pen.is_null() {
                    let old_pen = SelectObject(dc, pen);
                    let old_brush = SelectObject(dc, GetStockObject(NULL_BRUSH));
                    RoundRect(
                        dc,
                        screen.left,
                        screen.top,
                        screen.right,
                        screen.bottom,
                        diameter,
                        diameter,
                    );
                    SelectObject(dc, old_brush);
                    SelectObject(dc, old_pen);
                    DeleteObject(pen);
                }
            }
            stroke(dc, &[(7, 10), (7, 13)].map(point), ink, width);
            stroke(dc, &[(4, 13), (10, 13)].map(point), ink, width);
        }
        1 => {
            outline_ellipse(dc, bounds((4, 4), (11, 11)), ink, width);
            let rays = [
                [(7, 0), (7, 2)],
                [(7, 12), (7, 14)],
                [(0, 7), (2, 7)],
                [(12, 7), (14, 7)],
                [(2, 2), (3, 3)],
                [(11, 11), (12, 12)],
                [(2, 12), (3, 11)],
                [(11, 3), (12, 2)],
            ];
            for ray in rays {
                stroke(dc, &ray.map(point), ink, width);
            }
        }
        _ => {
            let crescent = [
                (7, 1),
                (3, 1),
                (1, 4),
                (1, 7),
                (1, 11),
                (4, 13),
                (7, 13),
                (10, 13),
                (13, 11),
                (13, 8),
                (11, 10),
                (8, 9),
                (6, 7),
                (5, 5),
                (5, 3),
                (7, 1),
            ]
            .map(|at| {
                let (x, y) = point(at);
                POINT { x, y }
            });
            let pen = CreatePen(PS_SOLID, width, ink);
            if !pen.is_null() {
                let old_pen = SelectObject(dc, pen);
                PolyBezier(dc, crescent.as_ptr(), crescent.len() as u32);
                SelectObject(dc, old_pen);
                DeleteObject(pen);
            }
        }
    }
}
