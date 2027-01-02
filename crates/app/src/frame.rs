//! Win32 frame and native address field. The window procedure can run inside
//! any Win32/COM call. It uses frame snapshots and queues app commands.
//! The native sizing loop can adjust the two published pane bounds directly.
mod accessibility;
pub(crate) mod bookmark_bar;
mod bookmark_drag;
mod bookmark_folder;
mod caption;
mod drag_motion;
pub(crate) use group_motion::{DragGrip, DragOrigin, Payload};
mod drop_links;
mod floating;
mod group_motion;
pub(crate) mod keyboard;
mod load_progress;
pub(crate) mod motion;
mod pacing;
mod preview;
mod resize;
mod restore_preview;
pub(crate) mod side_panel;
mod split_hint;
mod transitions;
mod wheel;

use crate::{queue, Msg};
use model::{Action, Settings, Tab, Window};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    io,
    mem::size_of,
    ptr::{null, null_mut, without_provenance},
    rc::Rc,
    time::Instant,
};
use webview2_com::Microsoft::Web::WebView2::Win32::{ICoreWebView2, ICoreWebView2Environment};
use windows_sys::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{
            ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
        },
        Graphics::{Dwm::*, Gdi::*},
        System::LibraryLoader::GetModuleHandleW,
        System::SystemServices::{MK_CONTROL, MK_SHIFT},
        UI::{
            Controls::*,
            HiDpi::*,
            Input::KeyboardAndMouse::*,
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
};

pub(super) const CLASS: PCWSTR = w!("AstraBrowserFrame");
const NOTICE_CLASS: PCWSTR = w!("AstraFullscreenNotice");
const NO_REORDER: u32 = SWP_NOZORDER | SWP_NOACTIVATE;
// Keep the outer window narrow enough for Windows 11 Snap zones.
const MIN_WIDTH: i32 = 330;
const MIN_HEIGHT: i32 = 240;

fn pixels(dip: i32, dpi: u32) -> i32 {
    ((dip as i64 * dpi as i64 + 48) / 96) as i32
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn label_chars(text: &str) -> impl Iterator<Item = char> + '_ {
    text.chars().take(256).filter(|c| {
        !c.is_control()
            && !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' |
            '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    })
}

pub(super) fn label(text: &str) -> String {
    label_chars(text).collect()
}

fn page_title(tab: &Tab) -> String {
    let title = label(&tab.title);
    if !title.trim().is_empty() {
        title
    } else if let Some(launch) = tab.servo_launch_address() {
        launch
    } else if tab.url.is_empty() {
        "New tab".into()
    } else {
        model::navigation::origin(&tab.url)
    }
}

fn caption(w: &Window, private: bool) -> Vec<u16> {
    let page = w.active_tab().map_or_else(|| "New tab".into(), page_title);
    let suffix = if private { "Astra Private" } else { "Astra" };
    wide(&format!("{page} — {suffix}"))
}

fn caption_changed(before: Option<&Tab>, after: Option<&Tab>) -> bool {
    match (before, after) {
        (Some(before), Some(after)) => {
            if before.title == after.title
                && before.servo == after.servo
                && (before.url == after.url
                    || label_chars(&after.title).any(|c| !c.is_whitespace()))
            {
                return false;
            }
            page_title(before) != page_title(after)
        }
        (None, None) => false,
        _ => true,
    }
}

// A query, fragment or path edit with the same serialized authority leaves
// the native security cue and its tooltip unchanged. Fall back to refreshing
// them when the address is outside this canonical subset.
fn site_cue_changed(before: &Tab, after: &Tab) -> bool {
    if before.failed != after.failed || before.servo != after.servo {
        return true;
    }
    if before.url == after.url {
        return false;
    }
    !crate::browser::validated_serialized_origin(&before.url)
        .is_some_and(|origin| crate::browser::has_serialized_origin(&after.url, origin))
}

// Tab labels use the address only while the page has no title. Compact
// tabs can still use the site's initial, and split headers include the path.
fn tab_visuals_changed(before: &Tab, after: &Tab, site_changed: bool, split_header: bool) -> bool {
    if before.title != after.title
        || before.pinned != after.pinned
        || before.group != after.group
        || before.loading != after.loading
        || before.failed != after.failed
        || before.servo != after.servo
        || before.sleeping != after.sleeping
        || before.discarded != after.discarded
        || before.muted != after.muted
        || before.audio != after.audio
    {
        return true;
    }

    before.url != after.url
        && (site_changed
            || after.title.trim().is_empty()
            || (split_header
                && address_through_path(&before.url) != address_through_path(&after.url)))
}

fn address_through_path(url: &str) -> &str {
    url.find(['?', '#']).map_or(url, |end| &url[..end])
}

pub fn register() -> Result<(), String> {
    unsafe {
        InitCommonControlsEx(&INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_WIN95_CLASSES,
        });
        let instance = GetModuleHandleW(null());
        let icon = |x, y| {
            LoadImageW(
                instance,
                without_provenance(1), // MAKEINTRESOURCEW(ASTRA_ICON)
                IMAGE_ICON,
                GetSystemMetrics(x),
                GetSystemMetrics(y),
                LR_SHARED,
            )
        };
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            hIcon: icon(SM_CXICON, SM_CYICON),
            hIconSm: icon(SM_CXSMICON, SM_CYSMICON),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: CLASS,
            ..Default::default()
        };
        let notice = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DROPSHADOW,
            lpfnWndProc: Some(notice_proc),
            hInstance: instance,
            hCursor: LoadCursorW(null_mut(), IDC_HAND),
            lpszClassName: NOTICE_CLASS,
            ..Default::default()
        };
        for definition in [
            class,
            notice,
            preview::class(),
            restore_preview::class(),
            split_hint::class(),
            side_panel::class(),
            bookmark_folder::class(),
        ] {
            if RegisterClassExW(&definition) == 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() != Some(ERROR_CLASS_ALREADY_EXISTS as i32) {
                    return Err(format!("Could not register the browser frame. {err}"));
                }
            }
        }
    }
    Ok(())
}

pub(super) fn monitor_info(monitor: HMONITOR) -> Option<MONITORINFO> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    (unsafe { GetMonitorInfoW(monitor, &mut info) } != 0).then_some(info)
}

unsafe fn fullscreen_monitor_bounds(hwnd: HWND, suggested: Option<&RECT>) -> Option<RECT> {
    // The frame style reflects fullscreen immediately, including nested
    // window messages while entering or leaving it.
    if GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_OVERLAPPEDWINDOW != 0 || IsIconic(hwnd) != 0 {
        return None;
    }
    let monitor = match suggested {
        Some(bounds) => MonitorFromRect(bounds, MONITOR_DEFAULTTONEAREST),
        None => MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
    };
    monitor_info(monitor).map(|info| info.rcMonitor)
}

fn mark_shell_fullscreen(hwnd: HWND, fullscreen: bool) {
    use windows::Win32::{
        System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER},
        UI::Shell::{ITaskbarList2, TaskbarList},
    };

    // Keep the taskbar below the active fullscreen frame. Where the shell
    // is unavailable, Windows can still detect fullscreen from the bounds.
    unsafe {
        let Ok(taskbar) =
            CoCreateInstance::<_, ITaskbarList2>(&TaskbarList, None, CLSCTX_INPROC_SERVER)
        else {
            return;
        };
        if taskbar.HrInit().is_ok() {
            let _ =
                taskbar.MarkFullscreenWindow(windows::Win32::Foundation::HWND(hwnd), fullscreen);
        }
    }
}

unsafe fn place_window_rect(hwnd: HWND, r: RECT, flags: u32) -> bool {
    SetWindowPos(
        hwnd,
        null_mut(),
        r.left,
        r.top,
        r.right - r.left,
        r.bottom - r.top,
        flags,
    ) != 0
}

fn fit(bounds: [i32; 4], work: RECT, dpi: u32, floating: bool) -> [i32; 4] {
    let [x, y, width, height] = bounds;
    let min = minimum_size(dpi, floating);
    let width = width.max(min.cx).min(work.right - work.left);
    let height = height.max(min.cy).min(work.bottom - work.top);
    [
        x.clamp(work.left, work.right - width),
        y.clamp(work.top, work.bottom - height),
        width,
        height,
    ]
}

fn minimum_size(dpi: u32, floating: bool) -> SIZE {
    if floating {
        return floating::minimum_size(dpi);
    }
    SIZE {
        cx: pixels(MIN_WIDTH, dpi),
        cy: pixels(MIN_HEIGHT, dpi),
    }
}

fn initial_bounds(saved: Option<[i32; 4]>, size: Option<(i32, i32)>, floating: bool) -> [i32; 4] {
    unsafe {
        let mut dpi = GetDpiForSystem();
        let [x, y, width, height] = saved.unwrap_or([0, 0, pixels(1280, dpi), pixels(840, dpi)]);
        let (width, height) = size.unwrap_or((width, height));
        let target = RECT {
            left: x,
            top: y,
            right: x.saturating_add(width.max(1)),
            bottom: y.saturating_add(height.max(1)),
        };
        let monitor = MonitorFromRect(&target, MONITOR_DEFAULTTONEAREST);
        let Some(info) = monitor_info(monitor) else {
            return [CW_USEDEFAULT, 0, CW_USEDEFAULT, 0];
        };
        let mut dy = 0;
        GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dy);
        if floating && saved.is_none() {
            if let Some(bounds) = floating::initial_bounds(info.rcWork, dpi) {
                return bounds;
            }
        }
        let mut bounds = fit([x, y, width, height], info.rcWork, dpi, floating);
        if saved.is_none() {
            // Let Windows cascade new windows, including detached tabs.
            bounds[0] = CW_USEDEFAULT;
            bounds[1] = 0;
        }
        bounds
    }
}

struct Snapshot {
    window: Rc<Window>,
    settings: Rc<Settings>,
    bookmarks: Rc<bookmark_bar::Projection>,
    // Project only the mute state of displayed tabs into native callbacks.
    site_muted_tabs: HashSet<u64>,
    // Store full-list order for drag and layout invalidation. Only displayed
    // tabs need complete records in the window passed to native callbacks.
    tab_order: Rc<[TabPosition]>,
    displayed_indices: Rc<[usize]>,
    // The active tab can still have a partner beyond a paginated strip.
    overflow_peer: bool,
    private: bool,
    side_panel: bool,
    geometry: (i32, i32, u32, bool),
    layout: Rc<ui::Layout>,
}

#[derive(PartialEq)]
struct TabPosition {
    id: u64,
    group: Option<u64>,
    pinned: bool,
    in_workspace: bool,
}

impl TabPosition {
    fn new(tab: &Tab, workspace: &str) -> Self {
        let in_workspace = tab.workspace == workspace;
        Self {
            id: tab.id,
            group: if in_workspace { tab.group } else { None },
            pinned: in_workspace && tab.pinned,
            in_workspace,
        }
    }
}

impl Snapshot {
    #[cfg(test)]
    fn new(
        window: &Window,
        settings: &Settings,
        geometry: (i32, i32, u32, bool),
        previous: Option<&Self>,
    ) -> Self {
        let bookmarks = previous.map_or_else(Rc::default, |view| Rc::clone(&view.bookmarks));
        Self::for_profile(
            window,
            settings,
            geometry,
            false,
            window.side_panel.is_some(),
            previous,
            bookmarks,
        )
    }

    fn for_profile(
        window: &Window,
        settings: &Settings,
        geometry: (i32, i32, u32, bool),
        private: bool,
        side_panel: bool,
        previous: Option<&Self>,
        bookmarks: Rc<bookmark_bar::Projection>,
    ) -> Self {
        let (width, height, dpi, fullscreen) = geometry;
        let chrome_settings = previous
            .filter(|prev| prev.matches_settings(settings))
            .map_or_else(
                || {
                    Rc::new(Settings {
                        theme: settings.theme.clone(),
                        new_tab_background: settings.new_tab_background.clone(),
                        home_sites: settings.home_sites,
                        accent: settings.accent,
                        vertical: settings.vertical,
                        collapsed: settings.collapsed,
                        compact: settings.compact,
                        bookmark_bar: settings.bookmark_bar,
                        mica: settings.mica,
                        gpu_strip: settings.gpu_strip,
                        tab_previews: settings.tab_previews,
                        mode: settings.mode.clone(),
                        lean_streaming: settings.lean_streaming,
                        shortcuts: settings.shortcuts.clone(),
                        toolbar_extensions: settings.toolbar_extensions.clone(),
                        ..Settings::default()
                    })
                },
                |prev| prev.settings.clone(),
            );
        // A resize can change pagination without changing the drag order.
        // Media updates usually change neither. Never modify a snapshot still
        // held by a reentrant window procedure.
        let same_order = previous.filter(|prev| prev.matches_order(window));
        let tab_order = same_order.map_or_else(
            || {
                window
                    .tabs
                    .iter()
                    .map(|t| TabPosition::new(t, &window.workspace))
                    .collect()
            },
            |prev| prev.tab_order.clone(),
        );
        let (layout, displayed_indices) = if let Some(prev) = same_order.filter(|prev| {
            prev.geometry == geometry
                && prev.private == private
                && prev.side_panel == side_panel
                && Rc::ptr_eq(&prev.settings, &chrome_settings)
                && Rc::ptr_eq(&prev.bookmarks, &bookmarks)
                && prev.same_layout_inputs(window)
        }) {
            (prev.layout.clone(), prev.displayed_indices.clone())
        } else {
            let layout = ui::layout_with_tools(
                width,
                height,
                dpi,
                window,
                &chrome_settings,
                fullscreen,
                ui::LayoutTools {
                    private,
                    bookmarks: Rc::clone(&bookmarks.buttons),
                    side_panel,
                },
            );
            let mut displayed: HashSet<_> = layout
                .hits
                .iter()
                .filter_map(|&(_, action)| match action {
                    Action::Select(id) => Some(id),
                    _ => None,
                })
                .collect();
            // A collapsed label has no Select hit. Retain its pin lane for group dragging.
            if window.groups.iter().any(|g| g.collapsed) {
                displayed.extend(
                    window
                        .strip_entries()
                        .filter(|t| t.pinned && t.group.is_some())
                        .map(|t| t.id),
                );
            }
            // The panes can need a tab even with no corresponding hit rectangle.
            displayed.extend(window.active_tab().map(|tab| tab.id));
            if layout.second.is_some() {
                displayed.extend(window.split);
            }
            let indices = window
                .tabs
                .iter()
                .enumerate()
                .filter_map(|(i, tab)| displayed.contains(&tab.id).then_some(i))
                .collect();
            (Rc::new(layout), indices)
        };
        // A resize or settings change can leave the tab projection intact.
        let chrome_window = same_order
            .filter(|prev| {
                prev.displayed_indices == displayed_indices
                    && prev.matches_displayed_tabs(window)
                    && prev.window.streaming_pair == window.streaming_pair
            })
            .map_or_else(
                || {
                    Rc::new(Window {
                        id: window.id,
                        tabs: displayed_indices
                            .iter()
                            .map(|&i| window.tabs[i].clone())
                            .collect(),
                        active: window.active,
                        groups: window.groups.clone(),
                        workspace: window.workspace.clone(),
                        split: window.split,
                        streaming_pair: window.streaming_pair,
                        bounds: None,
                        ..Window::default()
                    })
                },
                |prev| prev.window.clone(),
            );
        let site_muted_tabs = chrome_window
            .tabs
            .iter()
            .filter(|tab| Self::site_mutes_tab(settings, tab))
            .map(|tab| tab.id)
            .collect();
        Self {
            window: chrome_window,
            settings: chrome_settings,
            bookmarks,
            overflow_peer: displayed_indices.len() < window.tabs.len()
                && window
                    .visible_tabs()
                    .any(|tab| tab.id != window.active && model::navigation::allowed(&tab.url)),
            site_muted_tabs,
            tab_order,
            displayed_indices,
            private,
            side_panel,
            geometry,
            layout,
        }
    }

    fn site_mutes_tab(settings: &Settings, tab: &Tab) -> bool {
        !settings.muted_sites.is_empty()
            && settings
                .muted_sites
                .contains(&model::navigation::origin(&tab.url))
    }

    fn matches_site_mutes(&self, settings: &Settings) -> bool {
        (self.site_muted_tabs.is_empty() && settings.muted_sites.is_empty())
            || self.window.tabs.iter().all(|tab| {
                self.site_muted_tabs.contains(&tab.id) == Self::site_mutes_tab(settings, tab)
            })
    }

    fn matches_settings(&self, settings: &Settings) -> bool {
        self.settings.theme == settings.theme
            && self.settings.home_sites == settings.home_sites
            && self.settings.new_tab_background == settings.new_tab_background
            && self.settings.accent == settings.accent
            && self.settings.vertical == settings.vertical
            && self.settings.collapsed == settings.collapsed
            && self.settings.compact == settings.compact
            && self.settings.bookmark_bar == settings.bookmark_bar
            && self.settings.mica == settings.mica
            && self.settings.gpu_strip == settings.gpu_strip
            && self.settings.tab_previews == settings.tab_previews
            && self.settings.mode == settings.mode
            && self.settings.lean_streaming == settings.lean_streaming
            && self.settings.shortcuts == settings.shortcuts
            && self.settings.toolbar_extensions == settings.toolbar_extensions
    }

    fn matches_order(&self, window: &Window) -> bool {
        self.window.id == window.id
            && self.window.workspace == window.workspace
            && self.tab_order.len() == window.tabs.len()
            && self
                .tab_order
                .iter()
                .zip(&window.tabs)
                .all(|(position, tab)| *position == TabPosition::new(tab, &window.workspace))
    }

    fn same_selection(&self, window: &Window) -> bool {
        self.window.active == window.active
            && self.window.split == window.split
            && self.window.groups == window.groups
    }

    fn matches_window(&self, window: &Window) -> bool {
        self.tab_order.len() == window.tabs.len()
            && self.matches_displayed_tabs(window)
            && self.matches_order(window)
    }

    fn matches_displayed_tabs(&self, window: &Window) -> bool {
        self.same_selection(window)
            && self
                .displayed_indices
                .iter()
                .zip(&self.window.tabs)
                .all(|(&index, tab)| window.tabs[index] == *tab)
    }

    // With placement fixed, only Reload/Stop and native new-tab controls
    // depend on page state. Both can change keyboard and pointer targets.
    fn same_layout_inputs(&self, window: &Window) -> bool {
        self.same_selection(window)
            && self
                .displayed_indices
                .iter()
                .zip(&self.window.tabs)
                .all(|(&index, old)| {
                    let new = &window.tabs[index];
                    (old.id != window.active || old.loading == new.loading)
                        && (old.id != window.active && Some(old.id) != window.split
                            || old.url.is_empty() == new.url.is_empty())
                })
    }

    // Tooltip registrations can survive a resize. Update moved bounds and
    // the dynamic site description independently.
    fn same_tooltips(&self, other: &Self) -> bool {
        self.geometry.2 == other.geometry.2
            // Pinned tabs retain their close action but change its hover target.
            && (Rc::ptr_eq(&self.tab_order, &other.tab_order) || self.tab_order == other.tab_order)
            && self.settings.vertical == other.settings.vertical
            && self.settings.collapsed == other.settings.collapsed
            && self.settings.shortcuts == other.settings.shortcuts
            && Rc::ptr_eq(&self.bookmarks, &other.bookmarks)
            && self.window.split.is_some() == other.window.split.is_some()
            && self.window.groups == other.window.groups
            && self.layout.hits.len() == other.layout.hits.len()
            && self
                .layout
                .hits
                .iter()
                .zip(&other.layout.hits)
                .all(|((_, a), (_, b))| a == b)
    }

