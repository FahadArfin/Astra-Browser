//! Inline actions in Settings cards retain their native button input and accessibility.

use super::layout::px;
use std::{mem::size_of, ptr::null};
use ui::theme::Theme;
use windows_sys::Win32::{
    Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::Gdi::*,
    UI::{
        Controls::{
            DRAWITEMSTRUCT, ODS_DISABLED, ODS_FOCUS, ODS_HOTLIGHT, ODS_NOFOCUSRECT, ODS_SELECTED,
            ODT_BUTTON, WM_MOUSELEAVE,
        },
        Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT},
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

const IDS: [u32; 12] = [143, 144, 145, 800, 801, 802, 803, 804, 805, 806, 807, 808];

pub(super) unsafe fn install(dialog: HWND) {
    for id in IDS {
        let button = GetDlgItem(dialog, id as i32);
        if !button.is_null() {
            SetWindowSubclass(button, Some(row_proc), 0, 0);
        }
    }
}

unsafe extern "system" fn row_proc(
    hwnd: HWND,
    message: u32,
    wp: WPARAM,
    lp: LPARAM,
    subclass: usize,
    tracking: usize,
) -> LRESULT {
    match message {
        WM_NCDESTROY => {
            RemoveWindowSubclass(hwnd, Some(row_proc), subclass);
        }
        WM_MOUSEMOVE if tracking == 0 => {
            let mut event = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            if TrackMouseEvent(&mut event) != 0 {
                SetWindowSubclass(hwnd, Some(row_proc), subclass, 1);
            }
            InvalidateRect(hwnd, null(), 0);
        }
        WM_MOUSELEAVE => {
            SetWindowSubclass(hwnd, Some(row_proc), subclass, 0);
            InvalidateRect(hwnd, null(), 0);
        }
        WM_CAPTURECHANGED | WM_UPDATEUISTATE | WM_ENABLE => {
            InvalidateRect(hwnd, null(), 0);
        }
        _ => {}
    }
    DefSubclassProc(hwnd, message, wp, lp)
}

pub(super) unsafe fn draw(item: &DRAWITEMSTRUCT, theme: Theme, dpi: u32) -> bool {
    if item.CtlType != ODT_BUTTON || !IDS.contains(&item.CtlID) {
        return false;
    }
    let dc = item.hDC;
    let row = item.rcItem;
    if dc.is_null() || row.right <= row.left || row.bottom <= row.top {
        return true;
    }
    let saved = SaveDC(dc);
    if saved == 0 {
        return true;
    }
    IntersectClipRect(dc, row.left, row.top, row.right, row.bottom);

    let scale = |dip| px(dip, dpi);
    let button = item.hwndItem;
    let state = item.itemState;
    let enabled = state & ODS_DISABLED == 0;
    let pressed = enabled && state & ODS_SELECTED != 0;
    let mut cursor = POINT::default();
    // Owner-drawn buttons do not always report ODS_HOTLIGHT.
    let hot = enabled
        && (state & ODS_HOTLIGHT != 0
            || (GetCursorPos(&mut cursor) != 0 && WindowFromPoint(cursor) == button));
    let (background, ink) = if !enabled {
        (
            theme.surface,
            if theme.high {
                GetSysColor(COLOR_GRAYTEXT)
            } else {
                theme.muted
            },
        )
    } else if pressed {
        (theme.selected, theme.selected_text)
    } else if hot {
        (theme.hover, theme.hover_text)
    } else {
        (theme.surface, theme.text)
    };

    let brush = GetStockObject(DC_BRUSH);
    SetDCBrushColor(dc, theme.surface);
    FillRect(dc, &row, brush);
    let face = RECT {
        left: row.left + scale(2),
        top: row.top + scale(2),
        right: row.right - scale(2),
        bottom: row.bottom - scale(2),
    };
    if (hot || pressed) && face.right > face.left && face.bottom > face.top {
        SetDCBrushColor(dc, background);
        if theme.high {
            FillRect(dc, &face, brush);
        } else {
            SelectObject(dc, brush);
            SelectObject(dc, GetStockObject(NULL_PEN));
            let diameter = scale(12);
            RoundRect(
                dc,
                face.left,
                face.top,
                face.right,
                face.bottom,
                diameter,
                diameter,
            );
        }
    }

    let width = row.right - row.left;
    let height = row.bottom - row.top;
    if width >= scale(100) && height >= scale(24) {
        let icon = Outline {
            dc,
            x: row.left + scale(20),
            y: row.top + (height - scale(16)) / 2,
            dpi,
        };
        icon.with_pen(ink, || icon.paint(item.CtlID));
        let chevron = Outline {
            dc,
            x: row.right - scale(25),
            y: row.top + (height - scale(10)) / 2,
            dpi,
        };
        let cue = if theme.high || !enabled {
            ink
        } else {
            theme.muted
        };
        chevron.with_pen(cue, || chevron.line([(0, 0), (5, 5), (0, 10)]));
        draw_label(
            dc,
            button,
            RECT {
                left: row.left + scale(48),
                right: chevron.x - scale(10),
                ..row
            },
            ink,
        );
    }
    if enabled && state & (ODS_FOCUS | ODS_NOFOCUSRECT) == ODS_FOCUS {
        SetBkColor(dc, background);
        DrawFocusRect(dc, &face);
    }
    RestoreDC(dc, saved);
    true
}

unsafe fn draw_label(dc: HDC, button: HWND, mut bounds: RECT, ink: COLORREF) {
    let Some(capacity) = GetWindowTextLengthW(button).checked_add(1) else {
        return;
    };
    if capacity <= 1 {
        return;
    }
    let mut caption = vec![0; capacity as usize];
    let length = GetWindowTextW(button, caption.as_mut_ptr(), capacity);
    if length <= 0 {
        return;
    }
    let font = SendMessageW(button, WM_GETFONT, 0, 0) as HFONT;
    if !font.is_null() {
        SelectObject(dc, font);
    }
    SetTextColor(dc, ink);
    SetBkMode(dc, TRANSPARENT as i32);
    ui::text::label(
        dc,
        &caption[..length as usize],
        &mut bounds,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
    );
}

// Each outline is drawn on the same 16-DIP grid as the Settings navigation icons.
struct Outline {
    dc: HDC,
    x: i32,
    y: i32,
    dpi: u32,
}

impl Outline {
    unsafe fn with_pen(&self, ink: COLORREF, draw: impl FnOnce()) {
        let pen = CreatePen(PS_SOLID, px(1, self.dpi).max(1), ink);
        if pen.is_null() {
            return;
        }
        let old_pen = SelectObject(self.dc, pen);
        let old_brush = SelectObject(self.dc, GetStockObject(NULL_BRUSH));
        draw();
        SelectObject(self.dc, old_brush);
        SelectObject(self.dc, old_pen);
        DeleteObject(pen);
    }

    fn point(&self, (x, y): (i32, i32)) -> POINT {
        POINT {
            x: self.x + px(x, self.dpi),
            y: self.y + px(y, self.dpi),
        }
    }

    unsafe fn line<const N: usize>(&self, points: [(i32, i32); N]) {
        let points = points.map(|point| self.point(point));
        Polyline(self.dc, points.as_ptr(), N as i32);
    }

    unsafe fn oval(&self, top_left: (i32, i32), bottom_right: (i32, i32)) {
        let a = self.point(top_left);
        let b = self.point(bottom_right);
        Ellipse(self.dc, a.x, a.y, b.x, b.y);
    }

    unsafe fn paint(&self, id: u32) {
        match id {
            143 => {
                // Puzzle piece
                self.line([
                    (2, 5),
                    (6, 5),
                    (6, 3),
                    (7, 1),
                    (9, 1),
                    (10, 3),
                    (10, 5),
                    (14, 5),
                    (14, 9),
                    (12, 9),
                    (11, 10),
                    (11, 12),
                    (12, 13),
                    (14, 13),
                    (14, 15),
                    (2, 15),
                    (2, 12),
                    (4, 12),
                    (5, 11),
                    (5, 9),
                    (4, 8),
                    (2, 8),
                    (2, 5),
                ]);
            }
            144 => {
                // Trash can
                self.line([(2, 4), (14, 4)]);
                self.line([(6, 4), (6, 1), (10, 1), (10, 4)]);
                self.line([(4, 4), (5, 15), (11, 15), (12, 4)]);
                self.line([(7, 7), (7, 12)]);
                self.line([(9, 7), (9, 12)]);
            }
            145 => {
                // Privacy shield
                self.line([
                    (2, 4),
                    (8, 1),
                    (14, 4),
                    (13, 10),
                    (11, 13),
                    (8, 15),
                    (5, 13),
                    (3, 10),
                    (2, 4),
                ]);
                self.line([(5, 8), (7, 10), (11, 6)]);
            }
            800 => {
                // Profile
                self.oval((5, 1), (12, 8));
                self.line([
                    (2, 14),
                    (3, 11),
                    (6, 9),
                    (10, 9),
                    (13, 11),
                    (14, 14),
                    (2, 14),
                ]);
            }
            801 => {
                // Import arrow into a tray
                self.line([(9, 3), (14, 3), (14, 14), (2, 14), (2, 11)]);
                self.line([(1, 7), (10, 7)]);
                self.line([(7, 4), (10, 7), (7, 10)]);
            }
            802 => {
                // Key
                self.oval((1, 1), (9, 9));
                self.line([(7, 7), (15, 15)]);
                self.line([(12, 12), (14, 10)]);
                self.line([(14, 14), (16, 12)]);
            }
            803 => {
                // Download
                self.line([(8, 1), (8, 11)]);
                self.line([(4, 7), (8, 11), (12, 7)]);
                self.line([(2, 11), (2, 14), (14, 14), (14, 11)]);
            }
            804 => {
                // Folder
                self.line([(1, 13), (1, 3), (6, 3), (8, 5), (15, 5), (15, 13), (1, 13)]);
            }
            805 => {
                // Zoom
                self.oval((1, 1), (12, 12));
                self.line([(10, 10), (15, 15)]);
                self.line([(4, 6), (9, 6)]);
                self.line([(6, 4), (6, 9)]);
            }
            806 => {
                // Keyboard
                self.line([(1, 4), (15, 4), (15, 13), (1, 13), (1, 4)]);
                self.line([(4, 7), (5, 7)]);
                self.line([(8, 7), (9, 7)]);
                self.line([(11, 7), (12, 7)]);
                self.line([(5, 10), (11, 10)]);
            }
            807 => {
                // Information
                self.oval((1, 1), (16, 16));
                self.line([(8, 5), (8, 6)]);
                self.line([(8, 8), (8, 12)]);
            }
            808 => {
                // Help
                self.oval((1, 1), (16, 16));
                self.line([(6, 6), (7, 4), (9, 4), (10, 5), (10, 7), (8, 9), (8, 10)]);
                self.line([(8, 12), (8, 13)]);
            }
            _ => {}
        }
    }
}
