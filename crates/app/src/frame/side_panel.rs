//! Native, non-modal library controls docked beside the page viewports.
use super::*;
use crate::App;
use model::{navigation, Link, SidePanelSection as Section};
use std::{cmp::Reverse, path::PathBuf};
use storage::Store;

const CLASS: PCWSTR = w!("AstraSidePanel");
const TITLE: usize = 100;
const CLOSE: usize = 101;
const SEARCH: usize = 102;
const LIST: usize = 103;
const EMPTY: usize = 104;
const OPEN: usize = 105;
const MANAGE: usize = 106;
const SAVE: usize = 107;
const FIRST_SECTION: usize = 110;
const LIMIT: usize = 150;
const SECTIONS: [(Section, &str); 4] = [
    (Section::History, "History"),
    (Section::Bookmarks, "Bookmarks"),
    (Section::Downloads, "Downloads"),
    (Section::ReadingList, "Reading list"),
];

#[derive(Clone, Copy)]
pub(crate) enum Command {
    Choose(Section),
    Close,
    Filter,
    Open,
    Manage,
    Save,
}

#[derive(Clone, PartialEq, Eq)]
enum Target {
    Page(String),
    File(PathBuf),
}

#[derive(PartialEq, Eq)]
struct Row {
    text: String,
    target: Target,
}

#[derive(Default)]
pub(super) struct Panel {
    hwnd: Cell<HWND>,
    section: Cell<Section>,
    dirty: Cell<bool>,
    setting_filter: Cell<bool>,
    layout: Cell<Option<(RECT, u32)>>,
    library_sizes: Cell<(usize, usize)>,
    rows: RefCell<Vec<Row>>,
}

pub(super) fn class() -> WNDCLASSEXW {
    unsafe {
        WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(window_proc),
            hInstance: GetModuleHandleW(null()),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: GetSysColorBrush(COLOR_WINDOW),
            lpszClassName: CLASS,
            ..Default::default()
        }
    }
}

impl Panel {
    pub(super) fn prepare(&self, parent: HWND, section: Section) -> Result<(), String> {
        let first = self.hwnd.get().is_null();
        if first {
            let hwnd = unsafe { create(parent)? };
            self.hwnd.set(hwnd);
        }
        if self.section.replace(section) != section || first {
            self.dirty.set(true);
            self.setting_filter.set(true);
            unsafe {
                let hwnd = self.hwnd.get();
                for (index, (candidate, _)) in SECTIONS.iter().enumerate() {
                    SendMessageW(
                        GetDlgItem(hwnd, (FIRST_SECTION + index) as i32),
                        BM_SETCHECK,
                        usize::from(*candidate == section),
                        0,
                    );
                }
                SetWindowTextW(GetDlgItem(hwnd, SEARCH as i32), w!(""));
                SetWindowTextW(
                    GetDlgItem(hwnd, LIST as i32),
                    wide(section_name(section)).as_ptr(),
                );
                SetWindowTextW(
                    GetDlgItem(hwnd, OPEN as i32),
                    if section == Section::Downloads {
                        w!("Show in folder")
                    } else {
                        w!("Open")
                    },
                );
                ShowWindow(
                    GetDlgItem(hwnd, SAVE as i32),
                    if section == Section::ReadingList {
                        SW_SHOWNA
                    } else {
                        SW_HIDE
                    },
                );
                if let Some((bounds, dpi)) = self.layout.get() {
                    layout_children(
                        hwnd,
                        bounds.right - bounds.left,
                        bounds.bottom - bounds.top,
                        dpi,
                    );
                }
                InvalidateRect(hwnd, null(), 1);
            }
            self.setting_filter.set(false);
        }
        Ok(())
    }

