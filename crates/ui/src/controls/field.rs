use super::*;
use windows_sys::Win32::{
    Foundation::POINT,
    UI::{
        Controls::{GetComboBoxInfo, COMBOBOXINFO, WM_MOUSELEAVE},
        Input::KeyboardAndMouse::{GetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT},
    },
};

pub(super) unsafe fn has_border(hwnd: HWND) -> bool {
    GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_BORDER != 0
        || GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_CLIENTEDGE != 0
}

pub(super) unsafe fn install_border(hwnd: HWND, dialog: HWND) {
    if has_border(hwnd) {
        SetWindowSubclass(hwnd, Some(border_proc), SUBCLASS, dialog as usize);
    }
}

unsafe extern "system" fn border_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        RemoveWindowSubclass(hwnd, Some(border_proc), id);
    }
    let result = DefSubclassProc(hwnd, msg, wp, lp);
    if let Some(theme) = apptheme(data as HWND).filter(|theme| !theme.high) {
        match msg {
            WM_NCPAINT => paint_border(hwnd, theme),
            WM_SETFOCUS | WM_KILLFOCUS | WM_ENABLE => {
                RedrawWindow(hwnd, null(), null_mut(), RDW_FRAME | RDW_INVALIDATE);
            }
            _ => {}
        }
    }
    result
}

unsafe fn paint_border(hwnd: HWND, theme: Theme) {
    if !has_border(hwnd) {
        return;
    }
    let mut window = RECT::default();
    if GetWindowRect(hwnd, &mut window) == 0 {
        return;
    }
    let rect = RECT {
        right: window.right - window.left,
        bottom: window.bottom - window.top,
        ..Default::default()
    };
    let dc = GetWindowDC(hwnd);
    if dc.is_null() {
        return;
    }
    let old = GetDCBrushColor(dc);
    let brush = GetStockObject(DC_BRUSH);
    let previous = SelectObject(dc, brush);
    let edge = if GetFocus() == hwnd {
        theme.text
    } else {
        theme.edge
    };
    SetDCBrushColor(dc, edge);
    FrameRect(dc, &rect, brush);
    if GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_CLIENTEDGE != 0 {
        SetDCBrushColor(dc, theme.field);
        FrameRect(dc, &inset(rect, 1, 1), brush);
    }
    SetDCBrushColor(dc, old);
    SelectObject(dc, previous);
    ReleaseDC(hwnd, dc);
}

pub(super) unsafe fn install_combo(hwnd: HWND, dialog: HWND, theme: Theme) {
    set_control_theme(hwnd, theme);
    let mut info = COMBOBOXINFO {
        cbSize: size_of::<COMBOBOXINFO>() as u32,
        ..Default::default()
    };
    if GetComboBoxInfo(hwnd, &mut info) != 0 && !info.hwndList.is_null() {
        set_control_theme(info.hwndList, theme);
        install_border(info.hwndList, dialog);
    }
    let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
    if style & 3 != CBS_DROPDOWNLIST as u32
        || style & (CBS_OWNERDRAWFIXED | CBS_OWNERDRAWVARIABLE) as u32 != 0
    {
        return;
    }
    let mut current = 0;
    if GetWindowSubclass(hwnd, Some(combo_proc), SUBCLASS, &mut current) == 0 {
        let data = Box::into_raw(Box::new(Combo { dialog, hot: false }));
        if SetWindowSubclass(hwnd, Some(combo_proc), SUBCLASS, data as usize) == 0 {
            drop(Box::from_raw(data));
        }
    }
}

struct Combo {
    dialog: HWND,
    hot: bool,
}

unsafe extern "system" fn combo_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    let state = data as *mut Combo;
    let dialog = (*state).dialog;
    if msg == WM_NCDESTROY {
        RemoveWindowSubclass(hwnd, Some(combo_proc), id);
        drop(Box::from_raw(state));
        return DefSubclassProc(hwnd, msg, wp, lp);
    }
    if let Some(theme) = apptheme(dialog).filter(|theme| !theme.high) {
        match msg {
            WM_PAINT => {
                let hot = (*state).hot;
                let mut paint = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut paint);
                if !dc.is_null() {
                    paint_combo(hwnd, dc, theme, hot);
                }
                EndPaint(hwnd, &paint);
                return 0;
            }
            WM_PRINTCLIENT => {
                paint_combo(hwnd, wp as HDC, theme, (*state).hot);
                return 0;
            }
            WM_ERASEBKGND => return 1,
            WM_CTLCOLORLISTBOX => return SendMessageW(dialog, msg, wp, lp),
            WM_MOUSEMOVE if !(*state).hot => {
                let tracking = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                });
                if tracking != 0 {
                    (*state).hot = true;
                    InvalidateRect(hwnd, null(), 0);
                }
            }
            WM_MOUSELEAVE => {
                (*state).hot = false;
                InvalidateRect(hwnd, null(), 0);
            }
            _ => {}
        }
    }
    let result = DefSubclassProc(hwnd, msg, wp, lp);
    if matches!(
        msg,
        WM_SETFOCUS
            | WM_KILLFOCUS
            | WM_ENABLE
            | WM_UPDATEUISTATE
            | WM_SETFONT
            | WM_LBUTTONDOWN
            | WM_LBUTTONUP
            | WM_KEYDOWN
            | WM_SYSKEYDOWN
            | WM_CHAR
            | WM_MOUSEWHEEL
            | CB_SETCURSEL
            | CB_SHOWDROPDOWN
            | CB_RESETCONTENT
    ) {
        InvalidateRect(hwnd, null(), 0);
    }
    result
}

