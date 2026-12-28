use crate::page_theme;
use model::{navigation, shortcuts, Action, Settings};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::rc::Rc;
use ui::dialog;
use url::{Host, Url};
use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::Dialogs::{
    ChooseColorW, CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW,
};
use windows_sys::Win32::UI::Controls::{
    CheckDlgButton, EnableThemeDialogTexture, InitCommonControlsEx, IsDlgButtonChecked,
    EM_LIMITTEXT, EM_SCROLLCARET, EM_SETSEL, ICC_TAB_CLASSES, INITCOMMONCONTROLSEX, NMHDR,
    TCIF_TEXT, TCITEMW, TCM_GETCURSEL, TCM_INSERTITEMW, TCM_SETCURSEL, TCN_SELCHANGE,
};
use windows_sys::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const PRIVACY_NOTICE: &str = "Astra has no usage analytics or crash upload service.\n\n\
    Microsoft WebView2 sends required diagnostic data. To manage optional diagnostic data, \
    search Windows Settings for Diagnostics & feedback. Astra asks WebView2 to disable its \
    default crash uploads. Local crash dumps may contain private data.\n\n\
    Microsoft Defender SmartScreen helps protect you from unsafe sites and downloads. \
    It sends information about the sites and downloads it checks to Microsoft.\n\n\
    https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/data-privacy\n\
    https://privacy.microsoft.com/privacystatement";

const BASE_WIDTH: u16 = 370;
const BASE_HEIGHT: u16 = 260;
const RESIZE_AFTER_DPI: u32 = WM_APP + 1;

const TABS: u16 = 100;
const THEME: u16 = 110;
const ACCENT: u16 = 111;
const MICA: u16 = 112;
const VERTICAL: u16 = 113;
const COLLAPSED: u16 = 114;
const COMPACT: u16 = 115;
const AUTO_FLOAT_VIDEO: u16 = 116;
const DEFAULT_ZOOM: u16 = 117;
const PAGE_THEME: u16 = 118;
const RESTORE: u16 = 120;
const HOME: u16 = 121;
const SEARCH: u16 = 122;
const HTTPS_ONLY: u16 = 607;
const MODE: u16 = 130;
const SLEEP: u16 = 131;
const MEMORY: u16 = 132;
const EXCLUSIONS: u16 = 133;
const TAB_PREVIEWS: u16 = 134;
const RELEASE_SLEEPERS: u16 = 135;
const TRACKING: u16 = 140;
const POPUPS: u16 = 141;
const POPUP_EXCEPTIONS: u16 = 615;
const EXTENSIONS: u16 = 142;
const MANAGE_EXTENSIONS: u16 = 143;
const CLEAR_DATA: u16 = 144;
const PRIVACY_DETAILS: u16 = 145;
const COMMANDS: u16 = 150;
const REBIND: u16 = 151;
const DEFAULT_BINDING: u16 = 152;
const BLOCKED_HOSTS: u16 = 160;
const IMPORT_FILTER_LIST: u16 = 161;
const BLOCK_KNOWN_TRACKERS: u16 = 162;
const TRACKER_EXCEPTIONS: u16 = 163;
const TRACKER_DETAILS: u16 = 164;

const BUTTON: u16 = 0x80;
const EDIT: u16 = 0x81;
const STATIC: u16 = 0x82;
const LIST: u16 = 0x83;
const COMBO: u16 = 0x85;
const GROUP: u32 = WS_TABSTOP | WS_GROUP;
const CHECK: u32 = WS_TABSTOP | BS_AUTOCHECKBOX as u32;
const DROPDOWN: u32 = GROUP | WS_VSCROLL | CBS_DROPDOWNLIST as u32;
const ENTRY: u32 = GROUP | WS_BORDER | ES_AUTOHSCROLL as u32;
const MAX_INPUT: usize = 8192;
const MAX_BLOCKED_HOSTS: usize = 8192;
const MAX_TRACKER_EXCEPTIONS: usize = 256;
// Allow the full list of IDNA inputs, plus space to report an extra entry.
const MAX_FILTER_INPUT: usize = (MAX_BLOCKED_HOSTS + 1) * 1024;
const MAX_TRACKER_INPUT: usize = (MAX_TRACKER_EXCEPTIONS + 1) * 1024;
const ETDT_ENABLETAB: u32 = 0x06;

// Labels and persisted values share an ordering for native combo-box selection.
const THEMES: &[(&str, &str)] = &[
    ("Follow system", "system"),
    ("Light", "light"),
    ("Dark", "dark"),
];
const SEARCH_ENGINES: &[(&str, &str)] = &[
    ("Google", "Google"),
    ("Bing", "Bing"),
    ("DuckDuckGo", "DuckDuckGo"),
    ("Brave Search", "Brave"),
    ("Ecosia", "Ecosia"),
];
const MODES: &[(&str, &str)] = &[
    ("Performance", "Performance"),
    ("Balanced", "Balanced"),
    ("Maximum Memory Savings", "Maximum Memory Savings"),
];
const TRACKING_LEVELS: &[(&str, &str)] = &[
    ("Basic", "Basic"),
    ("Balanced", "Balanced"),
    ("Strict", "Strict"),
    ("Off", "Off"),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Appearance,
    Startup,
    Performance,
    Privacy,
    Shortcuts,
    Filters,
}

