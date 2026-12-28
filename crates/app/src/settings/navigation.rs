use super::{
    read_text, send, set_text, wide, Page, ACCENT, AUTO_FLOAT_VIDEO, BACKGROUND, BLOCKED_HOSTS,
    BLOCK_KNOWN_TRACKERS, CLEAR_DATA, COLLAPSED, COMMANDS, COMPACT, DEFAULT_BINDING, DEFAULT_ZOOM,
    EXCLUSIONS, EXTENSIONS, HOME, HTTPS_ONLY, IMPORT_FILTER_LIST, MANAGE_EXTENSIONS, MEMORY, MICA,
    MODE, PAGE_THEME, POPUPS, POPUP_EXCEPTIONS, PRIVACY_DETAILS, REBIND, RELEASE_SLEEPERS, RESTORE,
    SEARCH, SLEEP, TAB_PREVIEWS, THEME, TRACKER_DETAILS, TRACKER_EXCEPTIONS, TRACKING, VERTICAL,
};
use std::{
    mem::size_of,
    ptr::{null, null_mut},
};
use ui::theme::Theme;
use windows::{
    core::GUID,
    Win32::{
        Foundation::HWND as ComHwnd,
        System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER},
        UI::Accessibility::{
            CLSID_AccPropServices, HelpText_Property_GUID, IAccPropServices, Name_Property_GUID,
            PROPID_ACC_HELP, PROPID_ACC_NAME,
        },
    },
};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Gdi::*,
        UI::{
            Accessibility::NotifyWinEvent,
            Controls::{
                BST_CHECKED, BST_UNCHECKED, DRAWITEMSTRUCT, EM_LIMITTEXT, EM_SETCUEBANNER,
                EM_SETMARGINS, EM_SETSEL, ODS_FOCUS, ODS_NOFOCUSRECT, ODS_SELECTED, WM_MOUSELEAVE,
            },
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::{
                GetFocus, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_DOWN, VK_END,
                VK_ESCAPE, VK_HOME, VK_LEFT, VK_RETURN, VK_RIGHT, VK_UP,
            },
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
};

pub(super) const FIRST_SECTION: u16 = 700;
pub(super) const SEARCH_EDIT: u16 = 706;
pub(super) const SEARCH_RESULTS: u16 = 707;
pub(super) const SEARCH_EMPTY: u16 = 708;

const SUBCLASS: usize = 1;
const SELECTED: *const u16 = w!("AstraSettingsCategorySelected");
const HOVERED: *const u16 = w!("AstraSettingsCategoryHovered");
const PRESSED_ROW: *const u16 = w!("AstraSettingsSearchPressedRow");
const SEARCH_PROPERTIES: [GUID; 4] = [
    PROPID_ACC_NAME,
    Name_Property_GUID,
    PROPID_ACC_HELP,
    HelpText_Property_GUID,
];

pub(super) struct Destination {
    pub(super) page: Page,
    pub(super) focus: Option<u16>,
}

struct Entry {
    page: Page,
    title: Option<&'static str>,
    control: Option<u16>,
    keywords: &'static str,
}

impl Entry {
    const fn category(page: Page, keywords: &'static str) -> Self {
        Self {
            page,
            title: None,
            control: None,
            keywords,
        }
    }

    const fn setting(
        page: Page,
        title: &'static str,
        control: u16,
        keywords: &'static str,
    ) -> Self {
        Self {
            page,
            title: Some(title),
            control: Some(control),
            keywords,
        }
    }

    fn title(&self) -> &'static str {
        self.title.unwrap_or_else(|| self.page.title())
    }

    fn label(&self) -> String {
        match self.title {
            Some(title) => format!("{title}  ·  {}", self.page.title()),
            None => self.page.title().to_owned(),
        }
    }
}

