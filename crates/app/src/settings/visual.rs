use super::layout::{px, FontRole, ACCENT_SAMPLE, HEADER, PAGE_SCROLLBAR};
use super::{
    send, swap_red_blue, wide, Editor, BACKGROUND, COMMANDS, MODE, PAGE_THEME, SEARCH, THEME,
    TRACKING,
};
use std::cell::RefCell;
use std::mem::size_of;
use std::ptr::null;
use std::rc::Rc;
use ui::theme::Theme;
use ui::vector;
use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Controls::{
    DRAWITEMSTRUCT, ODS_FOCUS, ODS_NOFOCUSRECT, ODS_SELECTED, WM_MOUSELEAVE,
};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows_sys::Win32::UI::Shell::{
    DefSubclassProc, GetWindowSubclass, RemoveWindowSubclass, SetWindowSubclass,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const SCROLLBAR_SUBCLASS: usize = 1;
const BACKDROP_SUBCLASS: usize = 2;

#[derive(Default, PartialEq)]
struct Backdrop {
    gutter: Option<[i32; 4]>,
    cards: Vec<[i32; 4]>,
}

pub(super) unsafe fn set_cards(hwnd: HWND, gutter: Option<[i32; 4]>, cards: Vec<[i32; 4]>) {
    let mut reference = 0;
    if GetWindowSubclass(hwnd, Some(backdrop_proc), BACKDROP_SUBCLASS, &mut reference) != 0 {
        let backdrop = &mut *(reference as *mut Backdrop);
        let updated = Backdrop { gutter, cards };
        if *backdrop != updated {
            *backdrop = updated;
            InvalidateRect(hwnd, null(), 1);
        }
    }
}

unsafe extern "system" fn backdrop_proc(
    hwnd: HWND,
    message: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    reference: usize,
) -> LRESULT {
    let backdrop = reference as *mut Backdrop;
    if message == WM_NCDESTROY {
        RemoveWindowSubclass(hwnd, Some(backdrop_proc), id);
        let result = DefSubclassProc(hwnd, message, wp, lp);
        drop(Box::from_raw(backdrop));
        return result;
    }
    if message == WM_ERASEBKGND {
        if let Some(gutter) = (*backdrop).gutter {
            let theme = Theme::for_window(hwnd);
            let mut client = RECT::default();
            if !theme.high && GetClientRect(hwnd, &mut client) != 0 {
                let dc = wp as HDC;
                fill(dc, &client, theme.tray);
                fill(dc, &rect(gutter), theme.tray);
                let radius = px(22, GetDpiForWindow(hwnd));
                for &card in &(*backdrop).cards {
                    round(dc, rect(card), theme.surface, theme.edge, radius);
                }
                return 1;
            }
        }
    }
    DefSubclassProc(hwnd, message, wp, lp)
}

fn rect([left, top, right, bottom]: [i32; 4]) -> RECT {
    RECT {
        left,
        top,
        right,
        bottom,
    }
}

#[derive(Default)]
pub(super) struct Fonts([HFONT; 6]);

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
        font.lfQuality = ANTIALIASED_QUALITY;
        let dpi = GetDpiForWindow(hwnd);
        Self(
            [
                (14, 400),
                (19, 600),
                (14, 600),
                (13, 400),
                (14, 400),
                (24, 650),
            ]
            .map(|(height, weight)| {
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

pub(super) unsafe fn refresh_fonts(hwnd: HWND, state: &RefCell<Editor>) {
    let mut reference = 0;
    if GetWindowSubclass(hwnd, Some(backdrop_proc), BACKDROP_SUBCLASS, &mut reference) == 0 {
        let backdrop = Box::into_raw(Box::<Backdrop>::default());
        if SetWindowSubclass(
            hwnd,
            Some(backdrop_proc),
            BACKDROP_SUBCLASS,
            backdrop as usize,
        ) == 0
        {
            drop(Box::from_raw(backdrop));
        }
    }
    SetWindowSubclass(
        GetDlgItem(hwnd, i32::from(PAGE_SCROLLBAR)),
        Some(scrollbar_proc),
        SCROLLBAR_SUBCLASS,
        0,
    );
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
    for id in [
        THEME,
        PAGE_THEME,
        SEARCH,
        MODE,
        TRACKING,
        BACKGROUND,
        super::CATEGORY_COMBO,
    ] {
        send(
            hwnd,
            id,
            CB_SETITEMHEIGHT,
            WPARAM::MAX,
            px(27, dpi) as LPARAM,
        );
        send(hwnd, id, CB_SETITEMHEIGHT, 0, px(27, dpi) as LPARAM);
    }
    send(hwnd, COMMANDS, LB_SETITEMHEIGHT, 0, px(32, dpi) as LPARAM);
}

pub(super) unsafe fn refresh_accent(hwnd: HWND) {
    for id in [ACCENT_SAMPLE, super::THEME_PREVIEW] {
        let child = GetDlgItem(hwnd, i32::from(id));
        if !child.is_null() {
            InvalidateRect(child, null(), 0);
        }
    }
}

unsafe fn fill(dc: HDC, rect: &RECT, color: u32) {
    let brush = CreateSolidBrush(color);
    if !brush.is_null() {
        FillRect(dc, rect, brush);
        DeleteObject(brush);
    }
}

unsafe fn round(dc: HDC, rect: RECT, color: u32, border: u32, diameter: i32) {
    if rect.right <= rect.left || rect.bottom <= rect.top {
        return;
    }
    let stroke = (color != border).then_some((border, 1.0));
    if vector::rounded(dc, rect, diameter as f32 / 2.0, color, stroke) {
        return;
    }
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
            diameter,
            diameter,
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

pub(super) unsafe fn stroke(dc: HDC, points: &[(i32, i32)], color: COLORREF, width: i32) {
    if vector::polyline(dc, points, color, width as f32) {
        return;
    }
    let pen = CreatePen(PS_SOLID, width, color);
    if !pen.is_null() {
        let old = SelectObject(dc, pen);
        let points: Vec<_> = points.iter().map(|&(x, y)| POINT { x, y }).collect();
        Polyline(dc, points.as_ptr(), points.len() as i32);
        SelectObject(dc, old);
        DeleteObject(pen);
    }
}

pub(super) unsafe fn outline_ellipse(dc: HDC, bounds: RECT, color: COLORREF, width: i32) {
    if vector::ellipse_outline(dc, bounds, color, width as f32) {
        return;
    }
    let pen = CreatePen(PS_SOLID, width, color);
    if !pen.is_null() {
        let old_pen = SelectObject(dc, pen);
        let old_brush = SelectObject(dc, GetStockObject(NULL_BRUSH));
        Ellipse(dc, bounds.left, bounds.top, bounds.right, bounds.bottom);
        SelectObject(dc, old_brush);
        SelectObject(dc, old_pen);
        DeleteObject(pen);
    }
}

// Keep native input handling, range, hit testing and accessibility for this control.
unsafe extern "system" fn scrollbar_proc(
    hwnd: HWND,
    message: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    if message == WM_NCDESTROY {
        RemoveWindowSubclass(hwnd, Some(scrollbar_proc), id);
        return DefSubclassProc(hwnd, message, wp, lp);
    }
    let theme = Theme::for_window(hwnd);
    if theme.high {
        return DefSubclassProc(hwnd, message, wp, lp);
    }
    match message {
        WM_ERASEBKGND => return 1,
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut paint);
            paint_scrollbar(hwnd, dc, theme);
            EndPaint(hwnd, &paint);
            return 0;
        }
        WM_PRINTCLIENT => {
            paint_scrollbar(hwnd, wp as HDC, theme);
            return 0;
        }
        WM_MOUSEMOVE => {
            let mut tracking = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            TrackMouseEvent(&mut tracking);
        }
        _ => {}
    }
    let result = DefSubclassProc(hwnd, message, wp, lp);
    if matches!(
        message,
        WM_MOUSEMOVE
            | WM_MOUSELEAVE
            | WM_SETFOCUS
            | WM_KILLFOCUS
            | WM_CAPTURECHANGED
            | WM_THEMECHANGED
            | WM_UPDATEUISTATE
    ) {
        InvalidateRect(hwnd, null(), 1);
    }
    result
}

unsafe fn paint_scrollbar(hwnd: HWND, dc: HDC, theme: Theme) {
    let mut rect = RECT::default();
    if dc.is_null() || GetClientRect(hwnd, &mut rect) == 0 {
        return;
    }
    let mut bar = SCROLLBARINFO {
        cbSize: size_of::<SCROLLBARINFO>() as u32,
        ..SCROLLBARINFO::default()
    };
    let mut cursor = POINT::default();
    let hovered = GetCursorPos(&mut cursor) != 0 && WindowFromPoint(cursor) == hwnd;
    let engaged = hovered || GetCapture() == hwnd;
    let show_focus = GetFocus() == hwnd
        && SendMessageW(hwnd, WM_QUERYUISTATE, 0, 0) & UISF_HIDEFOCUS as isize == 0;
    let dpi = GetDpiForWindow(hwnd);
    fill(dc, &rect, theme.surface);
    if GetScrollBarInfo(hwnd, OBJID_CLIENT, &mut bar) == 0
        || bar.xyThumbBottom <= bar.xyThumbTop
        || bar.xyThumbTop >= rect.bottom
    {
        // A new or offscreen HWND can have a valid native scroll range
        // before Windows exposes its accessibility thumb rectangle.
        let mut range = SCROLLINFO {
            cbSize: size_of::<SCROLLINFO>() as u32,
            fMask: SIF_RANGE | SIF_POS | SIF_PAGE,
            ..Default::default()
        };
        if GetScrollInfo(hwnd, SB_CTL, &mut range) == 0 {
            return;
        }
        let length = (range.nMax - range.nMin + 1).max(1);
        let visible = (range.nPage as i32).clamp(1, length);
        let cap = GetSystemMetrics(SM_CYVSCROLL).clamp(0, rect.bottom / 2);
        let track = rect.bottom - 2 * cap;
        if track <= 0 || length <= visible {
            return;
        }
        let height = (track * visible / length).clamp(px(10, dpi).min(track), track);
        let offset = (range.nPos - range.nMin).clamp(0, length - visible);
        bar.dxyLineButton = cap;
        bar.xyThumbTop = cap + (track - height) * offset / (length - visible);
        bar.xyThumbBottom = bar.xyThumbTop + height;
    }

    let padding = px(if engaged || show_focus { 4 } else { 6 }, dpi);
    let track = inset(rect, padding, 0);
    if engaged || show_focus {
        round(dc, track, theme.hover, theme.hover, px(9, dpi));
    }
    let thumb = RECT {
        top: bar.xyThumbTop.clamp(0, rect.bottom),
        bottom: bar.xyThumbBottom.clamp(0, rect.bottom),
        ..track
    };
    if thumb.bottom > thumb.top && thumb.right > thumb.left {
        round(dc, thumb, theme.muted, theme.muted, px(9, dpi));
    }
    if engaged || show_focus {
        let width = px(1, dpi).max(1);
        let x = (rect.left + rect.right) / 2;
        let rise = px(2, dpi);
        let arm = px(3, dpi);
        let edge = (bar.dxyLineButton / 2).max(px(5, dpi));
        for (y, direction) in [(edge, -1), (rect.bottom - edge, 1)] {
            let points = [(x - arm, y), (x, y + direction * rise), (x + arm, y)];
            stroke(dc, &points, theme.text, width);
        }
    }
    if show_focus {
        DrawFocusRect(dc, &inset(rect, 1, 1));
    }
}

unsafe fn text(dc: HDC, label: &str, mut rect: RECT, color: u32) {
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, color);
    let units: Vec<_> = label.encode_utf16().collect();
    ui::text::label(
        dc,
        &units,
        &mut rect,
        DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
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
        left: row.left + (row.right - row.left) * 60 / 100,
        right: row.right - px(8, dpi),
        ..row
    };
    let command_rect = RECT {
        left: row.left + px(10, dpi),
        right: binding_rect.left - px(9, dpi),
        ..row
    };
    let saved = SaveDC(dc);
    if saved == 0 {
        return;
    }
    if !font.is_null() {
        SelectObject(dc, font);
    }
    text(dc, command, command_rect, foreground);
    text(
        dc,
        binding,
        binding_rect,
        if selected { foreground } else { theme.muted },
    );
    if item.itemState & (ODS_FOCUS | ODS_NOFOCUSRECT) == ODS_FOCUS {
        DrawFocusRect(dc, &inset(row, px(2, dpi), px(1, dpi)));
    }
    RestoreDC(dc, saved);
}

unsafe fn draw_identity(
    hwnd: HWND,
    state: &RefCell<Editor>,
    item: &DRAWITEMSTRUCT,
    theme: Theme,
    dpi: u32,
) {
    let dc = item.hDC;
    let saved = SaveDC(dc);
    if saved == 0 {
        return;
    }
    let p = |d| px(d, dpi);
    let (title, note, initial) = {
        let editor = state.borrow();
        (
            editor.fonts.for_role(FontRole::Title),
            editor.fonts.for_role(FontRole::Note),
            editor.fonts.for_role(FontRole::RailTitle),
        )
    };
    let label = super::read_text(hwnd, super::PROFILE_IDENTITY);
    let (name, detail) = label.split_once('\n').unwrap_or((&label, ""));
    fill(dc, &item.rcItem, theme.surface);
    let y = item.rcItem.bottom / 2;
    let radius = p(28);
    let disc = RECT {
        left: 0,
        top: y - radius,
        right: radius * 2,
        bottom: y + radius,
    };
    round(dc, disc, theme.primary, theme.primary, radius * 2);
    SelectObject(dc, initial);
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, theme.primary_text);
    let glyph: Vec<_> = name
        .chars()
        .find(|c| c.is_alphanumeric())
        .unwrap_or('A')
        .to_uppercase()
        .take(1)
        .collect::<String>()
        .encode_utf16()
        .collect();
    let mut centered = disc;
    ui::text::label(
        dc,
        &glyph,
        &mut centered,
        DT_SINGLELINE | DT_NOPREFIX | DT_CENTER | DT_VCENTER,
    );
    let content = RECT {
        left: p(74),
        top: y - p(25),
        right: item.rcItem.right,
        bottom: y + p(1),
    };
    SelectObject(dc, title);
    text(dc, name, content, theme.text);
    SelectObject(dc, note);
    text(
        dc,
        detail,
        RECT {
            top: y + p(3),
            bottom: y + p(25),
            ..content
        },
        theme.muted,
    );
    RestoreDC(dc, saved);
}

unsafe fn draw_canvas(hwnd: HWND, item: &DRAWITEMSTRUCT, theme: Theme, dpi: u32) {
    let dc = item.hDC;
    let saved = SaveDC(dc);
    if saved == 0 {
        return;
    }
    let p = |d| px(d, dpi);
    let id = item.CtlID as u16;
    let mut bounds = item.rcItem;
    fill(dc, &bounds, theme.tray);
    if id != HEADER {
        let font = SendMessageW(item.hwndItem, WM_GETFONT, 0, 0) as HFONT;
        if !font.is_null() {
            SelectObject(dc, font);
        }
        let is_jump = (super::JUMP_ZOOM..=super::JUMP_WALLPAPER).contains(&id);
        let mut ink = if id == super::SAVE_STATUS {
            theme.muted
        } else {
            theme.text
        };
        if is_jump {
            let focused = item.itemState & ODS_FOCUS != 0 && item.itemState & ODS_NOFOCUSRECT == 0;
            let active = item.itemState
                & (ODS_SELECTED | windows_sys::Win32::UI::Controls::ODS_HOTLIGHT)
                != 0;
            let edge = if focused { theme.primary } else { theme.edge };
            let bg = if active { theme.hover } else { theme.tray };
            ink = if active { theme.hover_text } else { theme.text };
            round(dc, bounds, bg, edge, p(14));
            let icon_left = p(10);
            let icon_top = (bounds.bottom - p(15)) / 2;
            let symbol = match id {
                super::JUMP_ZOOM => 0xE8A3,
                super::JUMP_HOME => 0xE80F,
                super::JUMP_TABS => 0xE8F1,
                _ => 0xE8E5,
            };
            let face = wide("Segoe MDL2 Assets");
            let icon_font = CreateFontW(
                -p(14),
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET.into(),
                0,
                0,
                CLEARTYPE_QUALITY.into(),
                0,
                face.as_ptr(),
            );
            if !icon_font.is_null() {
                let before = SelectObject(dc, icon_font);
                SetBkMode(dc, TRANSPARENT as i32);
                SetTextColor(dc, ink);
                TextOutW(dc, icon_left, icon_top, &symbol, 1);
                SelectObject(dc, before);
                DeleteObject(icon_font);
            }
            bounds.left += p(32);
            bounds.right -= p(5);
        }
        let label = super::read_text(hwnd, id).replace('&', "");
        text(dc, &label, bounds, ink);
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
            let sample = inset(item.rcItem, px(2, dpi), px(6, dpi));
            round(item.hDC, sample, color, theme.edge, px(8, dpi));
        }
        super::PROFILE_IDENTITY => draw_identity(hwnd, state, item, theme, dpi),
        super::THEME_PREVIEW => {
            let accent = state.borrow().settings.accent;
            super::theme_preview::draw(item, theme, accent, dpi);
        }
        id if state
            .borrow()
            .controls
            .iter()
            .any(|control| control.id == id && control.on_canvas()) =>
        {
            draw_canvas(hwnd, item, theme, dpi);
        }
        id if item.CtlType == windows_sys::Win32::UI::Controls::ODT_STATIC && id >= 200 => {
            let Some(role) = state
                .borrow()
                .controls
                .iter()
                .find(|c| c.id == id)
                .map(|c| c.font)
            else {
                return false;
            };
            let dc = item.hDC;
            let saved = SaveDC(dc);
            if saved == 0 {
                return false;
            }
            fill(dc, &item.rcItem, theme.surface);
            SelectObject(dc, state.borrow().fonts.for_role(role));
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(
                dc,
                if matches!(role, FontRole::Note) {
                    theme.muted
                } else {
                    theme.text
                },
            );
            let title = wide(&super::read_text(hwnd, id));
            let mut rect = item.rcItem;
            let mut flags = DT_WORDBREAK;
            if GetWindowLongW(item.hwndItem, GWL_STYLE) as u32
                & windows_sys::Win32::System::SystemServices::SS_NOPREFIX
                != 0
            {
                flags |= DT_NOPREFIX;
            } else if SendMessageW(hwnd, WM_QUERYUISTATE, 0, 0) as u32 & UISF_HIDEACCEL != 0 {
                flags |= DT_HIDEPREFIX;
            }
            ui::text::label(dc, &title[..title.len() - 1], &mut rect, flags);
            RestoreDC(dc, saved);
        }
        COMMANDS => {
            let font = state.borrow().fonts.for_role(FontRole::Body);
            draw_shortcut(item, theme, font);
        }
        _ => return false,
    }
    true
}