impl Page {
    const TABS: [(Self, &'static str); 6] = [
        (Self::Appearance, "Appearance"),
        (Self::Startup, "Startup and search"),
        (Self::Performance, "Performance"),
        (Self::Privacy, "Privacy"),
        (Self::Shortcuts, "Shortcuts"),
        (Self::Filters, "Filters"),
    ];
}

#[derive(Clone, Copy)]
enum Resize {
    Fixed,
    Wider,
    Larger,
    Bottom,
    BottomRight,
}

struct Placement {
    page: Option<Page>,
    id: u16,
    bounds: [u16; 4],
    resize: Resize,
}

impl Placement {
    fn on_resize(&mut self, resize: Resize) {
        self.resize = resize;
    }
}

/// Standard in-memory Win32 dialog. Words document the resource encoding and
/// the finished buffer is repacked to preserve DWORD alignment for User32.
struct Template {
    words: Vec<u16>,
    count: u16,
    page: Option<Page>,
    controls: Vec<Placement>,
}

impl Template {
    fn new() -> Self {
        let mut template = Self {
            words: Vec::new(),
            count: 0,
            page: None,
            controls: Vec::new(),
        };
        template.dword(
            WS_POPUP
                | WS_CAPTION
                | WS_SYSMENU
                | WS_THICKFRAME
                | DS_MODALFRAME as u32
                | DS_CENTER as u32
                | DS_SETFONT as u32,
        );
        template.dword(0);
        template
            .words
            .extend([0, 0, 0, BASE_WIDTH, BASE_HEIGHT, 0, 0]);
        template.string("Astra Browser Settings");
        template.words.push(9);
        template.string("Segoe UI");
        template
    }

    fn dword(&mut self, word: u32) {
        self.words.extend([word as u16, (word >> 16) as u16]);
    }

    fn string(&mut self, title: &str) {
        self.words.extend(title.encode_utf16());
        self.words.push(0);
    }

    fn control(
        &mut self,
        id: u16,
        class: u16,
        title: &str,
        bounds: [u16; 4],
        style: u32,
    ) -> &mut Placement {
        self.count += 1;
        if !self.words.len().is_multiple_of(2) {
            self.words.push(0);
        }
        let visible = if self.page.is_none() { WS_VISIBLE } else { 0 };
        self.dword(WS_CHILD | visible | style);
        self.dword(0);
        self.words.extend(bounds);
        self.words.push(id);
        if id == TABS {
            self.string("SysTabControl32");
        } else {
            self.words.extend([0xffff, class]);
        }
        self.string(title);
        self.words.push(0);
        self.controls.push(Placement {
            page: self.page,
            id,
            bounds,
            resize: Resize::Fixed,
        });
        self.controls.last_mut().unwrap()
    }

    fn label(&mut self, title: &str, bounds: [u16; 4]) -> &mut Placement {
        self.control(200 + self.count, STATIC, title, bounds, 0)
    }

    fn button(&mut self, id: u16, title: &str, bounds: [u16; 4]) -> &mut Placement {
        self.control(id, BUTTON, title, bounds, WS_TABSTOP)
    }

    fn checkbox(&mut self, id: u16, title: &str, y: u16) -> &mut Placement {
        self.control(id, BUTTON, title, [23, y, 320, 12], CHECK)
    }

