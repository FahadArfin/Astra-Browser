use crate::{home, px, rect};
use model::{Action, Group, Settings, Tab, Window};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use windows_sys::Win32::{
    Foundation::RECT,
    UI::WindowsAndMessaging::{HTCAPTION, HTCLIENT, HTCLOSE, HTMAXBUTTON, HTMINBUTTON},
};

mod bookmark_bar;
mod groups;
mod tab_lifecycle;

pub use bookmark_bar::BookmarkButton;

#[derive(Default)]
pub struct LayoutTools {
    pub private: bool,
    pub bookmarks: Rc<[BookmarkButton]>,
    pub side_panel: bool,
}

#[derive(Default, Clone)]
pub struct Layout {
    pub(crate) raised_group: Option<(u64, usize, RECT)>,
    pub(crate) fold_clip: Option<(u64, RECT)>,
    pub(crate) tab_lifecycle: Option<tab_lifecycle::Paint>,
    pub address: RECT,
    pub bookmark_bar: RECT,
    pub(crate) bookmark_buttons: Rc<[BookmarkButton]>,
    pub content: RECT,
    pub second: Option<RECT>,
    pub side_panel: Option<RECT>,
    pub hits: Vec<(RECT, Action)>,
    /// Windows non-client hit codes share their bounds with the painted buttons.
    pub controls: [(RECT, u32); 3],
    drag: RECT,
    /// Unoccupied title-band area available for the system backdrop.
    pub(crate) caption_backdrop: RECT,
    pub(crate) toolbar: RECT,
    pub(crate) omnibox: RECT,
    pub(crate) chrome_count: usize,
    pub(crate) hidden: usize,
    pub(crate) group_runs: Vec<GroupRun>,
    pub(crate) activate_second: Option<RECT>,
    pub(crate) headers: Option<[RECT; 2]>,
}

#[derive(Clone)]
pub(crate) struct GroupRun {
    pub(crate) id: u64,
    pub(crate) chip: RECT,
    pub(crate) rail: RECT,
}

pub(crate) fn group_title(group: &Group) -> &str {
    let name = group.name.trim();
    if name.is_empty() {
        "Group"
    } else {
        name
    }
}

pub(crate) fn group_chip_width(group: &Group, dpi: u32) -> i32 {
    let characters = group_title(group).chars().take(18).count() as i32;
    px((24 + 7 * characters).max(44), dpi)
}

/// The playing speaker keeps its own slot when hover reveals the close button.
pub fn tab_speaker_bounds(r: RECT, dpi: u32, tab: &Tab, site_muted: bool) -> Option<RECT> {
    if !tab.audio
        || tab.muted
        || site_muted
        || tab.loading
        || tab.failed
        || tab.sleeping
        || tab.discarded
        || tab.url == model::SETTINGS_URL
    {
        return None;
    }
    let d = |n| px(n, dpi);
    let width = r.right - r.left;
    if width < d(24) {
        return Some(r);
    }
    if width < d(88) {
        return Some(rect(
            r.left,
            r.top,
            r.right - d(22).min((width - 1) / 2),
            r.bottom,
        ));
    }
    let right = r.right - d(32);
    Some(rect(right - d(20), r.top, right, r.bottom))
}

#[derive(Clone, Copy)]
struct StripTab<'a> {
    tab: &'a Tab,
    group: Option<&'a Group>,
}

impl StripTab<'_> {
    fn starts_group(self, previous: Option<&Self>) -> bool {
        self.group.is_some_and(|group| {
            previous.and_then(|entry| entry.group.map(|g| g.id)) != Some(group.id)
        })
    }
}

struct TabPage<'a> {
    tabs: VecDeque<StripTab<'a>>,
    used: i32,
    hidden: usize,
}

fn tab_page<'a>(
    w: &'a Window,
    available: i32,
    group_step: i32,
    minimum: impl Fn(StripTab<'a>) -> i32,
) -> TabPage<'a> {
    let minimum = |entry: StripTab<'a>| {
        if entry.group.is_some_and(|g| g.collapsed) {
            0
        } else {
            minimum(entry)
        }
    };
    let active = w.active_tab().map(|tab| tab.id);
    let groups: HashMap<_, _> = w.groups.iter().map(|group| (group.id, group)).collect();
    let mut tabs = w.strip_entries().map(|tab| StripTab {
        tab,
        group: tab.group.and_then(|group| groups.get(&group).copied()),
    });
    let mut page = TabPage {
        tabs: VecDeque::new(),
        used: 0,
        hidden: 0,
    };
    let mut reached_active = false;
    for entry in tabs.by_ref() {
        let next_step = |page: &TabPage<'_>| {
            minimum(entry) + group_step * i32::from(entry.starts_group(page.tabs.back()))
        };
        if reached_active && page.used + next_step(&page) > available {
            page.hidden += 1;
            break;
        }
        // Keep the active tab reachable even when its minimum size exceeds the strip.
        while page.used + next_step(&page) > available {
            let Some(oldest) = page.tabs.pop_front() else {
                break;
            };
            page.used -= minimum(oldest);
            if oldest.starts_group(page.tabs.front()) {
                page.used -= group_step;
            }
            page.hidden += 1;
        }
        page.used += next_step(&page);
        page.tabs.push_back(entry);
        reached_active |= active.is_none_or(|id| id == entry.tab.id);
    }
    page.hidden += tabs.count();
    page
}

