use crate::privacy;
use model::{
    BookmarkBarKey, ClosedGroupLocation, Group, Link, SavedGroup, Settings, State, Tab, Window,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

mod links;
mod tabs;
use links::LinkPages;
use tabs::TabPages;

use std::collections::HashMap;

pub(crate) type Key = (i64, i64, i64);

const SETTINGS: i64 = 0;
const NEXT_ID: i64 = 1;
const INVENTORY: i64 = 2;
const WINDOWS: i64 = 3;
const TABS: i64 = 4;
const GROUPS: i64 = 5;
const CLOSED_TABS: i64 = 6;
const CLOSED_WINDOWS: i64 = 7;
const CLOSED_WINDOW_TABS: i64 = 8;
const CLOSED_WINDOW_GROUPS: i64 = 9;
const BOOKMARKS: i64 = 10;
const HISTORY: i64 = 11;
const BOOKMARK_FOLDERS: i64 = 12;
pub(crate) const BOOKMARK_BAR_ORDER: i64 = 13;
pub(crate) const SAVED_GROUPS: i64 = 14;
pub(crate) const SAVED_GROUP_TABS: i64 = 15;

// Keep a single committed, typed snapshot instead of a tree of JSON strings. A queued
// snapshot is complete even if an earlier save is coalesced, fails or commits meanwhile.
const PAGE: usize = 64;

struct Pages<T>(Vec<Arc<[T]>>);

impl<T: Clone + PartialEq> Pages<T> {
    fn capture(items: &[T], previous: Option<&Self>) -> Self {
        Self(
            items
                .chunks(PAGE)
                .enumerate()
                .map(|(index, chunk)| {
                    previous
                        .and_then(|old| old.0.get(index))
                        .filter(|page| page.as_ref() == chunk)
                        .map_or_else(|| Arc::from(chunk), Arc::clone)
                })
                .collect(),
        )
    }
}

impl<T: Serialize> Serialize for Pages<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.iter().flat_map(|page| page.iter()))
    }
}

// The serialized shape remains model::State for v1 backups and import checkpoints.
#[derive(Serialize)]
pub(crate) struct Snapshot {
    settings: Arc<Settings>,
    session: SessionSnapshot,
    bookmarks: LinkPages,
    history: LinkPages,
    inventory: Arc<Vec<String>>,
    bookmark_folders: Pages<String>,
    bookmark_bar_order: Pages<BookmarkBarKey>,
}

#[derive(Serialize)]
struct SessionSnapshot {
    next_id: u64,
    windows: Vec<WindowSnapshot>,
    closed_windows: Vec<WindowSnapshot>,
    closed: TabPages,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    saved_groups: Vec<SavedGroupSnapshot>,
}

#[derive(Serialize)]
struct SavedGroupSnapshot {
    #[serde(flatten)]
    header: SavedGroupHeader,
    tabs: TabPages,
}

#[derive(Serialize, Deserialize, PartialEq)]
struct SavedGroupHeader {
    source_group: u64,
    name: String,
    color: String,
    active: usize,
}

#[derive(Serialize)]
struct WindowSnapshot {
    #[serde(flatten)]
    header: WindowHeader,
    tabs: TabPages,
    groups: Pages<Group>,
}

