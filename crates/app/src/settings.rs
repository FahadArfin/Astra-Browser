mod action_rows;
mod host;
mod layout;
mod navigation;
mod theme_preview;
mod theme_tiles;
mod visual;

pub(crate) use host::Panel;

use crate::page_theme;
use host::State;
use layout::Placement;
use model::{navigation as addresses, shortcuts, BookmarkBarMode, Settings};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::rc::Rc;
use ui::dialog;
use url::{Host, Url};
use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows_sys::Win32::UI::Controls::Dialogs::{
    ChooseColorW, CC_ENABLEHOOK, CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW,
};
use windows_sys::Win32::UI::Controls::{
    CheckDlgButton, IsDlgButtonChecked, EM_LIMITTEXT, EM_SCROLLCARET, EM_SETSEL,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const PRIVACY_NOTICE: &str = "Astra has no usage analytics or crash upload service.\n\n\
    Microsoft WebView2 sends required diagnostic data. To manage optional diagnostic data, \
    search Windows Settings for Diagnostics & feedback. Astra asks WebView2 to disable its \
    default crash uploads. Local crash dumps may contain private data.\n\n\
    Microsoft Defender SmartScreen helps protect you from unsafe sites and downloads. \
    It sends information about the sites and downloads it checks to Microsoft.\n\n\
    https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/data-privacy\n\
    https://privacy.microsoft.com/privacystatement";

const SAVE_CHANGES: u16 = 600;
const RESET_EDITS: u16 = 601;
const SAVE_STATUS: u16 = 602;
const THEME: u16 = 110;
const ACCENT: u16 = 111;
const PREVIEW_BACKGROUND: u16 = 169;
const PROFILE_MANAGE: u16 = 800;
const PROFILE_IMPORT: u16 = 801;
const PASSWORD_MANAGE: u16 = 802;
const DOWNLOAD_MANAGE: u16 = 803;
const DOWNLOAD_FOLDER: u16 = 804;
const ACCESS_ZOOM: u16 = 805;
const ACCESS_SHORTCUTS: u16 = 806;
const ABOUT_UPDATES: u16 = 807;
const ABOUT_HELP: u16 = 808;
const JUMP_ZOOM: u16 = 810;
const JUMP_TABS: u16 = 811;
const JUMP_HOME: u16 = 812;
const JUMP_WALLPAPER: u16 = 813;
const DEFAULT_ACCENT: u16 = 814;
const ADDRESS_AUTOFILL_MANAGE: u16 = 815;
const THEME_PREVIEW: u16 = 832;
const PROFILE_IDENTITY: u16 = 833;
const CATEGORY_COMBO: u16 = 716;
const ACCENTS: [(u16, &str, u32); 14] = [
    (170, "Astra blue", 0x395BD9),
    (180, "Graphite", 0x626C7C),
    (181, "Ocean", 0x1975BC),
    (182, "Glacier", 0x4C91B8),
    (183, "Lagoon", 0x16808A),
    (174, "Jade", 0x0C9379),
    (184, "Evergreen", 0x338145),
    (185, "Olive", 0x82862B),
    (173, "Amber", 0xE58A32),
    (186, "Coral", 0xD55E41),
    (187, "Ruby", 0xC3394B),
    (172, "Rose", 0xD64480),
    (188, "Plum", 0xAF479B),
    (171, "Violet", 0x9055D6),
];
const MICA: u16 = 112;
const VERTICAL: u16 = 113;
const COLLAPSED: u16 = 114;
const COMPACT: u16 = 115;
const AUTO_FLOAT_VIDEO: u16 = 116;
const DEFAULT_ZOOM: u16 = 117;
const PAGE_THEME: u16 = 118;
const BOOKMARK_BAR: u16 = 124;
const RESTORE: u16 = 120;
const HOME: u16 = 121;
const SEARCH: u16 = 122;
const BACKGROUND: u16 = 123;
const PREDICTIONS: u16 = 617;
const HTTPS_ONLY: u16 = 607;
const LIGHTWEIGHT_X: u16 = 619;
const SLICKDEALS_LITE: u16 = 620;
const AUTO_NATIVE: u16 = 136;
const MODE: u16 = 130;
const SLEEP: u16 = 131;
const MEMORY: u16 = 132;
const EXCLUSIONS: u16 = 133;
const GPU_STRIP: u16 = 137;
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

const EDIT_SITES: u16 = 395;
const MAX_INPUT: usize = 8192;
const MAX_BLOCKED_HOSTS: usize = 8192;
const MAX_TRACKER_EXCEPTIONS: usize = 256;
// Allow the full list of IDNA inputs, plus space to report an extra entry.
const MAX_FILTER_INPUT: usize = (MAX_BLOCKED_HOSTS + 1) * 1024;
const MAX_TRACKER_INPUT: usize = (MAX_TRACKER_EXCEPTIONS + 1) * 1024;

// Labels and persisted values share an ordering for native combo-box selection.
pub(crate) const THEMES: &[(&str, &str)] = &[
    ("Follow system", "system"),
    ("Light", "light"),
    ("Dark", "dark"),
];
pub(crate) const BACKGROUNDS: &[(&str, &str)] = &[
    ("Match browser theme", "auto"),
    ("Alpine night", "night"),
    ("Alpine dawn", "dawn"),
    ("Solid color", "plain"),
];
pub(crate) const SEARCH_ENGINES: &[(&str, &str)] = &[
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
const BOOKMARK_BAR_OPTIONS: &[(&str, BookmarkBarMode)] = &[
    ("Always", BookmarkBarMode::Always),
    ("Only on new tabs", BookmarkBarMode::NewTabOnly),
    ("Hidden", BookmarkBarMode::Hidden),
];

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
enum Page {
    Appearance = 700,
    Startup = 701,
    Performance = 702,
    Privacy = 703,
    Shortcuts = 704,
    Filters = 705,
    Profiles = 710,
    Passwords = 711,
    Downloads = 712,
    Accessibility = 713,
    Extensions = 714,
    About = 715,
}

impl Page {
    // Keep control identities independent of reading order, including for UI automation.
    const TABS: [(Self, &'static str); 12] = [
        (Self::Profiles, "Profiles"),
        (Self::Passwords, "Passwords and sign-in"),
        (Self::Privacy, "Privacy and security"),
        (Self::Appearance, "Appearance"),
        (Self::Startup, "Start, home and search"),
        (Self::Downloads, "Downloads"),
        (Self::Accessibility, "Accessibility"),
        (Self::Performance, "System and performance"),
        (Self::Shortcuts, "Keyboard shortcuts"),
        (Self::Filters, "Content filters"),
        (Self::Extensions, "Extensions"),
        (Self::About, "About Astra"),
    ];
    const fn id(self) -> u16 {
        self as u16
    }
    fn title(self) -> &'static str {
        Self::TABS
            .iter()
            .find(|(page, _)| *page == self)
            .map_or("Settings", |(_, name)| name)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum StartAt {
    Downloads,
    Appearance,
    Extensions,
}

struct Editor {
    committed: Settings,
    settings: Settings,
    controls: Rc<[Placement]>,
    fonts: visual::Fonts,
    initial_extensions: bool,
    custom_colors: [u32; 16],
    dirty: BTreeSet<u16>,
    pending: Option<BTreeSet<u16>>,
    repaint: BTreeSet<u16>,
    acknowledged: bool,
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

unsafe fn select_combo(
    hwnd: HWND,
    id: u16,
    options: &[(&str, &str)],
    value: &str,
    fallback: usize,
) {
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

fn popup_origin(input: &str) -> Option<String> {
    let input = input.trim();
    let (_, address) = input.split_once("://")?;
    let authority = address.strip_suffix('/').unwrap_or(address);
    if authority.contains(['/', '\\', '?', '#', '*']) {
        return None;
    }
    let origin = addresses::origin(input);
    (!origin.is_empty() && !origin.contains('*') && origin.len() <= 320).then_some(origin)
}

fn edit_popup_exceptions(hwnd: HWND, state: &State) -> bool {
    const TITLE: &str = "Pop-up exceptions";
    // Work on the dialog's draft only. No RefCell borrow spans a modal call.
    let mut sites = state.editor.borrow().settings.popup_exceptions.clone();
    while state.live(hwnd) {
        let mut rows = vec![
            "Done · Save settings to apply changes".into(),
            "Add a site…".into(),
        ];
        rows.extend(sites.iter().map(|site| format!("Remove · {site}")));
        match dialog::pick(hwnd, TITLE, &rows) {
            Some(0) => {
                if state.live(hwnd) {
                    let mut editor = state.editor.borrow_mut();
                    if editor.settings.popup_exceptions != sites {
                        editor.settings.popup_exceptions = sites;
                        return true;
                    }
                }
                return false;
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
                if !state.live(hwnd) {
                    return false;
                }
                let Some(input) = dialog::ask(
                    hwnd,
                    TITLE,
                    "Enter the site opening pop-ups, such as https://example.com. Include a nonstandard port if needed. Omit paths and wildcards.",
                    "https://",
                ) else {
                    continue;
                };
                if !state.live(hwnd) {
                    return false;
                }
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
            Some(index) if state.live(hwnd) => {
                if let Some(site) = sites.iter().nth(index - 2).cloned() {
                    if dialog::confirm(hwnd, TITLE, &format!("Remove the exception for {site}?")) {
                        sites.remove(&site);
                    }
                }
            }
            _ => return false,
        }
    }
    false
}

unsafe fn display_accent(hwnd: HWND, color: u32) {
    for (id, _, rgb) in ACCENTS {
        let checked = color == rgb;
        send(hwnd, id, BM_SETCHECK, usize::from(checked), 0);
        // Keep the group keyboard-reachable when a custom color is selected.
        let first = id == ACCENTS[0].0 && !ACCENTS.iter().any(|&(_, _, c)| c == color);
        let radio = GetDlgItem(hwnd, id.into());
        let style = GetWindowLongW(radio, GWL_STYLE) as u32;
        let next = if checked || first {
            style | WS_TABSTOP
        } else {
            style & !WS_TABSTOP
        };
        if style != next {
            SetWindowLongW(radio, GWL_STYLE, next as i32);
        }
    }
    set_text(hwnd, ACCENT, &accent_caption(color));
    visual::refresh_accent(hwnd);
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

unsafe fn choose_accent(hwnd: HWND, state: &State) -> bool {
    let (accent, mut custom_colors) = {
        let state = state.editor.borrow();
        (state.settings.accent, state.custom_colors)
    };
    unsafe extern "system" fn color_hook(hwnd: HWND, message: u32, _: WPARAM, _: LPARAM) -> usize {
        if message == WM_INITDIALOG {
            ui::controls::install(hwnd);
        }
        0
    }

    let mut picker = CHOOSECOLORW {
        lStructSize: size_of::<CHOOSECOLORW>() as u32,
        hwndOwner: hwnd,
        hInstance: null_mut(),
        rgbResult: swap_red_blue(accent),
        lpCustColors: custom_colors.as_mut_ptr(),
        Flags: CC_RGBINIT | CC_FULLOPEN | CC_ENABLEHOOK,
        lCustData: 0,
        lpfnHook: Some(color_hook),
        lpTemplateName: null(),
    };
    if ChooseColorW(&mut picker) != 0 && state.live(hwnd) {
        let color = swap_red_blue(picker.rgbResult);
        {
            let mut state = state.editor.borrow_mut();
            state.settings.accent = color;
            state.custom_colors = custom_colors;
        }
        display_accent(hwnd, color);
        return color != accent;
    }
    false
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
    addresses::web_url(&address)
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
            let origin = addresses::web_url(site)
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

unsafe fn import_filter_list(hwnd: HWND, state: &State) -> bool {
    let existing = match filter_hosts(&read_text(hwnd, BLOCKED_HOSTS)) {
        Ok(hosts) => hosts,
        Err(message) => {
            dialog::info(hwnd, "Check blocked hosts", &message);
            if state.live(hwnd) {
                focus_control(hwnd, BLOCKED_HOSTS);
            }
            return false;
        }
    };
    if let Some(hosts) = crate::filter_import::choose(hwnd, existing, MAX_BLOCKED_HOSTS) {
        if !state.live(hwnd) {
            return false;
        }
        let text = hosts.join("\r\n");
        if !set_text(hwnd, BLOCKED_HOSTS, &text) {
            dialog::info(
                hwnd,
                "Import filter list",
                "Astra could not update the blocked hosts field.",
            );
            return false;
        }
        focus_control(hwnd, BLOCKED_HOSTS);
        let end = text.encode_utf16().count();
        send(hwnd, BLOCKED_HOSTS, EM_SETSEL, end, end as LPARAM);
        send(hwnd, BLOCKED_HOSTS, EM_SCROLLCARET, 0, 0);
        return true;
    }
    false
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

unsafe fn update_shortcut(hwnd: HWND, state: &State, reset: bool) -> bool {
    let index = send(hwnd, COMMANDS, LB_GETCURSEL, 0, 0) as usize;
    let Some((id, label)) = shortcuts::choices().nth(index) else {
        return false;
    };
    let mut settings = state.editor.borrow().settings.clone();
    let mut initial = shortcuts::effective(id, &settings)
        .filter(|binding| shortcuts::validate(id, binding))
        .unwrap_or_default();
    if !reset {
        loop {
            if !state.live(hwnd) {
                return false;
            }
            let prompt = format!("{label}\n\nEnter a shortcut such as Ctrl+Shift+Y. Enter Disabled to remove its binding.");
            let Some(input) = dialog::ask(hwnd, "Change shortcut", &prompt, &initial) else {
                return false;
            };
            if !state.live(hwnd) {
                return false;
            }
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
            return false;
        }
        settings
            .shortcuts
            .retain(|key, _| !key.trim().eq_ignore_ascii_case(id));
    }
    {
        let mut editor = state.editor.borrow_mut();
        if editor.settings.shortcuts == settings.shortcuts {
            return false;
        }
        editor.settings.shortcuts.clone_from(&settings.shortcuts);
    }
    refresh_shortcuts(hwnd, &settings, index);
    true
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

const LIVE_APPEARANCE: &[u16] = &[
    THEME,
    PAGE_THEME,
    BACKGROUND,
    ACCENT,
    MICA,
    VERTICAL,
    COLLAPSED,
    COMPACT,
    BOOKMARK_BAR,
    AUTO_FLOAT_VIDEO,
];

macro_rules! settings_fields {
    ($visit:ident) => {
        $visit! {
            THEME => theme,
            PAGE_THEME => page_theme,
            BACKGROUND => new_tab_background,
            ACCENT => accent,
            MICA => mica,
            VERTICAL => vertical,
            COLLAPSED => collapsed,
            COMPACT => compact,
            BOOKMARK_BAR => bookmark_bar,
            AUTO_FLOAT_VIDEO => auto_float_video,
            DEFAULT_ZOOM => default_zoom,
            RESTORE => restore,
            HOME => home,
            SEARCH => search,
            PREDICTIONS => live_predictions,
            HTTPS_ONLY => https_only,
            AUTO_NATIVE => auto_native_player,
            LIGHTWEIGHT_X => {lightweight_x, x_click_to_play},
            SLICKDEALS_LITE => slickdeals_lite,
            MODE => mode,
            SLEEP => sleep_minutes,
            MEMORY => memory_mb,
            EXCLUSIONS => exclusions,
            GPU_STRIP=>gpu_strip,
            TAB_PREVIEWS => tab_previews,
            RELEASE_SLEEPERS => release_sleepers,
            TRACKING => tracking,
            POPUPS => block_popups,
            POPUP_EXCEPTIONS => popup_exceptions,
            EXTENSIONS => extensions,
            COMMANDS => shortcuts,
            BLOCKED_HOSTS => blocked_hosts,
            BLOCK_KNOWN_TRACKERS => block_known_trackers,
            TRACKER_EXCEPTIONS => {tracker_exceptions, tracker_site_exceptions},
        }
    };
}

fn settings_delta(before: &Settings, after: &Settings) -> BTreeSet<u16> {
    let mut ids = BTreeSet::new();
    macro_rules! visit {
        ($($id:ident => $field:tt,)*) => {
            $(visit!(@field $id $field);)*
        };
        (@field $id:ident $field:ident) => {
            if before.$field != after.$field {
                ids.insert($id);
            }
        };
        (@field $id:ident {$($field:ident),+}) => {
            $(visit!(@field $id $field);)+
        };
    }
    settings_fields!(visit);
    ids
}

fn merge_settings(target: &mut Settings, source: &Settings, changed: &BTreeSet<u16>) {
    macro_rules! visit {
        ($($id:ident => $field:tt,)*) => {
            $(if changed.contains(&$id) { visit!(@field $field); })*
        };
        (@field $field:ident) => {
            target.$field.clone_from(&source.$field);
        };
        (@field {$($field:ident),+}) => {
            $(visit!(@field $field);)+
        };
    }
    settings_fields!(visit);
}

unsafe fn initialize_controls(hwnd: HWND) {
    for (id, options) in [
        (THEME, THEMES),
        (BACKGROUND, BACKGROUNDS),
        (SEARCH, SEARCH_ENGINES),
        (MODE, MODES),
        (TRACKING, TRACKING_LEVELS),
    ] {
        for (label, _) in options {
            send(hwnd, id, CB_ADDSTRING, 0, wide(label).as_ptr() as LPARAM);
        }
    }
    for label in ["Smart Autoplay", "Maximum Savings", "Standard"] {
        send(
            hwnd,
            LIGHTWEIGHT_X,
            CB_ADDSTRING,
            0,
            wide(label).as_ptr() as LPARAM,
        );
    }
    for (label, _) in page_theme::OPTIONS {
        send(
            hwnd,
            PAGE_THEME,
            CB_ADDSTRING,
            0,
            wide(label).as_ptr() as LPARAM,
        );
    }
    for (label, _) in BOOKMARK_BAR_OPTIONS {
        send(
            hwnd,
            BOOKMARK_BAR,
            CB_ADDSTRING,
            0,
            wide(label).as_ptr() as LPARAM,
        );
    }
    for (id, limit) in [
        (DEFAULT_ZOOM, 32),
        (HOME, MAX_INPUT),
        (SLEEP, 10),
        (MEMORY, 10),
        (EXCLUSIONS, MAX_INPUT),
        (BLOCKED_HOSTS, MAX_FILTER_INPUT),
        (TRACKER_EXCEPTIONS, MAX_TRACKER_INPUT),
    ] {
        send(hwnd, id, EM_LIMITTEXT, limit, 0);
    }
}

unsafe fn populate(
    hwnd: HWND,
    settings: &Settings,
    initial_extensions: bool,
    update: impl Fn(u16) -> bool,
) {
    let mode = if settings.mode.eq_ignore_ascii_case("Maximum") {
        "Maximum Memory Savings"
    } else {
        &settings.mode
    };
    for (id, options, value, fallback) in [
        (THEME, THEMES, settings.theme.as_str(), 0),
        (
            BACKGROUND,
            BACKGROUNDS,
            settings.new_tab_background.as_str(),
            0,
        ),
        (SEARCH, SEARCH_ENGINES, settings.search.as_str(), 0),
        (MODE, MODES, mode, 1),
        (TRACKING, TRACKING_LEVELS, settings.tracking.as_str(), 1),
    ] {
        if update(id) {
            select_combo(hwnd, id, options, value, fallback);
        }
    }
    if update(THEME) {
        theme_tiles::refresh(hwnd);
    }
    if update(LIGHTWEIGHT_X) {
        let index = if !settings.lightweight_x {
            2
        } else {
            usize::from(settings.x_click_to_play)
        };
        send(hwnd, LIGHTWEIGHT_X, CB_SETCURSEL, index, 0);
    }
    if update(PAGE_THEME) {
        let index = page_theme::OPTIONS
            .iter()
            .position(|(_, theme)| *theme == settings.page_theme)
            .unwrap_or(0);
        send(hwnd, PAGE_THEME, CB_SETCURSEL, index, 0);
    }
    if update(BOOKMARK_BAR) {
        let index = BOOKMARK_BAR_OPTIONS
            .iter()
            .position(|(_, mode)| *mode == settings.bookmark_bar)
            .unwrap_or(2);
        send(hwnd, BOOKMARK_BAR, CB_SETCURSEL, index, 0);
    }

    for (id, value) in [
        (MICA, settings.mica),
        (VERTICAL, settings.vertical),
        (COLLAPSED, settings.collapsed),
        (COMPACT, settings.compact),
        (AUTO_FLOAT_VIDEO, settings.auto_float_video),
        (RESTORE, settings.restore),
        (PREDICTIONS, settings.live_predictions),
        (HTTPS_ONLY, settings.https_only),
        (GPU_STRIP, settings.gpu_strip),
        (TAB_PREVIEWS, settings.tab_previews),
        (AUTO_NATIVE, settings.auto_native_player),
        (SLICKDEALS_LITE, settings.slickdeals_lite),
        (RELEASE_SLEEPERS, settings.release_sleepers),
        (POPUPS, settings.block_popups),
        (EXTENSIONS, settings.extensions),
        (BLOCK_KNOWN_TRACKERS, settings.block_known_trackers),
    ] {
        if update(id) {
            CheckDlgButton(hwnd, i32::from(id), u32::from(value));
        }
    }

    for id in [
        DEFAULT_ZOOM,
        HOME,
        SLEEP,
        MEMORY,
        EXCLUSIONS,
        BLOCKED_HOSTS,
        TRACKER_EXCEPTIONS,
    ] {
        if !update(id) {
            continue;
        }
        let value = match id {
            DEFAULT_ZOOM => zoom_percent(settings.default_zoom),
            HOME => settings.home.clone(),
            SLEEP => settings.sleep_minutes.to_string(),
            MEMORY => settings.memory_mb.to_string(),
            EXCLUSIONS => settings.exclusions.join("\r\n"),
            BLOCKED_HOSTS => settings.blocked_hosts.join("\r\n"),
            _ => tracker_exceptions_text(settings),
        };
        if read_text(hwnd, id) != value {
            set_text(hwnd, id, &value);
        }
    }

    if update(ACCENT) {
        display_accent(hwnd, settings.accent);
    }
    if update(COMMANDS) {
        let selected = send(hwnd, COMMANDS, LB_GETCURSEL, 0, 0).max(0) as usize;
        refresh_shortcuts(hwnd, settings, selected);
    }
    update_availability(hwnd, initial_extensions);
}

type InputError = (Page, u16, String);

unsafe fn read_settings(
    hwnd: HWND,
    mut settings: Settings,
    fields: &BTreeSet<u16>,
) -> Result<Settings, InputError> {
    if fields.contains(&DEFAULT_ZOOM) {
        let zoom = read_text(hwnd, DEFAULT_ZOOM);
        let zoom = zoom.trim();
        let zoom = zoom.strip_suffix('%').unwrap_or(zoom).trim_end();
        // Retain the exact factor when the displayed percentage is unchanged.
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
    }
    if fields.contains(&HOME) {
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
            addresses::storable_url(address.as_str())
                .map(String::from)
                .ok_or_else(|| {
                    (
                        Page::Startup,
                        HOME,
                        "Choose a home page address without sign-in parameters.".into(),
                    )
                })?
        };
    }
    for (id, field, label) in [
        (SLEEP, &mut settings.sleep_minutes, "sleep delay"),
        (MEMORY, &mut settings.memory_mb, "memory target"),
    ] {
        if fields.contains(&id) {
            *field = read_text(hwnd, id).trim().parse().map_err(|_| {
                (
                    Page::Performance,
                    id,
                    format!("Enter a whole number from 0 to 4,294,967,295 for the {label}."),
                )
            })?;
        }
    }
    if fields.contains(&EXCLUSIONS) {
        settings.exclusions = exclusions(&read_text(hwnd, EXCLUSIONS))
            .map_err(|message| (Page::Performance, EXCLUSIONS, message))?;
    }
    if fields.contains(&BLOCKED_HOSTS) {
        let blocked_hosts = filter_hosts(&read_text(hwnd, BLOCKED_HOSTS))
            .map_err(|message| (Page::Filters, BLOCKED_HOSTS, message))?;
        if blocked_hosts.as_slice() != settings.blocked_hosts.as_ref() {
            settings.blocked_hosts = blocked_hosts.into();
        }
    }
    if fields.contains(&TRACKER_EXCEPTIONS) {
        read_tracker_exceptions(&read_text(hwnd, TRACKER_EXCEPTIONS), &mut settings)
            .map_err(|message| (Page::Privacy, TRACKER_EXCEPTIONS, message))?;
    }
    if fields.contains(&LIGHTWEIGHT_X) {
        let index = send(hwnd, LIGHTWEIGHT_X, CB_GETCURSEL, 0, 0);
        if (0..=2).contains(&index) {
            settings.lightweight_x = index != 2;
            settings.x_click_to_play = index == 1;
        }
    }
    if fields.contains(&PAGE_THEME) {
        let index = send(hwnd, PAGE_THEME, CB_GETCURSEL, 0, 0);
        settings.page_theme = page_theme::OPTIONS
            .get(index as usize)
            .map_or(settings.page_theme, |(_, theme)| *theme);
    }
    if fields.contains(&BOOKMARK_BAR) {
        let index = send(hwnd, BOOKMARK_BAR, CB_GETCURSEL, 0, 0);
        settings.bookmark_bar = BOOKMARK_BAR_OPTIONS
            .get(index as usize)
            .map_or(settings.bookmark_bar, |(_, mode)| *mode);
    }
    for (id, field, options, fallback) in [
        (THEME, &mut settings.theme, THEMES, 0),
        (BACKGROUND, &mut settings.new_tab_background, BACKGROUNDS, 0),
        (SEARCH, &mut settings.search, SEARCH_ENGINES, 0),
        (MODE, &mut settings.mode, MODES, 1),
        (TRACKING, &mut settings.tracking, TRACKING_LEVELS, 1),
    ] {
        if fields.contains(&id) {
            *field = combo_value(hwnd, id, options, fallback);
        }
    }
    for (id, field) in [
        (BLOCK_KNOWN_TRACKERS, &mut settings.block_known_trackers),
        (MICA, &mut settings.mica),
        (VERTICAL, &mut settings.vertical),
        (COLLAPSED, &mut settings.collapsed),
        (COMPACT, &mut settings.compact),
        (AUTO_FLOAT_VIDEO, &mut settings.auto_float_video),
        (RESTORE, &mut settings.restore),
        (PREDICTIONS, &mut settings.live_predictions),
        (HTTPS_ONLY, &mut settings.https_only),
        (GPU_STRIP, &mut settings.gpu_strip),
        (TAB_PREVIEWS, &mut settings.tab_previews),
        (AUTO_NATIVE, &mut settings.auto_native_player),
        (SLICKDEALS_LITE, &mut settings.slickdeals_lite),
        (RELEASE_SLEEPERS, &mut settings.release_sleepers),
        (POPUPS, &mut settings.block_popups),
        (EXTENSIONS, &mut settings.extensions),
    ] {
        if fields.contains(&id) {
            *field = checked(hwnd, id);
        }
    }
    Ok(settings)
}
