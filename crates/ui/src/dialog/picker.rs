mod tab_search;
use std::borrow::Cow;
use std::cell::{Cell, OnceCell};
use std::mem::size_of;
use std::ptr::null;
pub use tab_search::{search_recently_closed, search_tabs};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    DrawFocusRect, DrawTextW, FillRect, GetLayout, GetStockObject, InvalidateRect, RestoreDC,
    RoundRect, SaveDC, SelectObject, SetBkColor, SetBkMode, SetDCBrushColor, SetTextColor,
    DC_BRUSH, DT_NOPREFIX, DT_RIGHT, DT_RTLREADING, DT_SINGLELINE, DT_VCENTER, LAYOUT_RTL,
    NULL_PEN, TRANSPARENT,
};
use windows_sys::Win32::UI::Controls::{
    DRAWITEMSTRUCT, EM_SETSEL, MEASUREITEMSTRUCT, ODS_FOCUS, ODS_NOFOCUSRECT, ODS_SELECTED,
    ODT_LISTBOX, WM_MOUSELEAVE,
};
use windows_sys::Win32::UI::HiDpi::GetSystemMetricsForDpi;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_DOWN, VK_RETURN, VK_UP,
};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::{icons::GlyphPainter, theme::Theme};

use super::modal::{
    add_buttons, advance, compact_template, control_text, edit_margin, item, layout_buttons, place,
    scale, text_width, window_dpi, with_control_font, wrapped_height, Layout, CONTEXT, EDIT, LABEL,
    LISTBOX, REFRESH_DPI_LAYOUT, SS_NOPREFIX, STATIC,
};
use super::{finish, flyout, wide, Template};

const SEARCH: u16 = 101;
const RESULTS: u16 = 102;
const STATUS: u16 = 103;
const DESCRIPTION: u16 = 104;
const SEARCH_MIN_ITEMS: usize = 7;
const MAX_VISIBLE_ROWS: i32 = 9;
const ROW_HEIGHT: i32 = 34;
const ROW_INSET: i32 = 12;
const ICON_SIDE: i32 = 16;
const ICON_GAP: i32 = 10;

/// A decorative glyph for an action row. The label supplies its accessible name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChoiceIcon {
    Add,
    Folder,
    Search,
    Back,
    Forward,
    Bookmark,
    Page,
    Window,
    Extension,
    Shield(bool),
    Installed(bool),
    Settings,
    Lock,
    Info,
    Reload,
    Download,
    Warning,
    More,
    None,
}

impl ChoiceIcon {
    fn symbol(self, reverse_arrows: bool) -> Option<&'static str> {
        Some(match self {
            Self::Add => "\u{e710}",
            Self::Folder => "\u{e8b7}",
            Self::Search => "\u{e721}",
            Self::Back if reverse_arrows => "\u{e72a}",
            Self::Forward if reverse_arrows => "\u{e72b}",
            Self::Back => "\u{e72b}",
            Self::Forward => "\u{e72a}",
            Self::Bookmark => "\u{e734}",
            Self::Page => "\u{e7c3}",
            Self::Window => "\u{e78b}",
            Self::Shield(_) => "\u{ea18}",
            Self::Extension | Self::Installed(_) => "\u{ea86}",
            Self::Settings => "\u{e713}",
            Self::Lock => "\u{e72e}",
            Self::Info => "\u{e946}",
            Self::Reload => "\u{e72c}",
            Self::Download => "\u{e896}",
            Self::Warning => "\u{e7ba}",
            Self::More => "\u{e712}",
            Self::None => return None,
        })
    }
}

pub fn pick(hwnd: HWND, title: &str, labels: &[String]) -> Option<usize> {
    pick_with_selection(hwnd, title, labels, None)
}

/// Open a picker with an explicit Select button and optional initial selection.
pub fn pick_with_selection(
    hwnd: HWND,
    title: &str,
    labels: &[String],
    initial_selection: Option<usize>,
) -> Option<usize> {
    show(hwnd, title, "", labels, initial_selection, false, &[])
}

/// Show compact action rows that activate on click or Enter.
pub fn choose(hwnd: HWND, title: &str, labels: &[String]) -> Option<usize> {
    show(hwnd, title, "", labels, None, true, &[])
}