// Index the controls users can actually reach, including labels which are
// separate native controls and synonyms that may never appear in window text.
#[rustfmt::skip]
static INDEX: &[Entry] = {
    use Page::*;
    &[
        Entry::category(Appearance, "look personalization design display"),
        Entry::category(Startup, "launch start homepage address navigation"),
        Entry::category(Performance, "speed resources cpu ram energy"),
        Entry::category(Privacy, "protection permissions safety"),
        Entry::category(Shortcuts, "keys hotkeys keybindings accelerators commands"),
        Entry::category(Filters, "blocking rules blocklist"),
        Entry::setting(Appearance, "Browser theme", THEME, "dark light system colors mode"),
        Entry::setting(Appearance, "New tab background", BACKGROUND, "wallpaper image alpine night dawn solid color gradient"),
        Entry::setting(Appearance, "Accent color", ACCENT, "colour highlight custom"),
        Entry::setting(Appearance, "Use Mica", MICA, "backdrop transparency material"),
        Entry::setting(Appearance, "Show tabs vertically", VERTICAL, "vertical tabs sidebar"),
        Entry::setting(Appearance, "Collapse vertical tab sidebar", COLLAPSED, "collapsed split rail"),
        Entry::setting(Appearance, "Use compact controls", COMPACT, "density spacing toolbar"),
        Entry::setting(Appearance, "Float playing videos", AUTO_FLOAT_VIDEO, "picture in picture pip switching tabs"),
        Entry::setting(Appearance, "Default page zoom", DEFAULT_ZOOM, "text size scale magnify"),
        Entry::setting(Appearance, "Website appearance", PAGE_THEME, "web page dark light theme color scheme dark mode"),
        Entry::setting(Startup, "Restore previous windows and tabs", RESTORE, "session launch continue reopen startup"),
        Entry::setting(Startup, "Home page", HOME, "homepage start url address"),
        Entry::setting(Startup, "Search engine", SEARCH, "address bar google bing duckduckgo brave ecosia"),
        Entry::setting(Startup, "Require HTTPS for web pages", HTTPS_ONLY, "secure upgrade http https only"),
        Entry::setting(Performance, "Memory mode", MODE, "ram memory saver savings balanced maximum"),
        Entry::setting(Performance, "Sleep delay in minutes", SLEEP, "tab sleeping idle timeout"),
        Entry::setting(Performance, "Memory target in MB", MEMORY, "ram limit pressure threshold"),
        Entry::setting(Performance, "Sites that stay awake", EXCLUSIONS, "sleeping tabs exclusions exceptions never sleep"),
        Entry::setting(Performance, "Show tab previews", TAB_PREVIEWS, "hover cards thumbnail preview"),
        Entry::setting(Performance, "Release sleeping tabs", RELEASE_SLEEPERS, "discard unload ram memory pressure"),
        Entry::setting(Privacy, "Tracking prevention", TRACKING, "trackers protection strict balanced basic"),
        Entry::setting(Privacy, "Block unsolicited pop-ups", POPUPS, "popups popup windows tabs permission"),
        Entry::setting(Privacy, "Pop-up exceptions", POPUP_EXCEPTIONS, "popup popups allow sites permission"),
        Entry::setting(Privacy, "Block known tracker hosts", BLOCK_KNOWN_TRACKERS, "builtin blocklist tracking"),
        Entry::setting(Privacy, "View tracker hosts", TRACKER_DETAILS, "built in list tracking domains"),
        Entry::setting(Privacy, "Tracker exceptions", TRACKER_EXCEPTIONS, "tracking allowlist builtin list"),
        Entry::setting(Privacy, "Enable extensions", EXTENSIONS, "addons restart"),
        Entry::setting(Privacy, "Manage extensions", MANAGE_EXTENSIONS, "addons install unpacked developer"),
        Entry::setting(Privacy, "Clear browsing data", CLEAR_DATA, "delete cache cookies history storage"),
        Entry::setting(Privacy, "Privacy details", PRIVACY_DETAILS, "diagnostics telemetry crash smartscreen webview2"),
        Entry::setting(Shortcuts, "Browser commands", COMMANDS, "keyboard keys hotkeys commands"),
        Entry::setting(Shortcuts, "Change shortcut", REBIND, "keyboard rebind customize hotkeys keybindings"),
        Entry::setting(Shortcuts, "Restore default shortcut", DEFAULT_BINDING, "keyboard reset hotkeys keybindings"),
        Entry::setting(Filters, "Blocked hosts", BLOCKED_HOSTS, "custom rules blocklist domains ip addresses"),
        Entry::setting(Filters, "Import filter list", IMPORT_FILTER_LIST, "adblock abp ublock domains blocklist"),
    ]
};

fn section(id: u16) -> Option<(Page, &'static str)> {
    Page::TABS
        .get(usize::from(id.checked_sub(FIRST_SECTION)?))
        .copied()
}

fn section_id(page: Page) -> Option<u16> {
    Page::TABS
        .iter()
        .position(|(section, _)| *section == page)
        .map(|index| FIRST_SECTION + index as u16)
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
}

fn matches(query: &str) -> Vec<usize> {
    let normalized = query.to_lowercase();
    let terms: Vec<_> = words(&normalized).collect();
    if terms.is_empty() {
        return Vec::new();
    }
    let phrase = terms.join(" ");
    let mut ranked = Vec::new();
    for (index, entry) in INDEX.iter().enumerate() {
        let lower_title = entry.title().to_lowercase();
        let title = words(&lower_title).collect::<Vec<_>>().join(" ");
        let category = entry.page.title().to_lowercase();
        if !terms.iter().all(|&term| {
            title.contains(term) || category.contains(term) || entry.keywords.contains(term)
        }) {
            continue;
        }
        let rank = if title == phrase {
            0
        } else if title.starts_with(&phrase) {
            1
        } else if terms.iter().all(|&term| title.contains(term)) {
            2
        } else if entry.title.is_none() {
            3
        } else if terms.iter().any(|&term| title.contains(term)) {
            4
        } else {
            5
        };
        ranked.push((rank, index));
    }
    ranked.sort_unstable();
    ranked.into_iter().map(|(_, index)| index).collect()
}

