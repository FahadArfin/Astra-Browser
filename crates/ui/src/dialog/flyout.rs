//! Owned popup dialogs with native controls and toolbar-relative placement.

mod motion;

use std::cell::Cell;
use std::mem::size_of;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    ClientToScreen, CreateFontIndirectW, CreateRoundRectRgn, DeleteObject, DrawFocusRect,
    DrawTextW, FillRect, FrameRgn, GetDC, GetMonitorInfoW, GetObjectW, GetStockObject,
    InvalidateRect, MonitorFromRect, PtInRect, ReleaseDC, RestoreDC, RoundRect, SaveDC,
    SelectObject, SetBkMode, SetDCBrushColor, SetTextColor, SetWindowRgn, DC_BRUSH, DT_CENTER,
    DT_SINGLELINE, DT_VCENTER, FW_SEMIBOLD, HFONT, LOGFONTW, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    NULL_PEN, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemServices::{SS_CENTERIMAGE, SS_ENDELLIPSIS};
use windows_sys::Win32::UI::Controls::{
    BST_HOT, CDDS_PREPAINT, CDIS_HOT, CDRF_SKIPDEFAULT, NMCUSTOMDRAW, NMHDR, NM_CUSTOMDRAW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetActiveWindow, GetFocus, SetActiveWindow, SetFocus, VK_ESCAPE,
};
use windows_sys::Win32::UI::Shell::{
    DefSubclassProc, GetWindowSubclass, RemoveWindowSubclass, SetWindowSubclass,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::modal::{control_text, item, place, scale, text_width, window_dpi, SS_NOPREFIX, STATIC};
use super::{wide, DialogDpiContext, Template};
use crate::icons::GlyphPainter;
use crate::theme::Theme;

pub(super) const FOLDER: u16 = 0x7ef2;
pub(super) const SEARCH: u16 = 0x7ef3;
pub(super) const MORE: u16 = 0x7ef4;
const CLOSE: u16 = 0x7ef0;
pub(super) const HEADING: u16 = 0x7ef1;
const HEADER_HEIGHT: u16 = 20;
const HEADER_INSET: i32 = 16;
const CLOSE_INSET: i32 = 8;
const CLOSE_GAP: i32 = 8;
const CLOSE_SIZE: i32 = 32;
const RADIUS: i32 = 11;
const CHECK_ACTIVATION: u32 = WM_APP + 70;
const SUBCLASS: usize = 0;

#[derive(Clone, Copy)]
pub(super) struct Anchor {
    trigger: Option<RECT>,
    owner: HWND,
    pub(super) bounds: RECT,
}

thread_local! {
    static ANCHOR: Cell<Option<Anchor>> = const { Cell::new(None) };
}

struct AnchorScope(Option<Anchor>);

impl Drop for AnchorScope {
    fn drop(&mut self) {
        ANCHOR.set(self.0);
    }
}

/// Anchors the next action picker or opted-in custom dialog for this owner.
/// `anchor` is the triggering control's rectangle in screen pixels.
pub fn with_flyout<T>(owner: HWND, anchor: RECT, f: impl FnOnce() -> T) -> T {
    let _scope = AnchorScope(ANCHOR.replace(Some(Anchor {
        owner,
        bounds: anchor,
        trigger: None,
    })));
    f()
}

pub fn with_toolbar_panel<T>(owner: HWND, trigger: RECT, edge: POINT, f: impl FnOnce() -> T) -> T {
    let bounds = RECT {
        left: edge.x - 1,
        right: edge.x,
        top: trigger.top,
        bottom: edge.y,
    };
    let _scope = AnchorScope(ANCHOR.replace(Some(Anchor {
        owner,
        bounds,
        trigger: Some(trigger),
    })));
    f()
}
pub(super) fn take_anchor(owner: HWND) -> Option<Anchor> {
    ANCHOR.with(|slot| {
        let anchor = slot.get().filter(|anchor| anchor.owner == owner)?;
        slot.set(None);
        Some(anchor)
    })
}

struct Flyout {
    dropdown: Option<bool>,
    trigger: Option<RECT>,
    anchor: RECT,
    callback: DLGPROC,
    data: LPARAM,
    size: RECT,
    dialog: Cell<HWND>,
    result: Cell<Option<isize>>,
    heading_font: Cell<HFONT>,
    motion: motion::Motion,
    shape: Cell<Option<(i32, i32, u32, bool)>>,
}

impl Drop for Flyout {
    fn drop(&mut self) {
        let font = self.heading_font.get();
        if !font.is_null() {
            unsafe { DeleteObject(font) };
        }
    }
}

/// Finishes an anchored flyout or an ordinary modal dialog with `result`.
///
/// # Safety
/// `dialog` must be a live dialog on the current UI thread.
pub unsafe fn finish(dialog: HWND, result: isize) {
    let anchored = with_state(dialog, |flyout| {
        if flyout.result.get().is_none() {
            flyout.result.set(Some(result));
            // Wake GetMessage even if the callback ran in a sent message.
            PostMessageW(dialog, WM_NULL, 0, 0);
        }
    });
    if anchored.is_none() {
        EndDialog(dialog, result);
    }
}

pub(super) unsafe fn show(
    mut template: Template,
    owner: HWND,
    placement: Anchor,
    callback: DLGPROC,
    data: LPARAM,
) -> isize {
    if owner.is_null() || IsWindow(owner) == 0 || IsIconic(owner) != 0 {
        return 0;
    }

    let animate = crate::animations_enabled();
    let size = prepare_template(&mut template, animate);
    let dropdown = template.dropdown;
    let aligned = template.aligned();
    let flyout = Flyout {
        dropdown,
        trigger: placement.trigger,
        anchor: placement.bounds,
        callback,
        data,
        size,
        dialog: Cell::new(null_mut()),
        result: Cell::new(None),
        heading_font: Cell::new(null_mut()),
        motion: motion::Motion::new(animate, dropdown.is_some()),
        shape: Cell::new(None),
    };
    let previous_focus = GetFocus();
    let _dpi_context = DialogDpiContext::enter();
    let dialog = CreateDialogIndirectParamW(
        GetModuleHandleW(null()),
        aligned.as_ptr().cast(),
        owner,
        Some(dialog_proc),
        (&raw const flyout) as LPARAM,
    );
    if dialog.is_null() || flyout.dialog.get().is_null() {
        if !dialog.is_null() && IsWindow(dialog) != 0 {
            DestroyWindow(dialog);
        }
        return flyout.result.get().unwrap_or(-1);
    }
    if flyout.result.get().is_none() && GetForegroundWindow() == owner {
        SetActiveWindow(dialog);
    }
    if GetActiveWindow() == dialog && !belongs_to(dialog, GetFocus()) {
        SetFocus(GetNextDlgTabItem(dialog, null_mut(), 0));
    }

    if flyout.trigger.is_some()
        && SendMessageW(owner, WM_QUERYUISTATE, 0, 0) as u32 & UISF_HIDEFOCUS != 0
    {
        SendMessageW(
            dialog,
            WM_CHANGEUISTATE,
            (UIS_SET | (UISF_HIDEFOCUS << 16)) as usize,
            0,
        );
    }
    flyout.motion.reveal(dialog);
    let deferred = run(&flyout, owner).or_else(|| {
        // Commands open their destination immediately. Dismissals may fade
        // until the next input arrives, without delaying outside clicks.
        if flyout.result.get().unwrap_or(0) == 0
            && !flyout.dialog.get().is_null()
            && IsWindow(owner) != 0
            && flyout.motion.dismiss(dialog)
        {
            return fade_out(&flyout, owner);
        }
        None
    });
    let restore_focus = GetForegroundWindow() == dialog;
    let live = flyout.dialog.get();
    if !live.is_null() {
        DestroyWindow(live);
    }
    if restore_focus
        && deferred.is_none()
        && GetForegroundWindow() == owner
        && belongs_to(owner, previous_focus)
        && IsWindow(previous_focus) != 0
    {
        SetFocus(previous_focus);
    }
    if let Some(message) = deferred {
        // Deliver the original click after closing, with its original target and lParam.
        dispatch(&message);
    }
    flyout.result.get().unwrap_or(0)
}

fn prepare_template(template: &mut Template, animate: bool) -> RECT {
    // A shaped, borderless popup keeps the dialog's native controls and
    // keyboard behavior, including on systems without DWM rounded corners.
    let [style_lo, style_hi] = split(WS_POPUP | WS_VISIBLE | WS_CLIPCHILDREN | DS_SETFONT as u32);
    let [extended_lo, extended_hi] =
        split(WS_EX_TOOLWINDOW | if animate { WS_EX_LAYERED } else { 0 });
    template.words[..4].copy_from_slice(&[style_lo, style_hi, extended_lo, extended_hi]);
    if template.dropdown.is_some() {
        return RECT {
            right: template.words[7].into(),
            bottom: template.words[8].into(),
            ..Default::default()
        };
    }
    template.words[8] += HEADER_HEIGHT;
    for &start in &template.items {
        template.words[start + 5] += HEADER_HEIGHT;
    }
    template.add(
        STATIC,
        HEADING,
        SS_NOPREFIX | SS_CENTERIMAGE | SS_ENDELLIPSIS,
        0,
        [8, 2, 100, 16],
        "",
    );
    template.add(
        0x0080,
        CLOSE,
        WS_TABSTOP | BS_PUSHBUTTON as u32,
        0,
        [150, 2, 20, 16],
        "Close",
    );
    RECT {
        right: i32::from(template.words[7]),
        bottom: i32::from(template.words[8]),
        ..Default::default()
    }
}

fn split(value: u32) -> [u16; 2] {
    [value as u16, (value >> 16) as u16]
}

unsafe fn run(flyout: &Flyout, owner: HWND) -> Option<MSG> {
    let mut message = MSG::default();
    while flyout.result.get().is_none() && !flyout.dialog.get().is_null() && IsWindow(owner) != 0 {
        match GetMessageW(&mut message, null_mut(), 0, 0) {
            -1 => {
                flyout.result.set(Some(-1));
                break;
            }
            0 => {
                PostQuitMessage(message.wParam as i32);
                break;
            }
            _ => {}
        }
        let dialog = flyout.dialog.get();
        if dialog.is_null() || flyout.result.get().is_some() {
            if message.message != WM_NULL {
                return Some(message);
            }
            break;
        }

        let inside = belongs_to(dialog, message.hwnd);
        if inside && message.message == WM_KEYDOWN && message.wParam == usize::from(VK_ESCAPE) {
            break;
        }
        if !inside && is_press(message.message) {
            if flyout.dropdown == Some(true) {
                SendMessageW(dialog, WM_COMMAND, IDOK as usize, 0);
            }
            let toggle = belongs_to(owner, message.hwnd)
                && anchor_press(&message, &flyout.trigger.unwrap_or(flyout.anchor));
            return (!toggle).then_some(message);
        }
        if message.hwnd == owner && message.message == WM_CLOSE {
            return Some(message);
        }
        if !inside || IsDialogMessageW(dialog, &message) == 0 {
            dispatch(&message);
        }
    }
    None
}

unsafe fn fade_out(flyout: &Flyout, owner: HWND) -> Option<MSG> {
    let mut message = MSG::default();
    while flyout.motion.closing() && !flyout.dialog.get().is_null() && IsWindow(owner) != 0 {
        match GetMessageW(&mut message, null_mut(), 0, 0) {
            -1 => break,
            0 => {
                PostQuitMessage(message.wParam as i32);
                break;
            }
            _ => {}
        }
        let dialog = flyout.dialog.get();
        let inside = !dialog.is_null() && belongs_to(dialog, message.hwnd);
        if is_press(message.message)
            || matches!(
                message.message,
                WM_KEYDOWN | WM_SYSKEYDOWN | WM_CLOSE | WM_MOUSEWHEEL
            )
        {
            return (!inside).then_some(message);
        }
        if !inside || matches!(message.message, WM_PAINT | WM_TIMER) {
            dispatch(&message);
        }
    }
    None
}

unsafe fn belongs_to(parent: HWND, child: HWND) -> bool {
    let mut hwnd = child;
    while !hwnd.is_null() {
        if hwnd == parent || IsChild(parent, hwnd) != 0 {
            return true;
        }
        hwnd = GetWindow(hwnd, GW_OWNER);
    }
    false
}

unsafe fn anchor_press(message: &MSG, anchor: &RECT) -> bool {
    let mut point = POINT {
        x: message.lParam as i16 as i32,
        y: (message.lParam >> 16) as i16 as i32,
    };
    match message.message {
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            ClientToScreen(message.hwnd, &mut point);
        }
        WM_POINTERDOWN | WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK => {}
        _ => return false,
    }
    PtInRect(anchor, point) != 0
}