    pub(super) fn place(&self, parent: HWND, bounds: Option<RECT>, dpi: u32) {
        let hwnd = self.hwnd.get();
        if hwnd.is_null() {
            return;
        }
        let mut client = RECT::default();
        let bounds = bounds.map(|mut bounds| {
            unsafe {
                if IsZoomed(parent) == 0 && GetClientRect(parent, &mut client) != 0 {
                    let gutter = caption::resize_gutter(dpi);
                    bounds.right = bounds.right.min(client.right - gutter);
                    bounds.bottom = bounds.bottom.min(client.bottom - gutter);
                }
            }
            bounds
        });
        let Some(bounds) = bounds else {
            if self.layout.take().is_some() {
                self.dirty.set(true);
                unsafe { ShowWindow(hwnd, SW_HIDE) };
            }
            return;
        };
        let old = self.layout.replace(Some((bounds, dpi)));
        if old.is_some_and(|(old, scale)| same_rect(old, bounds) && scale == dpi) {
            return;
        }
        unsafe {
            place_window_rect(hwnd, bounds, NO_REORDER | SWP_SHOWWINDOW);
            if old.is_some_and(|(_, scale)| scale != dpi) {
                SendMessageW(
                    hwnd,
                    WM_DPICHANGED,
                    (dpi | (dpi << 16)) as usize,
                    std::ptr::from_ref(&bounds) as LPARAM,
                );
            }
            layout_children(
                hwnd,
                bounds.right - bounds.left,
                bounds.bottom - bounds.top,
                dpi,
            );
        }
    }

    pub(super) fn refresh_theme(&self) {
        let hwnd = self.hwnd.get();
        if !hwnd.is_null() {
            unsafe { SendMessageW(hwnd, WM_THEMECHANGED, 0, 0) };
        }
    }

    pub(super) fn visible(&self) -> bool {
        self.layout.get().is_some()
            && unsafe {
                let hwnd = self.hwnd.get();
                IsWindowVisible(hwnd) != 0 && IsIconic(GetParent(hwnd)) == 0
            }
    }

    fn owns(&self, child: HWND) -> bool {
        let hwnd = self.hwnd.get();
        !hwnd.is_null() && (child == hwnd || unsafe { IsChild(hwnd, child) != 0 })
    }

    fn focus(&self, child: usize) {
        if self.visible() {
            unsafe { SetFocus(GetDlgItem(self.hwnd.get(), child as i32)) };
        }
    }

    fn selected_index(&self) -> Option<usize> {
        unsafe {
            let index = SendMessageW(GetDlgItem(self.hwnd.get(), LIST as i32), LB_GETCURSEL, 0, 0);
            usize::try_from(index).ok()
        }
    }

    fn selected(&self) -> Option<Target> {
        let index = self.selected_index()?;
        self.rows.borrow().get(index).map(|row| row.target.clone())
    }