impl Layout {
    pub fn toolbar_bottom(&self) -> i32 {
        self.toolbar.bottom
    }

    /// The painted activity strip fits in the gap below the address field.
    pub fn load_progress_bounds(&self, dpi: u32) -> Option<RECT> {
        let d = |n| px(n, dpi).max(1);
        let left = self.omnibox.left + d(8);
        let right = self.omnibox.right - d(8);
        let top = self.omnibox.bottom + d(1);
        let bottom = (top + d(2)).min(self.toolbar.bottom - d(1));
        (right - left >= d(24) && top < bottom).then(|| rect(left, top, right, bottom))
    }

    /// Tabs eligible for this strip that do not fit in its current layout.
    pub fn hidden_tab_count(&self) -> usize {
        self.hidden
    }

    /// Nested buttons (close and site information) precede their parent.
    pub fn hit(&self, x: i32, y: i32) -> Option<Action> {
        self.hits.iter().find_map(|(r, a)| {
            (x >= r.left && x < r.right && y >= r.top && y < r.bottom).then_some(*a)
        })
    }

    pub fn frame_hit(&self, x: i32, y: i32) -> u32 {
        let inside = |r: &RECT| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
        if let Some((_, code)) = self.controls.iter().find(|(r, _)| inside(r)) {
            return *code;
        }
        let departing_tab = self
            .tab_lifecycle
            .as_ref()
            .is_some_and(|tab| tab.closed.is_some() && inside(&tab.bounds));
        if inside(&self.drag) && self.hit(x, y).is_none() && !departing_tab {
            return HTCAPTION;
        }
        HTCLIENT
    }

    pub fn empty_tab_strip_at(&self, x: i32, y: i32) -> bool {
        let gap = self.caption_backdrop;
        // Only the horizontal layout places the toolbar below the tab strip.
        self.toolbar.top > 0
            && (gap.left..gap.right).contains(&x)
            && (gap.top..gap.bottom).contains(&y)
            && self.frame_hit(x, y) == HTCAPTION
    }

    fn add(&mut self, r: RECT, action: Action) {
        if r.right > r.left && r.bottom > r.top {
            self.hits.push((r, action));
        }
    }

    fn tab(&mut self, r: RECT, tab: &Tab, dpi: u32) {
        let d = |n| px(n, dpi);
        let width = r.right - r.left;
        if width >= d(24) {
            let mid = (r.top + r.bottom) / 2;
            let half = d(12).min((r.bottom - r.top) / 2);
            let (left, right) = if width < d(88) {
                (r.right - d(22).min((width - 1) / 2), r.right - d(1))
            } else {
                (r.right - d(28), r.right - d(4))
            };
            self.add(
                rect(left, mid - half, right, mid + half),
                Action::Close(tab.id),
            );
        }
        self.add(r, Action::Select(tab.id));
    }

    fn group_run(&mut self, id: u64, chip: RECT, rail: RECT) {
        self.add(chip, Action::ToggleGroup(id));
        self.group_runs.push(GroupRun { id, chip, rail });
    }

