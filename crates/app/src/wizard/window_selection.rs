use std::collections::{HashMap, HashSet};

use migration::Window;
use ui::dialog;
use ui::theme::Theme;
use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    DrawFocusRect, DrawTextW, ExtTextOutW, GetDC, GetTextExtentPoint32W, ReleaseDC, RestoreDC,
    SaveDC, SelectObject, SetBkColor, SetBkMode, SetTextColor, DT_NOPREFIX, DT_SINGLELINE,
    DT_VCENTER, ETO_OPAQUE, TRANSPARENT,
};
use windows_sys::Win32::System::SystemServices::SS_NOPREFIX;
use windows_sys::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_FOCUS, ODS_NOFOCUSRECT, ODS_SELECTED};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::{quantity, wide, HeadingFont, BUTTON, DWLP_USER, HEADING, REFRESH_TYPOGRAPHY, STATIC};

const LISTBOX: u16 = 0x0083;
const WINDOWS: u16 = 200;
const STATUS: u16 = 201;
const SELECT_ALL: i32 = 202;
const CLEAR: i32 = 203;
const HELP: u16 = 204;
const ROW_HEIGHT: u16 = 18;

struct Context<'a> {
    windows: &'a [Window],
    labels: Vec<Vec<u16>>,
    selected: &'a mut HashSet<i64>,
    heading: HeadingFont,
}

pub(super) fn choose(
    owner: HWND,
    windows: &[Window],
    origins: Option<&HashMap<i64, String>>,
    selected: &mut HashSet<i64>,
) {
    const WIDTH: u16 = 368;
    let list_height = windows.len().clamp(2, 6) as u16 * ROW_HEIGHT + 3;
    let mut template = dialog::Template::new("Choose source windows", WIDTH, 107 + list_height);
    template.add(
        STATIC,
        HEADING,
        SS_NOPREFIX,
        0,
        [12, 10, WIDTH - 24, 18],
        "Source windows",
    );
    template.add(
        STATIC,
        HELP,
        SS_NOPREFIX,
        0,
        [12, 30, WIDTH - 24, 17],
        "Click a row or press Space to toggle its selection. Highlighted windows will transfer.",
    );
    template.add(
        STATIC,
        u16::MAX,
        0,
        0,
        [12, 49, WIDTH - 24, 11],
        "Available &windows",
    );
    template.add(
        LISTBOX,
        WINDOWS,
        WS_TABSTOP
            | WS_VSCROLL
            | WS_HSCROLL
            | (LBS_MULTIPLESEL
                | LBS_NOTIFY
                | LBS_NOINTEGRALHEIGHT
                | LBS_OWNERDRAWFIXED
                | LBS_HASSTRINGS) as u32,
        WS_EX_CLIENTEDGE,
        [12, 61, WIDTH - 24, list_height],
        "",
    );
    template.add(
        STATIC,
        STATUS,
        SS_NOPREFIX,
        0,
        [12, 65 + list_height, WIDTH - 24, 12],
        "",
    );
    for (id, label, x, width, style) in [
        (SELECT_ALL, "Select &all", 12, 58, BS_PUSHBUTTON),
        (CLEAR, "&Clear selection", 76, 75, BS_PUSHBUTTON),
        (IDOK, "&Done", WIDTH - 130, 56, BS_DEFPUSHBUTTON),
        (IDCANCEL, "Cancel", WIDTH - 68, 56, BS_PUSHBUTTON),
    ] {
        template.add(
            BUTTON,
            id as u16,
            WS_TABSTOP | style as u32,
            0,
            [x, 80 + list_height, width, 18],
            label,
        );
    }
    let mut context = Context {
        windows,
        labels: windows
            .iter()
            .enumerate()
            .map(|(ordinal, window)| {
                let origin = origins.and_then(|origins| origins.get(&window.id));
                wide(&window_label(window, ordinal, origin.map(String::as_str)))
            })
            .collect(),
        selected,
        heading: HeadingFont::default(),
    };
    let result = unsafe {
        template.show_custom(
            owner,
            Some(window_proc),
            &mut context as *mut Context<'_> as isize,
        )
    };
    if result == -1 {
        dialog::info(
            owner,
            "Could not open the window list",
            "Your window selection was kept.",
        );
    }
}