    fn use_dormant_tab_tooltips(&self, private: bool) -> bool {
        !self.geometry.3 && (private || !self.settings.tab_previews)
    }

    fn same_dormant_tab_tooltips(&self, other: &Self, private: bool) -> bool {
        fn entries(
            view: &Snapshot,
            private: bool,
        ) -> impl Iterator<Item = (u64, ui::TabDormancy, &str, &str)> {
            view.window.tabs.iter().filter_map(move |tab| {
                let status = ui::TabDormancy::of(tab)?;
                let (title, url) = if private {
                    ("", "")
                } else {
                    (tab.title.as_str(), tab.url.as_str())
                };
                Some((tab.id, status, title, url))
            })
        }

        match (
            self.use_dormant_tab_tooltips(private),
            other.use_dormant_tab_tooltips(private),
        ) {
            (false, false) => true,
            (true, true) => entries(self, private).eq(entries(other, private)),
            _ => false,
        }
    }

    fn changed_controls(&self, previous: &Self, mut redraw: impl FnMut(Action)) {
        debug_assert!(Rc::ptr_eq(&self.layout, &previous.layout));
        for (old, new) in previous.window.tabs.iter().zip(&self.window.tabs) {
            let mute_changed = self.site_muted_tabs.contains(&new.id)
                != previous.site_muted_tabs.contains(&old.id);
            if old == new && !mute_changed {
                continue;
            }

            let active = new.id == self.window.active;
            let split_header =
                self.layout.second.is_some() && (active || self.window.split == Some(new.id));
            let site_changed = site_cue_changed(old, new);
            if mute_changed || tab_visuals_changed(old, new, site_changed, split_header) {
                redraw(Action::Select(new.id));
            }
            if active && site_changed {
                redraw(Action::SiteInfo);
            }
        }
    }

    // A single web pane has a uniform native background. When it shrinks
    // in place, only the horizontal chrome needs an explicit repaint.
    // Leave any damage already queued by Windows intact. Growing the pane
    // can expose pixels painted with the previous snapshot during a size loop.
    fn toolbar_damage(&self, old: &Self) -> Option<RECT> {
        let (width, height, dpi, fullscreen) = self.geometry;
        let single_web_pane = |view: &Self| {
            view.layout.second.is_none()
                && view.window.active_tab().is_some_and(|t| !t.url.is_empty())
        };
        // Regrouping inactive tabs must not redraw the entire wallpaper.
        // A resize or a change of pane still needs the full home page.
        let same_home = self.geometry == old.geometry
            && self.layout.second.is_none()
            && old.layout.second.is_none()
            && same_rect(self.layout.content, old.layout.content)
            && [self, old]
                .iter()
                .all(|v| v.window.active_tab().is_some_and(|t| t.url.is_empty()));
        (!fullscreen
            && !old.geometry.3
            && dpi == old.geometry.2
            && width <= old.geometry.0
            && height <= old.geometry.1
            && self.layout.content.top == old.layout.content.top
            && self.window.active == old.window.active
            && Rc::ptr_eq(&self.settings, &old.settings)
            && !self.settings.vertical
            && (same_home || (single_web_pane(self) && single_web_pane(old))))
        .then_some(RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: self.layout.content.top,
        })
    }
}

fn same_rect(a: RECT, b: RECT) -> bool {
    (a.left, a.top, a.right, a.bottom) == (b.left, b.top, b.right, b.bottom)
}

#[derive(Clone, Copy)]
pub(crate) enum TabSelectionGesture {
    Toggle,
    Range { additive: bool },
}

#[derive(Clone, Copy)]
struct Press {
    action: Action,
    start: POINT,
    grip: DragGrip,
    dragging: bool,
    selection: Option<TabSelectionGesture>,
    // A moving close button owns its original press area until release.
    close_bounds: Option<RECT>,
}

#[derive(Clone, Copy)]
struct TabDropMarker {
    group_extent: i32,
    source: HWND,
    destination: HWND,
    rect: RECT,
}