#[derive(Serialize, Deserialize, PartialEq)]
struct WindowHeader {
    id: u64,
    active: u64,
    workspace: String,
    split: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    streaming_pair: Option<[u64; 2]>,
    bounds: Option<[i32; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    side_panel: Option<model::SidePanelSection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    closed_order: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    closed_group: Option<ClosedGroupLocation>,
}

impl Snapshot {
    pub(crate) fn capture(state: &State, previous: Option<&Self>) -> Self {
        let session = &state.session;
        let old_windows = previous.map_or(&[][..], |s| s.session.windows.as_slice());
        let old_closed = previous.map_or(&[][..], |s| s.session.closed_windows.as_slice());
        let mut old_by_id = None;
        Self {
            settings: previous
                .map(|saved| &saved.settings)
                .filter(|settings| settings.as_ref() == &state.settings)
                .map_or_else(|| Arc::new(state.settings.clone()), Arc::clone),
            session: SessionSnapshot {
                next_id: session.next_id,
                windows: capture_windows(&session.windows, old_windows, old_closed, &mut old_by_id),
                closed_windows: capture_windows(
                    &session.closed_windows,
                    old_closed,
                    old_windows,
                    &mut old_by_id,
                ),
                closed: TabPages::capture(&session.closed, previous.map(|s| &s.session.closed)),
                saved_groups: session
                    .saved_groups
                    .iter()
                    .enumerate()
                    .map(|(index, group)| {
                        let old = previous.and_then(|s| s.session.saved_groups.get(index));
                        SavedGroupSnapshot {
                            header: SavedGroupHeader {
                                source_group: group.source_group,
                                name: group.name.clone(),
                                color: group.color.clone(),
                                active: group.active,
                            },
                            tabs: TabPages::capture(&group.tabs, old.map(|old| &old.tabs)),
                        }
                    })
                    .collect(),
            },
            bookmarks: LinkPages::capture(&state.bookmarks, previous.map(|s| &s.bookmarks)),
            history: LinkPages::capture(&state.history, previous.map(|s| &s.history)),
            inventory: previous
                .map(|saved| &saved.inventory)
                .filter(|inventory| inventory.as_ref() == &state.inventory)
                .map_or_else(|| Arc::new(state.inventory.clone()), Arc::clone),
            bookmark_folders: Pages::capture(
                &state.bookmark_folders,
                previous.map(|s| &s.bookmark_folders),
            ),
            bookmark_bar_order: Pages::capture(
                &state.bookmark_bar_order,
                previous.map(|s| &s.bookmark_bar_order),
            ),
        }
    }

    pub(crate) fn redact(&mut self) {
        if model::navigation::credentials::needs_review(&self.settings.home) {
            let mut home = self.settings.home.clone();
            if privacy::redact_url(&mut home) {
                Arc::make_mut(&mut self.settings).home = home;
            }
        }
        self.bookmarks.redact();
        self.history.redact();
        // The order uses URL identity. Drop a key when its URL must be redacted.
        if self
            .bookmark_bar_order
            .0
            .iter()
            .flat_map(|page| page.iter())
            .any(|key| !privacy::safe_bookmark_bar_key(key))
        {
            let safe: Vec<_> = self
                .bookmark_bar_order
                .0
                .iter()
                .flat_map(|page| page.iter())
                .filter(|key| privacy::safe_bookmark_bar_key(key))
                .cloned()
                .collect();
            self.bookmark_bar_order = Pages::capture(&safe, Some(&self.bookmark_bar_order));
        }
        let mut scratch = Tab::default();
        self.session.closed.redact(&mut scratch);
        for group in &mut self.session.saved_groups {
            group.tabs.redact(&mut scratch);
        }
        for window in self
            .session
            .windows
            .iter_mut()
            .chain(&mut self.session.closed_windows)
        {
            window.tabs.redact(&mut scratch);
        }
    }

    pub(crate) fn validate_zoom(&self) -> Result<(), String> {
        if !self.settings.default_zoom.is_finite()
            || self.settings.zoom.values().any(|value| !value.is_finite())
        {
            return Err("Session contains a non-finite zoom value".into());
        }
        Ok(())
    }

