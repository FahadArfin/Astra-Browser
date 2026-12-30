//! Bookmark folder contents shared by the native menus and drag flyouts.

use crate::{
    frame::{bookmark_bar::Item, label},
    import_adapter::{bookmark_folder_path, bookmark_path},
};
use model::{Link, State};
use std::{cell::RefCell, collections::HashMap, rc::Rc};
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, DestroyMenu, HMENU, MF_GRAYED, MF_POPUP, MF_STRING,
        TPM_LEFTALIGN,
    },
};

pub(super) struct Entry {
    pub(super) title: String,
    pub(super) item: Item,
}

#[derive(Default)]
pub(super) struct Contents {
    folders: HashMap<String, Rc<[Entry]>>,
}

thread_local! {
    static CONTENTS: RefCell<Option<Rc<Contents>>> = const { RefCell::new(None) };
}

pub(super) fn sync(state: &State) {
    CONTENTS.with(|contents| contents.replace(Some(Rc::new(Contents::from_state(state)))));
}

pub(super) fn current() -> Option<Rc<Contents>> {
    CONTENTS.with(|contents| contents.borrow().clone())
}

fn title(text: &str, fallback: &str) -> String {
    let display = label(text);
    if display.trim().is_empty() {
        label(fallback)
    } else {
        display
    }
}

fn link_title(link: &Link) -> String {
    title(&link.title, &link.url)
}

fn folder_title(path: &str) -> String {
    let parts = bookmark_path(path);
    title(parts.last().map_or("", String::as_str), "(Untitled folder)")
}

impl Contents {
    fn from_state(state: &State) -> Self {
        let mut folders: HashMap<String, Vec<Entry>> = HashMap::new();
        for path in state
            .bookmark_folders
            .iter()
            .chain(state.bookmarks.iter().map(|link| &link.folder))
            .filter(|path| !path.is_empty())
        {
            if folders.contains_key(path) {
                continue;
            }
            let mut parent = String::new();
            for name in bookmark_path(path) {
                let mut child = parent.clone();
                if !child.is_empty() {
                    child.push('/');
                }
                child.push_str(&bookmark_folder_path(std::slice::from_ref(&name)));
                if !folders.contains_key(&child) {
                    if !parent.is_empty() {
                        folders.entry(parent).or_default().push(Entry {
                            title: title(&name, "(Untitled folder)"),
                            item: Item::Folder(child.clone()),
                        });
                    }
                    folders.entry(child.clone()).or_default();
                }
                parent = child;
            }
        }
        for (index, link) in state.bookmarks.iter().enumerate() {
            if !link.folder.is_empty() {
                let rows = if let Some(rows) = folders.get_mut(&link.folder) {
                    rows
                } else {
                    let path = bookmark_folder_path(&bookmark_path(&link.folder));
                    folders.entry(path).or_default()
                };
                rows.push(Entry {
                    title: link_title(link),
                    item: Item::Link(index),
                });
            }
        }
        Self {
            folders: folders
                .into_iter()
                .map(|(path, entries)| (path, entries.into()))
                .collect(),
        }
    }

    pub(super) fn entries(&self, folder: &str) -> Option<Rc<[Entry]>> {
        self.folders.get(folder).cloned()
    }
}

struct Menu(HMENU);

impl Menu {
    fn new() -> Option<Self> {
        let menu = unsafe { CreatePopupMenu() };
        if menu.is_null() {
            return None;
        }
        Some(Self(menu))
    }

    fn append(&self, flags: u32, id: usize, label: &str) -> bool {
        let label = label.replace('&', "&&");
        let label: Vec<u16> = label.encode_utf16().chain([0]).collect();
        unsafe { AppendMenuW(self.0, flags, id, label.as_ptr()) != 0 }
    }

    fn folder(&self, contents: &Contents, folder: &str, depth: usize) {
        // Imported browser folders support 32 levels. Bound native submenu
        // construction even when profiles contain manually authored paths.
        if depth < 64 {
            if let Some(entries) = contents.entries(folder).filter(|rows| !rows.is_empty()) {
                for entry in entries.iter() {
                    self.item(contents, &entry.item, &entry.title, depth);
                }
                return;
            }
        }
        self.append(MF_GRAYED, 0, "No bookmarks");
    }

    fn item(&self, contents: &Contents, item: &Item, title: &str, depth: usize) {
        match item {
            Item::Link(index) => {
                self.append(MF_STRING, index + 1, title);
            }
            Item::Folder(path) => {
                if let Some(child) = Self::new() {
                    child.folder(contents, path, depth + 1);
                    if self.append(MF_POPUP, child.0 as usize, title) {
                        // USER32 destroys attached submenus with their parent.
                        std::mem::forget(child);
                    }
                }
            }
        }
    }

    fn show(&self, hwnd: HWND, anchor: RECT) -> Option<usize> {
        let anchor = POINT {
            x: anchor.left,
            y: anchor.bottom,
        };
        unsafe { ui::menu::track_popup(hwnd, self.0, anchor, TPM_LEFTALIGN) }
            .checked_sub(1)
            .map(|id| id as usize)
    }
}

impl Drop for Menu {
    fn drop(&mut self) {
        unsafe { DestroyMenu(self.0) };
    }
}

pub(super) fn show_bookmark_folder(
    hwnd: HWND,
    state: &State,
    path: &str,
    anchor: RECT,
) -> Option<usize> {
    let contents = current().unwrap_or_else(|| Rc::new(Contents::from_state(state)));
    let menu = Menu::new()?;
    menu.folder(&contents, path, 0);
    menu.show(hwnd, anchor)
}

pub(super) fn show_bookmark_overflow(
    hwnd: HWND,
    state: &State,
    items: &[Item],
    anchor: RECT,
) -> Option<usize> {
    let contents = current().unwrap_or_else(|| Rc::new(Contents::from_state(state)));
    let menu = Menu::new()?;
    for item in items {
        match item {
            Item::Link(index) => {
                if let Some(link) = state.bookmarks.get(*index) {
                    menu.item(&contents, item, &link_title(link), 0);
                }
            }
            Item::Folder(path) => menu.item(&contents, item, &folder_title(path), 0),
        }
    }
    menu.show(hwnd, anchor)
}
