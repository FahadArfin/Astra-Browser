use crate::navigation::credentials::redact_archived_tab;
use crate::{ClosedGroupLocation, Group, SavedGroup, Session, Tab, Window};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use url::Url;

const CLOSED_BUDGET: ArchiveSize = ArchiveSize {
    tabs: 1_024,
    bytes: 8 * 1024 * 1024,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SiteGroupSuggestion {
    pub host: String,
    pub tabs: Vec<u64>,
}

impl Tab {
    fn has_restorable_destination(&self) -> bool {
        // A blank-first checkout popup has no destination until it navigates.
        self.url != "about:blank"
    }

    pub fn group_site_label(&self) -> Option<String> {
        let url = Url::parse(&self.url).ok()?;
        if !matches!(url.scheme(), "http" | "https") {
            return None;
        }
        let host = url.domain()?;
        let host = host.trim_end_matches('.');
        let host = host.strip_prefix("www.").unwrap_or(host);
        let name = [
            ("youtube.com", "YouTube"),
            ("youtu.be", "YouTube"),
            ("youtube-nocookie.com", "YouTube"),
            ("x.com", "X"),
            ("twitter.com", "X"),
            ("twitch.tv", "Twitch"),
            ("google.com", "Google"),
            ("reddit.com", "Reddit"),
            ("github.com", "GitHub"),
            ("discord.com", "Discord"),
            ("kick.com", "Kick"),
        ]
        .into_iter()
        .find(|(domain, _)| {
            host == *domain || host.strip_suffix(domain).is_some_and(|p| p.ends_with('.'))
        })
        .map_or(host, |(_, name)| name);
        (!name.is_empty()).then(|| name.to_owned())
    }
}

impl Window {
    /// Collect the tabs shown in this workspace, excluding collapsed groups.
    pub fn visible(&self) -> Vec<&Tab> {
        self.visible_tabs().collect()
    }

    pub fn visible_tabs(&self) -> impl Iterator<Item = &Tab> {
        let hidden: HashSet<_> = self
            .groups
            .iter()
            .filter(|g| g.collapsed)
            .map(|g| g.id)
            .collect();
        self.tabs.iter().filter(move |t| {
            t.workspace == self.workspace && !t.group.is_some_and(|g| hidden.contains(&g))
        })
    }

    /// One position per collapsed label, with no individual tab or close button.
    pub fn strip_entries(&self) -> impl Iterator<Item = &Tab> {
        let collapsed: HashSet<_> = self
            .groups
            .iter()
            .filter(|group| group.collapsed)
            .map(|group| group.id)
            .collect();
        let active = if collapsed.is_empty() {
            None
        } else {
            self.active_tab()
        };
        let mut displayed_groups = HashSet::new();
        self.tabs
            .iter()
            .filter(move |tab| tab.workspace == self.workspace)
            .filter_map(move |tab| {
                let Some(group) = tab.group.filter(|id| collapsed.contains(id)) else {
                    return Some(tab);
                };
                displayed_groups.insert(group).then(|| {
                    active
                        .filter(|active| active.group == Some(group))
                        .unwrap_or(tab)
                })
            })
    }

    pub fn active_tab(&self) -> Option<&Tab> {
        self.tabs
            .iter()
            .find(|tab| tab.id == self.active && tab.workspace == self.workspace)
    }

    /// Iterate through all members, including those in an inactive workspace.
    pub fn group_tabs(&self, gid: u64) -> impl Iterator<Item = &Tab> {
        self.tabs.iter().filter(move |tab| tab.group == Some(gid))
    }

    /// Resolve the other web tab for a split drop in this workspace.
    pub fn split_peer(&self, dragged: u64) -> Option<u64> {
        let eligible = |tab: &Tab| tab.id != 0 && crate::navigation::allowed(&tab.url);
        let active = self.active_tab().filter(|tab| eligible(tab))?;
        let mut visible = self.visible_tabs();
        if dragged != active.id {
            return visible
                .find(|tab| tab.id == dragged && eligible(tab))
                .map(|_| active.id);
        }
        visible
            .filter(|tab| tab.id != dragged && eligible(tab))
            .max_by_key(|tab| (self.split == Some(tab.id), tab.id))
            .map(|tab| tab.id)
    }

    /// An explicit unload can release a background tab while preserving both split panes.
    pub fn can_unload_tab(&self, id: u64) -> bool {
        self.split
            .is_none_or(|split| id != self.active && id != split)
            && self.tabs.iter().any(|tab| tab.id == id && tab.can_unload())
    }

    /// Find the final tab for a signed number of detents in the current workspace.
    pub fn cycle_destination(&self, steps: i32) -> Option<u64> {
        if steps == 0 {
            return None;
        }
        let mut visible = self.visible_tabs();
        let first = visible.next()?;
        // Single-step switches can stop at the adjacent tab without building a list.
        let target = match steps {
            1 => {
                if first.id != self.active {
                    let _ = visible.find(|tab| tab.id == self.active);
                }
                visible.next().unwrap_or(first)
            }
            -1 if first.id == self.active => visible.last().unwrap_or(first),
            -1 => visible
                .take_while(|tab| tab.id != self.active)
                .last()
                .unwrap_or(first),
            _ => {
                let visible: Vec<_> = std::iter::once(first).chain(visible).collect();
                let index = visible.iter().position(|tab| tab.id == self.active)?;
                let index = (index as i64 + i64::from(steps)).rem_euclid(visible.len() as i64);
                visible[index as usize]
            }
        };
        Some(target.id)
    }

    pub fn workspaces(&self) -> BTreeSet<&str> {
        self.tabs
            .iter()
            .map(|tab| tab.workspace.as_str())
            .chain(["", self.workspace.as_str()])
            .collect()
    }

    fn select_tab(&mut self, id: u64) {
        let Some(index) = self.tabs.iter().position(|tab| tab.id == id) else {
            return;
        };
        if self.tabs[index].workspace != self.workspace {
            self.remember_workspace_selection();
        }
        if self.split == Some(id) {
            self.split = Some(self.active);
        }
        if let Some(gid) = self.tabs[index].group {
            if let Some(group) = self.groups.iter_mut().find(|g| g.id == gid) {
                group.collapsed = false;
            }
        }
        self.active = id;
        self.workspace.clone_from(&self.tabs[index].workspace);
        self.validate_split();
    }

    fn remember_workspace_selection(&mut self) {
        for tab in &mut self.tabs {
            if tab.workspace == self.workspace {
                tab.workspace_selected = tab.id == self.active;
            }
        }
    }

    fn validate_split(&mut self) {
        self.split = self.split.filter(|&id| {
            self.active != 0
                && self.active != id
                && self
                    .tabs
                    .iter()
                    .any(|tab| tab.id == id && tab.workspace == self.workspace)
        });
    }

    fn insert_tab(&mut self, index: usize, tab: Tab) -> usize {
        let pinned_count = self.tabs.iter().take_while(|tab| tab.pinned).count();
        let index = if tab.pinned {
            index.min(pinned_count)
        } else {
            index.clamp(pinned_count, self.tabs.len())
        };
        self.tabs.insert(index, tab);
        index
    }

    fn remove_tab(&mut self, index: usize) -> Tab {
        let removed = self.tabs.remove(index);
        shrink_sparse(&mut self.tabs);
        if self.active == removed.id {
            self.select_neighbor(index);
        }
        self.validate_split();
        removed
    }

    fn discard_unrestorable_tabs(&mut self) {
        let tab_count = self.tabs.len();
        self.tabs.retain(Tab::has_restorable_destination);
        if self.tabs.len() == tab_count {
            return;
        }
        let contains = |id| self.tabs.iter().any(|tab| tab.id == id);
        self.streaming_pair = self
            .streaming_pair
            .filter(|pair| pair.iter().copied().all(contains));
        if !contains(self.active) {
            let replacement = self
                .tabs
                .iter()
                .find(|tab| tab.workspace == self.workspace)
                .or_else(|| self.tabs.first());
            if let Some(tab) = replacement {
                self.active = tab.id;
                self.workspace.clone_from(&tab.workspace);
            }
        }
        self.validate_split();
    }

    fn select_neighbor(&mut self, index: usize) {
        let right = self.tabs[index..].iter();
        let left = self.tabs[..index].iter().rev();
        let neighbor = right
            .clone()
            .chain(left.clone())
            .find(|tab| tab.workspace == self.workspace)
            .or_else(|| right.chain(left).next());
        self.active = neighbor.map_or(0, |tab| tab.id);
        if let Some(tab) = neighbor {
            self.select_tab(tab.id);
        }
    }

    fn place_after_group(&mut self, index: usize, group: u64) -> Option<usize> {
        let tab = &self.tabs[index];
        let last = self.tabs.iter().rposition(|member| {
            member.id != tab.id
                && member.group == Some(group)
                && member.pinned == tab.pinned
                && member.workspace == tab.workspace
        })?;
        let tab = self.tabs.remove(index);
        let destination = last + usize::from(last < index);
        self.tabs.insert(destination, tab);
        Some(destination)
    }

    fn compact_group(&mut self, index: usize, group: u64) {
        let workspace = self.tabs[index].workspace.clone();
        let pinned = self.tabs[index].pinned;
        let same_lane = |tab: &Tab| tab.workspace == workspace && tab.pinned == pinned;
        let member = |tab: &Tab| tab.group == Some(group) && same_lane(tab);
        let first = self.tabs[..=index].iter().position(member).unwrap_or(index);
        let last = self.tabs[index..]
            .iter()
            .rposition(member)
            .map_or(index, |offset| index + offset);
        let span = &mut self.tabs[first..=last];
        if span.iter().any(|tab| same_lane(tab) && !member(tab)) {
            span.sort_by_key(|tab| !member(tab));
        }
    }
}

impl Session {
    pub fn alloc(&mut self) -> u64 {
        let mut next = self.next_id;
        let id = next_free(&mut next, |id| self.ids().any(|occupied| occupied == id));
        self.next_id = next;
        id
    }

    pub fn alloc_many(&mut self, count: usize) -> Vec<u64> {
        let mut occupied: HashSet<_> = self.ids().collect();
        (0..count)
            .map(|_| {
                let id = next_free(&mut self.next_id, |id| occupied.contains(&id));
                occupied.insert(id);
                id
            })
            .collect()
    }

    fn ids(&self) -> impl Iterator<Item = u64> + '_ {
        self.windows
            .iter()
            .chain(&self.closed_windows)
            .flat_map(window_ids)
            .chain(self.closed.iter().map(|tab| tab.id))
            .chain(self.saved_groups.iter().map(|group| group.source_group))
    }

    pub fn save_group(&mut self, wid: u64, gid: u64) -> bool {
        let Some(window) = self.window(wid) else {
            return false;
        };
        let Some(group) = window.groups.iter().find(|group| group.id == gid) else {
            return false;
        };
        let mut saved = SavedGroup {
            source_group: gid,
            name: group.name.clone(),
            color: group.color.clone(),
            ..SavedGroup::default()
        };
        for tab in window
            .group_tabs(gid)
            .filter(|tab| tab.has_restorable_destination())
        {
            if tab.id == window.active {
                saved.active = saved.tabs.len();
            }
            let mut tab = tab.clone();
            tab.id = 0;
            tab.group = None;
            tab.workspace = String::new();
            reset_runtime(&mut tab);
            redact_archived_tab(&mut tab);
            saved.tabs.push(tab);
        }
        if !crate::navigation::sanitize_saved_group(&mut saved) {
            return false;
        }
        if let Some(previous) = self
            .saved_groups
            .iter_mut()
            .find(|group| group.source_group == gid)
        {
            *previous = saved;
        } else {
            self.saved_groups.push(saved);
        }
        true
    }

    /// Select an open saved group, or restore a fresh copy into this workspace.
    pub fn reopen_saved_group(&mut self, wid: u64, index: usize) -> Option<u64> {
        self.window(wid)?;
        let saved = self.saved_groups.get(index)?;
        let source = saved.source_group;
        if let Some((destination, tab)) = self.windows.iter().find_map(|window| {
            let tab = window
                .group_tabs(source)
                .find(|tab| tab.id == window.active)
                .or_else(|| window.group_tabs(source).next())?;
            Some((window.id, tab.id))
        }) {
            self.select(tab);
            return Some(destination);
        }
        if saved.tabs.is_empty() {
            return None;
        }
        let ids = self.alloc_many(saved.tabs.len() + 1);
        let gid = ids[0];
        let saved = &mut self.saved_groups[index];
        saved.source_group = gid;
        let active = ids[1..].get(saved.active).copied().unwrap_or(ids[1]);
        let group = Group {
            id: gid,
            name: saved.name.clone(),
            color: saved.color.clone(),
            auto_name: Some(false),
            collapsed: false,
        };
        let mut tabs = saved.tabs.clone();
        let window = self.window_mut(wid).expect("window exists");
        for (tab, &id) in tabs.iter_mut().zip(&ids[1..]) {
            tab.id = id;
            tab.group = Some(gid);
            tab.workspace.clone_from(&window.workspace);
            reset_runtime(tab);
        }
        let pinned_boundary = window.tabs.partition_point(|tab| tab.pinned);
        let mut pinned = Vec::new();
        for tab in tabs {
            if tab.pinned {
                pinned.push(tab);
            } else {
                window.tabs.push(tab);
            }
        }
        window.tabs.splice(pinned_boundary..pinned_boundary, pinned);
        window.groups.push(group);
        window.select_tab(active);
        Some(wid)
    }

    pub fn new_window(&mut self, url: String) -> u64 {
        let id = self.alloc();
        self.windows.push(Window {
            id,
            ..Window::default()
        });
        self.new_tab(id, url, true);
        id
    }

    pub fn new_tab(&mut self, wid: u64, url: String, activate: bool) -> u64 {
        let Some(window) = self.window(wid) else {
            return 0;
        };
        let workspace = window.workspace.clone();
        let id = self.alloc();
        let window = self.window_mut(wid).expect("window exists");
        window.tabs.push(Tab {
            id,
            url,
            workspace,
            ..Tab::default()
        });
        if activate || window.active == 0 {
            window.select_tab(id);
        }
        id
    }

    pub fn window(&self, wid: u64) -> Option<&Window> {
        self.windows.iter().find(|window| window.id == wid)
    }

    pub fn window_mut(&mut self, wid: u64) -> Option<&mut Window> {
        self.windows.iter_mut().find(|window| window.id == wid)
    }

    /// Resolve a strip selection against the current workspace and group visibility.
    pub fn visible_selection(&self, wid: u64, ids: &[u64]) -> Vec<u64> {
        let Some(window) = self.window(wid) else {
            return Vec::new();
        };
        let ids: HashSet<_> = ids.iter().copied().collect();
        window
            .visible_tabs()
            .filter(|tab| ids.contains(&tab.id))
            .map(|tab| tab.id)
            .collect()
    }

    pub fn tab(&self, id: u64) -> Option<&Tab> {
        self.windows
            .iter()
            .flat_map(|window| &window.tabs)
            .find(|tab| tab.id == id)
    }

    pub fn tab_mut(&mut self, id: u64) -> Option<&mut Tab> {
        self.windows
            .iter_mut()
            .flat_map(|window| &mut window.tabs)
            .find(|tab| tab.id == id)
    }

    pub fn window_for_tab(&self, id: u64) -> Option<u64> {
        self.tab_location(id)
            .map(|(window, _)| self.windows[window].id)
    }

    pub fn select(&mut self, id: u64) {
        if let Some((window, _)) = self.tab_location(id) {
            self.windows[window].select_tab(id);
        }
    }

    pub fn cycle(&mut self, wid: u64, forward: bool) -> Option<u64> {
        let window = self.window_mut(wid)?;
        let id = window.cycle_destination(if forward { 1 } else { -1 })?;
        window.select_tab(id);
        Some(id)
    }

    pub fn close_tab(&mut self, id: u64) {
        let Some((window_index, tab_index)) = self.tab_location(id) else {
            return;
        };
        if !self.windows[window_index].tabs[tab_index].has_restorable_destination() {
            if self.windows[window_index].tabs.len() == 1 {
                self.windows.remove(window_index);
                shrink_sparse(&mut self.windows);
            } else {
                self.windows[window_index].remove_tab(tab_index);
            }
            return;
        }
        let closed_order = self.next_closed_order();
        if self.windows[window_index].tabs.len() == 1 {
            let mut window = self.windows.remove(window_index);
            shrink_sparse(&mut self.windows);
            // The final tab can be restored from either recently closed command.
            redact_archived_tab(&mut window.tabs[0]);
            window.closed_order = Some(closed_order);
            window.tabs[0].closed_order = Some(closed_order);
            let combined = ArchiveSize::tab(&window.tabs[0]).plus(ArchiveSize::window(&window));
            if CLOSED_BUDGET.fits(combined) {
                compact_closed_window(&mut window);
                self.closed.push(window.tabs[0].clone());
                self.closed_windows.push(window);
            }
            self.trim_closed_history(true);
        } else {
            let mut tab = self.windows[window_index].remove_tab(tab_index);
            redact_archived_tab(&mut tab);
            tab.closed_order = Some(closed_order);
            if CLOSED_BUDGET.fits(ArchiveSize::tab(&tab)) {
                compact_closed_tab(&mut tab);
            }
            self.closed.push(tab);
            self.trim_closed_history(false);
        }
    }

    pub fn close_window(&mut self, wid: u64) {
        if let Some(index) = self.windows.iter().position(|window| window.id == wid) {
            let window = self.windows.remove(index);
            shrink_sparse(&mut self.windows);
            self.push_closed_window(window);
            self.trim_closed_history(true);
        }
    }

    /// Archive the recovered session in window order and return the number of omitted entries.
    pub fn archive_open_windows(&mut self) -> usize {
        let before = self.closed.len() + self.closed_windows.len() + self.windows.len();
        for window in std::mem::take(&mut self.windows) {
            self.push_closed_window(window);
        }
        self.trim_closed_history(true);
        before - self.closed.len() - self.closed_windows.len()
    }

    fn next_closed_order(&self) -> u64 {
        self.closed
            .last()
            .and_then(|tab| tab.closed_order)
            .max(
                self.closed_windows
                    .last()
                    .and_then(|window| window.closed_order),
            )
            .unwrap_or_default()
            .saturating_add(1)
    }

    fn push_closed_window(&mut self, mut window: Window) {
        window.discard_unrestorable_tabs();
        if window.tabs.is_empty() {
            return;
        }
        window.closed_order = Some(self.next_closed_order());
        window.tabs.iter_mut().for_each(redact_archived_tab);
        if CLOSED_BUDGET.fits(ArchiveSize::window(&window)) {
            compact_closed_window(&mut window);
        }
        self.closed_windows.push(window);
    }

    pub fn close_group(&mut self, wid: u64, gid: u64) {
        let Some(source) = self.window(wid) else {
            return;
        };
        if !source.groups.iter().any(|group| group.id == gid)
            || !source.tabs.iter().any(|tab| tab.group == Some(gid))
        {
            return;
        }
        if source.tabs.iter().all(|tab| tab.group == Some(gid)) {
            self.close_window(wid);
            return;
        }
        let pin_boundary = source.tabs.partition_point(|tab| tab.pinned);
        let pinned_position = source.tabs[..pin_boundary]
            .iter()
            .position(|tab| tab.group == Some(gid))
            .unwrap_or(pin_boundary);
        let unpinned_position = source.tabs[pin_boundary..]
            .iter()
            .position(|tab| tab.group == Some(gid))
            .unwrap_or(source.tabs.len() - pin_boundary);
        // Reserve a window ID for the case where the source is later unavailable.
        let id = self.alloc();
        if let Some(mut group) = self.take_group(wid, gid, None) {
            group.id = id;
            group.closed_group = Some(ClosedGroupLocation {
                window: wid,
                pinned_position,
                unpinned_position,
            });
            self.push_closed_window(group);
            self.trim_closed_history(true);
        }
    }

    /// Keep the most recent recoverable entries within the shared archive budget.
    pub fn trim_closed(&mut self) {
        self.trim_closed_history(true);
        // Recovery and normalization can also move previously live records into history.
        self.closed.iter_mut().for_each(compact_closed_tab);
        self.closed_windows
            .iter_mut()
            .for_each(compact_closed_window);
    }

    fn trim_closed_history(&mut self, mut window_first: bool) {
        let mut remaining = CLOSED_BUDGET;
        // A single stack needs neither a mirror index nor a retention bitmap.
        // Walk newest first and keep looking past oversized entries.
        if self.closed_windows.is_empty() {
            let mut write = self.closed.len();
            for read in (0..self.closed.len()).rev() {
                if remaining.reserve(ArchiveSize::tab(&self.closed[read])) {
                    write -= 1;
                    if read != write {
                        self.closed.swap(read, write);
                    }
                }
            }
            self.closed.drain(..write);
            shrink_sparse(&mut self.closed);
            return;
        }
        let fits = self
            .closed
            .iter()
            .map(ArchiveSize::tab)
            .chain(self.closed_windows.iter().map(ArchiveSize::window))
            .all(|size| remaining.reserve(size));
        if fits {
            return;
        }

        let mut tab_mirrors = vec![None; self.closed.len()];
        let mut window_mirrors = vec![None; self.closed_windows.len()];
        let tab_indexes: HashMap<_, _> = self
            .closed
            .iter()
            .enumerate()
            .map(|(index, tab)| (tab.id, index))
            .collect();
        for (window_index, window) in self.closed_windows.iter().enumerate() {
            if let Some(tab_index) = sole_tab_id(window)
                .and_then(|id| tab_indexes.get(&id).copied())
                .filter(|&index| {
                    self.closed[index] == window.tabs[0] && tab_mirrors[index].is_none()
                })
            {
                window_mirrors[window_index] = Some(tab_index);
                tab_mirrors[tab_index] = Some(window_index);
            }
        }

        let mut tabs = (0..self.closed.len()).rev().peekable();
        let mut windows = (0..self.closed_windows.len()).rev().peekable();
        let mut keep_tabs = vec![None; self.closed.len()];
        let mut keep_windows = vec![None; self.closed_windows.len()];
        remaining = CLOSED_BUDGET;
        // Merge by recorded recency. Alternate when legacy entries have no shared order.
        loop {
            let tab_order = tabs
                .peek()
                .and_then(|&index| self.closed[index].closed_order);
            let window_order = windows
                .peek()
                .and_then(|&index| self.closed_windows[index].closed_order);
            let prefer_window =
                window_order > tab_order || (window_order == tab_order && window_first);
            let entry = if prefer_window {
                windows
                    .next()
                    .map(ClosedEntry::Window)
                    .or_else(|| tabs.next().map(ClosedEntry::Tab))
            } else {
                tabs.next()
                    .map(ClosedEntry::Tab)
                    .or_else(|| windows.next().map(ClosedEntry::Window))
            };
            let Some(entry) = entry else { break };
            window_first = !window_first;
            let (tab, window) = match entry {
                ClosedEntry::Tab(index) if keep_tabs[index].is_none() => {
                    (Some(index), tab_mirrors[index])
                }
                ClosedEntry::Window(index) if keep_windows[index].is_none() => {
                    (window_mirrors[index], Some(index))
                }
                _ => continue,
            };
            let size = tab
                .map_or_else(ArchiveSize::default, |index| {
                    ArchiveSize::tab(&self.closed[index])
                })
                .plus(window.map_or_else(ArchiveSize::default, |index| {
                    ArchiveSize::window(&self.closed_windows[index])
                }));
            let keep = remaining.reserve(size);
            if let Some(index) = tab {
                keep_tabs[index] = Some(keep);
            }
            if let Some(index) = window {
                keep_windows[index] = Some(keep);
            }
        }
        retain_archive(&mut self.closed, keep_tabs);
        retain_archive(&mut self.closed_windows, keep_windows);
    }

    pub fn reopen(&mut self, wid: u64) -> Option<u64> {
        self.reopen_tab_at(wid, self.closed.len().checked_sub(1)?)
    }

    pub fn reopen_tab_at(&mut self, wid: u64, index: usize) -> Option<u64> {
        self.window(wid)?;
        self.closed.get(index)?;
        let mut tab = self.closed.remove(index);
        self.closed_windows
            .retain(|window| sole_tab_id(window) != Some(tab.id));
        shrink_sparse(&mut self.closed);
        shrink_sparse(&mut self.closed_windows);
        let window = self.window_mut(wid).expect("window exists");
        tab.group = tab
            .group
            .filter(|id| window.groups.iter().any(|group| group.id == *id));
        let id = tab.id;
        let group = tab.group;
        reset_runtime(&mut tab);
        let index = window.insert_tab(window.tabs.len(), tab);
        if let Some(group) = group {
            let index = window.place_after_group(index, group).unwrap_or(index);
            window.compact_group(index, group);
        }
        window.select_tab(id);
        Some(id)
    }

    pub fn reopen_recent(&mut self, wid: u64) -> Option<u64> {
        let tab_order = self.closed.last().and_then(|tab| tab.closed_order);
        if let Some(window) = self.closed_windows.last() {
            if self.closed.is_empty() || window.closed_order > tab_order {
                let (_, active) = self.restore_closed_window(wid, self.closed_windows.len() - 1);
                return Some(active);
            }
        }
        self.reopen(wid)
    }

    /// Restore a selected archived window or group and return its destination window.
    pub fn reopen_window_at(&mut self, wid: u64, index: usize) -> Option<u64> {
        self.closed_windows.get(index)?;
        Some(self.restore_closed_window(wid, index).0)
    }

    fn restore_closed_window(&mut self, wid: u64, index: usize) -> (u64, u64) {
        let location = self.closed_windows[index].closed_group;
        let mut window = self.take_closed_window(index);
        let active = window.active;
        if let Some(location) = location {
            let target = if self.window(location.window).is_some() {
                location.window
            } else {
                wid
            };
            if let Some(target) = self.window_mut(target) {
                let collapsed = window.groups.first().is_some_and(|group| group.collapsed);
                let pinned = target.tabs.partition_point(|tab| tab.pinned);
                let incoming = window.tabs.partition_point(|tab| tab.pinned);
                let regular = pinned + location.unpinned_position.min(target.tabs.len() - pinned);
                target
                    .tabs
                    .splice(regular..regular, window.tabs.drain(incoming..));
                let pinned_position = location.pinned_position.min(pinned);
                target
                    .tabs
                    .splice(pinned_position..pinned_position, window.tabs);
                target.groups.append(&mut window.groups);
                if !collapsed {
                    target.select_tab(active);
                }
                return (target.id, active);
            }
        }
        let id = window.id;
        self.windows.push(window);
        (id, active)
    }

    pub fn reopen_window(&mut self) -> Option<u64> {
        let index = self
            .closed_windows
            .iter()
            .rposition(|window| window.closed_group.is_none())?;
        let window = self.take_closed_window(index);
        let id = window.id;
        self.windows.push(window);
        Some(id)
    }

    fn take_closed_window(&mut self, index: usize) -> Window {
        let mut window = self.closed_windows.remove(index);
        if let Some(id) = sole_tab_id(&window) {
            self.closed.retain(|tab| tab.id != id);
            shrink_sparse(&mut self.closed);
        }
        shrink_sparse(&mut self.closed_windows);
        for tab in &mut window.tabs {
            reset_runtime(tab);
        }
        window.closed_order = None;
        window.closed_group = None;
        window
    }

    pub fn close_right(&mut self, id: u64) {
        self.close_neighbors(id, true);
    }

    pub fn close_others(&mut self, id: u64) {
        self.close_neighbors(id, false);
    }

    /// Close explicit selections, including selected pins, in strip order.
    pub fn close_tabs(&mut self, wid: u64, ids: &[u64]) -> usize {
        let selected: HashSet<_> = self.visible_selection(wid, ids).into_iter().collect();
        if selected.is_empty() {
            return 0;
        }
        let index = self
            .windows
            .iter()
            .position(|window| window.id == wid)
            .expect("selected window exists");
        if selected.len() == self.windows[index].tabs.len() {
            self.close_window(wid);
        } else {
            let window = &mut self.windows[index];
            window.streaming_pair = window
                .streaming_pair
                .filter(|pair| pair.iter().all(|id| !selected.contains(id)));
            self.close_matching(index, |_, tab| selected.contains(&tab.id));
        }
        selected.len()
    }

    fn close_neighbors(&mut self, id: u64, right_only: bool) {
        let Some((window_index, tab_index)) = self.tab_location(id) else {
            return;
        };
        let workspace = self.windows[window_index].tabs[tab_index].workspace.clone();
        let start = if right_only { tab_index + 1 } else { 0 };
        self.close_matching(window_index, |index, tab| {
            index >= start && tab.id != id && !tab.pinned && tab.workspace == workspace
        });
    }

    fn close_matching(&mut self, window_index: usize, matches: impl Fn(usize, &Tab) -> bool) {
        let closed_order = self.next_closed_order();
        let window = &mut self.windows[window_index];
        let archived = self.closed.len();
        let no_windows = self.closed_windows.is_empty();
        let mut remaining = CLOSED_BUDGET;
        let mut kept = 0;
        let mut index = 0;
        let mut selection = None;
        window.tabs.retain_mut(|tab| {
            let close = matches(index, tab);
            index += 1;
            if !close {
                kept += 1;
                return true;
            }
            if window.active == tab.id {
                selection = Some(kept);
            }
            if tab.has_restorable_destination() {
                // The first closed neighbor is the next to reopen. Bound the
                // new suffix eagerly when no window entries interleave with it.
                redact_archived_tab(tab);
                tab.closed_order = Some(closed_order);
                let size = ArchiveSize::tab(tab);
                if !no_windows || remaining.reserve(size) {
                    if CLOSED_BUDGET.fits(size) {
                        compact_closed_tab(tab);
                    }
                    self.closed.push(std::mem::take(tab));
                }
            }
            false
        });
        if let Some(index) = selection {
            window.select_neighbor(index);
        }
        if kept < index {
            window.validate_split();
            shrink_sparse(&mut window.tabs);
            self.closed[archived..].reverse();
            self.trim_closed_history(false);
        }
    }

    pub fn duplicate(&mut self, id: u64) -> Option<u64> {
        let (window_index, index) = self.tab_location(id)?;
        let mut tab = self.windows[window_index].tabs[index].clone();
        let id = self.alloc();
        tab.id = id;
        reset_runtime(&mut tab);
        let window = &mut self.windows[window_index];
        window.insert_tab(index + 1, tab);
        window.select_tab(id);
        Some(id)
    }

    pub fn toggle_pin(&mut self, id: u64) -> Option<bool> {
        let (window, index) = self.tab_location(id)?;
        let window = &mut self.windows[window];
        let mut tab = window.tabs.remove(index);
        tab.pinned = !tab.pinned;
        let pinned = tab.pinned;
        let group = tab.group;
        let boundary = window.tabs.iter().take_while(|tab| tab.pinned).count();
        let index = window.insert_tab(boundary, tab);
        if let Some(group) = group {
            let index = window.place_after_group(index, group).unwrap_or(index);
            window.compact_group(index, group);
        }
        Some(pinned)
    }

    /// The strip has already resolved a post-removal slot. set_group would
    /// append to the group and lose the exact position the user picked.
    pub fn place_dragged_tab(&mut self, id: u64, to: u64, index: usize, group: Option<u64>) {
        let previous = self.tab(id).and_then(|t| t.group);
        self.move_tab(id, to, index);
        let Some(w) = self.window_mut(to) else { return };
        let group = group.filter(|gid| w.groups.iter().any(|g| g.id == *gid));
        let Some(tab) = w.tabs.iter_mut().find(|t| t.id == id) else {
            return;
        };
        tab.group = group;
        self.select(id);
        if previous != group {
            for gid in [previous, group].into_iter().flatten() {
                self.suggest_group_name(to, gid);
            }
        }
    }

    pub fn move_tab(&mut self, id: u64, dest_wid: u64, index: usize) {
        let Some((source, tab_index)) = self.tab_location(id) else {
            return;
        };
        let Some(dest) = self.windows.iter().position(|window| window.id == dest_wid) else {
            return;
        };
        if source == dest {
            let window = &mut self.windows[source];
            let tab = window.tabs.remove(tab_index);
            window.insert_tab(index, tab);
            return;
        }
        let mut tab = self.windows[source].remove_tab(tab_index);
        let dest = &mut self.windows[dest];
        tab.group = None;
        tab.workspace.clone_from(&dest.workspace);
        tab.workspace_selected = false;
        dest.insert_tab(index, tab);
        dest.select_tab(id);
        if self.windows[source].tabs.is_empty() {
            self.windows.remove(source);
        }
    }

    pub fn detach(&mut self, id: u64) -> Option<u64> {
        let (source, index) = self.tab_location(id)?;
        if self.windows[source].tabs.len() == 1 {
            return None;
        }
        let mut tab = self.windows[source].remove_tab(index);
        let mut groups = Vec::new();
        if let Some(mut group) = self.windows[source]
            .groups
            .iter()
            .find(|group| Some(group.id) == tab.group)
            .cloned()
        {
            group.id = self.alloc();
            tab.group = Some(group.id);
            groups.push(group);
        } else {
            tab.group = None;
        }
        let wid = self.alloc();
        self.windows.push(Window {
            id: wid,
            workspace: tab.workspace.clone(),
            tabs: vec![tab],
            active: id,
            groups,
            ..Window::default()
        });
        Some(wid)
    }

    /// Move selected live tabs into one window, keeping their pin lanes and group metadata.
    pub fn detach_tabs(&mut self, wid: u64, ids: &[u64]) -> Option<u64> {
        let selected: HashSet<_> = self.visible_selection(wid, ids).into_iter().collect();
        let source = self.window(wid)?;
        if selected.is_empty() || selected.len() == source.tabs.len() {
            return None;
        }
        let used_groups: HashSet<_> = source
            .tabs
            .iter()
            .filter(|tab| selected.contains(&tab.id))
            .filter_map(|tab| tab.group)
            .collect();
        let mut groups: Vec<_> = source
            .groups
            .iter()
            .filter(|group| used_groups.contains(&group.id))
            .cloned()
            .collect();
        let mut ids = self.alloc_many(groups.len() + 1).into_iter();
        let dest = ids.next().expect("allocated window ID");
        let group_map: HashMap<_, _> = groups
            .iter_mut()
            .zip(ids)
            .map(|(group, id)| (std::mem::replace(&mut group.id, id), id))
            .collect();

        let source = self.window_mut(wid).expect("source window exists");
        let active = source.active;
        let split = source
            .split
            .filter(|id| selected.contains(&active) && selected.contains(id));
        let streaming_pair = source
            .streaming_pair
            .filter(|pair| pair.iter().all(|id| selected.contains(id)));
        source.streaming_pair = source
            .streaming_pair
            .filter(|pair| pair.iter().all(|id| !selected.contains(id)));
        let workspace = source.workspace.clone();
        let mut replacement = None;
        let mut kept = 0;
        let mut tabs = Vec::with_capacity(selected.len());
        source.tabs.retain_mut(|tab| {
            if !selected.contains(&tab.id) {
                kept += 1;
                return true;
            }
            if tab.id == active {
                replacement = Some(kept);
            }
            tab.group = tab.group.and_then(|id| group_map.get(&id).copied());
            tabs.push(std::mem::take(tab));
            false
        });
        if let Some(index) = replacement {
            source.select_neighbor(index);
        }
        source.validate_split();
        shrink_sparse(&mut source.tabs);

        self.windows.push(Window {
            id: dest,
            active: replacement.map_or(tabs[0].id, |_| active),
            workspace,
            tabs,
            groups,
            split,
            streaming_pair,
            ..Window::default()
        });
        Some(dest)
    }

    pub fn create_group(&mut self, id: u64, name: String, color: String) -> Option<u64> {
        let (window, _) = self.tab_location(id)?;
        let gid = self.alloc();
        let window = &mut self.windows[window];
        window.groups.push(Group {
            id: gid,
            auto_name: Some(name.trim().is_empty()),
            name,
            color,
            collapsed: false,
        });
        self.set_group(id, Some(gid));
        Some(gid)
    }

    pub fn create_group_for_tabs(
        &mut self,
        wid: u64,
        ids: &[u64],
        name: String,
        color: String,
    ) -> Option<u64> {
        let selected = self.visible_selection(wid, ids);
        let (&first, rest) = selected.split_first()?;
        let group = self.create_group(first, name, color)?;
        for &id in rest {
            self.set_group(id, Some(group));
        }
        Some(group)
    }

    pub fn set_group_for_tabs(&mut self, wid: u64, ids: &[u64], group: Option<u64>) -> usize {
        let Some(window) = self.window(wid) else {
            return 0;
        };
        if group.is_some_and(|gid| !window.groups.iter().any(|group| group.id == gid)) {
            return 0;
        }
        let selected: HashSet<_> = ids.iter().copied().collect();
        let mut changed: Vec<_> = window
            .visible_tabs()
            .filter(|tab| selected.contains(&tab.id) && tab.group != group)
            .map(|tab| tab.id)
            .collect();
        // Removing members appends them after their old group, so apply last first.
        if group.is_none() {
            changed.reverse();
        }
        let expand = changed.contains(&window.active)
            || window.split.is_some_and(|id| changed.contains(&id));
        if expand {
            if let Some(group) = group.and_then(|gid| self.group_mut(wid, gid)) {
                group.collapsed = false;
            }
        }
        for &id in &changed {
            self.set_group(id, group);
        }
        changed.len()
    }

    pub fn set_group(&mut self, id: u64, group: Option<u64>) {
        let Some((window, index)) = self.tab_location(id) else {
            return;
        };
        let window = &mut self.windows[window];
        let previous = window.tabs[index].group;
        if previous != group
            && (group.is_none() || window.groups.iter().any(|item| Some(item.id) == group))
        {
            window.tabs[index].group = group;
            let index = group
                .and_then(|gid| window.place_after_group(index, gid))
                .or_else(|| previous.and_then(|gid| window.place_after_group(index, gid)))
                .unwrap_or(index);
            if let Some(group) = group {
                window.compact_group(index, group);
            }
        }
    }

    pub fn rename_group(&mut self, wid: u64, gid: u64, name: String) -> bool {
        let Some(group) = self.group_mut(wid, gid) else {
            return false;
        };
        let name: String = name
            .chars()
            .filter(|ch| {
                !ch.is_control()
                    && !matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            })
            .take(512)
            .collect();
        group.auto_name = Some(name.trim().is_empty());
        name.trim().clone_into(&mut group.name);
        true
    }

    pub fn recolor_group(&mut self, wid: u64, gid: u64, color: String) -> bool {
        let Some(rgb) = color.strip_prefix('#') else {
            return false;
        };
        if rgb.len() != 6 || !rgb.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return false;
        }
        let Some(group) = self.group_mut(wid, gid) else {
            return false;
        };
        group.color = color;
        true
    }

    fn group_mut(&mut self, wid: u64, gid: u64) -> Option<&mut Group> {
        self.window_mut(wid)?
            .groups
            .iter_mut()
            .find(|group| group.id == gid)
    }

    /// Add and select a start page in a group visible in the current workspace.
    pub fn new_tab_in_group(&mut self, wid: u64, gid: u64) -> Option<u64> {
        let window = self.window(wid)?;
        let group_index = window.groups.iter().position(|group| group.id == gid)?;
        let index = window
            .tabs
            .iter()
            .rposition(|tab| tab.group == Some(gid) && tab.workspace == window.workspace)?;
        let workspace = window.workspace.clone();
        let id = self.alloc();
        let window = self.window_mut(wid).expect("window exists");
        let index = window.insert_tab(
            index + 1,
            Tab {
                id,
                workspace,
                group: Some(gid),
                ..Tab::default()
            },
        );
        window.compact_group(index, gid);
        window.groups[group_index].collapsed = false;
        window.select_tab(id);
        Some(id)
    }

    /// Remove the group metadata and keep the tabs in their existing order.
    pub fn ungroup(&mut self, wid: u64, gid: u64) -> bool {
        let Some(window) = self.window_mut(wid) else {
            return false;
        };
        let Some(group_index) = window.groups.iter().position(|group| group.id == gid) else {
            return false;
        };
        window.groups.remove(group_index);
        for tab in &mut window.tabs {
            if tab.group == Some(gid) {
                tab.group = None;
            }
        }
        true
    }

    /// Move every member and the original group into a new window.
    fn take_group(&mut self, wid: u64, gid: u64, restore: Option<u64>) -> Option<Window> {
        let source_index = self.windows.iter().position(|window| window.id == wid)?;
        let source = &self.windows[source_index];
        let group_index = source.groups.iter().position(|group| group.id == gid)?;
        let selected = source.group_tabs(gid).min_by_key(|tab| {
            (
                tab.id != source.active,
                tab.workspace != source.workspace,
                !tab.workspace_selected,
            )
        })?;
        let active = selected.id;
        let workspace = selected.workspace.clone();

        let source = &mut self.windows[source_index];
        let group = source.groups.remove(group_index);
        let mut tabs = Vec::new();
        let mut kept = 0;
        let mut selection = None;
        source.tabs.retain_mut(|tab| {
            if tab.group != Some(gid) {
                kept += 1;
                return true;
            }
            if tab.id == source.active {
                selection = Some(kept);
            }
            tabs.push(std::mem::take(tab));
            false
        });

        let moved = |id| tabs.iter().any(|tab| tab.id == id);
        let split = source.split.filter(|&id| selection.is_some() && moved(id));
        let streaming_pair = source
            .streaming_pair
            .filter(|pair| pair.iter().copied().all(moved));
        source.streaming_pair = source
            .streaming_pair
            .filter(|pair| !pair.iter().copied().any(moved));

        if source.tabs.is_empty() {
            self.windows.remove(source_index);
        } else {
            if let Some(index) = selection {
                // A group passing through this window temporarily owned focus.
                // Avoid opening a collapsed neighbor when the group leaves.
                if let Some(active) = restore.filter(|id| {
                    source
                        .tabs
                        .iter()
                        .any(|t| t.id == *id && t.workspace == source.workspace)
                }) {
                    source.active = active;
                } else {
                    source.select_neighbor(index);
                }
            }
            source.validate_split();
            shrink_sparse(&mut source.tabs);
        }

        let mut window = Window {
            tabs,
            active,
            groups: vec![group],
            workspace,
            split,
            streaming_pair,
            ..Window::default()
        };
        window.validate_split();
        Some(window)
    }

    pub fn move_group_to_new_window(&mut self, wid: u64, gid: u64) -> Option<u64> {
        self.detach_dragged_group(wid, gid, None)
    }

    pub fn detach_dragged_group(
        &mut self,
        wid: u64,
        gid: u64,
        restore: Option<u64>,
    ) -> Option<u64> {
        let group = self.take_group(wid, gid, restore)?;
        // Keep all moved IDs visible to the allocator, even after ID wraparound.
        let index = self.windows.len();
        self.windows.push(group);
        let id = self.alloc();
        self.windows[index].id = id;
        Some(id)
    }

    /// Transfer the live tabs without closing, duplicating or archiving them.
    pub fn transfer_group(&mut self, wid: u64, gid: u64, dest: u64, index: usize) -> bool {
        self.transfer_dragged_group(wid, gid, dest, index, None)
    }

    pub fn transfer_dragged_group(
        &mut self,
        wid: u64,
        gid: u64,
        dest: u64,
        index: usize,
        restore: Option<u64>,
    ) -> bool {
        let Some(target) = self.window(dest) else {
            return false;
        };
        if wid == dest || index > target.tabs.len() || target.groups.iter().any(|g| g.id == gid) {
            return false;
        }
        let Some(mut moved) = self.take_group(wid, gid, restore) else {
            return false;
        };
        // Removing the final source tab can change the destination's window index.
        let target = self
            .window_mut(dest)
            .expect("validated distinct destination");
        let collapsed = moved.groups[0].collapsed;
        target.groups.append(&mut moved.groups);
        for tab in &mut moved.tabs {
            tab.workspace.clone_from(&target.workspace);
            tab.workspace_selected = false;
        }
        let pinned = target.tabs.partition_point(|t| t.pinned);
        let incoming = moved.tabs.partition_point(|t| t.pinned);
        // Insert regular tabs first so the pin boundary is still in original coordinates.
        target.tabs.splice(
            index.max(pinned)..index.max(pinned),
            moved.tabs.drain(incoming..),
        );
        target
            .tabs
            .splice(index.min(pinned)..index.min(pinned), moved.tabs);
        if !collapsed {
            target.active = moved.active;
            target.split = moved.split;
            target.streaming_pair = moved.streaming_pair;
            target.validate_split();
        }
        true
    }

    /// Reorder whole groups in the current workspace, keeping both pin lanes intact.
    /// Use an identity rather than a stale strip index if a tab closes during the drag.
    pub fn reorder_group(
        &mut self,
        wid: u64,
        gid: u64,
        anchor: crate::Action,
        after: bool,
    ) -> bool {
        use crate::Action;
        let Some(w) = self.window_mut(wid) else {
            return false;
        };
        let key = |t: &Tab| t.group.map_or(Action::Select(t.id), Action::ToggleGroup);
        let source = Action::ToggleGroup(gid);
        if source == anchor || !w.groups.iter().any(|g| g.id == gid) {
            return false;
        }
        let mut changed = false;
        for pinned in [false, true] {
            let slots: Vec<_> = w
                .tabs
                .iter()
                .enumerate()
                .filter(|(_, t)| t.workspace == w.workspace && t.pinned == pinned)
                .map(|(i, _)| i)
                .collect();
            let sequence: Vec<_> = slots.iter().map(|&i| key(&w.tabs[i])).collect();
            if !sequence.contains(&source) || !sequence.contains(&anchor) {
                continue;
            }
            // Sort only indices first. Swap each tab into place without copying its session data.
            let mut order: Vec<_> = (0..slots.len())
                .filter(|&i| sequence[i] != source)
                .collect();
            let at = if after {
                order.iter().rposition(|&i| sequence[i] == anchor).unwrap() + 1
            } else {
                order.iter().position(|&i| sequence[i] == anchor).unwrap()
            };
            order.splice(at..at, (0..slots.len()).filter(|&i| sequence[i] == source));
            for start in 0..order.len() {
                let mut pos = start;
                while order[pos] != start {
                    let next = order[pos];
                    w.tabs.swap(slots[pos], slots[next]);
                    order[pos] = pos;
                    pos = next;
                    changed = true;
                }
                order[pos] = pos;
            }
        }
        changed
    }

    pub fn suggest_group_name(&mut self, wid: u64, gid: u64) {
        let Some(window) = self.window_mut(wid) else {
            return;
        };
        let Some(index) = window.groups.iter().position(|g| g.id == gid) else {
            return;
        };
        let group = &window.groups[index];
        let legacy_default = group.name.trim().is_empty()
            || group
                .name
                .strip_prefix("Group ")
                .is_some_and(|n| n.parse::<usize>().is_ok());
        if !group.auto_name.unwrap_or(legacy_default) {
            return;
        }
        let mut counts = BTreeMap::new();
        let mut total = 0;
        for tab in window.group_tabs(gid) {
            let Some(name) = tab.group_site_label() else {
                continue;
            };
            *counts.entry(name).or_insert(0usize) += 1;
            total += 1;
        }
        let group = &mut window.groups[index];
        group.auto_name = Some(true);
        group.name = counts
            .into_iter()
            .find(|(_, count)| *count > total / 2)
            .map_or_else(|| format!("Group {}", index + 1), |(name, _)| name);
    }

    pub fn toggle_group(&mut self, wid: u64, gid: u64) {
        let Some(group) = self.group_mut(wid, gid) else {
            return;
        };
        group.collapsed = !group.collapsed;
        if !group.collapsed {
            return;
        }
        self.suggest_group_name(wid, gid);
        let Some(window) = self.window_mut(wid) else {
            return;
        };
        let member = |id| window.group_tabs(gid).any(|t| t.id == id);
        let switch = member(window.active);
        if switch || window.split.is_some_and(member) {
            window.split = None;
            window.streaming_pair = None;
        }
        if switch {
            let index = window
                .tabs
                .iter()
                .position(|t| t.id == window.active)
                .unwrap();
            let hidden: HashSet<_> = window
                .groups
                .iter()
                .filter(|g| g.collapsed)
                .map(|g| g.id)
                .collect();
            let next = window.tabs[index + 1..]
                .iter()
                .chain(window.tabs[..index].iter().rev())
                .find(|t| {
                    t.workspace == window.workspace
                        && !t.group.is_some_and(|id| hidden.contains(&id))
                })
                .map(|t| t.id);
            if let Some(id) = next {
                window.select_tab(id)
            } else {
                self.new_tab(wid, String::new(), true);
            }
        }
    }

    pub fn set_workspace(&mut self, wid: u64, workspace: String) {
        let Some(window) = self.window_mut(wid) else {
            return;
        };
        if window.workspace == workspace {
            return;
        }
        window.remember_workspace_selection();
        let mut tabs = window.tabs.iter().filter(|tab| tab.workspace == workspace);
        let first = tabs.next();
        window.active = first
            .filter(|tab| tab.workspace_selected)
            .or_else(|| tabs.find(|tab| tab.workspace_selected))
            .or(first)
            .map_or(0, |tab| tab.id);
        window.workspace = workspace;
        window.select_tab(window.active);
        window.validate_split();
    }

    pub fn move_to_workspace(&mut self, id: u64, workspace: String) {
        let Some((window, index)) = self.tab_location(id) else {
            return;
        };
        let window = &mut self.windows[window];
        if window.tabs[index].workspace == workspace {
            return;
        }
        window.tabs[index].workspace = workspace;
        window.tabs[index].workspace_selected = false;
        if let Some(group) = window.tabs[index].group {
            let index = window.place_after_group(index, group).unwrap_or(index);
            window.compact_group(index, group);
        }
        if window.active == id {
            window.select_tab(id);
        } else {
            window.validate_split();
        }
    }

    pub fn move_tabs_to_workspace(&mut self, wid: u64, ids: &[u64], workspace: String) -> usize {
        let Some(window) = self.window(wid) else {
            return 0;
        };
        if window.workspace == workspace {
            return 0;
        }
        let selected = self.visible_selection(wid, ids);
        if selected.is_empty() {
            return 0;
        }
        let moved_active = selected.contains(&window.active);
        let split = window
            .split
            .filter(|id| selected.contains(id) == moved_active);
        let streaming_pair = window
            .streaming_pair
            .filter(|pair| pair.iter().all(|id| !selected.contains(id)));
        for &id in &selected {
            self.move_to_workspace(id, workspace.clone());
        }
        let window = self.window_mut(wid).expect("source window exists");
        window.split = split;
        window.streaming_pair = streaming_pair;
        window.validate_split();
        selected.len()
    }

    pub fn toggle_split(&mut self, wid: u64, id: u64) {
        let Some(window) = self.window_mut(wid) else {
            return;
        };
        if window.split == Some(id) || (window.active == id && window.split.is_some()) {
            window.split = None;
            return;
        }
        let candidate = if window.active == id {
            window.visible().into_iter().find(|tab| tab.id != id)
        } else {
            window
                .tabs
                .iter()
                .find(|tab| tab.id == id && tab.workspace == window.workspace)
        };
        if let Some(tab_id) = candidate.map(|tab| tab.id) {
            window.split = Some(tab_id);
            window.validate_split();
        }
    }

    /// Place a same-window tab in the requested split pane, keeping the pair open.
    pub fn split_drop(&mut self, wid: u64, dragged: u64, on_left: bool) -> bool {
        let Some(window) = self.window_mut(wid) else {
            return false;
        };
        let Some(peer) = window.split_peer(dragged) else {
            return false;
        };
        let (left, right) = if on_left {
            (dragged, peer)
        } else {
            (peer, dragged)
        };
        if window.active != left {
            window.select_tab(left);
        }
        window.split = Some(right);
        true
    }

    pub fn search_tabs(&self, query: &str) -> Vec<(u64, &Tab)> {
        let query = query.to_lowercase();
        let terms: Vec<_> = query.split_whitespace().collect();
        self.windows
            .iter()
            .flat_map(|window| window.tabs.iter().map(move |tab| (window.id, tab)))
            .filter(|(_, tab)| {
                let title = tab.title.to_lowercase();
                let url = tab.url.to_lowercase();
                let workspace = tab.workspace.to_lowercase();
                terms.iter().all(|term| {
                    title.contains(term) || url.contains(term) || workspace.contains(term)
                })
            })
            .collect()
    }

    pub fn duplicates(&self, wid: u64) -> Vec<Vec<u64>> {
        let mut by_url: BTreeMap<String, Vec<u64>> = BTreeMap::new();
        if let Some(window) = self.window(wid) {
            for tab in &window.tabs {
                let raw_url = tab.url.trim();
                if raw_url.is_empty() {
                    continue;
                }
                let key =
                    Url::parse(raw_url).map_or_else(|_| raw_url.to_owned(), |url| url.to_string());
                by_url.entry(key).or_default().push(tab.id);
            }
        }
        by_url.into_values().filter(|tabs| tabs.len() > 1).collect()
    }

    /// Suggest groups of unpinned, ungrouped HTTP(S) tabs by hostname in this workspace.
    pub fn suggest_site_groups(&self, wid: u64) -> Vec<SiteGroupSuggestion> {
        let Some(window) = self.window(wid) else {
            return Vec::new();
        };
        let mut by_host: BTreeMap<String, Vec<u64>> = BTreeMap::new();
        for tab in &window.tabs {
            if tab.pinned || tab.group.is_some() || tab.workspace != window.workspace {
                continue;
            }
            if let Ok(url) = Url::parse(&tab.url) {
                if let Some(host) = url
                    .host_str()
                    .filter(|_| matches!(url.scheme(), "http" | "https"))
                {
                    by_host.entry(host.to_owned()).or_default().push(tab.id);
                }
            }
        }
        by_host
            .into_iter()
            .filter(|(_, tabs)| tabs.len() > 1)
            .map(|(host, tabs)| SiteGroupSuggestion { host, tabs })
            .collect()
    }

    /// Apply approved suggestions whose membership still matches the current workspace.
    /// Returns the number of groups added.
    pub fn apply_site_groups(&mut self, wid: u64, approved: &[SiteGroupSuggestion]) -> usize {
        const COLORS: [&str; 6] = [
            "#395BD9", "#168577", "#8B54C1", "#BC6A25", "#C04F76", "#477B35",
        ];
        let Some(window_index) = self.windows.iter().position(|window| window.id == wid) else {
            return 0;
        };
        let approved: HashMap<_, _> = approved
            .iter()
            .map(|suggestion| (suggestion.host.as_str(), suggestion.tabs.as_slice()))
            .collect();
        let suggestions: Vec<_> = self
            .suggest_site_groups(wid)
            .into_iter()
            .filter(|item| approved.get(item.host.as_str()) == Some(&item.tabs.as_slice()))
            .collect();
        let added = suggestions.len();
        if added == 0 {
            return 0;
        }
        let mut order: HashMap<_, _> = self.windows[window_index]
            .tabs
            .iter()
            .enumerate()
            .map(|(index, tab)| (tab.id, index))
            .collect();
        let ids = self.alloc_many(added);
        let window = &mut self.windows[window_index];
        for (suggestion, id) in suggestions.into_iter().zip(ids) {
            let color = COLORS[window.groups.len() % COLORS.len()].into();
            window.groups.push(Group {
                id,
                auto_name: Some(false),
                name: suggestion.host,
                color,
                collapsed: false,
            });
            let first = order[&suggestion.tabs[0]];
            for tab in suggestion.tabs {
                window.tabs[order[&tab]].group = Some(id);
                order.insert(tab, first);
            }
        }
        window.tabs.sort_by_key(|tab| order[&tab.id]);
        added
    }

    /// Apply every current suggestion without an interactive review.
    pub fn organize(&mut self, wid: u64) -> usize {
        let suggestions = self.suggest_site_groups(wid);
        self.apply_site_groups(wid, &suggestions)
    }

    pub fn normalize(&mut self) {
        let reserved: HashSet<_> = self.ids().collect();
        let highest = reserved.iter().copied().max().unwrap_or_default();
        self.next_id = self.next_id.max(highest.saturating_add(1)).max(1);
        let mut used = HashSet::new();
        let mut mirrors = HashMap::new();
        for window in &mut self.windows {
            normalize_window(window, &reserved, &mut used, &mut self.next_id);
        }
        for window in &mut self.closed_windows {
            let original_tab = sole_tab_id(window)
                .filter(|&id| id != 0)
                .map(|_| window.tabs[0].clone());
            normalize_window(window, &reserved, &mut used, &mut self.next_id);
            if let Some(original) = original_tab {
                mirrors.entry(original.id).or_insert((
                    original,
                    window.tabs[0].id,
                    window.tabs[0].group,
                ));
            }
        }
        for tab in &mut self.closed {
            if let Some((_, id, group)) = mirrors
                .remove(&tab.id)
                .filter(|(original, _, _)| original == &*tab)
            {
                tab.id = id;
                tab.group = group;
            } else {
                tab.id = repair_id(tab.id, &reserved, &mut used, &mut self.next_id);
            }
        }
        self.trim_closed();
    }

    fn tab_location(&self, id: u64) -> Option<(usize, usize)> {
        self.windows
            .iter()
            .enumerate()
            .find_map(|(window_index, window)| {
                window
                    .tabs
                    .iter()
                    .position(|tab| tab.id == id)
                    .map(|tab_index| (window_index, tab_index))
            })
    }
}