    fn horizontal(&mut self, w: &Window, s: &Settings, dpi: u32, width: i32) {
        let d = |n| px(n, dpi);
        let top = d(if s.compact { 4 } else { 6 });
        let bottom = self.toolbar.top - d(2);
        let button = bottom - top;
        let mut x = d(6);
        let mut end = width - d(6);
        let gap = d(4);
        let slot = button + gap;
        end -= button;
        self.add(rect(end, top, end + button, bottom), Action::SearchTabs);
        // Even a full strip of tabs leaves a reliable place to grab the window.
        let grip = d(if width >= d(460) { 58 } else { 32 });
        let available = (end - x - slot - grip).max(0);
        let min = d(if s.compact { 100 } else { 116 });
        let pin = d(if s.compact { 36 } else { 40 }) + gap;
        let group_step = d(48) + gap;
        let page = tab_page(w, available, group_step, |entry| {
            if entry.tab.pinned {
                pin
            } else if entry.group.is_some() {
                min - d(30)
            } else {
                min
            }
        });
        self.hidden = page.hidden;
        let mut pinned = 0;
        let mut unpinned = 0;
        for entry in &page.tabs {
            if entry.group.is_some_and(|g| g.collapsed) {
                continue;
            }
            if entry.tab.pinned {
                pinned += 1;
            } else {
                unpinned += 1;
            }
        }
        let groups = page
            .tabs
            .iter()
            .scan(None, |previous, entry| {
                let started = entry.starts_group(*previous);
                *previous = Some(entry);
                Some(entry.group.filter(|_| started))
            })
            .flatten();
        let group_count = groups.clone().count() as i32;
        let spare = (available - page.used).max(0) / (group_count + unpinned).max(1);
        // When only a clipped active tab fits, keep both its pill and its icon available.
        let fallback_tab = d(24).min(available / 2);
        let chip_limit = (group_step + spare).min(available - fallback_tab);
        let chip_step = |group| (group_chip_width(group, dpi) + gap).min(chip_limit);
        let tab_space = available - groups.map(chip_step).sum::<i32>();
        let pinned_step = pin.min(tab_space);
        let regular = ((tab_space - pinned_step * pinned) / unpinned.max(1)).min(d(if s.compact {
            202
        } else {
            236
        }));
        let chip_height = d(22).min(button);
        let chip_top = top + (button - chip_height) / 2;
        let mut previous = None;
        for entry in &page.tabs {
            if let Some(group) = entry.group.filter(|_| entry.starts_group(previous)) {
                let step = chip_step(group);
                if step > gap {
                    let chip = rect(x, chip_top, x + step - gap, chip_top + chip_height);
                    let rail = rect(x, top - d(3), chip.right, top);
                    self.group_run(group.id, chip, rail);
                    x += step;
                }
            }
            if entry.group.is_some_and(|g| g.collapsed) {
                previous = Some(entry);
                continue;
            }
            let step = if entry.tab.pinned {
                pinned_step
            } else {
                regular
            };
            let bounds = rect(x, top, x + step - gap, bottom);
            self.tab(bounds, entry.tab, dpi);
            if let Some(run) = self
                .group_runs
                .last_mut()
                .filter(|run| entry.group.is_some_and(|group| group.id == run.id))
            {
                run.rail.right = run.rail.right.max(bounds.right);
            }
            x += step;
            previous = Some(entry);
        }
        self.add(rect(x, top, x + button, bottom), Action::NewTab);
        self.caption_backdrop = rect((x + button).min(end), 0, end, self.drag.bottom);
    }

    fn vertical(&mut self, w: &Window, s: &Settings, dpi: u32, height: i32) {
        let d = |n| px(n, dpi);
        let edge = d(6);
        let end = self.toolbar.left - edge;
        let button = d(if s.compact { 28 } else { 34 });
        let slim = end - edge < d(100);
        let mut y = (self.toolbar.bottom - button) / 2;
        self.add(
            rect(edge, y, edge + button, y + button),
            Action::CollapseSidebar,
        );
        if !slim {
            self.add(
                rect(edge + button + d(2), y, end - button - d(2), y + button),
                Action::Workspace,
            );
            self.add(rect(end - button, y, end, y + button), Action::SearchTabs);
        }
        y = self.toolbar.bottom + d(4);
        let mut bottom = height - edge;
        let stride = button + d(4);
        self.add(rect(edge, bottom - button, end, bottom), Action::Vertical);
        bottom -= stride;
        if slim {
            self.add(rect(edge, bottom - button, end, bottom), Action::SearchTabs);
            bottom -= stride;
        }
        let available = bottom - y - stride;
        let gap = d(4);
        if available >= stride {
            let group_step = d(22) + gap;
            let page = tab_page(w, available, group_step, |_| stride);
            self.hidden = page.hidden;
            let chip_step = group_step.min(available - stride);
            let mut previous = None;
            for entry in &page.tabs {
                if let Some(group) = entry.group.filter(|_| entry.starts_group(previous)) {
                    if chip_step > gap {
                        let chip = rect(
                            edge,
                            y,
                            end.min(edge + group_chip_width(group, dpi)),
                            y + chip_step - gap,
                        );
                        let rail = rect(edge - d(4), y, edge - d(1), chip.bottom);
                        self.group_run(group.id, chip, rail);
                        y += chip_step;
                    }
                }
                if entry.group.is_some_and(|g| g.collapsed) {
                    previous = Some(entry);
                    continue;
                }
                self.tab(rect(edge, y, end, y + button), entry.tab, dpi);
                if let Some(run) = self
                    .group_runs
                    .last_mut()
                    .filter(|run| entry.group.is_some_and(|group| group.id == run.id))
                {
                    run.rail.bottom = y + button;
                }
                y += stride;
                previous = Some(entry);
            }
        } else {
            self.hidden = w.strip_entries().count();
        }
        if y + button <= bottom {
            self.add(rect(edge, y, end, y + button), Action::NewTab);
        }
    }

