use super::{host, label, Frame, Snapshot};
use crate::bookmark_bar_order;
use crate::import_adapter::{bookmark_folder_path, bookmark_path};
use crate::App;
use model::{navigation, Action, BookmarkBarKey, State};
use std::collections::HashSet;
use std::rc::Rc;
use ui::BookmarkButton;
use windows_sys::Win32::Foundation::HWND;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Item {
    Link(usize),
    Folder(String),
}

#[derive(Default)]
pub(crate) struct Projection {
    entries: Vec<Item>,
    keys: Vec<Option<BookmarkBarKey>>,
    pub(super) buttons: Rc<[BookmarkButton]>,
    origins: HashSet<String>,
}

fn is_imported_bar(name: &str) -> bool {
    matches!(name, "Bookmarks bar" | "Favorites bar")
}

pub(crate) fn root_entries(state: &State) -> Vec<Item> {
    let mut folders = HashSet::new();
    let mut entries = Vec::new();
    let paths = state
        .bookmark_folders
        .iter()
        .chain(state.bookmarks.iter().map(|link| &link.folder));
    for path in paths.filter(|path| !path.is_empty()) {
        let parts = bookmark_path(path);
        let depth = if parts.first().is_some_and(|name| is_imported_bar(name)) {
            2
        } else {
            1
        };
        if let Some(parts) = parts.get(..depth) {
            let path = bookmark_folder_path(parts);
            if folders.insert(path.clone()) {
                entries.push(Item::Folder(path));
            }
        }
    }
    for (index, link) in state.bookmarks.iter().enumerate() {
        if link.folder.is_empty() || is_imported_bar(&link.folder) {
            entries.push(Item::Link(index));
        }
    }
    bookmark_bar_order::order_entries(state, &mut entries);
    entries
}

impl Projection {
    fn new(state: &State) -> Self {
        let entries = root_entries(state);
        let keys = entries
            .iter()
            .map(|item| bookmark_bar_order::key(state, item))
            .collect();
        let buttons: Rc<[_]> = entries
            .iter()
            .map(|item| match item {
                Item::Folder(path) => BookmarkButton {
                    title: bookmark_path(path)
                        .last()
                        .map_or(String::new(), |name| label(name)),
                    origin: None,
                },
                &Item::Link(index) => {
                    let link = &state.bookmarks[index];
                    BookmarkButton {
                        title: label(if link.title.trim().is_empty() {
                            &link.url
                        } else {
                            &link.title
                        }),
                        origin: Some(navigation::origin(&link.url)),
                    }
                }
            })
            .collect();
        let origins = buttons
            .iter()
            .filter_map(|button| button.origin.as_ref())
            .filter(|origin| !origin.is_empty())
            .cloned()
            .collect();
        Self {
            entries,
            keys,
            buttons,
            origins,
        }
    }

    pub(crate) fn has_origin(&self, origin: &str) -> bool {
        self.origins.contains(origin)
    }
}

pub(super) fn item(view: &Snapshot, index: usize) -> Option<&Item> {
    view.bookmarks.entries.get(index)
}

pub(super) fn key(view: &Snapshot, index: usize) -> Option<&BookmarkBarKey> {
    view.bookmarks.keys.get(index).and_then(Option::as_ref)
}

pub(crate) fn item_at(hwnd: HWND, index: usize, state: &State) -> Option<Item> {
    let view = host(hwnd)?.view.borrow().clone()?;
    let item = item(&view, index)?;
    let current = bookmark_bar_order::key(state, item)?;
    (key(&view, index) == Some(&current)).then(|| item.clone())
}

pub(crate) fn overflow(hwnd: HWND) -> Vec<Item> {
    let Some(owner) = host(hwnd) else {
        return Vec::new();
    };
    let Some(view) = owner.view.borrow().clone() else {
        return Vec::new();
    };
    let first = owner.resize.layout.borrow().as_ref().map_or_else(
        || visible_count(&view.layout),
        |(layout, _)| visible_count(layout),
    );
    view.bookmarks.entries[first..].to_vec()
}

fn visible_count(layout: &ui::Layout) -> usize {
    layout
        .hits
        .iter()
        .filter(|(_, action)| matches!(action, Action::BookmarkBarItem(_)))
        .count()
}

impl App {
    pub(crate) fn refresh_bookmark_bar(&mut self) {
        if self.profile.private {
            return;
        }
        let projection = Projection::new(&self.state);
        ui::icons::retain_bookmark_origins(&projection.origins);
        for window in &self.state.session.windows {
            for tab in &window.tabs {
                if ui::icons::contains(tab.id) {
                    let origin = navigation::origin(&tab.url);
                    if projection.has_origin(&origin) {
                        ui::icons::remember_bookmark(tab.id, origin);
                    }
                }
            }
        }
        self.bookmark_bar = Rc::new(projection);
        crate::bookmark_folders::sync(&self.state);
        for frame in self.frames.values() {
            frame.invalidate_side_panel(model::SidePanelSection::Bookmarks);
        }
    }
}

impl Frame {
    pub(crate) fn set_bookmark_bar(&self, projection: &Rc<Projection>) {
        if !self.host.private && !Rc::ptr_eq(&self.host.bookmarks.borrow(), projection) {
            self.host.bookmarks.replace(Rc::clone(projection));
        }
    }

    pub(crate) fn redraw_bookmark_icons(&self, origin: &str) {
        if let Some(view) = self.host.view.borrow().as_ref() {
            for &(rect, action) in &view.layout.hits {
                if let Action::BookmarkBarItem(index) = action {
                    if view.bookmarks.buttons[index].origin.as_deref() == Some(origin) {
                        unsafe { super::InvalidateRect(self.hwnd, &rect, 0) };
                    }
                }
            }
        }
    }
}
