use crate::import_adapter::{bookmark_folder_path, bookmark_path};
use model::{navigation, Action, Link, Session, State, Tab};
use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};
use storage::Store;
use ui::dialog::{ask, choose_with_icons, confirm, info, pick, ChoiceIcon};
use windows_sys::Win32::Foundation::HWND;

mod bookmark_undo;
mod reading_list;
pub(super) use bookmark_undo::BookmarkUndo;
pub(super) use reading_list::{save_current_to_reading_list, show_reading_list};

const PAGE_SIZE: usize = 60;
const MAX_HISTORY: usize = 100_000;
type FolderPath = Vec<String>;
type PickerCommand<T> = (&'static str, T, ChoiceIcon);

pub fn show(
    hwnd: HWND,
    state: &mut State,
    bookmark_undo: &mut BookmarkUndo,
    wid: u64,
    action: Action,
    store: Option<&Store>,
) -> Option<u64> {
    match action {
        Action::Bookmark => return bookmark_current(hwnd, state, bookmark_undo, wid),
        Action::BookmarkGroup => bookmark_group(hwnd, state, wid),
        Action::Bookmarks => return bookmarks(hwnd, state, bookmark_undo, wid, store),
        Action::History => return history(hwnd, state, wid, None),
        Action::SearchTabs => return search_tabs(hwnd, state),
        _ => {}
    }
    None
}

pub fn visit(state: &mut State, id: u64) {
    let Some(tab) = state.session.tab(id).filter(|tab| !tab.failed) else {
        return;
    };
    let Some(url) = web_url(&tab.url) else { return };
    let title = label(tab.title.trim(), 512);
    let timestamp = now();
    let history = &mut state.history;
    if history.len() > MAX_HISTORY {
        history.sort_by_key(|entry| Reverse(entry.timestamp));
        history.truncate(MAX_HISTORY);
        history.shrink_to_fit();
    }
    if let Some(entry) = history.iter_mut().find(|entry| entry.url == url) {
        if !title.trim().is_empty() {
            entry.title = title;
        }
        entry.timestamp = timestamp;
        return;
    }
    let entry = Link {
        url,
        title,
        timestamp,
        ..Default::default()
    };
    if history.len() < MAX_HISTORY {
        // Stop geometric growth at the retention limit.
        if history.len() == history.capacity() && history.len() > MAX_HISTORY / 2 {
            history.reserve_exact(MAX_HISTORY - history.len());
        }
        history.push(entry);
    } else if let Some(oldest) = history.iter_mut().min_by_key(|entry| entry.timestamp) {
        *oldest = entry;
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64)
}

fn web_url(input: &str) -> Option<String> {
    navigation::storable_url(input.trim()).map(String::from)
}

fn label(text: &str, limit: usize) -> String {
    let mut chars = text.chars().filter(|c| {
        !c.is_control()
            && !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    });
    let mut text: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        text.push('…');
    }
    text
}

pub(super) fn title_or_url(title: &str, url: &str) -> String {
    let title = label(title.trim(), 100);
    match (title.is_empty(), url.is_empty() || title == url) {
        (true, true) => String::from("New tab"),
        (true, false) => label(url, 160),
        (false, true) => title,
        (false, false) => format!("{title}  ·  {}", label(url, 125)),
    }
}

fn folder_name(folder: &[String]) -> String {
    let parts: Vec<_> = folder
        .iter()
        .map(|name| {
            let name = label(name, 96);
            if name.trim().is_empty() {
                "(Untitled folder)".into()
            } else {
                name
            }
        })
        .collect();
    label(&parts.join(" / "), 160)
}

fn distinct_folder_paths(state: &State) -> HashSet<&str> {
    state
        .bookmark_folders
        .iter()
        .chain(state.bookmarks.iter().map(|link| &link.folder))
        .map(String::as_str)
        .filter(|path| !path.is_empty())
        .collect()
}

fn folders(state: &State) -> BTreeSet<FolderPath> {
    let mut result = BTreeSet::new();
    for path in distinct_folder_paths(state) {
        let parts = bookmark_path(path);
        for depth in 1..=parts.len() {
            result.insert(parts[..depth].to_vec());
        }
    }
    result
}

fn child_folders(state: &State, parent: &[String]) -> Vec<String> {
    let mut children = BTreeSet::new();
    for path in distinct_folder_paths(state) {
        let parts = bookmark_path(path);
        if parts.starts_with(parent) {
            if let Some(child) = parts.into_iter().nth(parent.len()) {
                children.insert(child);
            }
        }
    }
    children.into_iter().collect()
}

fn choose_action<T: Clone>(hwnd: HWND, title: &str, choices: &[PickerCommand<T>]) -> Option<T> {
    let (labels, icons): (Vec<_>, Vec<_>) = choices
        .iter()
        .map(|(label, _, icon)| (String::from(*label), *icon))
        .unzip();
    choose_with_icons(hwnd, title, "", &labels, None, &icons)
        .and_then(|index| choices.get(index).map(|(_, item, _)| item.clone()))
}

fn pick_paged_rows<T: Clone>(
    hwnd: HWND,
    title: &str,
    commands: &[PickerCommand<T>],
    item_count: usize,
    label: impl Fn(usize) -> String,
    select: impl FnOnce(usize) -> T,
) -> Option<T> {
    pick_paged_rows_from(
        |labels, _| pick(hwnd, title, labels),
        commands,
        item_count,
        &mut 0,
        |index| (label(index), ChoiceIcon::None),
        select,
    )
}