fn window_ids(window: &Window) -> impl Iterator<Item = u64> + '_ {
    std::iter::once(window.id)
        .chain(window.tabs.iter().map(|tab| tab.id))
        .chain(window.groups.iter().map(|group| group.id))
}

fn sole_tab_id(window: &Window) -> Option<u64> {
    (window.tabs.len() == 1).then(|| window.tabs[0].id)
}

enum ClosedEntry {
    Tab(usize),
    Window(usize),
}

#[derive(Clone, Copy, Default)]
struct ArchiveSize {
    tabs: usize,
    bytes: usize,
}

impl ArchiveSize {
    fn tab(tab: &Tab) -> Self {
        Self {
            tabs: 1,
            bytes: archive_bytes(&[&tab.url, &tab.title, &tab.workspace]),
        }
    }

    fn window(window: &Window) -> Self {
        let tabs = window.tabs.len();
        if tabs > CLOSED_BUDGET.tabs {
            return Self { tabs, bytes: 0 };
        }
        let mut bytes = archive_bytes(&[&window.workspace]);
        let group_bytes = window
            .groups
            .iter()
            .map(|group| archive_bytes(&[&group.name, &group.color]));
        let tab_bytes = window.tabs.iter().map(|tab| Self::tab(tab).bytes);
        for added in group_bytes.chain(tab_bytes) {
            bytes = bytes.saturating_add(added);
            if bytes > CLOSED_BUDGET.bytes {
                break;
            }
        }
        Self { tabs, bytes }
    }