unsafe fn child(hwnd: HWND, id: u16) -> HWND {
    GetDlgItem(hwnd, i32::from(id))
}

unsafe fn show_overlay(hwnd: HWND, results: bool, empty: bool) {
    for (id, show) in [(SEARCH_RESULTS, results), (SEARCH_EMPTY, empty)] {
        let control = child(hwnd, id);
        if show {
            SetWindowPos(
                control,
                HWND_TOP,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER | SWP_SHOWWINDOW,
            );
        } else {
            ShowWindow(control, SW_HIDE);
        }
    }
}

unsafe fn update_results(hwnd: HWND) {
    let query = read_text(hwnd, SEARCH_EDIT);
    let list = child(hwnd, SEARCH_RESULTS);
    RemovePropW(list, PRESSED_ROW);
    SendMessageW(list, LB_RESETCONTENT, 0, 0);
    if query.trim().is_empty() {
        show_overlay(hwnd, false, false);
        return;
    }
    for index in matches(&query) {
        let label = wide(&INDEX[index].label());
        let row = SendMessageW(list, LB_ADDSTRING, 0, label.as_ptr() as LPARAM);
        if row >= 0 {
            SendMessageW(list, LB_SETITEMDATA, row as WPARAM, index as LPARAM);
        }
    }
    let found = SendMessageW(list, LB_GETCOUNT, 0, 0) > 0;
    if found {
        SendMessageW(list, LB_SETCURSEL, 0, 0);
        super::layout::fit_search_results(hwnd);
    }
    show_overlay(hwnd, found, !found);
}

unsafe fn result_index(list: HWND, row: usize) -> Option<usize> {
    let index = SendMessageW(list, LB_GETITEMDATA, row, 0) as usize;
    (index < INDEX.len()).then_some(index)
}

pub(super) unsafe fn clear_search(hwnd: HWND) {
    let edit = child(hwnd, SEARCH_EDIT);
    if GetWindowTextLengthW(edit) > 0 {
        set_text(hwnd, SEARCH_EDIT, "");
    }
    let list = child(hwnd, SEARCH_RESULTS);
    RemovePropW(list, PRESSED_ROW);
    SendMessageW(list, LB_RESETCONTENT, 0, 0);
    show_overlay(hwnd, false, false);
}

pub(super) unsafe fn select(hwnd: HWND, page: Page) {
    clear_search(hwnd);
    for (index, (category, _)) in Page::TABS.iter().enumerate() {
        let button = child(hwnd, FIRST_SECTION + index as u16);
        let selected = *category == page;
        let was_selected = !GetPropW(button, SELECTED).is_null();
        if selected == was_selected {
            continue;
        }
        if selected {
            SetPropW(button, SELECTED, std::ptr::dangling_mut());
        } else {
            RemovePropW(button, SELECTED);
        }
        InvalidateRect(button, null(), 0);
        NotifyWinEvent(
            EVENT_OBJECT_STATECHANGE,
            button,
            OBJID_CLIENT,
            CHILDID_SELF as i32,
        );
    }
}

pub(super) unsafe fn command(hwnd: HWND, id: u16, code: u16) -> Option<Destination> {
    match (id, u32::from(code)) {
        (SEARCH_EDIT, EN_CHANGE) => update_results(hwnd),
        (SEARCH_RESULTS, LBN_DBLCLK) => {
            let list = child(hwnd, SEARCH_RESULTS);
            if IsWindowVisible(list) == 0 {
                return None;
            }
            let row = SendMessageW(list, LB_GETCURSEL, 0, 0);
            let entry = INDEX.get(result_index(list, row as usize)?)?;
            return Some(Destination {
                page: entry.page,
                focus: entry.control.or_else(|| section_id(entry.page)),
            });
        }
        (_, BN_CLICKED) => {
            let (page, _) = section(id)?;
            return Some(Destination { page, focus: None });
        }
        _ => {}
    }
    None
}

unsafe fn activate_result(hwnd: HWND) {
    let list = child(hwnd, SEARCH_RESULTS);
    if IsWindowVisible(list) != 0 && SendMessageW(list, LB_GETCURSEL, 0, 0) >= 0 {
        let command = usize::from(SEARCH_RESULTS) | ((LBN_DBLCLK as usize) << 16);
        SendMessageW(hwnd, WM_COMMAND, command, list as LPARAM);
    }
}