fn pick_paged_rows_from<T: Clone>(
    picker: impl Fn(&[String], &[ChoiceIcon]) -> Option<usize>,
    commands: &[PickerCommand<T>],
    item_count: usize,
    page: &mut usize,
    row: impl Fn(usize) -> (String, ChoiceIcon),
    select: impl FnOnce(usize) -> T,
) -> Option<T> {
    let pages = item_count.div_ceil(PAGE_SIZE).max(1);
    *page = (*page).min(pages - 1);
    loop {
        let start = *page * PAGE_SIZE;
        let end = (start + PAGE_SIZE).min(item_count);
        let mut rows = Vec::with_capacity(commands.len() + end - start + 2);
        rows.extend(
            commands
                .iter()
                .map(|(name, _, icon)| (String::from(*name), *icon)),
        );
        rows.extend((start..end).map(&row));
        let previous = rows.len();
        if *page > 0 {
            rows.push((
                format!("Previous page ({}/{pages})", *page),
                ChoiceIcon::Back,
            ));
        }
        let next = rows.len();
        if *page + 1 < pages {
            rows.push((
                format!("Next page ({}/{pages})", *page + 2),
                ChoiceIcon::Forward,
            ));
        }
        let (labels, icons): (Vec<_>, Vec<_>) = rows.into_iter().unzip();
        let selected = picker(&labels, &icons)?;
        if selected < commands.len() {
            return Some(commands[selected].1.clone());
        }
        if selected < previous {
            return Some(select(start + selected - commands.len()));
        }
        if selected == previous && *page > 0 {
            *page -= 1;
        } else if selected == next && *page + 1 < pages {
            *page += 1;
        } else {
            return None;
        }
    }
}

fn prompt_name(hwnd: HWND, title: &str, initial: &str) -> Option<String> {
    let name = ask(hwnd, title, "Folder name", initial)?;
    let name = name.trim();
    if name.is_empty() || name.chars().any(char::is_control) {
        info(hwnd, title, "Enter a folder name.");
        return None;
    }
    Some(name.to_owned())
}

#[derive(Clone)]
enum FolderChoice {
    Create,
    Existing(FolderPath),
}

fn choose_folder(hwnd: HWND, state: &State, selected: &str) -> Option<String> {
    let current = bookmark_path(selected);
    let mut items = vec![
        FolderChoice::Existing(current.clone()),
        FolderChoice::Create,
    ];
    if !current.is_empty() {
        items.push(FolderChoice::Existing(Vec::new()));
    }
    items.extend(
        folders(state)
            .into_iter()
            .filter(|path| *path != current)
            .map(FolderChoice::Existing),
    );
    match pick_paged_rows_from(
        |labels, icons| choose_with_icons(hwnd, "Save bookmark to", "", labels, None, icons),
        &[],
        items.len(),
        &mut 0,
        |index| match &items[index] {
            FolderChoice::Existing(folder) if folder.is_empty() => {
                (String::from("Bookmarks"), ChoiceIcon::Folder)
            }
            FolderChoice::Existing(folder) => (folder_name(folder), ChoiceIcon::Folder),
            FolderChoice::Create => (String::from("New folder…"), ChoiceIcon::Add),
        },
        |index| items[index].clone(),
    )? {
        FolderChoice::Create => {
            let mut folder = current;
            folder.push(prompt_name(hwnd, "New bookmark folder", "")?);
            Some(bookmark_folder_path(&folder))
        }
        FolderChoice::Existing(folder) => Some(bookmark_folder_path(&folder)),
    }
}

fn bookmark_current(
    hwnd: HWND,
    state: &mut State,
    bookmark_undo: &mut BookmarkUndo,
    wid: u64,
) -> Option<u64> {
    let tab = state
        .session
        .window(wid)
        .and_then(|win| state.session.tab(win.active))?;
    let Some(url) = web_url(&tab.url) else {
        info(
            hwnd,
            "Bookmark this page",
            "Open an HTTP or HTTPS page without sign-in codes or credentials to bookmark it.",
        );
        return None;
    };
    if let Some(index) = state.bookmarks.iter().position(|entry| entry.url == url) {
        return edit_existing_bookmark(hwnd, state, bookmark_undo, wid, index);
    }
    let bookmark = Link {
        url,
        title: tab.title.clone(),
        ..Default::default()
    };
    edit_bookmark(hwnd, state, None, bookmark, false);
    None
}

pub(super) fn bookmark_dropped_link(hwnd: HWND, state: &mut State, input: &str) -> bool {
    let Some(url) = navigation::storable_url(input).filter(|url| url.scheme() == "https") else {
        return false;
    };
    let bookmark = Link {
        title: url.host_str().unwrap_or_default().to_owned(),
        url: url.to_string(),
        ..Default::default()
    };
    edit_bookmark(hwnd, state, None, bookmark, true)
}

fn bookmark_group(hwnd: HWND, state: &mut State, wid: u64) {
    let Some(window) = state.session.window(wid) else {
        return;
    };
    let group = window
        .tabs
        .iter()
        .find(|tab| tab.id == window.active)
        .and_then(|tab| tab.group);
    let Some(group) = window
        .groups
        .iter()
        .find(|candidate| Some(candidate.id) == group)
    else {
        info(
            hwnd,
            "Bookmark tab group",
            "Select a tab in the group you want to bookmark.",
        );
        return;
    };
    let pages = bookmarkable_pages(window.group_tabs(group.id));
    let name = group.name.clone();
    if pages.is_empty() {
        info(
            hwnd,
            "Bookmark tab group",
            "This group has no web pages to bookmark without sign-in codes or credentials.",
        );
        return;
    }
    save_bookmark_pages(hwnd, state, "Bookmark tab group", &name, pages);
}

