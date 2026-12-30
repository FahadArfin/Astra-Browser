use super::{bookmark_bar, bookmark_folder, null_mut, pixels, same_rect, Snapshot};
use crate::{bookmark_bar_order::Destination, queue, Msg};
use model::{Action, BookmarkBarKey};
use std::cell::{Cell, RefCell};
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Gdi::{InvalidateRect, PtInRect},
    UI::WindowsAndMessaging::{LoadCursorW, SetCursor, IDC_NO, IDC_SIZEALL},
};

#[derive(Default)]
pub(super) struct Drag {
    source: RefCell<Option<BookmarkBarKey>>,
    marker: Cell<Option<RECT>>,
}

#[derive(Clone, Copy)]
enum Target<'a> {
    Beside(&'a BookmarkBarKey, bool, RECT),
    Folder(&'a str, RECT),
}

impl Drag {
    pub(super) fn press(&self, view: &Snapshot, index: usize) {
        self.source.replace(bookmark_bar::key(view, index).cloned());
    }

    pub(super) fn same_item(&self, view: &Snapshot, index: usize) -> bool {
        bookmark_bar::key(view, index).is_some_and(|key| self.source.borrow().as_ref() == Some(key))
    }

    pub(super) fn marker(&self) -> Option<RECT> {
        self.marker.get()
    }

    pub(super) unsafe fn feedback(
        &self,
        hwnd: HWND,
        view: &Snapshot,
        layout: &ui::Layout,
        p: POINT,
    ) {
        let target = self
            .source
            .borrow()
            .as_ref()
            .and_then(|source| target(view, layout, source, p));
        let (marker, folder) = match target {
            Some(Target::Beside(_, _, marker)) => (Some(marker), None),
            Some(Target::Folder(path, rect)) => (None, Some((path, rect))),
            None => (None, None),
        };
        self.set_marker(hwnd, marker);
        bookmark_folder::drag_hover(hwnd, p, folder);
        let allowed = target.is_some() || bookmark_folder::drag_destination(hwnd, p).is_some();
        SetCursor(LoadCursorW(
            null_mut(),
            if allowed { IDC_SIZEALL } else { IDC_NO },
        ));
    }

    pub(super) unsafe fn release(
        &self,
        hwnd: HWND,
        view: &Snapshot,
        layout: &ui::Layout,
        wid: u64,
        p: POINT,
    ) {
        let Some(source) = self.source.take() else {
            return;
        };
        let destination = bookmark_folder::drag_destination(hwnd, p)
            .map(Destination::Folder)
            .or_else(|| match target(view, layout, &source, p)? {
                Target::Beside(anchor, after, _) => Some(Destination::Beside {
                    anchor: anchor.clone(),
                    after,
                }),
                Target::Folder(path, _) => Some(Destination::Folder(path.to_owned())),
            });
        if let Some(destination) = destination {
            queue(Msg::BookmarkBarMove(wid, source, destination));
        }
    }

    pub(super) unsafe fn clear(&self, hwnd: HWND) {
        self.source.take();
        self.set_marker(hwnd, None);
        bookmark_folder::end_drag(hwnd);
    }

    unsafe fn set_marker(&self, hwnd: HWND, marker: Option<RECT>) {
        let previous = self.marker.replace(marker);
        if let (Some(previous), Some(marker)) = (previous, marker) {
            if same_rect(previous, marker) {
                return;
            }
        }
        for rect in [previous, marker].iter().flatten() {
            InvalidateRect(hwnd, rect, 0);
        }
    }
}

fn target<'a>(
    view: &'a Snapshot,
    layout: &ui::Layout,
    source: &BookmarkBarKey,
    p: POINT,
) -> Option<Target<'a>> {
    if unsafe { PtInRect(&layout.bookmark_bar, p) } == 0 {
        return None;
    }
    let mut buttons = layout.hits.iter().filter_map(|(rect, action)| {
        let Action::BookmarkBarItem(index) = action else {
            return None;
        };
        bookmark_bar::key(view, *index).map(|key| (*rect, key))
    });
    let (rect, key) = buttons
        .clone()
        .find(|(rect, _)| p.x < rect.right)
        .or_else(|| buttons.next_back())?;
    if key == source {
        return None;
    }
    let width = rect.right - rect.left;
    let offset = p.x - rect.left;
    if let BookmarkBarKey::Folder(path) = key {
        if offset >= width / 4 && offset < width - width / 4 {
            return Some(Target::Folder(path, rect));
        }
    }
    let after = offset >= width / 2;
    let x = if after { rect.right } else { rect.left };
    let stroke = pixels(2, view.geometry.2).max(1);
    let marker = RECT {
        left: x - stroke / 2,
        right: x + (stroke + 1) / 2,
        ..rect
    };
    Some(Target::Beside(key, after, marker))
}
