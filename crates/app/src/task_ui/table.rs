//! Rendering for the native Task Manager report controls.

use super::scale;
use std::ptr::null;
use ui::{theme::Theme, vector};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::*,
        UI::{
            Controls::*,
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::GetFocus,
            Shell::{DefSubclassProc, GetWindowSubclass, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
};

const TABLE_SUBCLASS: usize = 0;
const HEADER_SUBCLASS: usize = 0;

pub(super) unsafe fn install(list: HWND, dpi: u32) {
    let state = Box::into_raw(Box::new(Theme::for_window(list)));
    if SetWindowSubclass(list, Some(list_proc), TABLE_SUBCLASS, state as usize) == 0 {
        drop(Box::from_raw(state));
        return;
    }
    let header = SendMessageW(list, LVM_GETHEADER, 0, 0) as HWND;
    SetWindowSubclass(header, Some(header_proc), HEADER_SUBCLASS, 0);
    let style = GetWindowLongW(header, GWL_STYLE) as u32;
    SetWindowLongW(header, GWL_STYLE, (style | HDS_HOTTRACK) as i32);
    apply_theme(list, *state, true);
    set_row_height(list, dpi);
}

pub(super) unsafe fn set_row_height(list: HWND, dpi: u32) {
    // An empty image list provides a native minimum row height without adding
    // icons to the report. The control owns the current list.
    let images = ImageList_Create(1, scale(26, dpi), ILC_COLOR32, 0, 1);
    if images != 0 {
        let old = SendMessageW(
            list,
            LVM_SETIMAGELIST,
            LVSIL_SMALL as usize,
            images as LPARAM,
        );
        if old != 0 {
            ImageList_Destroy(old as HIMAGELIST);
        }
    }
}

unsafe fn theme_state(list: HWND) -> Option<*mut Theme> {
    let mut data = 0;
    (GetWindowSubclass(list, Some(list_proc), TABLE_SUBCLASS, &mut data) != 0)
        .then_some(data as *mut Theme)
}

pub(super) unsafe fn refresh(list: HWND) {
    if let Some(state) = theme_state(list) {
        let old = *state;
        let theme = Theme::for_window(list);
        *state = theme;
        apply_theme(
            list,
            theme,
            old.dark != theme.dark || old.high != theme.high,
        );
    }
}

unsafe fn apply_theme(list: HWND, theme: Theme, update_native: bool) {
    let header = SendMessageW(list, LVM_GETHEADER, 0, 0) as HWND;
    if update_native {
        let class = if theme.high {
            null()
        } else if theme.dark {
            w!("DarkMode_Explorer")
        } else {
            w!("Explorer")
        };
        SetWindowTheme(list, class, null());
        SetWindowTheme(header, class, null());
        let tooltip = SendMessageW(list, LVM_GETTOOLTIPS, 0, 0) as HWND;
        if !tooltip.is_null() {
            SetWindowTheme(tooltip, class, null());
        }
    }
    let background = if theme.high {
        GetSysColor(COLOR_WINDOW)
    } else {
        theme.field
    };
    let text = if theme.high {
        GetSysColor(COLOR_WINDOWTEXT)
    } else {
        theme.text
    };
    SendMessageW(list, LVM_SETBKCOLOR, 0, background as LPARAM);
    SendMessageW(list, LVM_SETTEXTBKCOLOR, 0, background as LPARAM);
    SendMessageW(list, LVM_SETTEXTCOLOR, 0, text as LPARAM);
    RedrawWindow(
        list,
        null(),
        std::ptr::null_mut(),
        RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN,
    );
}

unsafe extern "system" fn list_proc(
    list: HWND,
    message: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    let state = data as *mut Theme;
    let theme = *state;
    match message {
        WM_NCDESTROY => {
            RemoveWindowSubclass(list, Some(list_proc), id);
            let result = DefSubclassProc(list, message, wp, lp);
            drop(Box::from_raw(state));
            return result;
        }
        WM_NOTIFY if lp != 0 && !theme.high => {
            let source = &*(lp as *const NMHDR);
            if source.code == NM_CUSTOMDRAW
                && source.hwndFrom == SendMessageW(list, LVM_GETHEADER, 0, 0) as HWND
            {
                return draw_header(&*(lp as *const NMCUSTOMDRAW), theme);
            }
        }
        WM_NCPAINT if !theme.high => {
            let result = DefSubclassProc(list, message, wp, lp);
            let dc = GetWindowDC(list);
            if !dc.is_null() {
                let mut bounds = RECT::default();
                GetWindowRect(list, &mut bounds);
                bounds.right -= bounds.left;
                bounds.bottom -= bounds.top;
                bounds.left = 0;
                bounds.top = 0;
                outline(dc, &bounds, theme.edge);
                ReleaseDC(list, dc);
            }
            return result;
        }
        _ => {}
    }
    DefSubclassProc(list, message, wp, lp)
}

unsafe extern "system" fn header_proc(
    header: HWND,
    message: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    if message == WM_NCDESTROY {
        RemoveWindowSubclass(header, Some(header_proc), id);
    }
    let result = DefSubclassProc(header, message, wp, lp);
    if message == HDM_LAYOUT && result != 0 && lp != 0 {
        let layout = &*(lp as *const HDLAYOUT);
        let position = &mut *layout.pwpos;
        let height = scale(32, GetDpiForWindow(header));
        let additional = (height - position.cy).max(0);
        position.cy += additional;
        (*layout.prc).top += additional;
    }
    result
}

pub(super) unsafe fn draw_list(lp: LPARAM) -> Option<LRESULT> {
    let source = &*(lp as *const NMHDR);
    if source.code != NM_CUSTOMDRAW {
        return None;
    }
    let list = source.hwndFrom;
    let theme = *theme_state(list)?;
    if theme.high {
        return None;
    }
    let draw = &(*(lp as *const NMLVCUSTOMDRAW)).nmcd;
    let result = match draw.dwDrawStage {
        CDDS_PREPAINT => CDRF_NOTIFYITEMDRAW,
        CDDS_ITEMPREPAINT => {
            draw_row(list, draw, theme);
            CDRF_SKIPDEFAULT | CDRF_SKIPPOSTPAINT
        }
        _ => CDRF_DODEFAULT,
    };
    Some(result as LRESULT)
}

unsafe fn draw_row(list: HWND, draw: &NMCUSTOMDRAW, theme: Theme) {
    let dc = draw.hdc;
    let index = draw.dwItemSpec;
    let mut row = RECT {
        left: LVIR_BOUNDS as i32,
        ..Default::default()
    };
    if SendMessageW(
        list,
        LVM_GETITEMRECT,
        index,
        &mut row as *mut RECT as LPARAM,
    ) == 0
    {
        return;
    }
    let state = SendMessageW(
        list,
        LVM_GETITEMSTATE,
        index,
        (LVIS_SELECTED | LVIS_FOCUSED) as LPARAM,
    ) as u32;
    let selected = state & LVIS_SELECTED != 0;
    let (background, foreground) = if selected {
        (theme.selected, theme.selected_text)
    } else if index % 2 == 0 {
        (theme.field, theme.text)
    } else {
        (theme.surface, theme.text)
    };
    let mut client = RECT::default();
    GetClientRect(list, &mut client);
    row.left = client.left;
    row.right = client.right;
    fill(dc, &row, background);

    let header = SendMessageW(list, LVM_GETHEADER, 0, 0) as HWND;
    let columns = SendMessageW(header, HDM_GETITEMCOUNT, 0, 0).max(0) as usize;
    let pad = scale(8, GetDpiForWindow(list));
    let saved = SaveDC(dc);
    SetBkMode(dc, TRANSPARENT as i32);
    let mut text = [0u16; 1024];
    for column in 0..columns {
        let mut cell = RECT::default();
        if SendMessageW(
            header,
            HDM_GETITEMRECT,
            column,
            &mut cell as *mut RECT as LPARAM,
        ) == 0
        {
            continue;
        }
        MapWindowPoints(header, list, (&mut cell as *mut RECT).cast(), 2);
        if cell.right <= row.left || cell.left >= row.right || cell.right - cell.left <= 2 * pad {
            continue;
        }
        let mut item = LVITEMW {
            iSubItem: column as i32,
            pszText: text.as_mut_ptr(),
            cchTextMax: text.len() as i32,
            ..Default::default()
        };
        let len = SendMessageW(
            list,
            LVM_GETITEMTEXTW,
            index,
            &mut item as *mut LVITEMW as LPARAM,
        );
        if len <= 0 {
            continue;
        }
        let mut format = HDITEMW {
            mask: HDI_FORMAT,
            ..Default::default()
        };
        SendMessageW(
            header,
            HDM_GETITEMW,
            column,
            &mut format as *mut HDITEMW as LPARAM,
        );
        cell.left += pad;
        cell.right -= pad;
        cell.top = row.top;
        cell.bottom = row.bottom;
        let missing = len == 1 && text[0] == 0x2014;
        SetTextColor(
            dc,
            if missing && !selected {
                theme.muted
            } else {
                foreground
            },
        );
        DrawTextW(
            dc,
            text.as_ptr(),
            len as i32,
            &mut cell,
            text_flags(format.fmt),
        );
    }
    if state & LVIS_FOCUSED != 0 && GetFocus() == list {
        outline(dc, &row, theme.accent);
    }
    RestoreDC(dc, saved);
}

unsafe fn draw_header(draw: &NMCUSTOMDRAW, theme: Theme) -> LRESULT {
    let dc = draw.hdc;
    let header = draw.hdr.hwndFrom;
    if draw.dwDrawStage == CDDS_PREPAINT {
        let mut rect = RECT::default();
        GetClientRect(header, &mut rect);
        fill(dc, &rect, theme.tray);
        return CDRF_NOTIFYITEMDRAW as LRESULT;
    }
    if draw.dwDrawStage != CDDS_ITEMPREPAINT {
        return CDRF_DODEFAULT as LRESULT;
    }

    let mut text = [0u16; 128];
    let mut item = HDITEMW {
        mask: HDI_FORMAT | HDI_TEXT,
        pszText: text.as_mut_ptr(),
        cchTextMax: text.len() as i32,
        ..Default::default()
    };
    if SendMessageW(
        header,
        HDM_GETITEMW,
        draw.dwItemSpec,
        &mut item as *mut HDITEMW as LPARAM,
    ) == 0
    {
        return CDRF_DODEFAULT as LRESULT;
    }
    let dpi = GetDpiForWindow(header);
    let rect = draw.rc;
    let (background, foreground) = if draw.uItemState & CDIS_SELECTED != 0 {
        (theme.selected, theme.selected_text)
    } else if draw.uItemState & CDIS_HOT != 0 {
        (theme.hover, theme.hover_text)
    } else {
        (theme.tray, theme.text)
    };
    let saved = SaveDC(dc);
    fill(dc, &rect, background);
    let line = scale(1, dpi).max(1);
    fill(
        dc,
        &RECT {
            top: rect.bottom - line,
            ..rect
        },
        theme.edge,
    );
    fill(
        dc,
        &RECT {
            left: rect.right - line,
            ..rect
        },
        theme.edge,
    );
    let pad = scale(8, dpi);
    let mut label = RECT {
        left: rect.left + pad,
        right: rect.right - pad,
        ..rect
    };
    if item.fmt & (HDF_SORTUP | HDF_SORTDOWN) != 0 && label.right - label.left >= scale(12, dpi) {
        let arrow_x = label.right - scale(4, dpi);
        let middle_y = (rect.top + rect.bottom) / 2;
        let dx = scale(4, dpi);
        let dy = scale(2, dpi) * if item.fmt & HDF_SORTDOWN != 0 { 1 } else { -1 };
        let arrow = [
            (arrow_x - dx, middle_y - dy),
            (arrow_x, middle_y + dy),
            (arrow_x + dx, middle_y - dy),
        ];
        if !vector::polyline(dc, &arrow, foreground, line as f32) {
            let pen = CreatePen(PS_SOLID, line, foreground);
            if !pen.is_null() {
                let old = SelectObject(dc, pen);
                MoveToEx(dc, arrow[0].0, arrow[0].1, std::ptr::null_mut());
                LineTo(dc, arrow[1].0, arrow[1].1);
                LineTo(dc, arrow[2].0, arrow[2].1);
                SelectObject(dc, old);
                DeleteObject(pen);
            }
        }
        label.right -= scale(16, dpi);
    }
    if label.left < label.right {
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, foreground);
        DrawTextW(dc, text.as_ptr(), -1, &mut label, text_flags(item.fmt));
    }
    RestoreDC(dc, saved);
    CDRF_SKIPDEFAULT as LRESULT
}

fn text_flags(format: i32) -> u32 {
    let alignment = match format & HDF_JUSTIFYMASK {
        HDF_RIGHT => DT_RIGHT,
        HDF_CENTER => DT_CENTER,
        _ => DT_LEFT,
    };
    let reading = if format & HDF_RTLREADING != 0 {
        DT_RTLREADING
    } else {
        0
    };
    DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS | alignment | reading
}

unsafe fn fill(dc: HDC, rect: &RECT, color: COLORREF) {
    SetDCBrushColor(dc, color);
    FillRect(dc, rect, GetStockObject(DC_BRUSH));
}

unsafe fn outline(dc: HDC, rect: &RECT, color: COLORREF) {
    SetDCBrushColor(dc, color);
    FrameRect(dc, rect, GetStockObject(DC_BRUSH));
}