unsafe fn result_at(list: HWND, position: LPARAM) -> Option<usize> {
    let hit = SendMessageW(list, LB_ITEMFROMPOINT, 0, position);
    let row = (hit & 0xffff) as usize;
    let mut bounds = RECT::default();
    let y = (position >> 16) as i16 as i32;
    (hit >> 16 == 0
        && SendMessageW(
            list,
            LB_GETITEMRECT,
            row,
            &mut bounds as *mut RECT as LPARAM,
        ) >= 0
        && (bounds.top..bounds.bottom).contains(&y))
    .then_some(row)
}

unsafe extern "system" fn search_proc(
    control: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    accessibility: usize,
) -> LRESULT {
    let hwnd = GetParent(control);
    let edit = child(hwnd, SEARCH_EDIT);
    let list = child(hwnd, SEARCH_RESULTS);
    let key = wparam as u16;
    match message {
        WM_NCDESTROY => {
            RemovePropW(control, PRESSED_ROW);
            RemoveWindowSubclass(control, Some(search_proc), id);
            if accessibility != 0 {
                let accessibility = Box::from_raw(accessibility as *mut IAccPropServices);
                let _ = accessibility.ClearHwndProps(
                    ComHwnd(control),
                    OBJID_CLIENT as u32,
                    CHILDID_SELF,
                    &SEARCH_PROPERTIES,
                );
            }
        }
        WM_GETDLGCODE
            if lparam != 0
                && (key == VK_RETURN || key == VK_ESCAPE && GetWindowTextLengthW(edit) > 0) =>
        {
            return DefSubclassProc(control, message, wparam, lparam) | DLGC_WANTMESSAGE as LRESULT;
        }
        WM_KEYDOWN if key == VK_RETURN => {
            activate_result(hwnd);
            return 0;
        }
        WM_KEYDOWN if key == VK_ESCAPE && GetWindowTextLengthW(edit) > 0 => {
            if control == list {
                SetFocus(edit);
            }
            clear_search(hwnd);
            return 0;
        }
        WM_KEYDOWN if control == edit && matches!(key, VK_UP | VK_DOWN) => {
            if IsWindowVisible(list) != 0 {
                let current = SendMessageW(list, LB_GETCURSEL, 0, 0);
                let count = SendMessageW(list, LB_GETCOUNT, 0, 0);
                let delta = if key == VK_UP { -1 } else { 1 };
                if count > 0 {
                    SendMessageW(
                        list,
                        LB_SETCURSEL,
                        (current + delta).clamp(0, count - 1) as WPARAM,
                        0,
                    );
                }
            }
            return 0;
        }
        WM_CHAR if matches!(key, VK_RETURN | VK_ESCAPE) => return 0,
        WM_CHAR if control == edit && wparam == 1 => {
            SendMessageW(edit, EM_SETSEL, 0, -1);
            return 0;
        }
        WM_SETFOCUS | WM_KILLFOCUS => {
            let result = DefSubclassProc(control, message, wparam, lparam);
            if message == WM_SETFOCUS
                && control == edit
                && wparam as HWND != list
                && GetWindowTextLengthW(edit) > 0
            {
                update_results(hwnd);
            }
            if message == WM_KILLFOCUS && wparam as HWND != edit && wparam as HWND != list {
                show_overlay(hwnd, false, false);
            }
            if control == edit {
                RedrawWindow(edit, null(), null_mut(), RDW_FRAME | RDW_INVALIDATE);
            }
            return result;
        }
        WM_NCPAINT | WM_PRINT if control == edit => {
            let result = DefSubclassProc(control, message, wparam, lparam);
            let theme = Theme::for_window(edit);
            if !theme.high {
                if message == WM_NCPAINT {
                    let dc = GetWindowDC(edit);
                    if !dc.is_null() {
                        draw_search_frame(edit, dc, theme);
                        ReleaseDC(edit, dc);
                    }
                } else if lparam & PRF_NONCLIENT as LPARAM != 0 && wparam != 0 {
                    draw_search_frame(edit, wparam as HDC, theme);
                }
            }
            return result;
        }
        WM_PAINT | WM_PRINTCLIENT if control == edit => {
            let result = DefSubclassProc(control, message, wparam, lparam);
            if message == WM_PAINT {
                let dc = GetDC(edit);
                if !dc.is_null() {
                    draw_search_icon(edit, dc);
                    ReleaseDC(edit, dc);
                }
                // Native EDIT repaints its rectangular client after WM_NCPAINT.
                // Finish the curved focus outline over the four client corners.
                let theme = Theme::for_window(edit);
                if !theme.high {
                    let dc = GetWindowDC(edit);
                    if !dc.is_null() {
                        draw_search_frame(edit, dc, theme);
                        ReleaseDC(edit, dc);
                    }
                }
            } else if wparam != 0 {
                draw_search_icon(edit, wparam as HDC);
            }
            return result;
        }
        WM_LBUTTONDOWN if control == list => {
            if let Some(row) = result_at(list, lparam) {
                SetPropW(list, PRESSED_ROW, (row + 1) as _);
            }
        }
        WM_LBUTTONUP if control == list => {
            let pressed = RemovePropW(list, PRESSED_ROW) as usize;
            let released = result_at(list, lparam);
            let result = DefSubclassProc(control, message, wparam, lparam);
            if pressed
                .checked_sub(1)
                .is_some_and(|row| released == Some(row))
                && released == Some(SendMessageW(list, LB_GETCURSEL, 0, 0) as usize)
            {
                activate_result(hwnd);
            }
            return result;
        }
        WM_CANCELMODE | WM_CAPTURECHANGED => {
            RemovePropW(control, PRESSED_ROW);
        }
        _ => {}
    }
    DefSubclassProc(control, message, wparam, lparam)
}