/// Show action rows with an explanation or empty-state message above them.
pub fn choose_with_description(
    hwnd: HWND,
    title: &str,
    description: &str,
    labels: &[String],
) -> Option<usize> {
    show(hwnd, title, description, labels, None, true, &[])
}

/// Show action rows and start in the list at the given item when it is present.
pub fn choose_with_selection(
    hwnd: HWND,
    title: &str,
    labels: &[String],
    initial_selection: Option<usize>,
) -> Option<usize> {
    show(hwnd, title, "", labels, initial_selection, true, &[])
}

/// Show action rows with optional description, initial selection, and icons.
/// Each icon corresponds to the label at its original index, even after filtering.
/// Missing entries and `ChoiceIcon::None` leave the row's icon space empty.
pub fn choose_with_icons(
    hwnd: HWND,
    title: &str,
    description: &str,
    labels: &[String],
    initial_selection: Option<usize>,
    icons: &[ChoiceIcon],
) -> Option<usize> {
    show(
        hwnd,
        title,
        description,
        labels,
        initial_selection,
        true,
        icons,
    )
}

fn show(
    owner: HWND,
    title: &str,
    description: &str,
    labels: &[String],
    initial_selection: Option<usize>,
    activate_on_click: bool,
    icons: &[ChoiceIcon],
) -> Option<usize> {
    let anchor = activate_on_click
        .then(|| flyout::take_anchor(owner))
        .flatten();
    if labels.is_empty() && activate_on_click && anchor.is_none() {
        super::info(
            owner,
            title,
            if description.is_empty() {
                "No items available."
            } else {
                description
            },
        );
        return None;
    }

    let icons = &icons[..icons.len().min(labels.len())];
    let state = Picker {
        tabs: None,
        labels,
        description,
        initial_selection: initial_selection.filter(|&index| index < labels.len()),
        activate_on_click,
        icons: if icons.iter().any(|&icon| icon != ChoiceIcon::None) {
            icons
        } else {
            &[]
        },
        search_keys: OnceCell::new(),
        hover: Cell::new(None),
        pressed: Cell::new(None),
    };
    let template = state.template(title);
    // Both dialog hosts retain the controls only while this borrow is live.
    let result = unsafe {
        let data = (&raw const state) as LPARAM;
        match anchor {
            Some(anchor) => flyout::show(template, owner, anchor, Some(dialog_proc), data),
            None => template.show_custom(owner, Some(dialog_proc), data),
        }
    };
    (result > 0).then(|| (result - 1) as usize)
}

struct Picker<'a> {
    tabs: Option<tab_search::Search<'a>>,
    labels: &'a [String],
    description: &'a str,
    initial_selection: Option<usize>,
    activate_on_click: bool,
    icons: &'a [ChoiceIcon],
    search_keys: OnceCell<Vec<Cow<'a, str>>>,
    hover: Cell<Option<usize>>,
    pressed: Cell<Option<usize>>,
}