thread_local! {
    static TAB_DROP_MARKER: Cell<Option<TabDropMarker>> = const { Cell::new(None) };
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Address {
    #[default]
    Following,
    Typing,
}

impl Address {
    fn should_refresh(self, focused: bool, before: Option<&Tab>, after: Option<&Tab>) -> bool {
        if before.map(|t| t.id) != after.map(|t| t.id) {
            return true;
        }
        if self == Self::Typing {
            return !focused;
        }
        before.map(|t| (&t.url, t.servo)) != after.map(|t| (&t.url, t.servo))
    }
}

struct Host {
    edit: HWND,
    content_panel: Cell<HWND>,
    side_panel: side_panel::Panel,
    edit_font: Cell<(u32, HFONT)>,
    private: bool,
    floating: floating::Sizing,
    view: RefCell<Option<Rc<Snapshot>>>,
    bookmarks: RefCell<Rc<bookmark_bar::Projection>>,
    hover: Cell<Option<Action>>,
    clock: pacing::Clock,
    transitions: transitions::Transitions,
    caption_hover: Cell<u32>,
    caption_pressed: Cell<u32>,
    preview: preview::Preview,
    bookmark_flyouts: bookmark_folder::DragFlyouts,
    restore_preview: restore_preview::RestorePreview,
    keyboard: keyboard::Navigation,
    press: Cell<Option<Press>>,
    bookmark_drag: bookmark_drag::Drag,
    selected_tabs: RefCell<Rc<HashSet<u64>>>,
    drag_motion: drag_motion::DragMotion,
    group_motion: group_motion::GroupMotion,
    middle_press: Cell<Option<Action>>,
    wheel: wheel::Wheel,
    resize: resize::Resize,
    refresh_theme: Cell<bool>,
    backdrop_height: Cell<i32>,
    colors: Cell<(u32, u32)>,
    input_method: Cell<keyboard::InputMethod>,
    empty: Cell<bool>,
    notice: Cell<HWND>,
    show_on_activation: Cell<bool>,
    site: Cell<Option<crate::site_search::Site>>,
    writing: Cell<bool>,
    address: Cell<Address>,
    load_progress: load_progress::LoadProgress,
    address_paint: Cell<ui::AddressPaintStats>,
    strip: ui::ChromeSurface,
}

impl Host {
    unsafe fn site_margin(&self, dpi: u32) {
        let margin = self.site.get().map_or(0, |site| {
            pixels(
                if site == crate::site_search::Site::Google {
                    106
                } else {
                    116
                },
                dpi,
            )
        });
        SendMessageW(
            self.edit,
            EM_SETMARGINS,
            (EC_LEFTMARGIN | EC_RIGHTMARGIN) as WPARAM,
            margin as LPARAM,
        );
        InvalidateRect(self.edit, null(), 1);
    }
    unsafe fn scale_edit(&self, dpi: u32) {
        if dpi == 0 || self.edit_font.get().0 == dpi {
            return;
        }
        let font = CreateFontW(
            -pixels(14, dpi),
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET.into(),
            0,
            0,
            ANTIALIASED_QUALITY.into(),
            DEFAULT_PITCH.into(),
            w!("Segoe UI"),
        );
        if font.is_null() {
            return;
        }
        SendMessageW(self.edit, WM_SETFONT, font as WPARAM, 1);
        self.site_margin(dpi);
        let (_, old_font) = self.edit_font.replace((dpi, font));
        if !old_font.is_null() {
            DeleteObject(old_font);
        }
    }

    unsafe fn dismiss_notice(&self) {
        let hwnd = self.notice.take();
        if !hwnd.is_null() {
            KillTimer(hwnd, 1);
            DestroyWindow(hwnd);
        }
    }
}

// A lookup cannot dereference foreign HWND data on a cross-window drop. The
// Rc also keeps the callback state alive through nested dispatch/destruction.
thread_local! {
    static HOSTS: RefCell<HashMap<HWND, Rc<Host>>> = RefCell::new(HashMap::new());
}

fn host(hwnd: HWND) -> Option<Rc<Host>> {
    HOSTS.with(|hosts| hosts.borrow().get(&hwnd).cloned())
}

// All active strip animations share a single wakeup and paint pass.
// Standalone test controls have no frame host and use a regular HWND timer.
unsafe fn start_animation(hwnd: HWND, source: usize) -> bool {
    match host(hwnd) {
        Some(state) => state.clock.start(hwnd, source),
        None => SetTimer(hwnd, source, 16, None) != 0,
    }
}

unsafe fn stop_animation(hwnd: HWND, source: usize) {
    if let Some(state) = host(hwnd) {
        state.clock.stop(hwnd, source);
    } else {
        KillTimer(hwnd, source);
    }
}

/// Resolve against the *current* layout, even if a profile operation completed
/// asynchronously or the button moved to the overflow menu in the meantime.
pub(crate) fn action_anchor(hwnd: HWND, action: Action) -> Option<RECT> {
    let owner = host(hwnd)?;
    let layout = owner
        .resize
        .layout
        .borrow()
        .as_ref()
        .map(|(l, _)| Rc::clone(l))
        .or_else(|| owner.view.borrow().as_ref().map(|v| Rc::clone(&v.layout)))?;
    let lookup = |target| {
        layout
            .hits
            .iter()
            .find(|(_, a)| *a == target)
            .map(|&(r, _)| r)
    };
    let r = lookup(action).or_else(|| lookup(Action::Menu))?;
    let mut pt = POINT {
        x: r.left,
        y: r.top,
    };
    if r.right <= r.left || r.bottom <= r.top || unsafe { ClientToScreen(hwnd, &mut pt) } == 0 {
        return None;
    }
    Some(RECT {
        left: pt.x,
        top: pt.y,
        right: pt.x + (r.right - r.left),
        bottom: pt.y + (r.bottom - r.top),
    })
}

pub(crate) fn with_action_flyout<T>(hwnd: HWND, action: Action, show: impl FnOnce() -> T) -> T {
    match action_anchor(hwnd, action) {
        Some(anchor)
            if matches!(
                action,
                Action::Bookmarks | Action::Extensions | Action::Downloads
            ) =>
        {
            if let Some(host) = host(hwnd) {
                let layout = host.view.borrow().as_ref().map(|v| Rc::clone(&v.layout));
                if let Some(layout) = layout {
                    let (first, second) =
                        child_bounds(hwnd, &layout, unsafe { GetDpiForWindow(hwnd) }, false);
                    let mut edge = POINT {
                        x: second.unwrap_or(first).right,
                        y: layout.toolbar_bottom(),
                    };
                    if unsafe { ClientToScreen(hwnd, &mut edge) } != 0 {
                        return ui::dialog::with_toolbar_panel(hwnd, anchor, edge, show);
                    }
                }
            }
            ui::dialog::with_flyout(hwnd, anchor, show)
        }
        Some(anchor) => ui::dialog::with_flyout(hwnd, anchor, show),
        None => show(),
    }
}

/// Native painting covers the full window. Only child windows are kept away
/// from the thin, host-owned resize targets along the outside of restored frames.
fn child_bounds(
    hwnd: HWND,
    layout: &ui::Layout,
    dpi: u32,
    fullscreen: bool,
) -> (RECT, Option<RECT>) {
    let mut client = RECT::default();
    if fullscreen
        || unsafe {
            IsZoomed(hwnd) != 0
                || GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_THICKFRAME == 0
                || GetClientRect(hwnd, &mut client) == 0
        }
    {
        return (layout.content, layout.second);
    }
    let gap = caption::resize_gutter(dpi);
    let clip = |mut r: RECT| {
        r.left = r.left.max(gap).min(r.right.saturating_sub(1).max(r.left));
        r.right = r
            .right
            .min(client.right - gap)
            .max((r.left + 1).min(r.right));
        r.bottom = r
            .bottom
            .min(client.bottom - gap)
            .max((r.top + 1).min(r.bottom));
        r
    };
    (clip(layout.content), layout.second.map(clip))
}

pub struct Frame {
    pub hwnd: HWND,
    pub edit: HWND,
    pub fullscreen: bool,
    page_fullscreen: Option<u64>,
    pub(super) dislike_cache: crate::dislikes::Cache,
    before: WINDOWPLACEMENT,
    host: Rc<Host>,
    tooltip: HWND,
    tips: Vec<(usize, Vec<u16>)>,
    address_accessibility: accessibility::AddressEdit,
    link_drop: Option<drop_links::Registration>,
}

impl Frame {
    pub(super) fn select_tabs(&self, window: &Window, tab: u64, gesture: TabSelectionGesture) {
        let visible: Vec<_> = window.visible_tabs().map(|tab| tab.id).collect();
        let Some(target) = visible.iter().position(|&id| id == tab) else {
            return;
        };
        let previous = self.host.selected_tabs.borrow().clone();
        let mut next = previous.as_ref().clone();
        match gesture {
            TabSelectionGesture::Toggle => {
                if next.is_empty() && visible.contains(&window.active) {
                    next.insert(window.active);
                }
                if !next.remove(&tab) {
                    next.insert(tab);
                }
            }
            TabSelectionGesture::Range { additive } => {
                let anchor = visible
                    .iter()
                    .position(|&id| id == window.active)
                    .unwrap_or(target);
                if !additive {
                    next.clear();
                }
                next.extend(&visible[anchor.min(target)..=anchor.max(target)]);
            }
        }
        if next.len() == 1 && next.contains(&window.active) {
            next.clear();
        }
        self.replace_tab_selection(&previous, next);
    }

    pub(super) fn selected_tabs(&self, window: &Window, target: u64) -> Vec<u64> {
        let selected = self.host.selected_tabs.borrow();
        if !selected.contains(&target) {
            return Vec::new();
        }
        window
            .visible_tabs()
            .filter_map(|tab| selected.contains(&tab.id).then_some(tab.id))
            .collect()
    }

    pub(super) fn clear_tab_selection(&self) -> bool {
        let previous = self.host.selected_tabs.borrow().clone();
        self.replace_tab_selection(&previous, HashSet::new())
    }

    fn replace_tab_selection(&self, previous: &HashSet<u64>, next: HashSet<u64>) -> bool {
        if previous == &next {
            return false;
        }
        let next = Rc::new(next);
        self.host.selected_tabs.replace(next.clone());
        let view = self.host.view.borrow().clone();
        if let Some(view) = view {
            unsafe {
                self.host.preview.cancel(self.hwnd);
                for &(bounds, action) in &view.layout.hits {
                    if let Action::Select(id) = action {
                        if previous.contains(&id) != next.contains(&id) {
                            InvalidateRect(self.hwnd, &bounds, 0);
                        }
                    }
                }
            }
        }
        true
    }

    pub(super) fn set_content_panel(&self, panel: HWND) {
        self.host.content_panel.set(panel);
    }

    pub(super) fn displayed_tab(&self) -> Option<u64> {
        self.host
            .view
            .borrow()
            .as_ref()
            .map(|view| view.window.active)
    }

    pub(super) fn address_paint_summary(&self) -> String {
        format!(
            "{}\n{}\n{}",
            self.host.strip.summary(),
            self.host.address_paint.get().summary(),
            self.host.preview.paint_summary()
        )
    }

    pub fn new(
        w: &Window,
        s: &Settings,
        private: bool,
        size: Option<(i32, i32)>,
        show: SHOW_WINDOW_CMD,
        no_address_menu_clipboard: bool,
    ) -> Result<Self, String> {
        Self::create(w, s, private, size, 0, show, no_address_menu_clipboard)
    }

    pub(super) fn new_floating(
        w: &Window,
        s: &Settings,
        private: bool,
        automatic: bool,
        no_address_menu_clipboard: bool,
    ) -> Result<Self, String> {
        let show = if automatic {
            SW_SHOWNOACTIVATE
        } else {
            SW_SHOW
        };
        Self::create(
            w,
            s,
            private,
            None,
            WS_EX_TOPMOST,
            show,
            no_address_menu_clipboard,
        )
    }

    /// Derive the new window's position before creating its HWND so the
    /// first compositor frame is already under the pointer, including when
    /// coming from a maximized window on a monitor with a different scale.
    pub(super) fn tear_off_bounds(
        &self,
        (x, y): (i32, i32),
        action: Action,
        grip: DragGrip,
        window: &Window,
        settings: &Settings,
    ) -> Option<[i32; 4]> {
        unsafe {
            let monitor = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
            let work = monitor_info(monitor)?.rcWork;
            let from_dpi = GetDpiForWindow(self.hwnd).max(1);
            let mut dpi = from_dpi;
            let mut dy = 0;
            GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dy);
            let [_, _, width, height] =
                self.bounds()
                    .unwrap_or([0, 0, pixels(1120, from_dpi), pixels(760, from_dpi)]);
            let scale = |v: i32| ((i64::from(v) * i64::from(dpi)) / i64::from(from_dpi)) as i32;
            let width = scale(width).min((work.right - work.left) * 9 / 10);
            let height = scale(height).min((work.bottom - work.top) * 9 / 10);
            let [_, _, width, height] = fit([x, y, width, height], work, dpi, false);
            let layout = ui::layout_with_privacy(
                width,
                height,
                dpi,
                window,
                settings,
                false,
                self.host.private,
            );
            let anchor = grip.anchor(&layout, dpi, action)?;
            Some(fit(
                [x - anchor.x, y - anchor.y, width, height],
                work,
                dpi,
                false,
            ))
        }
    }

    pub(super) fn move_to_drop(&self, [x, y, width, height]: [i32; 4]) {
        unsafe {
            if IsZoomed(self.hwnd) != 0 {
                ShowWindow(self.hwnd, SW_RESTORE);
            }
            SetWindowPos(
                self.hwnd,
                HWND_TOP,
                x,
                y,
                width,
                height,
                SWP_SHOWWINDOW | SWP_NOOWNERZORDER,
            );
        }
    }

    pub(super) fn floating_bounds(&self) -> Option<[i32; 4]> {
        floating::monitor_bounds(self.hwnd)
    }

    pub(super) fn float_existing(&self) {
        let bounds = self.floating_bounds();
        unsafe {
            if IsIconic(self.hwnd) != 0 || IsZoomed(self.hwnd) != 0 {
                ShowWindow(self.hwnd, SW_RESTORE);
            }
            let ([x, y, width, height], flags) = bounds.map_or(
                ([0; 4], SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE),
                |bounds| (bounds, SWP_SHOWWINDOW),
            );
            let was_floating = self.host.floating.enabled.replace(true);
            if SetWindowPos(self.hwnd, HWND_TOPMOST, x, y, width, height, flags) == 0 {
                self.host.floating.enabled.set(was_floating);
                return;
            }
            SetForegroundWindow(self.hwnd);
        }
    }

    fn create(
        w: &Window,
        s: &Settings,
        private: bool,
        size: Option<(i32, i32)>,
        ex_style: WINDOW_EX_STYLE,
        show: SHOW_WINDOW_CMD,
        no_address_menu_clipboard: bool,
    ) -> Result<Self, String> {
        unsafe {
            let floating = ex_style & WS_EX_TOPMOST != 0;
            let [x, y, width, height] = initial_bounds(w.bounds, size, floating);
            let instance = GetModuleHandleW(null());
            let hwnd = CreateWindowExW(
                ex_style,
                CLASS,
                caption(w, private).as_ptr(),
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                x,
                y,
                width,
                height,
                null_mut(),
                null_mut(),
                instance,
                null(),
            );
            if hwnd.is_null() {
                return Err(format!(
                    "Could not open the browser window. {}",
                    io::Error::last_os_error()
                ));
            }
            let edit = CreateWindowExW(
                0,
                w!("EDIT"),
                null(),
                WS_CHILD | WS_TABSTOP | WS_CLIPSIBLINGS | ES_AUTOHSCROLL as u32,
                0,
                0,
                0,
                0,
                hwnd,
                100usize as HMENU,
                instance,
                null(),
            );
            if edit.is_null() {
                let err = io::Error::last_os_error();
                DestroyWindow(hwnd);
                return Err(format!("Could not create the address field. {err}"));
            }
            SendMessageW(edit, EM_SETLIMITTEXT, 65_535, 0);
            if SetWindowSubclass(
                edit,
                Some(edit_proc),
                1,
                usize::from(no_address_menu_clipboard),
            ) == 0
            {
                if no_address_menu_clipboard {
                    let err = io::Error::last_os_error();
                    DestroyWindow(hwnd);
                    return Err(format!(
                        "Could not disable address menu clipboard access. {err}"
                    ));
                }
                SendMessageW(
                    edit,
                    EM_SETCUEBANNER,
                    1,
                    w!("Search or enter URL") as LPARAM,
                );
            }
            let tooltip = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                TOOLTIPS_CLASSW,
                null(),
                WS_POPUP | TTS_NOPREFIX,
                0,
                0,
                0,
                0,
                hwnd,
                null_mut(),
                instance,
                null(),
            );
            let host = Rc::new(Host {
                edit,
                edit_font: Cell::new((0, null_mut())),
                private,
                floating: floating::Sizing::new(floating),
                view: RefCell::default(),
                bookmarks: RefCell::default(),
                content_panel: Cell::default(),
                side_panel: Default::default(),
                hover: Cell::default(),
                clock: Default::default(),
                transitions: transitions::Transitions::default(),
                caption_hover: Cell::default(),
                caption_pressed: Cell::default(),
                preview: preview::Preview::default(),
                bookmark_flyouts: Default::default(),
                restore_preview: restore_preview::RestorePreview::default(),
                keyboard: keyboard::Navigation::default(),
                press: Cell::default(),
                bookmark_drag: Default::default(),
                selected_tabs: RefCell::default(),
                drag_motion: Default::default(),
                group_motion: Default::default(),
                middle_press: Cell::default(),
                wheel: wheel::Wheel::default(),
                resize: resize::Resize::default(),
                refresh_theme: Cell::new(true),
                backdrop_height: Cell::default(),
                colors: Cell::default(),
                input_method: Cell::default(),
                empty: Cell::new(true),
                notice: Cell::new(null_mut()),
                show_on_activation: Cell::default(),
                site: Cell::default(),
                writing: Cell::default(),
                address: Cell::default(),
                load_progress: Default::default(),
                address_paint: Cell::default(),
                strip: Default::default(),
            });
            HOSTS.with(|hosts| hosts.borrow_mut().insert(hwnd, host.clone()));
            let mut frame = Self {
                hwnd,
                edit,
                fullscreen: false,
                page_fullscreen: None,
                dislike_cache: crate::dislikes::Cache::default(),
                host,
                tooltip,
                tips: Vec::new(),
                address_accessibility: accessibility::AddressEdit::new(edit, s),
                link_drop: drop_links::Registration::new(hwnd),
                before: WINDOWPLACEMENT {
                    length: size_of::<WINDOWPLACEMENT>() as u32,
                    ..Default::default()
                },
            };
            caption::suppress_native_paint(hwnd);
            SetWindowPos(
                hwnd,
                null_mut(),
                0,
                0,
                0,
                0,
                NO_REORDER | SWP_NOMOVE | SWP_NOSIZE | SWP_FRAMECHANGED,
            );
            frame.sync(w, s);
            ShowWindow(hwnd, show);
            frame.sync(w, s);
            UpdateWindow(hwnd);
            Ok(frame)
        }
    }

    pub fn sync(&mut self, w: &Window, s: &Settings) -> (RECT, Option<RECT>) {
        let previewed = self.host.resize.clear_preview();
        let old = self.host.view.borrow().clone();
        let prev = old.as_deref();
        let bookmarks = self.host.bookmarks.borrow().clone();
        unsafe {
            let shortcuts_changed = prev.is_some_and(|v| v.settings.shortcuts != s.shortcuts);
            if shortcuts_changed {
                self.address_accessibility.update_shortcut(s, true);
            }
            let mut client = RECT::default();
            GetClientRect(self.hwnd, &mut client);
            let dpi = GetDpiForWindow(self.hwnd);
            let geometry = (client.right, client.bottom, dpi, self.fullscreen);
            let side_panel = !self.host.private
                && !self.host.floating.enabled.get()
                && w.side_panel.is_some_and(|section| {
                    self.host.side_panel.prepare(self.hwnd, section).is_ok()
                });
            let focused = GetFocus() == self.edit;
            let before = prev.and_then(|v| v.window.active_tab());
            let after = w.active_tab();
            let address = if self.address_is_composing() {
                Address::Typing
            } else {
                self.host.address.get()
            };
            let refresh_address = address.should_refresh(focused, before, after);
            if refresh_address {
                self.reset_address(after);
                if focused {
                    SendMessageW(self.edit, EM_SETSEL, 0, -1);
                }
            }
            let theme_changed = self.host.refresh_theme.replace(false)
                || prev.is_none_or(|v| {
                    v.settings.theme != s.theme
                        || v.settings.mica != s.mica
                        || v.settings.gpu_strip != s.gpu_strip
                        || v.settings.accent != s.accent
                });
            if theme_changed {
                self.apply_theme(s);
            }
            let repaint_page = theme_changed
                || prev.is_some_and(|old| {
                    old.settings.home_sites != s.home_sites
                        || old.settings.new_tab_background != s.new_tab_background
                });
            let reactivated = self.host.show_on_activation.replace(false);
            if let Some(v) = prev {
                if !theme_changed
                    && !reactivated
                    && !previewed
                    && v.geometry == geometry
                    && v.side_panel == side_panel
                    && v.matches_settings(s)
                    && Rc::ptr_eq(&v.bookmarks, &bookmarks)
                    && v.matches_window(w)
                    && v.matches_site_mutes(s)
                {
                    self.host
                        .side_panel
                        .place(self.hwnd, v.layout.side_panel, dpi);
                    return child_bounds(self.hwnd, &v.layout, dpi, self.fullscreen);
                }
            }
            let view = Rc::new(Snapshot::for_profile(
                w,
                s,
                geometry,
                self.host.private,
                side_panel,
                prev,
                bookmarks,
            ));
            if view.settings.tab_previews {
                self.host.preview.reconcile(self.hwnd, prev, &view);
            } else {
                self.host.preview.cancel(self.hwnd);
            }
            let unchanged_layout = prev.filter(|old| Rc::ptr_eq(&view.layout, &old.layout));
            if let Some(old) = prev.filter(|_| unchanged_layout.is_none()) {
                if old.window.active != w.active || old.window.workspace != w.workspace {
                    self.clear_tab_selection();
                } else {
                    let previous = self.host.selected_tabs.borrow().clone();
                    if !previous.is_empty() {
                        let mut next: HashSet<_> = w
                            .visible_tabs()
                            .filter_map(|tab| previous.contains(&tab.id).then_some(tab.id))
                            .collect();
                        if next.len() == 1 && next.contains(&w.active) {
                            next.clear();
                        }
                        self.replace_tab_selection(&previous, next);
                    }
                }
            }
            let old_focus = if unchanged_layout.is_none() {
                self.host.keyboard.focused_target(self.hwnd)
            } else {
                None
            };
            if unchanged_layout.is_none() {
                clear_tab_drop_marker(self.hwnd);
                if let Some(old) = prev {
                    self.host.group_motion.change(self.hwnd, old, &view);
                    // A cross-window snap already owns the strip animation.
                    self.host.transitions.tabs_changed(
                        self.hwnd,
                        old,
                        &view,
                        !previewed
                            && GetCapture().is_null()
                            && !self.host.group_motion.flying()
                            && self.host.drag_motion.held_tab().is_none(),
                    );
                }
                self.host.keyboard.reconcile(&view);
            }
            if let Some(old) = prev.filter(|old| {
                !s.vertical
                    && !self.fullscreen
                    && old.window.active != w.active
                    && view.window.tabs.iter().any(|t| t.id == old.window.active)
            }) {
                self.host.transitions.switched(
                    self.hwnd,
                    &view.layout,
                    old.window.active,
                    w.active,
                );
            }
            self.host.view.replace(Some(view.clone()));
            if refresh_address && [before, after].into_iter().flatten().any(|tab| tab.servo) {
                InvalidateRect(self.edit, null(), 1);
            }
            self.host.load_progress.changed(self.hwnd, prev, &view);
            let caption_height = view.layout.controls[0].0.bottom;
            if theme_changed
                || prev.is_none_or(|old| {
                    old.layout.controls[0].0.bottom != caption_height
                        || old.settings.vertical != s.vertical
                })
            {
                self.apply_backdrop(s, caption_height);
            }
            if caption_changed(before, after) {
                SetWindowTextW(self.hwnd, caption(w, self.host.private).as_ptr());
            }
            self.host.scale_edit(dpi);
            if self.fullscreen
                && (reactivated
                    || shortcuts_changed
                    || prev.is_none_or(|v| v.geometry != geometry)
                    || before.map(|tab| tab.id) != after.map(|tab| tab.id)
                    || (before.map(|tab| (&tab.url, tab.servo))
                        != after.map(|tab| (&tab.url, tab.servo))
                        && fullscreen_origin(before) != fullscreen_origin(after)))
            {
                self.show_notice(&view);
            }
            let r = view.layout.address;
            self.host
                .side_panel
                .place(self.hwnd, view.layout.side_panel, dpi);
            if previewed
                || prev.is_none_or(|old| {
                    old.geometry.3 != self.fullscreen || !same_rect(old.layout.address, r)
                })
            {
                resize::place_edit(self.edit, r, self.fullscreen);
            }
            if let Some(old) = prev.filter(|_| unchanged_layout.is_none()) {
                accessibility::layout_changed(
                    self.hwnd,
                    old,
                    &view,
                    old_focus,
                    self.host.keyboard.focused_target(self.hwnd),
                );
            }
            if let Some(old) = prev {
                accessibility::properties_changed(self.hwnd, old, &view);
            }
            if let Some(old) =
                unchanged_layout.filter(|_| !repaint_page && !reactivated && !previewed)
            {
                if !view.same_dormant_tab_tooltips(old, self.host.private) {
                    self.update_tips(&view, Some(old));
                }
                view.changed_controls(old, |action| {
                    if action == Action::SiteInfo {
                        self.refresh_site_tip(&view);
                    }
                    redraw_action(self.hwnd, &view.layout, action);
                });
            } else {
                self.update_tips(&view, prev);
                let damage = prev
                    .filter(|_| !repaint_page && !reactivated && !previewed)
                    .and_then(|old| view.toolbar_damage(old));
                InvalidateRect(
                    self.hwnd,
                    damage.as_ref().map_or(null(), std::ptr::from_ref),
                    0,
                );
            }
            child_bounds(self.hwnd, &view.layout, dpi, self.fullscreen)
        }
    }

    pub(super) fn selected_tab_changed(&self, id: u64) -> bool {
        self.host
            .view
            .borrow()
            .as_ref()
            .is_some_and(|view| view.window.active != id)
    }

    pub(super) fn update_restore_preview(
        &self,
        window: &Window,
        bounds: RECT,
        previews_enabled: bool,
        start: bool,
    ) {
        self.host.restore_preview.update(
            self.hwnd,
            window,
            bounds,
            previews_enabled && !self.host.private && !self.fullscreen,
            start,
        );
    }

    pub(super) fn showing_restore_preview(&self, id: u64) -> bool {
        self.host.restore_preview.showing(id)
    }

    pub(super) fn clear_restore_preview(&self, id: Option<u64>) -> bool {
        self.host.restore_preview.clear(id)
    }

    pub(super) fn retire_missing_restore_preview(&self) -> bool {
        self.host.restore_preview.retire_if_missing()
    }

    pub(super) fn keep_first_restore_source(&self, id: u64, url: &str, new_document: bool) -> bool {
        self.host
            .restore_preview
            .keeps_first_source(id, url, new_document)
    }

    pub(super) fn watch_restored_navigation(
        &self,
        window: u64,
        id: u64,
        view: &engine::View,
    ) -> bool {
        self.host.restore_preview.watch(window, id, view)
    }

    pub(super) fn refresh_system_appearance(&self) {
        if !self.host.refresh_theme.replace(false) {
            return;
        }
        let view = self.host.view.borrow().clone();
        let Some(view) = view else {
            return;
        };
        unsafe {
            self.apply_theme(&view.settings);
            self.apply_backdrop(&view.settings, view.layout.controls[0].0.bottom);
            InvalidateRect(self.hwnd, null(), 0);
        }
    }

    unsafe fn apply_theme(&self, settings: &Settings) {
        let theme = ui::theme::Theme::from_settings(settings, self.host.private);
        theme.register(self.hwnd);
        self.host.side_panel.refresh_theme();
        let dark = i32::from(theme.dark);
        DwmSetWindowAttribute(
            self.hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            std::ptr::from_ref(&dark).cast(),
            size_of::<i32>() as u32,
        );
        self.apply_window_corners();
        self.host.colors.set((theme.text, theme.field));
        InvalidateRect(self.edit, null(), 1);
        let notice = self.host.notice.get();
        if !notice.is_null() {
            InvalidateRect(notice, null(), 0);
        }
    }

    unsafe fn apply_backdrop(&self, settings: &Settings, caption_height: i32) {
        let set_backdrop = |kind: DWM_SYSTEMBACKDROP_TYPE| {
            DwmSetWindowAttribute(
                self.hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE as u32,
                std::ptr::from_ref(&kind).cast(),
                size_of::<DWM_SYSTEMBACKDROP_TYPE>() as u32,
            ) >= 0
        };
        // Expose the backing material only after both DWM calls succeed.
        // Windows supplies its own material fallback when transparency is disabled.
        // Vertical mode puts the address edit in the first row. Keep that
        // row opaque instead of extending glass under a native child HWND.
        let title_height = if settings.vertical { 0 } else { caption_height };
        let margins = MARGINS {
            cyTopHeight: title_height,
            ..Default::default()
        };
        if settings.mica
            && caption_height > 0
            && !ui::high_contrast()
            && set_backdrop(DWMSBT_MAINWINDOW)
            && DwmExtendFrameIntoClientArea(self.hwnd, &margins) >= 0
        {
            self.host.backdrop_height.set(title_height);
        } else {
            set_backdrop(DWMSBT_NONE);
            if self.host.backdrop_height.replace(0) != 0 {
                DwmExtendFrameIntoClientArea(self.hwnd, &MARGINS::default());
            }
        }
    }

    unsafe fn apply_window_corners(&self) {
        // DWM handles maximized and snapped windows. Borderless fullscreen is
        // an application state, so suppress rounding until the frame returns.
        let preference = if self.fullscreen {
            DWMWCP_DONOTROUND
        } else {
            DWMWCP_ROUND
        };
        DwmSetWindowAttribute(
            self.hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            std::ptr::from_ref(&preference).cast(),
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );
    }

    pub fn keyboard(&self, key: u16, shift: bool, repeated: bool) -> keyboard::Result {
        if key == VK_ESCAPE && self.host.press.get().is_some_and(|press| press.dragging) {
            unsafe { cancel_drag(self.hwnd, &self.host) };
            return keyboard::Result::Handled;
        }
        if key == VK_ESCAPE && !self.fullscreen && self.clear_tab_selection() {
            return keyboard::Result::Handled;
        }
        let Some(view) = self.host.view.borrow().clone() else {
            return keyboard::Result::Unhandled;
        };
        unsafe {
            self.host
                .keyboard
                .key(self.hwnd, &self.host, &view, key, shift, repeated)
        }
    }

    pub(super) fn menu_anchor(&self) -> Option<(i32, i32)> {
        let anchor = |layout: &ui::Layout| {
            layout
                .hits
                .iter()
                .find(|(_, action)| *action == Action::Menu)?;
            // Match the download panel's web content edge, even in split view.
            let dpi = unsafe { GetDpiForWindow(self.hwnd) };
            let (first, second) = child_bounds(self.hwnd, layout, dpi, self.fullscreen);
            Some((second.unwrap_or(first).right, layout.toolbar_bottom()))
        };
        if let Some((layout, _)) = self.host.resize.layout.borrow().as_ref() {
            return anchor(layout);
        }
        let view = self.host.view.borrow();
        anchor(&view.as_ref()?.layout)
    }

    pub(super) fn track_chrome_menu<T>(&self, show: impl FnOnce() -> Option<T>) -> Option<T> {
        let focus_before = unsafe { GetFocus() };
        let target_before = unsafe { self.host.keyboard.focused_target(self.hwnd) };
        let selected = show();
        if selected.is_some() {
            return selected;
        }
        unsafe {
            // A dismissed native menu may temporarily release keyboard focus.
            // Leave focus alone if the user activated another window or control.
            if GetActiveWindow() != self.hwnd || GetForegroundWindow() != self.hwnd {
                return None;
            }
            let current = GetFocus();
            if current.is_null() && focus_before == self.edit && IsWindowVisible(self.edit) != 0 {
                SetFocus(self.edit);
            } else if (current.is_null() || current == self.hwnd)
                && self.host.keyboard.focused_target(self.hwnd).is_none()
            {
                let view = self.host.view.borrow().clone();
                if let (Some(target), Some(view)) = (target_before, view) {
                    if let Some(control) =
                        keyboard::layout_controls(&view.layout, view.settings.vertical)
                            .find(|control| control.target == target)
                    {
                        self.host.keyboard.focus_control(self.hwnd, &view, control);
                    }
                }
            }
        }
        None
    }

    pub fn refresh_preview<'a>(
        &self,
        env: Option<&ICoreWebView2Environment>,
        core: impl FnOnce(u64) -> Option<&'a ICoreWebView2>,
    ) {
        unsafe {
            self.host.preview.refresh(self.hwnd, &self.host, env, core);
        }
    }

    pub(super) fn prune_favicons(&self) {
        self.host.strip.prune_favicons();
    }

    pub fn redraw_tab(&self, id: u64) {
        let current = self.host.view.borrow().clone();
        if let Some(view) = current {
            unsafe { redraw_action(self.hwnd, &view.layout, Action::Select(id)) };
        }
    }

    pub fn show_preview(&self, id: u64) {
        let Some(view) = self.host.view.borrow().clone() else {
            return;
        };
        unsafe {
            self.host.preview.request(self.hwnd, &self.host, &view, id);
        }
    }

    pub(super) fn can_focus_new_content(&self) -> bool {
        let mut foreground = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        unsafe {
            // A controller can finish opening after the user has moved focus
            // or a native dialog has become active.
            GetForegroundWindow() == self.hwnd
                && IsWindowEnabled(self.hwnd) != 0
                && GetGUIThreadInfo(0, &mut foreground) != 0
                && foreground.hwndActive == self.hwnd
                && foreground.hwndCapture.is_null()
                && foreground.flags
                    & (GUI_INMENUMODE | GUI_INMOVESIZE | GUI_POPUPMENUMODE | GUI_SYSTEMMENUMODE)
                    == 0
                && (foreground.hwndFocus.is_null() || foreground.hwndFocus == self.hwnd)
                && self.host.keyboard.focused_target(self.hwnd).is_none()
        }
    }

    pub fn focus_address(&self) {
        unsafe {
            SetFocus(self.edit);
            SendMessageW(self.edit, EM_SETSEL, 0, -1);
        }
    }

    pub(super) fn show_address_error(&self, message: &str) {
        ui::dialog::info(self.hwnd, "Astra", message);
        // The modal notice can leave focus on the frame. Restore the draft's
        // focus before queued blur processing refreshes the native address edit.
        if self.host.address.get() == Address::Typing
            && unsafe { GetActiveWindow() == self.hwnd && GetFocus() != self.edit }
        {
            self.focus_address();
        }
    }

    pub(super) fn focused_address_draft(&self) -> Option<String> {
        (self.host.address.get() == Address::Typing && unsafe { GetFocus() } == self.edit)
            .then(|| self.text())
    }

    pub fn address_is_composing(&self) -> bool {
        self.host.input_method.get().active()
    }

    pub fn text(&self) -> String {
        String::from_utf16_lossy(&window_text(self.edit))
    }

    pub fn search_site(&self) -> Option<crate::site_search::Site> {
        self.host.site.get()
    }

    pub fn set_search_site(&self, site: Option<crate::site_search::Site>, text: &str) {
        self.set_text(text);
        self.host.site.set(site);
        self.host.address.set(Address::Typing);
        unsafe {
            self.host.site_margin(GetDpiForWindow(self.edit));
            SendMessageW(self.edit, EM_SETSEL, 0, -1);
        }
    }

    pub fn set_text(&self, text: &str) {
        if self.host.site.take().is_some() {
            unsafe {
                self.host.site_margin(GetDpiForWindow(self.edit));
            }
        }
        let was_writing = self.host.writing.replace(true);
        unsafe { SetWindowTextW(self.edit, wide(text).as_ptr()) };
        self.host.writing.set(was_writing);
        self.host.address.set(Address::Following);
    }

    pub(super) fn reset_address(&self, tab: Option<&Tab>) {
        // The launch address is a hint. The native edit holds the next input.
        self.set_text(tab.filter(|tab| !tab.servo).map_or("", |tab| &tab.url));
    }

    pub fn bounds(&self) -> Option<[i32; 4]> {
        let mut r = RECT::default();
        unsafe {
            if self.fullscreen
                || IsIconic(self.hwnd) != 0
                || IsZoomed(self.hwnd) != 0
                || GetWindowRect(self.hwnd, &mut r) == 0
            {
                return None;
            }
        }
        Some([r.left, r.top, r.right - r.left, r.bottom - r.top])
    }

    pub fn toggle_topmost(&mut self) {
        unsafe {
            let topmost = GetWindowLongW(self.hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST != 0;
            let after = if topmost {
                HWND_NOTOPMOST
            } else {
                HWND_TOPMOST
            };
            SetWindowPos(
                self.hwnd,
                after,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }

    pub(super) fn page_fullscreen_changed(&mut self, id: u64, on: bool) {
        if on {
            if !self.fullscreen {
                self.toggle_fullscreen();
                if self.fullscreen {
                    self.page_fullscreen = Some(id);
                }
            }
        } else if self.page_fullscreen == Some(id) {
            self.toggle_fullscreen();
        }
    }

    pub(super) fn retain_page_fullscreen(&mut self, visible_tab: Option<u64>) {
        if self.page_fullscreen.is_some() && self.page_fullscreen != visible_tab {
            self.toggle_fullscreen();
        }
    }

    pub fn toggle_fullscreen(&mut self) {
        self.page_fullscreen = None;
        unsafe {
            if self.fullscreen {
                self.restore_windowed();
                return;
            }
            if GetWindowPlacement(self.hwnd, &mut self.before) == 0 {
                return;
            }
            let Some(info) = monitor_info(MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST))
            else {
                return;
            };
            let bounds = info.rcMonitor;
            self.fullscreen = true;
            self.apply_window_corners();
            if GetFocus() == self.edit {
                SetFocus(self.hwnd);
            }
            // Preserve the original showCmd and normal bounds. A maximized
            // frame has invisible resize borders beyond the work area.
            // Remove its maximized state before sizing to the full monitor.
            if IsZoomed(self.hwnd) != 0 {
                ShowWindow(self.hwnd, SW_RESTORE);
            }
            let style = GetWindowLongW(self.hwnd, GWL_STYLE) as u32;
            SetWindowLongW(self.hwnd, GWL_STYLE, (style & !WS_OVERLAPPEDWINDOW) as i32);
            let mut actual = RECT::default();
            if place_window_rect(self.hwnd, bounds, NO_REORDER | SWP_FRAMECHANGED)
                && GetWindowRect(self.hwnd, &mut actual) != 0
                && GetWindowLongW(self.hwnd, GWL_STYLE) as u32 & WS_OVERLAPPEDWINDOW == 0
                && same_rect(actual, bounds)
            {
                mark_shell_fullscreen(self.hwnd, true);
            } else {
                // A failed transition must keep chrome and the saved placement
                // available, and must not register an HTML fullscreen owner.
                self.restore_windowed();
            }
        }
    }

    unsafe fn restore_windowed(&mut self) {
        self.host.dismiss_notice();
        self.fullscreen = false;
        let style = GetWindowLongW(self.hwnd, GWL_STYLE) as u32;
        SetWindowLongW(self.hwnd, GWL_STYLE, (style | WS_OVERLAPPEDWINDOW) as i32);
        SetWindowPlacement(self.hwnd, &self.before);
        SetWindowPos(
            self.hwnd,
            null_mut(),
            0,
            0,
            0,
            0,
            NO_REORDER | SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE,
        );
        self.apply_window_corners();
        mark_shell_fullscreen(self.hwnd, false);
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        bookmark_folder::end_drag(self.hwnd);
        ui::theme::Theme::forget(self.hwnd);
        HOSTS.with(|hosts| hosts.borrow_mut().remove(&self.hwnd));
        unsafe {
            // Retire timers, drag state and borrowed pane handles before
            // releasing COM objects, which may dispatch nested messages.
            self.host.clock.shutdown();
            self.host.load_progress.stop(self.hwnd);
            clear_tab_drop_marker(self.hwnd);
            self.host.preview.cancel(self.hwnd);
            self.host.restore_preview.clear(None);
            self.host.dismiss_notice();
            self.host.strip.release();
            self.host.resize.shutdown(self.hwnd);
            self.address_accessibility.clear();
            drop(self.link_drop.take());
            // Windows tears down the owned tooltip and child EDIT first.
            DestroyWindow(self.hwnd);
            let (_, font) = self.host.edit_font.replace((0, null_mut()));
            if !font.is_null() {
                DeleteObject(font);
            }
        }
    }
}

fn window_text(hwnd: HWND) -> Vec<u16> {
    unsafe {
        let len = GetWindowTextLengthW(hwnd).max(0).saturating_add(1);
        let mut buf = vec![0; len as usize];
        let copied = GetWindowTextW(hwnd, buf.as_mut_ptr(), len);
        buf.truncate(copied as usize);
        buf
    }
}

fn release_side_button(wid: u64, wp: WPARAM) -> LRESULT {
    let action = match (wp >> 16) as u16 {
        XBUTTON1 => Action::Back,
        XBUTTON2 => Action::Forward,
        _ => return 1,
    };
    queue(Msg::Act(wid, action));
    1
}

// The stock cue banner uses the system gray text color, which can be
// unreadable on a dark custom background. Leave all text and IME handling
// to EDIT. Draw the hint or resting address with the same renderer as tabs.
unsafe extern "system" fn edit_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    reference_data: usize,
) -> LRESULT {
    let address_menu_clipboard = reference_data == 0;
    if msg == WM_CONTEXTMENU && (wp as HWND == hwnd || !address_menu_clipboard) {
        let window = host(GetParent(hwnd)).and_then(|state| {
            if state.input_method.get().active() {
                return None;
            }
            let view = state.view.borrow();
            view.as_ref().map(|view| view.window.id)
        });
        if let Some(wid) = window {
            use crate::spelling::AddressMenu;
            match crate::spelling::context_menu(hwnd, lp, window_text, address_menu_clipboard) {
                Some(AddressMenu::CopyClean(url)) => queue(Msg::CopyCleanAddress(wid, url)),
                Some(AddressMenu::PasteGo) => queue(Msg::Act(wid, Action::PasteGo)),
                Some(AddressMenu::Handled) => {}
                // The default EDIT popup can query clipboard formats on its own.
                None if !address_menu_clipboard => {}
                None => return DefSubclassProc(hwnd, msg, wp, lp),
            }
            return 0;
        }
        if !address_menu_clipboard {
            return 0;
        }
    }
    if msg == WM_NCDESTROY {
        RemoveWindowSubclass(hwnd, Some(edit_proc), id);
    }
    match msg {
        WM_XBUTTONDOWN | WM_XBUTTONDBLCLK => return 1,
        WM_XBUTTONUP => {
            let window = host(GetParent(hwnd)).and_then(|state| {
                let view = state.view.borrow();
                view.as_ref().map(|view| view.window.id)
            });
            if let Some(wid) = window {
                return release_side_button(wid, wp);
            }
        }
        _ => {}
    }
    if matches!(msg, WM_MOUSEWHEEL | WM_MOUSEHWHEEL) {
        let frame = GetParent(hwnd);
        if let Some(state) = host(frame) {
            let view = state.view.borrow().clone();
            if let Some(view) = view {
                let interim = state.resize.layout.borrow().clone();
                let layout = interim.as_ref().map_or(&view.layout, |(layout, _)| layout);
                if wheel::handle(frame, &state, &view, layout, msg, wp, lp) {
                    return 0;
                }
            }
        }
    }
    if let Some(event) = keyboard::ImeEvent::from_message(msg, wp, lp) {
        return event.dispatch(hwnd, msg, wp, lp);
    }
    if msg == WM_UNICHAR {
        return keyboard::unicode_char(hwnd, wp, lp);
    }
    let result = DefSubclassProc(hwnd, msg, wp, lp);
    if msg == WM_CHAR
        && wp < 128
        && (wp as u8).is_ascii_alphanumeric()
        && GetWindowTextLengthW(hwnd) <= 16
    {
        if let Some(state) = host(GetParent(hwnd)).filter(|s| {
            s.site.get().is_none() && !s.input_method.get().active() && !s.writing.get()
        }) {
            let text = window_text(hwnd);
            let n = text.len();
            if SendMessageW(hwnd, EM_GETSEL, 0, 0) as usize == (n | n << 16) {
                if let Some(suffix) = crate::site_search::suffix(&String::from_utf16_lossy(&text)) {
                    state.writing.set(true);
                    SendMessageW(hwnd, EM_REPLACESEL, 1, wide(suffix).as_ptr() as LPARAM);
                    SendMessageW(hwnd, EM_SETSEL, n, -1);
                    state.writing.set(false);
                }
            }
        }
    }
    if matches!(msg, WM_SETFOCUS | WM_KILLFOCUS) {
        InvalidateRect(hwnd, null(), 0);
    }
    if !matches!(msg, WM_PAINT | WM_PRINTCLIENT) {
        return result;
    }
    let filled = GetWindowTextLengthW(hwnd) != 0;
    let Some(state) = host(GetParent(hwnd)) else {
        return result;
    };
    let site = state.site.get();
    if site.is_none() && filled && (GetFocus() == hwnd || ui::high_contrast()) {
        return result;
    }
    if state.input_method.get().active() {
        return result;
    }
    let dc = if msg == WM_PRINTCLIENT {
        wp as HDC
    } else {
        GetDC(hwnd)
    };
    let saved = SaveDC(dc);
    if saved != 0 {
        let hidden = GetFocus() == hwnd && HideCaret(hwnd) != 0;
        let mut r = RECT::default();
        GetClientRect(hwnd, &mut r);
        r.left += pixels(2, GetDpiForWindow(hwnd));
        let (fg, bg) = state.colors.get();
        let hint = if ui::high_contrast() {
            fg
        } else {
            let channel =
                |shift: u32| (((fg >> shift & 255) * 3 + (bg >> shift & 255)) / 4) << shift;
            channel(0) | channel(8) | channel(16)
        };
        SetTextColor(dc, hint);
        SetBkMode(dc, TRANSPARENT as i32);
        SelectObject(dc, SendMessageW(hwnd, WM_GETFONT, 0, 0) as HFONT);
        if let Some(site) = site {
            r.right = (SendMessageW(hwnd, EM_GETMARGINS, 0, 0) as i32 & 0xffff)
                - pixels(4, GetDpiForWindow(hwnd));
            let label = wide(&format!("Search {}  |", site.name()));
            ui::text::label(
                dc,
                &label[..label.len() - 1],
                &mut r,
                DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
            );
        } else if filled {
            // Native editing retains the caret, selection, scrolling and IME.
            // Keep long or scrolled URLs on that path to preserve visible origin.
            if GetWindowTextLengthW(hwnd) <= 2048
                && SendMessageW(hwnd, EM_GETFIRSTVISIBLELINE, 0, 0) == 0
            {
                r.left = 0;
                SetTextColor(dc, fg);
                ui::text::resting_address(dc, &window_text(hwnd), r, bg);
            }
        } else {
            let launch = if GetFocus() == hwnd {
                None
            } else {
                state
                    .view
                    .borrow()
                    .as_ref()
                    .and_then(|view| view.window.active_tab())
                    .and_then(Tab::servo_launch_address)
            };
            let hints = match &launch {
                Some(launch) => [launch.as_str(), "WebRust2 · Launch address", "WebRust2"],
                None => [
                    "Search or enter a web address",
                    "Search or enter URL",
                    "Search",
                ],
            };
            for hint in hints {
                let text = wide(hint);
                let count = text.len() as i32 - 1;
                let mut ext = SIZE::default();
                if GetTextExtentPoint32W(dc, text.as_ptr(), count, &mut ext) != 0
                    && ext.cx <= r.right - r.left
                {
                    ui::text::label(
                        dc,
                        &text[..count as usize],
                        &mut r,
                        DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
                    );
                    break;
                }
            }
        }
        RestoreDC(dc, saved);
        if hidden {
            ShowCaret(hwnd);
        }
    }
    if msg == WM_PAINT {
        ReleaseDC(hwnd, dc);
    }
    result
}