    fn navigation(&mut self, tab: Option<&Tab>, s: &Settings, dpi: u32, private: bool) {
        let d = |n| px(n, dpi);
        let mut r = self.toolbar;
        if s.vertical {
            r.right = self.drag.left;
        }
        let width = r.right - r.left;
        let center = (r.top + r.bottom) / 2;
        let side = d(if s.compact { 30 } else { 34 });
        let step = side + d(2);
        let top = center - side / 2;
        let bottom = top + side;
        let mut x = r.left + d(8);
        let mut end = r.right - d(8);
        let reload = if tab.is_some_and(|t| t.loading) {
            Action::Stop
        } else {
            Action::Reload
        };
        for (action, show) in [
            (Action::Back, 158),
            (Action::Forward, 390),
            (reload, 255),
            (Action::Home, 610),
        ] {
            if width >= d(show) {
                self.add(rect(x, top, x + side, bottom), action);
                x += step;
            }
        }
        for (action, show) in [
            (Action::Menu, 120),
            (Action::Profiles, 460),
            (Action::Downloads, 540),
            (Action::Bookmarks, 695),
            (Action::Extensions, 800),
        ] {
            if width >= d(show) && (action != Action::Profiles || !private) {
                self.add(rect(end - side, top, end, bottom), action);
                end -= step;
            }
        }
        let pin_slots = if private {
            0
        } else {
            ((end - x - d(250)).max(0) / step) as usize
        };
        for pin in s.toolbar_extensions.iter().take(pin_slots).rev() {
            self.add(
                rect(end - side, top, end, bottom),
                Action::PinnedExtension(pin.id),
            );
            end -= step;
        }
        x += d(4);
        end -= d(4);
        let pad = d(1);
        self.omnibox = rect(x, top - pad, end, bottom + pad);
        let accessory = d(28);
        if end - x >= d(110) {
            self.add(
                rect(x + d(4), top + d(3), x + accessory, bottom - d(3)),
                Action::SiteInfo,
            );
            x += accessory;
        }
        if end - x >= d(130) {
            self.add(
                rect(end - accessory, top + d(3), end - d(4), bottom - d(3)),
                Action::Bookmark,
            );
            end -= accessory;
        }
        self.add(self.omnibox, Action::FocusAddress);
        let edit_height = d(22);
        self.address = rect(
            x + d(4),
            center - edit_height / 2,
            end - d(4),
            center - edit_height / 2 + edit_height,
        );
    }
}

pub fn layout(
    width: i32,
    height: i32,
    dpi: u32,
    w: &Window,
    s: &Settings,
    fullscreen: bool,
) -> Layout {
    layout_with_privacy(width, height, dpi, w, s, fullscreen, false)
}

pub fn layout_with_privacy(
    width: i32,
    height: i32,
    dpi: u32,
    w: &Window,
    s: &Settings,
    fullscreen: bool,
    private: bool,
) -> Layout {
    layout_with_tools(
        width,
        height,
        dpi,
        w,
        s,
        fullscreen,
        LayoutTools {
            private,
            ..LayoutTools::default()
        },
    )
}