    fn plus(self, other: Self) -> Self {
        Self {
            tabs: self.tabs.saturating_add(other.tabs),
            bytes: self.bytes.saturating_add(other.bytes),
        }
    }

    fn fits(self, other: Self) -> bool {
        self.tabs >= other.tabs && self.bytes >= other.bytes
    }

    fn reserve(&mut self, other: Self) -> bool {
        if !self.fits(other) {
            return false;
        }
        self.tabs -= other.tabs;
        self.bytes -= other.bytes;
        true
    }
}

fn archive_bytes(strings: &[&str]) -> usize {
    // JSON can expand one UTF-8 byte to a six-byte escape. Allow a fixed
    // overhead for the other fields and the row that holds the payload.
    strings.iter().fold(256, |bytes, value| {
        bytes.saturating_add(value.len().saturating_mul(6))
    })
}

fn compact_closed_tab(tab: &mut Tab) {
    // The budget charges text length. Release spare capacity when transferring
    // a live record, including the backing buffer of a redacted title.
    tab.url.shrink_to_fit();
    tab.title.shrink_to_fit();
    tab.workspace.shrink_to_fit();
}

fn compact_closed_window(window: &mut Window) {
    window.workspace.shrink_to_fit();
    window.tabs.iter_mut().for_each(compact_closed_tab);
    for group in &mut window.groups {
        group.name.shrink_to_fit();
        group.color.shrink_to_fit();
    }
    window.tabs.shrink_to_fit();
    window.groups.shrink_to_fit();
}

