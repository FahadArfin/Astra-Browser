use crate::privacy;
use model::{Group, Link, Settings, State, Tab, Window};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

mod links;
use links::LinkPages;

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

// Keep a single committed, typed snapshot instead of a tree of JSON strings. A queued
// snapshot is complete even if an earlier save is coalesced, fails or commits meanwhile.
const PAGE: usize = 64;

struct Page<T> {
    items: Arc<[T]>,
    redacted: bool,
}

struct Pages<T>(Vec<Page<T>>);

impl<T: Clone> Pages<T> {
    fn capture(items: &[T], previous: Option<&Self>, same: fn(&T, &T) -> bool) -> Self {
        Self(
            items
                .chunks(PAGE)
                .enumerate()
                .map(|(index, chunk)| {
                    if let Some(page) = previous.and_then(|old| old.0.get(index)).filter(|page| {
                        page.items.len() == chunk.len()
                            && page.items.iter().zip(chunk).all(|(a, b)| same(a, b))
                    }) {
                        Page {
                            items: Arc::clone(&page.items),
                            redacted: page.redacted,
                        }
                    } else {
                        Page {
                            items: Arc::from(chunk),
                            redacted: false,
                        }
                    }
                })
                .collect(),
        )
    }

    fn redact(&mut self, url: fn(&T) -> &str, redact: fn(&mut T)) {
        for page in &mut self.0 {
            if page.redacted {
                continue;
            }
            // A page can be shared with a disk snapshot or an import undo
            // point. Skip a copy only when the URL needs no redaction.
            // Volatile flags are omitted from both serialized forms.
            if Arc::strong_count(&page.items) == 1
                || page
                    .items
                    .iter()
                    .any(|item| privacy::needs_review(url(item)))
            {
                Arc::make_mut(&mut page.items).iter_mut().for_each(redact);
            }
            page.redacted = true;
        }
    }
}

// Sleeping and loading are volatile. A window of sleeping tabs should share every
// unchanged page even though the persisted form resets those flags.
fn same_tab(a: &Tab, b: &Tab) -> bool {
    a.id == b.id
        && a.url == b.url
        && a.title == b.title
        && a.pinned == b.pinned
        && a.muted == b.muted
        && a.keep_awake == b.keep_awake
        && a.group == b.group
        && a.workspace == b.workspace
        && a.scroll == b.scroll
}

impl<T: Serialize> Serialize for Pages<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.iter().flat_map(|page| page.items.iter()))
    }
}

// The serialized shape remains model::State for v1 backups and import checkpoints.
#[derive(Serialize)]
pub(crate) struct Snapshot {
    settings: Settings,
    session: SessionSnapshot,
    bookmarks: LinkPages,
    history: LinkPages,
    inventory: Vec<String>,
    bookmark_folders: Pages<String>,
}

#[derive(Serialize)]
struct SessionSnapshot {
    next_id: u64,
    windows: Vec<WindowSnapshot>,
    closed_windows: Vec<WindowSnapshot>,
    closed: Pages<Tab>,
}

#[derive(Serialize)]
struct WindowSnapshot {
    #[serde(flatten)]
    header: WindowHeader,
    tabs: Pages<Tab>,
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
}

impl Snapshot {
    pub(crate) fn capture(state: &State, previous: Option<&Self>) -> Self {
        let session = &state.session;
        Self {
            settings: state.settings.clone(),
            session: SessionSnapshot {
                next_id: session.next_id,
                windows: capture_windows(
                    &session.windows,
                    previous.map(|s| s.session.windows.as_slice()),
                ),
                closed_windows: capture_windows(
                    &session.closed_windows,
                    previous.map(|s| s.session.closed_windows.as_slice()),
                ),
                closed: Pages::capture(
                    &session.closed,
                    previous.map(|s| &s.session.closed),
                    same_tab,
                ),
            },
            bookmarks: LinkPages::capture(&state.bookmarks, previous.map(|s| &s.bookmarks)),
            history: LinkPages::capture(&state.history, previous.map(|s| &s.history)),
            inventory: state.inventory.clone(),
            bookmark_folders: Pages::capture(
                &state.bookmark_folders,
                previous.map(|s| &s.bookmark_folders),
                String::eq,
            ),
        }
    }

