use super::*;
use crate::{queue, Msg};
use model::Action;
use std::cell::Cell;
use ui::theme::Theme;
use windows_sys::Win32::Foundation::{POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::MapWindowPoints;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::DRAWITEMSTRUCT;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, IsWindowEnabled};

const REFRESH_AFTER_DPI: u32 = WM_APP + 1;

pub(super) struct State {
    hwnd: Cell<HWND>,
    wid: Cell<u64>,
    tab: u64,
    page: Cell<Page>,
    focus: Cell<u16>,
    initializing: Cell<bool>,
    last_result: Cell<&'static str>,
    dpi: Cell<u32>,
    theme: Cell<Option<Theme>>,
    placement: Cell<Option<([i32; 4], bool)>>,
    pub(super) editor: RefCell<Editor>,
}

pub(crate) struct Panel(Rc<State>);

impl Panel {
    pub(crate) fn create(
        parent: HWND,
        wid: u64,
        tab: u64,
        settings: &Settings,
        start: StartAt,
    ) -> Result<Self, String> {
        let mut template = layout::layout();
        let words = template.template();
        let panel = Self(Rc::new(State {
            hwnd: Cell::new(null_mut()),
            wid: Cell::new(wid),
            tab,
            page: Cell::new(Page::Appearance),
            focus: Cell::new(navigation::SEARCH_EDIT),
            initializing: Cell::new(true),
            last_result: Cell::new(""),
            dpi: Cell::new(0),
            theme: Cell::new(None),
            placement: Cell::new(None),
            editor: RefCell::new(Editor {
                committed: settings.clone(),
                settings: settings.clone(),
                controls: template.controls.into(),
                fonts: visual::Fonts::default(),
                initial_extensions: settings.extensions,
                custom_colors: [0x00ff_ffff; 16],
                dirty: BTreeSet::new(),
                pending: None,
                repaint: BTreeSet::new(),
                acknowledged: false,
            }),
        }));
        let hwnd = unsafe {
            CreateDialogIndirectParamW(
                GetModuleHandleW(null()),
                words.as_ptr().cast(),
                parent,
                Some(dialog_proc),
                Rc::as_ptr(&panel.0) as LPARAM,
            )
        };
        if !panel.0.live(hwnd) {
            return Err("Windows could not open the Settings tab.".into());
        }
        panel.select(start);
        Ok(panel)
    }

    pub(crate) fn hwnd(&self) -> HWND {
        self.0.hwnd.get()
    }