pub fn layout_with_tools(
    width: i32,
    height: i32,
    dpi: u32,
    w: &Window,
    s: &Settings,
    fullscreen: bool,
    tools: LayoutTools,
) -> Layout {
    let d = |n| px(n, dpi);
    let mut l = Layout::default();
    let active = w.active_tab();
    let second = w.split.filter(|_| !fullscreen).and_then(|id| {
        w.tabs
            .iter()
            .find(|t| t.id == id && t.id != w.active && t.workspace == w.workspace)
    });
    let split_gap = d(6);
    if !fullscreen {
        let top = if s.vertical {
            0
        } else {
            d(if s.compact { 34 } else { 40 })
        };
        let expanded_sidebar = d(if s.compact { 200 } else { 228 });
        // A wider tab strip should leave room for two narrow page viewports.
        let split_needs_space =
            second.is_some() && width - expanded_sidebar - split_gap < 2 * d(320);
        let left = if !s.vertical {
            0
        } else if s.collapsed || width < d(670) || split_needs_space {
            d(if s.compact { 42 } else { 48 })
        } else {
            expanded_sidebar
        };
        l.toolbar = rect(left, top, width, top + d(if s.compact { 40 } else { 46 }));
        let row = if s.vertical {
            l.toolbar.bottom - 1
        } else {
            top
        };
        let unit = d(if width < d(425) {
            36
        } else if width < d(600) {
            40
        } else {
            46
        })
        .min(width / 3);
        let controls_left = width - 3 * unit;
        for (index, code) in [HTMINBUTTON, HTMAXBUTTON, HTCLOSE].into_iter().enumerate() {
            let x = controls_left + index as i32 * unit;
            l.controls[index] = (rect(x, 0, x + unit, row), code);
        }
        let drag_from = if s.vertical {
            controls_left - d(if width < d(600) { 24 } else { 42 })
        } else {
            0
        };
        l.drag = rect(drag_from, 0, controls_left, row);
        if s.vertical {
            l.vertical(w, s, dpi, height);
            l.caption_backdrop = rect(
                left.max(drag_from).min(controls_left),
                0,
                controls_left,
                row,
            );
        } else {
            l.horizontal(w, s, dpi, controls_left - d(4));
        }
        l.navigation(active, s, dpi, tools.private);
        if !tools.private && bookmark_bar::visible(s.bookmark_bar, active) {
            l.place_bookmark_bar(height, dpi, s.compact, tools.bookmarks);
        }
    }
    l.chrome_count = l.hits.len();
    l.content = rect(
        l.toolbar.left.min(width),
        l.toolbar.bottom.max(l.bookmark_bar.bottom).min(height),
        width,
        height,
    );
    let mut page_right = width;
    if tools.side_panel && !tools.private && !fullscreen && height - l.content.top >= d(215) {
        let min_page = d(if second.is_some() { 490 } else { 230 });
        let dock_width = (width - l.content.left - min_page - split_gap).min(d(310));
        if dock_width >= d(244) {
            let dock_left = width - dock_width;
            l.side_panel = Some(rect(dock_left, l.content.top, width, height));
            page_right = dock_left - split_gap;
            l.content.right = page_right;
        }
    }
    if let Some(tab) = second.filter(|_| page_right - l.content.left > d(16)) {
        let mid = (page_right + l.content.left - split_gap) / 2;
        l.content.right = mid;
        let top = l.content.top;
        l.content.top = (top + d(if s.compact { 24 } else { 28 })).min(height);
        let left = rect(l.content.left, top, mid, l.content.top);
        let right = rect(mid + split_gap, top, page_right, l.content.top);
        l.headers = Some([left, right]);
        l.add(left, Action::Select(w.active));
        l.add(right, Action::Select(tab.id));
        let pane = rect(mid + split_gap, l.content.top, page_right, height);
        l.second = Some(pane);
        if tab.url.is_empty() {
            let x = (pane.left + pane.right) / 2;
            let y = (pane.top + pane.bottom) / 2;
            let half = d(88).min((pane.right - pane.left) / 2);
            let bounds = rect(
                x - half,
                (y - d(18)).max(pane.top),
                x + half,
                (y + d(18)).min(pane.bottom),
            );
            l.activate_second = Some(bounds);
            l.add(bounds, Action::Select(tab.id));
        }
    }
    if active.is_none_or(|t| t.url.is_empty()) {
        l.hits
            .extend(home::selected_layout(l.content, dpi, s.home_sites).hits());
    }
    l
}

#[cfg(test)]
mod tests {
    use super::*;
    use model::Group;

    fn window(count: u64) -> Window {
        Window {
            tabs: (1..=count)
                .map(|id| Tab {
                    id,
                    url: "https://example.com/".into(),
                    ..Default::default()
                })
                .collect(),
            active: count,
            ..Default::default()
        }
    }
    fn hit_center(l: &Layout, a: Action) {
        let r = l
            .hits
            .iter()
            .find(|(_, v)| *v == a)
            .expect("missing action")
            .0;
        assert_eq!(
            l.hit((r.left + r.right) / 2, (r.top + r.bottom) / 2),
            Some(a)
        );
    }

    #[test]
    fn horizontal_strip_starts_with_the_first_tab() {
        for dpi in [96, 144, 192] {
            for compact in [false, true] {
                let mut w = window(2);
                w.workspace = "Work".into();
                for tab in &mut w.tabs {
                    tab.workspace = w.workspace.clone();
                }
                let l = layout(
                    1600,
                    900,
                    dpi,
                    &w,
                    &Settings {
                        compact,
                        ..Default::default()
                    },
                    false,
                );
                assert!(!l
                    .hits
                    .iter()
                    .any(|(_, a)| matches!(a, Action::Vertical | Action::Workspace)));
                let first = l
                    .hits
                    .iter()
                    .find(|(_, a)| *a == Action::Select(1))
                    .unwrap();
                assert_eq!(first.0.left, px(6, dpi));
                hit_center(&l, Action::Select(1));
                hit_center(&l, Action::NewTab);
                hit_center(&l, Action::SearchTabs);
            }
        }
    }