    pub(crate) fn redact(&mut self) {
        privacy::redact_url(&mut self.settings.home);
        self.bookmarks.redact();
        self.history.redact();
        self.session
            .closed
            .redact(|tab| &tab.url, privacy::redact_tab);
        for window in self
            .session
            .windows
            .iter_mut()
            .chain(&mut self.session.closed_windows)
        {
            window.tabs.redact(|tab| &tab.url, privacy::redact_tab);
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

    pub(crate) fn changes(&self, old: Option<&Self>) -> Result<Changes, String> {
        self.validate_zoom()?;
        let mut changes = Changes::default();
        changes.item((SETTINGS, 0, 0), &self.settings, old.map(|s| &s.settings))?;
        changes.item(
            (NEXT_ID, 0, 0),
            &self.session.next_id,
            old.map(|s| &s.session.next_id),
        )?;
        changes.item(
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
        changes.pages(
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
        Ok(changes)
    }
}

fn capture_windows(windows: &[Window], previous: Option<&[WindowSnapshot]>) -> Vec<WindowSnapshot> {
    windows
        .iter()
        .enumerate()
        .map(|(index, window)| WindowSnapshot {
            header: WindowHeader {
                id: window.id,
                active: window.active,
                workspace: window.workspace.clone(),
                split: window.split,
                streaming_pair: window.streaming_pair,
                bounds: window.bounds,
            },
            tabs: Pages::capture(
                &window.tabs,
                previous.and_then(|old| old.get(index)).map(|w| &w.tabs),
                same_tab,
            ),
            groups: Pages::capture(
                &window.groups,
                previous.and_then(|old| old.get(index)).map(|w| &w.groups),
                Group::eq,
            ),
        })
        .collect()
}

#[derive(Default)]
pub(crate) struct Changes {
    pub(crate) updates: Vec<(Key, String)>,
    // Each key removes that position and the remainder of the same kind and owner.
    pub(crate) truncations: Vec<Key>,
}

impl Changes {
    pub(crate) fn is_empty(&self) -> bool {
        self.updates.is_empty() && self.truncations.is_empty()
    }

    fn item<T: Serialize + PartialEq>(
        &mut self,
        key: Key,
        value: &T,
        old: Option<&T>,
    ) -> Result<(), String> {
        if old != Some(value) {
            self.updates.push((key, json(value)?));
        }
        Ok(())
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
            self.pages(tabs, position, &window.tabs, previous.map(|w| &w.tabs))?;
            self.pages(
                groups,
                position,
                &window.groups,
                previous.map(|w| &w.groups),
            )?;
        }
        if old.len() > windows.len() {
            self.truncations.push((headers, 0, windows.len() as i64));
            for index in windows.len()..old.len() {
                self.truncations.push((tabs, index as i64, 0));
                self.truncations.push((groups, index as i64, 0));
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
            if before.is_some_and(|prior| Arc::ptr_eq(&prior.items, &page.items)) {
                continue;
            }
            self.items(
                kind,
                owner,
                index * PAGE,
                &page.items,
                before.map(|p| p.items.as_ref()).unwrap_or_default(),
            )?;
        }
        if old.len() > items.0.len() && items.0.last().is_none_or(|last| last.items.len() == PAGE) {
            self.truncations
                .push((kind, owner, (items.0.len() * PAGE) as i64));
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
            self.truncations
                .push((kind, owner, (offset + items.len()) as i64));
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
            _ => return Err("Unrecognized session record".into()),
        }
        Ok(())
    }

    pub(crate) fn finish(self) -> Result<Option<State>, String> {
        match self.singletons {
            0 => Ok(None),
            3 => Ok(Some(self.state)),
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
        let changes = saved.changes(Some(&loaded)).unwrap();
        assert_eq!(changes.updates.len(), 2);
        let decoded: State = parse(&json(&saved).unwrap()).unwrap();
        privacy::redact_link(&mut state.history[1]);
        privacy::redact_link(&mut state.bookmarks[1]);
        assert_eq!(decoded.history, state.history);
        assert_eq!(decoded.bookmarks, state.bookmarks);

        state.history.truncate(PAGE - 1);
        let next = Snapshot::capture(&state, Some(&saved));
        let changes = next.changes(Some(&saved)).unwrap();
        assert!(changes.updates.is_empty());
        assert_eq!(changes.truncations, [(HISTORY, 0, PAGE as i64 - 1)]);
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
        let changes = next.changes(Some(&original)).unwrap();
        assert_eq!(changes.updates.len(), 2);
        assert_eq!(changes.updates[0].0, (TABS, 0, 64));
        assert_eq!(changes.updates[1].0, (HISTORY, 0, 99_999));
        assert!(changes.truncations.is_empty());
        assert!(Snapshot::capture(&state, Some(&next))
            .changes(Some(&next))
            .unwrap()
            .is_empty());
    }
}