    pub(crate) fn place(&self, bounds: RECT, visible: bool) {
        let hwnd = self.hwnd();
        if hwnd.is_null() {
            return;
        }
        let rect = [
            bounds.left,
            bounds.top,
            (bounds.right - bounds.left).max(0),
            (bounds.bottom - bounds.top).max(0),
        ];
        let visible = visible && rect[2] != 0 && rect[3] != 0;
        let actual_matches = || unsafe {
            let style_visible = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 & WS_VISIBLE != 0;
            let mut actual = RECT::default();
            if style_visible != visible || GetWindowRect(hwnd, &mut actual) == 0 {
                return false;
            }
            MapWindowPoints(
                null_mut(),
                GetParent(hwnd),
                (&mut actual as *mut RECT).cast::<POINT>(),
                2,
            );
            [
                actual.left,
                actual.top,
                actual.right - actual.left,
                actual.bottom - actual.top,
            ] == rect
        };
        if self.0.placement.get() != Some((rect, visible)) || !actual_matches() {
            let [x, y, width, height] = rect;
            let visibility = if visible {
                SWP_SHOWWINDOW
            } else {
                SWP_HIDEWINDOW
            };
            if unsafe {
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    x,
                    y,
                    width,
                    height,
                    SWP_NOACTIVATE | SWP_NOZORDER | visibility,
                )
            } != 0
            {
                self.0.placement.set(Some((rect, visible)));
            }
        }
        self.refresh();
    }

    pub(crate) fn reparent(&self, parent: HWND, wid: u64) -> bool {
        let hwnd = self.hwnd();
        if hwnd.is_null() || parent.is_null() {
            return false;
        }
        unsafe {
            if GetParent(hwnd) != parent {
                SetParent(hwnd, parent);
            }
            if !self.0.live(hwnd) || GetParent(hwnd) != parent {
                return false;
            }
        }
        self.0.wid.set(wid);
        self.0.placement.set(None);
        self.refresh();
        true
    }

    pub(crate) fn select(&self, start: StartAt) {
        let hwnd = self.hwnd();
        if hwnd.is_null() {
            return;
        }
        let (page, focus) = match start {
            StartAt::Appearance => (Page::Appearance, navigation::SEARCH_EDIT),
            StartAt::Extensions => (Page::Privacy, EXTENSIONS),
        };
        unsafe { self.0.show_page(hwnd, page, Some(focus)) };
    }

    pub(crate) fn focus(&self) {
        let hwnd = self.hwnd();
        if hwnd.is_null() {
            return;
        }
        unsafe {
            let current = GetFocus();
            if current != hwnd && IsChild(hwnd, current) != 0 {
                return;
            }
            self.0.focus_field(hwnd, self.0.focus.get());
        }
    }

    pub(crate) fn focus_search(&self) {
        let hwnd = self.hwnd();
        if !hwnd.is_null() && unsafe { IsWindowVisible(hwnd) } != 0 {
            unsafe {
                self.0.focus_field(hwnd, navigation::SEARCH_EDIT);
                if self.0.live(hwnd) {
                    send(hwnd, navigation::SEARCH_EDIT, EM_SETSEL, 0, -1);
                }
            }
        }
    }

    pub(crate) fn refresh(&self) {
        let hwnd = self.hwnd();
        if hwnd.is_null() {
            return;
        }
        unsafe {
            self.0.refresh_display(hwnd);
            if self.0.live(hwnd) {
                let theme = Theme::for_window(hwnd);
                if self.0.theme.replace(Some(theme)) != Some(theme) {
                    SendMessageW(hwnd, WM_THEMECHANGED, 0, 0);
                    if self.0.live(hwnd) {
                        let controls = self.0.editor.borrow().controls.clone();
                        layout::resize_controls(hwnd, &controls);
                        theme_tiles::refresh(hwnd);
                    }
                }
            }
        }
    }

    pub(crate) fn merge(&self, latest: &Settings, proposed: &Settings) -> Option<Settings> {
        let mut editor = self.0.editor.borrow_mut();
        let fields = editor.pending.take()?;
        editor.acknowledged = true;
        let mut settings = latest.clone();
        merge_settings(&mut settings, proposed, &fields);
        self.0.last_result.set(if fields.is_empty() {
            ""
        } else {
            "Changes saved"
        });
        editor.repaint.extend(fields);
        Some(settings)
    }

    pub(crate) fn sync(&self, settings: &Settings) {
        let hwnd = self.hwnd();
        if hwnd.is_null() {
            return;
        }
        let (changed, initial_extensions) = {
            let mut editor = self.0.editor.borrow_mut();
            if editor.committed == *settings && editor.repaint.is_empty() && !editor.acknowledged {
                return;
            }
            editor.acknowledged = false;
            let mut changed = settings_delta(&editor.committed, settings);
            changed.append(&mut editor.repaint);
            editor.committed.clone_from(settings);
            let mut keep = editor.dirty.clone();
            if let Some(pending) = &editor.pending {
                keep.extend(pending);
            }
            changed.retain(|id| !keep.contains(id));
            let mut next = settings.clone();
            merge_settings(&mut next, &editor.settings, &keep);
            editor.settings = next;
            (changed, editor.initial_extensions)
        };

        unsafe {
            if !changed.is_empty() {
                self.0.without_edits(|| {
                    populate(hwnd, settings, initial_extensions, |id| {
                        changed.contains(&id)
                    });
                });
            }
            if self.0.live(hwnd) {
                self.0.status(hwnd);
                self.0.submit(hwnd, None, true);
            }
        }
        self.refresh();
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        let hwnd = self.hwnd();
        if !hwnd.is_null() {
            unsafe { DestroyWindow(hwnd) };
        }
    }
}

impl State {
    pub(super) fn live(&self, hwnd: HWND) -> bool {
        !hwnd.is_null() && self.hwnd.get() == hwnd
    }

    fn without_edits(&self, change: impl FnOnce()) {
        let previous = self.initializing.replace(true);
        change();
        self.initializing.set(previous);
    }