fn retain_archive<T>(entries: &mut Vec<T>, keep: Vec<Option<bool>>) {
    let mut keep = keep.into_iter();
    entries.retain(|_| keep.next().flatten().unwrap_or(false));
    shrink_sparse(entries);
}

// Release capacity after large removals without reallocating on every close.
fn shrink_sparse<T>(entries: &mut Vec<T>) {
    let spare_capacity = entries.len().max(16);
    if entries.capacity() > spare_capacity.saturating_mul(2) {
        entries.shrink_to(spare_capacity + spare_capacity / 4);
    }
}

fn reset_runtime(tab: &mut Tab) {
    tab.closed_order = None;
    tab.workspace_selected = false;
    tab.loading = false;
    tab.audio = false;
    tab.sleeping = false;
    tab.discarded = false;
    tab.failed = false;
}

fn next_free(next: &mut u64, mut contains: impl FnMut(u64) -> bool) -> u64 {
    let mut candidate = (*next).max(1);
    while contains(candidate) {
        candidate = candidate.wrapping_add(1).max(1);
    }
    *next = candidate.wrapping_add(1).max(1);
    candidate
}

fn repair_id(id: u64, reserved: &HashSet<u64>, used: &mut HashSet<u64>, next: &mut u64) -> u64 {
    if id != 0 && used.insert(id) {
        return id;
    }
    let id = next_free(next, |id| reserved.contains(&id) || used.contains(&id));
    used.insert(id);
    id
}