fn compact(text: &str, limit: usize) -> String {
    let mut characters = text.trim().chars().map(|character| {
        if character.is_control()
            || matches!(character, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        {
            ' '
        } else {
            character
        }
    });
    let mut text: String = characters.by_ref().take(limit).collect();
    if characters.next().is_some() {
        text.push('…');
    }
    text
}

fn window_label(window: &Window, ordinal: usize, origin: Option<&str>) -> String {
    let mut label = format!(
        "Window {} · {} · {}",
        ordinal + 1,
        quantity(window.tabs.len(), "tab", "tabs"),
        quantity(window.groups.len(), "group", "groups"),
    );
    if window.focused {
        label.push_str(" · Focused in source");
    }
    if let Some(origin) = origin {
        label.push_str(" · ");
        label.push_str(&compact(origin, 35));
    }
    let tab = window
        .tabs
        .iter()
        .find(|tab| tab.active)
        .or_else(|| window.tabs.iter().min_by_key(|tab| tab.index));
    if let Some(tab) = tab.filter(|tab| !tab.title.trim().is_empty()) {
        label.push_str(" · ");
        label.push_str(&compact(&tab.title, 48));
    }
    label
}

unsafe fn fill(list: HWND, context: &Context<'_>) -> bool {
    for (window, label) in context.windows.iter().zip(&context.labels) {
        let row = SendMessageW(list, LB_ADDSTRING, 0, label.as_ptr() as LPARAM);
        if row < 0 {
            return false;
        }
        SendMessageW(
            list,
            LB_SETSEL,
            usize::from(context.selected.contains(&window.id)),
            row,
        );
    }
    true
}

unsafe fn set_list_metrics(hwnd: HWND, list: HWND, context: &Context<'_>) {
    let mut bounds = RECT {
        bottom: i32::from(ROW_HEIGHT),
        ..RECT::default()
    };
    if MapDialogRect(hwnd, &mut bounds) != 0 {
        SendMessageW(list, LB_SETITEMHEIGHT, 0, bounds.bottom as LPARAM);
    }
    let dc = GetDC(list);
    if dc.is_null() {
        return;
    }
    let font = SendMessageW(list, WM_GETFONT, 0, 0);
    let previous_font = SelectObject(dc, font as _);
    let mut extent = 0;
    for label in &context.labels {
        let mut size = SIZE::default();
        if GetTextExtentPoint32W(dc, label.as_ptr(), (label.len() - 1) as i32, &mut size) != 0 {
            extent = extent.max(size.cx);
        }
    }
    if !previous_font.is_null() {
        SelectObject(dc, previous_font);
    }
    ReleaseDC(list, dc);
    let padding = row_padding(list) * 2;
    SendMessageW(list, LB_SETHORIZONTALEXTENT, (extent + padding) as usize, 0);
}

unsafe fn row_padding(list: HWND) -> i32 {
    (GetDpiForWindow(list).max(96) as i32 + 6) / 12
}

unsafe fn draw_row(hwnd: HWND, item: &DRAWITEMSTRUCT, label: Option<&[u16]>) {
    let theme = Theme::for_window(hwnd);
    let (background, foreground) = if item.itemState & ODS_SELECTED != 0 {
        (theme.selected, theme.selected_text)
    } else {
        (theme.field, theme.text)
    };
    let dc = item.hDC;
    let saved = SaveDC(dc);
    if saved == 0 {
        return;
    }
    SetBkColor(dc, background);
    ExtTextOutW(
        dc,
        0,
        0,
        ETO_OPAQUE,
        &item.rcItem,
        std::ptr::null(),
        0,
        std::ptr::null(),
    );
    if let Some(label) = label {
        let font = SendMessageW(item.hwndItem, WM_GETFONT, 0, 0);
        if font != 0 {
            SelectObject(dc, font as _);
        }
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, foreground);
        let mut bounds = item.rcItem;
        bounds.left += row_padding(item.hwndItem);
        DrawTextW(
            dc,
            label.as_ptr(),
            (label.len() - 1) as i32,
            &mut bounds,
            DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
        );
    }
    if item.itemState & (ODS_FOCUS | ODS_NOFOCUSRECT) == ODS_FOCUS {
        DrawFocusRect(dc, &item.rcItem);
    }
    RestoreDC(dc, saved);
}

