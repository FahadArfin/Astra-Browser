//! Guided setup keeps all edits in memory until Finish. No login credentials
//! enter native controls. Provider sign-in happens in an ordinary HTTPS tab.
use super::*;

type Combo<'a> = (
    u16,
    &'static str,
    &'a str,
    &'static [(&'static str, &'static str)],
);
pub struct Draft {
    pub settings: Settings,
    pub import: bool,
    pub google: bool,
    pub microsoft: bool,
    pub reading: bool,
    step: usize,
    edit: bool,
    heading: HeadingFont,
}
const NEXT: u16 = 1;
const BACK_STEP: u16 = 3;
const NAME: u16 = 200;
const SITE: u16 = 300;
const HEADINGS: [&str; 4] = [
    "Your local profile",
    "Make Astra yours",
    "Choose your shortcuts",
    "Extensions and protection",
];
const NOTES:[&str;4]=[
"Each profile keeps its own bookmarks, history and settings on this PC. Import is a one-time copy. Signing in to a site does not sync Astra.",
"These defaults apply to this profile. You can change them any time in Settings.",
"Choose the sites shown on new tabs. Change them later in Settings → Appearance → Choose home shortcuts.",
"Built-in protection works without extensions. Reading Time is optional and requires permission to read articles on websites.",
];

impl Draft {
    fn new(settings: &Settings) -> Self {
        Self {
            settings: settings.clone(),
            import: false,
            google: false,
            microsoft: false,
            reading: false,
            step: 0,
            edit: false,
            heading: HeadingFont::default(),
        }
    }
    fn choices(&self) -> Vec<(u16, &str, bool)> {
        match self.step {
            0 => vec![
                (
                    210,
                    "Import bookmarks, history or tabs from Edge or Chrome",
                    self.import,
                ),
                (211, "Open Google sign-in after setup", self.google),
                (212, "Open Microsoft sign-in after setup", self.microsoft),
            ],
            1 => vec![
                (213, "Use vertical tabs", self.settings.vertical),
                (214, "Restore my previous session", self.settings.restore),
            ],
            2 => (0..ui::home::COUNT)
                .map(|i| {
                    (
                        SITE + i as u16,
                        ui::home::site(i).unwrap().0,
                        self.settings.home_sites & (1 << i) != 0,
                    )
                })
                .collect(),
            _ => vec![
                (
                    215,
                    "Block ads   ·   Built into Astra",
                    self.settings.block_ads,
                ),
                (
                    216,
                    "Block known trackers",
                    self.settings.block_known_trackers,
                ),
                (
                    217,
                    "Enable third-party extension support",
                    self.settings.extensions,
                ),
                (
                    218,
                    "Add Astra Reading Time   ·   Show minutes above articles",
                    self.reading,
                ),
            ],
        }
    }
    fn combos(&self) -> [Combo<'_>; 3] {
        [
            (
                220,
                "Browser theme",
                &self.settings.theme,
                crate::settings::THEMES,
            ),
            (
                221,
                "New tab background",
                &self.settings.new_tab_background,
                crate::settings::BACKGROUNDS,
            ),
            (
                222,
                "Search engine",
                &self.settings.search,
                crate::settings::SEARCH_ENGINES,
            ),
        ]
    }
    fn show(&mut self, owner: HWND) -> isize {
        let title = if self.edit {
            "Home shortcuts".into()
        } else {
            format!("Set up Astra   ·   {} of 4", self.step + 1)
        };
        let mut t = dialog::Template::with_point_size(&title, 346, 262, 10);
        if !self.edit {
            t.add(
                STATIC,
                204,
                SS_NOPREFIX,
                0,
                [283, 15, 50, 14],
                &format!("{}  /  4", self.step + 1),
            );
        }
        t.add(
            STATIC,
            HEADING,
            SS_NOPREFIX,
            0,
            [16, 10, 256, 21],
            HEADINGS[self.step],
        );
        t.add(
            STATIC,
            201,
            SS_NOPREFIX,
            0,
            [16, 35, 314, 34],
            NOTES[self.step],
        );
        if self.step == 0 {
            t.add(STATIC, 202, 0, 0, [16, 73, 310, 13], "Profile display name");
            t.add(
                EDIT,
                NAME,
                WS_TABSTOP | ES_AUTOHSCROLL as u32,
                WS_EX_CLIENTEDGE,
                [16, 89, 314, 20],
                &self.settings.profile_label,
            );
        }
        if self.step == 1 {
            for (i, (id, label, _, _)) in self.combos().iter().enumerate() {
                let y = 64 + i as u16 * 29;
                t.add(STATIC, *id + 20, 0, 0, [16, y + 3, 143, 15], label);
                t.add(
                    0x85,
                    *id,
                    WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWNLIST as u32,
                    0,
                    [161, y, 169, 110],
                    "",
                );
            }
        }
        for (i, (id, label, _)) in self.choices().iter().enumerate() {
            let i = i as u16;
            let bounds = match self.step {
                0 => [16, 120 + 26 * i, 314, 20],
                1 => [16, 156 + 25 * i, 314, 20],
                2 => [16 + (i % 3) * 106, 70 + (i / 3) * 24, 103, 20],
                _ => [16, 72 + 26 * i, 314, 20],
            };
            t.add(
                BUTTON,
                *id,
                WS_TABSTOP | BS_AUTOCHECKBOX as u32,
                0,
                bounds,
                label,
            );
        }
        if self.step == 3 {
            t.add(STATIC,203,SS_NOPREFIX,0,[16,181,314,36],"Reading Time enables extension support. Review permissions before installing. For more add-ons, use Extensions → Get extensions.");
        }
        t.add(BUTTON, 2, WS_TABSTOP, 0, [16, 228, 68, 21], "Cancel");
        if !self.edit && self.step > 0 {
            t.add(BUTTON, BACK_STEP, WS_TABSTOP, 0, [175, 228, 66, 21], "Back");
        }
        t.add(
            BUTTON,
            NEXT,
            WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
            0,
            [249, 228, 81, 21],
            if self.edit {
                "Save"
            } else if self.step == 3 {
                "Finish"
            } else {
                "Next"
            },
        );
        unsafe { t.show_custom(owner, Some(proc), self as *mut _ as LPARAM) }
    }
    unsafe fn read(&mut self, h: HWND) {
        match self.step {
            0 => {
                let mut s = [0u16; 49];
                let n = GetDlgItemTextW(h, NAME.into(), s.as_mut_ptr(), 49);
                self.settings.profile_label = String::from_utf16_lossy(&s[..n as usize])
                    .trim()
                    .chars()
                    .filter(|c| !c.is_control())
                    .collect();
                self.import = checked(h, 210);
                self.google = checked(h, 211);
                self.microsoft = checked(h, 212);
            }
            1 => {
                let [theme, bg, search] = self.combos().map(|(id, _, _, items)| {
                    let i = SendDlgItemMessageW(h, id.into(), CB_GETCURSEL, 0, 0) as usize;
                    items.get(i).unwrap_or(&items[0]).1.to_string()
                });
                self.settings.theme = theme;
                self.settings.new_tab_background = bg;
                self.settings.search = search;
                self.settings.vertical = checked(h, 213);
                self.settings.restore = checked(h, 214);
            }
            2 => {
                self.settings.home_sites = (0..ui::home::COUNT)
                    .filter(|i| checked(h, SITE + *i as u16))
                    .fold(0, |mask, i| mask | (1 << i))
            }
            _ => {
                self.settings.block_ads = checked(h, 215);
                self.settings.block_known_trackers = checked(h, 216);
                self.reading = checked(h, 218);
                self.settings.extensions = checked(h, 217) || self.reading;
            }
        }
    }
}

unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> isize {
    if m == WM_INITDIALOG {
        SetWindowLongPtrW(h, DWLP_USER, l);
        let d = &*(l as *const Draft);
        for (id, _, on) in d.choices() {
            CheckDlgButton(h, id.into(), on as u32);
        }
        if d.step == 0 {
            SendDlgItemMessageW(h, NAME.into(), EM_SETLIMITTEXT, 48, 0);
        }
        if d.step == 1 {
            for (id, _, value, items) in d.combos() {
                for (label, _) in items {
                    SendDlgItemMessageW(
                        h,
                        id.into(),
                        CB_ADDSTRING,
                        0,
                        wide(label).as_ptr() as isize,
                    );
                }
                SendDlgItemMessageW(
                    h,
                    id.into(),
                    CB_SETCURSEL,
                    items.iter().position(|(_, v)| *v == value).unwrap_or(0),
                    0,
                );
            }
        }
        d.heading.apply(h, &[HEADING], 21);
        ui::controls::install(h);
        ui::controls::set_muted(GetDlgItem(h, 201));
        return 1;
    }
    if m == WM_DPICHANGED {
        if let Some(d) = (GetWindowLongPtrW(h, DWLP_USER) as *const Draft).as_ref() {
            d.heading.apply(h, &[HEADING], 21);
        }
    }
    if m == WM_CLOSE {
        EndDialog(h, 2);
        return 1;
    }
    if m == WM_COMMAND {
        let id = w as u16;
        if w >> 16 == BN_CLICKED as usize {
            match id {
                218 if checked(h, 218) => {
                    CheckDlgButton(h, 217, 1);
                }
                217 if !checked(h, 217) => {
                    CheckDlgButton(h, 218, 0);
                }
                _ => {}
            }
        }
        if matches!(id, NEXT | BACK_STEP | 2) {
            if id != 2 {
                if let Some(d) = (GetWindowLongPtrW(h, DWLP_USER) as *mut Draft).as_mut() {
                    d.read(h);
                }
            }
            EndDialog(h, id as isize);
            return 1;
        }
    }
    0
}
pub(super) fn run(owner: HWND, settings: &Settings, name: &str) -> Option<Box<Draft>> {
    let mut d = Box::new(Draft::new(settings));
    if d.settings.profile_label.is_empty() {
        d.settings.profile_label = name.into();
    }
    loop {
        match d.show(owner) {
            1 if d.step == 3 => return Some(d),
            1 => d.step += 1,
            3 if d.step > 0 => d.step -= 1,
            _ => return None,
        }
    }
}
pub(crate) fn choose_sites(owner: HWND, settings: &Settings) -> Option<u32> {
    let mut d = Draft::new(settings);
    d.step = 2;
    d.edit = true;
    (d.show(owner) == 1).then_some(d.settings.home_sites)
}
