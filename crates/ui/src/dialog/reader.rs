use std::cell::Cell;

use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontIndirectW, DeleteObject, ANTIALIASED_QUALITY, DEFAULT_CHARSET, HFONT, LOGFONTW,
};
use windows_sys::Win32::UI::Controls::{
    EM_GETFIRSTVISIBLELINE, EM_LINEFROMCHAR, EM_LINEINDEX, EM_LINESCROLL, EM_SETLIMITTEXT,
    EM_SETSEL,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows_sys::Win32::UI::Shell::SetWindowSubclass;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::modal::{
    add_buttons, compact_template, item, layout_buttons, place, select_all_proc,
    set_detail_text_rect, Layout, CONTEXT, EDIT, REFRESH_DPI_LAYOUT, STATIC, TEXT,
};
use super::{wide, Template};

const SIZE_LABEL: u16 = 101;
const SIZE: u16 = 102;
const FONT_LABEL: u16 = 103;
const FONT: u16 = 104;
const COMBOBOX: u16 = 0x0085;
const SIZES: [(&str, i32); 4] = [
    ("Small", 16),
    ("Medium", 20),
    ("Large", 25),
    ("Extra large", 32),
];
const FONTS: [(&str, &str); 2] = [("Serif", "Georgia"), ("Sans serif", "Segoe UI")];
const DEFAULT_SIZE: usize = 1;

/// Present a snapshot as selectable text in a native dialog owned by its browser window.
#[allow(clippy::not_unsafe_ptr_arg_deref)] // HWND is an opaque window handle queried by USER32.
pub fn reader(owner: HWND, text: &str) {
    let mut template = compact_template("Reader");
    add_combo(&mut template, SIZE_LABEL, SIZE, "Text &size");
    add_combo(&mut template, FONT_LABEL, FONT, "&Font");
    template.add(
        EDIT,
        TEXT,
        WS_TABSTOP | WS_VSCROLL | (ES_MULTILINE | ES_AUTOVSCROLL | ES_READONLY) as u32,
        WS_EX_CLIENTEDGE,
        [8, 32, 220, 46],
        "",
    );
    add_buttons(&mut template, "Close", None, true);

    let state = Reader {
        text,
        font: Cell::new(std::ptr::null_mut()),
    };
    unsafe {
        template.show_custom(owner, Some(dialog_proc), &raw const state as LPARAM);
    }
}

fn add_combo(template: &mut Template, label: u16, control: u16, title: &str) {
    template.add(STATIC, label, 0, 0, [8, 8, 90, 12], title);
    template.add(
        COMBOBOX,
        control,
        WS_TABSTOP | WS_VSCROLL | (CBS_DROPDOWNLIST | CBS_HASSTRINGS) as u32,
        0,
        [8, 20, 90, 90],
        "",
    );
}

struct Reader<'a> {
    text: &'a str,
    font: Cell<HFONT>,
}

impl Drop for Reader<'_> {
    fn drop(&mut self) {
        let font = self.font.get();
        if !font.is_null() {
            unsafe { DeleteObject(font) };
        }
    }
}

