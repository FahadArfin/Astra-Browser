use super::layout::{FontRole, ACCENT_SAMPLE, FOOTER_LINE};
use super::{
    send, swap_red_blue, wide, Editor, Page, COMMANDS, MODE, PAGE_THEME, SEARCH, TABS, THEME,
    TRACKING,
};
use std::cell::RefCell;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::rc::Rc;
use ui::theme::Theme;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Controls::{
    DRAWITEMSTRUCT, ODS_FOCUS, ODS_NOFOCUSRECT, ODS_SELECTED, TCM_GETCURFOCUS, TCM_GETCURSEL,
    TCM_GETITEMRECT, TCM_SETCURFOCUS, TCM_SETCURSEL, TCM_SETITEMSIZE, WM_MOUSELEAVE,
};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, IsWindowEnabled, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const NAVIGATION_SUBCLASS: usize = 1;

#[derive(Default)]
pub(super) struct Fonts([HFONT; 5]);

impl Fonts {
    unsafe fn new(hwnd: HWND) -> Self {
        let source = SendMessageW(hwnd, WM_GETFONT, 0, 0) as HFONT;
        let mut font = LOGFONTW::default();
        if GetObjectW(
            source,
            size_of::<LOGFONTW>() as i32,
            (&mut font as *mut LOGFONTW).cast(),
        ) == 0
        {
            let face = wide("Segoe UI");
            font.lfFaceName[..face.len()].copy_from_slice(&face);
        }
        font.lfWidth = 0;
        let dpi = GetDpiForWindow(hwnd);
        Self(
            [(14, 400), (22, 600), (16, 600), (12, 400), (13, 400)].map(|(height, weight)| {
                font.lfHeight = -px(height, dpi);
                font.lfWeight = weight;
                CreateFontIndirectW(&font)
            }),
        )
    }

    fn for_role(&self, role: FontRole) -> HFONT {
        self.0[role as usize]
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for font in self.0 {
            if !font.is_null() {
                unsafe { DeleteObject(font) };
            }
        }
    }
}

fn px(dip: i32, dpi: u32) -> i32 {
    let dpi = if dpi == 0 { 96 } else { dpi as i32 };
    (dip * dpi + 48) / 96
}

pub(super) unsafe fn refresh_fonts(hwnd: HWND, state: &RefCell<Editor>) {
    let fonts = Fonts::new(hwnd);
    let (controls, new, _old) = {
        let mut state = state.borrow_mut();
        let new = fonts.0;
        let old = std::mem::replace(&mut state.fonts, fonts);
        (Rc::clone(&state.controls), new, old)
    };
    let fallback = SendMessageW(hwnd, WM_GETFONT, 0, 0) as HFONT;
    for placement in controls.iter() {
        let control = GetDlgItem(hwnd, i32::from(placement.id));
        let font = new[placement.font as usize];
        let font = if font.is_null() { fallback } else { font };
        SendMessageW(control, WM_SETFONT, font as WPARAM, 1);
        if matches!(placement.font, FontRole::Note) {
            ui::controls::set_muted(control);
        }
    }
    let dpi = GetDpiForWindow(hwnd);
    for id in [THEME, PAGE_THEME, SEARCH, MODE, TRACKING] {
        send(
            hwnd,
            id,
            CB_SETITEMHEIGHT,
            WPARAM::MAX,
            px(26, dpi) as LPARAM,
        );
    }
    send(hwnd, COMMANDS, LB_SETITEMHEIGHT, 0, px(29, dpi) as LPARAM);
}

pub(super) unsafe fn refresh_accent(hwnd: HWND) {
    InvalidateRect(GetDlgItem(hwnd, i32::from(ACCENT_SAMPLE)), null(), 0);
}

unsafe fn fill(dc: HDC, rect: &RECT, color: u32) {
    let brush = CreateSolidBrush(color);
    if !brush.is_null() {
        FillRect(dc, rect, brush);
        DeleteObject(brush);
    }
}

unsafe fn round(dc: HDC, rect: RECT, color: u32, border: u32, radius: i32) {
    let brush = CreateSolidBrush(color);
    let pen = CreatePen(PS_SOLID, 1, border);
    if !brush.is_null() && !pen.is_null() {
        let old_brush = SelectObject(dc, brush);
        let old_pen = SelectObject(dc, pen);
        RoundRect(
            dc,
            rect.left,
            rect.top,
            rect.right,
            rect.bottom,
            radius,
            radius,
        );
        SelectObject(dc, old_pen);
        SelectObject(dc, old_brush);
    }
    if !pen.is_null() {
        DeleteObject(pen);
    }
    if !brush.is_null() {
        DeleteObject(brush);
    }
}