pub(super) fn bookmark_selected(hwnd: HWND, state: &mut State, wid: u64, selected: &[u64]) {
    let Some(window) = state.session.window(wid) else {
        return;
    };
    let ids: HashSet<_> = selected.iter().copied().collect();
    let pages = bookmarkable_pages(window.visible_tabs().filter(|tab| ids.contains(&tab.id)));
    if !pages.is_empty() {
        save_bookmark_pages(
            hwnd,
            state,
            "Bookmark selected tabs",
            "Selected tabs",
            pages,
        );
    }
}

fn bookmarkable_pages<'a>(tabs: impl Iterator<Item = &'a model::Tab>) -> Vec<(String, String)> {
    let mut seen = HashSet::new();
    tabs.filter_map(|tab| web_url(&tab.url).map(|url| (url, label(tab.title.trim(), 512))))
        .filter(|(url, _)| seen.insert(url.clone()))
        .collect()
}

fn save_bookmark_pages(
    hwnd: HWND,
    state: &mut State,
    title: &str,
    suggested_folder: &str,
    pages: Vec<(String, String)>,
) {
    let Some(folder) = prompt_name(hwnd, title, suggested_folder) else {
        return;
    };
    let folder = bookmark_folder_path(&[folder]);
    let timestamp = now();
    let existing: HashSet<_> = state
        .bookmarks
        .iter()
        .filter(|link| link.folder == folder)
        .map(|link| link.url.as_str())
        .collect();
    let links: Vec<_> = pages
        .into_iter()
        .filter(|(url, _)| !existing.contains(url.as_str()))
        .map(|(url, title)| Link {
            url,
            title,
            folder: folder.clone(),
            timestamp,
        })
        .collect();
    let count = links.len();
    state.bookmarks.extend(links);
    remember_folder(state, &folder);
    if count == 0 {
        info(
            hwnd,
            title,
            "These pages are already in the selected folder.",
        );
    } else {
        info(hwnd, title, &format!("{count} new bookmarks saved."));
    }
}

fn remember_folder(state: &mut State, path: &str) {
    if !path.is_empty() && !state.bookmark_folders.iter().any(|folder| folder == path) {
        state.bookmark_folders.push(path.to_owned());
    }
}

fn edit_bookmark(
    hwnd: HWND,
    state: &mut State,
    index: Option<usize>,
    mut link: Link,
    edit_url: bool,
) -> bool {
    let dialog_title = if index.is_some() {
        "Edit bookmark"
    } else {
        "New bookmark"
    };
    if edit_url {
        let Some(input) = ask(hwnd, dialog_title, "Web address", &link.url) else {
            return false;
        };
        let Some(url) = web_url(&input) else {
            info(
                hwnd,
                dialog_title,
                "Enter an HTTP or HTTPS address without credentials or sign-in codes.",
            );
            return false;
        };
        link.url = url;
    }
    let Some(title) = ask(hwnd, dialog_title, "Name", &link.title) else {
        return false;
    };
    link.title = label(title.trim(), 512);
    let Some(folder) = choose_folder(hwnd, state, &link.folder) else {
        return false;
    };
    if state.bookmarks.iter().enumerate().any(|(existing, other)| {
        Some(existing) != index && other.folder == folder && other.url == link.url
    }) {
        info(
            hwnd,
            dialog_title,
            "This address is already bookmarked in that folder.",
        );
        return false;
    }
    remember_folder(state, &folder);
    link.folder = folder;
    if let Some(index) = index {
        state.bookmarks[index] = link;
    } else {
        link.timestamp = now();
        state.bookmarks.push(link);
    }
    true
}

#[derive(Clone)]
enum BookmarkChoice {
    Add,
    NewFolder,
    ReadingList,
    Search,
    Parent,
    OpenAll,
    RenameFolder,
    DeleteFolder,
    UndoDeletion,
    Folder(FolderPath),
    Link(usize),
}

