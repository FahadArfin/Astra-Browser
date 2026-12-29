//! Shared styling for Astra's native Win32 dialogs.

mod button;
mod field;

pub(crate) use button::switch_glyph;
pub use button::switch_label_width;

use crate::{px, theme::Theme};
use std::{
    mem::size_of,
    ptr::{null, null_mut},
};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::{
            Dwm::{
                DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR,
                DWMWA_COLOR_DEFAULT, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
                DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DEFAULT, DWMWCP_ROUND,
            },
            Gdi::*,
        },
        UI::{
            Controls::{
                EnableThemeDialogTexture, SetWindowTheme, ETDT_DISABLE, NMHDR, NM_CUSTOMDRAW,
            },
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::IsWindowEnabled,
            Shell::{DefSubclassProc, GetWindowSubclass, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
};

const SUBCLASS: usize = 0;

/// Styles the dialog and its existing children using the owner's Astra theme.
///
/// # Safety
/// Call on the dialog's UI thread during `WM_INITDIALOG`, after initializing
/// the native controls. The dialog and native controls must belong to that thread.
pub unsafe fn install(dialog: HWND) {
    if dialog_state(dialog).is_some() {
        return;
    }
    let theme = Theme::for_window(dialog);
    let Some(colors) = DialogColors::new(theme, false) else {
        return;
    };
    if !theme.high {
        EnableThemeDialogTexture(dialog, ETDT_DISABLE);
    }
    let reference = Box::into_raw(Box::new(colors));
    if SetWindowSubclass(dialog, Some(dialog_proc), SUBCLASS, reference as usize) == 0 {
        drop(Box::from_raw(reference));
        return;
    }
    refresh_text_font(dialog);
    apply_theme(dialog, theme);
}

/// Styles the dialog's direct native auto-checkboxes as preference switches.
///
/// # Safety
/// Call on the owning UI thread after installing the dialog's native styling.
pub unsafe fn use_switches(dialog: HWND) {
    let Some(state) = dialog_state(dialog) else {
        return;
    };
    if (*state).switches {
        return;
    }
    (*state).switches = true;
    RedrawWindow(dialog, null(), null_mut(), RDW_INVALIDATE | RDW_ALLCHILDREN);
}

/// Gives a native static label the dialog's muted foreground color.
///
/// # Safety
/// Call on the UI thread that owns the live label.
pub unsafe fn set_muted(label: HWND) {
    if !label.is_null() {
        SetWindowSubclass(label, Some(muted_proc), SUBCLASS, 0);
        InvalidateRect(label, null(), 0);
    }
}

unsafe extern "system" fn muted_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        RemoveWindowSubclass(hwnd, Some(muted_proc), id);
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}

struct Brush(HBRUSH);

impl Brush {
    fn new(color: COLORREF) -> Option<Self> {
        let brush = unsafe { CreateSolidBrush(color) };
        (!brush.is_null()).then(|| Self(brush))
    }
}

impl Drop for Brush {
    fn drop(&mut self) {
        unsafe { DeleteObject(self.0) };
    }
}

// DS_SETFONT inherits the system's smoothing. Keep the dialog manager's
// original font for layout and share one grayscale copy among its controls.
struct TextFont(HFONT);
impl Drop for TextFont {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.0);
        }
    }
}

unsafe fn refresh_text_font(dialog: HWND) {
    let source = SendMessageW(dialog, WM_GETFONT, 0, 0) as HFONT;
    let mut face = LOGFONTW::default();
    if source.is_null()
        || GetObjectW(source, size_of::<LOGFONTW>() as i32, (&raw mut face).cast()) == 0
    {
        return;
    }
    face.lfQuality = ANTIALIASED_QUALITY;
    let font = CreateFontIndirectW(&face);
    if font.is_null() {
        return;
    }
    let font = TextFont(font);
    let Some(state) = dialog_state(dialog) else {
        return;
    };
    let handle = font.0;
    let old = (*state).text_font.replace(font);
    // Only update direct children using the template font. Settings and
    // headings install their own sizes and weights.
    let mut child = GetWindow(dialog, GW_CHILD);
    while !child.is_null() {
        let current = SendMessageW(child, WM_GETFONT, 0, 0) as HFONT;
        if current == source || old.as_ref().is_some_and(|f| f.0 == current) {
            SendMessageW(child, WM_SETFONT, handle as WPARAM, 1);
        }
        child = GetWindow(child, GW_HWNDNEXT);
    }
}