    #[test]
    fn integrated_controls_leave_a_drag_target_and_never_cover_browser_controls() {
        for dpi in [96, 120, 144, 192] {
            // Allow for the native resize insets of a 330 by 240 outer frame.
            let sizes = [
                (312, 232),
                (344, 580),
                (360, 580),
                (424, 580),
                (440, 580),
                (600, 580),
                (670, 580),
                (920, 580),
                (1280, 580),
            ];
            for (width, height) in sizes {
                for vertical in [false, true] {
                    for compact in [false, true] {
                        let s = Settings {
                            vertical,
                            compact,
                            ..Default::default()
                        };
                        let w = window(100);
                        let l = layout(px(width, dpi), px(height, dpi), dpi, &w, &s, false);
                        let y = px(20, dpi);
                        for (r, code) in l.controls {
                            assert_eq!(l.frame_hit((r.left + r.right) / 2, y), code);
                            assert!(l
                                .hits
                                .iter()
                                .all(|(h, _)| h.top >= r.bottom || h.right <= r.left));
                        }
                        let mut longest = 0;
                        let mut span = 0;
                        for x in l.drag.left..l.drag.right {
                            if l.frame_hit(x, y) == HTCAPTION {
                                span += 1;
                            } else {
                                span = 0;
                            }
                            longest = longest.max(span);
                        }
                        assert!(longest >= px(22, dpi));
                        let backdrop = l.caption_backdrop;
                        assert!(backdrop.right - backdrop.left >= px(22, dpi));
                        assert!(backdrop.left >= l.drag.left && backdrop.right <= l.drag.right);
                        assert!(backdrop.top >= l.drag.top && backdrop.bottom <= l.drag.bottom);
                        assert!(l.hits.iter().all(|(r, _)| {
                            r.right <= backdrop.left
                                || r.left >= backdrop.right
                                || r.top >= backdrop.bottom
                                || r.bottom <= backdrop.top
                        }));
                        assert!(l.address.right - l.address.left >= px(50, dpi));
                        hit_center(&l, Action::NewTab);
                        hit_center(&l, Action::Menu);
                        hit_center(&l, Action::Select(100));
                        assert_eq!(l.frame_hit(l.address.left, l.address.top), HTCLIENT);
                    }
                }
            }
        }
        let full = layout(1080, 720, 96, &window(1), &Settings::default(), true);
        assert_eq!(full.caption_backdrop.bottom, full.caption_backdrop.top);
        assert_eq!(full.frame_hit(1070, 20), HTCLIENT);
        assert_eq!(full.frame_hit(500, 20), HTCLIENT);
    }

    #[test]
    fn profile_button_fits_next_to_menu_and_stays_out_of_private_windows() {
        let w = window(1);
        for dpi in [96, 120, 144, 192] {
            for vertical in [false, true] {
                for compact in [false, true] {
                    let s = Settings {
                        vertical,
                        compact,
                        ..Default::default()
                    };
                    let width = px(1120, dpi);
                    let height = px(720, dpi);
                    let regular = layout(width, height, dpi, &w, &s, false);
                    hit_center(&regular, Action::Profiles);
                    let bounds = |action| {
                        regular
                            .hits
                            .iter()
                            .find(|(_, hit)| *hit == action)
                            .unwrap()
                            .0
                    };
                    let button = bounds(Action::Profiles);
                    assert!(regular.address.right < button.left);
                    assert!(button.right < bounds(Action::Menu).left);
                    for hidden in [
                        layout(px(440, dpi), height, dpi, &w, &s, false),
                        layout_with_privacy(width, height, dpi, &w, &s, false, true),
                    ] {
                        hit_center(&hidden, Action::Menu);
                        assert!(hidden.hits.iter().all(|(_, a)| *a != Action::Profiles));
                    }
                }
            }
        }
    }

    #[test]
    fn split_panes_have_no_toolbar_button() {
        let mut w = window(2);
        for split in [None, Some(1)] {
            w.split = split;
            for vertical in [false, true] {
                let s = Settings {
                    vertical,
                    ..Default::default()
                };
                let l = layout(1600, 900, 96, &w, &s, false);
                assert_eq!(l.second.is_some(), split.is_some());
                for action in [
                    Action::Extensions,
                    Action::Bookmarks,
                    Action::Downloads,
                    Action::Menu,
                ] {
                    hit_center(&l, action);
                }
                assert!(!l.hits.iter().any(|(_, action)| *action == Action::Split));
            }
        }
    }