fn fullscreen_origin(tab: Option<&Tab>) -> String {
    if let Some(launch) = tab.and_then(Tab::servo_launch_address) {
        return launch;
    }
    let name = tab
        .map(|t| model::navigation::origin(&t.url))
        .unwrap_or_default();
    if tab.is_none_or(|t| t.url.is_empty()) {
        "Astra".into()
    } else if name.is_empty() || name.len() > 512 {
        "Origin unavailable".into()
    } else {
        name
    }
}

fn exit_hint(s: &Settings) -> (String, bool) {
    let shortcut = model::shortcuts::display(Action::Escape, s)
        .or_else(|| model::shortcuts::display(Action::Fullscreen, s));
    match shortcut {
        Some(key) => (format!("Press {key} to exit full screen"), true),
        None => ("Click here to exit full screen".into(), false),
    }
}

impl Frame {
    unsafe fn show_notice(&self, view: &Snapshot) {
        self.host.dismiss_notice();
        if IsIconic(self.hwnd) != 0 || GetActiveWindow() != self.hwnd {
            return;
        }
        let dpi = view.geometry.2;
        let mut bounds = RECT::default();
        if GetWindowRect(self.hwnd, &mut bounds) == 0 {
            return;
        }
        let dc = GetDC(self.hwnd);
        if dc.is_null() {
            return;
        }
        let old = SelectObject(dc, self.host.edit_font.get().1);
        let pad = pixels(18, dpi);
        let max_width = (bounds.right - bounds.left - pad * 4).clamp(1, pixels(600, dpi).max(1));
        let mut text = Vec::new();
        // Keep the whole serialized ASCII origin visible, including the
        // registrable domain and port even for an unusually long host.
        let (hint, keyboard_exit) = exit_hint(&view.settings);
        for line in [fullscreen_origin(view.window.active_tab()), hint] {
            let encoded: Vec<u16> = line.encode_utf16().collect();
            let mut rest = &encoded[..];
            while !rest.is_empty() {
                let mut fits = 0;
                let mut ext = SIZE::default();
                GetTextExtentExPointW(
                    dc,
                    rest.as_ptr(),
                    rest.len() as i32,
                    max_width,
                    &mut fits,
                    null_mut(),
                    &mut ext,
                );
                let (part, tail) = rest.split_at((fits.max(1) as usize).min(rest.len()));
                if !text.is_empty() {
                    text.push(b'\n' as u16);
                }
                text.extend_from_slice(part);
                rest = tail;
            }
        }
        let mut size = RECT::default();
        DrawTextW(
            dc,
            text.as_ptr(),
            text.len() as i32,
            &mut size,
            DT_CALCRECT | DT_NOPREFIX,
        );
        SelectObject(dc, old);
        ReleaseDC(self.hwnd, dc);
        text.push(0);
        let width = size.right + 2 * pad;
        let height = size.bottom + pixels(22, dpi);
        let popup = CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            NOTICE_CLASS,
            text.as_ptr(),
            WS_POPUP | WS_BORDER,
            bounds.left + (bounds.right - bounds.left - width) / 2,
            bounds.top + pad,
            width,
            height,
            self.hwnd,
            null_mut(),
            GetModuleHandleW(null()),
            null(),
        );
        if popup.is_null() {
            return;
        }
        self.host.notice.set(popup);
        // Keep the native exit target available if there is no shortcut.
        if keyboard_exit {
            SetTimer(popup, 1, 4000, None);
        }
        motion::apply_popup_preference(popup);
        ShowWindow(popup, SW_SHOWNOACTIVATE);
        UpdateWindow(popup);
    }
}