fn is_press(message: u32) -> bool {
    matches!(
        message,
        WM_LBUTTONDOWN
            | WM_LBUTTONDBLCLK
            | WM_RBUTTONDOWN
            | WM_RBUTTONDBLCLK
            | WM_MBUTTONDOWN
            | WM_MBUTTONDBLCLK
            | WM_XBUTTONDOWN
            | WM_XBUTTONDBLCLK
            | WM_NCLBUTTONDOWN
            | WM_NCLBUTTONDBLCLK
            | WM_NCRBUTTONDOWN
            | WM_NCRBUTTONDBLCLK
            | WM_NCMBUTTONDOWN
            | WM_NCMBUTTONDBLCLK
            | WM_NCXBUTTONDOWN
            | WM_NCXBUTTONDBLCLK
            | WM_POINTERDOWN
            | WM_NCPOINTERDOWN
    )
}

unsafe fn dispatch(message: &MSG) {
    TranslateMessage(message);
    DispatchMessageW(message);
}

unsafe fn with_state<T>(dialog: HWND, f: impl FnOnce(&Flyout) -> T) -> Option<T> {
    let mut reference = 0;
    if GetWindowSubclass(dialog, Some(window_proc), SUBCLASS, &mut reference) == 0 {
        return None;
    }
    // show() keeps the state alive until the subclass is removed in WM_NCDESTROY.
    (reference as *const Flyout).as_ref().map(f)
}