    unsafe fn status(&self, hwnd: HWND) {
        if !self.live(hwnd) {
            return;
        }
        let (dirty, pending) = {
            let editor = self.editor.borrow();
            (!editor.dirty.is_empty(), editor.pending.is_some())
        };
        let caption = if pending {
            "Saving changes…"
        } else if dirty {
            "Unsaved changes"
        } else {
            self.last_result.get()
        };
        EnableWindow(
            GetDlgItem(hwnd, i32::from(SAVE_CHANGES)),
            (dirty && !pending) as i32,
        );
        EnableWindow(
            GetDlgItem(hwnd, i32::from(RESET_EDITS)),
            (dirty && !pending) as i32,
        );
        if read_text(hwnd, SAVE_STATUS) != caption {
            set_text(hwnd, SAVE_STATUS, caption);
        }
    }

    unsafe fn changed(&self, hwnd: HWND, field: u16) {
        if self.initializing.get() || !self.live(hwnd) {
            return;
        }
        self.editor.borrow_mut().dirty.insert(field);
        self.status(hwnd);
        if LIVE_APPEARANCE.contains(&field) {
            self.submit(hwnd, None, true);
        }
    }

    unsafe fn submit(&self, hwnd: HWND, follow: Option<Action>, appearance_only: bool) {
        let (mut fields, settings) = {
            let editor = self.editor.borrow();
            if editor.pending.is_some() {
                return;
            }
            (editor.dirty.clone(), editor.settings.clone())
        };
        if appearance_only {
            fields.retain(|field| LIVE_APPEARANCE.contains(field));
        }
        if fields.is_empty() && follow.is_none() {
            return;
        }
        match read_settings(hwnd, settings, &fields) {
            Ok(settings) => {
                {
                    let mut editor = self.editor.borrow_mut();
                    editor.dirty.retain(|id| !fields.contains(id));
                    editor.pending = Some(fields);
                }
                self.status(hwnd);
                queue(Msg::SettingsApply(
                    self.wid.get(),
                    self.tab,
                    Box::new(settings),
                    follow,
                ));
            }
            Err((page, field, message)) => {
                self.show_page(hwnd, page, Some(field));
                if self.live(hwnd) {
                    dialog::info(hwnd, "Check your settings", &message);
                }
                if self.live(hwnd) {
                    self.focus_field(hwnd, field);
                }
            }
        }
    }

    unsafe fn reset(&self, hwnd: HWND) {
        let (fields, settings, initial_extensions) = {
            let mut editor = self.editor.borrow_mut();
            if editor.pending.is_some() {
                return;
            }
            let fields = std::mem::take(&mut editor.dirty);
            editor.settings = editor.committed.clone();
            (fields, editor.settings.clone(), editor.initial_extensions)
        };
        if !fields.is_empty() {
            self.without_edits(|| {
                populate(hwnd, &settings, initial_extensions, |id| {
                    fields.contains(&id)
                });
            });
            self.last_result.set("Edits reset");
            self.status(hwnd);
        }
    }

    unsafe fn show_page(&self, hwnd: HWND, page: Page, focus: Option<u16>) {
        let controls = self.editor.borrow().controls.clone();
        let changed_page = self.page.replace(page) != page;
        navigation::select(hwnd, page);
        if changed_page {
            self.focus.set(navigation::SEARCH_EDIT);
            layout::reset_scroll(hwnd);
        }
        for control in controls.iter() {
            if let Some(section) = control.page {
                ShowWindow(
                    GetDlgItem(hwnd, i32::from(control.id)),
                    if section == page { SW_SHOWNA } else { SW_HIDE },
                );
            }
        }
        layout::resize_controls(hwnd, &controls);
        if let Some(id) = focus {
            self.focus.set(id);
            if IsWindowVisible(hwnd) != 0 {
                self.focus_field(hwnd, id);
            }
        }
    }

    unsafe fn focus_field(&self, hwnd: HWND, id: u16) {
        let id = if id == THEME || theme_tiles::is_tile(id) {
            theme_tiles::focus_field(hwnd)
        } else {
            id
        };
        let child = GetDlgItem(hwnd, i32::from(id));
        let id = if !child.is_null() && IsWindowVisible(child) != 0 && IsWindowEnabled(child) != 0 {
            id
        } else {
            navigation::SEARCH_EDIT
        };
        let controls = self.editor.borrow().controls.clone();
        layout::reveal_control(hwnd, &controls, id);
        if self.live(hwnd) {
            focus_control(hwnd, id);
        }
    }

    unsafe fn refresh_display(&self, hwnd: HWND) {
        let dpi = GetDpiForWindow(hwnd);
        if self.dpi.replace(dpi) != dpi {
            visual::refresh_fonts(hwnd, &self.editor);
            navigation::refresh(hwnd);
            let controls = self.editor.borrow().controls.clone();
            layout::resize_controls(hwnd, &controls);
        }
    }