    #[test]
    fn extension_pins_fit_the_toolbar_and_stay_out_of_private_windows() {
        let pins = (*b"abc").map(|letter| model::ToolbarExtension {
            id: [letter; 32],
            name: char::from(letter).to_string(),
        });
        let window = window(1);
        for dpi in [96, 144, 192] {
            for vertical in [false, true] {
                let settings = Settings {
                    vertical,
                    toolbar_extensions: pins.to_vec().into(),
                    ..Settings::default()
                };
                let wide = layout(px(1440, dpi), px(720, dpi), dpi, &window, &settings, false);
                let mut right = wide.address.right;
                for pin in &pins {
                    let action = Action::PinnedExtension(pin.id);
                    hit_center(&wide, action);
                    let bounds = wide.hits.iter().find(|(_, a)| *a == action).unwrap().0;
                    assert!(bounds.left >= right);
                    right = bounds.right;
                }
                let narrow = layout(px(330, dpi), px(500, dpi), dpi, &window, &settings, false);
                let private = layout_with_privacy(
                    px(1440, dpi),
                    px(720, dpi),
                    dpi,
                    &window,
                    &settings,
                    false,
                    true,
                );
                for restricted in [narrow, private] {
                    assert!(restricted.address.right - restricted.address.left >= px(50, dpi));
                    assert!(!restricted
                        .hits
                        .iter()
                        .any(|(_, action)| matches!(action, Action::PinnedExtension(_))));
                }
            }
        }
    }