pub(super) fn standard(owner: HWND, bounds: RECT) -> Anchor {
    Anchor {
        owner,
        bounds,
        trigger: None,
    }
}
pub(super) unsafe fn toolbar(dialog: HWND) -> bool {
    with_state(dialog, |f| f.trigger.is_some()).unwrap_or(false)
}
pub(super) unsafe fn closing(dialog: HWND) -> bool {
    with_state(dialog, |flyout| flyout.motion.closing()).unwrap_or(false)
}

pub(super) unsafe fn anchor(dialog: HWND) -> Option<RECT> {
    with_state(dialog, |flyout| flyout.anchor)
}

unsafe extern "system" fn dialog_proc(dialog: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if message == WM_INITDIALOG {
        let flyout = &*(lp as *const Flyout);
        if SetWindowSubclass(dialog, Some(window_proc), SUBCLASS, lp as usize) == 0 {
            flyout.result.set(Some(-1));
            return 0;
        }
        flyout.dialog.set(dialog);
        if flyout.trigger.is_some() {
            let mut theme = Theme::for_window(dialog);
            if !theme.high {
                theme.surface = if theme.dark { 0x292929 } else { 0xffffff };
                theme.edge = if theme.dark { 0x404040 } else { 0xe2e2e2 };
                theme.hover = if theme.dark { 0x3b3b3b } else { 0xebebeb };
                theme.selected = theme.hover;
                theme.selected_text = theme.text;
                theme.muted = if theme.dark { 0xdadada } else { 0x505050 };
                theme.register(dialog);
            }
        }
        let mut bounds = flyout.size;
        MapDialogRect(dialog, &mut bounds);
        if flyout.dropdown.is_none() {
            SetWindowTextW(item(dialog, HEADING), wide(&control_text(dialog)).as_ptr());
            apply_heading_font(dialog, flyout);
        }
        let work = work_area(flyout.anchor);
        let dpi = window_dpi(dialog);
        place_dialog(
            dialog,
            flyout.anchor,
            work,
            dpi,
            bounds.right.max(header_width(dialog)),
            bounds.bottom,
            SWP_FRAMECHANGED,
        );
        layout_header(dialog);
        let result = flyout
            .callback
            .map_or(1, |callback| callback(dialog, message, wp, flyout.data));
        crate::controls::install(dialog);
        SetWindowSubclass(dialog, Some(close_paint_proc), SUBCLASS, 0);
        set_corners(dialog, flyout);
        flyout.motion.prime(dialog);
        return result;
    }
    if let Some(callback) = with_state(dialog, |flyout| flyout.callback).flatten() {
        let result = callback(dialog, message, wp, lp);
        if result != 0 {
            return result;
        }
    }
    if message == WM_CLOSE || (message == WM_COMMAND && (wp & 0xffff) as i32 == IDCANCEL) {
        finish(dialog, 0);
        return 1;
    }
    0
}