struct DialogColors {
    text_font: Option<TextFont>,
    theme: Theme,
    surface: Brush,
    field: Brush,
    switches: bool,
}

impl DialogColors {
    fn new(theme: Theme, switches: bool) -> Option<Self> {
        Some(Self {
            theme,
            text_font: None,
            surface: Brush::new(theme.surface)?,
            field: Brush::new(theme.field)?,
            switches,
        })
    }
}

unsafe fn dialog_state(dialog: HWND) -> Option<*mut DialogColors> {
    let mut data = 0;
    (GetWindowSubclass(dialog, Some(dialog_proc), SUBCLASS, &mut data) != 0)
        .then_some(data as *mut DialogColors)
}

unsafe fn apptheme(dialog: HWND) -> Option<Theme> {
    dialog_state(dialog).map(|state| (*state).theme)
}

unsafe fn apply_theme(dialog: HWND, theme: Theme) {
    set_dwm(
        dialog,
        DWMWA_USE_IMMERSIVE_DARK_MODE,
        u32::from(theme.dark && !theme.high),
    );
    let native = |color| {
        if theme.high {
            DWMWA_COLOR_DEFAULT
        } else {
            color
        }
    };
    set_dwm(dialog, DWMWA_CAPTION_COLOR, native(theme.tray));
    set_dwm(dialog, DWMWA_TEXT_COLOR, native(theme.text));
    set_dwm(dialog, DWMWA_BORDER_COLOR, native(theme.edge));
    let corner = if theme.high {
        DWMWCP_DEFAULT
    } else {
        DWMWCP_ROUND
    };
    set_dwm(dialog, DWMWA_WINDOW_CORNER_PREFERENCE, corner);

    EnumChildWindows(dialog, Some(style_child), dialog as LPARAM);
    RedrawWindow(
        dialog,
        null(),
        null_mut(),
        RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN,
    );
}

// Keep the DWM caption and system buttons native. Unsupported attributes are
// safely ignored by older Windows versions.
unsafe fn set_dwm<T>(dialog: HWND, attribute: i32, value: T) {
    DwmSetWindowAttribute(
        dialog,
        attribute as u32,
        (&value as *const T).cast(),
        size_of::<T>() as u32,
    );
}

unsafe extern "system" fn style_child(hwnd: HWND, context: LPARAM) -> i32 {
    let dialog = context as HWND;
    let Some(theme) = apptheme(dialog) else {
        return 0;
    };
    match class(hwnd) {
        ControlClass::Edit | ControlClass::List => {
            set_control_theme(hwnd, theme);
            field::install_border(hwnd, dialog);
        }
        ControlClass::Combo => field::install_combo(hwnd, dialog, theme),
        _ => {}
    }
    1
}

unsafe fn set_control_theme(hwnd: HWND, theme: Theme) {
    // Theme association is per HWND. Native scrollbars remain functional even
    // on Windows versions that do not provide the dark control class.
    let name = if theme.high {
        null()
    } else if theme.dark {
        w!("DarkMode_Explorer")
    } else {
        w!("Explorer")
    };
    SetWindowTheme(hwnd, name, null());
}