fn bookmarks(
    hwnd: HWND,
    state: &mut State,
    bookmark_undo: &mut BookmarkUndo,
    wid: u64,
    store: Option<&Store>,
) -> Option<u64> {
    use BookmarkChoice::*;
    let mut folder = FolderPath::new();
    let mut query = String::new();
    let mut page = 0;
    loop {
        let folder_key = bookmark_folder_path(&folder);
        let searching = !query.is_empty();
        let mut commands = vec![
            ("Add bookmark…", Add, ChoiceIcon::Add),
            ("New folder…", NewFolder, ChoiceIcon::Folder),
        ];
        if store.is_some() && folder.is_empty() && !searching {
            commands.push(("Reading list", ReadingList, ChoiceIcon::Page));
        }
        if !state.bookmarks.is_empty() {
            commands.push(("Search bookmarks…", Search, ChoiceIcon::Search));
        }
        if !bookmark_undo.is_empty() {
            commands.push(("Undo last deletion", UndoDeletion, ChoiceIcon::Back));
        }
        if searching {
            let back = if folder.is_empty() {
                "Back to bookmarks"
            } else {
                "Back to folder"
            };
            commands.insert(0, (back, Parent, ChoiceIcon::Back));
        } else if !folder.is_empty() {
            commands.insert(0, ("Up one folder", Parent, ChoiceIcon::Back));
            if state
                .bookmarks
                .iter()
                .any(|link| inside(&link.folder, &folder_key))
            {
                commands.push(("Open all bookmarks", OpenAll, ChoiceIcon::Page));
            }
            commands.extend([
                ("Rename folder…", RenameFolder, ChoiceIcon::Folder),
                ("Delete folder…", DeleteFolder, ChoiceIcon::Warning),
            ]);
        }
        let children = if searching {
            Vec::new()
        } else {
            child_folders(state, &folder)
        };
        let links = if searching {
            matching_links(&state.bookmarks, query_matcher(&query))
        } else {
            matching_links(&state.bookmarks, |link| link.folder == folder_key)
        };
        let title = if searching {
            format!("Bookmark results for {}", label(&query, 80))
        } else if folder.is_empty() {
            String::from("Bookmarks")
        } else {
            folder_name(&folder)
        };
        let item_count = children.len() + links.len();
        let description = (item_count == 0).then_some(if searching {
            "No bookmarks match your search."
        } else if folder.is_empty() {
            "No bookmarks yet."
        } else {
            "This folder is empty."
        });
        match pick_paged_rows_from(
            |labels, icons| {
                crate::frame::with_action_flyout(hwnd, Action::Bookmarks, || {
                    choose_with_icons(hwnd, &title, description.unwrap_or(""), labels, None, icons)
                })
            },
            &commands,
            item_count,
            &mut page,
            |index| {
                if let Some(child) = children.get(index) {
                    (
                        format!("Folder  ·  {}", folder_name(std::slice::from_ref(child))),
                        ChoiceIcon::Folder,
                    )
                } else {
                    let link = &state.bookmarks[links[index - children.len()]];
                    let page = title_or_url(&link.title, &link.url);
                    let label = if searching && !link.folder.is_empty() {
                        format!("{page}  ·  {}", folder_name(&bookmark_path(&link.folder)))
                    } else {
                        page
                    };
                    (label, ChoiceIcon::Bookmark)
                }
            },
            |index| {
                if let Some(child) = children.get(index) {
                    let mut path = folder.clone();
                    path.push(child.clone());
                    Folder(path)
                } else {
                    Link(links[index - children.len()])
                }
            },
        )? {
            Add => {
                edit_bookmark(
                    hwnd,
                    state,
                    None,
                    model::Link {
                        folder: folder_key,
                        ..Default::default()
                    },
                    true,
                );
            }
            ReadingList => match show_reading_list(hwnd, state, wid, store) {
                Ok(Some(tab)) => return Some(tab),
                Ok(None) => {}
                Err(error) => info(hwnd, "Reading list", &error),
            },
            NewFolder => {
                if let Some(name) = prompt_name(hwnd, "New bookmark folder", "") {
                    let mut path = folder.clone();
                    path.push(name);
                    if folders(state).contains(&path) {
                        info(hwnd, "New bookmark folder", "This folder already exists.");
                    } else {
                        remember_folder(state, &bookmark_folder_path(&path));
                        folder = path;
                        query.clear();
                        page = 0;
                    }
                }
            }
            Search => {
                if let Some(text) =
                    ask(hwnd, "Search bookmarks", "Name, address, or folder", &query)
                {
                    let next_query = text.trim().to_lowercase();
                    if next_query != query {
                        query = next_query;
                        page = 0;
                    }
                }
            }
            Parent => {
                if query.is_empty() {
                    folder.pop();
                } else {
                    query.clear();
                }
                page = 0;
            }
            Folder(path) => {
                folder = path;
                page = 0;
            }
            Link(index) => {
                if let Some(id) = edit_existing_bookmark(hwnd, state, bookmark_undo, wid, index) {
                    return Some(id);
                }
            }
            OpenAll => {
                if let Some(id) = open_folder(hwnd, state, wid, &folder_key) {
                    return Some(id);
                }
            }
            RenameFolder => {
                if let Some(path) = rename_folder(hwnd, state, &folder) {
                    folder = path;
                }
            }
            DeleteFolder => {
                if confirm(
                    hwnd,
                    "Delete bookmark folder",
                    "Delete this folder and its bookmarks and subfolders?",
                ) {
                    if !bookmark_undo.delete_folder(state, &folder_key) {
                        report_undo_limit(hwnd);
                    }
                    folder.pop();
                    page = 0;
                }
            }
            UndoDeletion => {
                bookmark_undo.restore(state);
                page = 0;
            }
        }
    }
}