impl Picker<'_> {
    fn has_list_space(&self) -> bool {
        !self.labels.is_empty() || self.description.is_empty()
    }

    fn icon_width(&self, dpi: u32) -> i32 {
        if self.icons.is_empty() {
            0
        } else {
            scale(dpi, ICON_SIDE) + scale(dpi, ICON_GAP)
        }
    }

    fn row_padding(&self, dpi: u32) -> i32 {
        2 * scale(dpi, ROW_INSET) + self.icon_width(dpi)
    }

    fn template(&self, title: &str) -> Template {
        let mut template = compact_template(title);
        if !self.description.is_empty() {
            template.add(
                STATIC,
                DESCRIPTION,
                SS_NOPREFIX,
                0,
                [8, 8, 220, 12],
                self.description,
            );
        }
        if self.tabs.is_some() || self.labels.len() >= SEARCH_MIN_ITEMS {
            // A real label keeps the edit's accessible name and Alt+S mnemonic.
            if let Some(search) = &self.tabs {
                template.add(
                    STATIC,
                    LABEL,
                    windows_sys::Win32::System::SystemServices::SS_OWNERDRAW,
                    0,
                    [0, 0, 1, 1],
                    search.title,
                );
            } else {
                template.add(STATIC, LABEL, 0, 0, [8, 8, 220, 12], "&Search");
            }
            template.add(
                EDIT,
                SEARCH,
                WS_TABSTOP | ES_AUTOHSCROLL as u32,
                if self.tabs.is_some() {
                    0
                } else {
                    WS_EX_CLIENTEDGE
                },
                [8, 24, 220, 20],
                "",
            );
        }
        let list_style =
            (LBS_NOTIFY | LBS_HASSTRINGS | LBS_OWNERDRAWFIXED | LBS_NOINTEGRALHEIGHT) as u32;
        template.add(
            LISTBOX,
            RESULTS,
            WS_TABSTOP
                | WS_VSCROLL
                | (if self.tabs.is_none() { WS_HSCROLL } else { 0 })
                | list_style,
            0,
            [8, 48, 220, 20],
            "",
        );
        template.add(STATIC, STATUS, SS_NOPREFIX, 0, [8, 48, 220, 12], "");
        if !self.activate_on_click {
            add_buttons(&mut template, "Select", Some("Cancel"), true);
        }
        template
    }

    fn search_keys(&self) -> &[Cow<'_, str>] {
        self.search_keys.get_or_init(|| {
            self.labels
                .iter()
                .map(|label| {
                    if label.is_ascii() && !label.bytes().any(|byte| byte.is_ascii_uppercase()) {
                        Cow::Borrowed(label.as_str())
                    } else {
                        Cow::Owned(label.to_lowercase())
                    }
                })
                .collect()
        })
    }

    unsafe fn layout(&self, dialog: HWND) {
        if let Some(tabs) = &self.tabs {
            tabs.layout(dialog);
            return;
        }
        let metrics = Layout::new(dialog);
        let list = item(dialog, RESULTS);
        let search = item(dialog, SEARCH);
        let description = item(dialog, DESCRIPTION);
        let status = item(dialog, STATUS);
        let dpi = window_dpi(dialog);
        let pad = metrics.px(16);
        let row_height = metrics.px(
            if matches!(self.icons.first(), Some(ChoiceIcon::Shield(_))) {
                48
            } else {
                ROW_HEIGHT
            },
        );
        let visible_rows = (self.labels.len().min(MAX_VISIBLE_ROWS as usize) as i32).max(1);
        let scrollbar = GetSystemMetricsForDpi(SM_CXVSCROLL, dpi);
        let extent =
            measure_rows(list, self.labels.iter().map(String::as_str)) + self.row_padding(dpi);
        let scrollbar_width = if self.labels.len() > visible_rows as usize {
            scrollbar
        } else {
            0
        };
        let width_hint =
            (extent + scrollbar_width).max(text_width(list, self.description)) + pad * 2;
        let width = if flyout::toolbar(dialog) {
            metrics.width(280, 360, metrics.px(360))
        } else {
            metrics.width(272, 570, width_hint)
        };
        let inner = (width - pad * 2).max(1);

        let mut top = metrics.content_top() + metrics.px(12);
        if !description.is_null() {
            let height = wrapped_height(description, self.description, inner)
                .clamp(metrics.px(18), metrics.px(96));
            place(description, pad, top, inner, height);
            top += height + metrics.px(8);
        }
        if !search.is_null() {
            place(item(dialog, LABEL), pad, top, inner, metrics.px(17));
            place(search, pad, top + metrics.px(22), inner, metrics.px(32));
            edit_margin(search, metrics.px(8));
            top += metrics.px(62);
        }

        let bottom = metrics.px(if self.activate_on_click { 12 } else { 48 });
        let available = metrics.max_height() - top - bottom;
        let fitting_rows = visible_rows.min((available / row_height).max(1));
        let vertical_scroll_width = if self.labels.len() > fitting_rows as usize {
            scrollbar
        } else {
            0
        };
        let scroll_height = if !matches!(self.icons.first(), Some(ChoiceIcon::Shield(_)))
            && extent + vertical_scroll_width > inner
        {
            GetSystemMetricsForDpi(SM_CYHSCROLL, dpi)
        } else {
            0
        };
        let rows = visible_rows.min(((available - scroll_height) / row_height).max(1));
        let list_height = if self.has_list_space() {
            rows * row_height + scroll_height
        } else {
            0
        };
        let height = top + list_height + bottom;
        metrics.resize(width, height);
        SendMessageW(list, LB_SETITEMHEIGHT, 0, row_height as LPARAM);
        place(list, pad, top, inner, list_height);
        place(
            status,
            pad + metrics.px(ROW_INSET),
            top + metrics.px(7),
            inner,
            metrics.px(23),
        );
        layout_buttons(&metrics, width, height);
    }

    unsafe fn update(&self, dialog: HWND, initial_selection: Option<usize>) {
        let search = item(dialog, SEARCH);
        let list = item(dialog, RESULTS);
        let query = if search.is_null() {
            String::new()
        } else {
            control_text(search).to_lowercase()
        };
        let terms = query.split_whitespace();
        let empty = terms.clone().next().is_none();
        let search_keys = (!empty && self.tabs.is_none()).then(|| self.search_keys());
        let previous = initial_selection.or_else(|| selected_source(list));
        let mut selected = 0;
        let mut count = 0;
        let mut text = Vec::new();
        self.hover.set(None);
        self.pressed.set(None);

        SendMessageW(list, WM_SETREDRAW, 0, 0);
        SendMessageW(list, LB_RESETCONTENT, 0, 0);
        for (source, label) in self.labels.iter().enumerate() {
            if let Some(tabs) = &self.tabs {
                if empty && !tabs.show_all.get() {
                    break;
                }
                if !terms.clone().all(|t| tabs.keys[source].contains(t)) {
                    continue;
                }
            }
            if search_keys
                .is_some_and(|keys| !terms.clone().all(|term| keys[source].contains(term)))
            {
                continue;
            }
            encode_choice(label, &mut text);
            // LBS_HASSTRINGS makes the accessibility and LB_GETTEXT label native.
            let row = SendMessageW(list, LB_ADDSTRING, 0, text.as_ptr() as LPARAM);
            if row < 0 {
                break;
            }
            if SendMessageW(list, LB_SETITEMDATA, row as usize, source as LPARAM) == LB_ERR as isize
            {
                SendMessageW(list, LB_DELETESTRING, row as usize, 0);
                break;
            }
            if previous == Some(source) {
                selected = row as usize;
            }
            count += 1;
        }

        self.refresh_extent(list);
        if count > 0 {
            SendMessageW(list, LB_SETCURSEL, selected, 0);
        }
        SendMessageW(list, WM_SETREDRAW, 1, 0);
        if let Some(tabs) = &self.tabs {
            tabs.results(dialog, count, empty && !tabs.show_all.get());
            return;
        }
        let status = item(dialog, STATUS);
        let message = if self.labels.is_empty() {
            "No items available."
        } else {
            "No matches."
        };
        SetWindowTextW(status, wide(message).as_ptr());
        ShowWindow(
            status,
            if count == 0 && self.has_list_space() {
                SW_SHOWNOACTIVATE
            } else {
                SW_HIDE
            },
        );
        ShowWindow(
            list,
            if count == 0 {
                SW_HIDE
            } else {
                SW_SHOWNOACTIVATE
            },
        );
        InvalidateRect(list, null(), 1);
        let accept = GetDlgItem(dialog, IDOK);
        if !accept.is_null() {
            EnableWindow(accept, i32::from(count > 0));
        }
    }

    unsafe fn refresh_extent(&self, list: HWND) {
        if self.tabs.is_some() || matches!(self.icons.first(), Some(ChoiceIcon::Shield(_))) {
            return;
        }
        let count = SendMessageW(list, LB_GETCOUNT, 0, 0).max(0) as usize;
        let visible = (0..count).filter_map(|row| {
            let source = SendMessageW(list, LB_GETITEMDATA, row, 0);
            self.labels.get(source as usize).map(String::as_str)
        });
        let extent = if count == 0 {
            0
        } else {
            measure_rows(list, visible) + self.row_padding(window_dpi(list))
        };
        SendMessageW(list, LB_SETHORIZONTALEXTENT, extent as usize, 0);
    }
}

