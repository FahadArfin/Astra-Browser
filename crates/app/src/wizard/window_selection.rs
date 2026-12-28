use std::collections::{HashMap, HashSet};

use migration::Window;
use ui::dialog;
use windows_sys::Win32::Foundation::{HWND, LPARAM, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{GetDC, GetTextExtentPoint32W, ReleaseDC, SelectObject};
use windows_sys::Win32::System::SystemServices::SS_NOPREFIX;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::{quantity, wide, BUTTON, DWLP_USER, STATIC};

const LISTBOX: u16 = 0x0083;
const WINDOWS: u16 = 200;
const STATUS: u16 = 201;
const SELECT_ALL: i32 = 202;
const CLEAR: i32 = 203;

struct Context<'a> {
    windows: &'a [Window],
    origins: Option<&'a HashMap<i64, String>>,
    selected: &'a mut HashSet<i64>,
}

pub(super) fn choose(
    owner: HWND,
    windows: &[Window],
    origins: Option<&HashMap<i64, String>>,
    selected: &mut HashSet<i64>,
) {
    let mut template = dialog::Template::new("Choose source windows", 385, 211);
    template.add(
        STATIC,
        u16::MAX,
        SS_NOPREFIX,
        0,
        [12, 9, 361, 24],
        "Click a row or press Space to change its selection. Highlighted windows will transfer.",
    );
    template.add(STATIC, u16::MAX, 0, 0, [12, 34, 361, 12], "Source &windows");
    template.add(
        LISTBOX,
        WINDOWS,
        WS_TABSTOP
            | WS_VSCROLL
            | WS_HSCROLL
            | (LBS_MULTIPLESEL | LBS_NOTIFY | LBS_NOINTEGRALHEIGHT) as u32,
        WS_EX_CLIENTEDGE,
        [12, 46, 361, 117],
        "",
    );
    template.add(STATIC, STATUS, SS_NOPREFIX, 0, [12, 167, 361, 12], "");
    for (id, label, x, style) in [
        (SELECT_ALL, "Select &all", 12, BS_PUSHBUTTON),
        (CLEAR, "&Clear selection", 82, BS_PUSHBUTTON),
        (IDOK, "&Done", 234, BS_DEFPUSHBUTTON),
        (IDCANCEL, "Cancel", 304, BS_PUSHBUTTON),
    ] {
        template.add(
            BUTTON,
            id as u16,
            WS_TABSTOP | style as u32,
            0,
            [x, 184, 69, 16],
            label,
        );
    }
    let mut context = Context {
        windows,
        origins,
        selected,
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
    let dc = GetDC(list);
    let font = SendMessageW(list, WM_GETFONT, 0, 0);
    let previous_font = if dc.is_null() || font == 0 {
        std::ptr::null_mut()
    } else {
        SelectObject(dc, font as _)
    };
    let mut extent = 0;
    let mut complete = true;
    for (ordinal, window) in context.windows.iter().enumerate() {
        let origin = context.origins.and_then(|origins| origins.get(&window.id));
        let label = wide(&window_label(window, ordinal, origin.map(String::as_str)));
        let row = SendMessageW(list, LB_ADDSTRING, 0, label.as_ptr() as LPARAM);
        if row < 0 {
            complete = false;
            break;
        }
        SendMessageW(
            list,
            LB_SETSEL,
            usize::from(context.selected.contains(&window.id)),
            row,
        );
        if !dc.is_null() {
            let mut size = SIZE::default();
            if GetTextExtentPoint32W(dc, label.as_ptr(), (label.len() - 1) as i32, &mut size) != 0 {
                extent = extent.max(size.cx + 12);
            }
        }
    }
    if !dc.is_null() {
        if !previous_font.is_null() {
            SelectObject(dc, previous_font);
        }
        ReleaseDC(list, dc);
    }
    SendMessageW(list, LB_SETHORIZONTALEXTENT, extent as usize, 0);
    complete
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
            update_status(hwnd, list);
            1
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