unsafe fn paint_combo(hwnd: HWND, dc: HDC, theme: Theme, hot: bool) {
    let mut rect = RECT::default();
    if GetClientRect(hwnd, &mut rect) == 0 {
        return;
    }
    let saved = SaveDC(dc);
    if saved == 0 {
        return;
    }
    let scale = dpi(hwnd);
    let enabled = IsWindowEnabled(hwnd) != 0;
    let focus = GetFocus() == hwnd;
    let open = SendMessageW(hwnd, CB_GETDROPPEDSTATE, 0, 0) != 0;
    let hot = enabled && hot;
    let (background, text) = if !enabled {
        (theme.surface, theme.muted)
    } else if open || hot {
        (theme.hover, theme.hover_text)
    } else {
        (theme.field, theme.text)
    };
    let border = if focus || open {
        mix(theme.text, theme.accent, 48)
    } else {
        theme.edge
    };
    fill(dc, &rect, theme.surface);
    rounded_border(dc, rect, scale, background, border, 6);
    if focus && SendMessageW(hwnd, WM_QUERYUISTATE, 0, 0) as u32 & UISF_HIDEFOCUS == 0 {
        rounded_border(
            dc,
            inset(rect, px(3, scale), px(3, scale)),
            scale,
            background,
            text,
            4,
        );
    }

    // The system retains the real popup, selection, arrow key navigation and
    // accessibility. Paint only the closed face and its drop arrow.
    let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    let rtl = ex & WS_EX_RTLREADING != 0;
    let mirrored = GetLayout(dc) & LAYOUT_RTL != 0;
    let arrow_left = (ex & WS_EX_LAYOUTRTL != 0) != mirrored;
    let arrow_center = px(14, scale);
    let arrow_x = if arrow_left {
        rect.left + arrow_center
    } else {
        rect.right - arrow_center
    };
    let arrow_y = (rect.top + rect.bottom) / 2;
    let wing = px(4, scale);
    let pen = CreatePen(PS_SOLID, px(1, scale).max(1), text);
    if !pen.is_null() {
        let previous = SelectObject(dc, pen);
        let tip = if open { -1 } else { 1 };
        let points = [
            POINT {
                x: arrow_x - wing,
                y: arrow_y - tip * wing / 2,
            },
            POINT {
                x: arrow_x,
                y: arrow_y + tip * wing / 2,
            },
            POINT {
                x: arrow_x + wing,
                y: arrow_y - tip * wing / 2,
            },
        ];
        Polyline(dc, points.as_ptr(), points.len() as i32);
        SelectObject(dc, previous);
        DeleteObject(pen);
    }

    let mut text_rect = inset(rect, px(9, scale), 0);
    if arrow_left {
        text_rect.left += px(17, scale);
    } else {
        text_rect.right -= px(17, scale);
    }
    let selection = SendMessageW(hwnd, CB_GETCURSEL, 0, 0);
    if selection >= 0 {
        let len = SendMessageW(hwnd, CB_GETLBTEXTLEN, selection as usize, 0);
        if len > 0 && len <= i32::MAX as isize {
            let mut units = vec![0u16; len as usize + 1];
            let written = SendMessageW(
                hwnd,
                CB_GETLBTEXT,
                selection as usize,
                units.as_mut_ptr() as LPARAM,
            );
            if written > 0 && written <= len {
                let font = SendMessageW(hwnd, WM_GETFONT, 0, 0);
                if font != 0 {
                    SelectObject(dc, font as HGDIOBJ);
                }
                SetBkMode(dc, TRANSPARENT as i32);
                SetTextColor(dc, text);
                let flags = DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX;
                let flags = if rtl {
                    flags | DT_RIGHT | DT_RTLREADING
                } else {
                    flags
                };
                DrawTextW(dc, units.as_ptr(), written as i32, &mut text_rect, flags);
            }
        }
    }
    RestoreDC(dc, saved);
}