    fn refresh(&self, history: &[Link], bookmarks: &[Link], store: Option<&Store>, tick: bool) {
        if !self.visible() {
            return;
        }
        let section = self.section.get();
        match (section, tick) {
            (Section::Downloads, true) => self.dirty.set(true),
            (_, true) => return,
            _ => {}
        }
        let sizes = (history.len(), bookmarks.len());
        let (old_history, old_bookmarks) = self.library_sizes.replace(sizes);
        let resized = match section {
            Section::History => old_history != sizes.0,
            Section::Bookmarks => old_bookmarks != sizes.1,
            _ => false,
        };
        if !self.dirty.replace(false) && !resized {
            return;
        }
        let hwnd = self.hwnd.get();
        let search = unsafe { GetDlgItem(hwnd, SEARCH as i32) };
        let query = String::from_utf16_lossy(&window_text(search))
            .trim()
            .to_lowercase();
        let matches = |value: &str| query.is_empty() || value.to_lowercase().contains(&query);
        let rows = match section {
            Section::History | Section::Bookmarks => {
                let mut links: Vec<_> = if section == Section::History {
                    history
                } else {
                    bookmarks
                }
                .iter()
                .enumerate()
                .filter(|(_, link)| {
                    matches(&link.title)
                        || matches(&link.url)
                        || (!link.folder.is_empty() && matches(&link.folder))
                })
                .collect();
                let newest = |(index, link): &(usize, &Link)| Reverse((link.timestamp, *index));
                if links.len() > LIMIT {
                    links.select_nth_unstable_by_key(LIMIT, newest);
                    links.truncate(LIMIT);
                }
                links.sort_unstable_by_key(newest);
                Ok(links
                    .into_iter()
                    .filter_map(|(_, link)| page_row(&link.title, &link.url))
                    .collect())
            }
            Section::Downloads => Ok(engine::downloads::recent_files()
                .into_iter()
                .filter_map(|file| {
                    let text = label(&file.file_name()?.to_string_lossy());
                    matches(&text).then_some(Row {
                        text,
                        target: Target::File(file),
                    })
                })
                .take(LIMIT)
                .collect()),
            Section::ReadingList => store
                .ok_or_else(|| "The reading list is unavailable.".into())
                .and_then(Store::reading_list)
                .map(|items| {
                    items
                        .into_iter()
                        .filter(|item| matches(&item.title) || matches(&item.url))
                        .filter_map(|item| {
                            let mut row = page_row(&item.title, &item.url)?;
                            if item.read {
                                row.text.push_str("  ·  Read");
                            }
                            Some(row)
                        })
                        .take(LIMIT)
                        .collect()
                }),
        };
        match rows {
            Ok(rows) => self.replace_rows(rows, section, !query.is_empty()),
            Err(error) => {
                self.replace_rows(Vec::new(), section, false);
                unsafe { SetWindowTextW(GetDlgItem(hwnd, EMPTY as i32), wide(&error).as_ptr()) };
            }
        }
    }

    fn replace_rows(&self, rows: Vec<Row>, section: Section, filtered: bool) {
        let hwnd = self.hwnd.get();
        let list = unsafe { GetDlgItem(hwnd, LIST as i32) };
        let empty = unsafe { GetDlgItem(hwnd, EMPTY as i32) };
        let open = unsafe { GetDlgItem(hwnd, OPEN as i32) };
        let selected = self.selected();
        if *self.rows.borrow() != rows {
            let top = unsafe { SendMessageW(list, LB_GETTOPINDEX, 0, 0) }.max(0) as usize;
            unsafe {
                SendMessageW(list, WM_SETREDRAW, 0, 0);
                SendMessageW(list, LB_RESETCONTENT, 0, 0);
            }
            let mut inserted = Vec::with_capacity(rows.len());
            for row in rows {
                if unsafe {
                    SendMessageW(list, LB_ADDSTRING, 0, wide(&row.text).as_ptr() as LPARAM)
                } >= 0
                {
                    inserted.push(row);
                }
            }
            let top = top.min(inserted.len().saturating_sub(1));
            let selected =
                selected.and_then(|target| inserted.iter().position(|row| row.target == target));
            self.rows.replace(inserted);
            unsafe {
                SendMessageW(list, LB_SETTOPINDEX, top, 0);
                if let Some(index) = selected {
                    SendMessageW(list, LB_SETCURSEL, index, 0);
                }
                SendMessageW(list, WM_SETREDRAW, 1, 0);
                InvalidateRect(list, null(), 1);
            }
        }
        let is_empty = self.rows.borrow().is_empty();
        let message = if filtered {
            "No matching results."
        } else {
            match section {
                Section::History => "No browsing history yet.",
                Section::Bookmarks => "No bookmarks yet.",
                Section::Downloads => "No completed downloads in this session.",
                Section::ReadingList => "No pages saved for later.",
            }
        };
        unsafe {
            if is_empty && GetFocus() == list {
                SetFocus(GetDlgItem(hwnd, SEARCH as i32));
            }
            ShowWindow(list, if is_empty { SW_HIDE } else { SW_SHOWNA });
            ShowWindow(empty, if is_empty { SW_SHOWNA } else { SW_HIDE });
            EnableWindow(
                open,
                i32::from(!is_empty && self.selected_index().is_some()),
            );
            SetWindowTextW(empty, wide(message).as_ptr());
        }
    }
}

fn section_name(section: Section) -> &'static str {
    SECTIONS
        .iter()
        .find(|(item, _)| *item == section)
        .map_or("Library", |(_, name)| name)
}