unsafe extern "system" fn dialog_proc(dialog: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if message == WM_MEASUREITEM && wp == usize::from(RESULTS) && lp != 0 {
        let measure = &mut *(lp as *mut MEASUREITEMSTRUCT);
        measure.itemHeight = scale(window_dpi(dialog), ROW_HEIGHT) as u32;
        return 1;
    }
    if message == WM_INITDIALOG {
        SetWindowLongPtrW(dialog, CONTEXT, lp);
        let state = &*(lp as *const Picker<'_>);
        let search = item(dialog, SEARCH);
        let list = item(dialog, RESULTS);
        if !search.is_null() {
            SetWindowSubclass(search, Some(search_proc), 0, list as usize);
        }
        SetWindowSubclass(list, Some(list_proc), 0, lp as usize);
        crate::controls::install(dialog);
        crate::controls::set_muted(item(dialog, DESCRIPTION));
        crate::controls::set_muted(item(dialog, STATUS));
        state.layout(dialog);
        state.update(dialog, state.initial_selection);
        if state.tabs.is_some() {
            SetFocus(search);
            return 0;
        }
        if state.initial_selection.is_some() && selected_source(list) == state.initial_selection {
            SetFocus(list);
            return 0;
        }
        return 1;
    }

    let state = GetWindowLongPtrW(dialog, CONTEXT) as *const Picker<'_>;
    let Some(state) = state.as_ref() else {
        return 0;
    };
    match message {
        WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED => {
            if let Some(tabs) = &state.tabs {
                tabs.motion_preference_changed(dialog);
            }
            0
        }
        WM_DPICHANGED | WM_DISPLAYCHANGE => {
            // The dialog manager replaces the font before the posted layout refresh.
            PostMessageW(dialog, REFRESH_DPI_LAYOUT, 0, 0);
            0
        }
        REFRESH_DPI_LAYOUT => {
            state.layout(dialog);
            if state.tabs.is_some() {
                state.update(dialog, None);
            } else {
                state.refresh_extent(item(dialog, RESULTS));
            }
            1
        }
        WM_TIMER if wp == tab_search::TIMER && state.tabs.is_some() => {
            if let Some(tabs) = &state.tabs {
                tabs.tick(dialog);
            }
            1
        }
        tab_search::SHOW_ALL if state.tabs.is_some() => {
            if let Some(tabs) = &state.tabs {
                tabs.show_all.set(true);
            }
            state.update(dialog, None);
            1
        }
        WM_DRAWITEM
            if state.tabs.is_some()
                && lp != 0
                && (*(lp as *const DRAWITEMSTRUCT)).hwndItem == item(dialog, LABEL) =>
        {
            let draw = &*(lp as *const DRAWITEMSTRUCT);
            let theme = Theme::for_window(dialog);
            let previous = SetDCBrushColor(draw.hDC, theme.surface);
            FillRect(draw.hDC, &draw.rcItem, GetStockObject(DC_BRUSH));
            SetDCBrushColor(draw.hDC, previous);
            GlyphPainter::new().draw(
                draw.hDC,
                "\u{e721}",
                draw.rcItem,
                scale(window_dpi(dialog), 16),
                theme.muted,
            );
            1
        }
        WM_DRAWITEM if wp == usize::from(RESULTS) && lp != 0 => {
            let draw = &*(lp as *const DRAWITEMSTRUCT);
            if draw.CtlType != ODT_LISTBOX {
                return 0;
            }
            draw_row(dialog, state, draw);
            1
        }
        WM_COMMAND => {
            let id = (wp & 0xffff) as u16;
            let notification = ((wp >> 16) & 0xffff) as u32;
            match (id, notification) {
                (SEARCH, EN_CHANGE) => {
                    if let Some(tabs) = &state.tabs {
                        tabs.reset_show_all();
                    }
                    state.update(dialog, None)
                }
                (RESULTS, LBN_DBLCLK) => accept(dialog),
                (id, _) if i32::from(id) == IDOK => accept(dialog),
                (id, _) if i32::from(id) == IDCANCEL => {
                    finish(dialog, 0);
                }
                _ => return 0,
            }
            1
        }
        WM_CLOSE => {
            finish(dialog, 0);
            1
        }
        _ => 0,
    }
}

unsafe fn draw_row(dialog: HWND, state: &Picker<'_>, draw: &DRAWITEMSTRUCT) {
    let dc = draw.hDC;
    let saved = SaveDC(dc);
    if saved == 0 {
        return;
    }
    let theme = Theme::for_window(dialog);
    let dpi = window_dpi(draw.hwndItem);
    let selected = draw.itemState & ODS_SELECTED != 0;
    let hover = state.hover.get() == Some(draw.itemID as usize);
    let (fill, text_color) = if selected {
        (theme.selected, theme.selected_text)
    } else if hover && !theme.high {
        (theme.hover, theme.hover_text)
    } else {
        (theme.surface, theme.text)
    };

    // Keep backgrounds and focus geometry stationary as row content scrolls.
    let mut client = RECT::default();
    GetClientRect(draw.hwndItem, &mut client);
    let bounds = RECT {
        left: client.left,
        right: client.right,
        top: draw.rcItem.top,
        bottom: draw.rcItem.bottom,
    };
    let brush = GetStockObject(DC_BRUSH);
    SetDCBrushColor(dc, theme.surface);
    FillRect(dc, &bounds, brush);
    let diameter = scale(dpi, 10);
    let inset = scale(dpi, 2);
    let row = RECT {
        left: bounds.left + inset,
        top: bounds.top + inset,
        right: bounds.right - inset,
        bottom: bounds.bottom - inset,
    };
    if selected || (hover && !theme.high) {
        if theme.high {
            SetDCBrushColor(dc, fill);
            FillRect(dc, &bounds, brush);
        } else if !crate::vector::rounded(dc, row, diameter as f32 / 2.0, fill, None) {
            SetDCBrushColor(dc, fill);
            SelectObject(dc, brush);
            SelectObject(dc, GetStockObject(NULL_PEN));
            RoundRect(
                dc, row.left, row.top, row.right, row.bottom, diameter, diameter,
            );
        }
    }

    if let Some(label) = state
        .labels
        .get(draw.itemData)
        .filter(|_| draw.itemID != u32::MAX)
    {
        let font = SendMessageW(draw.hwndItem, WM_GETFONT, 0, 0);
        if font != 0 {
            SelectObject(dc, font as _);
        }
        SetBkMode(dc, TRANSPARENT as i32);
        SetBkColor(dc, fill);
        SetTextColor(dc, text_color);
        let ex = GetWindowLongPtrW(draw.hwndItem, GWL_EXSTYLE) as u32;
        let mirrored = GetLayout(dc) & LAYOUT_RTL != 0;
        let rtl = mirrored || ex & (WS_EX_RTLREADING | WS_EX_LAYOUTRTL) != 0;
        let leading_right = rtl && !mirrored;
        let pad = scale(dpi, ROW_INSET);
        let scroll = GetScrollPos(draw.hwndItem, SB_HORZ);
        let icon_width = state.icon_width(dpi);
        let side = scale(dpi, ICON_SIDE);
        let (mut rect, icon_bounds) = if leading_right {
            let leading = bounds.right - pad + scroll;
            (
                RECT {
                    left: bounds.left + pad,
                    right: leading - icon_width,
                    ..bounds
                },
                RECT {
                    left: leading - side,
                    right: leading,
                    ..bounds
                },
            )
        } else {
            let leading = bounds.left + pad - scroll;
            (
                RECT {
                    left: leading + icon_width,
                    right: bounds.right - pad,
                    ..bounds
                },
                RECT {
                    left: leading,
                    right: leading + side,
                    ..bounds
                },
            )
        };
        let muted = !selected && !hover && !theme.high;
        if let Some(symbol) = state
            .icons
            .get(draw.itemData)
            .and_then(|icon| icon.symbol(leading_right))
        {
            if icon_bounds.left < bounds.right && icon_bounds.right > bounds.left {
                let color = if muted { theme.muted } else { text_color };
                GlyphPainter::new().draw(dc, symbol, icon_bounds, side, color);
            }
        }

        let mut text = Vec::new();
        encode_choice(label, &mut text);
        let full = &text[..text.len() - 1];
        let mut format = DT_NOPREFIX | DT_SINGLELINE | DT_VCENTER;
        if rtl {
            format |= DT_RTLREADING;
        }
        let extensions = matches!(state.icons.first(), Some(ChoiceIcon::Shield(_)));
        if extensions && !leading_right {
            use windows_sys::Win32::Graphics::Gdi::DT_END_ELLIPSIS;
            let title = full
                .windows(5)
                .rposition(|s| s == [32, 32, 183, 32, 32])
                .map_or(full, |at| &full[..at]);
            match state.icons.get(draw.itemData) {
                Some(ChoiceIcon::Shield(on)) => {
                    crate::controls::switch_glyph(
                        fill,
                        dc,
                        RECT {
                            right: row.right - pad,
                            ..row
                        },
                        dpi,
                        theme,
                        true,
                        false,
                        *on,
                    );
                    rect.right -= scale(dpi, 50);
                }
                Some(ChoiceIcon::Installed(on)) => {
                    let mut end = rect;
                    end.left = end.right - side;
                    GlyphPainter::new().draw(dc, "\u{e76c}", end, side, text_color);
                    rect.right = end.left - pad;
                    let mut status = rect;
                    rect.bottom -= scale(dpi, 10);
                    status.top += scale(dpi, 10);
                    let label: Vec<_> = if *on { "Enabled" } else { "Disabled" }
                        .encode_utf16()
                        .collect();
                    SetTextColor(dc, if muted { theme.muted } else { text_color });
                    crate::text::label(dc, &label, &mut status, format);
                    SetTextColor(dc, text_color);
                }
                Some(ChoiceIcon::Settings) => {
                    let line = RECT {
                        bottom: bounds.top + 1,
                        ..bounds
                    };
                    SetDCBrushColor(dc, theme.edge);
                    FillRect(dc, &line, brush);
                }
                _ => {}
            }
            crate::text::label(dc, title, &mut rect, format | DT_END_ELLIPSIS);
            RestoreDC(dc, saved);
            return;
        }
        let width = if state.tabs.is_some() {
            format |= windows_sys::Win32::Graphics::Gdi::DT_END_ELLIPSIS;
            0
        } else {
            advance(dc, full)
        };
        if leading_right {
            format |= DT_RIGHT;
            rect.left = rect.left.min(rect.right - width);
        } else {
            rect.right = rect.right.max(rect.left + width);
        }
        let supporting_text = [b' ' as u16, b' ' as u16, 0xb7, b' ' as u16, b' ' as u16];
        let split = full
            .windows(supporting_text.len())
            .position(|part| part == supporting_text);
        if let Some(at) = split.filter(|_| muted && !rtl && state.tabs.is_none()) {
            DrawTextW(dc, full.as_ptr(), at as i32, &mut rect, format);
            rect.left += advance(dc, &full[..at]);
            SetTextColor(dc, theme.muted);
            DrawTextW(
                dc,
                full[at..].as_ptr(),
                (full.len() - at) as i32,
                &mut rect,
                format,
            );
        } else {
            DrawTextW(dc, full.as_ptr(), full.len() as i32, &mut rect, format);
        }
    }
    if draw.itemState & ODS_FOCUS != 0 && draw.itemState & ODS_NOFOCUSRECT == 0 {
        DrawFocusRect(dc, &row);
    }
    RestoreDC(dc, saved);
}

fn encode_choice(label: &str, text: &mut Vec<u16>) {
    text.clear();
    text.extend(label.encode_utf16().map(|unit| match unit {
        0 => 0xfffd,
        9 | 10 | 13 => u16::from(b' '),
        _ => unit,
    }));
    text.push(0);
}

unsafe fn measure_rows<'a>(list: HWND, labels: impl Iterator<Item = &'a str>) -> i32 {
    with_control_font(list, |dc| {
        let mut text = Vec::new();
        labels
            .map(|label| {
                encode_choice(label, &mut text);
                advance(dc, &text[..text.len() - 1])
            })
            .max()
            .unwrap_or(0)
    })
    .unwrap_or(0)
}