fn normalize_window(
    window: &mut Window,
    reserved: &HashSet<u64>,
    used: &mut HashSet<u64>,
    next: &mut u64,
) {
    window.id = repair_id(window.id, reserved, used, next);
    let mut groups = HashMap::new();
    for group in &mut window.groups {
        let original = group.id;
        group.id = repair_id(original, reserved, used, next);
        groups.entry(original).or_insert(group.id);
    }

    // Only two references need remapping. Keep the first match for each
    // legacy ID, just as the group map does for duplicate IDs.
    let mut restored_active = None;
    let mut restored_split = None;
    for tab in &mut window.tabs {
        let original = tab.id;
        tab.id = repair_id(original, reserved, used, next);
        tab.group = tab.group.and_then(|id| groups.get(&id).copied());
        if original != 0 && original == window.active {
            restored_active.get_or_insert(tab.id);
        }
        if Some(original) == window.split {
            restored_split.get_or_insert(tab.id);
        }
    }
    window.tabs.sort_by_key(|tab| !tab.pinned);

    window.active = restored_active.unwrap_or_else(|| {
        window
            .tabs
            .iter()
            .find(|tab| tab.workspace == window.workspace)
            .map_or(0, |tab| tab.id)
    });
    if let Some(tab) = window
        .tabs
        .iter()
        .find(|tab| Some(tab.id) == restored_active)
    {
        window.workspace.clone_from(&tab.workspace);
    }
    window.split = restored_split;
    window.validate_split();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab_ids(window: &Window) -> Vec<u64> {
        window.tabs.iter().map(|tab| tab.id).collect()
    }

    #[test]
    fn split_drop_places_the_dragged_tab_on_either_side_without_moving_it() {
        let mut session = Session::default();
        let wid = session.new_window("https://current.test/".into());
        let current = session.window(wid).unwrap().active;
        let dragged = session.new_tab(wid, "https://dragged.test/".into(), false);
        session.toggle_pin(dragged);
        session.create_group(dragged, "Sources".into(), "#395BD9".into());
        let mut expected = session.window(wid).unwrap().clone();

        expected.split = Some(dragged);
        assert!(session.split_drop(wid, dragged, false));
        assert!(session.split_drop(wid, dragged, false));
        assert_eq!(session.window(wid), Some(&expected));

        expected.active = dragged;
        expected.split = Some(current);
        assert!(session.split_drop(wid, dragged, true));
        assert!(session.split_drop(wid, dragged, true));
        assert_eq!(session.window(wid), Some(&expected));
    }

    #[test]
    fn dragging_the_active_tab_prefers_its_split_then_the_newest_eligible_tab() {
        let mut session = Session::default();
        let wid = session.new_window("https://active.test/".into());
        let active = session.window(wid).unwrap().active;
        let previous = session.new_tab(wid, "https://previous.test/".into(), false);
        let newest = session.new_tab(wid, "https://newest.test/".into(), false);
        session.move_tab(newest, wid, 0);
        session.new_tab(wid, String::new(), false);
        let workspace = session.new_tab(wid, "https://other-workspace.test/".into(), false);
        session.move_to_workspace(workspace, "Other".into());

        assert_eq!(
            session.window(wid).unwrap().split_peer(active),
            Some(newest)
        );
        session.toggle_split(wid, previous);
        assert_eq!(
            session.window(wid).unwrap().split_peer(active),
            Some(previous)
        );
        assert!(session.split_drop(wid, active, false));
        let window = session.window(wid).unwrap();
        assert_eq!((window.active, window.split), (previous, Some(active)));
    }

    #[test]
    fn invalid_split_drop_does_not_change_the_session() {
        let mut session = Session::default();
        let wid = session.new_window("https://active.test/".into());
        let active = session.window(wid).unwrap().active;
        let hidden = session.new_tab(wid, "https://hidden.test/".into(), false);
        let group = session.create_group(active, "Sources".into(), "#395BD9".into());
        session.set_group(hidden, group);
        session.toggle_group(wid, group.unwrap());
        let blocked = session.new_tab(wid, "file:///local.html".into(), false);
        let closed = session.new_tab(wid, "https://closed.test/".into(), false);
        session.close_tab(closed);
        let other = session.new_tab(wid, "https://other-workspace.test/".into(), false);
        session.move_to_workspace(other, "Other".into());
        let foreign_wid = session.new_window("https://other-window.test/".into());
        let foreign = session.window(foreign_wid).unwrap().active;
        let before = session.clone();
        for id in [0, active, hidden, blocked, closed, other, foreign] {
            assert!(!session.split_drop(wid, id, true));
        }
        assert!(!session.split_drop(0, active, true));
        assert_eq!(session, before);

        session.select(blocked);
        let before = session.clone();
        assert!(!session.split_drop(wid, active, false));
        assert_eq!(session, before);
    }

    #[test]
    fn closing_the_final_tab_can_restore_either_the_tab_or_the_window() {
        let mut session = Session::default();
        let first = session.new_window("https://first.test/".into());
        let second = session.new_window("https://second.test/".into());
        let tab = session.window(second).unwrap().active;
        session.close_tab(tab);
        session.normalize();
        assert!(session.window(second).is_none());
        assert_eq!(session.reopen_window(), Some(second));
        assert_eq!(session.reopen(first), None);

        session.close_tab(tab);
        assert_eq!(session.reopen(first), Some(tab));
        assert_eq!(session.reopen_window(), None);
        assert_eq!(session.window(first).unwrap().active, tab);
    }

    #[test]
    fn transient_popup_does_not_replace_the_last_closed_tab() {
        let mut original = Session::default();
        let window = original.new_window("https://shop.test/checkout".into());
        let opener = original.window(window).unwrap().active;
        let previous = original.new_tab(window, "https://other.test".into(), true);
        original.close_tab(previous);
        let popup = original.new_tab(window, "about:blank".into(), true);
        for (close, id) in [
            (Session::close_tab as fn(&mut Session, u64), popup),
            (Session::close_right, opener),
            (Session::close_others, opener),
        ] {
            let mut session = original.clone();
            close(&mut session, id);
            assert_eq!(tab_ids(session.window(window).unwrap()), [opener]);
            assert_eq!(session.window(window).unwrap().active, opener);
            assert_eq!(session.reopen_recent(window), Some(previous));
            assert_eq!(session.reopen_recent(window), None);
        }

        let mut session = original;
        let group = session.create_group(popup, "Checkout".into(), "".into());
        session.close_group(window, group.unwrap());
        assert_eq!(session.reopen_recent(window), Some(previous));
        assert_eq!(session.reopen_recent(window), None);
    }

    #[test]
    fn transient_popup_is_omitted_from_window_close_and_recovery() {
        let mut original = Session::default();
        let window = original.new_window("https://shop.test/checkout".into());
        let opener = original.window(window).unwrap().active;
        original.new_tab(window, "about:blank".into(), true);
        let detached = original.new_window("about:blank".into());

        let mut session = original.clone();
        session.close_window(window);
        session.close_window(detached);
        assert_eq!(session.reopen_window(), Some(window));
        assert_eq!(session.reopen_window(), None);
        let restored = session.window(window).unwrap();
        assert_eq!(tab_ids(restored), [opener]);
        assert_eq!(restored.active, opener);

        let mut recovered = original;
        assert_eq!(recovered.archive_open_windows(), 1);
        assert_eq!(recovered.reopen_window(), Some(window));
        assert_eq!(recovered.reopen_window(), None);
        let restored = recovered.window(window).unwrap();
        assert_eq!(tab_ids(restored), [opener]);
        assert_eq!(restored.active, opener);
    }

    #[test]
    fn saved_group_reopens_in_current_workspace_after_recent_history_is_gone() {
        let mut session = Session::default();
        let source = session.new_window(String::new());
        let first = session.new_tab(source, "https://first.test/".into(), false);
        let second = session.new_tab(
            source,
            "https://second.test/?access_token=secret".into(),
            true,
        );
        session.toggle_pin(first);
        let group = session
            .create_group(first, "Research".into(), "#168577".into())
            .unwrap();
        session.set_group(second, Some(group));

        assert!(session.save_group(source, group));
        assert_eq!(session.saved_groups[0].tabs[1].url, "https://second.test/");
        assert_eq!(session.reopen_saved_group(source, 0), Some(source));
        assert_eq!(session.window(source).unwrap().group_tabs(group).count(), 2);
        session.close_group(source, group);
        session.closed.clear();
        session.closed_windows.clear();

        let destination = session.new_window(String::new());
        session.set_workspace(destination, "Projects".into());
        assert_eq!(
            session.reopen_saved_group(destination, 0),
            Some(destination)
        );
        let restored = session.window(destination).unwrap();
        let new_group = &restored.groups[0];
        assert_ne!(new_group.id, group);
        assert_eq!(
            (new_group.name.as_str(), new_group.color.as_str()),
            ("Research", "#168577")
        );
        let tabs: Vec<_> = restored.group_tabs(new_group.id).collect();
        assert_eq!(tabs.len(), 2);
        assert!(tabs[0].pinned);
        assert!(tabs.iter().all(|tab| tab.workspace == "Projects"));
        assert_ne!(tabs[0].id, first);
        assert_ne!(tabs[1].id, second);
        assert_eq!(restored.active, tabs[1].id);
    }

    #[test]
    fn reopen_recent_restores_interleaved_tabs_groups_and_windows() {
        let mut session = Session::default();
        let origin = session.new_window("https://origin.test/".into());
        let home = session.window(origin).unwrap().active;
        let old = session.new_tab(origin, "https://old.test/".into(), false);
        session.close_tab(old);
        let other = session.new_window("https://other.test/".into());
        let other_tab = session.window(other).unwrap().active;
        session.close_window(other);
        let first = session.new_tab(origin, "https://first.test/".into(), false);
        let second = session.new_tab(origin, "https://second.test/".into(), true);
        let group = session
            .create_group(first, "Sources".into(), "#395BD9".into())
            .unwrap();
        session.set_group(second, Some(group));
        let tail = session.new_tab(origin, "https://tail.test/".into(), false);
        session.close_group(origin, group);
        assert_eq!(tab_ids(session.window(origin).unwrap()), [home, tail]);
        let new = session.new_tab(origin, "https://new.test/".into(), false);
        session.close_tab(new);
        session.normalize();

        assert_eq!(session.reopen_recent(origin), Some(new));
        assert_eq!(session.reopen_recent(origin), Some(second));
        let window = session.window(origin).unwrap();
        assert_eq!(tab_ids(window), [home, first, second, tail, new]);
        assert_eq!(window.groups[0].name, "Sources");
        assert_eq!(window.active, second);
        assert_eq!(session.reopen_recent(origin), Some(other_tab));
        assert!(session.window(other).is_some());
        assert_eq!(session.reopen_recent(origin), Some(old));
        assert_eq!(session.reopen_recent(origin), None);
    }

    #[test]
    fn recovery_windows_are_newer_than_preexisting_closed_tabs() {
        let mut session = Session::default();
        let first = session.new_window("https://first.test/".into());
        let first_tab = session.window(first).unwrap().active;
        let second = session.new_window("https://second.test/".into());
        let second_tab = session.window(second).unwrap().active;
        let closed = session.new_tab(first, "https://closed.test/".into(), false);
        session.close_tab(closed);

        assert_eq!(session.archive_open_windows(), 0);
        assert!(session.windows.is_empty());
        let fresh = session.new_window(String::new());
        assert_eq!(session.reopen_recent(fresh), Some(second_tab));
        assert_eq!(session.reopen_recent(fresh), Some(first_tab));
        assert_eq!(session.reopen_recent(fresh), Some(closed));
    }

    #[test]
    fn reopen_recent_consumes_the_final_tab_mirror_only_once() {
        let mut session = Session::default();
        let origin = session.new_window("https://origin.test/".into());
        let other = session.new_window("https://other.test/".into());
        let tab = session.window(other).unwrap().active;
        session.close_tab(tab);
        assert_eq!(session.reopen_recent(origin), Some(tab));
        assert_eq!(session.reopen_recent(origin), None);
        assert_eq!(session.reopen_window(), None);
    }

    #[test]
    fn reopening_selected_archive_entries_retains_the_order_of_remaining_items() {
        let mut session = Session::default();
        let origin = session.new_window("https://origin.test/".into());
        let caller = session.new_window("https://caller.test/".into());
        let oldest = session.new_tab(origin, "https://oldest.test/".into(), false);
        session.close_tab(oldest);
        let grouped = session.new_tab(origin, "https://grouped.test/".into(), true);
        let group = session
            .create_group(grouped, "Sources".into(), "#395BD9".into())
            .unwrap();
        session.close_group(origin, group);
        let detached = session.new_window("https://detached.test/".into());
        let final_tab = session.window(detached).unwrap().active;
        session.close_tab(final_tab);
        let latest = session.new_tab(origin, "https://latest.test/".into(), false);
        session.close_tab(latest);

        assert_eq!(session.reopen_tab_at(caller, 0), Some(oldest));
        assert_eq!(session.window_for_tab(oldest), Some(caller));
        assert_eq!(session.reopen_window_at(caller, 0), Some(origin));
        assert_eq!(session.tab(grouped).unwrap().group, Some(group));
        assert_eq!(session.reopen_window_at(caller, 0), Some(detached));
        assert_eq!(session.window_for_tab(final_tab), Some(detached));
        assert_eq!(session.reopen_recent(caller), Some(latest));
        assert_eq!(session.reopen_recent(caller), None);
    }

    #[test]
    fn restoring_a_closed_window_preserves_order_selection_and_metadata() {
        let mut session = Session::default();
        let wid = session.new_window("https://first.test/".into());
        let first = session.window(wid).unwrap().active;
        let second = session.new_tab(wid, "https://second.test/".into(), true);
        let group = session.create_group(first, "Sources".into(), "#395BD9".into());
        session.set_group(second, group);
        session.toggle_pin(second);
        session.toggle_split(wid, first);
        session.tab_mut(second).unwrap().scroll = 42;
        session.tab_mut(second).unwrap().loading = true;
        session.close_window(wid);
        assert_eq!(session.reopen_window(), Some(wid));
        let window = session.window(wid).unwrap();
        assert_eq!(tab_ids(window), [second, first]);
        assert_eq!(window.active, second);
        assert_eq!(window.split, Some(first));
        assert_eq!(window.active_tab().unwrap().group, group);
        assert_eq!(window.active_tab().unwrap().scroll, 42);
        assert!(!window.active_tab().unwrap().loading);
    }

    #[test]
    fn group_assignment_collects_members_without_mixing_pins_or_workspaces() {
        let mut session = Session::default();
        let wid = session.new_window("pinned".into());
        let pinned = session.window(wid).unwrap().active;
        session.toggle_pin(pinned);
        let first = session.new_tab(wid, "first".into(), false);
        let neighbor = session.new_tab(wid, "neighbor".into(), false);
        let second = session.new_tab(wid, "second".into(), false);
        let hidden = session.new_tab(wid, "hidden".into(), false);
        let third = session.new_tab(wid, "third".into(), false);
        let group = session.create_group(first, "Reading".into(), "#395BD9".into());
        session.set_group(second, group);
        assert_eq!(
            tab_ids(session.window(wid).unwrap()),
            [pinned, first, second, neighbor, hidden, third]
        );

        // A manually reordered legacy group may straddle an unrelated tab.
        session.move_tab(second, wid, 3);
        session.move_to_workspace(hidden, "Work".into());
        session.set_group(pinned, group);
        session.set_group(hidden, group);
        session.set_group(third, group);

        let window = session.window(wid).unwrap();
        assert_eq!(
            tab_ids(window),
            [pinned, first, second, third, neighbor, hidden]
        );
        assert_eq!(window.group_tabs(group.unwrap()).count(), 5);
        assert_eq!(window.active, pinned);
        assert!(session.tab(pinned).unwrap().pinned);
        assert_eq!(session.tab(hidden).unwrap().workspace, "Work");
    }

    #[test]
    fn group_editing_inserts_a_start_page_and_ungroups_without_closing_tabs() {
        let mut session = Session::default();
        let wid = session.new_window("first".into());
        let first = session.window(wid).unwrap().active;
        let neighbor = session.new_tab(wid, "neighbor".into(), false);
        let hidden = session.new_tab(wid, "hidden".into(), false);
        session.move_to_workspace(hidden, "Work".into());
        let gid = session
            .create_group(first, "Reading".into(), "#395BD9".into())
            .unwrap();
        session.set_group(hidden, Some(gid));
        assert!(!session.rename_group(0, gid, "Other".into()));
        assert!(!session.recolor_group(wid, gid, "#1234567".into()));
        assert!(session.rename_group(wid, gid, "  New\nname\u{202e}  ".into()));
        assert!(session.recolor_group(wid, gid, "#C04F76".into()));
        session.toggle_group(wid, gid);
        let id = session.new_tab_in_group(wid, gid).unwrap();
        let window = session.window(wid).unwrap();
        assert_eq!(tab_ids(window), [first, id, neighbor, hidden]);
        assert_eq!(window.groups[0].name, "Newname");
        assert_eq!(window.groups[0].color, "#C04F76");
        assert!(!window.groups[0].collapsed);
        assert_eq!(window.active, id);
        assert_eq!(window.active_tab().unwrap().group, Some(gid));
        assert!(window.active_tab().unwrap().url.is_empty());

        session.set_workspace(wid, "Empty".into());
        let before = session.clone();
        assert_eq!(session.new_tab_in_group(wid, gid), None);
        assert_eq!(session, before);
        session.select(id);
        assert!(session.ungroup(wid, gid));
        assert!(!session.ungroup(wid, gid));
        let window = session.window(wid).unwrap();
        assert_eq!(tab_ids(window), [first, id, neighbor, hidden]);
        assert_eq!(window.active, id);
        assert!(window.tabs.iter().all(|tab| tab.group.is_none()));
        assert!(window.groups.is_empty());
        assert!(session.closed.is_empty());
    }

    #[test]
    fn group_move_preserves_memberships_workspaces_pins_and_split_pair() {
        let mut session = Session::default();
        let wid = session.new_window("keep".into());
        let keep = session.window(wid).unwrap().active;
        session.set_workspace(wid, "Research".into());
        let first = session.new_tab(wid, "https://first.test/".into(), true);
        let second = session.new_tab(wid, "https://second.test/".into(), false);
        let hidden = session.new_tab(wid, "https://hidden.test/".into(), false);
        session.move_to_workspace(hidden, "Archive".into());
        let gid = session
            .create_group(first, "Reading".into(), "#395BD9".into())
            .unwrap();
        session.set_group(second, Some(gid));
        session.set_group(hidden, Some(gid));
        session.toggle_pin(second);
        session.toggle_split(wid, second);
        // Simulate a restored legacy session where a collapsed group still owns a split.
        session.window_mut(wid).unwrap().groups[0].collapsed = true;
        session.tab_mut(second).unwrap().scroll = 25;
        session.tab_mut(hidden).unwrap().muted = true;
        session.window_mut(wid).unwrap().streaming_pair = Some([first, second]);
        let window = session.window(wid).unwrap();
        let expected: Vec<_> = window.group_tabs(gid).cloned().collect();
        let group = window.groups[0].clone();

        let dest = session.move_group_to_new_window(wid, gid).unwrap();
        assert_ne!(dest, wid);
        let window = session.window(dest).unwrap();
        assert_eq!(window.active, first);
        assert_eq!(window.workspace, "Research");
        assert_eq!(window.split, Some(second));
        assert_eq!(window.streaming_pair, Some([first, second]));
        assert_eq!(window.tabs, expected);
        assert_eq!(window.groups, [group]);
        assert_eq!(session.window_for_tab(hidden), Some(dest));
        let source = session.window(wid).unwrap();
        assert_eq!(tab_ids(source), [keep]);
        assert_eq!(source.active_tab().unwrap().id, keep);
        assert_eq!(source.split, None);
        assert_eq!(source.streaming_pair, None);
        assert!(source.groups.is_empty());
        assert!(session.closed.is_empty());
        assert!(session.closed_windows.is_empty());
    }

    #[test]
    fn group_move_prefers_the_viewed_workspace_and_never_leaves_an_empty_window() {
        let mut session = Session::default();
        let wid = session.new_window("hidden".into());
        let hidden = session.window(wid).unwrap().active;
        let gid = session
            .create_group(hidden, "Reading".into(), "#395BD9".into())
            .unwrap();
        session.set_workspace(wid, "Work".into());
        let keep = session.new_tab(wid, "keep".into(), true);
        let moved = session.new_tab(wid, "moved".into(), false);
        session.set_group(moved, Some(gid));
        session.toggle_split(wid, moved);
        let before = session.clone();
        assert_eq!(session.move_group_to_new_window(wid, 0), None);
        assert_eq!(session, before);

        let dest = session.move_group_to_new_window(wid, gid).unwrap();
        let source = session.window(wid).unwrap();
        assert_eq!(source.active, keep);
        assert_eq!(source.split, None);
        let window = session.window(dest).unwrap();
        assert_eq!(window.active, moved);
        assert_eq!(window.workspace, "Work");
        assert_eq!(tab_ids(window), [hidden, moved]);

        let next = session.move_group_to_new_window(dest, gid).unwrap();
        assert!(session.window(dest).is_none());
        assert_eq!(tab_ids(session.window(next).unwrap()), [hidden, moved]);
        assert!(session.closed_windows.is_empty());
    }

    #[test]
    fn group_transfer_round_trip_preserves_order_and_closes_only_empty_source() {
        let mut s = Session::default();
        let w = s.new_window("keep".into());
        let keep = s.window(w).unwrap().active;
        let a = s.new_tab(w, "a".into(), true);
        let b = s.new_tab(w, "b".into(), false);
        let g = s.create_group(a, "Reading".into(), "blue".into()).unwrap();
        s.set_group(b, Some(g));
        s.toggle_split(w, b);
        let popped = s.move_group_to_new_window(w, g).unwrap();
        let before = s.clone();
        assert!(!s.transfer_group(popped, g, popped, 0));
        assert!(!s.transfer_group(popped, g, w, 99));
        assert!(!s.transfer_group(popped, g, 9999, 0));
        assert_eq!(s, before);
        assert!(s.transfer_group(popped, g, w, 0));
        assert!(s.window(popped).is_none());
        let win = s.window(w).unwrap();
        assert_eq!(
            win.tabs.iter().map(|t| t.id).collect::<Vec<_>>(),
            [a, b, keep]
        );
        assert_eq!((win.active, win.split), (a, Some(b)));
        assert_eq!(win.groups, before.window(popped).unwrap().groups);
        s.toggle_group(w, g);
        let dest = s.new_window("dest".into());
        let selected = s.window(dest).unwrap().active;
        s.toggle_pin(selected);
        assert!(s.transfer_group(w, g, dest, 0));
        assert_eq!(s.window(w).unwrap().active, keep);
        let win = s.window(dest).unwrap();
        assert!(win.groups[0].collapsed);
        assert_eq!(win.active, selected);
        assert_eq!(
            win.tabs.iter().map(|t| t.id).collect::<Vec<_>>(),
            [selected, a, b]
        );
    }

    #[test]
    fn drag_whole_group_preserves_state_and_other_groups() {
        use crate::Action;
        let mut s = Session::default();
        let w = s.new_window("a".into());
        let a = s.window(w).unwrap().active;
        let b = s.new_tab(w, "b".into(), false);
        let c = s.new_tab(w, "c".into(), false);
        let d = s.new_tab(w, "d".into(), false);
        let e = s.new_tab(w, "e".into(), true);
        let g = s.create_group(a, "First".into(), "blue".into()).unwrap();
        s.set_group(b, Some(g));
        let h = s.create_group(c, "Second".into(), "green".into()).unwrap();
        s.set_group(d, Some(h));
        let ids = |s: &Session| {
            s.window(w)
                .unwrap()
                .tabs
                .iter()
                .map(|t| t.id)
                .collect::<Vec<_>>()
        };
        assert!(s.reorder_group(w, g, Action::ToggleGroup(h), true));
        assert_eq!(ids(&s), [c, d, a, b, e]);
        s.toggle_group(w, g);
        assert!(s.reorder_group(w, g, Action::Select(e), true));
        assert_eq!(ids(&s), [c, d, e, a, b]);
        assert!(s.reorder_group(w, g, Action::ToggleGroup(h), false));
        assert_eq!(ids(&s), [a, b, c, d, e]);
        assert_eq!(s.window(w).unwrap().active, e);
        assert!(s.window(w).unwrap().groups[0].collapsed);
        assert!(!s.reorder_group(w, g, Action::Select(99999), false));
    }

    #[test]
    fn auto_names_follow_sites_until_renamed() {
        let mut s = Session::default();
        let w = s.new_window("https://m.youtube.com/watch?v=xyz".into());
        let a = s.window(w).unwrap().active;
        let g = s.create_group(a, String::new(), "blue".into()).unwrap();
        for url in ["https://youtu.be/test", "https://x.com/post"] {
            let id = s.new_tab(w, url.into(), false);
            s.set_group(id, Some(g));
        }
        let outside = s.new_tab(w, "https://example.org".into(), false);
        s.toggle_group(w, g);
        let win = s.window(w).unwrap();
        assert_eq!(win.groups[0].name, "YouTube");
        assert_eq!(win.active, outside);
        assert_eq!(win.visible().len(), 1);
        assert_eq!(win.strip_entries().count(), 2);
        s.toggle_group(w, g);
        assert_eq!(s.window(w).unwrap().visible().len(), 4);
        s.tab_mut(a).unwrap().url = "https://twitter.com/test".into();
        s.toggle_group(w, g);
        assert_eq!(s.window(w).unwrap().groups[0].name, "X");
        s.rename_group(w, g, "Group 7".into());
        let mut s: Session = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        s.select(a);
        assert!(!s.window(w).unwrap().groups[0].collapsed);
        s.toggle_group(w, g);
        assert_eq!(s.window(w).unwrap().groups[0].name, "Group 7");
        for (url, expected) in [
            ("https://www.twitch.tv/test", "Twitch"),
            ("https://docs.google.com", "Google"),
            ("https://notyoutube.com", "notyoutube.com"),
        ] {
            assert_eq!(
                Tab {
                    url: url.into(),
                    ..Default::default()
                }
                .group_site_label()
                .as_deref(),
                Some(expected)
            );
        }
    }

    #[test]
    fn collapse_hides_all_members_and_switching_filters_workspaces() {
        let mut session = Session::default();
        let wid = session.new_window("https://first.test/".into());
        let first = session.window(wid).unwrap().active;
        let second = session.new_tab(wid, "https://second.test/".into(), true);
        let group = session
            .create_group(first, "Sources".into(), "#395BD9".into())
            .unwrap();
        session.set_group(second, Some(group));
        session.toggle_group(wid, group);
        let window = session.window(wid).unwrap();
        assert_eq!(
            window
                .visible()
                .iter()
                .map(|tab| tab.id)
                .collect::<Vec<_>>(),
            [window.active]
        );
        assert!(window.active_tab().unwrap().group.is_none());

        session.set_workspace(wid, "Personal".into());
        assert!(session.window(wid).unwrap().visible().is_empty());
        let third = session.new_tab(wid, "https://third.test/".into(), false);
        assert_eq!(session.window(wid).unwrap().active, third);
        session.select(first);
        assert_eq!(session.window(wid).unwrap().workspace, "");
        assert_eq!(session.window(wid).unwrap().visible()[0].id, first);
    }

    #[test]
    fn switching_workspaces_restores_the_last_selection_until_it_moves_away() {
        let mut session = Session::default();
        let wid = session.new_window("https://first.test/".into());
        let first = session.window(wid).unwrap().active;
        let second = session.new_tab(wid, "https://second.test/".into(), true);
        session.set_workspace(wid, "Projects".into());
        let project = session.new_tab(wid, "https://project.test/".into(), true);

        session.set_workspace(wid, String::new());
        assert_eq!(session.window(wid).unwrap().active, second);

        session.select(project); // Tab search can enter a different workspace directly.
        session.set_workspace(wid, String::new());
        assert_eq!(session.window(wid).unwrap().active, second);

        session.set_workspace(wid, "Writing".into());
        session.new_tab(wid, "https://writing.test/".into(), true);
        session.move_to_workspace(second, "Projects".into());
        session.set_workspace(wid, String::new());
        assert_eq!(session.window(wid).unwrap().active, first);
        session.set_workspace(wid, "Projects".into());
        assert_eq!(session.window(wid).unwrap().active, project);
    }

    #[test]
    fn consecutive_wheel_packets_use_the_current_workspace_selection() {
        let mut session = Session::default();
        let wid = session.new_window("https://first.test/".into());
        let first = session.window(wid).unwrap().active;
        let member = session.new_tab(wid, "https://member.test/".into(), true);
        let middle = session.new_tab(wid, "https://middle.test/".into(), false);
        let last = session.new_tab(wid, "https://last.test/".into(), false);
        let hidden = session.new_tab(wid, "https://hidden.test/".into(), false);
        session.move_to_workspace(hidden, "Other".into());
        let group = session
            .create_group(first, "Sources".into(), "#395BD9".into())
            .unwrap();
        session.set_group(member, Some(group));
        session.toggle_group(wid, group);

        for (steps, expected) in [
            (2, middle),
            (-2, middle),
            (3, last),
            (1, middle),
            (-1, last),
        ] {
            let target = session.window(wid).unwrap().cycle_destination(steps);
            assert_eq!(target, Some(expected));
            session.select(expected);
        }
    }

    #[test]
    fn adjacent_cycles_choose_workspace_edges_when_the_selection_is_absent() {
        let mut session = Session::default();
        let wid = session.new_window("https://first.test/".into());
        let first = session.window(wid).unwrap().active;
        let last = session.new_tab(wid, "https://last.test/".into(), false);
        let window = session.window_mut(wid).unwrap();
        window.active = 0;
        assert_eq!(window.cycle_destination(1), Some(first));
        assert_eq!(window.cycle_destination(-1), Some(last));
        assert_eq!(window.cycle_destination(2), None);

        window.workspace = "Empty".into();
        assert_eq!(window.cycle_destination(1), None);
        assert_eq!(window.cycle_destination(-1), None);
    }

    #[test]
    fn cross_window_moves_preserve_tab_identity_and_use_the_target_workspace() {
        let mut session = Session::default();
        let source = session.new_window("https://first.test/".into());
        let tab = session.window(source).unwrap().active;
        let dest = session.new_window("https://other.test/".into());
        let other = session.window(dest).unwrap().active;
        session.set_workspace(dest, "Projects".into());
        session.toggle_pin(tab);
        session.move_tab(tab, dest, usize::MAX);
        let window = session.window(dest).unwrap();
        assert_eq!(tab_ids(window), [tab, other]);
        assert_eq!(window.active, tab);
        assert_eq!(window.active_tab().unwrap().workspace, "Projects");
        assert!(session.window(source).is_none());
        assert!(session.closed_windows.is_empty());
    }

    #[test]
    fn bulk_close_keeps_pins_and_other_workspaces() {
        let mut session = Session::default();
        let wid = session.new_window("https://pin.test/".into());
        let pinned = session.window(wid).unwrap().active;
        session.toggle_pin(pinned);
        let keep = session.new_tab(wid, "https://keep.test/".into(), true);
        let right = session.new_tab(wid, "https://right.test/".into(), false);
        let hidden = session.new_tab(wid, "https://hidden.test/".into(), false);
        session.move_to_workspace(hidden, "Other".into());

        session.close_right(keep);
        assert_eq!(session.reopen(wid), Some(right));
        session.close_others(keep);
        assert_eq!(
            tab_ids(session.window(wid).unwrap()),
            [pinned, keep, hidden]
        );
    }

    #[test]
    fn close_selected_tabs_checks_visibility_and_keeps_strip_order_for_reopen() {
        let mut session = Session::default();
        let wid = session.new_window("https://pin.test/".into());
        let pinned = session.window(wid).unwrap().active;
        session.toggle_pin(pinned);
        let keep = session.new_tab(wid, "https://keep.test/".into(), false);
        let selected = session.new_tab(wid, "https://selected.test/".into(), false);
        let workspace = session.new_tab(wid, "https://workspace.test/".into(), false);
        session.move_to_workspace(workspace, "Work".into());
        let collapsed = session.new_tab(wid, "https://collapsed.test/".into(), false);
        let group = session
            .create_group(collapsed, "Collapsed".into(), "#395BD9".into())
            .unwrap();
        session.toggle_group(wid, group);
        session.toggle_split(wid, keep);
        session.window_mut(wid).unwrap().streaming_pair = Some([pinned, keep]);
        let other = session.new_window("https://other.test/".into());
        let foreign = session.window(other).unwrap().active;
        let ids = [selected, pinned, workspace, collapsed, pinned, foreign, 0];

        assert_eq!(session.visible_selection(wid, &ids), [pinned, selected]);
        assert_eq!(session.close_tabs(wid, &ids), 2);
        let source = session.window(wid).unwrap();
        assert_eq!(tab_ids(source), [keep, workspace, collapsed]);
        assert_eq!(source.active, keep);
        assert_eq!(source.split, None);
        assert_eq!(source.streaming_pair, None);
        assert!(session.tab(foreign).is_some());
        assert_eq!(session.reopen(wid), Some(pinned));
        assert_eq!(session.reopen(wid), Some(selected));
    }

    #[test]
    fn closing_all_selected_tabs_restores_the_window_as_one_entry() {
        let mut session = Session::default();
        let wid = session.new_window("https://first.test/".into());
        let first = session.window(wid).unwrap().active;
        let second = session.new_tab(wid, "https://second.test/".into(), true);
        let group = session.create_group_for_tabs(
            wid,
            &[second, first],
            "Reading".into(),
            "#395BD9".into(),
        );

        assert_eq!(session.close_tabs(wid, &[second, first]), 2);
        assert!(session.window(wid).is_none());
        assert!(session.closed.is_empty());
        assert_eq!(session.reopen_window(), Some(wid));
        let reopened = session.window(wid).unwrap();
        assert_eq!(tab_ids(reopened), [first, second]);
        assert_eq!(reopened.active, second);
        assert_eq!(session.tab(second).unwrap().group, group);
    }

    #[test]
    fn group_selected_tabs_preserves_pins_order_and_active_tab() {
        let mut session = Session::default();
        let wid = session.new_window("https://pin.test/".into());
        let pinned = session.window(wid).unwrap().active;
        session.toggle_pin(pinned);
        let first = session.new_tab(wid, "https://first.test/".into(), true);
        let keep = session.new_tab(wid, "https://keep.test/".into(), false);
        let second = session.new_tab(wid, "https://second.test/".into(), false);
        let hidden = session.new_tab(wid, "https://hidden.test/".into(), false);
        session.move_to_workspace(hidden, "Work".into());

        let group = session
            .create_group_for_tabs(
                wid,
                &[second, pinned, hidden, first, first],
                "Reading".into(),
                "#395BD9".into(),
            )
            .unwrap();
        let window = session.window(wid).unwrap();
        assert_eq!(tab_ids(window), [pinned, first, second, keep, hidden]);
        assert_eq!(window.active, first);
        assert_eq!(window.group_tabs(group).count(), 3);
        assert!(window.tabs[0].pinned);
        assert_eq!(
            session.set_group_for_tabs(wid, &[first, keep], Some(group)),
            1
        );
        assert_eq!(session.set_group_for_tabs(wid, &[keep, hidden], None), 1);
        assert_eq!(session.tab(hidden).unwrap().group, None);
        assert_eq!(session.tab(keep).unwrap().group, None);
    }

    #[test]
    fn move_selected_tabs_follows_the_active_tab_and_keeps_a_complete_split() {
        let mut session = Session::default();
        let wid = session.new_window("https://first.test/".into());
        let first = session.window(wid).unwrap().active;
        let keep = session.new_tab(wid, "https://keep.test/".into(), false);
        let second = session.new_tab(wid, "https://second.test/".into(), false);
        let group = session.create_group(second, "Reading".into(), "#395BD9".into());
        session.set_group(first, group);
        session.toggle_split(wid, second);

        assert_eq!(
            session.move_tabs_to_workspace(wid, &[second, first], "Work".into()),
            2
        );
        let window = session.window(wid).unwrap();
        assert_eq!(window.workspace, "Work");
        assert_eq!(window.active, first);
        assert_eq!(window.split, Some(second));
        assert_eq!(session.tab(first).unwrap().group, group);
        assert_eq!(session.tab(second).unwrap().group, group);
        assert_eq!(session.tab(keep).unwrap().workspace, "");

        assert_eq!(
            session.move_tabs_to_workspace(wid, &[second], "Reading".into()),
            1
        );
        assert_eq!(session.window(wid).unwrap().split, None);
        assert_eq!(session.window(wid).unwrap().active, first);
    }

    #[test]
    fn detach_selected_tabs_preserves_live_state_and_copies_partial_groups() {
        let mut session = Session::default();
        let wid = session.new_window("https://pin.test/".into());
        let pinned = session.window(wid).unwrap().active;
        session.toggle_pin(pinned);
        let sibling = session.new_tab(wid, "https://sibling.test/".into(), false);
        let peer = session.new_tab(wid, "https://peer.test/".into(), false);
        let group = session
            .create_group(sibling, "Shared".into(), "#395BD9".into())
            .unwrap();
        session.set_group(pinned, Some(group));
        session.set_group(peer, Some(group));
        session.toggle_split(wid, peer);
        session.window_mut(wid).unwrap().streaming_pair = Some([pinned, peer]);
        session.tab_mut(peer).unwrap().scroll = 80;

        assert_eq!(session.detach_tabs(wid, &[pinned, sibling, peer]), None);
        let moved = session.detach_tabs(wid, &[peer, pinned, pinned]).unwrap();
        let source = session.window(wid).unwrap();
        assert_eq!(tab_ids(source), [sibling]);
        assert_eq!(source.active, sibling);
        assert_eq!(source.split, None);
        assert_eq!(source.streaming_pair, None);
        assert_eq!(session.tab(sibling).unwrap().group, Some(group));

        let target = session.window(moved).unwrap();
        assert_eq!(tab_ids(target), [pinned, peer]);
        assert_eq!(target.active, pinned);
        assert_eq!(target.split, Some(peer));
        assert_eq!(target.streaming_pair, Some([pinned, peer]));
        assert_ne!(target.groups[0].id, group);
        assert_eq!(target.groups[0].name, "Shared");
        assert_eq!(session.tab(peer).unwrap().group, Some(target.groups[0].id));
        assert_eq!(session.tab(peer).unwrap().scroll, 80);
        assert!(session.closed.is_empty());
        assert!(session.closed_windows.is_empty());
    }

    #[test]
    fn organize_and_search_include_local_data_without_merging_distinct_fragments() {
        let mut session = Session::default();
        let wid = session.new_window("https://browser.test/article#first".into());
        let first = session.window(wid).unwrap().active;
        let other = session.new_tab(wid, "https://other.test/".into(), false);
        let second = session.new_tab(wid, "https://browser.test/article#second".into(), false);
        let duplicate = session.duplicate(first).unwrap();
        session.tab_mut(second).unwrap().title = "Setup Guide".into();
        assert_eq!(session.duplicates(wid), [vec![first, duplicate]]);
        assert_eq!(session.organize(wid), 1);
        assert_eq!(session.organize(wid), 0);
        assert_eq!(
            tab_ids(session.window(wid).unwrap()),
            [first, duplicate, second, other]
        );
        assert_eq!(
            session.tab(first).unwrap().group,
            session.tab(second).unwrap().group
        );
        assert_eq!(session.search_tabs("GUIDE browser.test")[0].1.id, second);
    }

    #[test]
    fn site_group_review_applies_only_the_approved_membership() {
        let mut session = Session::default();
        let wid = session.new_window("https://alpha.test/first".into());
        let alpha_first = session.window(wid).unwrap().active;
        let beta_first = session.new_tab(wid, "https://beta.test/first".into(), false);
        let alpha_second = session.new_tab(wid, "http://alpha.test/second".into(), false);
        let beta_second = session.new_tab(wid, "https://beta.test/second".into(), false);

        let before = session.clone();
        let suggestions = session.suggest_site_groups(wid);
        assert_eq!(session, before);
        assert_eq!(suggestions[0].host, "alpha.test");
        assert_eq!(suggestions[0].tabs, [alpha_first, alpha_second]);
        assert_eq!(suggestions[1].tabs, [beta_first, beta_second]);

        let beta_new = session.new_tab(wid, "https://beta.test/new".into(), false);
        assert_eq!(session.apply_site_groups(wid, &suggestions[..1]), 1);
        assert_eq!(session.apply_site_groups(wid, &suggestions[1..]), 0);
        for id in [beta_first, beta_second, beta_new] {
            assert_eq!(session.tab(id).unwrap().group, None);
        }
        let remaining = session.suggest_site_groups(wid);
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].tabs, [beta_first, beta_second, beta_new]);
    }

    #[test]
    fn organize_large_workspace_preserves_selection_and_existing_tab_contexts() {
        let mut session = Session::default();
        let wid = session.new_window("https://site-0.test/pinned".into());
        let pinned = session.window(wid).unwrap().active;
        session.toggle_pin(pinned);
        let manual = session.new_tab(wid, "https://site-0.test/manual".into(), false);
        let manual_group = session.create_group(manual, "Reading".into(), "#395BD9".into());
        let other_workspace = session.new_tab(wid, "https://site-0.test/work".into(), false);
        session.move_to_workspace(other_workspace, "Work".into());

        let mut first = Vec::new();
        let mut second = Vec::new();
        for index in 0..150 {
            first.push(session.new_tab(wid, format!("https://site-{index}.test/first"), false));
        }
        for index in 0..150 {
            second.push(session.new_tab(wid, format!("https://site-{index}.test/second"), false));
        }
        let active = second[90];
        session.select(active);

        assert_eq!(session.organize(wid), 150);
        assert_eq!(session.organize(wid), 0);
        let window = session.window(wid).unwrap();
        assert_eq!(window.active, active);
        assert!(session.tab(pinned).unwrap().pinned);
        assert_eq!(session.tab(pinned).unwrap().group, None);
        assert_eq!(session.tab(manual).unwrap().group, manual_group);
        assert_eq!(session.tab(other_workspace).unwrap().group, None);
        let mut expected = vec![pinned, manual, other_workspace];
        let mut added = HashSet::new();
        for (first, second) in first.into_iter().zip(second) {
            expected.extend([first, second]);
            let group = session.tab(first).unwrap().group.unwrap();
            assert_ne!(Some(group), manual_group);
            assert_eq!(session.tab(second).unwrap().group, Some(group));
            assert!(added.insert(group));
        }
        assert_eq!(tab_ids(window), expected);
    }

    #[test]
    fn normalize_repairs_legacy_ids_without_losing_group_or_selection() {
        let mut session = Session {
            windows: vec![Window {
                id: 1,
                active: 1,
                split: Some(4),
                groups: vec![Group {
                    id: 1,
                    ..Group::default()
                }],
                tabs: vec![
                    Tab {
                        id: 1,
                        group: Some(1),
                        ..Tab::default()
                    },
                    Tab {
                        id: 4,
                        pinned: true,
                        ..Tab::default()
                    },
                    Tab {
                        id: 0,
                        group: Some(100),
                        ..Tab::default()
                    },
                ],
                ..Window::default()
            }],
            ..Session::default()
        };
        session.normalize();
        let window = &session.windows[0];
        assert_eq!(window.tabs[0].id, 4);
        assert_eq!(window.split, Some(4));
        assert_eq!(
            window.active_tab().unwrap().group,
            Some(window.groups[0].id)
        );
        assert_eq!(window.tabs[2].group, None);
        let ids: HashSet<_> = window_ids(window).collect();
        assert_eq!(ids.len(), 5);
        assert!(!ids.contains(&0));
        assert!(!ids.contains(&session.alloc()));
    }

    #[test]
    fn batch_allocation_skips_archives_and_wraps_without_returning_zero() {
        let mut session = Session {
            closed: vec![Tab {
                id: u64::MAX,
                ..Tab::default()
            }],
            windows: vec![Window {
                id: 1,
                ..Window::default()
            }],
            next_id: u64::MAX,
            ..Session::default()
        };
        assert_eq!(session.alloc_many(3), [2, 3, 4]);
        assert_eq!(session.alloc(), 5);
    }

    #[test]
    fn tab_and_window_archives_share_the_row_limit_and_evict_mirrors_together() {
        let mut session = Session::default();
        let old_window = session.new_window("https://old.test/".into());
        let old_tab = session.window(old_window).unwrap().active;
        session.close_tab(old_tab);
        session.closed.push(Tab {
            id: 5,
            ..Tab::default()
        });
        let newer_tabs = (0..CLOSED_BUDGET.tabs - 1)
            .map(|index| Tab {
                id: 7 + index as u64,
                ..Tab::default()
            })
            .collect();
        session.windows.push(Window {
            id: 6,
            tabs: newer_tabs,
            ..Window::default()
        });

        session.close_window(6);
        assert_eq!(session.closed[0].id, 5);
        assert_eq!(session.closed.len(), 1);
        assert_eq!(session.closed_windows[0].id, 6);
        assert_eq!(session.closed_windows.len(), 1);
        assert_eq!(
            session.closed.len() + session.closed_windows[0].tabs.len(),
            CLOSED_BUDGET.tabs
        );
    }

    #[test]
    fn archive_limit_keeps_newer_tabs_before_an_older_window() {
        let mut session = Session::default();
        let active = session.new_window("https://active.test/".into());
        let old = session.new_window("https://old-window.test/".into());
        let old_members = session.alloc_many(CLOSED_BUDGET.tabs - 2);
        session
            .window_mut(old)
            .unwrap()
            .tabs
            .extend(old_members.into_iter().map(|id| Tab {
                id,
                ..Tab::default()
            }));
        session.close_window(old);
        let first = session.new_tab(active, "https://first.test/".into(), false);
        let second = session.new_tab(active, "https://second.test/".into(), false);
        session.close_tab(first);
        session.close_tab(second);

        assert!(session.closed_windows.is_empty());
        assert_eq!(session.reopen_recent(active), Some(second));
        assert_eq!(session.reopen_recent(active), Some(first));
    }

    #[test]
    fn closed_tabs_release_capacity_after_credential_redaction() {
        let mut session = Session::default();
        let wid = session.new_window("https://home.test/".into());
        let id = session.new_tab(
            wid,
            "https://example.test/?access_token=secret".into(),
            true,
        );
        let tab = session.tab_mut(id).unwrap();
        tab.title = "Signed in".into();
        tab.title.reserve(65_536);
        tab.workspace.reserve(65_536);

        session.close_tab(id);
        let archived = session.closed.last().unwrap();
        assert_eq!(archived.url, "https://example.test/");
        assert!(archived.title.is_empty());
        assert_eq!(archived.title.capacity(), 0);
        assert_eq!(archived.workspace.capacity(), 0);
        assert_eq!(session.reopen(wid), Some(id));
    }

    #[test]
    fn trimming_closed_windows_compacts_records_without_changing_contents() {
        let mut session = Session::default();
        let wid = session.new_window("https://example.test/".into());
        let id = session.window(wid).unwrap().active;
        session
            .create_group(id, "Example".into(), "#4270ad".into())
            .unwrap();
        let window = session.window_mut(wid).unwrap();
        window.groups[0].name.reserve(65_536);
        window.tabs.reserve(4_096);
        window.tabs[0].url.reserve(65_536);
        session.closed_windows.append(&mut session.windows);

        let expected = session.closed_windows[0].clone();
        session.trim_closed();
        let archived = &session.closed_windows[0];
        assert_eq!(*archived, expected);
        assert!(archived.tabs.capacity() < 4_096);
        assert!(archived.tabs[0].url.capacity() < 65_536);
        assert!(archived.groups[0].name.capacity() < 65_536);
    }

    #[test]
    fn normalization_and_window_close_enforce_the_byte_budget() {
        let title = "\u{0001}".repeat(CLOSED_BUDGET.bytes / 12);
        let mut session = Session {
            closed: vec![
                Tab {
                    id: 1,
                    title: title.clone(),
                    ..Tab::default()
                },
                Tab {
                    id: 2,
                    title,
                    ..Tab::default()
                },
            ],
            ..Session::default()
        };
        session.normalize();
        assert_eq!(session.closed.len(), 1);
        assert_eq!(session.closed[0].id, 2);

        let wid = session.new_window("https://new.test/".into());
        let tab = session.window(wid).unwrap().active;
        session
            .create_group(tab, "X".repeat(CLOSED_BUDGET.bytes / 6), String::new())
            .unwrap();
        session.close_window(wid);
        assert!(session.closed_windows.is_empty());
        assert_eq!(session.closed[0].id, 2);
    }

    #[test]
    fn bulk_close_skips_oversized_rows_without_reordering_prior_history() {
        let mut session = Session::default();
        let wid = session.new_window("start".into());
        let keep = session.window(wid).unwrap().active;
        let old = session.new_tab(wid, "old".into(), false);
        session.close_tab(old);
        let first = session.new_tab(wid, "first".into(), false);
        session.new_tab(wid, "x".repeat(CLOSED_BUDGET.bytes / 6), true);
        let last = session.new_tab(wid, "last".into(), false);
        session.close_right(keep);
        assert_eq!(session.window(wid).unwrap().active, keep);
        assert_eq!(session.reopen(wid), Some(first));
        assert_eq!(session.reopen(wid), Some(last));
        assert_eq!(session.reopen(wid), Some(old));
        assert_eq!(session.reopen(wid), None);
    }

    #[test]
    fn large_bulk_close_preserves_selection_and_nearest_reopen_order() {
        let tab_count = CLOSED_BUDGET.tabs + 500;
        let tabs = (2..=tab_count as u64 + 1)
            .map(|id| Tab {
                id,
                ..Tab::default()
            })
            .collect();
        let mut session = Session {
            windows: vec![Window {
                id: 1,
                tabs,
                active: tab_count as u64 + 1,
                split: Some(3),
                ..Window::default()
            }],
            ..Session::default()
        };

        session.close_right(2);
        assert_eq!(session.window(1).unwrap().active, 2);
        assert_eq!(session.window(1).unwrap().split, None);
        assert_eq!(session.closed.len(), CLOSED_BUDGET.tabs);
        assert_eq!(session.reopen(1), Some(3));
        assert_eq!(session.reopen(1), Some(4));
    }
}