unsafe extern "system" fn section_proc(
    button: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    let key = wparam as u16;
    match message {
        WM_NCDESTROY => {
            RemovePropW(button, SELECTED);
            RemovePropW(button, HOVERED);
            RemoveWindowSubclass(button, Some(section_proc), id);
        }
        BM_GETCHECK => {
            return if GetPropW(button, SELECTED).is_null() {
                BST_UNCHECKED
            } else {
                BST_CHECKED
            } as LRESULT;
        }
        WM_GETDLGCODE => {
            let code =
                DefSubclassProc(button, message, wparam, lparam) | DLGC_WANTARROWS as LRESULT;
            return if lparam != 0 && matches!(key, VK_RETURN | VK_HOME | VK_END) {
                code | DLGC_WANTMESSAGE as LRESULT
            } else {
                code
            };
        }
        WM_KEYDOWN if key == VK_RETURN => {
            SendMessageW(button, BM_CLICK, 0, 0);
            return 0;
        }
        WM_CHAR if key == VK_RETURN => return 0,
        WM_KEYDOWN if matches!(key, VK_UP | VK_DOWN | VK_LEFT | VK_RIGHT | VK_HOME | VK_END) => {
            let index = GetDlgCtrlID(button) - i32::from(FIRST_SECTION);
            let count = Page::TABS.len() as i32;
            let next = match key {
                VK_UP | VK_LEFT => (index - 1).rem_euclid(count),
                VK_DOWN | VK_RIGHT => (index + 1).rem_euclid(count),
                VK_HOME => 0,
                _ => count - 1,
            };
            let target = child(GetParent(button), FIRST_SECTION + next as u16);
            SetFocus(target);
            SendMessageW(target, BM_CLICK, 0, 0);
            return 0;
        }
        WM_MOUSEMOVE if GetPropW(button, HOVERED).is_null() => {
            let mut track = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: button,
                dwHoverTime: 0,
            };
            TrackMouseEvent(&mut track);
            SetPropW(button, HOVERED, std::ptr::dangling_mut());
            InvalidateRect(button, null(), 0);
        }
        WM_MOUSELEAVE => {
            RemovePropW(button, HOVERED);
            InvalidateRect(button, null(), 0);
        }
        WM_UPDATEUISTATE => {
            InvalidateRect(button, null(), 0);
        }
        _ => {}
    }
    DefSubclassProc(button, message, wparam, lparam)
}

pub(super) unsafe fn install(hwnd: HWND) {
    for index in 0..Page::TABS.len() {
        SetWindowSubclass(
            child(hwnd, FIRST_SECTION + index as u16),
            Some(section_proc),
            SUBCLASS,
            0,
        );
    }
    let edit = child(hwnd, SEARCH_EDIT);
    install_search_edit(edit);
    SetWindowSubclass(child(hwnd, SEARCH_RESULTS), Some(search_proc), SUBCLASS, 0);
    SendMessageW(edit, EM_LIMITTEXT, 128, 0);
    SendMessageW(edit, EM_SETCUEBANNER, 1, w!("Search settings") as LPARAM);
    clear_search(hwnd);
    refresh(hwnd);
}

unsafe fn install_search_edit(edit: HWND) {
    let properties: Option<IAccPropServices> =
        CoCreateInstance(&CLSID_AccPropServices, None, CLSCTX_INPROC_SERVER).ok();
    let properties =
        properties.map_or(null_mut(), |properties| Box::into_raw(Box::new(properties)));
    if SetWindowSubclass(edit, Some(search_proc), SUBCLASS, properties as usize) == 0 {
        if !properties.is_null() {
            drop(Box::from_raw(properties));
        }
        return;
    }
    if let Some(properties) = properties.as_ref() {
        for (property, label) in [
            (PROPID_ACC_NAME, windows::core::w!("Search settings")),
            (Name_Property_GUID, windows::core::w!("Search settings")),
            (
                PROPID_ACC_HELP,
                windows::core::w!("Use arrow keys to choose a result, Enter to open it, or Escape to clear the search."),
            ),
            (
                HelpText_Property_GUID,
                windows::core::w!("Use arrow keys to choose a result, Enter to open it, or Escape to clear the search."),
            ),
        ] {
            let _ = properties.SetHwndPropStr(
                ComHwnd(edit), OBJID_CLIENT as u32, CHILDID_SELF, property, label,
            );
        }
    }
}

