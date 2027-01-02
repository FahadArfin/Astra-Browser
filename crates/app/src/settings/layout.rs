use super::navigation::{SEARCH_EDIT, SEARCH_EMPTY, SEARCH_RESULTS};
use super::theme_tiles::CHOICES;
use super::{
    visual, Page, ACCENT, AUTO_FLOAT_VIDEO, BACKGROUND, BLOCKED_HOSTS, BLOCK_KNOWN_TRACKERS,
    CLEAR_DATA, COLLAPSED, COMMANDS, COMPACT, DEFAULT_BINDING, DEFAULT_ZOOM, EXCLUSIONS,
    EXTENSIONS, HOME, HTTPS_ONLY, IMPORT_FILTER_LIST, MANAGE_EXTENSIONS, MEMORY, MICA, MODE,
    PAGE_THEME, POPUPS, POPUP_EXCEPTIONS, PRIVACY_DETAILS, REBIND, RELEASE_SLEEPERS, RESET_EDITS,
    RESTORE, SAVE_CHANGES, SAVE_STATUS, SEARCH, SLEEP, TAB_PREVIEWS, THEME, TRACKER_DETAILS,
    TRACKER_EXCEPTIONS, TRACKING, VERTICAL,
};
use std::ptr::null_mut;
use ui::theme::Theme;
use windows_sys::Win32::Foundation::{HWND, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    DrawTextW, GetDC, MapWindowPoints, ReleaseDC, SelectObject, DT_CALCRECT, DT_NOPREFIX,
    DT_WORDBREAK, HDC,
};
use windows_sys::Win32::System::SystemServices::{SS_NOPREFIX, SS_OWNERDRAW};
use windows_sys::Win32::UI::Controls::SetScrollInfo;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub(super) const ACCENT_SAMPLE: u16 = 119;
pub(super) const PAGE_SCROLLBAR: u16 = 178;
pub(super) const HEADER: u16 = 179;