    #[test]
    fn large_sessions_keep_active_and_navigation_reachable() {
        let mut w = window(500);
        for t in w.tabs.iter_mut().take(80) {
            t.pinned = true;
        }
        for dpi in [96, 120, 144, 168, 192] {
            for (vertical, collapsed) in [(false, false), (true, false), (true, true)] {
                for compact in [false, true] {
                    let s = Settings {
                        vertical,
                        collapsed,
                        compact,
                        ..Default::default()
                    };
                    for width in [440, 680, 1280] {
                        let l = layout(px(width, dpi), px(720, dpi), dpi, &w, &s, false);
                        assert!(l.hidden > 0);
                        assert!(
                            l.content.top > l.address.bottom && l.address.right > l.address.left
                        );
                        assert!(
                            l.address.left > l.content.left && l.address.right < l.content.right
                        );
                        for a in [
                            Action::Select(500),
                            Action::NewTab,
                            Action::Menu,
                            Action::SearchTabs,
                            Action::Back,
                        ] {
                            hit_center(&l, a);
                        }
                        for (r, _) in &l.hits {
                            assert!(
                                r.left >= 0
                                    && r.right <= px(width, dpi)
                                    && r.top >= 0
                                    && r.bottom <= px(720, dpi)
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn narrow_tabs_keep_separate_select_and_close_targets() {
        for dpi in [96, 120, 144, 192] {
            for width in [24, 34, 42, 80, 88, 218] {
                let mut l = Layout::default();
                let w = window(1);
                l.tab(rect(0, 0, px(width, dpi), px(30, dpi)), &w.tabs[0], dpi);
                hit_center(&l, Action::Select(1));
                hit_center(&l, Action::Close(1));
            }
        }
    }

    #[test]
    fn grouped_tab_targets_take_precedence_and_pins_can_close() {
        let mut w = window(3);
        w.tabs[0].pinned = true;
        w.tabs[1].group = Some(9);
        w.tabs[2].group = Some(9);
        w.groups.push(Group {
            id: 9,
            collapsed: true,
            ..Default::default()
        });
        let l = layout(1200, 800, 96, &w, &Settings::default(), false);
        for a in [
            Action::Select(1),
            Action::Close(1),
            Action::ToggleGroup(9),
            Action::SiteInfo,
            Action::Bookmark,
        ] {
            hit_center(&l, a);
        }
        for vertical in [false, true] {
            let l = layout(
                1200,
                800,
                96,
                &w,
                &Settings {
                    vertical,
                    ..Default::default()
                },
                false,
            );
            hit_center(&l, Action::ToggleGroup(9));
            assert!(!l
                .hits
                .iter()
                .any(|(_, a)| matches!(a, Action::Select(2 | 3) | Action::Close(2 | 3))));
        }
    }

    #[test]
    fn web_panes_stay_outside_native_chrome() {
        let mut w = window(2);
        for split in [None, Some(1)] {
            w.split = split;
            for (vertical, collapsed) in [(false, false), (true, false), (true, true)] {
                for compact in [false, true] {
                    let s = Settings {
                        vertical,
                        collapsed,
                        compact,
                        ..Default::default()
                    };
                    for dpi in [96, 120, 144, 192] {
                        for (width, height) in [(312, 232), (670, 580), (1280, 720)] {
                            let l = layout(px(width, dpi), px(height, dpi), dpi, &w, &s, false);
                            assert_eq!(l.second.is_some(), split.is_some());
                            assert!(l.address.right > l.address.left);
                            assert!(l.address.bottom > l.address.top);

                            // Both panes have live documents, so every hit belongs to native chrome.
                            let chrome = l
                                .hits
                                .iter()
                                .map(|(bounds, _)| bounds)
                                .chain(l.controls.iter().map(|(bounds, _)| bounds))
                                .chain([&l.address, &l.drag, &l.toolbar, &l.caption_backdrop]);
                            for pane in Some(l.content).into_iter().chain(l.second) {
                                assert!(pane.left < pane.right && pane.top < pane.bottom);
                                for bounds in chrome.clone() {
                                    assert!(
                                        bounds.left.max(pane.left) >= bounds.right.min(pane.right)
                                            || bounds.top.max(pane.top)
                                                >= bounds.bottom.min(pane.bottom),
                                        "web pane overlaps native chrome at {width}x{height} DIP, \
                                         DPI {dpi}, vertical={vertical}, collapsed={collapsed}, \
                                         compact={compact}, split={split:?}"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn fullscreen_and_split_bounds_preserve_site_content() {
        let mut w = window(2);
        let s = Settings::default();
        let full = layout(1365, 768, 120, &w, &s, true);
        assert_eq!(
            (
                full.content.left,
                full.content.top,
                full.content.right,
                full.content.bottom
            ),
            (0, 0, 1365, 768)
        );
        assert!(full.hits.is_empty());
        assert_eq!(full.address.right, 0);
        w.split = Some(1);
        w.tabs[1].url.clear();
        let l = layout(1365, 768, 120, &w, &s, false);
        let second = l.second.unwrap();
        assert_eq!(second.left - l.content.right, px(6, 120));
        assert_eq!(second.top, l.content.top);
        assert!((second.right - second.left - l.content.right).abs() <= 1);
        hit_center(&l, Action::Quick(0));
        assert!(l.hits[l.chrome_count + 2..]
            .iter()
            .all(|(r, _)| r.right <= l.content.right));
        for (r, id) in l.headers.unwrap().into_iter().zip([2, 1]) {
            assert_eq!(r.bottom, l.content.top);
            assert_eq!(
                l.hit((r.left + r.right) / 2, (r.top + r.bottom) / 2),
                Some(Action::Select(id))
            );
        }
        let fullscreen = layout(1365, 768, 120, &w, &s, true);
        assert!(fullscreen.second.is_none() && fullscreen.headers.is_none());
        assert_eq!(
            (fullscreen.content.top, fullscreen.content.right),
            (0, 1365)
        );
        w.tabs[0].url.clear();
        let l = layout(1365, 768, 120, &w, &s, false);
        let button = l
            .activate_second
            .expect("empty secondary pane must be reachable");
        assert!(button.left >= l.second.unwrap().left);
        assert_eq!(
            l.hit(
                (button.left + button.right) / 2,
                (button.top + button.bottom) / 2
            ),
            Some(Action::Select(1))
        );
    }

    #[test]
    fn vertical_split_collapses_the_sidebar_until_both_panes_have_room() {
        let mut w = window(2);
        for dpi in [96, 120, 144, 168, 192] {
            let d = |n| px(n, dpi);
            for compact in [false, true] {
                let mut s = Settings {
                    vertical: true,
                    compact,
                    ..Default::default()
                };
                let expanded = d(if compact { 200 } else { 228 });
                let collapsed = d(if compact { 42 } else { 48 });
                let threshold = expanded + d(6) + 2 * d(320);
                w.split = Some(1);
                for (width, sidebar) in [
                    (d(720), collapsed),
                    (threshold - 1, collapsed),
                    (threshold, expanded),
                ] {
                    let l = layout(width, d(720), dpi, &w, &s, false);
                    let second = l.second.expect("show both tabs");
                    assert_eq!(l.content.left, sidebar);
                    assert!(l.content.right - l.content.left >= d(320));
                    assert!(second.right - second.left >= d(320));
                    assert_eq!(second.left - l.content.right, d(6));
                    hit_center(&l, Action::Select(2));
                    hit_center(&l, Action::SearchTabs);
                }

                s.collapsed = true;
                let l = layout(threshold, d(720), dpi, &w, &s, false);
                assert_eq!(l.content.left, collapsed);

                s.collapsed = false;
                w.split = Some(w.active);
                let l = layout(d(720), d(720), dpi, &w, &s, false);
                assert_eq!(l.content.left, expanded);
                assert!(l.second.is_none());
            }
        }
    }

    #[test]
    fn toolbar_tracks_load_state_and_native_edit() {
        let mut w = window(1);
        let s = Settings::default();
        for loading in [false, true] {
            w.tabs[0].loading = loading;
            let l = layout(1024, 620, 144, &w, &s, false);
            let r = l.address;
            assert_eq!(l.hit(r.left, r.top), Some(Action::FocusAddress));
            assert_eq!(l.hit(r.right - 1, r.bottom - 1), Some(Action::FocusAddress));
            hit_center(
                &l,
                if loading {
                    Action::Stop
                } else {
                    Action::Reload
                },
            );
            assert!(!l.hits.iter().any(|(_, a)| *a
                == if loading {
                    Action::Reload
                } else {
                    Action::Stop
                }));
        }
    }
}