fn px(dip: i32, dpi: u32) -> i32 {
    (dip * dpi as i32 + 48) / 96
}

unsafe fn window_dpi(hwnd: HWND) -> u32 {
    let dpi = GetDpiForWindow(hwnd);
    if dpi == 0 {
        96
    } else {
        dpi
    }
}

pub(super) unsafe fn refresh(hwnd: HWND) {
    let dpi = window_dpi(hwnd);
    let leading = px(34, dpi) as LPARAM;
    let trailing = px(10, dpi) as LPARAM;
    send(
        hwnd,
        SEARCH_EDIT,
        EM_SETMARGINS,
        (EC_LEFTMARGIN | EC_RIGHTMARGIN) as WPARAM,
        leading | (trailing << 16),
    );
    send(
        hwnd,
        SEARCH_RESULTS,
        LB_SETITEMHEIGHT,
        0,
        px(42, dpi) as LPARAM,
    );
    super::layout::fit_search_results(hwnd);
}

unsafe fn draw_search_frame(edit: HWND, dc: HDC, theme: Theme) {
    let mut bounds = RECT::default();
    if GetWindowRect(edit, &mut bounds) == 0 {
        return;
    }
    let (width, height) = (bounds.right - bounds.left, bounds.bottom - bounds.top);
    if width < 2 || height < 2 {
        return;
    }
    let dpi = window_dpi(edit);
    let radius = px(18, dpi).min(height);
    let shape = CreateRoundRectRgn(0, 0, width + 1, height + 1, radius, radius);
    let corners = CreateRectRgn(0, 0, width, height);
    let saved = SaveDC(dc);
    if !shape.is_null() && !corners.is_null() && saved != 0 {
        let brush = GetStockObject(DC_BRUSH);
        SelectObject(dc, brush);
        CombineRgn(corners, corners, shape, RGN_DIFF);
        SetDCBrushColor(dc, theme.surface);
        FillRgn(dc, corners, brush);
        let focused = GetFocus() == edit;
        let edge = if focused { theme.primary } else { theme.edge };
        let weight = px(if focused { 2 } else { 1 }, dpi);
        SetDCBrushColor(dc, edge);
        FrameRgn(dc, shape, brush, weight, weight);
    }
    if saved != 0 {
        RestoreDC(dc, saved);
    }
    if !corners.is_null() {
        DeleteObject(corners);
    }
    if !shape.is_null() {
        DeleteObject(shape);
    }
}

unsafe fn draw_search_icon(edit: HWND, dc: HDC) {
    let mut bounds = RECT::default();
    if GetClientRect(edit, &mut bounds) == 0 {
        return;
    }
    let dpi = window_dpi(edit);
    let x = px(10, dpi);
    let y = (bounds.bottom - px(16, dpi)) / 2;
    if y < 0 || x + px(16, dpi) > bounds.right {
        return;
    }
    let theme = Theme::for_window(edit);
    let ink = if theme.high {
        theme.text
    } else if GetFocus() == edit {
        theme.primary
    } else {
        theme.muted
    };
    let pen = CreatePen(PS_SOLID, px(1, dpi).max(1), ink);
    if pen.is_null() {
        return;
    }
    let old_pen = SelectObject(dc, pen);
    let old_brush = SelectObject(dc, GetStockObject(NULL_BRUSH));
    Ellipse(dc, x, y, x + px(12, dpi), y + px(12, dpi));
    MoveToEx(dc, x + px(10, dpi), y + px(10, dpi), null_mut());
    LineTo(dc, x + px(16, dpi), y + px(16, dpi));
    SelectObject(dc, old_brush);
    SelectObject(dc, old_pen);
    DeleteObject(pen);
}

unsafe fn rounded(dc: HDC, bounds: RECT, color: u32, radius: i32) {
    let brush = CreateSolidBrush(color);
    if brush.is_null() {
        return;
    }
    let old_brush = SelectObject(dc, brush);
    let old_pen = SelectObject(dc, GetStockObject(NULL_PEN));
    RoundRect(
        dc,
        bounds.left,
        bounds.top,
        bounds.right,
        bounds.bottom,
        radius,
        radius,
    );
    SelectObject(dc, old_pen);
    SelectObject(dc, old_brush);
    DeleteObject(brush);
}

unsafe fn fill(dc: HDC, bounds: &RECT, color: u32) {
    let brush = CreateSolidBrush(color);
    if !brush.is_null() {
        FillRect(dc, bounds, brush);
        DeleteObject(brush);
    }
}