unsafe extern "system" fn dialog_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    let state = data as *mut DialogColors;
    let theme = (*state).theme;
    match msg {
        WM_NCDESTROY => {
            RemoveWindowSubclass(hwnd, Some(dialog_proc), id);
            let result = DefSubclassProc(hwnd, msg, wp, lp);
            drop(Box::from_raw(state));
            return result;
        }
        WM_DPICHANGED => {
            let result = DefSubclassProc(hwnd, msg, wp, lp);
            refresh_text_font(hwnd);
            return result;
        }
        WM_THEMECHANGED | WM_SYSCOLORCHANGE | WM_SETTINGCHANGE => {
            let result = DefSubclassProc(hwnd, msg, wp, lp);
            let Some(state) = dialog_state(hwnd) else {
                return result;
            };
            let theme = Theme::for_window(hwnd);
            if let Some(mut colors) = DialogColors::new(theme, (*state).switches) {
                colors.text_font = (*state).text_font.take();
                *state = colors;
                apply_theme(hwnd, theme);
            }
            return result;
        }
        WM_ERASEBKGND if !theme.high => {
            let mut rect = RECT::default();
            if GetClientRect(hwnd, &mut rect) != 0 {
                FillRect(wp as HDC, &rect, (*state).surface.0);
                return 1;
            }
        }
        WM_CTLCOLORDLG | WM_CTLCOLORBTN | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX
        | WM_CTLCOLORSTATIC
            if !theme.high =>
        {
            return control_color(&*state, msg, wp as HDC, lp as HWND) as LRESULT;
        }
        WM_NOTIFY if !theme.high && lp != 0 => {
            let header = &*(lp as *const NMHDR);
            if header.code == NM_CUSTOMDRAW && class(header.hwndFrom) == ControlClass::Button {
                let switches = (*state).switches && GetParent(header.hwndFrom) == hwnd;
                if let Some(result) = button::custom_draw(theme, header.hwndFrom, lp, switches) {
                    return result;
                }
            }
        }
        WM_COMMAND if !theme.high && lp != 0 => {
            let notification = ((wp >> 16) & 0xffff) as u32;
            let child = lp as HWND;
            if matches!(
                notification,
                CBN_DROPDOWN | CBN_CLOSEUP | CBN_SELCHANGE | CBN_SELENDCANCEL
            ) && class(child) == ControlClass::Combo
            {
                InvalidateRect(child, null(), 0);
            }
        }
        _ => {}
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}