unsafe fn selected_source(list: HWND) -> Option<usize> {
    let selected = SendMessageW(list, LB_GETCURSEL, 0, 0);
    if selected < 0 {
        return None;
    }
    let source = SendMessageW(list, LB_GETITEMDATA, selected as usize, 0);
    (source >= 0).then_some(source as usize)
}

unsafe fn accept(dialog: HWND) {
    if let Some(source) = selected_source(item(dialog, RESULTS)) {
        finish(dialog, source as isize + 1);
    }
}

unsafe fn request_accept(child: HWND) {
    SendMessageW(GetParent(child), WM_COMMAND, IDOK as WPARAM, 0);
}

unsafe fn wants_enter(lp: LPARAM) -> bool {
    (lp as *const MSG)
        .as_ref()
        .is_some_and(|msg| msg.message == WM_KEYDOWN && msg.wParam == usize::from(VK_RETURN))
}

unsafe extern "system" fn search_proc(
    search: HWND,
    message: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    list: usize,
) -> LRESULT {
    match message {
        WM_NCDESTROY => {
            RemoveWindowSubclass(search, Some(search_proc), id);
        }
        WM_GETDLGCODE if wants_enter(lp) => {
            return DefSubclassProc(search, message, wp, lp) | DLGC_WANTMESSAGE as LRESULT;
        }
        WM_KEYDOWN if wp == usize::from(VK_RETURN) => {
            if !tab_search::expand_empty(search, list as HWND) {
                request_accept(search);
            }
            return 0;
        }
        WM_CHAR if wp == usize::from(VK_RETURN) => return 0,
        WM_CHAR if wp == 1 => {
            SendMessageW(search, EM_SETSEL, 0, -1);
            return 0;
        }
        WM_KEYDOWN if wp == usize::from(VK_UP) || wp == usize::from(VK_DOWN) => {
            let list = list as HWND;
            if tab_search::expand_empty(search, list) {
                return 0;
            }
            let current = SendMessageW(list, LB_GETCURSEL, 0, 0);
            let count = SendMessageW(list, LB_GETCOUNT, 0, 0);
            if count > 0 {
                let direction = if wp == usize::from(VK_UP) { -1 } else { 1 };
                let next = (current + direction).clamp(0, count - 1);
                SendMessageW(list, LB_SETCURSEL, next as usize, 0);
            }
            return 0;
        }
        _ => {}
    }
    DefSubclassProc(search, message, wp, lp)
}