unsafe extern "system" fn window_proc(
    dialog: HWND,
    message: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    reference: usize,
) -> LRESULT {
    let flyout = &*(reference as *const Flyout);
    match message {
        WM_TIMER if wp == motion::TIMER => {
            flyout.motion.tick(dialog);
            return 0;
        }
        WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED => {
            flyout.motion.settle(dialog);
            set_corners(dialog, flyout);
        }
        WM_NCHITTEST => return HTCLIENT as LRESULT,
        WM_KEYDOWN if wp == usize::from(VK_ESCAPE) => {
            finish(dialog, 0);
            return 0;
        }
        WM_COMMAND if (wp & 0xffff) as u16 == CLOSE => {
            finish(dialog, 0);
            return 0;
        }
        WM_ACTIVATE if wp as u16 == WA_INACTIVE as u16 => {
            PostMessageW(dialog, CHECK_ACTIVATION, 0, 0);
        }
        CHECK_ACTIVATION => {
            if !belongs_to(dialog, GetActiveWindow()) || !belongs_to(dialog, GetForegroundWindow())
            {
                finish(dialog, 0);
            }
            return 0;
        }
        WM_SIZE => {
            let result = DefSubclassProc(dialog, message, wp, lp);
            if flyout.dialog.get() == dialog {
                set_corners(dialog, flyout);
                layout_header(dialog);
            }
            return result;
        }
        WM_DPICHANGED | WM_DISPLAYCHANGE => {
            flyout.motion.settle(dialog);
            let result = DefSubclassProc(dialog, message, wp, lp);
            if flyout.dialog.get() == dialog {
                if message == WM_DPICHANGED && flyout.dropdown.is_none() {
                    apply_heading_font(dialog, flyout);
                }
                let mut window = RECT::default();
                GetWindowRect(dialog, &mut window);
                place_dialog(
                    dialog,
                    flyout.anchor,
                    work_area(flyout.anchor),
                    window_dpi(dialog),
                    (window.right - window.left).max(header_width(dialog)),
                    window.bottom - window.top,
                    0,
                );
                set_corners(dialog, flyout);
                layout_header(dialog);
            }
            return result;
        }
        WM_PAINT => {
            let result = DefSubclassProc(dialog, message, wp, lp);
            if flyout.dialog.get() == dialog {
                paint_separator(dialog);
            }
            return result;
        }
        WM_NCDESTROY => {
            flyout.motion.stop(dialog);
            if flyout.trigger.is_some() {
                Theme::forget(dialog);
            }
            let result = DefSubclassProc(dialog, message, wp, lp);
            RemoveWindowSubclass(dialog, Some(window_proc), id);
            flyout.dialog.set(null_mut());
            if flyout.result.get().is_none() {
                flyout.result.set(Some(0));
            }
            PostMessageW(null_mut(), WM_NULL, 0, 0);
            return result;
        }
        _ => {}
    }
    DefSubclassProc(dialog, message, wp, lp)
}

