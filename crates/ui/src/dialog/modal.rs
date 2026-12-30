use std::cell::OnceCell;
use std::mem::size_of;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    DrawTextW, GetDC, GetMonitorInfoW, GetTextExtentPoint32W, GetTextMetricsW, MonitorFromWindow,
    ReleaseDC, SelectObject, DT_CALCRECT, DT_NOPREFIX, DT_WORDBREAK, HDC, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, TEXTMETRICW,
};
use windows_sys::Win32::UI::Controls::{
    ShowScrollBar, EM_GETLINECOUNT, EM_SETLIMITTEXT, EM_SETMARGINS, EM_SETRECTNP, EM_SETSEL,
};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::{wide, Template};

pub(super) const LABEL: u16 = u16::MAX;
pub(super) const SS_NOPREFIX: u32 = 0x0080;
pub(super) const REFRESH_DPI_LAYOUT: u32 = WM_APP + 1;
pub(super) const CONTEXT: i32 = (2 * size_of::<isize>()) as i32;

// Ordinals for standard Win32 dialog item classes.
const BUTTON: u16 = 0x0080;
pub(super) const EDIT: u16 = 0x0081;
pub(super) const STATIC: u16 = 0x0082;
pub(super) const LISTBOX: u16 = 0x0083;

pub(super) const TEXT: u16 = 100;
const GUTTER: i32 = 16;
const FOOTER: i32 = 48;
const FIELD_HEIGHT: i32 = 32;
const BUTTON_WIDTH: i32 = 84;
const BUTTON_GAP: i32 = 8;

pub fn ask(hwnd: HWND, title: &str, prompt: &str, initial: &str) -> Option<String> {
    ask_field(hwnd, title, prompt, initial, false)
}

pub fn ask_secret(hwnd: HWND, title: &str, prompt: &str) -> Option<String> {
    ask_field(hwnd, title, prompt, "", true)
}

fn ask_field(hwnd: HWND, title: &str, prompt: &str, initial: &str, secret: bool) -> Option<String> {
    let mut template = compact_template(title);
    template.add(STATIC, LABEL, SS_NOPREFIX, 0, [8, 8, 220, 12], prompt);
    let style = if secret { ES_PASSWORD } else { 0 };
    template.add(
        EDIT,
        TEXT,
        WS_TABSTOP | (ES_AUTOHSCROLL | style) as u32,
        WS_EX_CLIENTEDGE,
        [8, 24, 220, 20],
        "",
    );
    add_buttons(&mut template, "OK", Some("Cancel"), true);
    let answer = OnceCell::new();
    let state = Modal::Ask {
        prompt,
        initial,
        secret,
        answer: &answer,
    };
    show(template, hwnd, &state);
    answer.into_inner()
}

pub fn info(hwnd: HWND, title: &str, text: &str) {
    detail(hwnd, title, text, Detail::Info);
}

pub fn report(hwnd: HWND, title: &str, text: &str) {
    detail(hwnd, title, text, Detail::Report);
}

pub fn confirm(hwnd: HWND, title: &str, text: &str) -> bool {
    detail(hwnd, title, text, Detail::Confirm)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Detail {
    Info,
    Report,
    Confirm,
}

fn detail(hwnd: HWND, title: &str, text: &str, kind: Detail) -> bool {
    let mut template = compact_template(title);
    let report = kind == Detail::Report;
    template.add(
        EDIT,
        TEXT,
        WS_TABSTOP | (ES_MULTILINE | ES_AUTOVSCROLL | ES_READONLY) as u32 | WS_VSCROLL,
        if report { WS_EX_CLIENTEDGE } else { 0 },
        [8, 8, 220, 48],
        "",
    );
    if kind == Detail::Confirm {
        add_buttons(&mut template, "Yes", Some("No"), false);
    } else {
        add_buttons(&mut template, "Close", None, true);
    }
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    show(template, hwnd, &Modal::Detail { text: &text, kind }) == 1
}

enum Modal<'a> {
    Ask {
        prompt: &'a str,
        initial: &'a str,
        secret: bool,
        answer: &'a OnceCell<String>,
    },
    Detail {
        text: &'a str,
        kind: Detail,
    },
}

fn show(template: Template, owner: HWND, state: &Modal<'_>) -> isize {
    // The dialog manager's modal loop keeps this borrow live through destruction.
    unsafe {
        template.show_custom(
            owner,
            Some(dialog_proc),
            state as *const Modal<'_> as LPARAM,
        )
    }
}