unsafe fn text(dc: HDC, label: &[u16], mut rect: RECT, color: u32, flags: DRAW_TEXT_FORMAT) {
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, color);
    DrawTextW(
        dc,
        label.as_ptr(),
        label.len() as i32,
        &mut rect,
        DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX | flags,
    );
}

fn inset(rect: RECT, x: i32, y: i32) -> RECT {
    RECT {
        left: rect.left + x,
        top: rect.top + y,
        right: rect.right - x,
        bottom: rect.bottom - y,
    }
}

unsafe fn fit_navigation(hwnd: HWND) {
    let mut bounds = RECT::default();
    if GetClientRect(hwnd, &mut bounds) == 0 {
        return;
    }
    let dpi = GetDpiForWindow(hwnd);
    // Leave room for the control's leading and trailing margins, so all six
    // Win32 items stay in the row without a scrollbar.
    let width = (bounds.right - px(10, dpi)) / Page::TABS.len() as i32;
    let height = px(32, dpi);
    if width > 0 {
        SendMessageW(hwnd, TCM_SETITEMSIZE, 0, (width | (height << 16)) as LPARAM);
    }
}

unsafe fn paint_navigation(hwnd: HWND, dc: HDC) {
    let mut bounds = RECT::default();
    if dc.is_null() || GetClientRect(hwnd, &mut bounds) == 0 {
        return;
    }
    let theme = Theme::for_window(hwnd);
    let dpi = GetDpiForWindow(hwnd);
    let line = RECT {
        top: bounds.bottom - px(1, dpi),
        ..bounds
    };
    fill(dc, &bounds, theme.surface);
    fill(dc, &line, theme.edge);

    let current = SendMessageW(hwnd, TCM_GETCURSEL, 0, 0);
    let focus = SendMessageW(hwnd, TCM_GETCURFOCUS, 0, 0);
    let focus_visible = GetFocus() == hwnd
        && SendMessageW(hwnd, WM_QUERYUISTATE, 0, 0) & UISF_HIDEFOCUS as isize == 0;
    let enabled = IsWindowEnabled(hwnd) != 0;
    let mut mouse = POINT::default();
    let mouse_here = enabled && GetCursorPos(&mut mouse) != 0 && WindowFromPoint(mouse) == hwnd;
    if mouse_here {
        MapWindowPoints(null_mut(), hwnd, &mut mouse, 1);
    }

    let saved = SaveDC(dc);
    if saved == 0 {
        return;
    }
    let font = SendMessageW(hwnd, WM_GETFONT, 0, 0) as HFONT;
    if !font.is_null() {
        SelectObject(dc, font);
    }

    for (index, (_, title)) in Page::TABS.iter().enumerate() {
        let mut item = RECT::default();
        if SendMessageW(
            hwnd,
            TCM_GETITEMRECT,
            index,
            &mut item as *mut RECT as LPARAM,
        ) == 0
        {
            continue;
        }
        let selected = current == index as isize;
        let hot = mouse_here && PtInRect(&item, mouse) != 0;
        let pill = inset(item, px(2, dpi), px(2, dpi));
        let color = if !enabled {
            theme.muted
        } else if selected {
            round(dc, pill, theme.selected, theme.selected, px(12, dpi));
            let center = (pill.left + pill.right) / 2;
            let indicator = RECT {
                left: center - px(9, dpi),
                right: center + px(9, dpi),
                top: pill.bottom - px(3, dpi),
                bottom: pill.bottom - px(1, dpi),
            };
            let marker = if theme.high {
                theme.selected_text
            } else {
                theme.primary
            };
            fill(dc, &indicator, marker);
            theme.selected_text
        } else if hot {
            round(dc, pill, theme.hover, theme.hover, px(12, dpi));
            theme.hover_text
        } else {
            theme.text
        };
        let label: Vec<_> = title.encode_utf16().collect();
        text(dc, &label, inset(item, px(2, dpi), 0), color, DT_CENTER);
        if focus_visible && focus == index as isize {
            DrawFocusRect(dc, &inset(pill, px(2, dpi), px(2, dpi)));
        }
    }
    RestoreDC(dc, saved);
}

