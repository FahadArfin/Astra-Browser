use super::navigation::{FIRST_SECTION, SEARCH_EDIT, SEARCH_EMPTY, SEARCH_RESULTS};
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
pub(super) const RAIL_DIVIDER: u16 = 179;

const ACCENT_PICKER_WIDTH: i32 = 99;
const ACCENT_SAMPLE_WIDTH: i32 = 40;
const ACCENT_PRESET_MIN: i32 = 294;
const ACCENT_FIELD_WIDTH: i32 = ACCENT_PICKER_WIDTH + ACCENT_SAMPLE_WIDTH;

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
}

#[derive(Clone, Copy)]
enum Wrap {
    Text(&'static str),
    Check(&'static str),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lane {
    Full,
    Left,
    Right,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Card {
    index: u8,
    lane: Lane,
}

#[derive(Clone, Copy)]
enum Slot {
    RailTitle,
    RailDivider,
    PageScroll,
    Search,
    Results,
    Empty,
    Category(usize),
    Save,
    Reset,
    Status,
    Title(&'static str),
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
        accessory: bool,
    },
    Sample,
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
    card: Option<Card>,
}

/// Build a child dialog resource, keeping all controls in a single native tab order.
pub(super) struct Template {
    words: Vec<u16>,
    count: u16,
    page: Option<Page>,
    card: Option<Card>,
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
        self.control(200 + self.count, STATIC, title, 0, slot)
    }

    fn note(&mut self, title: &'static str) {
        self.control(
            200 + self.count,
            STATIC,
            title,
            SS_NOPREFIX,
            Slot::Row {
                max_width: 620,
                height: 20,
                gap: 10,
                indent: 0,
                wrap: Some(Wrap::Text(title)),
            },
        )
        .font = FontRole::Note;
    }

    fn card(&mut self, lane: Lane) {
        let index = self.card.map_or(0, |previous| previous.index + 1);
        self.card = Some(Card { index, lane });
    }

    fn group(&mut self, lane: Lane, title: &'static str) {
        self.card(lane);
        self.flow_label(title, 27, 8).font = FontRole::Section;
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
                height: 32,
                gap: 4,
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
                accessory: false,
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
                accessory: false,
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
        self.label(page.title(), Slot::Title(page.title())).font = FontRole::Title;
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
    form.label("Settings", Slot::RailTitle).font = FontRole::Section;
    form.control(RAIL_DIVIDER, STATIC, "", SS_OWNERDRAW, Slot::RailDivider);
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
    for (index, (_, title)) in Page::TABS.iter().enumerate() {
        form.control(
            FIRST_SECTION + index as u16,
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
    form.control(SAVE_STATUS, STATIC, "", SS_NOPREFIX, Slot::Status)
        .font = FontRole::Note;

    form.page(Page::Appearance);
    form.group(Lane::Full, "Browser theme");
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
    form.group(Lane::Left, "Browser chrome");
    form.label(
        "&Accent color",
        Slot::FieldLabel {
            width: ACCENT_FIELD_WIDTH,
            text: "&Accent color",
        },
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
    form.control(
        ACCENT,
        BUTTON,
        "",
        PUSH | WS_GROUP,
        Slot::Field {
            width: ACCENT_PICKER_WIDTH,
            drop_height: 35,
            accessory: true,
        },
    );
    form.control(ACCENT_SAMPLE, STATIC, "", SS_OWNERDRAW, Slot::Sample);
    form.checkbox(MICA, "Use &Mica when available", 0);
    form.group(Lane::Left, "Web pages");
    form.combo(PAGE_THEME, "&Website appearance");
    form.note("Websites can choose how to respond to this preference.");
    form.number(DEFAULT_ZOOM, "Default page &zoom", false);
    form.note("Choose a percentage from 25% to 500%.");
    form.group(Lane::Right, "Tabs and toolbar");
    form.checkbox(VERTICAL, "Show tabs &vertically", 0);
    form.checkbox(COLLAPSED, "Start with vertical tabs collapsed", 18);
    form.checkbox(COMPACT, "Use compact controls", 0);
    form.checkbox(AUTO_FLOAT_VIDEO, "Float playing videos on tab switch", 0);
    form.group(Lane::Right, "New tab page");
    form.combo(BACKGROUND, "&Background");
    form.button(super::PREVIEW_BACKGROUND, "Preview in new tab", 174);

    form.page(Page::Startup);
    form.group(Lane::Left, "On startup");
    form.checkbox(RESTORE, "&Restore previous windows and tabs", 0);
    form.text_field(HOME, "&Home page", 35);
    form.note("Leave blank to use the browser start page.");
    form.group(Lane::Right, "Address bar");
    form.combo(SEARCH, "&Search engine");
    form.checkbox(HTTPS_ONLY, "Require HTTPS for &web pages", 0);
    form.note("Upgrade addresses to HTTPS and block insecure links and redirects. Localhost and loopback IP addresses can still use HTTP.");

    form.page(Page::Performance);
    form.group(Lane::Left, "Memory management");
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
    form.group(Lane::Right, "Sites that stay a&wake");
    form.control(EXCLUSIONS, EDIT, "", AREA, Slot::row(i32::MAX, 136, 10));
    form.note("Enter one hostname or web address per line. Subdomains are included.");
    form.group(Lane::Right, "Tabs");
    form.checkbox(TAB_PREVIEWS, "Show tab previews", 0);

    form.page(Page::Privacy);
    form.group(Lane::Left, "Site protection");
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
    form.group(Lane::Right, "Browsing data");
    form.button_pair(
        (CLEAR_DATA, "Save and clear browsing data…", 246),
        (PRIVACY_DETAILS, "Privacy details…", 152),
    );
    form.group(Lane::Right, "Extensions");
    form.checkbox(EXTENSIONS, "Enable extensions (restart required)", 0);
    form.note("Install extensions from unpacked folders you trust.");
    form.button(MANAGE_EXTENSIONS, "Save and manage extensions…", 250);

    form.page(Page::Shortcuts);
    form.card(Lane::Full);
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
    form.group(Lane::Left, "&Blocked hosts");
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
    form.group(Lane::Right, "Rule format");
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
    dpi: u32,
    wide: bool,
    fixed_rail: bool,
    split_cards: bool,
    wider_left_card: bool,
    client: RECT,
    rail_x: i32,
    rail_width: i32,
    columns: usize,
    main_x: i32,
    main_width: i32,
    main_top: i32,
    title_height: i32,
}

impl Geometry {
    fn new(client: RECT, dpi: u32, page: Option<Page>) -> Self {
        let p = |dip| px(dip, dpi);
        let wide = client.right >= p(716);
        let rail_x = p(if wide { 28 } else { 16 });
        let rail_width = if wide {
            p(192)
        } else {
            (client.right - 2 * rail_x).max(1)
        };
        let columns = if wide || rail_width < p(236) {
            1
        } else if rail_width < p(375) {
            2
        } else {
            3
        };
        let rail_bottom = p(106) + Page::TABS.len().div_ceil(columns) as i32 * p(42);
        let work_x = if wide { p(247) } else { 0 };
        let work_width = (client.right - work_x).max(1);
        let margin = p(if wide { 36 } else { 16 });
        let main_width = (work_width - 2 * margin).clamp(1, p(1060));
        Self {
            dpi,
            wide,
            fixed_rail: wide && client.bottom >= rail_bottom + p(8),
            split_cards: main_width >= p(770),
            wider_left_card: page == Some(Page::Filters),
            client,
            rail_x,
            rail_width,
            columns,
            main_x: work_x + (work_width - main_width) / 2,
            main_width,
            main_top: if wide { p(27) } else { rail_bottom + p(14) },
            title_height: p(46),
        }
    }

    fn navigation(&self, slot: Slot) -> Option<[i32; 4]> {
        let p = |dip| px(dip, self.dpi);
        let rect = match slot {
            Slot::RailTitle => [self.rail_x, p(26), self.rail_width, p(40)],
            Slot::RailDivider => [p(246), 0, i32::from(self.wide) * p(1), self.client.bottom],
            Slot::Search => [
                self.rail_x,
                p(68),
                if self.wide {
                    self.rail_width
                } else {
                    self.rail_width.min(p(420))
                },
                p(34),
            ],
            Slot::Results | Slot::Empty => [
                self.rail_x,
                p(106),
                (self.client.right - self.rail_x - p(8)).clamp(1, p(352)),
                if matches!(slot, Slot::Results) {
                    results_limit(self.client.bottom, self.dpi)
                } else {
                    p(46)
                },
            ],
            Slot::Category(index) => {
                let gap = p(6);
                let column_width =
                    (self.rail_width - (self.columns as i32 - 1) * gap) / self.columns as i32;
                [
                    self.rail_x + (index % self.columns) as i32 * (column_width + gap),
                    p(112) + (index / self.columns) as i32 * p(42),
                    column_width,
                    p(37),
                ]
            }
            _ => return None,
        };
        Some(rect)
    }

    fn actions(&self, slot: Slot) -> Option<[i32; 4]> {
        let p = |dip| px(dip, self.dpi);
        let compact = self.main_width < p(252);
        let split = self.main_width < p(188);
        let gap = p(8);
        let inline = self.inline_actions();
        let left = if inline {
            self.main_x + self.main_width - p(250)
        } else {
            self.main_x
        };
        let top = if inline {
            self.main_top + p(2)
        } else {
            self.main_top + self.title_height + p(7)
        };
        let save_width = if compact && !split {
            (self.main_width - gap) / 2
        } else {
            self.main_width.min(p(132))
        };
        let rect = match slot {
            Slot::Save => [left, top, save_width, p(34)],
            Slot::Reset if split => [left, top + p(42), self.main_width.min(p(110)), p(34)],
            Slot::Reset => [
                left + save_width + gap,
                top,
                (self.main_width - save_width - gap).min(p(110)),
                p(34),
            ],
            Slot::Status if inline => [left, top + p(40), p(250), p(20)],
            Slot::Status if self.main_width >= p(428) => {
                [left + p(264), top + p(8), self.main_width - p(264), p(25)]
            }
            Slot::Status => [
                left,
                top + p(if split { 83 } else { 43 }),
                self.main_width,
                p(25),
            ],
            _ => return None,
        };
        Some(rect)
    }

    fn inline_actions(&self) -> bool {
        self.main_width >= px(592, self.dpi)
    }

    fn title_width(&self) -> i32 {
        self.main_width
            - if self.inline_actions() {
                px(268, self.dpi)
            } else {
                0
            }
    }

    fn body_top(&self) -> i32 {
        if self.inline_actions() {
            return self.main_top + self.title_height.max(px(62, self.dpi)) + px(8, self.dpi);
        }
        let offset = if self.main_width >= px(428, self.dpi) {
            63
        } else if self.main_width >= px(188, self.dpi) {
            91
        } else {
            131
        };
        self.main_top + self.title_height + px(offset, self.dpi)
    }

    fn lane(&self, requested: Lane) -> Lane {
        if self.split_cards {
            requested
        } else {
            Lane::Full
        }
    }

    fn card(&self, requested: Lane, tops: [i32; 2]) -> [i32; 4] {
        let lane = self.lane(requested);
        let column_gap = px(26, self.dpi);
        let available = self.main_width - column_gap;
        let left = if self.wider_left_card {
            available * 65 / 100
        } else {
            available / 2
        };
        let (x, y, width) = match lane {
            Lane::Full => (self.main_x, tops[0].max(tops[1]), self.main_width),
            Lane::Left => (self.main_x, tops[0], left),
            Lane::Right => (self.main_x + left + column_gap, tops[1], available - left),
        };
        [x, y, x + width, y]
    }

    fn advance(&self, requested: Lane, bottom: i32, tops: &mut [i32; 2]) {
        let next = bottom + px(16, self.dpi);
        match self.lane(requested) {
            Lane::Full => *tops = [next; 2],
            Lane::Left => tops[0] = next,
            Lane::Right => tops[1] = next,
        }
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
            Slot::Title(_) => [
                left,
                geometry.main_top,
                geometry.title_width(),
                geometry.title_height,
            ],
            Slot::ThemeTile(index) => {
                let gap = p(13);
                let count = CHOICES.len() as i32;
                let available = width - (count - 1) * gap;
                let start = available * index as i32 / count;
                let end = available * (index as i32 + 1) / count;
                let height = p(if width < p(450) { 112 } else { 142 });
                if index + 1 == CHOICES.len() {
                    self.y += height + p(4);
                }
                [left + start + index as i32 * gap, y, end - start, height]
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
                    .min(px(max_width.min(752), geometry.dpi));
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
            Slot::AccentPreset(index) => {
                let step = p(28);
                let start = if self.paired() {
                    left + width - p(ACCENT_FIELD_WIDTH + 7) - step * super::ACCENTS.len() as i32
                } else {
                    left
                };
                [start + index as i32 * step, y, step, p(35)]
            }
            Slot::FieldLabel { width: tail, text } => {
                if self.paired() {
                    let max_width = if tail == ACCENT_FIELD_WIDTH {
                        p(106)
                    } else {
                        width - self.field(tail).1 - p(16)
                    };
                    [left, y + p(8), max_width, p(26)]
                } else {
                    let height = p(22).max(wrap_height(self.dc, control, text, width, true) + p(3));
                    self.y += height + p(3);
                    [left, y, width, height]
                }
            }
            Slot::Field {
                width,
                drop_height,
                accessory,
            } => {
                let extra = if accessory { ACCENT_SAMPLE_WIDTH } else { 0 };
                let (x, width) = self.field(width + extra);
                let x = if accessory && self.width >= p(ACCENT_PRESET_MIN) {
                    left + self.width - width
                } else {
                    x
                };
                self.y += p(43);
                [x, y, (width - p(extra)).max(1), p(drop_height)]
            }
            Slot::Sample => {
                let (x, width) = self.field(ACCENT_FIELD_WIDTH);
                let x = if self.width >= p(ACCENT_PRESET_MIN) {
                    left + self.width - width
                } else {
                    x
                };
                [
                    x + (width - p(34)).max(0),
                    y - p(43),
                    p(34).min(width),
                    p(35),
                ]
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
                let mut height = if geometry.split_cards || grow_when_stacked {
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
    let active_title = controls.iter().find_map(|placement| {
        let Slot::Title(text) = placement.slot else {
            return None;
        };
        let control = GetDlgItem(hwnd, i32::from(placement.id));
        visible_style(control).then_some((placement.page, text, control))
    });
    let page = active_title.and_then(|(page, _, _)| page);
    let appearance = page == Some(Page::Appearance);
    let mut geometry = Geometry::new(client, GetDpiForWindow(hwnd), page);
    let p = |dip| px(dip, geometry.dpi);
    let show_theme_tiles =
        appearance && geometry.main_width >= p(338) && !Theme::for_window(hwnd).high;
    let dc = GetDC(hwnd);
    if let Some((_, text, control)) = active_title {
        geometry.title_height = geometry
            .title_height
            .max(wrap_height(dc, control, text, geometry.title_width(), true) + p(4));
    }
    let mut body = Body {
        geometry: &geometry,
        left: geometry.main_x,
        width: geometry.main_width,
        y: geometry.body_top(),
        dc,
    };
    let mut cards: Vec<[i32; 4]> = Vec::with_capacity(5);
    let mut tops = [geometry.body_top(); 2];
    let mut open_card: Option<Card> = None;
    let mut windows = Vec::with_capacity(controls.len());
    for placement in controls {
        if matches!(placement.slot, Slot::PageScroll) {
            continue;
        }
        let control = GetDlgItem(hwnd, i32::from(placement.id));
        if control.is_null() {
            continue;
        }
        if appearance && matches!(placement.slot, Slot::AccentPreset(_)) {
            let show = body.width >= p(ACCENT_PRESET_MIN) && !Theme::for_window(hwnd).high;
            if visible_style(control) != show {
                ShowWindow(control, if show { SW_SHOWNA } else { SW_HIDE });
            }
        }
        if appearance && placement.card.is_some_and(|card| card.index == 0) {
            let show = match placement.slot {
                Slot::ThemeTile(_) => Some(show_theme_tiles),
                Slot::Field { .. } | Slot::FieldLabel { .. } => Some(!show_theme_tiles),
                _ => None,
            };
            if let Some(show) = show {
                if visible_style(control) != show {
                    ShowWindow(control, if show { SW_SHOWNA } else { SW_HIDE });
                }
            }
        }
        if placement.page.is_some() && !visible_style(control) {
            continue;
        }
        if let Some(card) = placement.card {
            if open_card != Some(card) {
                if let Some(previous) = open_card.replace(card) {
                    let bottom = body.y + p(13);
                    if let Some(bounds) = cards.last_mut() {
                        bounds[3] = bottom;
                    }
                    geometry.advance(previous.lane, bottom, &mut tops);
                }
                let bounds = geometry.card(card.lane, tops);
                cards.push(bounds);
                let width = bounds[2] - bounds[0];
                let pad = p(if width >= p(270) { 18 } else { 12 }).min((width - 1) / 2);
                body.left = bounds[0] + pad;
                body.width = width - 2 * pad;
                body.y = bounds[1] + p(16);
            }
        }
        let (bounds, fixed) = if let Some(mut bounds) = geometry.navigation(placement.slot) {
            if matches!(placement.slot, Slot::Results) {
                bounds[3] = results_height(control, bounds[3], geometry.dpi);
            }
            (
                bounds,
                geometry.fixed_rail || matches!(placement.slot, Slot::RailDivider),
            )
        } else if let Some(bounds) = geometry.actions(placement.slot) {
            (bounds, false)
        } else {
            (body.position(placement, control), false)
        };
        windows.push((control, bounds, fixed));
    }
    if !dc.is_null() {
        ReleaseDC(hwnd, dc);
    }
    let mut content_bottom = body.y;
    if let Some(bounds) = cards.last_mut() {
        bounds[3] = body.y + p(13);
        content_bottom = cards.iter().map(|card| card[3]).max().unwrap_or(body.y);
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
    let bar_width = px(19, geometry.dpi).min(client.right);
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
    let gutter = cards.first().map(|first| {
        [
            if geometry.wide { p(247) } else { 0 },
            (first[1] - p(8)).max(0),
            client.right,
            client.bottom,
        ]
    });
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
    let pad = px(8, GetDpiForWindow(hwnd));
    let offset = if bounds.top < 0 || bounds.bottom - bounds.top > client.bottom {
        bounds.top - pad
    } else if bounds.bottom > client.bottom {
        bounds.bottom - client.bottom + pad
    } else {
        return;
    };
    let next = GetScrollPos(page_scrollbar(hwnd), SB_CTL).saturating_add(offset);
    scroll_to(hwnd, controls, next);
}