const BUTTON: u16 = 0x80;
const EDIT: u16 = 0x81;
const STATIC: u16 = 0x82;
const LIST: u16 = 0x83;
const SCROLLBAR: u16 = 0x84;
const COMBO: u16 = 0x85;
const GROUP: u32 = WS_TABSTOP | WS_GROUP;
const PUSH: u32 = WS_TABSTOP | BS_NOTIFY as u32;
const CHECK: u32 = PUSH | BS_AUTOCHECKBOX as u32;
const DROPDOWN: u32 = GROUP | WS_VSCROLL | CBS_DROPDOWNLIST as u32;
const ENTRY: u32 = GROUP | WS_BORDER | ES_AUTOHSCROLL as u32;
const AREA: u32 =
    GROUP | WS_BORDER | WS_VSCROLL | (ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32;

#[derive(Clone, Copy)]
pub(super) enum FontRole {
    Body,
    Title,
    Section,
    Note,
    Navigation,
    RailTitle,
}

#[derive(Clone, Copy)]
enum Wrap {
    Text(&'static str),
    Check(&'static str),
}

#[derive(Clone, Copy)]
enum Slot {
    RailTitle,
    Header,
    CompactCategory,
    Section,
    ActionRow,
    Jump(usize),
    ModeLabel,
    ModeNote,
    PaletteTitle,
    PaletteReset,
    PaletteSample,
    Preview,
    PageScroll,
    Search,
    Results,
    Empty,
    Category(usize),
    Save,
    Reset,
    Status,
    Title,
    ThemeTile(usize),
    AccentPreset(usize),
    Row {
        max_width: i32,
        height: i32,
        gap: i32,
        indent: i32,
        wrap: Option<Wrap>,
    },
    FieldLabel {
        width: i32,
        text: &'static str,
    },
    Field {
        width: i32,
        drop_height: i32,
    },
    Buttons {
        index: usize,
        widths: [i32; 2],
    },
    Expanding {
        minimum: i32,
        footer: i32,
        gap: i32,
        grow_when_stacked: bool,
    },
}

impl Slot {
    fn row(max_width: i32, height: i32, gap: i32) -> Self {
        Self::Row {
            max_width,
            height,
            gap,
            indent: 0,
            wrap: None,
        }
    }
}

pub(super) struct Placement {
    pub(super) page: Option<Page>,
    pub(super) id: u16,
    pub(super) font: FontRole,
    slot: Slot,
    card: Option<u8>,
}

/// Build a child dialog resource, keeping all controls in a single native tab order.
pub(super) struct Template {
    words: Vec<u16>,
    count: u16,
    page: Option<Page>,
    card: Option<u8>,
    pub(super) controls: Vec<Placement>,
}

impl Template {
    fn new() -> Self {
        let mut template = Self {
            words: Vec::new(),
            count: 0,
            page: None,
            card: None,
            controls: Vec::new(),
        };
        template.dword(
            WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS | DS_CONTROL as u32 | DS_SETFONT as u32,
        );
        template.dword(WS_EX_CONTROLPARENT);
        template.words.extend([0, 0, 0, 320, 240, 0, 0]);
        template.string("Astra Browser Settings");
        template.words.push(11);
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
        style: u32,
        slot: Slot,
    ) -> &mut Placement {
        self.count += 1;
        if !self.words.len().is_multiple_of(2) {
            self.words.push(0);
        }
        let visible =
            self.page.is_none() && !matches!(slot, Slot::Results | Slot::Empty | Slot::PageScroll);
        self.dword(WS_CHILD | WS_CLIPSIBLINGS | style | if visible { WS_VISIBLE } else { 0 });
        self.dword(0);
        self.words.extend([0, 0, 0, 0, id, 0xffff, class]);
        self.string(title);
        self.words.push(0);
        self.controls.push(Placement {
            page: self.page,
            id,
            font: FontRole::Body,
            slot,
            card: self.card,
        });
        self.controls.last_mut().unwrap()
    }

    fn label(&mut self, title: &str, slot: Slot) -> &mut Placement {
        self.control(200 + self.count, STATIC, title, SS_OWNERDRAW, slot)
    }

    fn note(&mut self, title: &'static str) {
        self.control(
            200 + self.count,
            STATIC,
            title,
            SS_OWNERDRAW | SS_NOPREFIX,
            Slot::Row {
                max_width: i32::MAX,
                height: 18,
                gap: 9,
                indent: 0,
                wrap: Some(Wrap::Text(title)),
            },
        )
        .font = FontRole::Note;
    }

    fn card(&mut self) {
        self.card = Some(self.card.map_or(0, |previous| previous + 1));
    }

    fn group(&mut self, title: &'static str) {
        self.card();
        self.heading(title, Slot::Section, FontRole::Section);
    }

    fn heading(&mut self, title: &str, slot: Slot, role: FontRole) {
        self.control(200 + self.count, STATIC, title, SS_OWNERDRAW, slot)
            .font = role;
    }

    fn action(&mut self, id: u16, title: &str) {
        self.control(
            id,
            BUTTON,
            title,
            PUSH | BS_OWNERDRAW as u32,
            Slot::ActionRow,
        );
    }

    fn button_pair(&mut self, leading: (u16, &str, i32), trailing: (u16, &str, i32)) {
        let widths = [leading.2, trailing.2];
        for (index, (id, title, _)) in [leading, trailing].into_iter().enumerate() {
            self.control(id, BUTTON, title, PUSH, Slot::Buttons { index, widths });
        }
    }

    fn flow_label(&mut self, title: &'static str, height: i32, gap: i32) -> &mut Placement {
        self.label(
            title,
            Slot::Row {
                max_width: i32::MAX,
                height,
                gap,
                indent: 0,
                wrap: Some(Wrap::Text(title)),
            },
        )
    }

    fn checkbox(&mut self, id: u16, title: &'static str, indent: i32) {
        self.control(
            id,
            BUTTON,
            title,
            CHECK,
            Slot::Row {
                max_width: i32::MAX,
                height: 44,
                gap: 2,
                indent,
                wrap: Some(Wrap::Check(title)),
            },
        );
    }

    fn button(&mut self, id: u16, title: &str, width: i32) {
        self.control(id, BUTTON, title, PUSH, Slot::row(width, 35, 9));
    }

    fn combo(&mut self, id: u16, title: &'static str) {
        let width = 258;
        self.label(title, Slot::FieldLabel { width, text: title });
        self.control(
            id,
            COMBO,
            "",
            DROPDOWN,
            Slot::Field {
                width,
                drop_height: 176,
            },
        );
    }

    fn number(&mut self, id: u16, title: &'static str, numeric: bool) {
        let width = 124;
        self.label(title, Slot::FieldLabel { width, text: title });
        self.control(
            id,
            EDIT,
            "",
            ENTRY | if numeric { ES_NUMBER as u32 } else { 0 },
            Slot::Field {
                width,
                drop_height: 35,
            },
        );
    }

    fn text_field(&mut self, id: u16, title: &'static str, height: i32) {
        self.flow_label(title, 23, 4);
        self.control(
            id,
            EDIT,
            "",
            if height > 35 { AREA } else { ENTRY },
            Slot::row(i32::MAX, height, 10),
        );
    }

    fn page(&mut self, page: Page) {
        self.page = Some(page);
        self.card = None;
        self.heading(page.title(), Slot::Title, FontRole::Title);
    }

    pub(super) fn template(&mut self) -> Vec<u32> {
        self.words[4] = self.count;
        self.words
            .chunks(2)
            .map(|words| u32::from(words[0]) | (u32::from(*words.get(1).unwrap_or(&0)) << 16))
            .collect()
    }
}

pub(super) fn layout() -> Template {
    let mut form = Template::new();
    form.heading("Settings", Slot::RailTitle, FontRole::RailTitle);
    form.control(SEARCH_EDIT, EDIT, "", ENTRY, Slot::Search);
    form.control(
        SEARCH_RESULTS,
        LIST,
        "",
        GROUP
            | WS_BORDER
            | WS_VSCROLL
            | (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT | LBS_OWNERDRAWFIXED | LBS_HASSTRINGS) as u32,
        Slot::Results,
    );
    form.control(
        SEARCH_EMPTY,
        STATIC,
        "No matching settings",
        SS_OWNERDRAW,
        Slot::Empty,
    )
    .font = FontRole::Note;
    form.control(
        super::CATEGORY_COMBO,
        COMBO,
        "",
        DROPDOWN,
        Slot::CompactCategory,
    );
    for (index, (page, title)) in Page::TABS.iter().enumerate() {
        form.control(
            page.id(),
            BUTTON,
            title,
            PUSH | BS_OWNERDRAW as u32,
            Slot::Category(index),
        )
        .font = FontRole::Navigation;
    }
    form.control(
        SAVE_CHANGES,
        BUTTON,
        "&Save changes",
        GROUP | (BS_NOTIFY | BS_DEFPUSHBUTTON) as u32,
        Slot::Save,
    );
    form.control(RESET_EDITS, BUTTON, "&Reset edits", PUSH, Slot::Reset);
    form.control(SAVE_STATUS, STATIC, "", SS_OWNERDRAW, Slot::Status)
        .font = FontRole::Note;
    // The sticky search background follows the interactive header controls
    // and precedes the scrolling body in the native sibling z-order.
    form.control(HEADER, STATIC, "", SS_OWNERDRAW, Slot::Header);

    form.page(Page::Appearance);
    for (index, (id, title)) in [
        (super::JUMP_ZOOM, "Page zoom"),
        (super::JUMP_HOME, "Home page"),
        (super::JUMP_TABS, "Tabs"),
        (super::JUMP_WALLPAPER, "New tab page"),
    ]
    .iter()
    .enumerate()
    {
        form.control(
            *id,
            BUTTON,
            title,
            PUSH | BS_OWNERDRAW as u32,
            Slot::Jump(index),
        );
    }
    form.card();
    form.label("Overall appearance", Slot::ModeLabel).font = FontRole::Section;
    form.label("Applies to new tabs, menus and dialogs.", Slot::ModeNote)
        .font = FontRole::Note;
    for (index, (id, title)) in CHOICES.iter().enumerate() {
        let group = if index == 0 { GROUP } else { 0 };
        form.control(
            *id,
            BUTTON,
            title,
            group | (BS_AUTORADIOBUTTON | BS_NOTIFY) as u32,
            Slot::ThemeTile(index),
        );
    }
    form.combo(THEME, "&Color mode");
    form.group("Theme");
    form.label("&Accent color", Slot::PaletteTitle).font = FontRole::Section;
    form.control(
        super::DEFAULT_ACCENT,
        BUTTON,
        "Restore default",
        PUSH,
        Slot::PaletteReset,
    );
    for (index, (id, title, _)) in super::ACCENTS.into_iter().enumerate() {
        let group = if index == 0 { GROUP } else { 0 };
        form.control(
            id,
            BUTTON,
            title,
            group | (BS_AUTORADIOBUTTON | BS_NOTIFY) as u32,
            Slot::AccentPreset(index),
        );
    }
    form.control(ACCENT, BUTTON, "", PUSH | WS_GROUP, Slot::PaletteSample);
    form.control(ACCENT_SAMPLE, STATIC, "", SS_OWNERDRAW, Slot::PaletteSample);
    form.control(
        super::THEME_PREVIEW,
        STATIC,
        "",
        SS_OWNERDRAW,
        Slot::Preview,
    );
    form.group("Tabs and toolbar");
    form.checkbox(VERTICAL, "Show tabs &vertically", 0);
    form.checkbox(COLLAPSED, "Start with vertical tabs collapsed", 18);
    form.checkbox(COMPACT, "Use compact controls", 0);
    form.combo(super::BOOKMARK_BAR, "&Bookmarks bar");
    form.checkbox(AUTO_FLOAT_VIDEO, "Float playing videos on tab switch", 0);
    form.checkbox(MICA, "Use &Mica when available", 0);
    form.group("Web pages");
    form.combo(PAGE_THEME, "&Website appearance");
    form.note("Websites can choose how to respond to this preference.");
    form.number(DEFAULT_ZOOM, "Default page &zoom", false);
    form.note("Choose a percentage from 25% to 500%.");
    form.group("New tab page");
    form.combo(BACKGROUND, "&Background");
    form.action(super::EDIT_SITES, "Choose home shortcuts");
    form.button(super::PREVIEW_BACKGROUND, "Preview in new tab", 174);

    form.page(Page::Startup);
    form.group("On startup");
    form.checkbox(RESTORE, "&Restore previous windows and tabs", 0);
    form.group("Home button");
    form.text_field(HOME, "&Home page", 35);
    form.note("Leave blank to use the browser start page.");
    form.group("Address bar");
    form.combo(SEARCH, "&Search engine");
    form.checkbox(
        super::PREDICTIONS,
        "Show live Google and YouTube suggestions",
        0,
    );
    form.note(
        "Sends partial searches to Google when using Google or YouTube. Off in private windows.",
    );
    form.checkbox(HTTPS_ONLY, "Require HTTPS for &web pages", 0);
    form.note("Upgrade addresses to HTTPS and block insecure links and redirects. Localhost and loopback IP addresses can still use HTTP.");

    form.page(Page::Performance);
    form.group("Video playback");
    form.checkbox(
        super::AUTO_NATIVE,
        "Automatically play YouTube, Twitch and Kick in the native player",
        0,
    );
    form.note("Public links open signed out in mpv using external helpers. This closes chat and page history. Use Page > Play in native player to return to the website.");
    form.group("Memory management");
    form.combo(super::LIGHTWEIGHT_X, "X timeline playback");
    form.note(
        "Smart plays one visible video muted. Maximum Savings waits for a click. Standard uses X defaults.",
    );
    form.checkbox(super::SLICKDEALS_LITE, "Use Slickdeals Lite", 0);
    form.note("Save changes and reload Slickdeals to switch views. Use the Full site link on the page, or turn this off and reload.");
    form.combo(MODE, "Memory &mode");
    form.number(SLEEP, "&Sleep delay in minutes", true);
    form.note("0 turns off automatic sleep.");
    form.number(MEMORY, "Memory &target in MB", true);
    form.note("0 uses system memory pressure only.");
    form.checkbox(
        RELEASE_SLEEPERS,
        "Release sleeping tabs under memory pressure",
        0,
    );
    form.group("Sites that stay a&wake");
    form.control(EXCLUSIONS, EDIT, "", AREA, Slot::row(i32::MAX, 136, 10));
    form.note("Enter one hostname or web address per line. Subdomains are included.");
    form.group("Tabs");
    form.checkbox(TAB_PREVIEWS, "Show tab previews", 0);
    form.checkbox(
        super::GPU_STRIP,
        "Use GPU rendering for tabs and toolbar",
        0,
    );
    form.note("Uses additional system memory. Paused for vertical tabs, lean playback and Maximum Memory Savings.");

    form.page(Page::Privacy);
    form.group("Site protection");
    form.combo(TRACKING, "&Tracking prevention");
    form.checkbox(POPUPS, "&Block unsolicited pop-ups", 0);
    form.button(POPUP_EXCEPTIONS, "Pop-up e&xceptions…", 178);
    form.checkbox(BLOCK_KNOWN_TRACKERS, "Block &known tracker hosts", 0);
    form.button(TRACKER_DETAILS, "View tracker &hosts…", 178);
    form.text_field(
        TRACKER_EXCEPTIONS,
        "Tracker &exceptions for the built-in list",
        90,
    );
    form.group("Browsing data");
    form.action(CLEAR_DATA, "Clear browsing data");
    form.action(PRIVACY_DETAILS, "Privacy and diagnostics");

    form.page(Page::Profiles);
    form.card();
    form.control(
        super::PROFILE_IDENTITY,
        STATIC,
        "",
        SS_OWNERDRAW,
        Slot::row(i32::MAX, 78, 3),
    );
    form.action(super::PROFILE_MANAGE, "Create or switch profiles");
    form.group("Profile settings");
    form.action(super::PROFILE_IMPORT, "Import browser data");
    form.note("Each profile keeps its own bookmarks, history and settings on this device.");

    form.page(Page::Passwords);
    form.group("Passwords");
    form.action(
        super::PASSWORD_MANAGE,
        "Open passwords and autofill controls",
    );
    form.group("Addresses and contact info");
    form.action(super::ADDRESS_AUTOFILL_MANAGE, "Manage address autofill");
    form.note("Choose whether WebView2 saves and fills contact details and other form entries. You can clear all saved form entries for this profile.");
    form.group("Payment methods");
    form.note("Payment card autofill is unavailable in WebView2.");

    form.page(Page::Downloads);
    form.card();
    form.action(super::DOWNLOAD_MANAGE, "View downloads");
    form.action(super::DOWNLOAD_FOLDER, "Open the Windows Downloads folder");

    form.page(Page::Accessibility);
    form.group("Visibility");
    form.action(super::ACCESS_ZOOM, "Default page zoom");
    form.note("Change the size of text and images on websites.");
    form.group("Keyboard");
    form.action(super::ACCESS_SHORTCUTS, "Customize keyboard shortcuts");

    form.page(Page::Extensions);
    form.group("Installed extensions");
    form.action(MANAGE_EXTENSIONS, "Manage installed extensions");
    form.note("Select an extension to open its controls, disable it or remove it.");
    form.group("Extension support");
    form.checkbox(EXTENSIONS, "Enable extensions", 0);
    form.note("Restart Astra after changing this setting. Only install extensions from folders you trust.");
    form.group("Get extensions");
    form.note("Use the puzzle piece → Get extensions to find publisher downloads. Choose Install from ZIP to review a Manifest V3 package and keep its files inside this profile. Store installs are unavailable.");
    form.note("For built-in ad blocking, turn on Block ads in the puzzle-piece menu. No extension or restart required.");

    form.page(Page::About);
    form.group("Astra Browser");
    form.note(concat!(
        "Version ",
        env!("CARGO_PKG_VERSION"),
        " for Windows"
    ));
    form.action(super::ABOUT_UPDATES, "About Astra and updates");
    form.action(super::ABOUT_HELP, "Help and keyboard shortcuts");

    form.page(Page::Shortcuts);
    form.card();
    form.note("Select a browser command to change its primary shortcut.");
    form.control(
        COMMANDS,
        LIST,
        "",
        GROUP
            | WS_BORDER
            | WS_VSCROLL
            | (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT | LBS_OWNERDRAWFIXED | LBS_HASSTRINGS) as u32,
        Slot::Expanding {
            minimum: 224,
            footer: 76,
            gap: 12,
            grow_when_stacked: true,
        },
    );
    form.button_pair(
        (REBIND, "&Change shortcut…", 158),
        (DEFAULT_BINDING, "&Restore default", 158),
    );

    form.page(Page::Filters);
    form.group("&Blocked hosts");
    form.control(
        BLOCKED_HOSTS,
        EDIT,
        "",
        AREA,
        Slot::Expanding {
            minimum: 190,
            footer: 27,
            gap: 0,
            grow_when_stacked: false,
        },
    );
    form.group("Rule format");
    form.note("Enter up to 8,192 hostnames or IP addresses, one per line, such as example.com or [::1]. Leave out schemes, ports, paths and wildcards.");
    form.note("Domain rules include subdomains. IP addresses match exactly. Rules block page resources such as scripts and images. Navigation still works. Clear the list to turn off custom rules.");
    form.button(IMPORT_FILTER_LIST, "Import &filter list…", 164);
    form.note("Supports simple ABP and uBlock domain rules.");
    form.page = None;
    form.card = None;
    form.control(
        PAGE_SCROLLBAR,
        SCROLLBAR,
        "Settings page scroll",
        WS_TABSTOP | SBS_VERT as u32,
        Slot::PageScroll,
    );
    form
}

pub(super) fn px(dip: i32, dpi: u32) -> i32 {
    let dpi = if dpi == 0 { 96 } else { dpi as i32 };
    (dip * dpi + 48) / 96
}

struct Geometry {
    client: RECT,
    dpi: u32,
    wide: bool,
    editing: bool,
    rail_x: i32,
    rail_width: i32,
    main_x: i32,
    main_width: i32,
    header_height: i32,
    stacked_picker: bool,
    inline_actions: bool,
}

impl Geometry {
    fn new(client: RECT, dpi: u32, editing: bool) -> Self {
        let p = |dip| px(dip, dpi);
        let wide = client.right >= p(780) && client.bottom >= p(495);
        let rail_x = (client.right / 31).clamp(p(16), p(48));
        let rail_width = (client.right * 22 / 100).clamp(p(232), p(286));
        let min_x = if wide {
            rail_x + rail_width + (client.right / 24).clamp(p(24), p(68))
        } else {
            p(18).min(client.right / 12)
        };
        let right_margin = if wide { p(36) } else { p(24) };
        let available = (client.right - min_x - right_margin).max(1);
        let main_width = available.min(p(810));
        let main_x = min_x + (available - main_width) / 2;
        let stacked_picker = !wide && main_width < p(480);
        let inline_actions = wide && main_width >= p(556);
        let rows = i32::from(stacked_picker) + i32::from(editing && !inline_actions);
        let header_height = p(if wide { 80 } else { 60 }) + rows * p(42);
        Self {
            client,
            dpi,
            wide,
            editing,
            rail_x,
            rail_width,
            main_x,
            main_width,
            header_height,
            stacked_picker,
            inline_actions,
        }
    }

    fn header(&self, slot: Slot) -> Option<([i32; 4], bool)> {
        let p = |dip| px(dip, self.dpi);
        let x = self.main_x;
        let width = self.main_width;
        let top = p(if self.wide { 28 } else { 13 });
        let row = p(42);
        let picker_width = if self.wide || self.stacked_picker {
            0
        } else {
            p(216)
        };
        let search_top = top + i32::from(self.stacked_picker) * row;
        let actions = if self.editing && self.inline_actions {
            p(251)
        } else {
            0
        };
        let search_width = (width - picker_width - actions).max(1);
        let action_y = search_top + i32::from(!self.inline_actions) * row;
        let total_actions = width.min(p(239));
        let reset_width = total_actions * 45 / 100;
        let visible = |r| Some((r, true));
        match slot {
            Slot::RailTitle => Some(([self.rail_x, top - p(3), self.rail_width, p(40)], self.wide)),
            Slot::Header => visible([x - p(1), 0, width + p(2), self.header_height]),
            Slot::CompactCategory => Some((
                [
                    x,
                    top,
                    if self.stacked_picker { width } else { p(204) },
                    p(448),
                ],
                !self.wide,
            )),
            Slot::Search => visible([x + picker_width, search_top, search_width, p(34)]),
            Slot::Results => visible([
                x + picker_width,
                search_top + p(37),
                search_width,
                results_limit(self.client.bottom, self.dpi),
            ]),
            Slot::Empty => visible([x + picker_width, search_top + p(37), search_width, p(44)]),
            Slot::Category(index) => {
                let i = index as i32;
                let gap = i32::from(i >= 5) + i32::from(i >= 10);
                let step = ((self.client.bottom - p(118)) / 12).clamp(p(31), p(34));
                Some((
                    [
                        self.rail_x,
                        p(91) + i * step + gap * p(10),
                        self.rail_width,
                        step.min(p(32)),
                    ],
                    self.wide,
                ))
            }
            Slot::Save => Some((
                [
                    x + width - total_actions,
                    action_y,
                    (total_actions - reset_width - p(8)).max(1),
                    p(34),
                ],
                self.editing,
            )),
            Slot::Reset => Some((
                [x + width - reset_width, action_y, reset_width.max(1), p(34)],
                self.editing,
            )),
            Slot::Status => Some((
                [x, action_y, (width - total_actions - p(8)).max(1), p(34)],
                self.editing && !self.inline_actions && width >= p(390),
            )),
            _ => None,
        }
    }
}

impl Placement {
    pub(super) fn on_canvas(&self) -> bool {
        matches!(
            self.slot,
            Slot::Title
                | Slot::Section
                | Slot::RailTitle
                | Slot::Jump(_)
                | Slot::Status
                | Slot::Header
        )
    }
}

fn results_limit(client_height: i32, dpi: u32) -> i32 {
    (client_height - px(116, dpi)).clamp(px(74, dpi), px(273, dpi))
}

unsafe fn results_height(list: HWND, limit: i32, dpi: u32) -> i32 {
    let count = SendMessageW(list, LB_GETCOUNT, 0, 0).clamp(1, 100) as i32;
    let row = SendMessageW(list, LB_GETITEMHEIGHT, 0, 0) as i32;
    let border = px(3, dpi);
    (count * row.max(px(32, dpi)) + border).min(limit)
}

pub(super) unsafe fn fit_search_results(hwnd: HWND) {
    let list = GetDlgItem(hwnd, i32::from(SEARCH_RESULTS));
    let mut client = RECT::default();
    let mut bounds = RECT::default();
    if GetClientRect(hwnd, &mut client) != 0 && GetWindowRect(list, &mut bounds) != 0 {
        let dpi = GetDpiForWindow(hwnd);
        let height = results_height(list, results_limit(client.bottom, dpi), dpi);
        SetWindowPos(
            list,
            null_mut(),
            0,
            0,
            bounds.right - bounds.left,
            height,
            SWP_NOMOVE | SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER,
        );
    }
}

unsafe fn wrap_height(
    dc: HDC,
    control: HWND,
    text: &str,
    width: i32,
    interpret_mnemonics: bool,
) -> i32 {
    if dc.is_null() {
        return 0;
    }
    let font = SendMessageW(control, WM_GETFONT, 0, 0);
    let old = if font == 0 {
        null_mut()
    } else {
        SelectObject(dc, font as _)
    };
    let mut rect = RECT {
        right: width.max(1),
        ..RECT::default()
    };
    let text: Vec<_> = text.encode_utf16().collect();
    DrawTextW(
        dc,
        text.as_ptr(),
        text.len() as i32,
        &mut rect,
        DT_CALCRECT | DT_WORDBREAK | if interpret_mnemonics { 0 } else { DT_NOPREFIX },
    );
    if !old.is_null() {
        SelectObject(dc, old);
    }
    rect.bottom
}

struct Body<'a> {
    geometry: &'a Geometry,
    left: i32,
    width: i32,
    y: i32,
    dc: HDC,
}

impl Body<'_> {
    fn paired(&self) -> bool {
        self.width >= px(398, self.geometry.dpi)
    }

    fn field(&self, requested: i32) -> (i32, i32) {
        let p = |dip| px(dip, self.geometry.dpi);
        let available = if self.paired() {
            self.width * 53 / 100
        } else {
            self.width
        };
        let width = p(requested).min(available);
        let x = self.left + if self.paired() { self.width - width } else { 0 };
        (x, width)
    }

    unsafe fn position(&mut self, placement: &Placement, control: HWND) -> [i32; 4] {
        let geometry = self.geometry;
        let p = |dip| px(dip, geometry.dpi);
        let left = self.left;
        let width = self.width;
        let y = self.y;
        match placement.slot {
            Slot::Title => {
                self.y += p(40);
                [left + p(6), y, (width - p(6)).max(1), p(30)]
            }
            Slot::Section => {
                // Group titles belong to the page canvas, above the card outline.
                [
                    geometry.main_x + p(6),
                    y - p(47),
                    (geometry.main_width - p(10)).max(1),
                    p(24),
                ]
            }
            Slot::Jump(index) => {
                let preferred = [113, 122, 80, 139].map(p);
                let gap = p(8);
                let compact = width < preferred.iter().sum::<i32>() + 3 * gap;
                let (x, dy, w, lines) = if compact {
                    let cells = if width >= p(258) { 2 } else { 1 };
                    let w = (width - gap * (cells - 1)) / cells;
                    (
                        index as i32 % cells * (w + gap),
                        index as i32 / cells * p(38),
                        w,
                        4 / cells,
                    )
                } else {
                    (
                        preferred[..index].iter().sum::<i32>() + index as i32 * gap,
                        0,
                        preferred[index],
                        1,
                    )
                };
                if index == 3 {
                    self.y += lines * p(38) + p(11);
                }
                [left + x, y + dy, w.max(1), p(32)]
            }
            Slot::ModeLabel | Slot::ModeNote => {
                let wide = width >= p(586);
                let w = if wide { width - p(318) } else { width };
                if matches!(placement.slot, Slot::ModeLabel) {
                    [left, y + p(3), w, p(23)]
                } else {
                    let h = p(19).max(
                        wrap_height(
                            self.dc,
                            control,
                            "Applies to new tabs, menus and dialogs.",
                            w,
                            false,
                        ) + p(2),
                    );
                    if !wide {
                        self.y += p(35) + h;
                    }
                    [left, y + p(26), w, h]
                }
            }
            Slot::ThemeTile(index) => {
                let wide = width >= p(586);
                let area = width.min(p(300));
                let x = if wide { left + width - area } else { left };
                let start = area * index as i32 / 3;
                let end = area * (index as i32 + 1) / 3;
                if index == 2 {
                    self.y += if wide { p(51) } else { p(44) };
                }
                [
                    x + start,
                    y + if wide { p(5) } else { 0 },
                    end - start,
                    p(40),
                ]
            }
            Slot::PaletteTitle => {
                let small = width < p(250);
                if small {
                    self.y += p(27);
                }
                [
                    left,
                    y + p(if small { 0 } else { 6 }),
                    (if small { width } else { width - p(144) }).max(1),
                    p(23),
                ]
            }
            Slot::PaletteReset => {
                self.y += p(46);
                let w = p(133).min(width);
                [left + width - w, y, w, p(32)]
            }
            Slot::AccentPreset(index) => {
                let space = p(42);
                let count = super::ACCENTS.len() as i32;
                let inline = width >= space * count + p(150);
                let cols = (width / space).clamp(1, count);
                let step = if inline {
                    ((width - p(154)) / count).max(space)
                } else {
                    space
                };
                let i = index as i32;
                if i + 1 == count && !inline {
                    self.y += (i / cols + 1) * p(44) + p(5);
                }
                [
                    left + i % cols * step,
                    y + i / cols * p(44),
                    step.min(width),
                    p(42),
                ]
            }
            Slot::PaletteSample => {
                let picker = p(105).min((width - p(40)).max(1));
                let sample = p(32).min(width);
                let start = left + (width - picker - sample - p(8)).max(0);
                if placement.id == ACCENT {
                    [start + sample + p(8), y + p(4), picker, p(34)]
                } else {
                    self.y += p(52);
                    [start, y + p(4), sample, p(34)]
                }
            }
            Slot::Preview => {
                let height = (width / 4).clamp(p(110), p(184));
                self.y += height + p(6);
                [left, y + p(4), width, height]
            }
            Slot::ActionRow => {
                self.y += p(54);
                let inset = (left - geometry.main_x - p(5)).max(0);
                [left - inset, y, width + 2 * inset, p(54)]
            }
            Slot::Row {
                max_width,
                height,
                gap,
                indent,
                wrap,
            } => {
                let indent = p(indent);
                let width = (width - indent)
                    .max(1)
                    .min(px(max_width.min(810), geometry.dpi));
                let mut height = p(height);
                if let Some(wrap) = wrap {
                    let (text, check) = match wrap {
                        Wrap::Text(text) => (text, false),
                        Wrap::Check(text) => (text, true),
                    };
                    let text_width = if check {
                        let switch = ui::controls::switch_label_width(width, geometry.dpi);
                        if switch == 0 {
                            width - p(28)
                        } else {
                            switch
                        }
                    } else {
                        width
                    };
                    let text_height = wrap_height(self.dc, control, text, text_width, check);
                    if check {
                        let style = GetWindowLongW(control, GWL_STYLE);
                        let multiline = text_height > p(23);
                        if multiline != (style & BS_MULTILINE != 0) {
                            let style =
                                (style & !BS_MULTILINE) | if multiline { BS_MULTILINE } else { 0 };
                            SetWindowLongW(control, GWL_STYLE, style);
                        }
                    }
                    height = height.max(text_height + p(if check { 10 } else { 3 }));
                }
                self.y += height + p(gap);
                [left + indent, y, width, height]
            }
            Slot::FieldLabel { width: tail, text } => {
                if self.paired() {
                    let max_width = width - self.field(tail).1 - p(12);
                    [left, y + p(15), max_width.max(1), p(25)]
                } else {
                    let height = p(22).max(wrap_height(self.dc, control, text, width, true) + p(3));
                    self.y += height + p(4);
                    [left, y, width, height]
                }
            }
            Slot::Field { width, drop_height } => {
                let (x, width) = self.field(width);
                let top_gap = if self.paired() { p(7) } else { 0 };
                self.y += top_gap + p(42);
                [x, y + top_gap, width, p(drop_height)]
            }
            Slot::Buttons { index, widths } => {
                let gap = p(8);
                let widths = widths.map(p);
                let inline = width >= widths[0] + widths[1] + gap;
                let x = if inline && index == 1 {
                    left + widths[0] + gap
                } else {
                    left
                };
                if !inline || index == 1 {
                    self.y += p(44);
                }
                [x, y, widths[index].min(width), p(35)]
            }
            Slot::Expanding {
                minimum,
                footer,
                gap,
                grow_when_stacked,
            } => {
                let minimum = p(minimum);
                let list = placement.id == COMMANDS;
                let stacked_buttons = list && width < 2 * p(158) + p(8);
                let footer = p(footer + if stacked_buttons { 44 } else { 0 });
                let mut height = if grow_when_stacked {
                    minimum.max(geometry.client.bottom - y - footer)
                } else {
                    minimum
                };
                if list {
                    let row = SendMessageW(control, LB_GETITEMHEIGHT, 0, 0) as i32;
                    if row > 0 {
                        let border = p(2);
                        height = minimum.max((height - border) / row * row + border);
                    }
                }
                self.y += height + p(gap);
                [left, y, width, height]
            }
            _ => unreachable!(),
        }
    }
}

pub(super) unsafe fn resize_controls(hwnd: HWND, controls: &[Placement]) {
    let mut client = RECT::default();
    if GetClientRect(hwnd, &mut client) == 0 || client.right == 0 || client.bottom == 0 {
        return;
    }
    let page = controls.iter().find_map(|placement| {
        if !matches!(placement.slot, Slot::Title) {
            return None;
        }
        let control = GetDlgItem(hwnd, i32::from(placement.id));
        placement.page.filter(|_| visible_style(control))
    });
    let editing = visible_style(GetDlgItem(hwnd, SAVE_CHANGES.into()));
    let geometry = Geometry::new(client, GetDpiForWindow(hwnd), editing);
    let p = |dip| px(dip, geometry.dpi);
    let high = Theme::for_window(hwnd).high;
    let show_segments = geometry.main_width >= p(264) && !high;
    let dc = GetDC(hwnd);
    let mut body = Body {
        geometry: &geometry,
        left: geometry.main_x,
        width: geometry.main_width,
        y: geometry.header_height + p(4),
        dc,
    };
    let mut cards: Vec<[i32; 4]> = Vec::with_capacity(5);
    let mut open_card = None;
    let mut windows = Vec::with_capacity(controls.len());
    for placement in controls {
        if matches!(placement.slot, Slot::PageScroll)
            || (placement.page.is_some() && placement.page != page)
        {
            continue;
        }
        let control = GetDlgItem(hwnd, i32::from(placement.id));
        if control.is_null() {
            continue;
        }
        if let Some((mut bounds, show)) = geometry.header(placement.slot) {
            if matches!(placement.slot, Slot::Results) {
                bounds[3] = results_height(control, bounds[3], geometry.dpi);
            }
            if !matches!(placement.slot, Slot::Results | Slot::Empty)
                && visible_style(control) != show
            {
                ShowWindow(control, if show { SW_SHOWNA } else { SW_HIDE });
            }
            windows.push((control, bounds, true));
            continue;
        }
        if placement.page == Some(Page::Appearance) {
            let should_show = match placement.slot {
                Slot::ThemeTile(_) | Slot::ModeLabel | Slot::ModeNote => show_segments,
                Slot::Field { .. } | Slot::FieldLabel { .. } if placement.card == Some(0) => {
                    !show_segments
                }
                Slot::AccentPreset(_) | Slot::Preview => !high && geometry.main_width >= p(214),
                _ => true,
            };
            if visible_style(control) != should_show {
                ShowWindow(control, if should_show { SW_SHOWNA } else { SW_HIDE });
            }
            if !should_show {
                continue;
            }
        }
        if let Some(card) = placement.card {
            if open_card != Some(card) {
                if let Some(previous) = cards.last_mut() {
                    previous[3] = body.y + p(12);
                    body.y = previous[3] + p(22);
                }
                open_card = Some(card);
                let heading = matches!(placement.slot, Slot::Section);
                let y = body.y + if heading { p(32) } else { 0 };
                let left = geometry.main_x;
                let width = geometry.main_width;
                cards.push([left, y, left + width, y]);
                let pad = p(if width >= p(410) { 24 } else { 14 }).min((width - 1) / 2);
                body.left = left + pad;
                body.width = width - 2 * pad;
                body.y = y + p(15);
            }
        }
        let bounds = body.position(placement, control);
        windows.push((control, bounds, false));
    }
    if !dc.is_null() {
        ReleaseDC(hwnd, dc);
    }
    let mut content_bottom = body.y;
    if let Some(last) = cards.last_mut() {
        last[3] = body.y + p(12);
        content_bottom = last[3];
    }
    let scrollbar = page_scrollbar(hwnd);
    let overflow = content_bottom > client.bottom;
    let mut range = scroll_info(SIF_RANGE | SIF_PAGE | SIF_POS);
    range.nMax = if overflow {
        content_bottom + p(16) - 1
    } else {
        client.bottom - 1
    };
    range.nPage = client.bottom as u32;
    range.nPos = GetScrollPos(scrollbar, SB_CTL);
    let offset = SetScrollInfo(scrollbar, SB_CTL, &range, 0);

    let flags = SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER;
    let bar_width = px(14, geometry.dpi).min(client.right);
    SetWindowPos(
        scrollbar,
        null_mut(),
        client.right - bar_width,
        0,
        bar_width,
        client.bottom,
        flags
            | if overflow {
                SWP_SHOWWINDOW
            } else {
                SWP_HIDEWINDOW
            },
    );
    if overflow {
        windows_sys::Win32::Graphics::Gdi::InvalidateRect(scrollbar, std::ptr::null(), 1);
    }
    let mut batch = BeginDeferWindowPos(windows.len() as i32);
    if !batch.is_null() {
        for &(control, [x, y, width, height], fixed) in &windows {
            batch = DeferWindowPos(
                batch,
                control,
                null_mut(),
                x,
                if fixed { y } else { y - offset },
                width,
                height,
                flags,
            );
            if batch.is_null() {
                break;
            }
        }
    }
    if batch.is_null() || EndDeferWindowPos(batch) == 0 {
        for (control, [x, y, width, height], fixed) in windows {
            SetWindowPos(
                control,
                null_mut(),
                x,
                if fixed { y } else { y - offset },
                width,
                height,
                flags,
            );
        }
    }
    for card in &mut cards {
        card[1] -= offset;
        card[3] -= offset;
    }
    let gutter = Some([0, 0, client.right, client.bottom]);
    visual::set_cards(hwnd, gutter, cards);
}

unsafe fn visible_style(hwnd: HWND) -> bool {
    GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_VISIBLE != 0
}

unsafe fn page_scrollbar(hwnd: HWND) -> HWND {
    GetDlgItem(hwnd, i32::from(PAGE_SCROLLBAR))
}

fn scroll_info(mask: SCROLLINFO_MASK) -> SCROLLINFO {
    SCROLLINFO {
        cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
        fMask: mask,
        ..SCROLLINFO::default()
    }
}

pub(super) unsafe fn reset_scroll(hwnd: HWND) {
    let info = scroll_info(SIF_POS);
    SetScrollInfo(page_scrollbar(hwnd), SB_CTL, &info, 0);
}

unsafe fn scroll_to(hwnd: HWND, controls: &[Placement], requested: i32) {
    let mut info = scroll_info(SIF_POS);
    info.nPos = requested;
    let scrollbar = page_scrollbar(hwnd);
    let previous = GetScrollPos(scrollbar, SB_CTL);
    if SetScrollInfo(scrollbar, SB_CTL, &info, 0) != previous {
        resize_controls(hwnd, controls);
    }
}

pub(super) unsafe fn scroll(hwnd: HWND, controls: &[Placement], wparam: WPARAM) {
    let mut info = scroll_info(SIF_ALL);
    if GetScrollInfo(page_scrollbar(hwnd), SB_CTL, &mut info) == 0 {
        return;
    }
    let line = px(40, GetDpiForWindow(hwnd));
    let next = match (wparam & 0xffff) as i32 {
        SB_LINEUP => info.nPos.saturating_sub(line),
        SB_LINEDOWN => info.nPos.saturating_add(line),
        SB_PAGEUP => info.nPos.saturating_sub(info.nPage as i32),
        SB_PAGEDOWN => info.nPos.saturating_add(info.nPage as i32),
        SB_THUMBPOSITION if info.nMax <= i32::from(u16::MAX) => (wparam >> 16) as u16 as i32,
        SB_THUMBPOSITION | SB_THUMBTRACK => info.nTrackPos,
        SB_TOP => info.nMin,
        SB_BOTTOM => info.nMax,
        _ => return,
    };
    scroll_to(hwnd, controls, next);
}

pub(super) unsafe fn wheel(hwnd: HWND, controls: &[Placement], wparam: WPARAM) {
    let delta = ((wparam >> 16) as i16) as i32;
    let mut lines = 3u32;
    SystemParametersInfoW(
        SPI_GETWHEELSCROLLLINES,
        0,
        (&mut lines as *mut u32).cast(),
        0,
    );
    let step = if lines == u32::MAX {
        let mut rect = RECT::default();
        GetClientRect(hwnd, &mut rect);
        rect.bottom
    } else {
        px(22, GetDpiForWindow(hwnd)) * lines.min(100) as i32
    };
    let next = GetScrollPos(page_scrollbar(hwnd), SB_CTL).saturating_sub(delta * step / 120);
    scroll_to(hwnd, controls, next);
}

pub(super) unsafe fn reveal_control(hwnd: HWND, controls: &[Placement], id: u16) {
    let control = GetDlgItem(hwnd, i32::from(id));
    let mut client = RECT::default();
    let mut bounds = RECT::default();
    if matches!(id, SEARCH_RESULTS | PAGE_SCROLLBAR)
        || GetClientRect(hwnd, &mut client) == 0
        || GetWindowRect(control, &mut bounds) == 0
    {
        return;
    }
    MapWindowPoints(
        null_mut(),
        hwnd,
        (&mut bounds as *mut RECT).cast::<POINT>(),
        2,
    );
    if !controls
        .iter()
        .any(|item| item.id == id && item.page.is_some())
    {
        return;
    }
    let dpi = GetDpiForWindow(hwnd);
    let pad = px(8, dpi);
    let header = Geometry::new(
        client,
        dpi,
        visible_style(GetDlgItem(hwnd, SAVE_CHANGES.into())),
    )
    .header_height;
    let offset = if bounds.top < header || bounds.bottom - bounds.top > client.bottom - header {
        bounds.top - header - pad
    } else if bounds.bottom > client.bottom {
        bounds.bottom - client.bottom + pad
    } else {
        return;
    };
    let next = GetScrollPos(page_scrollbar(hwnd), SB_CTL).saturating_add(offset);
    scroll_to(hwnd, controls, next);
}
