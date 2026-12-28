use super::*;
use windows_sys::Win32::System::SystemServices::SS_OWNERDRAW;
use windows_sys::Win32::UI::Controls::TCS_FIXEDWIDTH;

pub(super) const BASE_WIDTH: u16 = 384;
pub(super) const BASE_HEIGHT: u16 = 296;

const LEFT: u16 = 12;
const WIDTH: u16 = BASE_WIDTH - 2 * LEFT;
const SECTION_X: u16 = 207;
const SECTION_W: u16 = BASE_WIDTH - SECTION_X - LEFT;
const VALUE_X: u16 = 220;
const VALUE_W: u16 = BASE_WIDTH - VALUE_X - LEFT;
const FOOTER: u16 = 265;

pub(super) const ACCENT_SAMPLE: u16 = 119;
pub(super) const FOOTER_LINE: u16 = 101;

const BUTTON: u16 = 0x80;
const EDIT: u16 = 0x81;
const STATIC: u16 = 0x82;
const LIST: u16 = 0x83;
const COMBO: u16 = 0x85;
const GROUP: u32 = WS_TABSTOP | WS_GROUP;
const CHECK: u32 = WS_TABSTOP | BS_AUTOCHECKBOX as u32;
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
pub(super) enum Resize {
    Fixed,
    Wider,
    Right,
    Larger,
    Bottom,
    BottomWide,
    BottomRight,
}

pub(super) struct Placement {
    pub(super) page: Option<Page>,
    pub(super) id: u16,
    pub(super) bounds: [u16; 4],
    pub(super) resize: Resize,
    pub(super) font: FontRole,
}

impl Placement {
    fn on_resize(&mut self, resize: Resize) {
        self.resize = resize;
    }
}

