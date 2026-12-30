use crate::{
    frame::bookmark_bar::{root_entries, Item},
    import_adapter::{bookmark_folder_path, bookmark_path},
};
use model::{BookmarkBarKey, State};
use std::collections::HashMap;

pub(crate) enum Destination {
    Beside { anchor: BookmarkBarKey, after: bool },
    Folder(String),
}

pub(crate) fn key(state: &State, item: &Item) -> Option<BookmarkBarKey> {
    Some(match item {
        Item::Link(index) => {
            let link = state.bookmarks.get(*index)?;
            BookmarkBarKey::Link {
                folder: link.folder.clone(),
                url: link.url.clone(),
            }
        }
        Item::Folder(path) => BookmarkBarKey::Folder(path.clone()),
    })
}

pub(crate) fn order_entries(state: &State, entries: &mut [Item]) {
    if state.bookmark_bar_order.is_empty() {
        return;
    }
    let ranks: HashMap<_, _> = state
        .bookmark_bar_order
        .iter()
        .enumerate()
        .map(|(rank, key)| (key, rank))
        .collect();
    entries.sort_by_cached_key(|item| {
        key(state, item)
            .and_then(|key| ranks.get(&key).copied())
            .unwrap_or(usize::MAX)
    });
}

pub(crate) fn apply(state: &mut State, source: BookmarkBarKey, to: Destination) -> bool {
    let mut order: Vec<_> = root_entries(state)
        .iter()
        .filter_map(|item| key(state, item))
        .collect();
    let Some(index) = order.iter().position(|key| key == &source) else {
        return false;
    };
    order.remove(index);
    match to {
        Destination::Beside { anchor, after } => {
            let Some(anchor) = order.iter().position(|key| key == &anchor) else {
                return false;
            };
            let destination = anchor + usize::from(after);
            if index == destination {
                return false;
            }
            order.insert(destination, source);
        }
        Destination::Folder(folder) => {
            if !folder_exists(state, &folder) || !move_to_folder(state, source, folder) {
                return false;
            }
        }
    }
    state.bookmark_bar_order = order;
    true
}

fn folder_exists(state: &State, folder: &str) -> bool {
    !folder.is_empty()
        && state
            .bookmark_folders
            .iter()
            .chain(state.bookmarks.iter().map(|link| &link.folder))
            .any(|path| inside(path, folder))
}

fn inside(path: &str, folder: &str) -> bool {
    path == folder
        || path
            .strip_prefix(folder)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

fn move_to_folder(state: &mut State, source: BookmarkBarKey, target: String) -> bool {
    match source {
        BookmarkBarKey::Link { folder, url } => {
            if target == folder
                || state
                    .bookmarks
                    .iter()
                    .any(|link| link.folder == target && link.url == url)
            {
                return false;
            }
            let Some(link) = state
                .bookmarks
                .iter_mut()
                .find(|link| link.folder == folder && link.url == url)
            else {
                return false;
            };
            link.folder = target;
        }
        BookmarkBarKey::Folder(folder) => {
            if inside(&target, &folder) {
                return false;
            }
            let Some(name) = bookmark_path(&folder).pop() else {
                return false;
            };
            let mut destination = bookmark_path(&target);
            destination.push(name);
            let destination = bookmark_folder_path(&destination);
            if folder_exists(state, &destination) {
                return false;
            }
            for path in state
                .bookmark_folders
                .iter_mut()
                .chain(state.bookmarks.iter_mut().map(|link| &mut link.folder))
                .filter(|path| inside(path, &folder))
            {
                path.replace_range(..folder.len(), &destination);
            }
        }
    }
    true
}