fn inside(path: &str, parent: &str) -> bool {
    path == parent
        || path
            .strip_prefix(parent)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

fn rename_folder(hwnd: HWND, state: &mut State, folder: &[String]) -> Option<FolderPath> {
    let (old_name, parents) = folder.split_last()?;
    let name = prompt_name(hwnd, "Rename bookmark folder", old_name)?;
    if &name == old_name {
        return None;
    }
    let mut new = parents.to_vec();
    new.push(name);
    if folders(state).contains(&new) {
        info(
            hwnd,
            "Rename bookmark folder",
            "A folder with that name already exists.",
        );
        return None;
    }
    let old_path = bookmark_folder_path(folder);
    let new_path = bookmark_folder_path(&new);
    for path in state
        .bookmark_folders
        .iter_mut()
        .chain(state.bookmarks.iter_mut().map(|link| &mut link.folder))
    {
        if inside(path, &old_path) {
            *path = format!("{new_path}{}", &path[old_path.len()..]);
        }
    }
    Some(new)
}

fn open_folder(hwnd: HWND, state: &mut State, wid: u64, path: &str) -> Option<u64> {
    state.session.window(wid)?;
    let mut seen = HashSet::new();
    let urls: Vec<_> = state
        .bookmarks
        .iter()
        .filter(|link| inside(&link.folder, path))
        .filter_map(|link| web_url(&link.url))
        .filter(|url| seen.insert(url.clone()))
        .collect();
    if urls.is_empty() {
        info(
            hwnd,
            "Open bookmark folder",
            "This folder has no web pages to open.",
        );
        return None;
    }
    if urls.len() > 15
        && !confirm(
            hwnd,
            "Open bookmark folder",
            &format!("Open {} bookmarks in new tabs?", urls.len()),
        )
    {
        return None;
    }
    let ids = state.session.alloc_many(urls.len());
    let first = *ids.first()?;
    let window = state.session.window_mut(wid)?;
    let workspace = window.workspace.clone();
    window
        .tabs
        .extend(ids.into_iter().zip(urls).map(|(id, url)| Tab {
            id,
            url,
            workspace: workspace.clone(),
            ..Tab::default()
        }));
    state.session.select(first);
    Some(first)
}

#[derive(Clone)]
enum BookmarkCommand {
    Open,
    Edit,
    Delete,
}

fn edit_existing_bookmark(
    hwnd: HWND,
    state: &mut State,
    bookmark_undo: &mut BookmarkUndo,
    wid: u64,
    index: usize,
) -> Option<u64> {
    use BookmarkCommand::*;
    let bookmark = state.bookmarks[index].clone();
    let label = title_or_url(&bookmark.title, &bookmark.url);
    match choose_action(
        hwnd,
        &label,
        &[
            ("Open in new tab", Open, ChoiceIcon::Page),
            ("Edit bookmark…", Edit, ChoiceIcon::Bookmark),
            ("Delete bookmark…", Delete, ChoiceIcon::Warning),
        ],
    )? {
        Open => open_link(state, wid, &bookmark.url),
        Edit => {
            edit_bookmark(hwnd, state, Some(index), bookmark, true);
            None
        }
        Delete => {
            if confirm(hwnd, "Delete bookmark", &format!("Delete {label}?"))
                && !bookmark_undo.delete_bookmark(state, index)
            {
                report_undo_limit(hwnd);
            }
            None
        }
    }
}

fn report_undo_limit(hwnd: HWND) {
    info(
        hwnd,
        "Bookmark undo limit",
        "This deletion exceeded the space available for bookmark undo. The undo history was cleared.",
    );
}

fn matching_links(links: &[Link], mut matches: impl FnMut(&Link) -> bool) -> Vec<usize> {
    links
        .iter()
        .enumerate()
        .filter_map(|(index, link)| matches(link).then_some(index))
        .collect()
}

fn query_matcher(query: &str) -> impl FnMut(&Link) -> bool + '_ {
    let tokens: Vec<_> = query.split_whitespace().collect();
    let mut search_text = String::new();
    move |link| {
        if tokens.is_empty() {
            return true;
        }

        search_text.clear();
        search_text.push_str(&link.title);
        search_text.push('\n');
        search_text.push_str(&link.url);
        search_text.push('\n');
        if link.folder.contains('\\') {
            search_text.push_str(&bookmark_path(&link.folder).join(" "));
        } else {
            for (index, part) in link.folder.split('/').enumerate() {
                if index > 0 {
                    search_text.push(' ');
                }
                search_text.push_str(part);
            }
        }

        let lowercase;
        let searchable = if search_text.is_ascii() {
            search_text.make_ascii_lowercase();
            search_text.as_str()
        } else {
            lowercase = search_text.to_lowercase();
            lowercase.as_str()
        };
        tokens.iter().all(|token| searchable.contains(token))
    }
}

fn open_link(state: &mut State, wid: u64, url: &str) -> Option<u64> {
    state.session.window(wid)?;
    let address = web_url(url)?;
    Some(state.session.new_tab(wid, address, true))
}

#[derive(Clone)]
enum HistoryChoice {
    Search,
    Recent,
    Closed,
    Clear,
    Link(usize),
}

#[derive(Clone)]
enum HistoryCommand {
    Open,
    Remove,
}

fn history_entries(history: &[Link], query: &str, origin: Option<&str>) -> Vec<usize> {
    let normalized = query.to_lowercase();
    let mut matches_query = query_matcher(&normalized);
    let mut entries = matching_links(history, |entry| {
        matches_query(entry)
            && origin.is_none_or(|origin| {
                navigation::web_url(&entry.url)
                    .is_some_and(|url| &url[..url::Position::BeforePath] == origin)
            })
    });
    entries.sort_unstable_by_key(|&index| Reverse((history[index].timestamp, index)));
    entries
}