unsafe fn update_status(hwnd: HWND, list: HWND) {
    let total = SendMessageW(list, LB_GETCOUNT, 0, 0);
    let selected = SendMessageW(list, LB_GETSELCOUNT, 0, 0);
    let status = format!("{selected} of {total} windows selected");
    SetDlgItemTextW(hwnd, STATUS.into(), wide(&status).as_ptr());
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    match message {
        WM_INITDIALOG => {
            SetWindowLongPtrW(hwnd, DWLP_USER, lparam);
            let context = &*(lparam as *const Context<'_>);
            let list = GetDlgItem(hwnd, WINDOWS.into());
            if list.is_null() || !fill(list, context) {
                EndDialog(hwnd, -1);
                return 1;
            }
            set_list_metrics(hwnd, list, context);
            update_status(hwnd, list);
            context.heading.apply(hwnd, &[HEADING], 18);
            ui::controls::install(hwnd);
            ui::controls::set_muted(GetDlgItem(hwnd, HELP.into()));
            1
        }
        WM_DPICHANGED => {
            PostMessageW(hwnd, REFRESH_TYPOGRAPHY, 0, 0);
            0
        }
        REFRESH_TYPOGRAPHY => {
            let context = GetWindowLongPtrW(hwnd, DWLP_USER) as *const Context<'_>;
            if let Some(context) = context.as_ref() {
                context.heading.apply(hwnd, &[HEADING], 18);
                set_list_metrics(hwnd, GetDlgItem(hwnd, WINDOWS.into()), context);
            }
            1
        }
        WM_DRAWITEM if wparam == usize::from(WINDOWS) => {
            let context = GetWindowLongPtrW(hwnd, DWLP_USER) as *const Context<'_>;
            let item = lparam as *const DRAWITEMSTRUCT;
            if let (Some(context), Some(item)) = (context.as_ref(), item.as_ref()) {
                let label = context.labels.get(item.itemID as usize).map(Vec::as_slice);
                draw_row(hwnd, item, label);
                return 1;
            }
            0
        }
        WM_CLOSE => {
            EndDialog(hwnd, IDCANCEL as isize);
            1
        }
        WM_COMMAND => {
            let id = (wparam & 0xffff) as i32;
            let list = GetDlgItem(hwnd, WINDOWS.into());
            match id {
                SELECT_ALL | CLEAR => {
                    SendMessageW(list, LB_SETSEL, usize::from(id == SELECT_ALL), -1);
                    update_status(hwnd, list);
                }
                id if id == i32::from(WINDOWS) && (wparam >> 16) as u32 == LBN_SELCHANGE => {
                    update_status(hwnd, list);
                }
                IDOK => {
                    let data = GetWindowLongPtrW(hwnd, DWLP_USER) as *mut Context<'_>;
                    let context = &mut *data;
                    context.selected.clear();
                    for (row, window) in context.windows.iter().enumerate() {
                        if SendMessageW(list, LB_GETSEL, row, 0) > 0 {
                            context.selected.insert(window.id);
                        }
                    }
                    EndDialog(hwnd, IDOK as isize);
                }
                IDCANCEL => {
                    EndDialog(hwnd, IDCANCEL as isize);
                }
                _ => return 0,
            }
            1
        }
        _ => 0,
    }
}
