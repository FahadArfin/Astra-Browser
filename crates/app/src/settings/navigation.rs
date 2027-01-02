use super::visual::{outline_ellipse, stroke};
use super::{
    read_text, send, set_text, wide, Page, ABOUT_HELP, ABOUT_UPDATES, ACCENT, ACCESS_SHORTCUTS,
    ACCESS_ZOOM, AUTO_FLOAT_VIDEO, BACKGROUND, BLOCKED_HOSTS, BLOCK_KNOWN_TRACKERS, CLEAR_DATA,
    COLLAPSED, COMMANDS, COMPACT, DEFAULT_BINDING, DEFAULT_ZOOM, DOWNLOAD_FOLDER, DOWNLOAD_MANAGE,
    EXCLUSIONS, EXTENSIONS, HOME, HTTPS_ONLY, IMPORT_FILTER_LIST, MANAGE_EXTENSIONS, MEMORY, MICA,
    MODE, PAGE_THEME, PASSWORD_MANAGE, POPUPS, POPUP_EXCEPTIONS, PRIVACY_DETAILS, PROFILE_IMPORT,
    PROFILE_MANAGE, REBIND, RELEASE_SLEEPERS, RESTORE, SEARCH, SLEEP, TAB_PREVIEWS, THEME,
    TRACKER_DETAILS, TRACKER_EXCEPTIONS, TRACKING, VERTICAL,
};
use std::{
    mem::size_of,
    ptr::{null, null_mut},
};
use ui::theme::Theme;
use ui::vector;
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
        Entry::category(Profiles, "users people account import migration"),
        Entry::category(Passwords, "password vault credential login address autofill payment methods card"),
        Entry::category(Privacy, "protection permissions safety"),
        Entry::category(Appearance, "look personalization design display"),
        Entry::category(Startup, "launch start homepage address navigation"),
        Entry::category(Downloads, "files download folder location"),
        Entry::category(Accessibility, "a11y readability zoom keyboard navigation"),
        Entry::category(Performance, "speed resources cpu ram energy"),
        Entry::category(Shortcuts, "keys hotkeys keybindings accelerators commands"),
        Entry::category(Filters, "blocking rules blocklist"),
        Entry::category(Extensions, "add ons addons developer install unpacked"),
        Entry::category(About, "astra browser version build updates help documentation"),
        Entry::setting(Profiles, "Profile manager", PROFILE_MANAGE, "add create switch user profiles account"),
        Entry::setting(Profiles, "Import browser data", PROFILE_IMPORT, "bookmarks favorites passwords history migrate transfer"),
        Entry::setting(Passwords, "Password managers", PASSWORD_MANAGE, "credentials autofill login vault"),
        Entry::setting(Passwords, "Manage address autofill", super::ADDRESS_AUTOFILL_MANAGE, "contact information email phone form data clear saved addresses"),
        Entry::setting(Appearance, "Browser theme", THEME, "dark light system colors mode"),
        Entry::setting(Appearance, "Choose home shortcuts", super::EDIT_SITES, "new tab quick links icons apps favorites"),
        Entry::setting(Appearance, "New tab background", BACKGROUND, "wallpaper image alpine night dawn solid color gradient"),
        Entry::setting(Appearance, "Accent color", ACCENT, "colour highlight custom"),
        Entry::setting(Appearance, "Use Mica", MICA, "backdrop transparency material"),
        Entry::setting(Appearance, "Show tabs vertically", VERTICAL, "vertical tabs sidebar"),
        Entry::setting(Appearance, "Collapse vertical tab sidebar", COLLAPSED, "collapsed split rail"),
        Entry::setting(Appearance, "Use compact controls", COMPACT, "density spacing toolbar"),
        Entry::setting(Appearance, "Bookmarks bar", super::BOOKMARK_BAR, "favorites show hide always new tab toolbar"),
        Entry::setting(Appearance, "Float playing videos", AUTO_FLOAT_VIDEO, "picture in picture pip switching tabs"),
        Entry::setting(Appearance, "Default page zoom", DEFAULT_ZOOM, "text size scale magnify"),
        Entry::setting(Appearance, "Website appearance", PAGE_THEME, "web page dark light theme color scheme dark mode"),
        Entry::setting(Startup, "Restore previous windows and tabs", RESTORE, "session launch continue reopen startup"),
        Entry::setting(Startup, "Home page", HOME, "homepage start url address"),
        Entry::setting(Startup, "Search engine", SEARCH, "address bar google bing duckduckgo brave ecosia"),
        Entry::setting(Startup, "Show live Google and YouTube suggestions", super::PREDICTIONS, "address bar autocomplete predictions search privacy"),
        Entry::setting(Startup, "Require HTTPS for web pages", HTTPS_ONLY, "secure upgrade http https only"),
        Entry::setting(Downloads, "Open downloads", DOWNLOAD_MANAGE, "files transfers download history"),
        Entry::setting(Downloads, "Open downloads folder", DOWNLOAD_FOLDER, "directory location explorer files"),
        Entry::setting(Accessibility, "Page zoom", ACCESS_ZOOM, "scale magnify content text readability"),
        Entry::setting(Accessibility, "Keyboard shortcuts", ACCESS_SHORTCUTS, "keys navigation hotkeys commands"),
        Entry::setting(Performance, "Use GPU rendering for tabs and toolbar", super::GPU_STRIP, "directcomposition direct2d graphics acceleration d3d11 vram"),
        Entry::setting(Performance, "X timeline playback", super::LIGHTWEIGHT_X, "lightweight twitter media ram memory smart autoplay images maximum savings standard"),
        Entry::setting(Performance, "Use Slickdeals Lite", super::SLICKDEALS_LITE, "slickdeals deals lightweight lite full site ram memory savings reload"),
        Entry::setting(Performance, "Automatic native player", super::AUTO_NATIVE, "youtube twitch kick replay vod video playback mpv"),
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
        Entry::setting(Privacy, "Clear browsing data", CLEAR_DATA, "delete cache cookies history storage"),
        Entry::setting(Privacy, "Privacy details", PRIVACY_DETAILS, "diagnostics telemetry crash smartscreen webview2"),
        Entry::setting(Shortcuts, "Browser commands", COMMANDS, "keyboard keys hotkeys commands"),
        Entry::setting(Shortcuts, "Change shortcut", REBIND, "keyboard rebind customize hotkeys keybindings"),
        Entry::setting(Shortcuts, "Restore default shortcut", DEFAULT_BINDING, "keyboard reset hotkeys keybindings"),
        Entry::setting(Filters, "Blocked hosts", BLOCKED_HOSTS, "custom rules blocklist domains ip addresses"),
        Entry::setting(Filters, "Import filter list", IMPORT_FILTER_LIST, "adblock abp ublock domains blocklist"),
        Entry::setting(Extensions, "Enable extensions", EXTENSIONS, "addons restart"),
        Entry::setting(Extensions, "Manage extensions", MANAGE_EXTENSIONS, "addons install unpacked developer"),
        Entry::setting(About, "About Astra and updates", ABOUT_UPDATES, "version build release check update downloads automatic github"),
        Entry::setting(About, "Help", ABOUT_HELP, "documentation support guide"),
    ]
};