unsafe extern "system" fn list_proc(
    list: HWND,
    message: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    state: usize,
) -> LRESULT {
    let state = &*(state as *const Picker<'_>);
    match message {
        WM_NCDESTROY => {
            RemoveWindowSubclass(list, Some(list_proc), id);
        }
        WM_GETDLGCODE if wants_enter(lp) => {
            return DefSubclassProc(list, message, wp, lp) | DLGC_WANTMESSAGE as LRESULT;
        }
        WM_KEYDOWN if wp == usize::from(VK_RETURN) => {
            request_accept(list);
            return 0;
        }
        WM_CHAR if wp == usize::from(VK_RETURN) => return 0,
        WM_MOUSEMOVE => {
            let row = hit_row(list, lp);
            if state.hover.get().is_none() && row.is_some() {
                TrackMouseEvent(&mut TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: list,
                    dwHoverTime: 0,
                });
            }
            set_hover(list, state, row);
        }
        WM_MOUSELEAVE | WM_MOUSEWHEEL | WM_VSCROLL => {
            set_hover(list, state, None);
        }
        WM_LBUTTONDOWN if state.activate_on_click => {
            state.pressed.set(hit_row(list, lp));
        }
        WM_LBUTTONUP if state.activate_on_click => {
            let pressed = state.pressed.take();
            let released = hit_row(list, lp);
            let result = DefSubclassProc(list, message, wp, lp);
            if let Some(row) = pressed.filter(|_| pressed == released) {
                if SendMessageW(list, LB_GETCURSEL, 0, 0) == row as LRESULT {
                    request_accept(list);
                }
            }
            return result;
        }
        WM_CAPTURECHANGED | WM_CANCELMODE => {
            state.pressed.set(None);
        }
        _ => {}
    }
    DefSubclassProc(list, message, wp, lp)
}

unsafe fn hit_row(list: HWND, lp: LPARAM) -> Option<usize> {
    let row = SendMessageW(list, LB_ITEMFROMPOINT, 0, lp);
    if row >> 16 != 0 {
        return None;
    }
    let row = row as usize;
    let mut rect = RECT::default();
    let y = (lp >> 16) as i16 as i32;
    let found = SendMessageW(list, LB_GETITEMRECT, row, &mut rect as *mut RECT as LPARAM);
    (found >= 0 && y >= rect.top && y < rect.bottom).then_some(row)
}

unsafe fn set_hover(list: HWND, state: &Picker<'_>, row: Option<usize>) {
    let old = state.hover.replace(row);
    if old != row {
        for index in old.into_iter().chain(row) {
            let mut rect = RECT::default();
            if SendMessageW(
                list,
                LB_GETITEMRECT,
                index,
                &mut rect as *mut RECT as LPARAM,
            ) >= 0
            {
                InvalidateRect(list, &rect, 0);
            }
        }
    }
}