unsafe extern "system" fn dialog_proc(dialog: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> isize {
    match message {
        WM_INITDIALOG => {
            SetWindowLongPtrW(dialog, CONTEXT, lp);
            let state = &*(lp as *const Reader<'_>);
            let edit = item(dialog, TEXT);
            let text = state.text.replace("\r\n", "\n").replace('\r', "\n");
            SendMessageW(edit, EM_SETLIMITTEXT, 0, 0);
            SetWindowTextW(edit, wide(&text.replace('\n', "\r\n")).as_ptr());
            SetWindowSubclass(edit, Some(select_all_proc), 0, 0);
            init_combo(
                item(dialog, SIZE),
                SIZES.iter().map(|(label, _)| *label),
                DEFAULT_SIZE,
            );
            init_combo(item(dialog, FONT), FONTS.iter().map(|(label, _)| *label), 0);
            crate::controls::install(dialog);
            refresh(dialog, state, true);
            SetFocus(edit);
            SendMessageW(edit, EM_SETSEL, 0, 0);
            0
        }
        WM_DPICHANGED | WM_DISPLAYCHANGE => {
            PostMessageW(dialog, REFRESH_DPI_LAYOUT, 0, 0);
            0
        }
        REFRESH_DPI_LAYOUT => {
            let state = GetWindowLongPtrW(dialog, CONTEXT) as *const Reader<'_>;
            if let Some(state) = state.as_ref() {
                refresh(dialog, state, true);
            }
            1
        }
        WM_COMMAND => match (wp as u16, (wp >> 16) as u32) {
            (SIZE | FONT, CBN_SELCHANGE) => {
                let state = GetWindowLongPtrW(dialog, CONTEXT) as *const Reader<'_>;
                if let Some(state) = state.as_ref() {
                    refresh(dialog, state, false);
                }
                1
            }
            (id, _) if i32::from(id) == IDOK || i32::from(id) == IDCANCEL => {
                EndDialog(dialog, 0);
                1
            }
            _ => 0,
        },
        WM_CLOSE => {
            EndDialog(dialog, 0);
            1
        }
        _ => 0,
    }
}

unsafe fn init_combo(control: HWND, labels: impl Iterator<Item = &'static str>, selected: usize) {
    for label in labels {
        SendMessageW(control, CB_ADDSTRING, 0, wide(label).as_ptr() as LPARAM);
    }
    SendMessageW(control, CB_SETCURSEL, selected, 0);
}

unsafe fn refresh(dialog: HWND, state: &Reader<'_>, relayout: bool) {
    let metrics = Layout::new(dialog);
    let edit = item(dialog, TEXT);
    let first_line = SendMessageW(edit, EM_GETFIRSTVISIBLELINE, 0, 0);
    let first_char = SendMessageW(edit, EM_LINEINDEX, first_line as WPARAM, 0);

    let size = SendMessageW(item(dialog, SIZE), CB_GETCURSEL, 0, 0) as usize;
    let font = SendMessageW(item(dialog, FONT), CB_GETCURSEL, 0, 0) as usize;
    let mut spec = LOGFONTW {
        lfHeight: -metrics.px(SIZES.get(size).unwrap_or(&SIZES[DEFAULT_SIZE]).1),
        lfCharSet: DEFAULT_CHARSET,
        lfQuality: ANTIALIASED_QUALITY,
        ..Default::default()
    };
    let face = FONTS.get(font).unwrap_or(&FONTS[0]).1;
    for (unit, value) in spec.lfFaceName.iter_mut().zip(face.encode_utf16()) {
        *unit = value;
    }
    let font = CreateFontIndirectW(&spec);
    if !font.is_null() {
        SendMessageW(edit, WM_SETFONT, font as WPARAM, 1);
        let previous = state.font.replace(font);
        if !previous.is_null() {
            DeleteObject(previous);
        }
    }

    if relayout {
        layout(dialog, &metrics);
    }
    set_detail_text_rect(edit, metrics.px(16));
    if first_char >= 0 {
        let target = SendMessageW(edit, EM_LINEFROMCHAR, first_char as WPARAM, 0);
        let current = SendMessageW(edit, EM_GETFIRSTVISIBLELINE, 0, 0);
        SendMessageW(edit, EM_LINESCROLL, 0, target - current);
    }
}

unsafe fn layout(dialog: HWND, metrics: &Layout) {
    let width = metrics.width(420, 740, metrics.px(700));
    let height = metrics.max_height().min(metrics.px(620));
    let pad = metrics.px(16);
    let combo_gap = metrics.px(12);
    let combo_width = metrics.px(154).min((width - pad * 2 - combo_gap) / 2);
    let right_combo = pad + combo_width + combo_gap;
    let article_y = metrics.px(78);

    metrics.resize(width, height);
    for (label, combo, x) in [(SIZE_LABEL, SIZE, pad), (FONT_LABEL, FONT, right_combo)] {
        place(item(dialog, label), x, pad, combo_width, metrics.px(20));
        place(
            item(dialog, combo),
            x,
            metrics.px(36),
            combo_width,
            metrics.px(135),
        );
    }
    place(
        item(dialog, TEXT),
        pad,
        article_y,
        width - pad * 2,
        height - article_y - metrics.px(48),
    );
    layout_buttons(metrics, width, height);
}