unsafe fn set_corners(dialog: HWND, flyout: &Flyout) {
    let mut bounds = RECT::default();
    if GetClientRect(dialog, &mut bounds) == 0 || bounds.right < 1 || bounds.bottom < 1 {
        return;
    }
    let dpi = window_dpi(dialog);
    let high = crate::high_contrast();
    let shape = (bounds.right, bounds.bottom, dpi, high);
    // SetWindowRgn can send window position notifications synchronously.
    if flyout.shape.replace(Some(shape)) == Some(shape) {
        return;
    }
    if high {
        SetWindowRgn(dialog, null_mut(), 1);
        return;
    }
    let diameter = scale(
        dpi,
        if flyout.trigger.is_some() {
            14
        } else {
            RADIUS * 2
        },
    );
    let region = CreateRoundRectRgn(
        0,
        0,
        bounds.right + 1,
        bounds.bottom + 1,
        diameter,
        diameter,
    );
    if region.is_null() {
        flyout.shape.set(None);
    } else if SetWindowRgn(dialog, region, 1) == 0 {
        // Windows takes ownership only on success.
        DeleteObject(region);
        flyout.shape.set(None);
    }
}

unsafe extern "system" fn close_paint_proc(
    dialog: HWND,
    message: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    match message {
        WM_NOTIFY if lp != 0 => {
            let notice = &*(lp as *const NMHDR);
            if notice.code == NM_CUSTOMDRAW
                && matches!(notice.idFrom as u16, CLOSE | FOLDER | SEARCH | MORE)
            {
                let draw = &*(lp as *const NMCUSTOMDRAW);
                if draw.dwDrawStage == CDDS_PREPAINT && paint_header_button(dialog, draw) {
                    return CDRF_SKIPDEFAULT as LRESULT;
                }
            }
        }
        WM_NCDESTROY => {
            RemoveWindowSubclass(dialog, Some(close_paint_proc), id);
        }
        _ => {}
    }
    DefSubclassProc(dialog, message, wp, lp)
}

