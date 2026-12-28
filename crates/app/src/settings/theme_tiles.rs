//! Native theme radios with miniature Astra windows as their visual labels.

use super::{layout::px, send, THEME};
use std::{mem::size_of, ptr::null};
use ui::theme::Theme;
use windows_sys::Win32::{
    Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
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
// well as during WM_PAINT. Keep both paths on the same artwork.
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
                if crate::color_swatch::draw(&*(lp as *const NMCUSTOMDRAW), Some(rgb)) {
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

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
    RECT {
        left,
        top,
        right,
        bottom,
    }
}

fn inset(bounds: RECT, amount: i32) -> RECT {
    rect(
        bounds.left + amount,
        bounds.top + amount,
        bounds.right - amount,
        bounds.bottom - amount,
    )
}

const fn rgb(value: u32) -> COLORREF {
    value.swap_bytes() >> 8
}

fn tint(base: COLORREF, color: COLORREF, amount: u32) -> COLORREF {
    let channel = |shift: u32| {
        let base = (base >> shift) & 255u32;
        let color = (color >> shift) & 255u32;
        ((base * (100 - amount) + color * amount + 50) / 100) << shift
    };
    channel(0) | channel(8) | channel(16)
}

unsafe fn fill(dc: HDC, bounds: RECT, color: COLORREF) {
    SetDCBrushColor(dc, color);
    FillRect(dc, &bounds, GetStockObject(DC_BRUSH));
}

unsafe fn rounded(dc: HDC, bounds: RECT, diameter: i32, color: COLORREF, edge: COLORREF) {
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

unsafe fn circle(dc: HDC, center: POINT, diameter: i32, color: COLORREF, edge: COLORREF) {
    let left = center.x - diameter / 2;
    let top = center.y - diameter / 2;
    SetDCBrushColor(dc, color);
    SetDCPenColor(dc, edge);
    Ellipse(dc, left, top, left + diameter, top + diameter);
}

unsafe fn label(dc: HDC, mut bounds: RECT, color: COLORREF, text: &str) {
    let text: Vec<_> = text.encode_utf16().collect();
    SetTextColor(dc, color);
    DrawTextW(
        dc,
        text.as_ptr(),
        text.len() as i32,
        &mut bounds,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
    );
}

unsafe fn paint(hwnd: HWND, dc: HDC, theme: Theme, index: usize) {
    let mut bounds = RECT::default();
    if dc.is_null() || GetClientRect(hwnd, &mut bounds) == 0 {
        return;
    }
    let dpi = GetDpiForWindow(hwnd);
    let scale = |dip| px(dip, dpi);
    if bounds.right < scale(60) || bounds.bottom < scale(58) {
        return;
    }
    let saved = SaveDC(dc);
    if saved == 0 {
        return;
    }
    SelectObject(dc, GetStockObject(DC_BRUSH));
    SelectObject(dc, GetStockObject(DC_PEN));
    let enabled = IsWindowEnabled(hwnd) != 0;
    let checked = SendMessageW(hwnd, BM_GETCHECK, 0, 0) as u32 == BST_CHECKED;
    let pressed = SendMessageW(hwnd, BM_GETSTATE, 0, 0) as u32 & BST_PUSHED != 0;
    let mut cursor = POINT::default();
    let hot = enabled && GetCursorPos(&mut cursor) != 0 && WindowFromPoint(cursor) == hwnd;
    let focused = enabled
        && GetFocus() == hwnd
        && SendMessageW(hwnd, WM_QUERYUISTATE, 0, 0) as u32 & UISF_HIDEFOCUS == 0;
    let surface = if checked {
        theme.selected
    } else if pressed {
        tint(theme.hover, theme.primary, 12)
    } else if hot {
        theme.hover
    } else {
        theme.field
    };
    let edge = if checked {
        theme.primary
    } else if hot || pressed {
        tint(theme.edge, theme.primary, 45)
    } else {
        theme.edge
    };

    fill(dc, bounds, theme.surface);
    rounded(
        dc,
        bounds,
        scale(16),
        if checked { edge } else { surface },
        edge,
    );
    if checked {
        rounded(dc, inset(bounds, scale(2)), scale(13), surface, surface);
    }

    let preview = rect(
        scale(8),
        scale(8),
        bounds.right - scale(8),
        bounds.bottom - scale(43),
    );
    paint_preview(dc, preview, scale(11), index, theme.accent);

    let label_left = scale(12);
    let label_right = bounds.right - scale(36);
    let label_top = preview.bottom + scale(4);
    let label_bottom = bounds.bottom - scale(3);
    let show_hint = index == 0 && bounds.right >= scale(155);
    let main = if show_hint {
        rect(label_left, label_top, label_right, label_top + scale(18))
    } else {
        rect(label_left, label_top, label_right, label_bottom)
    };
    let font = SendMessageW(hwnd, WM_GETFONT, 0, 0) as HFONT;
    if !font.is_null() {
        SelectObject(dc, font);
    }
    SetBkMode(dc, TRANSPARENT as i32);
    label(
        dc,
        main,
        if enabled { theme.text } else { theme.muted },
        CHOICES[index].1,
    );
    if show_hint {
        label(
            dc,
            rect(label_left, main.bottom, label_right, label_bottom),
            theme.muted,
            "Follows Windows",
        );
    }

    let check = POINT {
        x: bounds.right - scale(20),
        y: (label_top + label_bottom) / 2,
    };
    let badge = if checked { theme.primary } else { surface };
    circle(
        dc,
        check,
        scale(17),
        badge,
        if checked { badge } else { theme.muted },
    );
    if checked {
        let pen = CreatePen(PS_SOLID, scale(2), theme.primary_text);
        if !pen.is_null() {
            let old = SelectObject(dc, pen);
            let points = [
                POINT {
                    x: check.x - scale(4),
                    y: check.y,
                },
                POINT {
                    x: check.x - scale(1),
                    y: check.y + scale(3),
                },
                POINT {
                    x: check.x + scale(5),
                    y: check.y - scale(3),
                },
            ];
            Polyline(dc, points.as_ptr(), points.len() as i32);
            SelectObject(dc, old);
            DeleteObject(pen);
        }
    }
    if focused {
        SetTextColor(dc, theme.text);
        SetBkColor(dc, surface);
        DrawFocusRect(dc, &inset(bounds, scale(4)));
    }
    RestoreDC(dc, saved);
}

fn vertex(point: POINT, color: COLORREF) -> TRIVERTEX {
    TRIVERTEX {
        x: point.x,
        y: point.y,
        Red: ((color & 255) << 8) as u16,
        Green: (color & 0xff00) as u16,
        Blue: ((color >> 8) & 0xff00) as u16,
        Alpha: 0,
    }
}

unsafe fn gradient(dc: HDC, bounds: RECT, top: COLORREF, bottom: COLORREF) {
    let vertices = [
        vertex(
            POINT {
                x: bounds.left,
                y: bounds.top,
            },
            top,
        ),
        vertex(
            POINT {
                x: bounds.right,
                y: bounds.bottom,
            },
            bottom,
        ),
    ];
    let mesh = GRADIENT_RECT {
        UpperLeft: 0,
        LowerRight: 1,
    };
    if GdiGradientFill(
        dc,
        vertices.as_ptr(),
        2,
        (&mesh as *const GRADIENT_RECT).cast(),
        1,
        GRADIENT_FILL_RECT_V,
    ) == 0
    {
        fill(dc, bounds, tint(top, bottom, 50));
    }
}

/// Coordinates for the artwork are in percentages of its window, so the
/// mountains and chrome share a continuous horizon on all three cards.
struct Scene {
    dc: HDC,
    bounds: RECT,
}

impl Scene {
    fn point(&self, x: i32, y: i32) -> POINT {
        POINT {
            x: self.bounds.left + x * (self.bounds.right - self.bounds.left) / 100,
            y: self.bounds.top + y * (self.bounds.bottom - self.bounds.top) / 100,
        }
    }

    fn area(&self, x0: i32, y0: i32, x1: i32, y1: i32) -> RECT {
        let start = self.point(x0, y0);
        let end = self.point(x1, y1);
        rect(start.x, start.y, end.x, end.y)
    }

    fn height(&self, percent: i32) -> i32 {
        (percent * (self.bounds.bottom - self.bounds.top) / 100).max(1)
    }

    unsafe fn ridge<const N: usize>(&self, path: [(i32, i32); N], color: COLORREF) {
        let points = path.map(|(x, y)| self.point(x, y));
        SetDCBrushColor(self.dc, color);
        SetDCPenColor(self.dc, color);
        Polygon(self.dc, points.as_ptr(), N as i32);
    }

    unsafe fn stroke<const N: usize>(&self, path: [(i32, i32); N], color: COLORREF) {
        let points = path.map(|(x, y)| self.point(x, y));
        SetDCPenColor(self.dc, color);
        Polyline(self.dc, points.as_ptr(), N as i32);
    }

    unsafe fn pill(&self, x0: i32, y0: i32, x1: i32, y1: i32, color: COLORREF) {
        rounded(
            self.dc,
            self.area(x0, y0, x1, y1),
            self.height(y1 - y0),
            color,
            color,
        );
    }

    unsafe fn sky(&self, dark: bool) {
        let (top, horizon) = if dark {
            (rgb(0x1b2244), rgb(0x727dba))
        } else {
            (rgb(0xd0c3ed), rgb(0xffd3b0))
        };
        gradient(self.dc, self.area(0, 33, 100, 80), top, horizon);
        let orb = if dark {
            self.point(77, 47)
        } else {
            self.point(24, 47)
        };
        for (diameter, tone) in [(26, 21), (19, 37), (13, 60), (10, 100)] {
            let light = if dark { rgb(0xffecdf) } else { rgb(0xfff1cf) };
            let color = tint(tint(top, horizon, 33), light, tone);
            circle(self.dc, orb, self.height(diameter), color, color);
        }
        if dark {
            let sky = tint(tint(top, horizon, 30), rgb(0xffecdf), 37);
            circle(
                self.dc,
                POINT {
                    x: orb.x + self.height(3),
                    y: orb.y - self.height(3),
                },
                self.height(9),
                sky,
                sky,
            );
            for (x, y) in [
                (8, 45),
                (19, 51),
                (32, 42),
                (43, 50),
                (65, 40),
                (86, 52),
                (94, 42),
            ] {
                let star = self.point(x, y);
                SetPixelV(self.dc, star.x, star.y, rgb(0xdbddf4));
            }
        }
    }

    unsafe fn landscape(&self, dark: bool) {
        let [far, snow, middle, near, waterline, water, forest, glint] = if dark {
            [
                0x505781, 0x839acd, 0x393c67, 0x293252, 0x1c253b, 0x39466b, 0x181f35, 0x5a6590,
            ]
        } else {
            [
                0xa891b4, 0xffe0dc, 0x8c789e, 0x6a658a, 0x544e72, 0x8c81a1, 0x47465f, 0xb5a0b7,
            ]
        }
        .map(rgb);
        self.ridge(
            [
                (0, 76),
                (21, 65),
                (33, 68),
                (49, 49),
                (60, 61),
                (67, 57),
                (83, 75),
                (100, 69),
                (100, 84),
                (0, 84),
            ],
            far,
        );
        self.ridge(
            [
                (37, 64),
                (49, 49),
                (60, 61),
                (55, 59),
                (52, 61),
                (48, 56),
                (44, 62),
            ],
            snow,
        );
        self.ridge([(61, 63), (67, 57), (75, 66), (69, 64), (66, 61)], snow);
        self.ridge(
            [
                (0, 61),
                (12, 56),
                (20, 66),
                (27, 68),
                (38, 79),
                (63, 83),
                (84, 70),
                (100, 59),
                (100, 86),
                (0, 86),
            ],
            middle,
        );
        self.ridge(
            [
                (0, 71),
                (14, 69),
                (25, 76),
                (40, 84),
                (68, 84),
                (83, 78),
                (93, 72),
                (100, 74),
                (100, 100),
                (0, 100),
            ],
            near,
        );
        gradient(self.dc, self.area(0, 85, 100, 100), water, waterline);
        self.stroke([(39, 88), (68, 88)], glint);
        self.stroke([(26, 94), (54, 94)], glint);
        self.stroke([(58, 97), (77, 97)], glint);
        self.ridge([(0, 84), (13, 91), (24, 100), (0, 100)], forest);
        self.ridge([(100, 80), (89, 90), (76, 100), (100, 100)], forest);
        for (x, base, height) in [
            (3, 94, 15),
            (10, 97, 17),
            (17, 100, 10),
            (87, 100, 12),
            (93, 95, 18),
            (98, 92, 15),
        ] {
            self.ridge(
                [
                    (x, base - height),
                    (x + 1, base - 8),
                    (x + 3, base),
                    (x - 3, base),
                    (x - 1, base - 8),
                ],
                forest,
            );
        }
    }

    unsafe fn browser(&self, dark: bool, accent: COLORREF) {
        let [tray, bar, field, ink, line] = if dark {
            [0x171b30, 0x242940, 0x373f5e, 0xb3bcdb, 0x697394]
        } else {
            [0xe4deee, 0xfff8fc, 0xede7f1, 0x625977, 0xa79bb6]
        }
        .map(rgb);
        fill(self.dc, self.area(0, 0, 100, 16), tray);
        self.pill(5, 4, 43, 23, bar);
        self.compass(10, 10, 4, tint(ink, accent, 38));
        self.pill(15, 8, 30, 11, line);
        self.stroke([(37, 7), (39, 11)], ink);
        self.stroke([(37, 11), (39, 7)], ink);
        self.stroke([(46, 9), (51, 9)], ink);
        self.stroke([(49, 5), (49, 13)], ink);
        self.stroke([(80, 10), (83, 10)], ink);
        self.stroke([(87, 7), (90, 7), (90, 11), (87, 11), (87, 7)], ink);
        self.stroke([(94, 7), (96, 11)], ink);
        self.stroke([(94, 11), (96, 7)], ink);
        fill(self.dc, self.area(0, 16, 100, 35), bar);
        self.stroke([(7, 21), (4, 25), (7, 29)], ink);
        self.stroke([(4, 25), (10, 25)], ink);
        self.stroke([(13, 25), (18, 25), (16, 22)], line);
        self.pill(22, 20, 89, 31, field);
        self.pill(27, 24, 50, 27, line);
        for x in [93, 95, 97] {
            let p = self.point(x, 25);
            SetPixelV(self.dc, p.x, p.y, ink);
        }
        self.compass(50, 53, 9, if dark { rgb(0xbce0ff) } else { rgb(0x443762) });
        self.pill(27, 64, 73, 76, bar);
        self.pill(36, 69, 57, 72, line);
        let loupe = self.point(32, 69);
        circle(self.dc, loupe, self.height(5), bar, ink);
        self.stroke([(32, 70), (34, 73)], ink);
    }

    unsafe fn compass(&self, x: i32, y: i32, radius: i32, color: COLORREF) {
        let POINT { x, y } = self.point(x, y);
        let r = self.height(radius);
        let notch = (r / 4).max(1);
        let points = [
            POINT { x, y: y - r },
            POINT {
                x: x + notch,
                y: y - notch,
            },
            POINT { x: x + r, y },
            POINT {
                x: x + notch,
                y: y + notch,
            },
            POINT { x, y: y + r },
            POINT {
                x: x - notch,
                y: y + notch,
            },
            POINT { x: x - r, y },
            POINT {
                x: x - notch,
                y: y - notch,
            },
        ];
        SetDCBrushColor(self.dc, color);
        SetDCPenColor(self.dc, color);
        Polygon(self.dc, points.as_ptr(), points.len() as i32);
    }

    unsafe fn paint(&self, dark: bool, accent: COLORREF) {
        self.sky(dark);
        self.landscape(dark);
        self.browser(dark, accent);
    }
}

unsafe fn paint_preview(dc: HDC, bounds: RECT, radius: i32, index: usize, accent: COLORREF) {
    let saved = SaveDC(dc);
    if saved == 0 {
        return;
    }
    let corners = CreateRoundRectRgn(
        bounds.left,
        bounds.top,
        bounds.right,
        bounds.bottom,
        radius,
        radius,
    );
    if !corners.is_null() {
        ExtSelectClipRgn(dc, corners, RGN_AND);
        DeleteObject(corners);
    }
    let scene = Scene { dc, bounds };
    if index == 0 {
        let split = SaveDC(dc);
        if split != 0 {
            let center = (bounds.right + bounds.left) / 2;
            IntersectClipRect(dc, bounds.left, bounds.top, center, bounds.bottom);
            scene.paint(false, accent);
            RestoreDC(dc, split);
            IntersectClipRect(dc, center, bounds.top, bounds.right, bounds.bottom);
            scene.paint(true, accent);
        }
    } else {
        scene.paint(index == 2, accent);
    }
    RestoreDC(dc, saved);
}