    pub(crate) fn changes(
        &self,
        old: Option<&Self>,
        mut write: impl FnMut(Key, Option<&str>) -> Result<(), String>,
    ) -> Result<bool, String> {
        self.validate_zoom()?;
        let mut changes = Changes {
            write: &mut write,
            changed: false,
        };
        changes.shared_item((SETTINGS, 0, 0), &self.settings, old.map(|s| &s.settings))?;
        changes.item(
            (NEXT_ID, 0, 0),
            &self.session.next_id,
            old.map(|s| &s.session.next_id),
        )?;
        changes.shared_item(
            (INVENTORY, 0, 0),
            &self.inventory,
            old.map(|s| &s.inventory),
        )?;
        changes.windows(
            [WINDOWS, TABS, GROUPS],
            &self.session.windows,
            old.map(|s| s.session.windows.as_slice())
                .unwrap_or_default(),
        )?;
        changes.windows(
            [CLOSED_WINDOWS, CLOSED_WINDOW_TABS, CLOSED_WINDOW_GROUPS],
            &self.session.closed_windows,
            old.map(|s| s.session.closed_windows.as_slice())
                .unwrap_or_default(),
        )?;
        changes.tabs(
            CLOSED_TABS,
            0,
            &self.session.closed,
            old.map(|s| &s.session.closed),
        )?;
        changes.links(BOOKMARKS, &self.bookmarks, old.map(|s| &s.bookmarks))?;
        changes.links(HISTORY, &self.history, old.map(|s| &s.history))?;
        changes.pages(
            BOOKMARK_FOLDERS,
            0,
            &self.bookmark_folders,
            old.map(|s| &s.bookmark_folders),
        )?;
        changes.pages(
            BOOKMARK_BAR_ORDER,
            0,
            &self.bookmark_bar_order,
            old.map(|s| &s.bookmark_bar_order),
        )?;
        let old_groups = old.map_or(&[][..], |s| s.session.saved_groups.as_slice());
        for (index, group) in self.session.saved_groups.iter().enumerate() {
            let position = index as i64;
            let previous = old_groups.get(index);
            changes.item(
                (SAVED_GROUPS, 0, position),
                &group.header,
                previous.map(|old| &old.header),
            )?;
            changes.tabs(
                SAVED_GROUP_TABS,
                position,
                &group.tabs,
                previous.map(|old| &old.tabs),
            )?;
        }
        let remaining = self.session.saved_groups.len();
        if old_groups.len() > remaining {
            changes.write((SAVED_GROUPS, 0, remaining as i64), None)?;
            for index in remaining..old_groups.len() {
                changes.write((SAVED_GROUP_TABS, index as i64, 0), None)?;
            }
        }
        Ok(changes.changed)
    }
}

fn capture_windows<'a>(
    windows: &[Window],
    previous: &'a [WindowSnapshot],
    other_stack: &'a [WindowSnapshot],
    previous_by_id: &mut Option<HashMap<u64, &'a WindowSnapshot>>,
) -> Vec<WindowSnapshot> {
    windows
        .iter()
        .enumerate()
        .map(|(index, window)| {
            let old = previous
                .get(index)
                .filter(|old| old.header.id == window.id)
                .or_else(|| {
                    // A close or reopen can shift many windows and move one across
                    // stacks. Index lazily so a routine save with stable
                    // positions needs no lookup table.
                    previous_by_id
                        .get_or_insert_with(|| {
                            previous
                                .iter()
                                .chain(other_stack)
                                .map(|old| (old.header.id, old))
                                .collect()
                        })
                        .get(&window.id)
                        .copied()
                });
            WindowSnapshot {
                header: WindowHeader {
                    id: window.id,
                    active: window.active,
                    workspace: window.workspace.clone(),
                    split: window.split,
                    streaming_pair: window.streaming_pair,
                    bounds: window.bounds,
                    side_panel: window.side_panel,
                    closed_order: window.closed_order,
                    closed_group: window.closed_group,
                },
                tabs: TabPages::capture(&window.tabs, old.map(|old| &old.tabs)),
                groups: Pages::capture(&window.groups, old.map(|old| &old.groups)),
            }
        })
        .collect()
}

type WriteChange<'a> = dyn FnMut(Key, Option<&str>) -> Result<(), String> + 'a;

struct Changes<'a> {
    write: &'a mut WriteChange<'a>,
    changed: bool,
}