fn page_row(title: &str, url: &str) -> Option<Row> {
    let url = navigation::storable_url(url)?;
    let title = label(title.trim());
    let text = if title.is_empty() {
        label(url.as_str())
    } else {
        format!("{title}  ·  {}", label(&navigation::origin(url.as_str())))
    };
    Some(Row {
        text,
        target: Target::Page(url.into()),
    })
}

unsafe fn create(parent: HWND) -> Result<HWND, String> {
    let instance = GetModuleHandleW(null());
    let hwnd = CreateWindowExW(
        WS_EX_CONTROLPARENT,
        CLASS,
        w!("Side panel"),
        WS_CHILD | WS_CLIPCHILDREN,
        0,
        0,
        0,
        0,
        parent,
        null_mut(),
        instance,
        null(),
    );
    if hwnd.is_null() {
        return Err("Windows could not create the side panel.".into());
    }
    let child = |id, class, name: &str, style| {
        CreateWindowExW(
            0,
            class,
            wide(name).as_ptr(),
            WS_CHILD | style,
            0,
            0,
            0,
            0,
            hwnd,
            std::ptr::without_provenance_mut(id),
            instance,
            null(),
        )
    };
    let button = |id, name| child(id, w!("BUTTON"), name, WS_VISIBLE | WS_TABSTOP);
    let children = [
        child(TITLE, w!("STATIC"), "Side panel", WS_VISIBLE),
        button(CLOSE, "Close"),
        child(
            FIRST_SECTION,
            w!("BUTTON"),
            SECTIONS[0].1,
            WS_VISIBLE | WS_GROUP | WS_TABSTOP | BS_AUTORADIOBUTTON as u32,
        ),
        child(
            FIRST_SECTION + 1,
            w!("BUTTON"),
            SECTIONS[1].1,
            WS_VISIBLE | BS_AUTORADIOBUTTON as u32,
        ),
        child(
            FIRST_SECTION + 2,
            w!("BUTTON"),
            SECTIONS[2].1,
            WS_VISIBLE | BS_AUTORADIOBUTTON as u32,
        ),
        child(
            FIRST_SECTION + 3,
            w!("BUTTON"),
            SECTIONS[3].1,
            WS_VISIBLE | BS_AUTORADIOBUTTON as u32,
        ),
        child(
            SEARCH,
            w!("EDIT"),
            "",
            WS_VISIBLE | WS_GROUP | WS_TABSTOP | ES_AUTOHSCROLL as u32,
        ),
        child(
            LIST,
            w!("LISTBOX"),
            "",
            WS_TABSTOP | WS_VSCROLL | LBS_NOTIFY as u32 | LBS_NOINTEGRALHEIGHT as u32,
        ),
        child(EMPTY, w!("STATIC"), "", WS_VISIBLE),
        button(OPEN, "Open"),
        button(MANAGE, "Manage"),
        button(SAVE, "Save page"),
    ];
    if children.iter().any(|child| child.is_null()) {
        DestroyWindow(hwnd);
        return Err("Windows could not create the side panel controls.".into());
    }
    let search = GetDlgItem(hwnd, SEARCH as i32);
    SendMessageW(search, EM_LIMITTEXT, 120, 0);
    SendMessageW(search, EM_SETCUEBANNER, 1, w!("Search") as LPARAM);
    EnableWindow(GetDlgItem(hwnd, OPEN as i32), 0);
    ui::controls::install(hwnd);
    ui::controls::set_muted(GetDlgItem(hwnd, EMPTY as i32));
    Ok(hwnd)
}