/// Standard in-memory Win32 dialog. Words document the resource encoding and
/// the finished buffer is repacked to preserve DWORD alignment for User32.
pub(super) struct Template {
    words: Vec<u16>,
    count: u16,
    page: Option<Page>,
    pub(super) controls: Vec<Placement>,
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
                | WS_CLIPCHILDREN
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
            font: FontRole::Body,
        });
        self.controls.last_mut().unwrap()
    }

    fn label(&mut self, title: &str, bounds: [u16; 4]) -> &mut Placement {
        self.control(200 + self.count, STATIC, title, bounds, 0)
    }

    fn button(&mut self, id: u16, title: &str, bounds: [u16; 4]) -> &mut Placement {
        self.control(id, BUTTON, title, bounds, WS_TABSTOP)
    }

    fn checkbox(&mut self, id: u16, title: &str, bounds: [u16; 4]) -> &mut Placement {
        self.control(id, BUTTON, title, bounds, CHECK)
    }

    fn heading(&mut self, title: &str, bounds: [u16; 4]) -> &mut Placement {
        let placement = self.label(title, bounds);
        placement.font = FontRole::Section;
        placement
    }

    fn note(&mut self, title: &str, bounds: [u16; 4]) -> &mut Placement {
        let placement = self.label(title, bounds);
        placement.font = FontRole::Note;
        placement
    }

    fn area(&mut self, id: u16, bounds: [u16; 4]) -> &mut Placement {
        self.control(id, EDIT, "", bounds, AREA)
    }

    fn page(&mut self, page: Page) {
        self.page = Some(page);
        self.label(page.title(), [LEFT, 42, WIDTH, 23]).font = FontRole::Title;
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
    let navigation = form.control(TABS, 0, "", [LEFT, 9, WIDTH, 22], GROUP | TCS_FIXEDWIDTH);
    navigation.font = FontRole::Navigation;
    navigation.on_resize(Resize::Wider);

    form.page(Page::Appearance);
    form.heading("Browser chrome", [LEFT, 75, 180, 13]);
    form.label("Browser &theme", [LEFT, 95, 180, 10]);
    form.control(THEME, COMBO, "", [LEFT, 108, 180, 85], DROPDOWN);
    form.label("&Accent color", [LEFT, 137, 64, 12]);
    form.button(ACCENT, "", [78, 132, 75, 19]);
    form.control(ACCENT_SAMPLE, STATIC, "", [158, 132, 24, 19], SS_OWNERDRAW);
    form.checkbox(MICA, "Use &Mica when available", [LEFT, 155, 180, 17]);

    form.heading("Web pages", [SECTION_X, 75, SECTION_W, 13])
        .on_resize(Resize::Right);
    form.label("&Website appearance", [SECTION_X, 95, SECTION_W, 10])
        .on_resize(Resize::Right);
    form.control(
        PAGE_THEME,
        COMBO,
        "",
        [SECTION_X, 108, SECTION_W, 85],
        DROPDOWN,
    )
    .on_resize(Resize::Right);
    form.label("Default page &zoom", [SECTION_X, 137, 73, 12])
        .on_resize(Resize::Right);
    form.control(DEFAULT_ZOOM, EDIT, "", [SECTION_X + 77, 132, 39, 19], ENTRY)
        .on_resize(Resize::Right);
    form.note("25%–500%", [SECTION_X + 121, 137, SECTION_W - 121, 14])
        .on_resize(Resize::Right);
    form.note(
        "Website appearance applies to this profile. Sites can choose how to respond.",
        [SECTION_X, 155, SECTION_W, 25],
    )
    .on_resize(Resize::Right);

    form.heading("Tabs and toolbar", [LEFT, 185, WIDTH, 13]);
    form.checkbox(VERTICAL, "Show tabs &vertically", [LEFT, 205, 180, 17]);
    form.checkbox(
        COLLAPSED,
        "Start with the vertical tab sidebar collapsed",
        [LEFT + 9, 226, 173, 17],
    );
    form.checkbox(
        COMPACT,
        "Use compact controls",
        [SECTION_X, 205, SECTION_W, 17],
    )
    .on_resize(Resize::Right);
    form.checkbox(
        AUTO_FLOAT_VIDEO,
        "Float playing videos when switching tabs",
        [SECTION_X, 226, SECTION_W, 17],
    )
    .on_resize(Resize::Right);

    form.page(Page::Startup);
    form.heading("On startup", [LEFT, 75, WIDTH, 13]);
    form.checkbox(
        RESTORE,
        "&Restore previous windows and tabs",
        [LEFT, 94, WIDTH, 17],
    );
    form.label("&Home page", [LEFT, 120, WIDTH, 10]);
    form.control(HOME, EDIT, "", [LEFT, 134, WIDTH, 19], ENTRY)
        .on_resize(Resize::Wider);
    form.note(
        "Leave blank to use the browser start page.",
        [LEFT, 158, WIDTH, 15],
    );
    form.heading("Address bar", [LEFT, 182, WIDTH, 13]);
    form.label("&Search engine", [LEFT, 205, 165, 12]);
    form.control(SEARCH, COMBO, "", [VALUE_X, 202, VALUE_W, 108], DROPDOWN)
        .on_resize(Resize::Right);
    form.checkbox(
        HTTPS_ONLY,
        "Require HTTPS for &web pages",
        [LEFT, 225, WIDTH, 17],
    );
    form.note(
        "Upgrade addresses to HTTPS and block insecure links and redirects. Localhost and loopback IP addresses can still use HTTP.",
        [LEFT, 244, WIDTH, 20],
    )
    .on_resize(Resize::Wider);

    form.page(Page::Performance);
    form.heading("Memory management", [LEFT, 75, WIDTH, 13]);
    form.label("Memory &mode", [LEFT, 97, 180, 12]);
    form.control(MODE, COMBO, "", [VALUE_X, 94, VALUE_W, 95], DROPDOWN)
        .on_resize(Resize::Right);
    form.label("&Sleep delay in minutes", [LEFT, 123, 170, 12]);
    form.control(
        SLEEP,
        EDIT,
        "",
        [VALUE_X, 118, 49, 19],
        ENTRY | ES_NUMBER as u32,
    )
    .on_resize(Resize::Right);
    form.note("0 turns off automatic sleep.", [VALUE_X + 56, 121, 86, 20])
        .on_resize(Resize::Right);
    form.label("Memory &target in MB", [LEFT, 147, 170, 12]);
    form.control(
        MEMORY,
        EDIT,
        "",
        [VALUE_X, 142, 49, 19],
        ENTRY | ES_NUMBER as u32,
    )
    .on_resize(Resize::Right);
    form.note("0 uses system pressure only.", [VALUE_X + 56, 145, 86, 20])
        .on_resize(Resize::Right);
    form.checkbox(
        RELEASE_SLEEPERS,
        "Release sleeping tabs under sustained memory pressure",
        [LEFT, 166, WIDTH, 16],
    );
    form.checkbox(TAB_PREVIEWS, "Show tab previews", [LEFT, 186, WIDTH, 16]);
    form.label("Sites that stay a&wake", [LEFT, 208, WIDTH, 10]);
    form.area(EXCLUSIONS, [LEFT, 222, WIDTH, 24])
        .on_resize(Resize::Larger);
    form.note(
        "Enter one hostname or web address per line. Subdomains are included.",
        [LEFT, 250, WIDTH, 13],
    )
    .on_resize(Resize::Bottom);

    form.page(Page::Privacy);
    form.heading("Site protection", [LEFT, 75, WIDTH, 13]);
    form.label("&Tracking prevention", [LEFT, 95, 195, 12]);
    form.control(TRACKING, COMBO, "", [VALUE_X, 92, VALUE_W, 110], DROPDOWN)
        .on_resize(Resize::Right);
    form.checkbox(POPUPS, "&Block unsolicited pop-ups", [LEFT, 114, 195, 17]);
    form.button(
        POPUP_EXCEPTIONS,
        "Pop-up e&xceptions…",
        [VALUE_X, 113, VALUE_W, 18],
    )
    .on_resize(Resize::Right);
    form.checkbox(
        BLOCK_KNOWN_TRACKERS,
        "Block &known tracker hosts",
        [LEFT, 136, 195, 17],
    );
    form.button(
        TRACKER_DETAILS,
        "View tracker &hosts…",
        [VALUE_X, 135, VALUE_W, 18],
    )
    .on_resize(Resize::Right);
    form.label(
        "Tracker &exceptions for the built-in list",
        [LEFT, 158, WIDTH, 10],
    );
    form.area(TRACKER_EXCEPTIONS, [LEFT, 172, WIDTH, 23])
        .on_resize(Resize::Larger);
    form.heading("Data and extensions", [LEFT, 202, WIDTH, 13])
        .on_resize(Resize::Bottom);
    form.button(
        CLEAR_DATA,
        "Save and clear browsing data…",
        [LEFT, 220, 140, 18],
    )
    .on_resize(Resize::Bottom);
    form.button(PRIVACY_DETAILS, "Privacy details…", [160, 220, 95, 18])
        .on_resize(Resize::Bottom);
    form.note(
        "Install extensions from unpacked folders you trust.",
        [169, 204, 203, 13],
    )
    .on_resize(Resize::BottomRight);
    form.checkbox(
        EXTENSIONS,
        "Enable extensions (restart required)",
        [LEFT, 242, 203, 18],
    )
    .on_resize(Resize::Bottom);
    form.button(
        MANAGE_EXTENSIONS,
        "Save and manage extensions…",
        [VALUE_X, 242, VALUE_W, 18],
    )
    .on_resize(Resize::BottomRight);

    form.page(Page::Shortcuts);
    form.note(
        "Select a browser command to change its primary shortcut.",
        [LEFT, 75, WIDTH, 13],
    );
    form.control(
        COMMANDS,
        LIST,
        "",
        [LEFT, 91, WIDTH, 141],
        GROUP
            | WS_BORDER
            | WS_VSCROLL
            | (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT | LBS_OWNERDRAWFIXED | LBS_HASSTRINGS) as u32,
    )
    .on_resize(Resize::Larger);
    form.button(REBIND, "&Change shortcut…", [LEFT, 239, 103, 19])
        .on_resize(Resize::Bottom);
    form.button(DEFAULT_BINDING, "&Restore default", [122, 239, 98, 19])
        .on_resize(Resize::Bottom);

    form.page(Page::Filters);
    form.label("&Blocked hosts", [LEFT, 76, WIDTH, 10]);
    form.area(BLOCKED_HOSTS, [LEFT, 90, WIDTH, 87])
        .on_resize(Resize::Larger);
    form.note(
        "Enter up to 8,192 hostnames or IP addresses, one per line, such as example.com or [::1]. Leave out schemes, ports, paths and wildcards.",
        [LEFT, 183, WIDTH, 20],
    )
    .on_resize(Resize::Bottom);
    form.note(
        "Domain rules include subdomains. IP addresses match exactly. Rules block page resources such as scripts and images. Navigation still works. Clear the list to turn off custom rules.",
        [LEFT, 207, WIDTH, 28],
    )
    .on_resize(Resize::Bottom);
    form.button(
        IMPORT_FILTER_LIST,
        "Import &filter list…",
        [LEFT, 239, 103, 19],
    )
    .on_resize(Resize::Bottom);
    form.note("Simple ABP and uBlock domain rules", [123, 245, 225, 13])
        .on_resize(Resize::Bottom);

    form.page = None;
    form.control(
        FOOTER_LINE,
        STATIC,
        "",
        [LEFT, FOOTER, WIDTH, 1],
        SS_OWNERDRAW,
    )
    .on_resize(Resize::BottomWide);
    form.control(
        IDOK as u16,
        BUTTON,
        "&Save",
        [BASE_WIDTH - 147, FOOTER + 6, 63, 19],
        GROUP | BS_DEFPUSHBUTTON as u32,
    )
    .on_resize(Resize::BottomRight);
    form.button(
        IDCANCEL as u16,
        "Ca&ncel",
        [BASE_WIDTH - 75, FOOTER + 6, 63, 19],
    )
    .on_resize(Resize::BottomRight);
    form
}