impl Changes<'_> {
    // A missing payload removes this position and the remainder of the same kind and owner.
    fn write(&mut self, key: Key, payload: Option<&str>) -> Result<(), String> {
        (self.write)(key, payload)?;
        self.changed = true;
        Ok(())
    }

    fn item<T: Serialize + PartialEq>(
        &mut self,
        key: Key,
        value: &T,
        old: Option<&T>,
    ) -> Result<(), String> {
        if old != Some(value) {
            self.write(key, Some(&json(value)?))?;
        }
        Ok(())
    }

    fn shared_item<T: Serialize + PartialEq>(
        &mut self,
        key: Key,
        value: &Arc<T>,
        old: Option<&Arc<T>>,
    ) -> Result<(), String> {
        if old.is_some_and(|old| Arc::ptr_eq(value, old)) {
            return Ok(());
        }
        self.item(key, value.as_ref(), old.map(Arc::as_ref))
    }

    fn windows(
        &mut self,
        [headers, tabs, groups]: [i64; 3],
        windows: &[WindowSnapshot],
        old: &[WindowSnapshot],
    ) -> Result<(), String> {
        for (index, window) in windows.iter().enumerate() {
            let position = index as i64;
            let previous = old.get(index);
            self.item(
                (headers, 0, position),
                &window.header,
                previous.map(|w| &w.header),
            )?;
            self.tabs(tabs, position, &window.tabs, previous.map(|w| &w.tabs))?;
            self.pages(
                groups,
                position,
                &window.groups,
                previous.map(|w| &w.groups),
            )?;
        }
        if old.len() > windows.len() {
            self.write((headers, 0, windows.len() as i64), None)?;
            for index in windows.len()..old.len() {
                self.write((tabs, index as i64, 0), None)?;
                self.write((groups, index as i64, 0), None)?;
            }
        }
        Ok(())
    }

    fn pages<T: Serialize + PartialEq>(
        &mut self,
        kind: i64,
        owner: i64,
        items: &Pages<T>,
        previous: Option<&Pages<T>>,
    ) -> Result<(), String> {
        let old = previous.map(|pages| pages.0.as_slice()).unwrap_or_default();
        for (index, page) in items.0.iter().enumerate() {
            let before = old.get(index);
            if before.is_some_and(|prior| Arc::ptr_eq(prior, page)) {
                continue;
            }
            self.items(
                kind,
                owner,
                index * PAGE,
                page,
                before.map(AsRef::as_ref).unwrap_or_default(),
            )?;
        }
        if old.len() > items.0.len() && items.0.last().is_none_or(|last| last.len() == PAGE) {
            self.write((kind, owner, (items.0.len() * PAGE) as i64), None)?;
        }
        Ok(())
    }

    fn items<T: Serialize + PartialEq>(
        &mut self,
        kind: i64,
        owner: i64,
        offset: usize,
        items: &[T],
        old: &[T],
    ) -> Result<(), String> {
        for (index, item) in items.iter().enumerate() {
            self.item((kind, owner, (offset + index) as i64), item, old.get(index))?;
        }
        if old.len() > items.len() {
            self.write((kind, owner, (offset + items.len()) as i64), None)?;
        }
        Ok(())
    }
}

// SQLite returns rows in primary-key order. Decode one borrowed payload at a time,
// requiring the three singleton records before any window or collection entries.
#[derive(Default)]
pub(crate) struct Decoder {
    state: State,
    singletons: i64,
}