    fn template(&mut self) -> Vec<u32> {
        self.words[4] = self.count;
        self.words
            .chunks(2)
            .map(|words| u32::from(words[0]) | (u32::from(*words.get(1).unwrap_or(&0)) << 16))
            .collect()
    }
}

fn layout() -> Template {
    let mut form = Template::new();
    form.control(TABS, 0, "", [8, 8, 354, 222], GROUP)
        .on_resize(Resize::Larger);

    form.page = Some(Page::Appearance);
    form.label("Browser &theme", [23, 40, 107, 11]);
    form.control(THEME, COMBO, "", [130, 38, 160, 80], DROPDOWN);
    form.label("Accent color", [23, 61, 107, 11]);
    form.button(ACCENT, "", [130, 57, 75, 17]);
    form.checkbox(MICA, "Use Mica when available", 83);
    form.checkbox(VERTICAL, "Show tabs vertically", 101);
    form.checkbox(
        COLLAPSED,
        "Start with the vertical tab sidebar collapsed",
        119,
    );
    form.checkbox(COMPACT, "Use compact controls", 137);
    form.checkbox(
        AUTO_FLOAT_VIDEO,
        "Float playing videos when switching tabs",
        155,
    );

    form.page = Some(Page::Startup);
    form.checkbox(RESTORE, "Restore previous windows and tabs on startup", 39);
    form.label("&Home page", [23, 62, 316, 10]);
    form.control(HOME, EDIT, "", [23, 75, 324, 15], ENTRY)
        .on_resize(Resize::Wider);
    form.label(
        "Leave the address blank to use the browser start page.",
        [23, 94, 324, 18],
    );
    form.label("&Search engine", [23, 125, 107, 11]);
    form.control(SEARCH, COMBO, "", [130, 123, 160, 95], DROPDOWN);

    form.page = Some(Page::Performance);
    form.label("Memory &mode", [23, 40, 135, 11]);
    form.control(MODE, COMBO, "", [162, 38, 185, 80], DROPDOWN);
    form.label("&Sleep delay in minutes", [23, 63, 135, 11]);
    form.control(SLEEP, EDIT, "", [162, 60, 55, 15], ENTRY | ES_NUMBER as u32);
    form.label("0 turns off automatic sleep.", [222, 63, 125, 11]);
    form.label("Memory &target in MB", [23, 83, 135, 11]);
    form.control(
        MEMORY,
        EDIT,
        "",
        [162, 80, 55, 15],
        ENTRY | ES_NUMBER as u32,
    );
    form.label("0 uses system pressure only.", [222, 83, 125, 11]);
    form.label("Sites that stay a&wake", [23, 103, 324, 11]);
    form.control(
        EXCLUSIONS,
        EDIT,
        "",
        [23, 116, 324, 50],
        GROUP | WS_BORDER | WS_VSCROLL | (ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32,
    )
    .on_resize(Resize::Larger);
    form.label(
        "Enter one hostname or web address per line. Subdomains are included.",
        [23, 170, 324, 21],
    )
    .on_resize(Resize::Bottom);

    form.page = Some(Page::Privacy);
    form.label("&Tracking prevention", [23, 40, 115, 11]);
    form.control(TRACKING, COMBO, "", [140, 38, 135, 80], DROPDOWN);
    form.control(
        POPUPS,
        BUTTON,
        "&Block unsolicited pop-up windows",
        [23, 59, 181, 12],
        CHECK,
    );
    form.button(POPUP_EXCEPTIONS, "Pop-up e&xceptions…", [212, 56, 135, 17]);
    form.button(
        CLEAR_DATA,
        "Save and clear browsing data…",
        [23, 78, 132, 18],
    );
    form.button(PRIVACY_DETAILS, "Privacy details…", [164, 78, 132, 18]);
    form.checkbox(
        EXTENSIONS,
        "Enable browser extensions (restart required)",
        103,
    );
    form.button(
        MANAGE_EXTENSIONS,
        "Save and manage extensions…",
        [23, 119, 132, 18],
    );
    form.label(
        "Install extensions from unpacked folders you trust.",
        [164, 117, 183, 24],
    );

    form.page = Some(Page::Shortcuts);
    form.label(
        "Browser commands and their primary shortcuts",
        [23, 38, 324, 10],
    );
    form.control(
        COMMANDS,
        LIST,
        "",
        [23, 51, 324, 115],
        GROUP | WS_BORDER | WS_VSCROLL | (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT) as u32,
    )
    .on_resize(Resize::Larger);
    form.button(REBIND, "Change shortcut…", [23, 172, 88, 18])
        .on_resize(Resize::Bottom);
    form.button(DEFAULT_BINDING, "Restore default", [119, 172, 79, 18])
        .on_resize(Resize::Bottom);

    form.page = Some(Page::Filters);
    form.label("&Blocked hosts", [23, 38, 324, 11]);
    form.control(
        BLOCKED_HOSTS,
        EDIT,
        "",
        [23, 51, 324, 88],
        GROUP | WS_BORDER | WS_VSCROLL | (ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32,
    )
    .on_resize(Resize::Larger);
    form.label(
        "Enter up to 8,192 hostnames or IP addresses, one per line. Use hosts such as example.com or [::1]. Omit schemes, ports, paths and wildcards.",
        [23, 144, 324, 24],
    )
    .on_resize(Resize::Bottom);
    form.label(
        "Domains include subdomains. IP addresses match exactly. Filters block page resources such as scripts and images. Navigation still works. Clear the list to turn off custom rules.",
        [23, 171, 324, 29],
    )
    .on_resize(Resize::Bottom);

    // Append the controls so the existing generated label IDs stay stable.
    form.page = Some(Page::Startup);
    form.checkbox(HTTPS_ONLY, "Require HTTPS for &web pages", 151);
    form.label(
        "Upgrade addresses you enter to HTTPS. Block insecure page links and redirects. Localhost and loopback IPs can still use HTTP.",
        [23, 167, 324, 25],
    );

    form.page = Some(Page::Appearance);
    form.label("Default page &zoom", [23, 177, 107, 11]);
    form.control(DEFAULT_ZOOM, EDIT, "", [130, 174, 74, 15], ENTRY);
    form.label("25% to 500%", [210, 177, 135, 11]);

    form.page = Some(Page::Performance);
    form.checkbox(TAB_PREVIEWS, "Show tab previews", 193)
        .on_resize(Resize::Bottom);
    form.checkbox(
        RELEASE_SLEEPERS,
        "Release sleeping tabs under sustained memory pressure",
        210,
    )
    .on_resize(Resize::Bottom);

    form.page = Some(Page::Appearance);
    form.label("&Website appearance", [23, 196, 107, 11]);
    form.control(PAGE_THEME, COMBO, "", [130, 194, 160, 80], DROPDOWN);
    form.label(
        "Applies to this profile. Websites can choose how to respond.",
        [23, 213, 324, 11],
    );

    form.page = Some(Page::Filters);
    form.button(
        IMPORT_FILTER_LIST,
        "Import &filter list…",
        [23, 203, 103, 18],
    )
    .on_resize(Resize::Bottom);
    form.label("Simple ABP and uBlock domain rules", [134, 207, 213, 13])
        .on_resize(Resize::Bottom);

    form.page = Some(Page::Privacy);
    form.control(
        BLOCK_KNOWN_TRACKERS,
        BUTTON,
        "Block &known tracker hosts",
        [23, 148, 170, 12],
        CHECK,
    );
    form.button(TRACKER_DETAILS, "View tracker &hosts…", [204, 145, 102, 17]);
    form.label(
        "Tracker &exceptions for the built-in list (see View tracker hosts)",
        [23, 168, 324, 11],
    );
    form.control(
        TRACKER_EXCEPTIONS,
        EDIT,
        "",
        [23, 181, 324, 42],
        GROUP | WS_BORDER | WS_VSCROLL | (ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32,
    )
    .on_resize(Resize::Larger);

    form.page = None;
    form.control(
        IDOK as u16,
        BUTTON,
        "Save",
        [246, 237, 53, 16],
        GROUP | BS_DEFPUSHBUTTON as u32,
    )
    .on_resize(Resize::BottomRight);
    form.button(IDCANCEL as u16, "Cancel", [307, 237, 55, 16])
        .on_resize(Resize::BottomRight);
    form
}

struct Editor {
    settings: Settings,
    controls: Rc<[Placement]>,
    initial_extensions: bool,
    custom_colors: [u32; 16],
    follow_up: Option<Action>,
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

unsafe fn send(hwnd: HWND, id: u16, message: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
    SendDlgItemMessageW(hwnd, i32::from(id), message, wparam, lparam)
}

unsafe fn set_text(hwnd: HWND, id: u16, value: &str) -> bool {
    SetDlgItemTextW(hwnd, i32::from(id), wide(value).as_ptr()) != 0
}

unsafe fn read_text(hwnd: HWND, id: u16) -> String {
    let control = GetDlgItem(hwnd, i32::from(id));
    let capacity = GetWindowTextLengthW(control).saturating_add(1);
    let mut text = vec![0; capacity as usize];
    let len = GetWindowTextW(control, text.as_mut_ptr(), capacity);
    String::from_utf16_lossy(&text[..len as usize])
}

unsafe fn init_combo(hwnd: HWND, id: u16, options: &[(&str, &str)], value: &str, fallback: usize) {
    for (label, _) in options {
        send(hwnd, id, CB_ADDSTRING, 0, wide(label).as_ptr() as LPARAM);
    }
    let current = options
        .iter()
        .position(|(_, key)| key.eq_ignore_ascii_case(value))
        .unwrap_or(fallback);
    send(hwnd, id, CB_SETCURSEL, current, 0);
}

unsafe fn combo_value(hwnd: HWND, id: u16, options: &[(&str, &str)], fallback: usize) -> String {
    let index = send(hwnd, id, CB_GETCURSEL, 0, 0);
    options
        .get(index as usize)
        .unwrap_or(&options[fallback])
        .1
        .to_owned()
}

unsafe fn checked(hwnd: HWND, id: u16) -> bool {
    IsDlgButtonChecked(hwnd, i32::from(id)) != 0
}

unsafe fn focus_control(hwnd: HWND, id: u16) {
    SendMessageW(
        hwnd,
        WM_NEXTDLGCTL,
        GetDlgItem(hwnd, i32::from(id)) as WPARAM,
        1,
    );
}

unsafe fn show_page(hwnd: HWND, controls: &[Placement], page: Page, focus: Option<u16>) {
    for control in controls {
        if let Some(section) = control.page {
            ShowWindow(
                GetDlgItem(hwnd, i32::from(control.id)),
                if section == page { SW_SHOWNA } else { SW_HIDE },
            );
        }
    }
    if let Some(id) = focus {
        let index = Page::TABS
            .iter()
            .position(|(section, _)| *section == page)
            .unwrap_or(0);
        send(hwnd, TABS, TCM_SETCURSEL, index, 0);
        focus_control(hwnd, id);
    }
}

unsafe fn base_client_rect(hwnd: HWND) -> Option<RECT> {
    let mut rect = RECT {
        right: i32::from(BASE_WIDTH),
        bottom: i32::from(BASE_HEIGHT),
        ..Default::default()
    };
    (MapDialogRect(hwnd, &mut rect) != 0).then_some(rect)
}

unsafe fn set_minimum_size(hwnd: HWND, info: &mut MINMAXINFO) -> bool {
    let Some(mut rect) = base_client_rect(hwnd) else {
        return false;
    };
    let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
    let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
    if AdjustWindowRectExForDpi(&mut rect, style, 0, ex_style, GetDpiForWindow(hwnd)) == 0 {
        return false;
    }
    info.ptMinTrackSize.x = info.ptMinTrackSize.x.max(rect.right - rect.left);
    info.ptMinTrackSize.y = info.ptMinTrackSize.y.max(rect.bottom - rect.top);
    true
}

unsafe fn resize_controls(hwnd: HWND, controls: &[Placement]) {
    let Some(base) = base_client_rect(hwnd) else {
        return;
    };
    let mut client = RECT::default();
    if GetClientRect(hwnd, &mut client) == 0 {
        return;
    }
    let extra_width = (client.right - base.right).max(0);
    let extra_height = (client.bottom - base.bottom).max(0);
    let mut batch = BeginDeferWindowPos(controls.len() as i32);
    for control in controls {
        if batch.is_null() {
            return;
        }
        let (move_x, move_y, grow_width, grow_height) = match control.resize {
            Resize::Fixed => continue,
            Resize::Wider => (0, 0, extra_width, 0),
            Resize::Larger => (0, 0, extra_width, extra_height),
            Resize::Bottom => (0, extra_height, 0, 0),
            Resize::BottomRight => (extra_width, extra_height, 0, 0),
        };
        let [x, y, width, height] = control.bounds.map(i32::from);
        // Map position and size independently, like the dialog template does.
        let mut rect = RECT {
            left: x,
            top: y,
            right: width,
            bottom: height,
        };
        if MapDialogRect(hwnd, &mut rect) == 0 {
            continue;
        }
        let child = GetDlgItem(hwnd, i32::from(control.id));
        if !child.is_null() {
            batch = DeferWindowPos(
                batch,
                child,
                null_mut(),
                rect.left + move_x,
                rect.top + move_y,
                rect.right + grow_width,
                rect.bottom + grow_height,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
        }
    }
    if !batch.is_null() {
        EndDeferWindowPos(batch);
    }
}

fn popup_origin(input: &str) -> Option<String> {
    let input = input.trim();
    let (_, address) = input.split_once("://")?;
    let authority = address.strip_suffix('/').unwrap_or(address);
    if authority.contains(['/', '\\', '?', '#', '*']) {
        return None;
    }
    let origin = navigation::origin(input);
    (!origin.is_empty() && !origin.contains('*') && origin.len() <= 320).then_some(origin)
}

fn edit_popup_exceptions(hwnd: HWND, state: &RefCell<Editor>) {
    const TITLE: &str = "Pop-up exceptions";
    // Work on the dialog's draft only. No RefCell borrow spans a modal call.
    let mut sites = state.borrow().settings.popup_exceptions.clone();
    loop {
        let mut rows = vec![
            "Done · Save settings to apply changes".into(),
            "Add a site…".into(),
        ];
        rows.extend(sites.iter().map(|site| format!("Remove · {site}")));
        match dialog::pick(hwnd, TITLE, &rows) {
            Some(0) => {
                state.borrow_mut().settings.popup_exceptions = sites;
                return;
            }
            Some(1) => {
                if sites.len() >= 128 {
                    dialog::info(
                        hwnd,
                        TITLE,
                        "Remove an exception before adding another site.",
                    );
                    continue;
                }
                let Some(input) = dialog::ask(
                    hwnd,
                    TITLE,
                    "Enter the site opening pop-ups, such as https://example.com. Include a nonstandard port if needed. Omit paths and wildcards.",
                    "https://",
                ) else {
                    continue;
                };
                let Some(site) = popup_origin(&input) else {
                    dialog::info(hwnd, TITLE, "Enter an exact HTTP or HTTPS site without credentials, paths, queries or fragments.");
                    continue;
                };
                if sites.contains(&site) {
                    dialog::info(hwnd, TITLE, "This site is already listed.");
                    continue;
                }
                let prompt = format!(
                    "Allow {site} to open new tabs without a click?\n\nOnly this exact site qualifies. Subdomains and embedded frames remain subject to the blocker."
                );
                if dialog::confirm(hwnd, TITLE, &prompt) {
                    sites.insert(site);
                }
            }
            Some(index) => {
                if let Some(site) = sites.iter().nth(index - 2).cloned() {
                    if dialog::confirm(hwnd, TITLE, &format!("Remove the exception for {site}?")) {
                        sites.remove(&site);
                    }
                }
            }
            None => return,
        }
    }
}

fn accent_caption(color: u32) -> String {
    format!("#{:06X}…", color & 0x00ff_ffff)
}

pub(crate) fn zoom_percent(factor: f64) -> String {
    format!("{:.12}", factor * 100.0)
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned()
}

fn swap_red_blue(color: u32) -> u32 {
    ((color & 0xff) << 16) | (color & 0xff00) | ((color >> 16) & 0xff)
}

unsafe fn choose_accent(hwnd: HWND, state: &RefCell<Editor>) {
    let (accent, mut custom_colors) = {
        let state = state.borrow();
        (state.settings.accent, state.custom_colors)
    };
    let mut picker = CHOOSECOLORW {
        lStructSize: size_of::<CHOOSECOLORW>() as u32,
        hwndOwner: hwnd,
        hInstance: null_mut(),
        rgbResult: swap_red_blue(accent),
        lpCustColors: custom_colors.as_mut_ptr(),
        Flags: CC_RGBINIT | CC_FULLOPEN,
        lCustData: 0,
        lpfnHook: None,
        lpTemplateName: null(),
    };
    if ChooseColorW(&mut picker) != 0 {
        let color = swap_red_blue(picker.rgbResult);
        {
            let mut state = state.borrow_mut();
            state.settings.accent = color;
            state.custom_colors = custom_colors;
        }
        set_text(hwnd, ACCENT, &accent_caption(color));
    }
}

fn web_address(text: &str) -> Option<Url> {
    let input = text.trim();
    let address = if input.contains("://") {
        input.to_owned()
    } else if input.starts_with("//") {
        format!("https:{input}")
    } else {
        format!("https://{input}")
    };
    navigation::web_url(&address)
}

fn exclusions(text: &str) -> Result<Vec<String>, String> {
    let mut seen = BTreeSet::new();
    let mut domains = Vec::new();
    for (line_index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let line = line.strip_prefix("*.").unwrap_or(line);
        let url = web_address(line);
        let domain = url
            .as_ref()
            .and_then(Url::host_str)
            .unwrap_or_default()
            .trim_end_matches('.');
        if domain.is_empty() || domain.contains('*') {
            return Err(format!(
                "Enter a valid hostname or web address on line {}.",
                line_index + 1
            ));
        }
        if seen.insert(domain.to_owned()) {
            domains.push(domain.to_owned());
        }
    }
    Ok(domains)
}

pub(crate) fn canonical_filter_host(host: &str) -> Option<String> {
    if host.contains(['/', '\\', '@', '%', '*', '#', '?'])
        || host.contains(char::is_whitespace)
        || host.contains(char::is_control)
    {
        return None;
    }

    let canonical = match Host::parse(host).ok()? {
        Host::Domain(domain) => {
            let domain = domain.strip_suffix('.').unwrap_or(&domain);
            let valid_labels = domain.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            });
            if domain.len() > 253 || !valid_labels {
                return None;
            }
            domain.to_owned()
        }
        address => address.to_string(),
    };
    let reserialized = Host::parse(&canonical).ok()?.to_string();
    (reserialized == canonical).then_some(canonical)
}

fn filter_hosts(text: &str) -> Result<Vec<String>, String> {
    let mut seen = BTreeSet::new();
    let mut hosts = Vec::new();
    for (line_index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let host = canonical_filter_host(line).ok_or_else(|| {
            format!(
                "Enter only a hostname or IP address on line {}. Examples include example.com, 192.0.2.10, and [::1].",
                line_index + 1
            )
        })?;
        if seen.insert(host.clone()) {
            if hosts.len() == MAX_BLOCKED_HOSTS {
                return Err(format!("Enter up to {MAX_BLOCKED_HOSTS} distinct hosts."));
            }
            hosts.push(host);
        }
    }
    Ok(hosts)
}

fn read_tracker_exceptions(text: &str, settings: &mut Settings) -> Result<(), String> {
    let mut global = Vec::new();
    let mut seen_global = BTreeSet::new();
    let mut by_site = BTreeMap::<String, BTreeSet<String>>::new();
    let mut count = 0;
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let invalid = || {
            format!(
            "On line {}, enter a tracker hostname or an exact website origin followed by a tracker hostname. Examples include google-analytics.com and https://example.com google-analytics.com.",
            index + 1,
        )
        };
        let inserted = if let Some((site, host)) = line.split_once(char::is_whitespace) {
            let origin = navigation::web_url(site)
                .filter(|url| {
                    url.path() == "/" && url.query().is_none() && url.fragment().is_none()
                })
                .ok_or_else(invalid)?
                .origin()
                .ascii_serialization();
            let host = canonical_filter_host(host.trim()).ok_or_else(invalid)?;
            by_site.entry(origin).or_default().insert(host)
        } else {
            let host = canonical_filter_host(line).ok_or_else(invalid)?;
            let inserted = seen_global.insert(host.clone());
            if inserted {
                global.push(host);
            }
            inserted
        };
        if inserted {
            count += 1;
            if count > MAX_TRACKER_EXCEPTIONS {
                return Err(format!(
                    "Enter up to {MAX_TRACKER_EXCEPTIONS} tracker exceptions."
                ));
            }
        }
    }
    settings.tracker_exceptions = global;
    settings.tracker_site_exceptions = by_site;
    Ok(())
}

fn tracker_exceptions_text(settings: &Settings) -> String {
    let mut lines = settings.tracker_exceptions.clone();
    for (origin, hosts) in &settings.tracker_site_exceptions {
        lines.extend(hosts.iter().map(|host| format!("{origin} {host}")));
    }
    lines.join("\r\n")
}

unsafe fn import_filter_list(hwnd: HWND) {
    let existing = match filter_hosts(&read_text(hwnd, BLOCKED_HOSTS)) {
        Ok(hosts) => hosts,
        Err(message) => {
            dialog::info(hwnd, "Check blocked hosts", &message);
            focus_control(hwnd, BLOCKED_HOSTS);
            return;
        }
    };
    if let Some(hosts) = crate::filter_import::choose(hwnd, existing, MAX_BLOCKED_HOSTS) {
        let text = hosts.join("\r\n");
        if !set_text(hwnd, BLOCKED_HOSTS, &text) {
            dialog::info(
                hwnd,
                "Import filter list",
                "Astra could not update the blocked hosts field.",
            );
            return;
        }
        focus_control(hwnd, BLOCKED_HOSTS);
        let end = text.encode_utf16().count();
        send(hwnd, BLOCKED_HOSTS, EM_SETSEL, end, end as LPARAM);
        send(hwnd, BLOCKED_HOSTS, EM_SCROLLCARET, 0, 0);
    }
}

unsafe fn refresh_shortcuts(hwnd: HWND, settings: &Settings, selected: usize) {
    send(hwnd, COMMANDS, LB_RESETCONTENT, 0, 0);
    for (id, label) in shortcuts::choices() {
        let binding = shortcuts::effective(id, settings).unwrap_or_default();
        let address_note = if shortcuts::uses_alt_numpad_input(&binding) {
            "  ·  Alt+numpad reserved in address bar"
        } else {
            ""
        };
        let row = wide(&format!("{label}  ·  {binding}{address_note}"));
        send(hwnd, COMMANDS, LB_ADDSTRING, 0, row.as_ptr() as LPARAM);
    }
    send(hwnd, COMMANDS, LB_SETCURSEL, selected, 0);
}

unsafe fn update_shortcut(hwnd: HWND, state: &RefCell<Editor>, reset: bool) {
    let index = send(hwnd, COMMANDS, LB_GETCURSEL, 0, 0) as usize;
    let Some((id, label)) = shortcuts::choices().nth(index) else {
        return;
    };
    let mut settings = state.borrow().settings.clone();
    let mut initial = shortcuts::effective(id, &settings)
        .filter(|binding| shortcuts::validate(id, binding))
        .unwrap_or_default();
    if !reset {
        loop {
            let prompt = format!("{label}\n\nEnter a shortcut such as Ctrl+Shift+Y. Enter Disabled to remove its binding.");
            let Some(input) = dialog::ask(hwnd, "Change shortcut", &prompt, &initial) else {
                return;
            };
            let input = input.trim();
            if !shortcuts::validate(id, input) {
                dialog::info(
                    hwnd,
                    "Invalid shortcut",
                    "Use Ctrl, Shift or Alt with a supported key, or enter Disabled.",
                );
            } else if let Some(action) = shortcuts::conflict(id, input, &settings) {
                dialog::info(hwnd, "Shortcut already assigned", &format!("This shortcut is assigned to {action}. Change that binding first or choose another shortcut."));
            } else {
                settings
                    .shortcuts
                    .retain(|key, _| !key.trim().eq_ignore_ascii_case(id));
                let binding = if input.is_empty() { "Disabled" } else { input };
                settings.shortcuts.insert(id.to_owned(), binding.to_owned());
                break;
            }
            initial = input.to_owned();
        }
    } else {
        if let Some((binding, action)) = shortcuts::default_conflict(id, &settings) {
            dialog::info(
                hwnd,
                "Default shortcut already assigned",
                &format!("{binding} is assigned to {action}. Change that binding before restoring the default shortcuts for {label}."),
            );
            return;
        }
        settings
            .shortcuts
            .retain(|key, _| !key.trim().eq_ignore_ascii_case(id));
    }
    state.borrow_mut().settings.shortcuts = settings.shortcuts.clone();
    refresh_shortcuts(hwnd, &settings, index);
}

unsafe fn update_availability(hwnd: HWND, initial_extensions: bool) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
    EnableWindow(
        GetDlgItem(hwnd, i32::from(COLLAPSED)),
        checked(hwnd, VERTICAL) as i32,
    );
    EnableWindow(
        GetDlgItem(hwnd, i32::from(MANAGE_EXTENSIONS)),
        (initial_extensions && checked(hwnd, EXTENSIONS)) as i32,
    );
}

unsafe fn populate(hwnd: HWND, state: &RefCell<Editor>) {
    let (settings, controls) = {
        let state = state.borrow();
        (state.settings.clone(), state.controls.clone())
    };
    for (index, (_, label)) in Page::TABS.iter().enumerate() {
        let mut name = wide(label);
        let item = TCITEMW {
            mask: TCIF_TEXT,
            pszText: name.as_mut_ptr(),
            ..Default::default()
        };
        send(
            hwnd,
            TABS,
            TCM_INSERTITEMW,
            index,
            &item as *const TCITEMW as LPARAM,
        );
    }
    init_combo(hwnd, THEME, THEMES, &settings.theme, 0);
    for (index, (label, theme)) in page_theme::OPTIONS.iter().enumerate() {
        send(
            hwnd,
            PAGE_THEME,
            CB_ADDSTRING,
            0,
            wide(label).as_ptr() as LPARAM,
        );
        if *theme == settings.page_theme {
            send(hwnd, PAGE_THEME, CB_SETCURSEL, index, 0);
        }
    }
    init_combo(hwnd, SEARCH, SEARCH_ENGINES, &settings.search, 0);
    let mode = if settings.mode.eq_ignore_ascii_case("Maximum") {
        "Maximum Memory Savings"
    } else {
        &settings.mode
    };
    init_combo(hwnd, MODE, MODES, mode, 1);
    init_combo(hwnd, TRACKING, TRACKING_LEVELS, &settings.tracking, 1);
    for (id, value) in [
        (MICA, settings.mica),
        (VERTICAL, settings.vertical),
        (COLLAPSED, settings.collapsed),
        (COMPACT, settings.compact),
        (AUTO_FLOAT_VIDEO, settings.auto_float_video),
        (RESTORE, settings.restore),
        (HTTPS_ONLY, settings.https_only),
        (TAB_PREVIEWS, settings.tab_previews),
        (RELEASE_SLEEPERS, settings.release_sleepers),
        (POPUPS, settings.block_popups),
        (EXTENSIONS, settings.extensions),
        (BLOCK_KNOWN_TRACKERS, settings.block_known_trackers),
    ] {
        CheckDlgButton(hwnd, i32::from(id), u32::from(value));
    }
    for (id, value, limit) in [
        (DEFAULT_ZOOM, zoom_percent(settings.default_zoom), 32),
        (HOME, settings.home.clone(), MAX_INPUT),
        (SLEEP, settings.sleep_minutes.to_string(), 10),
        (MEMORY, settings.memory_mb.to_string(), 10),
        (EXCLUSIONS, settings.exclusions.join("\r\n"), MAX_INPUT),
        (
            BLOCKED_HOSTS,
            settings.blocked_hosts.join("\r\n"),
            MAX_FILTER_INPUT,
        ),
        (
            TRACKER_EXCEPTIONS,
            tracker_exceptions_text(&settings),
            MAX_TRACKER_INPUT,
        ),
    ] {
        send(hwnd, id, EM_LIMITTEXT, limit, 0);
        set_text(hwnd, id, &value);
    }
    set_text(hwnd, ACCENT, &accent_caption(settings.accent));
    refresh_shortcuts(hwnd, &settings, 0);
    update_availability(hwnd, settings.extensions);
    show_page(hwnd, &controls, Page::Appearance, None);
}

type InputError = (Page, u16, String);

unsafe fn read_settings(hwnd: HWND, mut settings: Settings) -> Result<Settings, InputError> {
    let zoom = read_text(hwnd, DEFAULT_ZOOM);
    let zoom = zoom.trim();
    let zoom = zoom.strip_suffix('%').unwrap_or(zoom).trim_end();
    // Keep the exact stored factor when the displayed percentage is unchanged.
    if zoom != zoom_percent(settings.default_zoom) {
        settings.default_zoom = zoom
            .parse::<f64>()
            .ok()
            .map(|percent| percent / 100.0)
            .filter(|factor| (0.25..=5.0).contains(factor))
            .ok_or_else(|| {
                (
                    Page::Appearance,
                    DEFAULT_ZOOM,
                    "Enter a percentage from 25 to 500 for the default page zoom.".into(),
                )
            })?;
    }
    let home = read_text(hwnd, HOME);
    settings.home = if home.trim().is_empty() {
        String::new()
    } else {
        let address = web_address(&home).ok_or_else(|| {
            (
                Page::Startup,
                HOME,
                "Enter a valid HTTP or HTTPS address without credentials.".into(),
            )
        })?;
        navigation::storable_url(address.as_str())
            .map(String::from)
            .ok_or_else(|| {
                (
                    Page::Startup,
                    HOME,
                    "Choose a home page address without sign-in parameters.".into(),
                )
            })?
    };
    for (id, field, label) in [
        (SLEEP, &mut settings.sleep_minutes, "sleep delay"),
        (MEMORY, &mut settings.memory_mb, "memory target"),
    ] {
        *field = read_text(hwnd, id).trim().parse().map_err(|_| {
            (
                Page::Performance,
                id,
                format!("Enter a whole number from 0 to 4,294,967,295 for the {label}."),
            )
        })?;
    }
    settings.exclusions = exclusions(&read_text(hwnd, EXCLUSIONS))
        .map_err(|message| (Page::Performance, EXCLUSIONS, message))?;
    let blocked_hosts = filter_hosts(&read_text(hwnd, BLOCKED_HOSTS))
        .map_err(|message| (Page::Filters, BLOCKED_HOSTS, message))?;
    if blocked_hosts.as_slice() != settings.blocked_hosts.as_ref() {
        settings.blocked_hosts = blocked_hosts.into();
    }
    read_tracker_exceptions(&read_text(hwnd, TRACKER_EXCEPTIONS), &mut settings)
        .map_err(|message| (Page::Privacy, TRACKER_EXCEPTIONS, message))?;
    settings.theme = combo_value(hwnd, THEME, THEMES, 0);
    let page_theme_index = send(hwnd, PAGE_THEME, CB_GETCURSEL, 0, 0);
    settings.page_theme = page_theme::OPTIONS
        .get(page_theme_index as usize)
        .map_or(settings.page_theme, |(_, theme)| *theme);
    settings.search = combo_value(hwnd, SEARCH, SEARCH_ENGINES, 0);
    settings.mode = combo_value(hwnd, MODE, MODES, 1);
    settings.tracking = combo_value(hwnd, TRACKING, TRACKING_LEVELS, 1);
    settings.block_known_trackers = checked(hwnd, BLOCK_KNOWN_TRACKERS);
    settings.mica = checked(hwnd, MICA);
    settings.vertical = checked(hwnd, VERTICAL);
    settings.collapsed = checked(hwnd, COLLAPSED);
    settings.compact = checked(hwnd, COMPACT);
    settings.auto_float_video = checked(hwnd, AUTO_FLOAT_VIDEO);
    settings.restore = checked(hwnd, RESTORE);
    settings.https_only = checked(hwnd, HTTPS_ONLY);
    settings.tab_previews = checked(hwnd, TAB_PREVIEWS);
    settings.release_sleepers = checked(hwnd, RELEASE_SLEEPERS);
    settings.block_popups = checked(hwnd, POPUPS);
    settings.extensions = checked(hwnd, EXTENSIONS);
    Ok(settings)
}

unsafe fn save(hwnd: HWND, state: &RefCell<Editor>, follow_up: Option<Action>) {
    let settings = state.borrow().settings.clone();
    match read_settings(hwnd, settings) {
        Ok(settings) => {
            {
                let mut state = state.borrow_mut();
                state.settings = settings;
                state.follow_up = follow_up;
            }
            EndDialog(hwnd, IDOK as isize);
        }
        Err((page, field, message)) => {
            let controls = state.borrow().controls.clone();
            dialog::info(hwnd, "Check your settings", &message);
            show_page(hwnd, &controls, page, Some(field));
        }
    }
}

unsafe extern "system" fn dialog_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    if msg == WM_INITDIALOG {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, lparam);
        EnableThemeDialogTexture(hwnd, ETDT_ENABLETAB);
        populate(hwnd, &*(lparam as *const RefCell<Editor>));
        return 1;
    }
    let Some(state) = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<Editor>).as_ref()
    else {
        return 0;
    };
    match msg {
        WM_GETMINMAXINFO if lparam != 0 => {
            return set_minimum_size(hwnd, &mut *(lparam as *mut MINMAXINFO)) as isize;
        }
        WM_SIZE if wparam != SIZE_MINIMIZED as WPARAM => {
            let controls = Rc::clone(&state.borrow().controls);
            resize_controls(hwnd, &controls);
        }
        WM_DPICHANGED => {
            // Apply the anchors after the per-monitor-aware dialog manager has scaled its children.
            PostMessageW(hwnd, RESIZE_AFTER_DPI, 0, 0);
        }
        RESIZE_AFTER_DPI => {
            let controls = Rc::clone(&state.borrow().controls);
            resize_controls(hwnd, &controls);
            return 1;
        }
        WM_NOTIFY => {
            let Some(notification) = (lparam as *const NMHDR).as_ref() else {
                return 0;
            };
            if notification.idFrom == usize::from(TABS) && notification.code == TCN_SELCHANGE {
                let selected = send(hwnd, TABS, TCM_GETCURSEL, 0, 0) as usize;
                if let Some(&(page, _)) = Page::TABS.get(selected) {
                    let controls = state.borrow().controls.clone();
                    show_page(hwnd, &controls, page, None);
                }
                return 1;
            }
        }
        WM_COMMAND => {
            let id = wparam as u16;
            let code = (wparam >> 16) as u16;
            match (id, code) {
                (id, _) if i32::from(id) == IDOK => save(hwnd, state, None),
                (id, _) if i32::from(id) == IDCANCEL => {
                    EndDialog(hwnd, IDCANCEL as isize);
                }
                (ACCENT, 0) => choose_accent(hwnd, state),
                (VERTICAL | EXTENSIONS, 0) => {
                    let initial_extensions = state.borrow().initial_extensions;
                    update_availability(hwnd, initial_extensions);
                }
                (CLEAR_DATA, 0) => save(hwnd, state, Some(Action::ClearData)),
                (POPUP_EXCEPTIONS, 0) => edit_popup_exceptions(hwnd, state),
                (PRIVACY_DETAILS, 0) => {
                    dialog::info(hwnd, "Privacy and diagnostics", PRIVACY_NOTICE)
                }
                (MANAGE_EXTENSIONS, 0) => save(hwnd, state, Some(Action::Extensions)),
                (IMPORT_FILTER_LIST, 0) => import_filter_list(hwnd),
                (REBIND, 0) | (COMMANDS, 2) => update_shortcut(hwnd, state, false),
                (DEFAULT_BINDING, 0) => update_shortcut(hwnd, state, true),
                (TRACKER_DETAILS, 0) => dialog::report(
                    hwnd,
                    "Known tracker hosts",
                    &format!(
                        "Enter one exception per line. Enter a tracker hostname such as google-analytics.com to allow it everywhere. For a site-only exception, enter its exact origin followed by the tracker hostname, such as https://example.com google-analytics.com. The scheme and any non-default port must match. Site-only exceptions require the request to identify the page that sent it. They apply only to the built-in list.\r\n\r\nBuilt-in tracker hosts and their subdomains:\r\n{}",
                        engine::filter::KNOWN_TRACKER_HOSTS.join("\r\n"),
                    ),
                ),
                _ => return 0,
            }
            return 1;
        }
        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        }
        _ => {}
    }
    0
}

/// Open the native modal preferences editor. Apply only after the user saves.
pub fn edit(hwnd: HWND, settings: &mut Settings) -> Option<Action> {
    let mut template = layout();
    let words = template.template();
    let state = RefCell::new(Editor {
        settings: settings.clone(),
        controls: template.controls.into(),
        initial_extensions: settings.extensions,
        custom_colors: [0x00ff_ffff; 16],
        follow_up: None,
    });
    let classes = INITCOMMONCONTROLSEX {
        dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
        dwICC: ICC_TAB_CLASSES,
    };
    let result = unsafe {
        InitCommonControlsEx(&classes);
        DialogBoxIndirectParamW(
            GetModuleHandleW(null()),
            words.as_ptr().cast(),
            hwnd,
            Some(dialog_proc),
            &state as *const RefCell<Editor> as LPARAM,
        )
    };
    if result == IDOK as isize {
        let state = state.into_inner();
        *settings = state.settings;
        state.follow_up
    } else {
        if result == -1 {
            dialog::info(
                hwnd,
                "Settings unavailable",
                "Windows could not open the settings dialog.",
            );
        }
        None
    }
}