unsafe extern "system" fn notice_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(state) = host(GetWindow(hwnd, GW_OWNER)) else {
        return DefWindowProcW(hwnd, msg, wp, lp);
    };
    match msg {
        WM_MOUSEACTIVATE => return MA_NOACTIVATE as LRESULT,
        WM_ERASEBKGND => return 1,
        WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED | WM_DWMCOMPOSITIONCHANGED => {
            motion::apply_popup_preference(hwnd);
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_PAINT => {
            let text = window_text(hwnd);
            let font = SendMessageW(state.edit, WM_GETFONT, 0, 0);
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut r = RECT::default();
            GetClientRect(hwnd, &mut r);
            let (ink, paper) = state.colors.get();
            SetDCBrushColor(dc, paper);
            FillRect(dc, &r, GetStockObject(DC_BRUSH));
            SetTextColor(dc, ink);
            SetBkMode(dc, TRANSPARENT as i32);
            let old = SelectObject(dc, font as HFONT);
            r.top += pixels(10, GetDpiForWindow(hwnd));
            DrawTextW(
                dc,
                text.as_ptr(),
                text.len() as i32,
                &mut r,
                DT_CENTER | DT_NOPREFIX,
            );
            SelectObject(dc, old);
            EndPaint(hwnd, &ps);
        }
        WM_NCDESTROY if state.notice.get() == hwnd => {
            state.notice.set(null_mut());
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_TIMER | WM_CLOSE | WM_LBUTTONUP if state.notice.get() == hwnd => {
            state.dismiss_notice();
            if msg == WM_LBUTTONUP {
                let current = state.view.borrow().clone();
                if let Some(view) = current.filter(|v| v.geometry.3) {
                    queue(Msg::Act(view.window.id, Action::Fullscreen));
                }
            }
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    0
}

fn dormant_tab_tooltip_text(id: u64, view: &Snapshot, private: bool) -> Option<String> {
    let tab = view.window.tabs.iter().find(|tab| tab.id == id)?;
    let description = ui::TabDormancy::of(tab)?.description();
    Some(if private {
        description.into()
    } else {
        format!("{description}\n{}", page_title(tab))
    })
}

fn tooltip_text(action: Action, view: &Snapshot) -> Option<String> {
    let w = &view.window;
    match action {
        Action::Select(_) => return None, // Tab tips are only registered on tab-strip hits.
        Action::ToggleGroup(id) => {
            let group = w.groups.iter().find(|g| g.id == id)?;
            let verb = if group.collapsed {
                "Expand"
            } else {
                "Collapse"
            };
            return Some(format!("{verb} group · {}", label(&group.name)));
        }
        Action::SiteInfo => return Some(ui::site_tooltip(w.active_tab())),
        _ => {}
    }
    let name = control_label(action, view)?;
    Some(match model::shortcuts::display(action, &view.settings) {
        Some(key) => format!("{name}  ({key})"),
        None => name.into(),
    })
}

fn control_label(action: Action, view: &Snapshot) -> Option<&str> {
    Some(match action {
        Action::Close(_) => "Close tab",
        Action::Back => "Back",
        Action::Forward => "Forward",
        Action::Reload => "Reload",
        Action::Stop => "Stop loading",
        Action::Home => "Home",
        Action::Bookmarks => "Bookmarks",
        Action::BookmarkBarItem(index) => &view.bookmarks.buttons.get(index)?.title,
        Action::BookmarkBarOverflow if view.bookmarks.buttons.is_empty() => "Manage bookmarks",
        Action::BookmarkBarOverflow => "More bookmarks",
        Action::Import => "Import from Chrome or Edge",
        Action::Bookmark => "Bookmark this page",
        Action::Menu => "Astra menu",
        Action::Profiles => "Profiles",
        Action::Downloads => "Downloads",
        Action::Split => {
            if view.window.split.is_some() {
                "Exit split view"
            } else {
                "Split view"
            }
        }
        Action::Extensions => "Extensions",
        Action::PinnedExtension(id) => {
            &view
                .settings
                .toolbar_extensions
                .iter()
                .find(|pin| pin.id == id)?
                .name
        }
        Action::Workspace => "Workspaces",
        Action::NewTab => "New tab",
        Action::SearchTabs => "Search tabs",
        Action::Vertical => {
            if view.settings.vertical {
                "Use horizontal tabs"
            } else {
                "Use vertical tabs"
            }
        }
        Action::CollapseSidebar => {
            if view.settings.collapsed {
                "Expand sidebar"
            } else {
                "Collapse sidebar"
            }
        }
        _ => return None,
    })
}

impl Frame {
    // Redirects and load errors can change the site without moving controls.
    // Keep all other tooltip registrations and buffers intact.
    unsafe fn refresh_site_tip(&mut self, view: &Snapshot) {
        let Some(index) = self
            .tips
            .iter()
            .position(|(hit, _)| view.layout.hits[*hit].1 == Action::SiteInfo)
        else {
            return;
        };
        let (hit, previous) = &mut self.tips[index];
        let mut text = wide(&ui::site_tooltip(view.window.active_tab()));
        if *previous == text {
            return;
        }
        let info = TTTOOLINFOW {
            cbSize: size_of::<TTTOOLINFOW>() as u32,
            hwnd: self.hwnd,
            uFlags: TTF_SUBCLASS | TTF_TRANSPARENT,
            uId: index + 1,
            rect: view.layout.hits[*hit].0,
            lpszText: text.as_mut_ptr(),
            ..Default::default()
        };
        SendMessageW(
            self.tooltip,
            TTM_UPDATETIPTEXTW,
            0,
            (&info as *const TTTOOLINFOW) as LPARAM,
        );
        *previous = text;
    }

    unsafe fn update_tips(&mut self, view: &Snapshot, previous: Option<&Snapshot>) {
        if self.tooltip.is_null() {
            return;
        }
        let mut info = TTTOOLINFOW {
            cbSize: size_of::<TTTOOLINFOW>() as u32,
            hwnd: self.hwnd,
            uFlags: TTF_SUBCLASS | TTF_TRANSPARENT,
            ..Default::default()
        };
        if let Some(old) = previous.filter(|old| {
            view.same_tooltips(old) && view.same_dormant_tab_tooltips(old, self.host.private)
        }) {
            if old.window.active_tab().map(|t| (&t.url, t.failed, t.servo))
                != view
                    .window
                    .active_tab()
                    .map(|t| (&t.url, t.failed, t.servo))
            {
                self.refresh_site_tip(view);
            }
            for (i, &(hit, _)) in self.tips.iter().enumerate() {
                let rect = view.layout.hits[hit].0;
                if !same_rect(old.layout.hits[hit].0, rect) {
                    info.uId = i + 1;
                    info.rect = rect;
                    SendMessageW(
                        self.tooltip,
                        TTM_NEWTOOLRECTW,
                        0,
                        (&info as *const TTTOOLINFOW) as LPARAM,
                    );
                }
            }
            return;
        }
        for id in 1..=self.tips.len() {
            info.uId = id;
            SendMessageW(
                self.tooltip,
                TTM_DELTOOLW,
                0,
                (&info as *const TTTOOLINFOW) as LPARAM,
            );
        }
        self.tips.clear();
        SendMessageW(
            self.tooltip,
            TTM_SETMAXTIPWIDTH,
            0,
            pixels(320, view.geometry.2) as LPARAM,
        );
        let private = self.host.private;
        let show_dormant = view.use_dormant_tab_tooltips(private);
        for (hit, &(rect, action)) in view.layout.hits.iter().enumerate() {
            let name = match action {
                Action::Select(id)
                    if show_dormant
                        && in_tab_strip(
                            &view.layout,
                            POINT {
                                x: rect.left,
                                y: rect.top,
                            },
                        ) =>
                {
                    dormant_tab_tooltip_text(id, view, private)
                }
                _ => tooltip_text(action, view),
            };
            if let Some(name) = name {
                let mut text = wide(&name);
                info.rect = rect;
                info.uId = self.tips.len() + 1;
                info.lpszText = text.as_mut_ptr();
                SendMessageW(
                    self.tooltip,
                    TTM_ADDTOOLW,
                    0,
                    (&info as *const TTTOOLINFOW) as LPARAM,
                );
                self.tips.push((hit, text));
            }
        }
    }
}

fn point(lp: LPARAM) -> POINT {
    POINT {
        x: lp as i16 as i32,
        y: (lp >> 16) as i16 as i32,
    }
}

fn in_tab_strip(layout: &ui::Layout, p: POINT) -> bool {
    if p.x < 0 || p.y < 0 {
        return false;
    }
    if layout.content.left > 0 {
        p.x < layout.content.left
    } else {
        p.y < layout.address.top
    }
}

fn tab_at(layout: &ui::Layout, p: POINT) -> Option<u64> {
    if !in_tab_strip(layout, p) {
        return None;
    }
    layout.hits.iter().find_map(|&(r, a)| match a {
        Action::Select(id) if p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom => {
            Some(id)
        }
        _ => None,
    })
}

fn middle_action(layout: &ui::Layout, p: POINT) -> Option<Action> {
    tab_at(layout, p)
        .map(Action::Close)
        .or_else(|| (layout.hit(p.x, p.y) == Some(Action::NewTab)).then_some(Action::Reopen))
}

fn insertion_anchor(view: &Snapshot, p: POINT, pinned: Option<bool>) -> Option<(u64, RECT, bool)> {
    let mut last = None;
    for &(r, a) in &view.layout.hits {
        if let Action::Select(id) = a {
            if !in_tab_strip(
                &view.layout,
                POINT {
                    x: r.left,
                    y: r.top,
                },
            ) || pinned.is_some_and(|pinned| {
                !view
                    .window
                    .tabs
                    .iter()
                    .any(|tab| tab.id == id && tab.pinned == pinned)
            }) {
                continue;
            }
            let (pos, start, end) = if view.settings.vertical {
                (p.y, r.top, r.bottom)
            } else {
                (p.x, r.left, r.right)
            };
            last = Some((id, r, pos >= (start + end) / 2));
            if pos < end {
                break;
            }
        }
    }
    last
}

/// Resolve against stationary slots, never the moving preview. The narrow gap
/// between members stays inside their rail. The outer edges allow ungrouping.
fn group_slot(view: &Snapshot, dragged: u64, p: POINT, pinned: bool) -> Option<(u64, usize)> {
    if !in_tab_strip(&view.layout, p) {
        return None;
    }
    let pos = if view.settings.vertical { p.y } else { p.x };
    let tabs = &view.tab_order;
    let mut previous = None;
    for &(r, action) in &view.layout.hits {
        if !in_tab_strip(
            &view.layout,
            POINT {
                x: r.left,
                y: r.top,
            },
        ) {
            continue;
        }
        let (lo, hi) = if view.settings.vertical {
            (r.top, r.bottom)
        } else {
            (r.left, r.right)
        };
        let (group, member) = match action {
            Action::ToggleGroup(gid) => (Some(gid), None),
            Action::Select(id) => (
                tabs.iter()
                    .find(|t| t.id == id && t.pinned == pinned)
                    .and_then(|t| t.group),
                Some(id),
            ),
            _ => continue,
        };
        if pos >= hi {
            previous = group;
            continue;
        }
        let gid = group?;
        if member.is_none()
            && pos < (lo + hi) / 2
            && tabs.iter().any(|t| t.id == dragged && t.group == group)
        {
            // The leading half of your own label is an exit, including at the far left.
            return None;
        }
        if pos < lo && previous != group {
            return None;
        }
        let index = tabs.iter().position(|t| {
            t.in_workspace
                && t.group == group
                && t.pinned == pinned
                && member.is_none_or(|id| t.id == id)
        })?;
        let after = member.is_some() && pos >= (lo + hi) / 2;
        let raw = index + usize::from(after);
        return Some((
            gid,
            raw - usize::from(tabs[..raw].iter().any(|t| t.id == dragged)),
        ));
    }
    None
}

fn insertion_index(view: &Snapshot, dragged: u64, p: POINT) -> usize {
    // Session::move_tab expects a position in the full post-removal list.
    let tabs = &view.tab_order;
    let index = insertion_anchor(view, p, None)
        .and_then(|(id, _, after)| {
            let index = tabs.iter().position(|tab| tab.id == id)?;
            if id == dragged {
                return Some(index);
            }
            let anchor = &tabs[index];
            let Some(group) = anchor.group.filter(|group| {
                view.window
                    .groups
                    .iter()
                    .any(|item| item.id == *group && item.collapsed)
            }) else {
                return Some(index + usize::from(after));
            };

            // The selected member can represent a collapsed group at another
            // member's position. Resolve the marker to the visible group's slot.
            let member =
                |tab: &TabPosition| tab.group == Some(group) && tab.pinned == anchor.pinned;
            let first = tabs.iter().position(member).unwrap_or(index);
            if !after {
                return Some(first);
            }
            // Stop the run at the next tab outside this group in the
            // workspace, even when more group members follow that tab.
            tabs.iter()
                .enumerate()
                .skip(first)
                .filter(|(_, tab)| tab.in_workspace)
                .take_while(|(_, tab)| member(tab))
                .last()
                .map(|(last, _)| last + 1)
        })
        .unwrap_or(tabs.len());
    index - usize::from(tabs[..index].iter().any(|tab| tab.id == dragged))
}

enum TabDropTarget {
    Detach,
    Split { on_left: bool },
    Window(HWND, Rc<Snapshot>, Option<POINT>),
}

unsafe fn tab_drop_target(
    hwnd: HWND,
    src: &Host,
    source_view: &Snapshot,
    dragged: Option<u64>,
    mut p: POINT,
) -> Option<TabDropTarget> {
    let local = p;
    if ClientToScreen(hwnd, &mut p) == 0 {
        return None;
    }
    let hit = if src.group_motion.flying() {
        group_motion::window_beneath_drag(hwnd, p)
    } else {
        WindowFromPoint(p)
    };
    let dest = GetAncestor(hit, GA_ROOT);
    let Some(target) = host(dest) else {
        // An owned Astra popup can cover a strip but is not a tear-off target.
        let owner = GetAncestor(hit, GA_ROOTOWNER);
        let (width, height, _, fullscreen) = source_view.geometry;
        if fullscreen || host(owner).is_some() {
            return None;
        }
        // WindowFromPoint can see a transient overlay instead of the strip.
        // Keep the captured drag local while still inside it. An actual Astra
        // frame above us already won the hit test, preserving window transfers.
        if local.x < width && local.y < height && in_tab_strip(&source_view.layout, local) {
            if caption::button(source_view.layout.frame_hit(local.x, local.y)) {
                return None;
            }
            let view = src
                .drag_motion
                .expanded()
                .or_else(|| src.view.borrow().clone())?;
            return Some(TabDropTarget::Window(hwnd, view, Some(local)));
        }
        return Some(TabDropTarget::Detach);
    };
    if src.private != target.private || ScreenToClient(dest, &mut p) == 0 {
        return None;
    }
    let view = target.view.borrow().clone()?;
    let (width, height, _, fullscreen) = view.geometry;
    if fullscreen
        || !(0..width).contains(&p.x)
        || !(0..height).contains(&p.y)
        || caption::button(view.layout.frame_hit(p.x, p.y))
    {
        return None;
    }
    // Only a tab captured by this frame may split it. A drag on the
    // empty part of the title row stays with Windows for normal Snap.
    if let Some(dragged) = dragged.filter(|_| dest == hwnd) {
        if let Some(on_left) = split_hint::side(&view.layout, view.geometry.2, p) {
            let w = &view.window;
            if w.split_peer(dragged).is_some()
                || (w.active == dragged
                    && view.overflow_peer
                    && w.active_tab()
                        .is_some_and(|tab| model::navigation::allowed(&tab.url)))
            {
                return Some(TabDropTarget::Split { on_left });
            }
        }
    }
    let strip_pos = in_tab_strip(&view.layout, p).then_some(p);
    if dest == hwnd && strip_pos.is_none() {
        // Give horizontal reordering a little slack. A deliberate pull
        // across the toolbar must tear off even over our own WebView.
        let slack = pixels(14, view.geometry.2);
        let out = if view.settings.vertical {
            p.x >= view.layout.content.left + slack
        } else {
            p.y >= view.layout.address.top + slack
        };
        if out {
            return Some(TabDropTarget::Detach);
        }
        return Some(TabDropTarget::Window(dest, view, Some(p)));
    }
    Some(TabDropTarget::Window(dest, view, strip_pos))
}

#[cfg(test)]
fn marker_rect(view: &Snapshot, p: POINT, pinned: bool) -> Option<RECT> {
    let (_, r, after) = insertion_anchor(view, p, Some(pinned))?;
    Some(boundary_marker(view, r, after))
}

fn boundary_marker(view: &Snapshot, r: RECT, after: bool) -> RECT {
    let half = pixels(2, view.geometry.2).max(1);
    let inset = pixels(5, view.geometry.2);
    if view.settings.vertical {
        let y = if after { r.bottom } else { r.top };
        RECT {
            left: r.left + inset,
            top: y - half,
            right: r.right - inset,
            bottom: y + half,
        }
    } else {
        let x = if after { r.right } else { r.left };
        RECT {
            left: x - half,
            top: r.top + inset,
            right: x + half,
            bottom: r.bottom - inset,
        }
    }
}

unsafe fn update_tab_drop_marker(next: Option<TabDropMarker>) {
    let old = TAB_DROP_MARKER.with(|marker| marker.replace(next));
    if old.zip(next).is_some_and(|(a, b)| {
        a.source == b.source && a.destination == b.destination && same_rect(a.rect, b.rect)
    }) {
        return;
    }
    if let Some(prev) = old.filter(|m| {
        m.group_extent > 0
            && next.is_none_or(|n| n.destination != m.destination || n.group_extent == 0)
    }) {
        group_motion::gap(prev.destination, None);
    }
    if let Some(next) = next.filter(|m| m.group_extent > 0) {
        group_motion::gap(next.destination, Some((next.rect, next.group_extent)));
    }
    for marker in [old, next].into_iter().flatten() {
        InvalidateRect(marker.destination, &marker.rect, 0);
    }
}

unsafe fn clear_tab_drop_marker(hwnd: HWND) {
    if let Some(owner) = host(hwnd) {
        owner.drag_motion.clear(hwnd);
        if let Some(view) = owner.view.borrow().as_ref() {
            owner.group_motion.clear_drag(hwnd, view);
        }
    }
    split_hint::hide(hwnd);
    if TAB_DROP_MARKER
        .with(Cell::get)
        .is_some_and(|m| m.source == hwnd || m.destination == hwnd)
    {
        update_tab_drop_marker(None);
    }
}

unsafe fn cancel_drag(hwnd: HWND, state: &Host) {
    group_motion::cancel(hwnd, state);
    state.press.set(None);
    state.bookmark_drag.clear(hwnd);
    clear_tab_drop_marker(hwnd);
    if GetCapture() == hwnd {
        ReleaseCapture();
    }
    SetCursor(LoadCursorW(null_mut(), IDC_ARROW));
}

unsafe fn tab_drag_feedback(hwnd: HWND, src: &Host, view: &Snapshot, id: u64, p: POINT) {
    let target = tab_drop_target(hwnd, src, view, Some(id), p);
    if GetCapture() != hwnd {
        return;
    }
    let Some(press) = src.press.get() else { return };
    if let Some(TabDropTarget::Split { on_left }) = &target {
        split_hint::show(hwnd, &view.layout, view.geometry.2, *on_left);
    } else {
        split_hint::hide(hwnd);
    }
    if matches!(target, Some(TabDropTarget::Detach)) {
        let mut screen = p;
        if ClientToScreen(hwnd, &mut screen) != 0 && src.group_motion.request() {
            queue(Msg::TearOff(
                view.window.id,
                id,
                screen.x,
                screen.y,
                true,
                press.grip,
            ));
        }
    }
    if let Some(TabDropTarget::Window(dest, target, Some(at))) = &target {
        if *dest == hwnd {
            src.drag_motion.update(
                hwnd,
                view,
                id,
                press.start,
                *at,
                insertion_index(target, id, *at),
            );
        } else {
            src.drag_motion.clear(hwnd);
        }
    } else {
        src.drag_motion.clear(hwnd);
    }
    let marker = match &target {
        Some(TabDropTarget::Window(destination, target, Some(p))) if *destination != hwnd => {
            let pinned = view.tab_order.iter().any(|t| t.id == id && t.pinned);
            let (index, bounds) = group_motion::destination(target, *p, pinned);
            let slot = group_slot(target, id, *p, pinned);
            let mut screen = *p;
            if ClientToScreen(*destination, &mut screen) != 0 && src.group_motion.request() {
                queue(Msg::SnapDrag(
                    view.window.id,
                    Action::Select(id),
                    target.window.id,
                    slot.map_or(index, |v| v.1),
                    slot.map(|v| v.0),
                    screen.x,
                    screen.y,
                    press.grip,
                ));
            }
            bounds.map(|rect| TabDropMarker {
                group_extent: group_motion::tab_extent(target, pinned),
                source: hwnd,
                destination: *destination,
                rect,
            })
        }
        _ => None,
    };
    update_tab_drop_marker(marker);
    let cursor = if target.is_some() {
        IDC_SIZEALL
    } else {
        IDC_NO
    };
    let cursor = LoadCursorW(null_mut(), cursor);
    if GetCursor() != cursor {
        SetCursor(cursor);
    }
}

unsafe fn drop_tab(
    hwnd: HWND,
    src: &Host,
    view: &Snapshot,
    press: Press,
    p: POINT,
    intent: Option<u64>,
    label: Option<(u64, usize)>,
) {
    let Action::Select(id) = press.action else {
        return;
    };
    let wid = view.window.id;
    match tab_drop_target(hwnd, src, view, Some(id), p) {
        Some(TabDropTarget::Split { on_left }) => queue(Msg::SplitDrop {
            wid,
            dragged: id,
            active: view.window.active,
            on_left,
        }),
        Some(TabDropTarget::Detach) => {
            let mut screen = p;
            if ClientToScreen(hwnd, &mut screen) != 0 {
                queue(Msg::TearOff(wid, id, screen.x, screen.y, false, press.grip));
            }
        }
        Some(TabDropTarget::Window(dest, target, strip_pos)) => {
            // Capture release has already cleared the transient expanded snapshot.
            // Hit-test the same strip the user saw at mouse-up.
            let target = if dest == hwnd { view } else { target.as_ref() };
            let index = strip_pos.map_or(target.tab_order.len(), |p| {
                if dest == hwnd {
                    insertion_index(target, id, p)
                } else {
                    let pinned = view.tab_order.iter().any(|t| t.id == id && t.pinned);
                    group_motion::destination(target, p, pinned).0
                }
            });
            let source = view.tab_order.iter().find(|t| t.id == id);
            let slot = label
                .filter(|_| dest == hwnd)
                .or_else(|| strip_pos.and_then(|at| group_slot(target, id, at, source?.pinned)));
            if dest == hwnd && in_tab_strip(&view.layout, p) && slot.is_none() {
                if let Some(other) = intent {
                    queue(Msg::GroupDrop(wid, id, other));
                    return;
                }
            }
            let group = if dest == hwnd && !in_tab_strip(&view.layout, p) {
                source.and_then(|t| t.group)
            } else {
                slot.map(|v| v.0)
            };
            queue(Msg::Drag(
                wid,
                id,
                target.window.id,
                slot.map_or(index, |v| v.1),
                group,
            ));
            if dest != hwnd {
                SetForegroundWindow(dest);
            }
        }
        None => {}
    }
}

fn same_control(a: Action, b: Action) -> bool {
    a == b
        || matches!(
            (a, b),
            (Action::Reload, Action::Stop) | (Action::Stop, Action::Reload)
        )
}

unsafe fn redraw_action(hwnd: HWND, layout: &ui::Layout, action: Action) {
    for &(mut rect, a) in &layout.hits {
        if same_control(a, action)
            || matches!((a, action),
            (Action::Select(id), Action::Close(other)) if id == other)
        {
            if matches!(a, Action::Select(_)) && rect.bottom <= layout.address.top {
                let margin = (rect.bottom - rect.top) / 4 + 1;
                InflateRect(&mut rect, margin, margin);
            } else {
                InflateRect(&mut rect, 2, 2);
            }
            InvalidateRect(hwnd, &rect, 0);
        }
    }
}

unsafe fn hover(hwnd: HWND, state: &Host, view: &Snapshot, next: Option<Action>) {
    let old = state.hover.replace(next);
    if next == old {
        return;
    }
    if !view.geometry.3 && !state.press.get().is_some_and(|press| press.dragging) {
        state
            .transitions
            .hover_changed(hwnd, &view.layout, old, next);
    } else {
        state.transitions.clear(hwnd, &view.layout);
    }
    state.preview.cancel(hwnd);
    if let Some(Action::Select(id)) = next {
        if view.settings.tab_previews
            && !state.private
            && state.press.get().is_none()
            && !view.geometry.3
        {
            state.preview.arm(hwnd, id);
        }
    }
    if old.is_none() {
        TrackMouseEvent(&mut TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: hwnd,
            dwHoverTime: 0,
        });
    }
    for action in [old, next].into_iter().flatten() {
        redraw_action(hwnd, &view.layout, action);
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // UxTheme can draw the legacy border and caption over our tab strip
    // without sending WM_NCPAINT (including on activation and title updates).
    // This procedure belongs only to the browser frame. Leave standard
    // dialogs, the native system menu and DWM hit testing alone.
    const WM_NCUAHDRAWCAPTION: u32 = 0x00ae;
    const WM_NCUAHDRAWFRAME: u32 = 0x00af;
    if matches!(msg, WM_NCUAHDRAWCAPTION | WM_NCUAHDRAWFRAME) {
        return 0;
    }
    if matches!(msg, WM_NCCALCSIZE | WM_NCPAINT | WM_NCACTIVATE | WM_PRINT)
        && GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_CAPTION == WS_CAPTION
    {
        match msg {
            WM_NCCALCSIZE if lp != 0 => return caption::calculate(hwnd, wp, lp),
            WM_NCPAINT => return 0,
            // This window owns all caption painting while restored. Permit
            // activation and deactivation without a native non-client pass.
            WM_NCACTIVATE if IsIconic(hwnd) == 0 => return 1,
            // PrintWindow can request its own nonclient pass.
            WM_PRINT => return DefWindowProcW(hwnd, msg, wp, lp & !(PRF_NONCLIENT as LPARAM)),
            _ => {}
        }
    }
    if msg == WM_GETMINMAXINFO && lp != 0 {
        let limits = &mut *(lp as *mut MINMAXINFO);
        let floating = host(hwnd).map_or_else(
            || GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST != 0,
            |state| state.floating.enabled.get(),
        );
        let dpi = floating::window_dpi(hwnd);
        let min = if floating {
            floating::track_minimum(hwnd, dpi)
        } else {
            minimum_size(dpi, false)
        };
        limits.ptMinTrackSize = POINT {
            x: min.cx,
            y: min.cy,
        };
        return 0;
    }
    let Some(state) = host(hwnd) else {
        return DefWindowProcW(hwnd, msg, wp, lp);
    };
    // A queued paint can outlive the minimize message that released the strip.
    if msg == WM_PAINT && IsIconic(hwnd) != 0 {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    if state.floating.enabled.get() {
        if matches!(msg, WM_ENTERSIZEMOVE | WM_EXITSIZEMOVE) {
            state.floating.reset();
        }
        if msg == WM_SIZING && lp != 0 {
            let bounds = &mut *(lp as *mut RECT);
            if state.floating.constrain(hwnd, wp as u32, bounds) {
                return 1;
            }
        }
    }
    // A second left press without an intervening release interrupts the
    // gesture. Its eventual up must never drop the old tab at a new point.
    // Cancel before reading the temporary expanded layout, as on Escape.
    if matches!(msg, WM_LBUTTONDOWN | WM_LBUTTONDBLCLK)
        && state.press.get().is_some_and(|press| press.dragging)
    {
        cancel_drag(hwnd, &state);
        return 0;
    }
    // Release the RefCell before calling any APIs that can dispatch messages.
    let current = state
        .drag_motion
        .expanded()
        .or_else(|| state.view.borrow().clone());
    let Some(view) = current else {
        return DefWindowProcW(hwnd, msg, wp, lp);
    };
    if msg == WM_GETOBJECT && lp as i32 == OBJID_CLIENT {
        if let Some(result) = accessibility::object(hwnd, &state, wp) {
            return result;
        }
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let wid = view.window.id;
    let interim = state.resize.layout.borrow().clone();
    let (layout, dpi) = interim
        .as_ref()
        .map_or((&view.layout, view.geometry.2), |(l, dpi)| (l, *dpi));
    if matches!(msg, WM_MOUSEWHEEL | WM_MOUSEHWHEEL) {
        return if wheel::handle(hwnd, &state, &view, layout, msg, wp, lp) {
            0
        } else {
            DefWindowProcW(hwnd, msg, wp, lp)
        };
    }
    let p = point(lp);
    let starts_other_press = matches!(
        msg,
        WM_LBUTTONDOWN
            | WM_LBUTTONDBLCLK
            | WM_RBUTTONDOWN
            | WM_RBUTTONDBLCLK
            | WM_XBUTTONDOWN
            | WM_XBUTTONDBLCLK
            | WM_NCLBUTTONDOWN
            | WM_NCLBUTTONDBLCLK
            | WM_NCRBUTTONDOWN
            | WM_NCRBUTTONDBLCLK
            | WM_NCXBUTTONDOWN
            | WM_NCXBUTTONDBLCLK
    );
    if (starts_other_press || (msg == WM_ACTIVATE && wp as u16 == WA_INACTIVE as u16))
        && state.middle_press.take().is_some()
        && GetCapture() == hwnd
    {
        ReleaseCapture();
    }
    if matches!(
        msg,
        WM_KILLFOCUS
            | WM_LBUTTONDOWN
            | WM_LBUTTONDBLCLK
            | WM_RBUTTONDOWN
            | WM_MBUTTONDOWN
            | WM_MBUTTONDBLCLK
            | WM_NCLBUTTONDOWN
    ) && state.keyboard.clear(hwnd, &view)
        && msg != WM_KILLFOCUS
    {
        accessibility::focus_changed(hwnd, &view, None);
    }
    let resize = || state.resize.request(wid, false);
    if (msg == WM_ENTERSIZEMOVE || (msg == WM_SIZE && wp == SIZE_MINIMIZED as usize))
        && state.restore_preview.clear(None)
    {
        queue(Msg::RestorePreview(wid));
    }
    if matches!(
        msg,
        WM_ACTIVATE
            | WM_LBUTTONDOWN
            | WM_RBUTTONDOWN
            | WM_MBUTTONDOWN
            | WM_MBUTTONDBLCLK
            | WM_XBUTTONDOWN
            | WM_XBUTTONDBLCLK
            | WM_NCXBUTTONDOWN
            | WM_NCXBUTTONDBLCLK
            | WM_KEYDOWN
            | WM_SYSKEYDOWN
            | WM_CONTEXTMENU
            | WM_ENTERSIZEMOVE
            | WM_ENTERMENULOOP
            | WM_CANCELMODE
            | WM_CLOSE
            | WM_MOVE
            | WM_SIZE
            | WM_DISPLAYCHANGE
            | WM_DPICHANGED
            | WM_SETTINGCHANGE
            | WM_SYSCOLORCHANGE
            | WM_THEMECHANGED
    ) {
        state.preview.cancel(hwnd);
    }
    if matches!(msg, WM_MOVE | WM_SIZE | WM_DPICHANGED)
        && state.caption_hover.get() == HTMAXBUTTON
        && state.caption_pressed.get() == 0
    {
        // Require a fresh pointer move before a relocated maximize button can show Snap.
        caption::highlight(hwnd, &state, layout, 0);
    }
    let presented_tabs = if interim.is_none()
        && matches!(
            msg,
            WM_NCHITTEST
                | WM_MOUSEMOVE
                | WM_SETCURSOR
                | WM_LBUTTONDOWN
                | WM_LBUTTONDBLCLK
                | WM_LBUTTONUP
                | WM_CONTEXTMENU
                | WM_MBUTTONDOWN
                | WM_MBUTTONDBLCLK
                | WM_MBUTTONUP
        ) {
        state.transitions.presented_tabs()
    } else {
        None
    };
    let pointer_layout = presented_tabs.as_ref().unwrap_or(layout);
    match msg {
        drop_links::CONFIRM => drop_links::confirm(hwnd, &state, wid),
        WM_NCHITTEST => {
            return caption::hit(hwnd, pointer_layout, dpi, view.geometry.3, p) as LRESULT;
        }
        WM_NCMOUSEMOVE => {
            hover(hwnd, &state, &view, None);
            caption::highlight(hwnd, &state, layout, wp as u32);
            // Keep Windows' normal processing of HTMAXBUTTON movement.
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_NCMOUSEHOVER if wp as u32 == HTMAXBUTTON => {
            if state.caption_pressed.get() == 0
                && state.caption_hover.get() == HTMAXBUTTON
                && caption::hit(hwnd, layout, dpi, view.geometry.3, p) == HTMAXBUTTON
            {
                return caption::nonclient_pointer(hwnd, msg, wp, lp);
            }
            // A queued hover can outlive a layout change or a pointer press.
            return 0;
        }
        WM_NCMOUSELEAVE => {
            caption::highlight(hwnd, &state, layout, 0);
            return caption::nonclient_pointer(hwnd, msg, wp, lp);
        }
        WM_NCLBUTTONDBLCLK if wp as u32 == HTCAPTION => {
            // Keep the empty strip draggable by handling only the double-click.
            let mut at = p;
            if ScreenToClient(hwnd, &mut at) != 0 && layout.empty_tab_strip_at(at.x, at.y) {
                state.preview.cancel(hwnd);
                queue(Msg::Act(wid, Action::NewTab));
                return 0;
            }
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if caption::button(wp as u32) && !view.geometry.3 => {
            caption::press(hwnd, &state, layout, wp as u32);
        }
        WM_NCLBUTTONUP if state.caption_pressed.get() != 0 => {
            let hit = caption::hit(hwnd, layout, dpi, view.geometry.3, p);
            caption::release(hwnd, &state, layout, hit);
        }
        WM_TIMER if wp == preview::HOVER_TIMER => state.preview.show(hwnd, &state, &view),
        WM_TIMER if wp == preview::WARM_TIMER => state.preview.prepare(hwnd, &state, &view),
        WM_TIMER if wp == load_progress::TIMER => state.load_progress.tick(hwnd, layout, dpi),
        _ if msg == pacing::MESSAGE || (msg == WM_TIMER && wp == pacing::FALLBACK_TIMER) => {
            let advance = |source| match source {
                transitions::TIMER => state.transitions.tick(hwnd, layout),
                group_motion::GAP_TIMER => state.group_motion.tick_gap(hwnd, &view),
                group_motion::TIMER => state.group_motion.tick(hwnd, &view),
                drag_motion::TIMER => state.drag_motion.tick(hwnd),
                _ => {}
            };
            let scheduled = if msg == pacing::MESSAGE {
                state.clock.tick(hwnd, wp, advance)
            } else {
                state.clock.fallback_tick(hwnd, advance)
            };
            // WM_PAINT is lower priority than queued pointer messages.
            // Flush the coalesced damage once per animation deadline.
            if scheduled && GetUpdateRect(hwnd, null_mut(), 0) != 0 {
                UpdateWindow(hwnd);
            }
            if !scheduled {
                state.transitions.clear(hwnd, layout);
                state.drag_motion.clear(hwnd);
                state.group_motion.clear_drag(hwnd, &view);
                InvalidateRect(hwnd, null(), 0);
            }
            return 0;
        }
        WM_TIMER if wp == drag_motion::PEEK_TIMER => state.drag_motion.peek_timer(hwnd, wid),
        WM_TIMER if wp == bookmark_folder::TIMER => state.bookmark_flyouts.timer(hwnd, dpi),
        WM_TIMER if wp == resize::TIMER => {
            // Let the resize loop reuse its layout unless another callback holds it.
            drop(interim);
            state.resize.tick(hwnd, state.edit, &view);
        }
        WM_ENTERSIZEMOVE => {
            hover(hwnd, &state, &view, None);
            state.transitions.clear(hwnd, layout);
            state.wheel.reset();
            state.resize.begin();
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_EXITSIZEMOVE => {
            state.resize.end(hwnd, wid);
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_CLOSE => queue(Msg::Close(wid)),
        WM_ACTIVATE => {
            if wp as u16 as u32 == WA_INACTIVE {
                state.dismiss_notice();
                queue(Msg::ResetKeys);
            } else if view.geometry.3 {
                state.show_on_activation.set(true);
                resize();
            }
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_ERASEBKGND => return 1,
        WM_PAINT => {
            let hover = state.hover.get();
            let focused = GetFocus() == state.edit;
            let now = state.transitions.time();
            let animation = if interim.is_none() {
                let held = state.drag_motion.held_tab();
                state.group_motion.frame(&view, held).or_else(|| {
                    if held.is_some() {
                        return None;
                    }
                    state
                        .transitions
                        .tab_frame(&view, now)
                        .map(|l| (l, view.window.clone()))
                })
            } else {
                None
            };
            let (paint_layout, window) = animation
                .as_ref()
                .map_or((layout, &view.window), |(l, w)| (l, w));
            let selected_tabs = state.selected_tabs.borrow().clone();
            let load_progress = state
                .view
                .borrow()
                .as_deref()
                .and_then(|published| state.load_progress.position(published));
            ui::paint(
                hwnd,
                paint_layout,
                dpi,
                window,
                &view.settings,
                &view.site_muted_tabs,
                &selected_tabs,
                hover,
                |action| {
                    state.transitions.hover_level(
                        action,
                        hover.is_some_and(|a| same_control(a, action)),
                        now,
                    )
                },
                state.private,
                state.backdrop_height.get(),
                focused,
                state.transitions.focus_level(focused, now),
                state.caption_hover.get(),
                |code| {
                    state
                        .transitions
                        .caption_level(code, state.caption_hover.get() == code, now)
                },
                state.caption_pressed.get(),
                state
                    .keyboard
                    .focus_rect(hwnd, layout, view.settings.vertical),
                TAB_DROP_MARKER
                    .with(Cell::get)
                    .filter(|m| m.destination == hwnd)
                    .map(|m| m.rect)
                    .or_else(|| state.bookmark_drag.marker()),
                state.drag_motion.offsets().as_ref(),
                state.transitions.selection(now),
                load_progress,
                &state.address_paint,
                &state.strip,
            );
        }
        WM_CTLCOLOREDIT if lp as HWND == state.edit => {
            let dc = wp as HDC;
            let (ink, paper) = state.colors.get();
            SetTextColor(dc, ink);
            SetBkColor(dc, paper);
            SetDCBrushColor(dc, paper);
            return GetStockObject(DC_BRUSH) as LRESULT;
        }
        WM_COMMAND if lp as HWND == state.edit => {
            match (wp >> 16) as u32 {
                EN_CHANGE => {
                    let empty = GetWindowTextLengthW(state.edit) == 0;
                    if state.empty.replace(empty) != empty {
                        InvalidateRect(state.edit, null(), 1);
                    }
                    if !state.writing.get() && GetFocus() == state.edit {
                        state.address.set(Address::Typing);
                        if !state.input_method.get().active() {
                            queue(Msg::Edit(wid));
                        }
                    }
                }
                EN_KILLFOCUS => {
                    state.transitions.focus_changed(hwnd, layout, false);
                    // A long URL must return to its origin when the caret leaves.
                    SendMessageW(state.edit, EM_SETSEL, 0, 0);
                    SendMessageW(state.edit, EM_SCROLLCARET, 0, 0);
                    if view.window.active_tab().is_some_and(|tab| tab.servo) {
                        InvalidateRect(state.edit, null(), 1);
                    }
                    queue(Msg::Blur(wid));
                }
                EN_SETFOCUS => {
                    state.transitions.focus_changed(hwnd, layout, true);
                    PostMessageW(state.edit, EM_SETSEL, 0, -1);
                }
                _ => {}
            }
        }
        WM_DPICHANGED if lp != 0 => {
            state.resize.request(wid, true);
            let suggested = *(lp as *const RECT);
            // The native move/size loop can defer app sync until the drag ends.
            // Update the EDIT font before WM_SIZE lays out its new bounds.
            state.scale_edit((wp & 0xffff) as u32);
            let bounds = fullscreen_monitor_bounds(hwnd, Some(&suggested)).unwrap_or(suggested);
            place_window_rect(hwnd, bounds, NO_REORDER);
            resize();
        }
        WM_MOVE => state.resize.request(wid, true),
        WM_WINDOWPOSCHANGED if lp != 0 => {
            let flags = (*(lp as *const WINDOWPOS)).flags;
            if flags & SWP_HIDEWINDOW != 0 {
                state.load_progress.stop(hwnd);
            } else if flags & SWP_SHOWWINDOW != 0 {
                state.load_progress.resume(hwnd, &view);
            }
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_SIZE => {
            if wp == SIZE_MINIMIZED as usize {
                state.load_progress.stop(hwnd);
                resize();
                state.strip.release();
                // A minimize can interrupt a modal drag before WM_EXITSIZEMOVE.
                // Restore through normal app sync with the current visible panes.
                state.transitions.clear(hwnd, layout);
                state.resize.end(hwnd, wid);
            } else {
                state.load_progress.resume(hwnd, &view);
                drop(interim);
                state.resize.size(hwnd, state.edit, &view);
            }
        }
        WM_POWERBROADCAST if wp as u32 == PBT_APMRESUMEAUTOMATIC => {
            queue(Msg::SystemResumed(Instant::now()));
            // The compositor can resume on a different output configuration
            // while the native window keeps the same size and position.
            state.strip.release();
            crate::metrics::adapter::display_changed();
            state.resize.display_changed();
            state.clock.display_changed();
            state.resize.request(wid, true);
            return 1;
        }
        WM_DISPLAYCHANGE => {
            state.strip.release();
            crate::metrics::adapter::display_changed();
            state.resize.display_changed();
            state.clock.display_changed();
            state.transitions.invalidate_preferences(hwnd, layout);
            if let Some(bounds) = fullscreen_monitor_bounds(hwnd, None) {
                let mut current = RECT::default();
                if GetWindowRect(hwnd, &mut current) != 0 && !same_rect(current, bounds) {
                    place_window_rect(hwnd, bounds, NO_REORDER);
                }
            }
            // The monitor or desktop color mode can change without moving the
            // frame or changing its bounds. Refresh the visible WebViews' host
            // position so the runtime can reevaluate the output they occupy.
            state.resize.request(wid, true);
            resize();
        }
        WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED | WM_DWMCOMPOSITIONCHANGED => {
            if msg == WM_SETTINGCHANGE {
                state.wheel.invalidate_routing();
            }
            if msg == WM_DWMCOMPOSITIONCHANGED {
                state.strip.release();
                crate::metrics::adapter::display_changed();
                state.resize.display_changed();
                state.clock.display_changed();
                state.resize.request(wid, true);
            }
            state.transitions.invalidate_preferences(hwnd, layout);
            state.load_progress.preferences_changed(hwnd, &view);
            // Theme and system color changes should keep the open suggestions and
            // their keyboard selection. A DWM change still needs a resize sync.
            if !state.refresh_theme.replace(true) {
                queue(Msg::RefreshAppearance(wid));
            }
            if msg == WM_DWMCOMPOSITIONCHANGED {
                resize();
            }
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_MOUSEMOVE if state.caption_pressed.get() != 0 => {
            let hit = caption::hit_client(hwnd, layout, dpi, view.geometry.3, p);
            caption::highlight(hwnd, &state, layout, hit);
        }
        WM_MOUSEMOVE => {
            caption::highlight(hwnd, &state, layout, 0);
            match state.press.get() {
                Some(
                    mut press @ Press {
                        action: Action::BookmarkBarItem(_),
                        start,
                        ..
                    },
                ) if press.dragging
                    || (p.x - start.x).abs() >= GetSystemMetricsForDpi(SM_CXDRAG, dpi)
                    || (p.y - start.y).abs() >= GetSystemMetricsForDpi(SM_CYDRAG, dpi) =>
                {
                    if GetCapture() == hwnd && wp & 1 != 0 {
                        if !press.dragging {
                            press.dragging = true;
                            state.press.set(Some(press));
                            state.preview.cancel(hwnd);
                            SetFocus(hwnd);
                        }
                        if GetCapture() == hwnd {
                            hover(hwnd, &state, &view, None);
                            state.bookmark_drag.feedback(hwnd, &view, layout, p);
                        }
                    }
                }
                Some(
                    mut press @ Press {
                        action: Action::ToggleGroup(_),
                        start,
                        ..
                    },
                ) if press.dragging
                    || (p.x - start.x).abs() >= GetSystemMetricsForDpi(SM_CXDRAG, dpi)
                    || (p.y - start.y).abs() >= GetSystemMetricsForDpi(SM_CYDRAG, dpi) =>
                {
                    // Window moves synthesize cursor updates even without a button.
                    if GetCapture() == hwnd && wp & 1 != 0 {
                        state.transitions.cancel_tabs(hwnd, layout);
                        press.dragging = true;
                        state.press.set(Some(press));
                        state.preview.cancel(hwnd);
                        hover(hwnd, &state, &view, None);
                        group_motion::drag(hwnd, &state, &view, press, p, false);
                    }
                }
                Some(
                    mut press @ Press {
                        action: Action::Select(id),
                        selection: None,
                        start,
                        ..
                    },
                ) if press.dragging
                    || (in_tab_strip(layout, start)
                        && ((p.x - start.x).abs() >= GetSystemMetricsForDpi(SM_CXDRAG, dpi)
                            || (p.y - start.y).abs()
                                >= GetSystemMetricsForDpi(SM_CYDRAG, dpi))) =>
                {
                    // Ignore synthesized moves during strip reflow, just as
                    // for whole-group drags. They must not promote a click.
                    if GetCapture() != hwnd || wp & 1 == 0 {
                        return 0;
                    }
                    if !press.dragging {
                        state.transitions.cancel_tabs(hwnd, layout);
                        press.dragging = true;
                        state.press.set(Some(press));
                        state.preview.cancel(hwnd);
                        SetFocus(hwnd);
                    }
                    if GetCapture() == hwnd && wp & 1 != 0 {
                        hover(hwnd, &state, &view, None);
                        if state.group_motion.flying() {
                            group_motion::drag(hwnd, &state, &view, press, p, false);
                        } else {
                            tab_drag_feedback(hwnd, &state, &view, id, p);
                        }
                    }
                }
                _ => {
                    hover(hwnd, &state, &view, pointer_layout.hit(p.x, p.y));
                }
            }
        }
        WM_MOUSELEAVE => {
            state.wheel.reset();
            hover(hwnd, &state, &view, None);
        }
        WM_SETCURSOR if wp as HWND == hwnd && lp as u16 as u32 == HTCLIENT => {
            let mut cursor = POINT::default();
            GetCursorPos(&mut cursor);
            ScreenToClient(hwnd, &mut cursor);
            let icon = match pointer_layout.hit(cursor.x, cursor.y) {
                Some(Action::FocusAddress) => IDC_IBEAM,
                Some(_) => IDC_HAND,
                None => IDC_ARROW,
            };
            SetCursor(LoadCursorW(null_mut(), icon));
            return 1;
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let clicked = pointer_layout.hit(p.x, p.y);
            if !matches!(clicked, Some(Action::FocusAddress | Action::Menu))
                && GetFocus() == state.edit
            {
                SetFocus(hwnd);
            }
            if let Some(action) = clicked {
                if let Action::BookmarkBarItem(index) = action {
                    state.bookmark_drag.press(&view, index);
                }
                let selection = match action {
                    Action::Select(_) if in_tab_strip(layout, p) => {
                        let ctrl = wp & MK_CONTROL as WPARAM != 0;
                        let shift = wp & MK_SHIFT as WPARAM != 0;
                        if shift {
                            Some(TabSelectionGesture::Range { additive: ctrl })
                        } else {
                            ctrl.then_some(TabSelectionGesture::Toggle)
                        }
                    }
                    _ => None,
                };
                state.press.set(Some(Press {
                    action,
                    start: p,
                    grip: DragGrip::capture(pointer_layout, dpi, action, p),
                    dragging: false,
                    selection,
                    close_bounds: match action {
                        Action::Close(_) if presented_tabs.is_some() => pointer_layout
                            .hits
                            .iter()
                            .find_map(|&(bounds, target)| (target == action).then_some(bounds)),
                        _ => None,
                    },
                }));
                SetCapture(hwnd);
            }
        }
        WM_LBUTTONUP if state.caption_pressed.get() != 0 => {
            let hit = caption::hit_client(hwnd, layout, dpi, view.geometry.3, p);
            caption::release(hwnd, &state, layout, hit);
        }
        WM_LBUTTONUP => {
            let Some(press) = state.press.take() else {
                return 0;
            };
            if let Action::BookmarkBarItem(index) = press.action {
                if GetCapture() == hwnd {
                    if press.dragging {
                        state.bookmark_drag.release(hwnd, &view, layout, wid, p);
                        SetCursor(LoadCursorW(null_mut(), IDC_ARROW));
                    } else if layout.hit(p.x, p.y) == Some(press.action)
                        && state.bookmark_drag.same_item(&view, index)
                    {
                        queue(Msg::Act(wid, press.action));
                    }
                }
                state.bookmark_drag.clear(hwnd);
                if GetCapture() == hwnd {
                    ReleaseCapture();
                }
                return 0;
            }
            state.group_motion.commit_snap();
            let live = state.group_motion.flying();
            if press.dragging
                && GetCapture() == hwnd
                && (live || matches!(press.action, Action::ToggleGroup(_)))
            {
                group_motion::drag(hwnd, &state, &view, press, p, true);
            }
            let label = match press.action {
                Action::Select(id) if press.dragging => state.drag_motion.drop_slot(&view, id, p),
                _ => None,
            };
            let intent = match press.action {
                Action::Select(id) if press.dragging && GetCapture() == hwnd => {
                    state.drag_motion.drop_intent(id, p)
                }
                _ => None,
            };
            if press.dragging {
                clear_tab_drop_marker(hwnd);
                SetCursor(LoadCursorW(null_mut(), IDC_ARROW));
            }
            if GetCapture() == hwnd {
                ReleaseCapture();
            }
            if press.dragging {
                if matches!(press.action, Action::Select(_)) {
                    if live {
                        return 0;
                    }
                    drop_tab(hwnd, &state, &view, press, p, intent, label);
                }
            } else if pointer_layout.hit(p.x, p.y) == Some(press.action)
                || matches!(press.action, Action::Close(id) if layout.has_strip_tab(id))
                    && press
                        .close_bounds
                        .is_some_and(|bounds| PtInRect(&bounds, p) != 0)
            {
                if let (Action::Select(tab), Some(gesture)) = (press.action, press.selection) {
                    if in_tab_strip(layout, p) {
                        queue(Msg::SelectTabs(wid, tab, gesture));
                    }
                } else {
                    queue(Msg::Act(wid, press.action));
                }
            }
        }
        WM_CAPTURECHANGED | WM_CANCELMODE => {
            group_motion::cancel(hwnd, &state);
            state.press.set(None);
            state.bookmark_drag.clear(hwnd);
            state.middle_press.set(None);
            clear_tab_drop_marker(hwnd);
            caption::cancel(hwnd, &state, layout);
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_CONTEXTMENU if wp as HWND == hwnd => {
            if lp as u32 == u32::MAX {
                state.keyboard.context_menu(hwnd, layout, &view);
            } else {
                let mut at = p;
                let mut client = RECT::default();
                if ScreenToClient(hwnd, &mut at) == 0
                    || GetClientRect(hwnd, &mut client) == 0
                    || PtInRect(&client, at) == 0
                {
                    return DefWindowProcW(hwnd, msg, wp, lp);
                }
                if PtInRect(&pointer_layout.bookmark_bar, at) != 0 {
                    queue(Msg::At(wid, Action::BookmarkBarMenu, at.x, at.y));
                    return 0;
                }
                match pointer_layout.hit(at.x, at.y) {
                    Some(Action::Back) => queue(Msg::NavigationHistory(wid, true)),
                    Some(Action::Forward) => queue(Msg::NavigationHistory(wid, false)),
                    Some(Action::ToggleGroup(id)) => {
                        queue(Msg::At(wid, Action::EditGroup(id), at.x, at.y));
                    }
                    _ => {
                        if let Some(id) = tab_at(pointer_layout, at) {
                            queue(Msg::At(wid, Action::TabMenu(id), at.x, at.y));
                        } else {
                            return DefWindowProcW(hwnd, msg, wp, lp);
                        }
                    }
                }
            }
        }
        WM_MBUTTONDOWN | WM_MBUTTONDBLCLK => {
            if GetCapture().is_null() {
                if let Some(action) = middle_action(pointer_layout, p) {
                    // Only a press that begins on an eligible chrome target owns its release.
                    SetCapture(hwnd);
                    if GetCapture() == hwnd {
                        state.middle_press.set(Some(action));
                    }
                }
            }
        }
        WM_MBUTTONUP => {
            if let Some(action) = state.middle_press.take() {
                if GetCapture() == hwnd {
                    let matches_press = middle_action(pointer_layout, p) == Some(action);
                    ReleaseCapture();
                    if matches_press {
                        queue(Msg::Act(wid, action));
                    }
                }
            }
        }
        WM_XBUTTONDOWN | WM_XBUTTONDBLCLK | WM_NCXBUTTONDOWN | WM_NCXBUTTONDBLCLK => {
            // Each click queues navigation on release, including in a double-click.
            return 1;
        }
        WM_XBUTTONUP | WM_NCXBUTTONUP => return release_side_button(wid, wp),
        crate::transport::BUTTON => {
            let cmd = match lp {
                1 => engine::media::Command::Play,
                2 => engine::media::Command::Pause,
                _ => return 0,
            };
            queue(Msg::TransportButton(wid, wp, cmd));
            return 0;
        }
        WM_APPCOMMAND => {
            use engine::media::Command;
            use windows_sys::Win32::System::SystemServices::{
                APPCOMMAND_BROWSER_BACKWARD, APPCOMMAND_BROWSER_FORWARD,
                APPCOMMAND_MEDIA_FAST_FORWARD, APPCOMMAND_MEDIA_NEXTTRACK, APPCOMMAND_MEDIA_PAUSE,
                APPCOMMAND_MEDIA_PLAY, APPCOMMAND_MEDIA_PLAY_PAUSE, APPCOMMAND_MEDIA_PREVIOUSTRACK,
                APPCOMMAND_MEDIA_REWIND, APPCOMMAND_MEDIA_STOP,
            };
            let app_command = ((lp >> 16) as u32 & 0xffff) & !FAPPCOMMAND_MASK;
            let command = match app_command {
                APPCOMMAND_BROWSER_BACKWARD | APPCOMMAND_BROWSER_FORWARD => {
                    let action = if app_command == APPCOMMAND_BROWSER_BACKWARD {
                        Action::Back
                    } else {
                        Action::Forward
                    };
                    queue(Msg::Act(wid, action));
                    return 1;
                }
                APPCOMMAND_MEDIA_PLAY_PAUSE => Command::PlayPause,
                APPCOMMAND_MEDIA_PLAY => Command::Play,
                APPCOMMAND_MEDIA_PAUSE => Command::Pause,
                APPCOMMAND_MEDIA_STOP => Command::Stop,
                APPCOMMAND_MEDIA_FAST_FORWARD => Command::SeekForward,
                APPCOMMAND_MEDIA_REWIND => Command::SeekBack,
                APPCOMMAND_MEDIA_NEXTTRACK => Command::NextTrack,
                APPCOMMAND_MEDIA_PREVIOUSTRACK => Command::PreviousTrack,
                _ => return DefWindowProcW(hwnd, msg, wp, lp),
            };
            if GetForegroundWindow() != hwnd
                || (matches!(command, Command::NextTrack | Command::PreviousTrack)
                    && !crate::media_keys::accepts_track_command(&view.window))
            {
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            queue(Msg::MediaKey(wid, command));
            return 1;
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restored_windows_stay_on_the_selected_monitor() {
        let work = RECT {
            left: -1920,
            top: -120,
            right: 0,
            bottom: 920,
        };
        assert_eq!(
            fit([-1800, 0, 900, 720], work, 144, false),
            [-1800, 0, 900, 720],
        );
        assert_eq!(
            fit([i32::MAX, i32::MAX, 0, -10], work, 144, false),
            [-495, 560, 495, 360]
        );
        assert_eq!(
            fit([i32::MIN, i32::MIN, i32::MAX, i32::MAX], work, 144, false),
            [-1920, -120, 1920, 1040]
        );
    }

    #[test]
    fn edits_survive_redirects_only_while_typing_in_the_same_tab() {
        let tab = Tab {
            id: 42,
            url: "https://example.org/".into(),
            loading: true,
            ..Default::default()
        };
        let mut redirected = tab.clone();
        redirected.url.push_str("new");
        assert!(Address::Following.should_refresh(true, Some(&tab), Some(&redirected)));
        assert!(!Address::Typing.should_refresh(true, Some(&tab), Some(&redirected)));
        assert!(Address::Typing.should_refresh(false, Some(&tab), Some(&tab)));
        let mut cancelled = tab.clone();
        cancelled.loading = false;
        assert!(!Address::Following.should_refresh(false, Some(&tab), Some(&cancelled)));
        redirected.id += 1;
        assert!(Address::Typing.should_refresh(true, Some(&tab), Some(&redirected)));
    }

    #[test]
    fn servo_attachment_refreshes_chrome_with_the_same_launch_url() {
        let before = Tab {
            id: 42,
            url: "https://Example.ORG:8443/path?view=private".into(),
            ..Default::default()
        };
        let after = Tab {
            servo: true,
            ..before.clone()
        };
        assert!(Address::Following.should_refresh(false, Some(&before), Some(&after)));
        assert!(!Address::Typing.should_refresh(true, Some(&before), Some(&after)));
        assert!(site_cue_changed(&before, &after));
        assert_eq!(
            fullscreen_origin(Some(&after)),
            "WebRust2 · Launch address · https://example.org:8443"
        );
    }

    #[test]
    fn captions_sanitize_page_text_and_keep_the_private_indicator() {
        let w = Window {
            active: 2,
            tabs: vec![Tab {
                id: 2,
                title: "Hello\0\n\u{202e}".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(caption(&w, false), wide("Hello — Astra"));
        assert_eq!(caption(&w, true), wide("Hello — Astra Private"));
    }

    #[test]
    fn fullscreen_notice_uses_only_the_origin_and_the_effective_exit_action() {
        let mut tab = Tab {
            title: "https://misleading.invalid/".into(),
            url: "https://Example.ORG:8443/secret?view=private#item".into(),
            ..Default::default()
        };
        assert_eq!(fullscreen_origin(Some(&tab)), "https://example.org:8443");
        tab.url = "data:text/plain,example".into();
        assert_eq!(fullscreen_origin(Some(&tab)), "Origin unavailable");
        let mut settings = Settings::default();
        assert_eq!(
            exit_hint(&settings),
            ("Press Escape to exit full screen".to_owned(), true)
        );
        settings
            .shortcuts
            .insert("Escape".into(), "Disabled".into());
        assert_eq!(
            exit_hint(&settings),
            ("Press F11 to exit full screen".to_owned(), true)
        );
        settings
            .shortcuts
            .insert("Fullscreen".into(), "Disabled".into());
        assert_eq!(
            exit_hint(&settings),
            ("Click here to exit full screen".to_owned(), false)
        );
    }

    #[test]
    fn drop_uses_full_tab_indices_after_removal_and_ignores_split_controls() {
        let mut session = model::Session::default();
        let wid = session.new_window(String::new());
        let first = session.windows[0].active;
        let hidden = session.new_tab(wid, String::new(), false);
        session.move_to_workspace(hidden, "Other".into());
        let second = session.new_tab(wid, String::new(), false);
        let third = session.new_tab(wid, String::new(), false);
        session.toggle_split(wid, second);
        for (vertical, compact, collapsed) in [
            (false, false, false),
            (false, true, false),
            (true, false, false),
            (true, false, true),
            (true, true, true),
        ] {
            let window = &session.windows[0];
            let settings = Settings {
                vertical,
                compact,
                collapsed,
                ..Default::default()
            };
            let view = Snapshot::new(window, &settings, (1260, 800, 120, false), None);
            assert!(!view.window.tabs.iter().any(|tab| tab.id == hidden));
            let &(r, _) = view
                .layout
                .hits
                .iter()
                .find(|(_, a)| *a == Action::Select(second))
                .unwrap();
            let before = POINT {
                x: r.left + 1,
                y: r.top + 1,
            };
            let after = POINT {
                x: r.right - 1,
                y: r.bottom - 1,
            };
            assert_eq!(tab_at(&view.layout, before), Some(second));
            assert_eq!(insertion_index(&view, third, before), 2);
            assert_eq!(insertion_index(&view, first, after), 2);
            assert_eq!(insertion_index(&view, 999, after), 3);
            let pane = view.layout.second.unwrap();
            let activate = POINT {
                x: (pane.left + pane.right) / 2,
                y: (pane.top + pane.bottom) / 2,
            };
            assert_eq!(tab_at(&view.layout, activate), None);
            assert_eq!(insertion_index(&view, first, POINT { x: 1500, y: 1500 }), 3);
        }
    }

    #[test]
    fn drop_marker_stays_in_the_dragged_tabs_pin_region() {
        let mut session = model::Session::default();
        let wid = session.new_window(String::new());
        let pinned = session.windows[0].active;
        session.toggle_pin(pinned);
        let regular = session.new_tab(wid, String::new(), false);
        for vertical in [false, true] {
            let settings = Settings {
                vertical,
                ..Settings::default()
            };
            let view = Snapshot::new(
                &session.windows[0],
                &settings,
                (1200, 800, 120, false),
                None,
            );
            let bounds = |id| {
                view.layout
                    .hits
                    .iter()
                    .find(|(_, a)| *a == Action::Select(id))
                    .unwrap()
                    .0
            };
            let tab = bounds(regular);
            let p = POINT {
                x: tab.left + 1,
                y: tab.top + 1,
            };
            let marker = marker_rect(&view, p, true).unwrap();
            if vertical {
                assert_eq!((marker.top + marker.bottom) / 2, bounds(pinned).bottom);
            } else {
                assert_eq!((marker.left + marker.right) / 2, bounds(pinned).right);
            }
        }
    }

    #[test]
    fn dropping_after_visible_tabs_does_not_jump_to_the_end_of_a_large_session() {
        let mut session = model::Session::default();
        let wid = session.new_window(String::new());
        for _ in 1..100 {
            session.new_tab(wid, String::new(), false);
        }
        let mut window = session.windows.remove(0);
        let settings = Settings::default();
        let view = Snapshot::new(&window, &settings, (800, 600, 96, false), None);
        let count = view
            .layout
            .hits
            .iter()
            .filter(|(_, a)| matches!(a, Action::Select(_)))
            .count();
        assert!((2..100).contains(&count));
        assert_eq!(view.window.tabs.len(), count);
        let hidden = window.tabs.last_mut().unwrap();
        hidden.title = "Background page".into();
        hidden.url = "https://example.org/background".into();
        hidden.discarded = true;
        assert!(view.matches_window(&window));
        window.tabs.last_mut().unwrap().pinned = true;
        assert!(!view.matches_window(&window));
        assert_eq!(
            insertion_index(&view, view.window.active, POINT { x: 790, y: 15 }),
            count - 1
        );
    }

    #[test]
    fn media_changes_reuse_layout_and_redraw_only_changed_controls() {
        let mut session = model::Session::default();
        let wid = session.new_window("https://example.org/video".into());
        let other = session.new_tab(wid, "https://example.org/music".into(), false);
        let mut window = session.windows.remove(0);
        let active = window.active;
        let settings = Settings::default();
        let before = Snapshot::new(&window, &settings, (1440, 900, 120, false), None);
        window.tabs[0].title = "Track 2".into();
        window.tabs[1].audio = true;
        let media = Snapshot::new(&window, &settings, before.geometry, Some(&before));
        assert!(Rc::ptr_eq(&before.layout, &media.layout));
        assert!(Rc::ptr_eq(
            &before.displayed_indices,
            &media.displayed_indices
        ));
        assert!(media.matches_window(&window));
        assert!(!before.matches_window(&window));
        let mut controls = Vec::new();
        media.changed_controls(&before, |action| controls.push(action));
        assert_eq!(controls, [Action::Select(active), Action::Select(other)]);

        window.tabs[0].failed = true;
        let failed = Snapshot::new(&window, &settings, media.geometry, Some(&media));
        controls.clear();
        failed.changed_controls(&media, |action| controls.push(action));
        assert_eq!(controls, [Action::Select(active), Action::SiteInfo]);
    }

    #[test]
    fn titled_feed_cursor_rewrites_refresh_the_address_without_repainting_controls() {
        let mut session = model::Session::default();
        session.new_window("https://feed.test:8443/articles?cursor=1".into());
        let mut window = session.windows.remove(0);
        window.tabs[0].title = "Feed".into();
        window.tabs[0].scroll = 1600;
        let settings = Settings::default();
        let geometry = (1280, 820, 96, false);
        let before = Snapshot::new(&window, &settings, geometry, None);
        window.tabs[0].url = "https://feed.test:8443/articles?cursor=2".into();
        window.tabs[0].scroll = 0;
        let after = Snapshot::new(&window, &settings, geometry, Some(&before));
        let old_tab = before.window.active_tab();
        let new_tab = after.window.active_tab();
        assert!(!caption_changed(old_tab, new_tab));
        assert!(Address::Following.should_refresh(false, old_tab, new_tab));
        let new_tab = new_tab.unwrap();
        assert_eq!(new_tab.url, window.tabs[0].url);
        let mut controls = Vec::new();
        after.changed_controls(&before, |action| controls.push(action));
        assert!(controls.is_empty());

        let mut changed = new_tab.clone();
        changed.failed = true;
        assert!(site_cue_changed(new_tab, &changed));
        changed.failed = false;
        changed.url = "https://feed.test:84430/articles?cursor=2".into();
        assert!(site_cue_changed(new_tab, &changed));
        changed.url = "https://feed.test:8443@other.test/articles".into();
        assert!(site_cue_changed(new_tab, &changed));
    }

    #[test]
    fn cursor_rewrites_repaint_untitled_tab_address_fallback() {
        let mut session = model::Session::default();
        session.new_window("https://feed.test/articles?cursor=1".into());
        let mut window = session.windows.remove(0);
        let settings = Settings::default();
        let before = Snapshot::new(&window, &settings, (1280, 820, 96, false), None);
        window.tabs[0].url = "https://feed.test/articles?cursor=2".into();
        let after = Snapshot::new(&window, &settings, before.geometry, Some(&before));
        let mut controls = Vec::new();
        after.changed_controls(&before, |action| controls.push(action));

        assert_eq!(controls, [Action::Select(window.active)]);
    }

    #[test]
    fn split_feed_cursor_rewrites_repaint_only_when_the_displayed_path_changes() {
        let mut session = model::Session::default();
        let wid = session.new_window("https://feed.test/articles?cursor=1".into());
        let other = session.new_tab(wid, "https://feed.test/other#start".into(), false);
        let mut window = session.windows.remove(0);
        window.split = Some(other);
        window.tabs[0].title = "Feed".into();
        window.tabs[1].title = "Other".into();
        let settings = Settings::default();
        let before = Snapshot::new(&window, &settings, (1280, 820, 96, false), None);
        assert!(before.layout.second.is_some());

        window.tabs[0].url = "https://feed.test/articles?cursor=2#page".into();
        window.tabs[1].url = "https://feed.test/other#next".into();
        let cursor = Snapshot::new(&window, &settings, before.geometry, Some(&before));
        let mut controls = Vec::new();
        cursor.changed_controls(&before, |action| controls.push(action));
        assert!(controls.is_empty());

        window.tabs[1].url = "https://feed.test/favorites#next".into();
        let path = Snapshot::new(&window, &settings, cursor.geometry, Some(&cursor));
        path.changed_controls(&cursor, |action| controls.push(action));
        assert_eq!(controls, [Action::Select(other)]);

        window.tabs[0].url = "https://other.test/articles?cursor=2#page".into();
        let site = Snapshot::new(&window, &settings, path.geometry, Some(&path));
        controls.clear();
        site.changed_controls(&path, |action| controls.push(action));
        assert_eq!(controls, [Action::Select(window.active), Action::SiteInfo]);
    }

    #[test]
    fn caption_compares_rendered_title_and_falls_back_to_the_current_origin() {
        let before = Tab {
            title: "\u{202e}".into(),
            url: "https://feed.test/articles?cursor=1".into(),
            ..Tab::default()
        };
        let mut after = before.clone();
        after.url = "https://feed.test/articles?cursor=2".into();
        assert!(!caption_changed(Some(&before), Some(&after)));
        after.url = "https://other.test/articles?cursor=2".into();
        assert!(caption_changed(Some(&before), Some(&after)));
        after.title = "Latest articles".into();
        assert!(caption_changed(Some(&before), Some(&after)));
    }

    #[test]
    fn folding_behind_home_only_repaints_chrome_until_the_page_changes() {
        let mut session = model::Session::default();
        let wid = session.new_window(String::new());
        let active = session.window(wid).unwrap().active;
        let other = session.new_tab(wid, String::new(), false);
        let group = session
            .create_group(other, "Work".into(), "#5998F6".into())
            .unwrap();
        session.select(active);
        let settings = Settings::default();
        let size = (1280, 820, 96, false);
        let old = Snapshot::new(session.window(wid).unwrap(), &settings, size, None);
        session.toggle_group(wid, group);
        let w = session.window(wid).unwrap();
        let folded = Snapshot::new(w, &settings, size, Some(&old));
        assert_eq!(
            folded.toolbar_damage(&old).unwrap().bottom,
            folded.layout.content.top
        );
        let smaller = Snapshot::new(w, &settings, (1100, 800, 96, false), Some(&folded));
        assert!(smaller.toolbar_damage(&folded).is_none());
    }

    #[test]
    fn layout_reuse_respects_loading_split_and_native_page_transitions() {
        let mut session = model::Session::default();
        let wid = session.new_window("https://example.org/".into());
        let split = session.new_tab(wid, String::new(), false);
        session.toggle_split(wid, split);
        let mut window = session.windows.remove(0);
        let settings = Settings::default();
        let geometry = (1280, 820, 96, false);
        let before = Snapshot::new(&window, &settings, geometry, None);
        window.tabs[0].loading = true;
        let loading = Snapshot::new(&window, &settings, geometry, Some(&before));
        assert!(loading.toolbar_damage(&before).is_none());
        assert!(!Rc::ptr_eq(&before.layout, &loading.layout));
        assert!(loading.layout.hits.iter().any(|(_, a)| *a == Action::Stop));
        assert!(!before.same_tooltips(&loading));

        window.tabs[1].url = "https://example.org/other".into();
        let both = Snapshot::new(&window, &settings, geometry, Some(&loading));
        assert!(!Rc::ptr_eq(&loading.layout, &both.layout));
        assert_eq!(loading.layout.hits.len(), both.layout.hits.len() + 1);
        window.tabs[0].url.clear();
        let home = Snapshot::new(&window, &settings, geometry, Some(&both));
        assert!(home.toolbar_damage(&both).is_none());
        assert!(!Rc::ptr_eq(&home.layout, &both.layout));
        assert!(home.layout.hits.len() > both.layout.hits.len());
    }

    #[test]
    fn resize_reuses_order_and_tooltips_until_actions_or_dpi_change() {
        let mut session = model::Session::default();
        session.new_window("https://example.org/".into());
        let mut window = session.windows.remove(0);
        let settings = Settings::default();
        let before = Snapshot::new(&window, &settings, (1280, 820, 96, false), None);
        let wider = Snapshot::new(&window, &settings, (1320, 820, 96, false), Some(&before));
        assert!(Rc::ptr_eq(&before.tab_order, &wider.tab_order));
        assert!(!Rc::ptr_eq(&before.layout, &wider.layout));
        assert!(before.same_tooltips(&wider));
        assert!(!same_rect(before.layout.address, wider.layout.address));
        let damage = before.toolbar_damage(&wider).unwrap();
        assert_eq!(damage.right, 1280);
        assert_eq!(damage.bottom, before.layout.content.top);
        assert!(wider.toolbar_damage(&before).is_none());
        let scaled = Snapshot::new(&window, &settings, (1320, 820, 120, false), Some(&wider));
        assert!(!wider.same_tooltips(&scaled));
        assert!(scaled.toolbar_damage(&wider).is_none());
        window.tabs[0].pinned = true;
        let pinned = Snapshot::new(&window, &settings, scaled.geometry, Some(&scaled));
        assert!(!Rc::ptr_eq(&scaled.tab_order, &pinned.tab_order));
        assert!(!scaled.same_tooltips(&pinned));
    }

    #[test]
    fn snapshot_ignores_site_settings_but_detects_shortcuts_and_preview_settings() {
        let window = Window::default();
        let mut settings = Settings::default();
        let site = "https://example.org";
        settings.zoom.insert(site.into(), 1.5);
        settings.muted_sites.insert(site.into());
        settings.blocked_screen_share.insert(site.into());
        settings.exclusions.push(site.into());
        settings.blocked_hosts = vec!["example.org".into()].into();
        let view = Snapshot::new(&window, &settings, (800, 600, 96, false), None);
        assert!(view.matches_settings(&settings));
        assert!(view.settings.zoom.is_empty());
        assert!(view.settings.muted_sites.is_empty());
        assert!(view.settings.blocked_screen_share.is_empty());
        assert!(view.settings.exclusions.is_empty());
        assert!(view.settings.blocked_hosts.is_empty());
        settings.zoom.clear();
        assert!(view.matches_settings(&settings));
        settings.tab_previews = !settings.tab_previews;
        assert!(!view.matches_settings(&settings));
        settings.tab_previews = !settings.tab_previews;
        settings.shortcuts.insert("NewTab".into(), "Ctrl+B".into());
        assert!(!view.matches_settings(&settings));
        let updated = Snapshot::new(&window, &settings, view.geometry, Some(&view));
        assert!(!view.same_tooltips(&updated));
        assert_eq!(
            tooltip_text(Action::NewTab, &updated).as_deref(),
            Some("New tab  (Ctrl+B)")
        );
    }

    #[test]
    fn frame_snapshot_refreshes_native_painter_preferences() {
        let mut session = model::Session::default();
        session.new_window(String::new());
        let window = &session.windows[0];
        let mut settings = Settings::default();
        let geometry = (800, 600, 96, false);
        let balanced = Snapshot::new(window, &settings, geometry, None);

        settings.mode = "Performance".into();
        assert!(!balanced.matches_settings(&settings));
        let performance = Snapshot::new(window, &settings, geometry, Some(&balanced));
        assert_eq!(performance.settings.mode, "Performance");
        assert!(!performance.settings.lean_streaming);

        settings.lean_streaming = true;
        assert!(!performance.matches_settings(&settings));
        let lean = Snapshot::new(window, &settings, geometry, Some(&performance));
        assert_eq!(lean.settings.mode, "Performance");
        assert!(lean.settings.lean_streaming);
    }

    #[test]
    fn fullscreen_snapshot_retains_active_tab_and_split_snapshot_retains_both_panes() {
        let mut session = model::Session::default();
        let wid = session.new_window("https://example.org/active".into());
        for _ in 0..20 {
            session.new_tab(wid, String::new(), false);
        }
        let split = session.new_tab(wid, "https://example.org/split".into(), false);
        session.toggle_split(wid, split);
        let mut window = session.windows.remove(0);
        let settings = Settings::default();
        let normal = Snapshot::new(&window, &settings, (800, 600, 96, false), None);
        assert!(normal.layout.second.is_some());
        assert!(!normal.layout.hits.iter().any(|&(r, action)| {
            action == Action::Select(split)
                && in_tab_strip(
                    &normal.layout,
                    POINT {
                        x: r.left,
                        y: r.top,
                    },
                )
        }));
        assert!(normal.window.tabs.iter().any(|tab| tab.id == split));
        let full = Snapshot::new(&window, &settings, (800, 600, 96, true), Some(&normal));
        assert_eq!(full.window.tabs.len(), 1);
        assert_eq!(
            fullscreen_origin(full.window.active_tab()),
            "https://example.org"
        );
        assert!(full.matches_window(&window));
        let active = window.active;
        window
            .tabs
            .iter_mut()
            .find(|tab| tab.id == active)
            .unwrap()
            .discarded = true;
        assert!(!full.matches_window(&window));
        let updated = Snapshot::new(&window, &settings, full.geometry, Some(&full));
        assert!(updated.window.active_tab().unwrap().discarded);
        assert!(full.same_tooltips(&updated));
    }
}