unsafe fn layout_children(hwnd: HWND, width: i32, height: i32, dpi: u32) {
    let d = |n| pixels(n, dpi);
    let pad = d(12);
    let gap = d(7);
    let room = width - 2 * pad;
    let half = (room - gap) / 2;
    let row_height = d(28);
    let open_width = (room - gap) / 2;
    let one = (room - 2 * gap) / 3;
    let footer = height - d(40);
    let list_top = d(141);
    let place = |id, x, y, w: i32, h: i32| {
        SetWindowPos(
            GetDlgItem(hwnd, id as i32),
            null_mut(),
            x,
            y,
            w.max(1),
            h.max(1),
            NO_REORDER,
        );
    };
    place(TITLE, pad, d(15), room - d(66), d(22));
    place(CLOSE, width - pad - d(60), d(9), d(60), row_height);
    for index in 0..SECTIONS.len() {
        let x = pad + (index as i32 % 2) * (half + gap);
        let y = d(44) + (index as i32 / 2) * row_height;
        place(FIRST_SECTION + index, x, y, half, row_height);
    }
    place(SEARCH, pad, d(105), room, row_height);
    place(LIST, pad, list_top, room, footer - gap - list_top);
    place(EMPTY, pad, list_top + d(4), room, footer - gap - list_top);
    let reading = IsWindowVisible(GetDlgItem(hwnd, SAVE as i32)) != 0;
    let button_width = if reading { one } else { open_width };
    place(OPEN, pad, footer, button_width, row_height);
    place(
        MANAGE,
        pad + button_width + gap,
        footer,
        button_width,
        row_height,
    );
    place(SAVE, pad + 2 * (one + gap), footer, one, row_height);
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let control = wp & 0xffff;
            let notification = (wp >> 16) as u32;
            if let Some(owner) = host(GetParent(hwnd)) {
                let panel = &owner.side_panel;
                // Native controls can synchronously send a notification during
                // their creation. Route only events from the live child HWND.
                if panel.hwnd.get() == hwnd && lp as HWND == GetDlgItem(hwnd, control as i32) {
                    let command = match (control, notification) {
                        (CLOSE, BN_CLICKED) => Some(Command::Close),
                        (OPEN, BN_CLICKED) | (LIST, LBN_DBLCLK) => Some(Command::Open),
                        (MANAGE, BN_CLICKED) => Some(Command::Manage),
                        (SAVE, BN_CLICKED) => Some(Command::Save),
                        (SEARCH, EN_CHANGE) if !panel.setting_filter.get() => Some(Command::Filter),
                        (LIST, LBN_SELCHANGE) => {
                            EnableWindow(
                                GetDlgItem(hwnd, OPEN as i32),
                                i32::from(panel.selected_index().is_some()),
                            );
                            None
                        }
                        _ if notification == BN_CLICKED => control
                            .checked_sub(FIRST_SECTION)
                            .and_then(|index| SECTIONS.get(index))
                            .map(|(section, _)| Command::Choose(*section)),
                        _ => None,
                    };
                    let wid = owner.view.borrow().as_ref().map(|view| view.window.id);
                    if let (Some(command), Some(wid)) = (command, wid) {
                        queue(Msg::SidePanel(wid, command));
                    }
                }
            }
        }
        WM_DPICHANGED => return 0,
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

impl Frame {
    pub(crate) fn contains_side_panel(&self, child: HWND) -> bool {
        self.host.side_panel.owns(child)
    }

    pub(crate) fn focus_side_panel_search(&self) {
        self.host.side_panel.focus(SEARCH);
    }

    pub(crate) fn refresh_side_panel(
        &self,
        history: &[Link],
        bookmarks: &[Link],
        store: Option<&Store>,
        tick: bool,
    ) {
        self.host
            .side_panel
            .refresh(history, bookmarks, store, tick);
    }

    pub(crate) fn invalidate_side_panel(&self, section: Section) {
        if self.host.side_panel.section.get() == section {
            self.host.side_panel.dirty.set(true);
        }
    }
}