unsafe fn paint_header_button(dialog: HWND, draw: &NMCUSTOMDRAW) -> bool {
    let dc = draw.hdc;
    if dc.is_null() {
        return false;
    }
    let saved = SaveDC(dc);
    if saved == 0 {
        return false;
    }
    let button = draw.hdr.hwndFrom;
    let state = SendMessageW(button, BM_GETSTATE, 0, 0) as u32;
    let hot = state & BST_HOT != 0 || draw.uItemState & CDIS_HOT != 0;
    let pressed = state & BST_PUSHED != 0;
    let theme = Theme::for_window(dialog);
    let dpi = window_dpi(button);
    let brush = GetStockObject(DC_BRUSH);
    let mut rect = draw.rc;
    SetDCBrushColor(dc, theme.surface);
    FillRect(dc, &rect, brush);
    let ink = if pressed || hot {
        let (fill, ink) = if pressed {
            (theme.selected, theme.selected_text)
        } else {
            (theme.hover, theme.hover_text)
        };
        if theme.high {
            SetDCBrushColor(dc, fill);
            FillRect(dc, &rect, brush);
        } else {
            let diameter = scale(dpi, 12);
            if !crate::vector::rounded(dc, rect, diameter as f32 / 2.0, fill, None) {
                SetDCBrushColor(dc, fill);
                SelectObject(dc, brush);
                SelectObject(dc, GetStockObject(NULL_PEN));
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
        }
        ink
    } else if theme.high {
        theme.text
    } else {
        theme.muted
    };
    let (glyph, fallback) = match draw.hdr.idFrom as u16 {
        FOLDER => ("\u{e8b7}", "Folder"),
        SEARCH => ("\u{e721}", "Find"),
        MORE => ("\u{e712}", "..."),
        _ => ("\u{e8bb}", "×"),
    };
    if !GlyphPainter::new().draw(
        dc,
        glyph,
        rect,
        scale(dpi, if toolbar(dialog) { 16 } else { 14 }),
        ink,
    ) {
        SetTextColor(dc, ink);
        SetBkMode(dc, TRANSPARENT as i32);
        DrawTextW(
            dc,
            wide(fallback).as_ptr(),
            -1,
            &mut rect,
            DT_CENTER | DT_SINGLELINE | DT_VCENTER,
        );
    }
    if GetFocus() == button
        && SendMessageW(button, WM_QUERYUISTATE, 0, 0) as u32 & UISF_HIDEFOCUS == 0
    {
        let inset = scale(dpi, 3);
        rect.left += inset;
        rect.right -= inset;
        rect.top += inset;
        rect.bottom -= inset;
        DrawFocusRect(dc, &rect);
    }
    RestoreDC(dc, saved);
    true
}

unsafe fn apply_heading_font(dialog: HWND, flyout: &Flyout) {
    let heading = item(dialog, HEADING);
    let dpi_font = SendMessageW(dialog, WM_GETFONT, 0, 0);
    if dpi_font == 0 {
        return;
    }
    let mut face = LOGFONTW::default();
    if GetObjectW(
        dpi_font as _,
        size_of::<LOGFONTW>() as i32,
        (&raw mut face).cast(),
    ) == 0
    {
        return;
    }
    face.lfWeight = FW_SEMIBOLD as i32;
    face.lfQuality = windows_sys::Win32::Graphics::Gdi::ANTIALIASED_QUALITY;
    if toolbar(dialog) {
        face.lfHeight = -scale(window_dpi(dialog), 16);
    }
    let font = CreateFontIndirectW(&face);
    if !font.is_null() {
        SendMessageW(heading, WM_SETFONT, font as WPARAM, 1);
        let old = flyout.heading_font.replace(font);
        if !old.is_null() {
            DeleteObject(old);
        }
    }
}

pub(super) unsafe fn header_height(dialog: HWND) -> i32 {
    if toolbar(dialog) {
        return scale(window_dpi(dialog), 50);
    }
    let mut bounds = RECT {
        bottom: i32::from(HEADER_HEIGHT),
        ..Default::default()
    };
    MapDialogRect(dialog, &mut bounds);
    bounds.bottom
}

pub(super) unsafe fn header_width(dialog: HWND) -> i32 {
    if item(dialog, HEADING).is_null() {
        return 0;
    }
    let heading = item(dialog, HEADING);
    let dpi = window_dpi(dialog);
    text_width(heading, &control_text(heading))
        + scale(dpi, HEADER_INSET + CLOSE_GAP + CLOSE_SIZE + CLOSE_INSET + 2)
}

unsafe fn layout_header(dialog: HWND) {
    if item(dialog, HEADING).is_null() {
        return;
    }
    let dpi = window_dpi(dialog);
    let header = header_height(dialog);
    let mut client = RECT::default();
    GetClientRect(dialog, &mut client);
    let pad = scale(dpi, HEADER_INSET);
    let gap = scale(dpi, CLOSE_GAP);
    let button_size = scale(dpi, CLOSE_SIZE);
    let button_left =
        client.right - scale(dpi, if toolbar(dialog) { 4 } else { CLOSE_INSET }) - button_size;
    let mut title_right = button_left;
    for id in [MORE, SEARCH, FOLDER] {
        let button = item(dialog, id);
        if !button.is_null() {
            title_right -= scale(dpi, 36);
            place(
                button,
                title_right,
                (header - button_size) / 2,
                button_size,
                button_size,
            );
        }
    }
    place(
        item(dialog, HEADING),
        pad,
        1,
        title_right - pad - gap,
        header - 2,
    );
    place(
        item(dialog, CLOSE),
        button_left,
        (header - button_size) / 2,
        button_size,
        button_size,
    );
    InvalidateRect(dialog, null(), 1);
}

unsafe fn paint_separator(dialog: HWND) {
    if item(dialog, HEADING).is_null() {
        return;
    }
    let dc = GetDC(dialog);
    if dc.is_null() {
        return;
    }
    let mut client = RECT::default();
    GetClientRect(dialog, &mut client);
    let theme = Theme::for_window(dialog);
    let brush = GetStockObject(DC_BRUSH);
    let old = SetDCBrushColor(dc, theme.edge);
    let header = header_height(dialog);
    let separator = RECT {
        left: client.left,
        top: header - 1,
        right: client.right,
        bottom: header,
    };
    FillRect(dc, &separator, brush);
    if toolbar(dialog) && !theme.high {
        SetDCBrushColor(dc, old);
        ReleaseDC(dialog, dc);
        return;
    }
    let diameter = if theme.high {
        0
    } else {
        scale(window_dpi(dialog), RADIUS * 2)
    };
    if theme.high
        || !crate::vector::rounded_outline(dc, client, diameter as f32 / 2.0, theme.edge, 1.0)
    {
        let region = CreateRoundRectRgn(
            0,
            0,
            client.right + 1,
            client.bottom + 1,
            diameter,
            diameter,
        );
        if !region.is_null() {
            FrameRgn(dc, region, brush, 1, 1);
            DeleteObject(region);
        }
    }
    SetDCBrushColor(dc, old);
    ReleaseDC(dialog, dc);
}

pub(super) unsafe fn work_area(anchor: RECT) -> RECT {
    let mut monitor = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let handle = MonitorFromRect(&anchor, MONITOR_DEFAULTTONEAREST);
    if GetMonitorInfoW(handle, &mut monitor) != 0 {
        monitor.rcWork
    } else {
        RECT {
            right: GetSystemMetrics(SM_CXSCREEN),
            bottom: GetSystemMetrics(SM_CYSCREEN),
            ..Default::default()
        }
    }
}

fn vertical_space(anchor: RECT, work: RECT, dpi: u32) -> (i32, i32) {
    let margin = scale(dpi, 8);
    let gap = scale(dpi, 4);
    (
        anchor.top - work.top - margin - gap,
        work.bottom - anchor.bottom - margin - gap,
    )
}

pub(super) fn available_height(anchor: RECT, work: RECT, dpi: u32) -> i32 {
    let (above, below) = vertical_space(anchor, work, dpi);
    above.max(below).max(1)
}

pub(super) unsafe fn place_dialog(
    dialog: HWND,
    anchor: RECT,
    work: RECT,
    dpi: u32,
    width: i32,
    height: i32,
    flags: u32,
) {
    let (margin, gap) = if toolbar(dialog) {
        (0, 0)
    } else {
        (scale(dpi, 8), scale(dpi, 4))
    };
    with_state(dialog, |flyout| flyout.motion.reanchor(dialog));
    let (above, below) = vertical_space(anchor, work, dpi);
    let width = width.clamp(1, (work.right - work.left - margin * 2).max(1));
    let height = height.clamp(1, (work.bottom - work.top - margin * 2).max(1));
    let mut owner = RECT::default();
    GetWindowRect(GetWindow(dialog, GW_OWNER), &mut owner);
    let dropdown = with_state(dialog, |f| f.dropdown.is_some()).unwrap_or(false);
    let left = if dropdown {
        anchor
            .left
            .min((owner.right - width - scale(dpi, 4)).max(owner.left))
    } else if anchor.left + anchor.right < owner.left + owner.right {
        anchor.left
    } else {
        anchor.right - width
    };
    let top = if dropdown || height <= below || below >= above {
        anchor.bottom + gap
    } else {
        anchor.top - gap - height
    };
    SetWindowPos(
        dialog,
        null_mut(),
        left.clamp(
            work.left + margin,
            (work.right - margin - width).max(work.left + margin),
        ),
        top.clamp(
            work.top + margin,
            (work.bottom - margin - height).max(work.top + margin),
        ),
        width,
        height,
        flags | SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER,
    );
}