    unsafe fn command(&self, hwnd: HWND, id: u16, code: u16) -> bool {
        if self.initializing.get() {
            return false;
        }
        if u32::from(code) == BN_CLICKED {
            if let Some(&(_, _, rgb)) = ACCENTS.iter().find(|&&(key, _, _)| key == id) {
                let changed = self.editor.borrow().settings.accent != rgb;
                self.editor.borrow_mut().settings.accent = rgb;
                display_accent(hwnd, rgb);
                if changed {
                    self.changed(hwnd, ACCENT);
                }
                return true;
            }
        }
        if theme_tiles::command(hwnd, id, code) {
            return true;
        }
        if let Some(destination) = navigation::command(hwnd, id, code) {
            self.show_page(hwnd, destination.page, destination.focus);
            return true;
        }
        match (id, u32::from(code)) {
            (SAVE_CHANGES, BN_CLICKED) => self.submit(hwnd, None, false),
            (RESET_EDITS, BN_CLICKED) => self.reset(hwnd),
            (PREVIEW_BACKGROUND, BN_CLICKED) => queue(Msg::Act(self.wid.get(), Action::NewTab)),
            (ACCENT, BN_CLICKED) => {
                if choose_accent(hwnd, self) {
                    self.changed(hwnd, ACCENT);
                }
            }
            (VERTICAL | EXTENSIONS, BN_CLICKED) => {
                let initial_extensions = self.editor.borrow().initial_extensions;
                update_availability(hwnd, initial_extensions);
                self.changed(hwnd, id);
            }
            (MICA | COLLAPSED | COMPACT | AUTO_FLOAT_VIDEO | RESTORE | HTTPS_ONLY
                | TAB_PREVIEWS | RELEASE_SLEEPERS | POPUPS | BLOCK_KNOWN_TRACKERS, BN_CLICKED)
            | (PAGE_THEME | BACKGROUND | SEARCH | MODE | TRACKING, CBN_SELCHANGE)
            | (DEFAULT_ZOOM | HOME | SLEEP | MEMORY | EXCLUSIONS | BLOCKED_HOSTS
                | TRACKER_EXCEPTIONS, EN_CHANGE) => self.changed(hwnd, id),
            (THEME, CBN_SELCHANGE) => {
                theme_tiles::refresh(hwnd);
                self.changed(hwnd, id);
            }
            (CLEAR_DATA, BN_CLICKED) => self.submit(hwnd, Some(Action::ClearData), false),
            (POPUP_EXCEPTIONS, BN_CLICKED) => {
                if edit_popup_exceptions(hwnd, self) {
                    self.changed(hwnd, POPUP_EXCEPTIONS);
                }
            }
            (PRIVACY_DETAILS, BN_CLICKED) => dialog::info(hwnd, "Privacy and diagnostics", PRIVACY_NOTICE),
            (MANAGE_EXTENSIONS, BN_CLICKED) => self.submit(hwnd, Some(Action::Extensions), false),
            (IMPORT_FILTER_LIST, BN_CLICKED) => {
                if import_filter_list(hwnd, self) {
                    self.changed(hwnd, BLOCKED_HOSTS);
                }
            }
            (REBIND, BN_CLICKED) | (COMMANDS, LBN_DBLCLK) => {
                if update_shortcut(hwnd, self, false) {
                    self.changed(hwnd, COMMANDS);
                }
            }
            (DEFAULT_BINDING, BN_CLICKED) => {
                if update_shortcut(hwnd, self, true) {
                    self.changed(hwnd, COMMANDS);
                }
            }
            (TRACKER_DETAILS, BN_CLICKED) => dialog::report(
                hwnd,
                "Known tracker hosts",
                &format!(
                    "Enter one exception per line. Enter a tracker hostname such as google-analytics.com to allow it everywhere. For a site-only exception, enter its exact origin followed by the tracker hostname, such as https://example.com google-analytics.com. The scheme and any non-default port must match. Site-only exceptions require the request to identify the page that sent it. They apply only to the built-in list.\r\n\r\nBuilt-in tracker hosts and their subdomains:\r\n{}",
                    engine::filter::KNOWN_TRACKER_HOSTS.join("\r\n"),
                ),
            ),
            (id, _) if i32::from(id) == IDOK || i32::from(id) == IDCANCEL => {}
            _ => return false,
        }
        true
    }
}