fn section(id: u16) -> Option<(Page, &'static str)> {
    Page::TABS.into_iter().find(|(page, _)| page.id() == id)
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
    for (category, _) in Page::TABS {
        let button = child(hwnd, category.id());
        let selected = category == page;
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
                focus: entry.control.or(Some(entry.page.id())),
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
            let control_id = GetDlgCtrlID(button);
            let Some(index) = Page::TABS
                .iter()
                .position(|(page, _)| i32::from(page.id()) == control_id)
            else {
                return DefSubclassProc(button, message, wparam, lparam);
            };
            let count = Page::TABS.len();
            let next = match key {
                VK_UP | VK_LEFT => (index + count - 1) % count,
                VK_DOWN | VK_RIGHT => (index + 1) % count,
                VK_HOME => 0,
                _ => count - 1,
            };
            let target = child(GetParent(button), Page::TABS[next].0.id());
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
    for (page, _) in Page::TABS {
        SetWindowSubclass(child(hwnd, page.id()), Some(section_proc), SUBCLASS, 0);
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
    let leading = px(33, dpi) as LPARAM;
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
        px(40, dpi) as LPARAM,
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
    let radius = px(16, dpi).min(height);
    let shape = CreateRoundRectRgn(0, 0, width + 1, height + 1, radius, radius);
    let corners = CreateRectRgn(0, 0, width, height);
    let saved = SaveDC(dc);
    if !shape.is_null() && !corners.is_null() && saved != 0 {
        let brush = GetStockObject(DC_BRUSH);
        SelectObject(dc, brush);
        CombineRgn(corners, corners, shape, RGN_DIFF);
        SetDCBrushColor(dc, theme.tray);
        FillRgn(dc, corners, brush);
        let focused = GetFocus() == edit;
        let edge = if focused {
            navigation_blue(theme)
        } else {
            mix_color(theme.field, theme.text, 23)
        };
        let weight = px(if focused { 2 } else { 1 }, dpi).max(1);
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
    let x = px(11, dpi);
    let y = (bounds.bottom - px(14, dpi)) / 2;
    if y < 0 || x + px(14, dpi) > bounds.right {
        return;
    }
    let theme = Theme::for_window(edit);
    let ink = if theme.high { theme.text } else { theme.muted };
    // The Windows cue banner can use dark gray on a charcoal field.
    // Preserve the native name and input behavior, including during composition.
    if !theme.high && GetWindowTextLengthW(edit) == 0 {
        let saved = SaveDC(dc);
        if saved != 0 {
            let font = SendMessageW(edit, WM_GETFONT, 0, 0);
            if font != 0 {
                SelectObject(dc, font as _);
            }
            let mut hint = RECT {
                left: px(34, dpi),
                top: px(3, dpi),
                right: bounds.right - px(8, dpi),
                bottom: bounds.bottom - px(3, dpi),
            };
            if hint.right > hint.left && hint.bottom > hint.top {
                fill(dc, &hint, theme.field);
                hint.left += px(2, dpi);
                text(
                    dc,
                    "Search settings",
                    hint,
                    theme.muted,
                    DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
                );
            }
            RestoreDC(dc, saved);
        }
    }
    let width = px(1, dpi).max(1);
    let diameter = px(11, dpi);
    outline_ellipse(
        dc,
        RECT {
            left: x,
            top: y,
            right: x + diameter,
            bottom: y + diameter,
        },
        ink,
        width,
    );
    let start = px(9, dpi);
    let end = px(14, dpi);
    stroke(
        dc,
        &[(x + start, y + start), (x + end, y + end)],
        ink,
        width,
    );
}

unsafe fn rounded(dc: HDC, bounds: RECT, color: u32, diameter: i32) {
    if vector::rounded(dc, bounds, diameter as f32 / 2.0, color, None) {
        return;
    }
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
        diameter,
        diameter,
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

// Outline icons share a 16-DIP square in the sidebar and search rows.
unsafe fn glyph(dc: HDC, page: Page, origin: POINT, dpi: u32, ink: u32) {
    const PROFILE: &[&[(i32, i32)]] = &[
        &[
            (4, 1),
            (12, 1),
            (14, 3),
            (14, 13),
            (12, 15),
            (4, 15),
            (2, 13),
            (2, 3),
            (4, 1),
        ],
        &[(4, 13), (5, 11), (11, 11), (12, 13)],
    ];
    const KEY: &[&[(i32, i32)]] = &[&[
        (7, 8),
        (1, 14),
        (1, 15),
        (4, 15),
        (4, 13),
        (6, 13),
        (6, 11),
        (8, 9),
    ]];
    const LOCK: &[&[(i32, i32)]] = &[
        &[(4, 6), (4, 4), (6, 2), (10, 2), (12, 4), (12, 6)],
        &[
            (3, 6),
            (13, 6),
            (14, 7),
            (14, 13),
            (13, 14),
            (3, 14),
            (2, 13),
            (2, 7),
            (3, 6),
        ],
        &[(8, 9), (8, 11)],
    ];
    const PALETTE: &[&[(i32, i32)]] = &[
        &[
            (8, 1),
            (4, 2),
            (2, 4),
            (1, 7),
            (2, 10),
            (5, 11),
            (7, 10),
            (9, 11),
            (9, 13),
            (11, 15),
        ],
        &[
            (11, 15),
            (13, 14),
            (15, 11),
            (15, 7),
            (13, 3),
            (10, 1),
            (8, 1),
        ],
        &[(5, 5), (6, 5)],
        &[(8, 4), (9, 4)],
        &[(11, 6), (12, 6)],
        &[(12, 9), (13, 9)],
    ];
    const TAB: &[&[(i32, i32)]] = &[&[
        (2, 2),
        (6, 2),
        (8, 4),
        (13, 4),
        (14, 5),
        (14, 13),
        (13, 14),
        (2, 14),
        (1, 13),
        (1, 3),
        (2, 2),
    ]];
    const DOWNLOAD: &[&[(i32, i32)]] = &[
        &[(8, 1), (8, 12)],
        &[(4, 8), (8, 12), (12, 8)],
        &[(2, 15), (14, 15)],
    ];
    const PERSON: &[&[(i32, i32)]] = &[
        &[
            (6, 6),
            (2, 5),
            (1, 6),
            (2, 7),
            (5, 8),
            (5, 10),
            (3, 14),
            (4, 15),
            (5, 15),
            (8, 11),
        ],
        &[
            (8, 11),
            (11, 15),
            (12, 15),
            (13, 14),
            (11, 10),
            (11, 8),
            (14, 7),
            (15, 6),
            (14, 5),
            (10, 6),
            (6, 6),
        ],
    ];
    const COMPUTER: &[&[(i32, i32)]] = &[
        &[(2, 4), (14, 4), (14, 11), (2, 11), (2, 4)],
        &[(1, 13), (15, 13)],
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
    const PUZZLE: &[&[(i32, i32)]] = &[
        &[
            (2, 3),
            (6, 3),
            (6, 2),
            (7, 1),
            (9, 1),
            (10, 2),
            (10, 3),
            (14, 3),
            (14, 6),
        ],
        &[
            (14, 6),
            (13, 6),
            (12, 7),
            (12, 9),
            (13, 10),
            (14, 10),
            (14, 14),
            (10, 14),
        ],
        &[
            (10, 14),
            (10, 13),
            (9, 12),
            (7, 12),
            (6, 13),
            (6, 14),
            (2, 14),
            (2, 10),
        ],
        &[(2, 10), (1, 10), (0, 9), (0, 7), (1, 6), (2, 6), (2, 3)],
    ];
    const INFO: &[&[(i32, i32)]] = &[&[(8, 5), (8, 6)], &[(8, 8), (8, 12)]];
    type Ellipses = &'static [(i32, i32, i32, i32)];
    let (strokes, ellipses): (_, Ellipses) = match page {
        Page::Profiles => (PROFILE, &[(5, 3, 11, 9)]),
        Page::Passwords => (KEY, &[(6, 1, 16, 11), (10, 4, 13, 7)]),
        Page::Privacy => (LOCK, &[]),
        Page::Appearance => (PALETTE, &[]),
        Page::Startup => (TAB, &[]),
        Page::Downloads => (DOWNLOAD, &[]),
        Page::Accessibility => (PERSON, &[(6, 1, 10, 5)]),
        Page::Performance => (COMPUTER, &[]),
        Page::Shortcuts => (KEYBOARD, &[]),
        Page::Filters => (FILTER, &[]),
        Page::Extensions => (PUZZLE, &[]),
        Page::About => (INFO, &[(1, 1, 16, 16)]),
    };
    let width = px(1, dpi).max(1);
    if vector::icon(dc, origin, dpi, ink, strokes, ellipses) {
        return;
    }
    for path in strokes {
        let mut points = [(0, 0); 11];
        for (point, &(x, y)) in points.iter_mut().zip(path.iter()) {
            *point = (origin.x + px(x, dpi), origin.y + px(y, dpi));
        }
        stroke(dc, &points[..path.len()], ink, width);
    }
    for &(left, top, right, bottom) in ellipses {
        outline_ellipse(
            dc,
            RECT {
                left: origin.x + px(left, dpi),
                top: origin.y + px(top, dpi),
                right: origin.x + px(right, dpi),
                bottom: origin.y + px(bottom, dpi),
            },
            ink,
            width,
        );
    }
}

unsafe fn text(dc: HDC, caption: &str, mut bounds: RECT, color: u32, flags: u32) {
    if bounds.right <= bounds.left {
        return;
    }
    let label = wide(caption);
    SetTextColor(dc, color);
    SetBkMode(dc, TRANSPARENT as i32);
    ui::text::label(
        dc,
        &label[..label.len() - 1],
        &mut bounds,
        DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX | flags,
    );
}

unsafe fn draw_section(item: &DRAWITEMSTRUCT, page: Page, caption: &str, theme: Theme, dpi: u32) {
    let dc = item.hDC;
    let button = item.hwndItem;
    let bounds = item.rcItem;
    let selected = !GetPropW(button, SELECTED).is_null();
    let hovered = !GetPropW(button, HOVERED).is_null() || item.itemState & ODS_SELECTED != 0;
    let ink = if theme.high && selected {
        theme.selected_text
    } else if theme.high && hovered {
        theme.hover_text
    } else {
        theme.text
    };
    fill(dc, &bounds, theme.tray);
    if selected || hovered {
        if theme.high {
            fill(
                dc,
                &bounds,
                if selected {
                    theme.selected
                } else {
                    theme.hover
                },
            );
        } else {
            let amount = if selected { 15 } else { 8 };
            let background = mix_color(theme.tray, theme.text, amount);
            rounded(dc, bounds, background, px(16, dpi));
        }
    }
    let width = bounds.right - bounds.left;
    let height = bounds.bottom - bounds.top;
    let full = width >= px(180, dpi);
    let icon_only = width < px(72, dpi);
    let show_icon = icon_only || width >= px(106, dpi);
    if selected {
        let marker_height = px(17, dpi).min(height);
        let top = bounds.top + (height - marker_height) / 2;
        let left = bounds.left + px(if full { 10 } else { 3 }, dpi);
        let marker = RECT {
            left,
            right: left + px(3, dpi),
            top,
            bottom: top + marker_height,
        };
        if theme.high {
            fill(dc, &marker, ink);
        } else {
            rounded(dc, marker, navigation_blue(theme), px(3, dpi));
        }
    }
    if show_icon {
        let origin = POINT {
            x: if icon_only {
                bounds.left + (width - px(16, dpi)) / 2
            } else {
                bounds.left + px(if full { 34 } else { 13 }, dpi)
            },
            y: bounds.top + (height - px(16, dpi)) / 2,
        };
        let icon_ink = if theme.high { ink } else { theme.muted };
        glyph(dc, page, origin, dpi, icon_ink);
    }
    if !icon_only {
        let left = if full {
            58
        } else if show_icon {
            35
        } else {
            9
        };
        text(
            dc,
            caption,
            RECT {
                left: bounds.left + px(left, dpi),
                right: bounds.right - px(7, dpi),
                ..bounds
            },
            ink,
            if show_icon { DT_LEFT } else { DT_CENTER },
        );
    }
    if item.itemState & (ODS_FOCUS | ODS_NOFOCUSRECT) == ODS_FOCUS {
        DrawFocusRect(dc, &inset(bounds, px(3, dpi), px(2, dpi)));
    }
}

fn navigation_blue(theme: Theme) -> u32 {
    // Light and dark navigation accents, represented as COLORREFs.
    if theme.dark {
        0xffcaa9
    } else {
        0xb86500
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
    let ink = if selected && theme.high {
        theme.selected_text
    } else {
        theme.text
    };
    fill(dc, &row, theme.field);
    let Some(entry) =
        result_index(item.hwndItem, item.itemID as usize).and_then(|index| INDEX.get(index))
    else {
        return;
    };
    if selected {
        if theme.high {
            fill(dc, &row, theme.selected);
        } else {
            rounded(
                dc,
                inset(row, px(3, dpi), px(1, dpi)),
                mix_color(theme.field, theme.text, 14),
                px(8, dpi),
            );
        }
    }
    glyph(
        dc,
        entry.page,
        POINT {
            x: row.left + px(10, dpi),
            y: (row.top + row.bottom - px(16, dpi)) / 2,
        },
        dpi,
        if theme.high { ink } else { theme.muted },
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
            if theme.high { ink } else { theme.muted },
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
        let contents = inset(item.rcItem, border, border);
        if theme.high {
            fill(dc, &item.rcItem, theme.edge);
            fill(dc, &contents, theme.field);
        } else {
            fill(dc, &item.rcItem, theme.tray);
            rounded(dc, item.rcItem, theme.edge, px(12, dpi));
            rounded(dc, contents, theme.field, px(10, dpi));
        }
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
