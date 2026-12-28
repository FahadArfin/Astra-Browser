use crate::{home, px, rect};
use model::{Action, Settings, Tab, Window};
use std::collections::VecDeque;
use windows_sys::Win32::{
    Foundation::RECT,
    UI::WindowsAndMessaging::{HTCAPTION, HTCLIENT, HTCLOSE, HTMAXBUTTON, HTMINBUTTON},
};

#[derive(Default)]
pub struct Layout {
    pub address: RECT,
    pub content: RECT,
    pub second: Option<RECT>,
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
    pub(crate) activate_second: Option<RECT>,
    pub(crate) headers: Option<[RECT; 2]>,
}

impl Layout {
    /// Tabs eligible for this strip that do not fit in its current layout.
    pub fn hidden_tab_count(&self) -> usize {
        self.hidden
    }

    /// Nested buttons (close, group, site information) precede their parent.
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
        if inside(&self.drag) && self.hit(x, y).is_none() {
            return HTCAPTION;
        }
        HTCLIENT
    }

    fn add(&mut self, r: RECT, action: Action) {
        if r.right > r.left && r.bottom > r.top {
            self.hits.push((r, action));
        }
    }

    fn tab(&mut self, r: RECT, tab: &Tab, dpi: u32, vertical: bool, group_start: bool) {
        let d = |n| px(n, dpi);
        let width = r.right - r.left;
        if width >= d(88) && !tab.pinned {
            let mid = (r.top + r.bottom) / 2;
            let half = d(12);
            self.add(
                rect(r.right - d(28), mid - half, r.right - d(4), mid + half),
                Action::Close(tab.id),
            );
        }
        if group_start {
            if let Some(g) = tab.group {
                if width >= d(110) && (vertical || !tab.pinned) {
                    let chip = if width >= d(196) { d(72) } else { d(24) };
                    self.add(
                        rect(
                            r.left + d(6),
                            r.top + d(4),
                            r.left + d(6) + chip,
                            r.bottom - d(4),
                        ),
                        Action::ToggleGroup(g),
                    );
                }
            }
        }
        self.add(r, Action::Select(tab.id));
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
        self.add(rect(x, top, x + button, bottom), Action::Vertical);
        x += slot;
        if width >= d(500) {
            let workspace = if !w.workspace.is_empty() && width >= d(740) {
                d(110)
            } else {
                button
            };
            self.add(rect(x, top, x + workspace, bottom), Action::Workspace);
            x += workspace + d(8);
        }
        end -= button;
        self.add(rect(end, top, end + button, bottom), Action::SearchTabs);
        // Even a full strip of tabs leaves a reliable place to grab the window.
        let grip = d(if width >= d(460) { 58 } else { 32 });
        let available = (end - x - slot - grip).max(0);
        let min = d(if s.compact { 100 } else { 116 });
        let pin = d(if s.compact { 36 } else { 40 }) + gap;
        // Keep the suffix that fits up to the active tab, then fill any space
        // to its right. Only the page needs to retain tab references.
        let active = w.active_tab().map(|tab| tab.id);
        let minimum = |tab: &Tab| if tab.pinned { pin } else { min };
        let mut tabs = w.visible_tabs();
        let mut page = VecDeque::new();
        let mut used = 0;
        let mut hidden = 0;
        for tab in tabs.by_ref() {
            let width = minimum(tab);
            while used + width > available {
                let Some(oldest) = page.pop_front() else {
                    break;
                };
                used -= minimum(oldest);
                hidden += 1;
            }
            page.push_back(tab);
            used += width;
            if active.is_none_or(|id| id == tab.id) {
                break;
            }
        }
        for tab in tabs.by_ref() {
            let width = minimum(tab);
            if used + width > available {
                hidden += 1;
                break;
            }
            used += width;
            page.push_back(tab);
        }
        self.hidden = hidden + tabs.count();
        let count = page.len() as i32;
        let pinned = page.iter().filter(|tab| tab.pinned).count() as i32;
        let regular = ((available - pin * pinned) / (count - pinned).max(1)).min(d(if s.compact {
            202
        } else {
            236
        }));
        let mut last = None;
        for tab in page {
            let step = if tab.pinned {
                pin.min(available)
            } else {
                regular
            };
            self.tab(
                rect(x, top, x + step - gap, bottom),
                tab,
                dpi,
                false,
                tab.group != last,
            );
            x += step;
            last = tab.group;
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
        let room = ((bottom - y) / stride.max(1) - 1).max(0) as usize;
        let active = w.active_tab().map(|tab| tab.id);
        let mut tabs = w.visible_tabs();
        let mut page = VecDeque::new();
        let mut hidden = 0;
        if room > 0 {
            for tab in tabs.by_ref() {
                if page.len() == room {
                    page.pop_front();
                    hidden += 1;
                }
                page.push_back(tab);
                if active.is_none_or(|id| id == tab.id) {
                    break;
                }
            }
            let remaining = room - page.len();
            page.extend(tabs.by_ref().take(remaining));
        }
        self.hidden = hidden + tabs.count();
        let mut last = None;
        for tab in page {
            self.tab(
                rect(edge, y, end, y + button),
                tab,
                dpi,
                true,
                tab.group != last,
            );
            last = tab.group;
            y += stride;
        }
        if y + button <= bottom {
            self.add(rect(edge, y, end, y + button), Action::NewTab);
        }
    }

    fn navigation(&mut self, tab: Option<&Tab>, s: &Settings, dpi: u32) {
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
            (Action::Downloads, 540),
            (Action::Bookmarks, 695),
            (Action::Extensions, 800),
        ] {
            if width >= d(show) {
                self.add(rect(end - side, top, end, bottom), action);
                end -= step;
            }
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
        l.navigation(active, s, dpi);
    }
    l.chrome_count = l.hits.len();
    l.content = rect(
        l.toolbar.left.min(width),
        l.toolbar.bottom.min(height),
        width,
        height,
    );
    if let Some(tab) = second.filter(|_| width - l.content.left > d(16)) {
        let mid = (width + l.content.left - split_gap) / 2;
        l.content.right = mid;
        let top = l.content.top;
        l.content.top = (top + d(if s.compact { 24 } else { 28 })).min(height);
        let left = rect(l.content.left, top, mid, l.content.top);
        let right = rect(mid + split_gap, top, width, l.content.top);
        l.headers = Some([left, right]);
        l.add(left, Action::Select(w.active));
        l.add(right, Action::Select(tab.id));
        let pane = rect(mid + split_gap, l.content.top, width, height);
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
        l.hits.extend(home::layout(l.content, dpi).hits());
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
    fn grouped_tab_targets_take_precedence_and_pin_has_no_close() {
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
            Action::Select(3),
            Action::Close(3),
            Action::ToggleGroup(9),
            Action::SiteInfo,
            Action::Bookmark,
        ] {
            hit_center(&l, a);
        }
        assert!(!l
            .hits
            .iter()
            .any(|(_, a)| matches!(a, Action::Close(1) | Action::Select(2))));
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