fn inset(bounds: RECT, dx: i32, dy: i32) -> RECT {
    RECT {
        left: bounds.left + dx,
        top: bounds.top + dy,
        right: bounds.right - dx,
        bottom: bounds.bottom - dy,
    }
}

// Small 16-unit outline icons keep the category recognizable in narrow mode.
unsafe fn glyph(dc: HDC, page: Page, origin: POINT, dpi: u32, ink: u32) {
    const DISPLAY: &[&[(i32, i32)]] = &[
        &[(1, 2), (15, 2), (15, 11), (1, 11), (1, 2)],
        &[(8, 11), (8, 14)],
        &[(5, 14), (11, 14)],
    ];
    const HOME: &[&[(i32, i32)]] = &[
        &[(1, 7), (8, 1), (15, 7)],
        &[
            (3, 6),
            (3, 14),
            (6, 14),
            (6, 10),
            (10, 10),
            (10, 14),
            (13, 14),
            (13, 6),
        ],
    ];
    const GAUGE: &[&[(i32, i32)]] = &[
        &[
            (3, 13),
            (1, 10),
            (1, 7),
            (3, 4),
            (6, 2),
            (10, 2),
            (13, 4),
            (15, 7),
            (15, 10),
            (13, 13),
        ],
        &[(8, 10), (11, 6)],
        &[(4, 7), (5, 8)],
        &[(8, 4), (8, 5)],
    ];
    const SHIELD: &[&[(i32, i32)]] = &[
        &[
            (8, 1),
            (14, 4),
            (13, 10),
            (11, 13),
            (8, 15),
            (5, 13),
            (3, 10),
            (2, 4),
            (8, 1),
        ],
        &[(5, 8), (7, 10), (11, 6)],
    ];
    const KEYBOARD: &[&[(i32, i32)]] = &[
        &[(1, 4), (15, 4), (15, 13), (1, 13), (1, 4)],
        &[(4, 7), (5, 7)],
        &[(8, 7), (9, 7)],
        &[(11, 7), (12, 7)],
        &[(5, 10), (11, 10)],
    ];
    const FILTER: &[&[(i32, i32)]] =
        &[&[(1, 2), (15, 2), (10, 8), (10, 12), (6, 15), (6, 8), (1, 2)]];
    let strokes = match page {
        Page::Appearance => DISPLAY,
        Page::Startup => HOME,
        Page::Performance => GAUGE,
        Page::Privacy => SHIELD,
        Page::Shortcuts => KEYBOARD,
        Page::Filters => FILTER,
    };
    let pen = CreatePen(PS_SOLID, px(1, dpi).max(1), ink);
    if pen.is_null() {
        return;
    }
    let old = SelectObject(dc, pen);
    for stroke in strokes {
        let mut points = [POINT::default(); 10];
        for (point, (x, y)) in points.iter_mut().zip(stroke.iter()) {
            point.x = origin.x + px(*x, dpi);
            point.y = origin.y + px(*y, dpi);
        }
        Polyline(dc, points.as_ptr(), stroke.len() as i32);
    }
    SelectObject(dc, old);
    DeleteObject(pen);
}

unsafe fn text(dc: HDC, caption: &str, mut bounds: RECT, color: u32, flags: u32) {
    if bounds.right <= bounds.left {
        return;
    }
    let label = wide(caption);
    SetTextColor(dc, color);
    SetBkMode(dc, TRANSPARENT as i32);
    DrawTextW(
        dc,
        label.as_ptr(),
        (label.len() - 1) as i32,
        &mut bounds,
        DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX | flags,
    );
}