unsafe extern "system" fn dialog_proc(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if message == WM_INITDIALOG {
        // CreateDialogIndirectParamW is synchronous and Panel owns this pointer.
        // Give the HWND its own strong reference until WM_NCDESTROY.
        let state = lp as *const State;
        Rc::increment_strong_count(state);
        let state = Rc::from_raw(state);
        let owner = Rc::into_raw(Rc::clone(&state));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, owner as isize);
        if GetWindowLongPtrW(hwnd, GWLP_USERDATA) != owner as isize {
            drop(Rc::from_raw(owner));
            DestroyWindow(hwnd);
            return 0;
        }
        state.hwnd.set(hwnd);
        initialize_controls(hwnd);
        let (settings, initial_extensions) = {
            let editor = state.editor.borrow();
            (editor.settings.clone(), editor.initial_extensions)
        };
        populate(hwnd, &settings, initial_extensions, |_| true);
        ui::controls::install(hwnd);
        ui::controls::use_switches(hwnd);
        navigation::install(hwnd);
        theme_tiles::install(hwnd);
        state.refresh_display(hwnd);
        state.theme.set(Some(Theme::for_window(hwnd)));
        state.status(hwnd);
        state.initializing.set(false);
        // The browser sets focus when it activates the child tab.
        return 0;
    }

    let owner = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const State;
    if owner.is_null() {
        return 0;
    }
    if message == WM_NCDESTROY {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let state = Rc::from_raw(owner);
        state.hwnd.set(null_mut());
        return 0;
    }

    // The parent may close the tab during a nested native picker. Keep this
    // invocation's state alive independently and check the HWND on return.
    Rc::increment_strong_count(owner);
    let state = Rc::from_raw(owner);
    if message == WM_DESTROY {
        state.hwnd.set(null_mut());
        return 0;
    }
    if !state.live(hwnd) {
        return 0;
    }

    match message {
        WM_CLOSE => return 1,
        WM_SIZE if wp != SIZE_MINIMIZED as WPARAM && !state.initializing.get() => {
            let controls = state.editor.borrow().controls.clone();
            layout::resize_controls(hwnd, &controls);
        }
        WM_DPICHANGED | WM_DPICHANGED_AFTERPARENT => {
            PostMessageW(hwnd, REFRESH_AFTER_DPI, 0, 0);
        }
        REFRESH_AFTER_DPI => {
            state.refresh_display(hwnd);
            let controls = state.editor.borrow().controls.clone();
            layout::resize_controls(hwnd, &controls);
            return 1;
        }
        WM_VSCROLL
            if lp == 0 || lp as HWND == GetDlgItem(hwnd, i32::from(layout::PAGE_SCROLLBAR)) =>
        {
            let controls = state.editor.borrow().controls.clone();
            layout::scroll(hwnd, &controls, wp);
            return 1;
        }
        WM_MOUSEWHEEL => {
            let controls = state.editor.borrow().controls.clone();
            layout::wheel(hwnd, &controls, wp);
            return 1;
        }
        WM_DRAWITEM => {
            if let Some(item) = (lp as *const DRAWITEMSTRUCT).as_ref() {
                return (navigation::draw(hwnd, item)
                    || visual::draw_item(hwnd, &state.editor, item))
                    as isize;
            }
        }
        WM_COMMAND => {
            let id = wp as u16;
            let code = (wp >> 16) as u16;
            let child = lp as HWND;
            if !child.is_null()
                && GetFocus() == child
                && matches!(
                    (id, u32::from(code)),
                    (
                        DEFAULT_ZOOM
                            | HOME
                            | SLEEP
                            | MEMORY
                            | EXCLUSIONS
                            | TRACKER_EXCEPTIONS
                            | BLOCKED_HOSTS
                            | navigation::SEARCH_EDIT,
                        EN_SETFOCUS
                    ) | (
                        THEME | PAGE_THEME | BACKGROUND | SEARCH | MODE | TRACKING,
                        CBN_SETFOCUS
                    ) | (COMMANDS, LBN_SETFOCUS)
                        | (_, BN_SETFOCUS)
                )
            {
                state.focus.set(id);
                let controls = state.editor.borrow().controls.clone();
                layout::reveal_control(hwnd, &controls, id);
            }
            return state.command(hwnd, id, code) as isize;
        }
        _ => {}
    }
    0
}