impl Decoder {
    pub(crate) fn record(
        &mut self,
        (kind, owner, position): Key,
        payload: &str,
    ) -> Result<(), String> {
        let state = &mut self.state;
        if self.singletons < 3 {
            if (kind, owner, position) != (self.singletons, 0, 0) {
                return Err("Missing session record".into());
            }
            match kind {
                SETTINGS => state.settings = parse(payload)?,
                NEXT_ID => state.session.next_id = parse(payload)?,
                INVENTORY => state.inventory = parse(payload)?,
                _ => return Err("Unrecognized session record".into()),
            }
            self.singletons += 1;
            return Ok(());
        }
        match kind {
            WINDOWS if owner == 0 => push_window(&mut state.session.windows, position, payload)?,
            CLOSED_WINDOWS if owner == 0 => {
                push_window(&mut state.session.closed_windows, position, payload)?;
            }
            TABS | GROUPS => {
                add_to_window(&mut state.session.windows, kind, owner, position, payload)?
            }
            CLOSED_WINDOW_TABS | CLOSED_WINDOW_GROUPS => {
                add_to_window(
                    &mut state.session.closed_windows,
                    kind,
                    owner,
                    position,
                    payload,
                )?;
            }
            CLOSED_TABS if owner == 0 => {
                push(&mut state.session.closed, position, parse(payload)?)?
            }
            BOOKMARKS if owner == 0 => push(&mut state.bookmarks, position, parse(payload)?)?,
            HISTORY if owner == 0 => push(&mut state.history, position, parse(payload)?)?,
            BOOKMARK_FOLDERS if owner == 0 => {
                push(&mut state.bookmark_folders, position, parse(payload)?)?
            }
            SAVED_GROUPS if owner == 0 => {
                let header: SavedGroupHeader = parse(payload)?;
                push(
                    &mut state.session.saved_groups,
                    position,
                    SavedGroup {
                        source_group: header.source_group,
                        name: header.name,
                        color: header.color,
                        active: header.active,
                        tabs: Vec::new(),
                    },
                )?;
            }
            SAVED_GROUP_TABS => {
                let group = state
                    .session
                    .saved_groups
                    .get_mut(owner as usize)
                    .ok_or("Missing saved group for tab record")?;
                push(&mut group.tabs, position, parse(payload)?)?;
            }
            BOOKMARK_BAR_ORDER if owner == 0 => {
                push(&mut state.bookmark_bar_order, position, parse(payload)?)?
            }
            _ => return Err("Unrecognized session record".into()),
        }
        Ok(())
    }

    pub(crate) fn finish(mut self) -> Result<Option<State>, String> {
        match self.singletons {
            0 => Ok(None),
            3 => {
                self.state.history.shrink_to_fit();
                Ok(Some(self.state))
            }
            _ => Err("Missing session record".into()),
        }
    }
}

fn push_window(windows: &mut Vec<Window>, position: i64, payload: &str) -> Result<(), String> {
    let header: WindowHeader = parse(payload)?;
    let window = Window {
        id: header.id,
        active: header.active,
        workspace: header.workspace,
        split: header.split,
        streaming_pair: header.streaming_pair,
        bounds: header.bounds,
        side_panel: header.side_panel,
        closed_order: header.closed_order,
        closed_group: header.closed_group,
        tabs: Vec::new(),
        groups: Vec::new(),
    };
    push(windows, position, window)
}

fn add_to_window(
    windows: &mut [Window],
    kind: i64,
    owner: i64,
    position: i64,
    payload: &str,
) -> Result<(), String> {
    let owner = usize::try_from(owner).map_err(|_| "Invalid session window index")?;
    let window = windows.get_mut(owner).ok_or("Missing session window")?;
    match kind {
        TABS | CLOSED_WINDOW_TABS => push(&mut window.tabs, position, parse::<Tab>(payload)?),
        GROUPS | CLOSED_WINDOW_GROUPS => {
            push(&mut window.groups, position, parse::<Group>(payload)?)
        }
        _ => Err("Unrecognized window record".into()),
    }
}

fn push<T>(items: &mut Vec<T>, position: i64, item: T) -> Result<(), String> {
    if position != items.len() as i64 {
        return Err("Invalid session record order".into());
    }
    items.push(item);
    Ok(())
}

pub(crate) fn json<T: Serialize>(value: &T) -> Result<String, String> {
    serde_json::to_string(value).map_err(|_| "Cannot serialize session record".into())
}