unsafe fn control_color(state: &DialogColors, message: u32, dc: HDC, child: HWND) -> HBRUSH {
    let readonly_edit = message == WM_CTLCOLORSTATIC && class(child) == ControlClass::Edit;
    let bordered = readonly_edit && field::has_border(child);
    let list = message == WM_CTLCOLORLISTBOX;
    let borderless_owner_draw = list
        && GetWindowLongW(child, GWL_STYLE) as u32
            & (LBS_OWNERDRAWFIXED | LBS_OWNERDRAWVARIABLE) as u32
            != 0
        && !field::has_border(child);
    let use_field = message == WM_CTLCOLOREDIT || (list && !borderless_owner_draw) || bordered;
    let (brush, background) = if use_field {
        (state.field.0, state.theme.field)
    } else {
        (state.surface.0, state.theme.surface)
    };
    let mut marker = 0;
    let muted = !child.is_null()
        && (IsWindowEnabled(child) == 0
            || GetWindowSubclass(child, Some(muted_proc), SUBCLASS, &mut marker) != 0);
    let text = if muted {
        state.theme.muted
    } else {
        state.theme.text
    };
    SetTextColor(dc, text);
    SetBkColor(dc, background);
    // Edits must repaint behind changing text. A static label shares the dialog surface.
    SetBkMode(
        dc,
        if use_field || readonly_edit {
            OPAQUE
        } else {
            TRANSPARENT
        } as i32,
    );
    brush
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ControlClass {
    Button,
    Combo,
    Edit,
    List,
    Other,
}

unsafe fn class(hwnd: HWND) -> ControlClass {
    let mut name = [0u16; 24];
    let len = GetClassNameW(hwnd, name.as_mut_ptr(), name.len() as i32);
    let name = &name[..len.max(0) as usize];
    let is = |expected: &[u8]| {
        name.len() == expected.len()
            && name
                .iter()
                .zip(expected)
                .all(|(&unit, &byte)| unit <= 0x7f && (unit as u8).eq_ignore_ascii_case(&byte))
    };
    if is(b"Button") {
        ControlClass::Button
    } else if is(b"ComboBox") {
        ControlClass::Combo
    } else if is(b"Edit") {
        ControlClass::Edit
    } else if is(b"ListBox") || is(b"ComboLBox") {
        ControlClass::List
    } else {
        ControlClass::Other
    }
}

unsafe fn dpi(hwnd: HWND) -> u32 {
    match GetDpiForWindow(hwnd) {
        0 => 96,
        dpi => dpi,
    }
}

fn inset(mut rect: RECT, x: i32, y: i32) -> RECT {
    rect.left += x;
    rect.top += y;
    rect.right -= x;
    rect.bottom -= y;
    rect
}

fn mix(a: COLORREF, b: COLORREF, amount: u32) -> COLORREF {
    let channel = |shift: u32| {
        let from = (a >> shift) & 255;
        let to = (b >> shift) & 255;
        ((from * (100 - amount) + to * amount + 50) / 100) << shift
    };
    channel(0) | channel(8) | channel(16)
}

unsafe fn fill(dc: HDC, rect: &RECT, color: COLORREF) {
    let brush = GetStockObject(DC_BRUSH);
    SelectObject(dc, brush);
    SetDCBrushColor(dc, color);
    FillRect(dc, rect, brush);
}

/// Fill a small rounded control with fractional coverage along its arcs.
/// # Safety
/// The DC must be valid and its backing surface must have the supplied background.
pub unsafe fn smooth_round(dc: HDC, r: RECT, radius: i32, color: COLORREF, background: COLORREF) {
    if radius > 0 && crate::vector::rounded(dc, r, radius as f32, color, None) {
        return;
    }
    smooth_round_gdi(dc, r, radius, color, background);
}

unsafe fn smooth_round_gdi(dc: HDC, r: RECT, radius: i32, color: COLORREF, background: COLORREF) {
    let rad = radius
        .min((r.right - r.left) / 2)
        .min((r.bottom - r.top) / 2);
    if rad <= 0 {
        return;
    }
    let brush = GetStockObject(DC_BRUSH);
    let previous = SetDCBrushColor(dc, color);
    let span = |left, top, right, bottom| {
        if right > left && bottom > top {
            FillRect(
                dc,
                &RECT {
                    left,
                    top,
                    right,
                    bottom,
                },
                brush,
            );
        }
    };
    span(r.left, r.top + rad, r.right, r.bottom - rad);
    for i in 0..rad {
        let dy = (rad - i) as f32 - 0.5;
        let offset = rad as f32 - ((rad * rad) as f32 - dy * dy).sqrt();
        let left = r.left + offset as i32;
        let right = r.right - offset as i32;
        let edge = mix(color, background, (offset.fract() * 100.).round() as u32);
        for y in [r.top + i, r.bottom - i - 1] {
            SetDCBrushColor(dc, color);
            span(left + 1, y, right - 1, y + 1);
            SetDCBrushColor(dc, edge);
            span(left, y, left + 1, y + 1);
            span(right - 1, y, right, y + 1);
        }
    }
    SetDCBrushColor(dc, previous);
}

unsafe fn rounded(dc: HDC, rect: RECT, color: COLORREF, radius: i32) {
    if !crate::vector::rounded(dc, rect, radius as f32, color, None) {
        rounded_gdi(dc, rect, color, radius);
    }
}

unsafe fn rounded_gdi(dc: HDC, rect: RECT, color: COLORREF, radius: i32) {
    if rect.right <= rect.left || rect.bottom <= rect.top {
        return;
    }
    SelectObject(dc, GetStockObject(DC_BRUSH));
    SelectObject(dc, GetStockObject(NULL_PEN));
    SetDCBrushColor(dc, color);
    let diameter = (radius * 2)
        .min(rect.right - rect.left)
        .min(rect.bottom - rect.top);
    RoundRect(
        dc,
        rect.left,
        rect.top,
        rect.right,
        rect.bottom,
        diameter,
        diameter,
    );
}

unsafe fn rounded_border(
    dc: HDC,
    rect: RECT,
    dpi: u32,
    background: COLORREF,
    edge: COLORREF,
    radius: i32,
) {
    let width = px(1, dpi).max(1);
    let radius = px(radius, dpi).max(1);
    let stroke = (background != edge).then_some((edge, width as f32));
    if crate::vector::rounded(dc, rect, radius as f32, background, stroke) {
        return;
    }
    rounded_gdi(dc, rect, edge, radius);
    rounded_gdi(
        dc,
        inset(rect, width, width),
        background,
        (radius - width).max(1),
    );
}

unsafe fn stroked_glyph(dc: HDC, points: [(i32, i32); 3], color: COLORREF, width: i32) {
    let points = if crate::vector::line(dc, points[0], points[1], color, width as f32) {
        if crate::vector::line(dc, points[1], points[2], color, width as f32) {
            return;
        }
        &points[1..]
    } else {
        &points[..]
    };
    let pen = CreatePen(PS_SOLID, width, color);
    if !pen.is_null() {
        let previous = SelectObject(dc, pen);
        let mut native = [POINT::default(); 3];
        for (point, &(x, y)) in native.iter_mut().zip(points) {
            *point = POINT { x, y };
        }
        Polyline(dc, native.as_ptr(), points.len() as i32);
        SelectObject(dc, previous);
        DeleteObject(pen);
    }
}