unsafe extern "system" fn navigation_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    match message {
        WM_ERASEBKGND => return 1,
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut paint);
            paint_navigation(hwnd, dc);
            EndPaint(hwnd, &paint);
            return 0;
        }
        WM_PRINTCLIENT => {
            paint_navigation(hwnd, wparam as HDC);
            return 0;
        }
        WM_MOUSEMOVE => {
            let mut track = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            TrackMouseEvent(&mut track);
        }
        WM_NCDESTROY => {
            RemoveWindowSubclass(hwnd, Some(navigation_proc), id);
        }
        _ => {}
    }

    let result = DefSubclassProc(hwnd, message, wparam, lparam);
    match message {
        WM_SIZE | WM_SETFONT => fit_navigation(hwnd),
        WM_MOUSEMOVE | WM_MOUSELEAVE | WM_ENABLE | WM_SETFOCUS | WM_KILLFOCUS | WM_LBUTTONDOWN
        | WM_LBUTTONUP | WM_KEYDOWN | WM_UPDATEUISTATE | WM_SYSCOLORCHANGE | WM_THEMECHANGED
        | TCM_SETCURSEL | TCM_SETCURFOCUS => {
            InvalidateRect(hwnd, null(), 0);
        }
        _ => {}
    }
    result
}

pub(super) unsafe fn install_navigation(hwnd: HWND) {
    let control = GetDlgItem(hwnd, i32::from(TABS));
    if SetWindowSubclass(control, Some(navigation_proc), NAVIGATION_SUBCLASS, 0) != 0 {
        fit_navigation(control);
    }
}

unsafe fn draw_shortcut(item: &DRAWITEMSTRUCT, theme: Theme, font: HFONT) {
    let dc = item.hDC;
    let dpi = GetDpiForWindow(item.hwndItem);
    let row = item.rcItem;
    let selected = item.itemState & ODS_SELECTED != 0;
    let (background, foreground) = if selected {
        (theme.selected, theme.selected_text)
    } else {
        (theme.field, theme.text)
    };
    fill(dc, &row, background);

    let index = item.itemID as WPARAM;
    let length = SendMessageW(item.hwndItem, LB_GETTEXTLEN, index, 0);
    if length <= 0 || length > 4096 {
        return;
    }
    let mut label = vec![0; length as usize + 1];
    let written = SendMessageW(
        item.hwndItem,
        LB_GETTEXT,
        index,
        label.as_mut_ptr() as LPARAM,
    );
    if written <= 0 {
        return;
    }
    let label = String::from_utf16_lossy(&label[..written as usize]);
    let (command, binding) = label.split_once("  ·  ").unwrap_or((&label, ""));
    let binding_rect = RECT {
        left: row.left + (row.right - row.left) * 58 / 100,
        right: row.right - px(8, dpi),
        ..row
    };
    let command_rect = RECT {
        left: row.left + px(10, dpi),
        right: binding_rect.left - px(10, dpi),
        ..row
    };
    let saved = SaveDC(dc);
    if saved == 0 {
        return;
    }
    if !font.is_null() {
        SelectObject(dc, font);
    }
    let command: Vec<_> = command.encode_utf16().collect();
    let binding: Vec<_> = binding.encode_utf16().collect();
    text(dc, &command, command_rect, foreground, DT_LEFT);
    text(
        dc,
        &binding,
        binding_rect,
        if selected { foreground } else { theme.muted },
        DT_LEFT,
    );
    if item.itemState & (ODS_FOCUS | ODS_NOFOCUSRECT) == ODS_FOCUS {
        DrawFocusRect(dc, &inset(row, px(2, dpi), px(1, dpi)));
    }
    RestoreDC(dc, saved);
}

pub(super) unsafe fn draw_item(hwnd: HWND, state: &RefCell<Editor>, item: &DRAWITEMSTRUCT) -> bool {
    let theme = Theme::for_window(hwnd);
    let dpi = GetDpiForWindow(hwnd);
    match item.CtlID as u16 {
        ACCENT_SAMPLE => {
            fill(item.hDC, &item.rcItem, theme.surface);
            let color = swap_red_blue(state.borrow().settings.accent);
            let sample = inset(item.rcItem, px(4, dpi), px(6, dpi));
            round(item.hDC, sample, color, theme.edge, px(8, dpi));
        }
        FOOTER_LINE => {
            let line = RECT {
                bottom: item.rcItem.top + px(1, dpi),
                ..item.rcItem
            };
            fill(item.hDC, &item.rcItem, theme.surface);
            fill(item.hDC, &line, theme.edge);
        }
        COMMANDS => {
            let font = state.borrow().fonts.for_role(FontRole::Body);
            draw_shortcut(item, theme, font);
        }
        _ => return false,
    }
    true
}