impl App {
    pub(crate) fn side_panel_dialog_message(&self, msg: &MSG) -> bool {
        if !(WM_KEYFIRST..=WM_KEYLAST).contains(&msg.message) {
            return false;
        }
        let Some((&wid, frame)) = self
            .frames
            .iter()
            .find(|(_, frame)| frame.contains_side_panel(msg.hwnd))
        else {
            return false;
        };
        let hwnd = frame.host.side_panel.hwnd.get();
        unsafe {
            if msg.message == WM_KEYDOWN {
                let command = match msg.wParam as u16 {
                    VK_ESCAPE => Some(Command::Close),
                    VK_RETURN if msg.hwnd == GetDlgItem(hwnd, LIST as i32) => Some(Command::Open),
                    _ => None,
                };
                if let Some(command) = command {
                    if msg.lParam & (1 << 30) == 0 {
                        queue(Msg::SidePanel(wid, command));
                    }
                    return true;
                }
            }
            IsDialogMessageW(hwnd, msg) != 0
        }
    }

    pub(crate) fn toggle_side_panel(&mut self, wid: u64) -> Result<(), String> {
        let Some(frame) = self.frames.get(&wid) else {
            return Ok(());
        };
        let Some(window) = self.state.session.window(wid) else {
            return Ok(());
        };
        let command = if window.side_panel.is_some() {
            Command::Close
        } else {
            Command::Choose(frame.host.side_panel.section.get())
        };
        self.side_panel_command(wid, command)
    }

    pub(crate) fn side_panel_command(&mut self, wid: u64, command: Command) -> Result<(), String> {
        if self.profile.private || self.closing.is_some() {
            return Ok(());
        }
        let Some(frame) = self.frames.get(&wid) else {
            return Ok(());
        };
        let Some(window) = self.state.session.window_mut(wid) else {
            return Ok(());
        };
        let hwnd = frame.hwnd;
        let active = window.active;
        let panel = &frame.host.side_panel;
        if let Command::Choose(section) = command {
            if panel.hwnd.get().is_null() {
                panel.prepare(hwnd, section)?;
            }
            let opening = window.side_panel.is_none();
            window.side_panel = Some(section);
            self.dirty = true;
            self.sync()?;
            if opening {
                if let Some(frame) = self.frames.get(&wid) {
                    frame.focus_side_panel_search();
                }
            }
            return Ok(());
        }
        let Some(section) = window.side_panel else {
            return Ok(());
        };
        if !panel.visible() && !matches!(command, Command::Close) {
            return Ok(());
        }
        match command {
            Command::Close => {
                window.side_panel = None;
                self.dirty = true;
                self.sync()?;
                self.focus_view(wid);
            }
            Command::Filter => {
                panel.dirty.set(true);
                frame.refresh_side_panel(
                    &self.state.history,
                    &self.state.bookmarks,
                    self.store.as_ref(),
                    false,
                );
            }
            Command::Open => match panel.selected() {
                Some(Target::Page(url)) if navigation::allowed(&url) => {
                    self.state.session.new_tab(wid, url, true);
                    self.engine_failed = false;
                    self.dirty = true;
                    self.sync()?;
                    self.focus_view(wid);
                }
                Some(Target::File(path))
                    if !crate::actions::downloads::surface::reveal_file(&path) =>
                {
                    return Err("Windows could not show the downloaded file.".into());
                }
                _ => {}
            },
            Command::Manage => {
                let action = match section {
                    Section::History => Action::History,
                    Section::Bookmarks => Action::Bookmarks,
                    Section::Downloads => Action::Downloads,
                    Section::ReadingList => {
                        let selected = crate::library::show_reading_list(
                            hwnd,
                            &mut self.state,
                            wid,
                            self.store.as_ref(),
                        )?;
                        if selected.is_some() {
                            self.dirty = true;
                        }
                        for frame in self.frames.values() {
                            frame.invalidate_side_panel(Section::ReadingList);
                        }
                        return self.sync();
                    }
                };
                return self.action(wid, action, Some(active), None);
            }
            Command::Save => {
                crate::library::save_current_to_reading_list(
                    &self.state,
                    wid,
                    self.store.as_ref(),
                )?;
                for frame in self.frames.values() {
                    frame.invalidate_side_panel(Section::ReadingList);
                }
                self.sync()?;
            }
            Command::Choose(_) => {}
        }
        Ok(())
    }
}
