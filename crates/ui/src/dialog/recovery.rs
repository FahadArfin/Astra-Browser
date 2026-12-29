use super::modal::{
    compact_template, item, place, Layout, REFRESH_DPI_LAYOUT, SS_NOPREFIX, STATIC,
};
use std::ptr::null_mut;
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    Graphics::Gdi::{CreateFontIndirectW, DeleteObject, FW_SEMIBOLD, LOGFONTW},
    UI::{Input::KeyboardAndMouse::SetFocus, WindowsAndMessaging::*},
};

const HISTORY: u16 = 101;
const QUESTION: u16 = 102;
const SUMMARY: u16 = 103;

/// Dismissing the prompt must never be interpreted as discarding the session.
pub fn restore_tabs(tabs: usize) -> Option<bool> {
    let mut template = compact_template("Astra");
    let summary = format!(
        "{tabs} {} from your last session",
        if tabs == 1 { "tab" } else { "tabs" }
    );
    for (id, label) in [
        (HISTORY, "\u{e81c}"),
        (QUESTION, "Restore tabs?"),
        (SUMMARY, summary.as_str()),
    ] {
        template.add(STATIC, id, SS_NOPREFIX, 0, [0, 0, 1, 1], label);
    }
    for (id, style, label) in [(IDOK, BS_DEFPUSHBUTTON, "Yes"), (IDNO, BS_PUSHBUTTON, "No")] {
        template.add(
            0x80,
            id as u16,
            WS_TABSTOP | style as u32,
            0,
            [0, 0, 1, 1],
            label,
        );
    }
    // The template and fonts are owned by this synchronous dialog.
    match unsafe { template.show_custom(null_mut(), Some(proc), 0) } {
        1 => Some(true),
        value if value == IDNO as isize => Some(false),
        _ => None,
    }
}

unsafe fn arrange(hwnd: HWND) {
    let layout = Layout::new(hwnd);
    let d = |v| layout.px(v);
    let width = layout.width(328, 380, d(352));
    layout.resize(width, d(134));
    for (id, name, size) in [
        (HISTORY, "Segoe MDL2 Assets", 26),
        (QUESTION, "Segoe UI", 20),
    ] {
        let mut face = LOGFONTW {
            lfHeight: -d(size),
            lfQuality: windows_sys::Win32::Graphics::Gdi::ANTIALIASED_QUALITY,
            lfWeight: if id == QUESTION {
                FW_SEMIBOLD as i32
            } else {
                400
            },
            ..Default::default()
        };
        for (dst, unit) in face.lfFaceName.iter_mut().zip(name.encode_utf16()) {
            *dst = unit;
        }
        let font = CreateFontIndirectW(&face);
        if !font.is_null() {
            let child = item(hwnd, id);
            let old = SetWindowLongPtrW(child, GWLP_USERDATA, font as isize);
            SendMessageW(child, WM_SETFONT, font as WPARAM, 1);
            if old != 0 {
                DeleteObject(old as _);
            }
        }
    }
    place(item(hwnd, HISTORY), d(22), d(28), d(34), d(36));
    place(item(hwnd, QUESTION), d(66), d(16), width - d(80), d(28));
    place(item(hwnd, SUMMARY), d(66), d(46), width - d(80), d(26));
    let half = (width - d(50)) / 2;
    place(item(hwnd, IDOK as u16), d(20), d(82), half, d(34));
    place(
        item(hwnd, IDNO as u16),
        width - d(20) - half,
        d(82),
        half,
        d(34),
    );
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, _: LPARAM) -> isize {
    match msg {
        WM_INITDIALOG => {
            crate::controls::install(hwnd);
            arrange(hwnd);
            SetFocus(item(hwnd, IDOK as u16));
            return 0;
        }
        WM_DPICHANGED | WM_DISPLAYCHANGE => {
            PostMessageW(hwnd, REFRESH_DPI_LAYOUT, 0, 0);
            return 0;
        }
        REFRESH_DPI_LAYOUT => arrange(hwnd),
        WM_COMMAND if matches!(wp as u16 as i32, IDOK | IDNO | IDCANCEL) => {
            EndDialog(hwnd, wp as u16 as isize);
        }
        WM_CLOSE => {
            EndDialog(hwnd, IDCANCEL as isize);
        }
        WM_DESTROY => {
            for id in [QUESTION, HISTORY] {
                let child = item(hwnd, id);
                let font = SetWindowLongPtrW(child, GWLP_USERDATA, 0);
                if font != 0 {
                    SendMessageW(child, WM_SETFONT, 0, 0);
                    DeleteObject(font as _);
                }
            }
            return 0;
        }
        _ => return 0,
    }
    1
}