pub(crate) fn parse<T: serde::de::DeserializeOwned>(value: &str) -> Result<T, String> {
    serde_json::from_str(value).map_err(|_| "Cannot read session record".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changed_keys(next: &Snapshot, old: &Snapshot) -> (Vec<Key>, Vec<Key>) {
        let mut updates = Vec::new();
        let mut truncations = Vec::new();
        let changed = next
            .changes(Some(old), |key, payload| {
                if payload.is_some() {
                    updates.push(key);
                } else {
                    truncations.push(key);
                }
                Ok(())
            })
            .unwrap();
        assert_eq!(changed, !(updates.is_empty() && truncations.is_empty()));
        (updates, truncations)
    }

    #[test]
    fn packed_links_preserve_boundaries_redaction_and_partial_tail_deletes() {
        let mut state = State {
            history: (0..(PAGE * 2 + 1))
                .map(|i| Link {
                    url: format!("https://example.invalid/{i}"),
                    title: format!("記事\0{i}"),
                    folder: "📂".into(),
                    timestamp: i as i64,
                })
                .collect(),
            ..Default::default()
        };
        state.history[1].url.push_str("?token=private");
        state.bookmarks = state.history[..3].to_vec();
        let loaded = Snapshot::capture(&state, None);
        let mut saved = Snapshot::capture(&state, Some(&loaded));
        saved.redact();
        let (updates, _) = changed_keys(&saved, &loaded);
        assert_eq!(updates.len(), 2);
        let decoded: State = parse(&json(&saved).unwrap()).unwrap();
        privacy::redact_link(&mut state.history[1]);
        privacy::redact_link(&mut state.bookmarks[1]);
        assert_eq!(decoded.history, state.history);
        assert_eq!(decoded.bookmarks, state.bookmarks);

        state.history.truncate(PAGE - 1);
        let next = Snapshot::capture(&state, Some(&saved));
        let (updates, truncations) = changed_keys(&next, &saved);
        assert!(updates.is_empty());
        assert_eq!(truncations, [(HISTORY, 0, PAGE as i64 - 1)]);
    }

    #[test]
    fn closing_a_window_reuses_pages_across_archive_and_live_positions() {
        let mut state = State::default();
        let first = state.session.new_window("https://first.invalid/".into());
        let second = state.session.new_window("https://second.invalid/".into());
        let before = Snapshot::capture(&state, None);

        state.session.close_window(first);
        let after = Snapshot::capture(&state, Some(&before));
        assert_eq!(after.session.closed_windows[0].header.id, first);
        assert_eq!(after.session.windows[0].header.id, second);
        assert!(Arc::ptr_eq(
            &after.session.closed_windows[0].tabs.0[0].items,
            &before.session.windows[0].tabs.0[0].items,
        ));
        assert!(Arc::ptr_eq(
            &after.session.windows[0].tabs.0[0].items,
            &before.session.windows[1].tabs.0[0].items,
        ));
        let (updates, _) = changed_keys(&after, &before);
        assert!(updates.contains(&(TABS, 0, 0)));
        assert!(updates.contains(&(CLOSED_WINDOW_TABS, 0, 0)));
    }

    #[test]
    fn sparse_save_reuses_unchanged_pages_and_encodes_only_changed_records() {
        let mut state = State {
            history: (0..100_000)
                .map(|timestamp| Link {
                    timestamp,
                    url: format!("https://example.invalid/{timestamp}"),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        state.session.windows.push(Window {
            tabs: (0..1024)
                .map(|id| Tab {
                    id,
                    title: format!("Page {id}"),
                    sleeping: true,
                    discarded: true,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        });
        let mut original = Snapshot::capture(&state, None);
        original.redact();
        state.history[99_999].title = "Edited".into();
        state.session.windows[0].tabs[64].scroll = 91;
        let mut next = Snapshot::capture(&state, Some(&original));
        next.redact();
        let shared_history = original
            .history
            .0
            .iter()
            .zip(&next.history.0)
            .filter(|(a, b)| Arc::ptr_eq(&a.items, &b.items))
            .count();
        assert_eq!(shared_history, original.history.0.len() - 1);
        let shared_tabs = original.session.windows[0]
            .tabs
            .0
            .iter()
            .zip(&next.session.windows[0].tabs.0)
            .filter(|(a, b)| Arc::ptr_eq(&a.items, &b.items))
            .count();
        assert_eq!(shared_tabs, original.session.windows[0].tabs.0.len() - 1);
        let (updates, truncations) = changed_keys(&next, &original);
        assert_eq!(updates, [(TABS, 0, 64), (HISTORY, 0, 99_999)]);
        assert!(truncations.is_empty());
        let unchanged = Snapshot::capture(&state, Some(&next));
        assert!(!unchanged
            .changes(Some(&next), |_, _| panic!("unexpected write"))
            .unwrap());
    }
}