unsafe fn draw_section(item: &DRAWITEMSTRUCT, page: Page, caption: &str, theme: Theme, dpi: u32) {
    let dc = item.hDC;
    let button = item.hwndItem;
    let bounds = item.rcItem;
    let pill = inset(bounds, px(2, dpi), px(2, dpi));
    let selected = !GetPropW(button, SELECTED).is_null();
    let hovered = !GetPropW(button, HOVERED).is_null();
    let (background, ink) = if selected && !theme.high {
        (
            mix_color(theme.selected, theme.primary, 13),
            theme.selected_text,
        )
    } else if selected {
        (theme.selected, theme.selected_text)
    } else if hovered || item.itemState & ODS_SELECTED != 0 {
        (theme.hover, theme.hover_text)
    } else {
        (theme.surface, theme.text)
    };
    fill(dc, &bounds, theme.surface);
    if theme.high {
        fill(dc, &pill, background);
    } else if selected || hovered || item.itemState & ODS_SELECTED != 0 {
        rounded(dc, pill, background, px(12, dpi));
    }
    let width = bounds.right - bounds.left;
    let full = width >= px(134, dpi);
    if selected {
        let marker = RECT {
            left: pill.left + px(2, dpi),
            right: pill.left + px(5, dpi),
            top: pill.top + px(8, dpi),
            bottom: pill.bottom - px(8, dpi),
        };
        if marker.bottom > marker.top {
            if theme.high {
                fill(dc, &marker, ink);
            } else {
                rounded(dc, marker, theme.primary, px(3, dpi));
            }
        }
    }
    if full || width < px(72, dpi) {
        let origin = POINT {
            x: if full {
                pill.left + px(13, dpi)
            } else {
                (pill.left + pill.right - px(16, dpi)) / 2
            },
            y: (pill.top + pill.bottom - px(16, dpi)) / 2,
        };
        glyph(dc, page, origin, dpi, ink);
    }
    if width >= px(72, dpi) {
        let left = if full {
            pill.left + px(39, dpi)
        } else {
            pill.left + px(9, dpi)
        };
        let right = pill.right - px(7, dpi);
        text(
            dc,
            caption,
            RECT {
                left,
                right,
                ..pill
            },
            ink,
            if full { DT_LEFT } else { DT_CENTER },
        );
    }
    if item.itemState & (ODS_FOCUS | ODS_NOFOCUSRECT) == ODS_FOCUS {
        DrawFocusRect(dc, &inset(pill, px(3, dpi), px(2, dpi)));
    }
}

fn mix_color(base: u32, tint: u32, amount: u32) -> u32 {
    [0, 8, 16].iter().fold(0, |color, &shift| {
        let base_channel = (base >> shift) & 0xff;
        let tint_channel = (tint >> shift) & 0xff;
        color | (((base_channel * (100 - amount) + tint_channel * amount + 50) / 100) << shift)
    })
}

unsafe fn draw_result(item: &DRAWITEMSTRUCT, theme: Theme, dpi: u32) {
    let dc = item.hDC;
    let row = item.rcItem;
    let selected = item.itemState & ODS_SELECTED != 0;
    let (background, ink) = if selected {
        (theme.selected, theme.selected_text)
    } else {
        (theme.field, theme.text)
    };
    fill(dc, &row, background);
    let Some(entry) =
        result_index(item.hwndItem, item.itemID as usize).and_then(|index| INDEX.get(index))
    else {
        return;
    };
    glyph(
        dc,
        entry.page,
        POINT {
            x: row.left + px(10, dpi),
            y: (row.top + row.bottom - px(16, dpi)) / 2,
        },
        dpi,
        if selected { ink } else { theme.muted },
    );
    let bounds = RECT {
        left: row.left + px(36, dpi),
        right: row.right - px(10, dpi),
        ..row
    };
    if entry.title.is_some() {
        let middle = (row.top + row.bottom) / 2;
        text(
            dc,
            entry.title(),
            RECT {
                top: row.top + px(3, dpi),
                bottom: middle + px(1, dpi),
                ..bounds
            },
            ink,
            DT_LEFT,
        );
        text(
            dc,
            entry.page.title(),
            RECT {
                top: middle,
                bottom: row.bottom - px(3, dpi),
                ..bounds
            },
            if selected { ink } else { theme.muted },
            DT_LEFT,
        );
    } else {
        text(dc, entry.title(), bounds, ink, DT_LEFT);
    }
    if item.itemState & (ODS_FOCUS | ODS_NOFOCUSRECT) == ODS_FOCUS {
        DrawFocusRect(dc, &inset(row, px(2, dpi), px(1, dpi)));
    }
}

pub(super) unsafe fn draw(hwnd: HWND, item: &DRAWITEMSTRUCT) -> bool {
    let id = item.CtlID as u16;
    let category = section(id);
    if !matches!(id, SEARCH_RESULTS | SEARCH_EMPTY) && category.is_none() {
        return false;
    }
    let dc = item.hDC;
    let saved = SaveDC(dc);
    if saved == 0 {
        return true;
    }
    let font = SendMessageW(item.hwndItem, WM_GETFONT, 0, 0) as HFONT;
    if !font.is_null() {
        SelectObject(dc, font);
    }
    let theme = Theme::for_window(hwnd);
    let dpi = window_dpi(hwnd);
    if let Some((page, caption)) = category {
        draw_section(item, page, caption, theme, dpi);
    } else if id == SEARCH_RESULTS {
        draw_result(item, theme, dpi);
    } else {
        let border = px(1, dpi).max(1);
        fill(dc, &item.rcItem, theme.edge);
        fill(dc, &inset(item.rcItem, border, border), theme.field);
        let caption = read_text(hwnd, SEARCH_EMPTY);
        text(
            dc,
            &caption,
            inset(item.rcItem, px(12, dpi), 0),
            theme.text,
            DT_LEFT,
        );
    }
    RestoreDC(dc, saved);
    true
}