unsafe extern "system" fn dialog_proc(dialog: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> isize {
    match message {
        WM_INITDIALOG => {
            SetWindowLongPtrW(dialog, CONTEXT, lp);
            let state = &*(lp as *const Modal<'_>);
            let edit = item(dialog, TEXT);
            let limit = if matches!(state, Modal::Ask { secret: true, .. }) {
                1024
            } else {
                0
            };
            SendMessageW(edit, EM_SETLIMITTEXT, limit, 0);
            match state {
                Modal::Ask { initial, .. } => {
                    SetWindowTextW(edit, wide(initial).as_ptr());
                }
                Modal::Detail { text, .. } => {
                    SetWindowTextW(edit, wide(&text.replace('\n', "\r\n")).as_ptr());
                }
            }
            SetWindowSubclass(edit, Some(select_all_proc), 0, 0);
            crate::controls::install(dialog);
            layout_modal(dialog, state);
            SetFocus(edit);
            let selection_end = if matches!(state, Modal::Ask { .. }) {
                -1
            } else {
                0
            };
            SendMessageW(edit, EM_SETSEL, 0, selection_end);
            0
        }
        WM_DPICHANGED | WM_DISPLAYCHANGE => {
            PostMessageW(dialog, REFRESH_DPI_LAYOUT, 0, 0);
            0
        }
        REFRESH_DPI_LAYOUT => {
            let state = GetWindowLongPtrW(dialog, CONTEXT) as *const Modal<'_>;
            if let Some(state) = state.as_ref() {
                layout_modal(dialog, state);
            }
            1
        }
        WM_COMMAND if (wp & 0xffff) as i32 == IDOK => {
            let state = GetWindowLongPtrW(dialog, CONTEXT) as *const Modal<'_>;
            if let Some(Modal::Ask { answer, secret, .. }) = state.as_ref() {
                let edit = item(dialog, TEXT);
                let _ = answer.set(read_control_text(edit, *secret));
            }
            EndDialog(dialog, 1);
            1
        }
        WM_COMMAND if (wp & 0xffff) as i32 == IDCANCEL => {
            EndDialog(dialog, 0);
            1
        }
        WM_CLOSE => {
            EndDialog(dialog, 0);
            1
        }
        WM_DESTROY => {
            let state = GetWindowLongPtrW(dialog, CONTEXT) as *const Modal<'_>;
            if matches!(state.as_ref(), Some(Modal::Ask { secret: true, .. })) {
                SetWindowTextW(item(dialog, TEXT), [0].as_ptr());
            }
            0
        }
        _ => 0,
    }
}

unsafe fn layout_modal(dialog: HWND, state: &Modal<'_>) {
    let metrics = Layout::new(dialog);
    let edit = item(dialog, TEXT);
    let pad = metrics.px(GUTTER);
    let footer = metrics.px(FOOTER);
    match state {
        Modal::Ask { prompt, .. } => {
            let label = item(dialog, LABEL);
            let width = metrics.width(380, 460, text_width(edit, prompt) + pad * 2);
            let content_width = (width - pad * 2).max(1);
            let available = metrics.max_height() - pad - metrics.px(FIELD_HEIGHT + 8) - footer;
            let prompt_height =
                wrapped_height(label, prompt, content_width).min(available.max(metrics.px(20)));
            let edit_y = pad + prompt_height + metrics.px(8);
            let edit_height = metrics.px(FIELD_HEIGHT);
            let height = edit_y + edit_height + footer;
            metrics.resize(width, height);
            place(label, pad, pad, content_width, prompt_height);
            place(edit, pad, edit_y, content_width, edit_height);
            edit_margin(edit, metrics.px(8));
            layout_buttons(&metrics, width, height);
        }
        Modal::Detail { text, kind } => {
            let report = *kind == Detail::Report;
            let body_pad = if report { metrics.px(9) } else { 0 };
            let width_hint = text_width(edit, text) + (pad + body_pad) * 2;
            let (min, max, height_limit) = if report {
                (450, 660, 416)
            } else {
                (324, 506, 258)
            };
            let width = metrics.width(min, max, width_hint);
            let content_width = (width - pad * 2).max(1);
            let max_height = (metrics.max_height() - pad - footer)
                .clamp(metrics.px(28), metrics.px(height_limit));
            let text_height = wrapped_height(edit, text, (content_width - body_pad * 2 - 4).max(1));
            let vertical_pad = metrics.px(if report { 20 } else { 6 });
            let height = (text_height + vertical_pad).clamp(metrics.px(28), max_height);

            metrics.resize(width, height + pad + footer);
            place(edit, pad, pad, content_width, height);
            ShowScrollBar(
                edit,
                SB_VERT,
                i32::from(text_height + vertical_pad > height),
            );
            if let Some(area) = set_detail_text_rect(edit, body_pad) {
                // Windows' edit wraps some strings differently from DrawTextW.
                // Keep scrolling available if the real formatting area overflows.
                let lines = SendMessageW(edit, EM_GETLINECOUNT, 0, 0).max(1);
                let scroll = lines.saturating_mul(line_height(edit) as isize)
                    > (area.bottom - area.top) as isize;
                if scroll && text_height + vertical_pad <= height {
                    ShowScrollBar(edit, SB_VERT, 1);
                    set_detail_text_rect(edit, body_pad);
                }
            }
            layout_buttons(&metrics, width, height + pad + footer);
        }
    }
}

pub(super) unsafe fn set_detail_text_rect(edit: HWND, pad: i32) -> Option<RECT> {
    let mut area = RECT::default();
    if GetClientRect(edit, &mut area) == 0 {
        return None;
    }
    area.left += pad;
    area.right = (area.right - pad).max(area.left + 1);
    area.top += pad;
    SendMessageW(edit, EM_SETRECTNP, 0, &area as *const RECT as LPARAM);
    Some(area)
}

pub(super) fn compact_template(title: &str) -> Template {
    // Real physical placement uses the dialog's current monitor and font.
    Template::with_point_size(title, 236, 100, 10)
}

pub(super) fn add_buttons(
    template: &mut Template,
    action: &str,
    cancel: Option<&str>,
    default_action: bool,
) {
    let mut add = |id, text, default| {
        let style = if default {
            BS_DEFPUSHBUTTON
        } else {
            BS_PUSHBUTTON
        };
        template.add(
            BUTTON,
            id as u16,
            WS_TABSTOP | style as u32,
            0,
            [168, 72, 60, 20],
            text,
        );
    };
    add(IDOK, action, default_action);
    if let Some(cancel) = cancel {
        add(IDCANCEL, cancel, !default_action);
    }
}

pub(super) unsafe fn layout_buttons(metrics: &Layout, width: i32, height: i32) {
    let accept = GetDlgItem(metrics.dialog, IDOK);
    let cancel = GetDlgItem(metrics.dialog, IDCANCEL);
    let right = width - metrics.px(GUTTER);
    let button_width = metrics.px(BUTTON_WIDTH);
    let y = height - metrics.px(FOOTER - 4);
    let button_height = metrics.px(32);
    let mut x = right - button_width;
    if !cancel.is_null() {
        place(cancel, x, y, button_width, button_height);
        x -= button_width + metrics.px(BUTTON_GAP);
    }
    place(accept, x, y, button_width, button_height);
}

pub(super) struct Layout {
    dialog: HWND,
    dpi: u32,
    anchor: Option<RECT>,
    work: RECT,
    window: RECT,
    frame_width: i32,
    frame_height: i32,
}

impl Layout {
    pub(super) unsafe fn new(dialog: HWND) -> Self {
        let mut window = RECT::default();
        let mut client = RECT::default();
        GetWindowRect(dialog, &mut window);
        GetClientRect(dialog, &mut client);
        let anchor = super::flyout::anchor(dialog);
        let mut monitor = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let handle = MonitorFromWindow(dialog, MONITOR_DEFAULTTONEAREST);
        let work = if let Some(anchor) = anchor {
            super::flyout::work_area(anchor)
        } else if GetMonitorInfoW(handle, &mut monitor) != 0 {
            monitor.rcWork
        } else {
            RECT {
                right: GetSystemMetrics(SM_CXSCREEN),
                bottom: GetSystemMetrics(SM_CYSCREEN),
                ..Default::default()
            }
        };
        Self {
            dialog,
            dpi: window_dpi(dialog),
            anchor,
            work,
            window,
            frame_width: (window.right - window.left - client.right).max(0),
            frame_height: (window.bottom - window.top - client.bottom).max(0),
        }
    }

    pub(super) fn px(&self, dip: i32) -> i32 {
        scale(self.dpi, dip)
    }

    pub(super) fn width(&self, min: i32, max: i32, preferred: i32) -> i32 {
        let available = self.work.right - self.work.left - self.frame_width - self.px(16);
        let title_width = if self.anchor.is_some() {
            unsafe { super::flyout::header_width(self.dialog) }
        } else {
            0
        };
        preferred
            .max(title_width)
            .clamp(self.px(min), self.px(max))
            .min(available.max(1))
    }

    pub(super) fn max_height(&self) -> i32 {
        if let Some(anchor) = self.anchor {
            return (super::flyout::available_height(anchor, self.work, self.dpi)
                - self.frame_height)
                .max(1);
        }
        (self.work.bottom - self.work.top - self.frame_height - self.px(16)).max(1)
    }

    pub(super) unsafe fn content_top(&self) -> i32 {
        self.anchor
            .map_or(0, |_| super::flyout::header_height(self.dialog))
    }

    pub(super) unsafe fn resize(&self, width: i32, height: i32) {
        let width = width + self.frame_width;
        let height = height + self.frame_height;
        if let Some(anchor) = self.anchor {
            super::flyout::place_dialog(self.dialog, anchor, self.work, self.dpi, width, height, 0);
            return;
        }
        let left = (self.window.left + (self.window.right - self.window.left - width) / 2).clamp(
            self.work.left,
            (self.work.right - width).max(self.work.left),
        );
        let top = (self.window.top + (self.window.bottom - self.window.top - height) / 2).clamp(
            self.work.top,
            (self.work.bottom - height).max(self.work.top),
        );
        SetWindowPos(
            self.dialog,
            null_mut(),
            left,
            top,
            width,
            height,
            SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER,
        );
    }
}

pub(super) fn window_dpi(hwnd: HWND) -> u32 {
    match unsafe { GetDpiForWindow(hwnd) } {
        0 => 96,
        dpi => dpi,
    }
}

pub(super) fn scale(dpi: u32, dip: i32) -> i32 {
    (dip * dpi as i32 + 48) / 96
}

pub(super) unsafe fn item(dialog: HWND, id: u16) -> HWND {
    GetDlgItem(dialog, i32::from(id))
}

pub(super) unsafe fn place(control: HWND, x: i32, y: i32, width: i32, height: i32) {
    if !control.is_null() {
        SetWindowPos(
            control,
            null_mut(),
            x,
            y,
            width.max(1),
            height.max(1),
            SWP_NOACTIVATE | SWP_NOZORDER,
        );
    }
}

pub(super) unsafe fn with_control_font<T>(
    control: HWND,
    measure: impl FnOnce(HDC) -> T,
) -> Option<T> {
    let dc = GetDC(control);
    if dc.is_null() {
        return None;
    }
    let font = SendMessageW(control, WM_GETFONT, 0, 0);
    let old = if font != 0 {
        SelectObject(dc, font as _)
    } else {
        null_mut()
    };
    let result = measure(dc);
    if !old.is_null() {
        SelectObject(dc, old);
    }
    ReleaseDC(control, dc);
    Some(result)
}

pub(super) unsafe fn advance(dc: HDC, text: &[u16]) -> i32 {
    let mut size = SIZE::default();
    GetTextExtentPoint32W(
        dc,
        text.as_ptr(),
        text.len().min(i32::MAX as usize) as i32,
        &mut size,
    );
    size.cx
}

unsafe fn line_height(control: HWND) -> i32 {
    with_control_font(control, |dc| {
        let mut line = TEXTMETRICW::default();
        GetTextMetricsW(dc, &mut line);
        line.tmHeight.max(1)
    })
    .unwrap_or_else(|| scale(window_dpi(control), 18))
}

pub(super) unsafe fn text_width(control: HWND, text: &str) -> i32 {
    with_control_font(control, |dc| {
        text.lines()
            .take(64)
            .map(|line| {
                let text = wide(line);
                advance(dc, &text[..text.len() - 1])
            })
            .max()
            .unwrap_or(0)
    })
    .unwrap_or(0)
}

pub(super) unsafe fn wrapped_height(control: HWND, text: &str, width: i32) -> i32 {
    with_control_font(control, |dc| {
        let mut rect = RECT {
            right: width,
            ..Default::default()
        };
        let units = wide(text);
        DrawTextW(
            dc,
            units.as_ptr(),
            -1,
            &mut rect,
            DT_CALCRECT | DT_NOPREFIX | DT_WORDBREAK,
        );
        (rect.bottom - rect.top).max(0)
    })
    .unwrap_or_else(|| scale(window_dpi(control), 20))
}

pub(super) unsafe fn edit_margin(edit: HWND, width: i32) {
    let margin = width as u16 as LPARAM;
    SendMessageW(
        edit,
        EM_SETMARGINS,
        (EC_LEFTMARGIN | EC_RIGHTMARGIN) as WPARAM,
        margin | (margin << 16),
    );
}

pub(super) unsafe extern "system" fn select_all_proc(
    edit: HWND,
    message: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    match message {
        WM_NCDESTROY => {
            RemoveWindowSubclass(edit, Some(select_all_proc), id);
        }
        WM_CHAR if wp == 1 => {
            SendMessageW(edit, EM_SETSEL, 0, -1);
            return 0;
        }
        _ => {}
    }
    DefSubclassProc(edit, message, wp, lp)
}

pub(super) unsafe fn control_text(hwnd: HWND) -> String {
    read_control_text(hwnd, false)
}

unsafe fn read_control_text(hwnd: HWND, secret: bool) -> String {
    let length = GetWindowTextLengthW(hwnd).max(0);
    let capacity = length.saturating_add(1);
    let mut units = vec![0u16; capacity as usize];
    let count = GetWindowTextW(hwnd, units.as_mut_ptr(), capacity).max(0) as usize;
    let text = String::from_utf16_lossy(&units[..count]);
    if secret {
        for unit in &mut units {
            std::ptr::write_volatile(unit, 0);
        }
        SetWindowTextW(hwnd, [0].as_ptr());
    }
    text
}