pub(super) fn history(
    hwnd: HWND,
    state: &mut State,
    wid: u64,
    origin: Option<&str>,
) -> Option<u64> {
    use HistoryChoice::*;
    const RECENT_TITLE: &str = "Recently visited pages";

    let mut query = String::new();
    let mut page = 0;
    loop {
        let entries = history_entries(&state.history, &query, origin);
        let mut commands = Vec::new();
        let (title, description) = if let Some(origin) = origin {
            let mut description = origin.to_owned();
            if !query.is_empty() {
                commands.push(("Show site visits", Recent, ChoiceIcon::Back));
                description.push_str(&format!("\nResults for {}", label(&query, 80)));
            }
            commands.push(("Search site history…", Search, ChoiceIcon::Search));
            if entries.is_empty() {
                description.push_str(if query.is_empty() {
                    "\nNo browsing history for this site."
                } else {
                    "\nNo pages on this site match your search."
                });
            }
            (String::from("Site history"), description)
        } else {
            let title = if query.is_empty() {
                RECENT_TITLE.to_owned()
            } else {
                commands.push(("Show recent visits", Recent, ChoiceIcon::Back));
                format!("History results for {}", label(&query, 80))
            };
            if !state.history.is_empty() {
                commands.push(("Search history…", Search, ChoiceIcon::Search));
            }
            commands.push(("Recently closed…", Closed, ChoiceIcon::Reload));
            if !state.history.is_empty() {
                commands.push(("Clear browsing history…", Clear, ChoiceIcon::Warning));
            }
            let description = if state.history.is_empty() {
                "No browsing history yet."
            } else if entries.is_empty() {
                "No pages match your search."
            } else {
                ""
            };
            (title, description.to_owned())
        };
        match pick_paged_rows_from(
            |labels, icons| choose_with_icons(hwnd, &title, &description, labels, None, icons),
            &commands,
            entries.len(),
            &mut page,
            |index| {
                let entry = &state.history[entries[index]];
                (title_or_url(&entry.title, &entry.url), ChoiceIcon::Page)
            },
            |index| Link(entries[index]),
        )? {
            Search => {
                let title = if origin.is_some() {
                    "Search site history"
                } else {
                    "Search history"
                };
                if let Some(text) = ask(hwnd, title, "Page name or address", &query) {
                    let next_query = text.trim();
                    if next_query != query {
                        query = next_query.to_owned();
                        page = 0;
                    }
                }
            }
            Recent => {
                query.clear();
                page = 0;
            }
            Closed => {
                crate::queue(crate::Msg::Act(wid, Action::RecentlyClosed));
                return None;
            }
            Clear => {
                if confirm(
                    hwnd,
                    "Clear browsing history",
                    "Delete all entries from browsing history?",
                ) {
                    state.history = Vec::new();
                    query.clear();
                    page = 0;
                }
            }
            Link(index) => {
                match choose_action(
                    hwnd,
                    "History entry",
                    &[
                        ("Open in new tab", HistoryCommand::Open, ChoiceIcon::Page),
                        (
                            "Remove from history…",
                            HistoryCommand::Remove,
                            ChoiceIcon::Warning,
                        ),
                    ],
                ) {
                    Some(HistoryCommand::Open) => {
                        let url = state.history[index].url.clone();
                        return open_link(state, wid, &url);
                    }
                    Some(HistoryCommand::Remove) => {
                        let entry = &state.history[index];
                        let label = title_or_url(&entry.title, &entry.url);
                        if confirm(hwnd, "Remove from history", &format!("Remove {label}?")) {
                            state.history.remove(index);
                        }
                    }
                    None => {}
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
enum ClosedItem {
    Tab(usize),
    Window(usize),
}

pub(super) fn recently_closed(hwnd: HWND, session: &mut Session, wid: u64) -> Option<u64> {
    if session.closed.is_empty() && session.closed_windows.is_empty() {
        info(
            hwnd,
            "Recently closed",
            "No closed tabs, groups or windows to restore.",
        );
        return None;
    }

    // Closing the final tab can archive both the tab and its window. Offer
    // the window once in the picker so its placement and groups are kept.
    let window_tabs: HashSet<_> = session
        .closed_windows
        .iter()
        .filter(|window| window.tabs.len() == 1)
        .map(|window| window.tabs[0].id)
        .collect();
    let mut items: Vec<_> = session
        .closed
        .iter()
        .enumerate()
        .filter(|(_, tab)| !window_tabs.contains(&tab.id))
        .map(|(index, tab)| ((tab.closed_order, true, index), ClosedItem::Tab(index)))
        .chain(
            session
                .closed_windows
                .iter()
                .enumerate()
                .map(|(index, window)| {
                    (
                        (window.closed_order, false, index),
                        ClosedItem::Window(index),
                    )
                }),
        )
        .collect();
    items.sort_unstable_by_key(|(order, _)| Reverse(*order));

    let mut labels = Vec::with_capacity(items.len());
    let mut keys = Vec::with_capacity(items.len());
    let mut icons = Vec::with_capacity(items.len());
    for &(_, item) in &items {
        let (description, mut key, icon) = match item {
            ClosedItem::Tab(index) => {
                let tab = &session.closed[index];
                let mut key = String::from("tab");
                add_tab_search_fields(&mut key, tab);
                (format!("Tab · {}", tab_label(tab)), key, ChoiceIcon::Page)
            }
            ClosedItem::Window(index) => {
                let window = &session.closed_windows[index];
                let (kind, icon) = if window.closed_group.is_some() {
                    ("Group", ChoiceIcon::Folder)
                } else {
                    ("Window", ChoiceIcon::Window)
                };
                let tab_count = window.tabs.len();
                let unit = if tab_count == 1 { "tab" } else { "tabs" };
                let active = window
                    .tabs
                    .iter()
                    .find(|tab| tab.id == window.active)
                    .or_else(|| window.tabs.first());
                let summary = window
                    .groups
                    .first()
                    .filter(|group| window.closed_group.is_some() && !group.name.trim().is_empty())
                    .map(|group| label(&group.name, 100))
                    .or_else(|| active.map(tab_label))
                    .unwrap_or_else(|| "New tab".into());
                let mut key = format!("{kind}\n{}", window.workspace);
                for group in &window.groups {
                    key.push('\n');
                    key.push_str(&group.name);
                }
                for tab in &window.tabs {
                    add_tab_search_fields(&mut key, tab);
                }
                (
                    format!("{kind} · {tab_count} {unit} · {summary}"),
                    key,
                    icon,
                )
            }
        };
        key.push('\n');
        key.push_str(&description);
        labels.push(description);
        keys.push(key.to_lowercase());
        icons.push(icon);
    }

    let index = crate::frame::with_action_flyout(hwnd, Action::RecentlyClosed, || {
        ui::dialog::search_recently_closed(hwnd, &labels, &keys, &icons)
    })?;
    match items.get(index)?.1 {
        ClosedItem::Tab(index) => session.reopen_tab_at(wid, index).map(|_| wid),
        ClosedItem::Window(index) => session.reopen_window_at(wid, index),
    }
}

fn add_tab_search_fields(key: &mut String, tab: &Tab) {
    for field in [&tab.title, &tab.url, &tab.workspace] {
        key.push('\n');
        key.push_str(field);
    }
}

fn search_tabs(hwnd: HWND, state: &mut State) -> Option<u64> {
    let mut labels = Vec::new();
    let mut keys = Vec::new();
    let mut ids = Vec::new();
    for (index, window) in state.session.windows.iter().enumerate() {
        for tab in &window.tabs {
            let mut description = tab_label(tab);
            if state.session.windows.len() > 1 {
                description.push_str(&format!("  ·  Window {}", index + 1));
            }
            // Search the complete fields, even when a displayed label is shortened.
            keys.push(
                format!(
                    "{}\n{}\n{}\n{}",
                    tab.title, tab.url, tab.workspace, description
                )
                .to_lowercase(),
            );
            labels.push(description);
            ids.push(tab.id);
        }
    }
    let index = crate::frame::with_action_flyout(hwnd, Action::SearchTabs, || {
        ui::dialog::search_tabs(hwnd, &labels, &keys)
    })?;
    let id = *ids.get(index)?;
    state.session.select(id);
    Some(id)
}

fn tab_label(tab: &Tab) -> String {
    let mut description = title_or_url(&tab.title, &tab.url);
    if !tab.workspace.is_empty() {
        description.push_str("  ·  ");
        description.push_str(&label(&tab.workspace, 70));
    }
    if tab.pinned {
        description.push_str("  ·  Pinned");
    }
    description
}

#[derive(Clone)]
enum DuplicateChoice {
    Group(usize),
    CloseAll,
    Switch(u64),
    CloseGroup,
}

pub(super) enum DuplicateOutcome {
    Switch(u64),
    Close(Vec<u64>),
}

struct DuplicateCopy<'a> {
    tab: &'a Tab,
    close: bool,
}

fn duplicate_groups(session: &Session, wid: u64) -> Vec<Vec<DuplicateCopy<'_>>> {
    let Some(window) = session.window(wid) else {
        return Vec::new();
    };
    let groups = session.duplicates(wid);
    if groups.is_empty() {
        return Vec::new();
    }
    let tabs: HashMap<_, _> = window.tabs.iter().map(|tab| (tab.id, tab)).collect();
    let protected = |tab: &Tab| {
        tab.id == window.active || window.split == Some(tab.id) || tab.pinned || tab.keep_awake
    };
    groups
        .into_iter()
        .map(|group| {
            let mut copies: Vec<_> = group.into_iter().map(|id| tabs[&id]).collect();
            copies.sort_by_key(|tab| (tab.id != window.active, !protected(tab)));
            let mut kept = HashSet::new();
            copies
                .into_iter()
                .map(|tab| {
                    let first = kept.insert((tab.workspace.as_str(), tab.group));
                    DuplicateCopy {
                        tab,
                        close: !first && !protected(tab),
                    }
                })
                .collect()
        })
        .collect()
}

pub(super) fn eligible_duplicate_closes(session: &Session, wid: u64, approved: &[u64]) -> Vec<u64> {
    let eligible: HashSet<_> = duplicate_groups(session, wid)
        .into_iter()
        .flatten()
        .filter_map(|copy| copy.close.then_some(copy.tab.id))
        .collect();
    approved
        .iter()
        .copied()
        .filter(|id| eligible.contains(id))
        .collect()
}

pub(super) fn duplicates(hwnd: HWND, session: &Session, wid: u64) -> Option<DuplicateOutcome> {
    use DuplicateChoice::*;
    let groups = duplicate_groups(session, wid);
    if groups.is_empty() {
        info(hwnd, "Duplicate tabs", "This window has no duplicate tabs.");
        return None;
    }
    let commands = [("Close all extra copies…", CloseAll, ChoiceIcon::None)];
    let show_close_all = groups.iter().flatten().any(|copy| copy.close);
    loop {
        let choice = pick_paged_rows(
            hwnd,
            "Duplicate tabs",
            if show_close_all { &commands } else { &[] },
            groups.len(),
            |index| {
                let group = &groups[index];
                format!("{} copies  ·  {}", group.len(), tab_label(group[0].tab))
            },
            Group,
        )?;
        let close: Vec<_>;
        match choice {
            Group(index) => {
                let group = &groups[index];
                let commands = [("Close extra copies…", CloseGroup, ChoiceIcon::None)];
                match pick_paged_rows(
                    hwnd,
                    "Copies of this tab",
                    if group.iter().any(|copy| copy.close) {
                        &commands
                    } else {
                        &[]
                    },
                    group.len(),
                    |index| {
                        let copy = &group[index];
                        let status = if copy.close {
                            "Extra copy"
                        } else {
                            "Keep this copy"
                        };
                        format!("{}  ·  {status}", tab_label(copy.tab))
                    },
                    |index| Switch(group[index].tab.id),
                ) {
                    Some(Switch(id)) => return Some(DuplicateOutcome::Switch(id)),
                    Some(CloseGroup) => {
                        close = group
                            .iter()
                            .filter_map(|copy| copy.close.then_some(copy.tab.id))
                            .collect();
                    }
                    _ => continue,
                }
            }
            CloseAll => {
                close = groups
                    .iter()
                    .flatten()
                    .filter_map(|copy| copy.close.then_some(copy.tab.id))
                    .collect();
            }
            _ => continue,
        }
        let prompt = format!(
            "Close extra copies ({})? Copies will remain open in their workspaces and tab groups.",
            close.len()
        );
        if confirm(hwnd, "Close duplicate tabs", &prompt) {
            return Some(DuplicateOutcome::Close(close));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn picker_preserves_row_icons_and_indices_across_pages() {
        let calls = Cell::new(0);
        let mut page = 0;
        let picked = pick_paged_rows_from(
            |labels, icons| {
                assert_eq!(labels.len(), icons.len());
                assert_eq!(labels[0], labels[1]);
                assert!(matches!(icons[0], ChoiceIcon::Search));
                assert!(matches!(icons[1], ChoiceIcon::Bookmark));
                if calls.replace(calls.get() + 1) == 0 {
                    assert_eq!(labels.len(), PAGE_SIZE + 2);
                    assert!(matches!(icons[PAGE_SIZE + 1], ChoiceIcon::Forward));
                    Some(PAGE_SIZE + 1)
                } else {
                    assert_eq!(labels.len(), 3);
                    assert!(matches!(icons[2], ChoiceIcon::Back));
                    Some(1)
                }
            },
            &[("Search bookmarks…", usize::MAX, ChoiceIcon::Search)],
            PAGE_SIZE + 1,
            &mut page,
            |_| (String::from("Search bookmarks…"), ChoiceIcon::Bookmark),
            |index| index,
        );

        assert_eq!(calls.get(), 2);
        assert_eq!(page, 1);
        assert_eq!(picked, Some(PAGE_SIZE));
    }

    #[test]
    fn duplicate_cleanup_keeps_intentional_copies_in_each_tab_context() {
        let mut session = Session::default();
        let url = "https://example.test/document";
        let wid = session.new_window(url.into());
        let extra = session.window(wid).unwrap().active;
        let active = session.new_tab(wid, "https://EXAMPLE.TEST:443/document".into(), true);
        let split = session.new_tab(wid, url.into(), false);
        session.window_mut(wid).unwrap().split = Some(split);
        let pinned = session.new_tab(wid, url.into(), false);
        session.toggle_pin(pinned);
        let keep_awake = session.new_tab(wid, url.into(), false);
        session.tab_mut(keep_awake).unwrap().keep_awake = true;
        let workspace_copy = session.new_tab(wid, url.into(), false);
        session.move_to_workspace(workspace_copy, "Work".into());
        let workspace_extra = session.new_tab(wid, url.into(), false);
        session.move_to_workspace(workspace_extra, "Work".into());
        let grouped = session.new_tab(wid, url.into(), false);
        session.create_group(grouped, "Reading".into(), "#395BD9".into());
        let fragment = session.new_tab(wid, format!("{url}#intro"), false);

        let approved = [
            extra,
            active,
            split,
            pinned,
            keep_awake,
            workspace_copy,
            workspace_extra,
            grouped,
            fragment,
        ];
        assert_eq!(
            eligible_duplicate_closes(&session, wid, &approved),
            [extra, workspace_extra]
        );
    }

    #[test]
    fn duplicate_cleanup_rechecks_the_approved_ids_after_page_changes() {
        let mut session = Session::default();
        let wid = session.new_window("https://example.test/".into());
        let approved = session.new_tab(wid, "https://example.test/".into(), false);
        let other = session.new_tab(wid, "https://example.test/".into(), false);
        assert_eq!(
            eligible_duplicate_closes(&session, wid, &[approved]),
            [approved]
        );
        session.tab_mut(approved).unwrap().url = "https://example.test/elsewhere".into();
        assert!(eligible_duplicate_closes(&session, wid, &[approved]).is_empty());
        assert_eq!(eligible_duplicate_closes(&session, wid, &[other]), [other]);
    }

    #[test]
    fn child_folders_include_implicit_parents_and_saved_empty_folders() {
        let state = State {
            bookmark_folders: vec!["Work/Empty".into(), "Other/Work".into()],
            bookmarks: vec![
                Link {
                    folder: r"Work/Design\/Research/Deep".into(),
                    ..Default::default()
                },
                Link {
                    folder: r"Work/Design\/Research/Archive".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        assert_eq!(
            child_folders(&state, &[]),
            vec![String::from("Other"), String::from("Work")]
        );
        assert_eq!(
            child_folders(&state, &["Work".into()]),
            vec![String::from("Design/Research"), String::from("Empty")]
        );
    }

    #[test]
    fn library_search_matches_decoded_folders_and_unicode_across_entries() {
        let ascii = Link {
            title: "Release Notes".into(),
            url: "https://example.test/Rust".into(),
            folder: "Work/Reference".into(),
            ..Default::default()
        };
        let unicode = Link {
            title: "ΟΣ".into(),
            url: "https://example.test/Other".into(),
            folder: r"Engineering\/Research/\0/Drive\\Tools".into(),
            ..Default::default()
        };

        assert!(query_matcher("release  rust reference")(&ascii));
        assert!(!query_matcher("work/reference")(&ascii));

        let mut matches = query_matcher(r"ος other engineering/research drive\tools");
        assert!(!matches(&ascii));
        assert!(matches(&unicode));
        assert!(!matches(&ascii));
        assert!(!query_matcher("οσ")(&unicode));
    }

    #[test]
    fn site_history_search_keeps_exact_origin_and_visit_order() {
        let entries = [
            ("https://SITE.test:443/guide", "Release notes", 1),
            ("https://site.test/archive", "Release notes", 4),
            ("https://site.test/release", "Documentation", 3),
            ("https://site.test/status", "Status", 2),
            ("http://site.test/release", "Release notes", 5),
            ("https://site.test:8443/release", "Release notes", 6),
            ("https://sub.site.test/release", "Release notes", 7),
            ("https://site.test.example/release", "Release notes", 8),
            ("https://user@site.test/release", "Release notes", 9),
        ]
        .map(|(url, title, timestamp)| Link {
            url: url.into(),
            title: title.into(),
            timestamp,
            ..Default::default()
        });
        let origin = Some("https://site.test");

        assert_eq!(history_entries(&entries, "", origin), vec![1, 2, 3, 0]);
        assert_eq!(history_entries(&entries, "Release", origin), vec![1, 2, 0]);
        assert!(history_entries(&entries, "missing", origin).is_empty());
        assert_eq!(
            history_entries(&entries, "release", None),
            vec![8, 7, 6, 5, 4, 1, 2, 0]
        );
    }
}
