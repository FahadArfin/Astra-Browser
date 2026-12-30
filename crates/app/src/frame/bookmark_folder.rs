//! Non-activating folder flyouts during a captured bookmark drag.

use super::{bookmark_bar::Item, host, monitor_info, pixels, same_rect, wide};
use crate::bookmark_folders::{self, Entry};
use std::{
    cell::{Cell, RefCell},
    mem::size_of,
    ptr::{null, null_mut},
    rc::Rc,
    time::{Duration, Instant},
};
use ui::theme::Theme;
use windows_sys::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{Input::KeyboardAndMouse::GetCapture, WindowsAndMessaging::*},
    },
};

pub(super) const TIMER: usize = 0xa573;
const FLYOUT_CLASS: PCWSTR = w!("AstraBookmarkDragFlyout");
const EXPAND_DELAY: u32 = 450;
const SCROLL_DELAY: u32 = 110;
const BORDER: i32 = 1;

pub(super) unsafe fn class() -> WNDCLASSEXW {
    WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_DROPSHADOW,
        lpfnWndProc: Some(window_proc),
        hInstance: GetModuleHandleW(null()),
        lpszClassName: FLYOUT_CLASS,
        ..Default::default()
    }
}

#[derive(Default)]
pub(super) struct DragFlyouts {
    pending: RefCell<Option<Pending>>,
    panels: RefCell<Vec<Rc<Panel>>>,
}

struct Pending {
    target: Target,
    bounds: RECT,
    armed: Instant,
}

#[derive(PartialEq)]
enum Target {
    Expand { path: String, keep: usize },
    Scroll { index: usize, forward: bool },
}

impl Target {
    fn delay(&self) -> u32 {
        match self {
            Self::Expand { .. } => EXPAND_DELAY,
            Self::Scroll { .. } => SCROLL_DELAY,
        }
    }
}

struct Panel {
    hwnd: HWND,
    path: String,
    bounds: RECT,
    entries: Rc<[Entry]>,
    row_height: i32,
    capacity: usize,
    first: Cell<usize>,
    hot: Cell<Option<usize>>,
}

enum Row<'a> {
    Entry(&'a Entry),
    Empty,
    Scroll { forward: bool, enabled: bool },
}

impl Panel {
    fn row(&self, slot: usize) -> Row<'_> {
        if self.entries.len() > self.capacity {
            if slot == 0 || slot == self.capacity + 1 {
                let forward = slot != 0;
                let first = self.first.get();
                let enabled = if forward {
                    first + self.capacity < self.entries.len()
                } else {
                    first != 0
                };
                return Row::Scroll { forward, enabled };
            }
            return Row::Entry(&self.entries[self.first.get() + slot - 1]);
        }
        self.entries.get(slot).map_or(Row::Empty, Row::Entry)
    }

    fn row_at(&self, point: POINT) -> Option<usize> {
        let top = point.y - self.bounds.top - BORDER;
        let height = self.bounds.bottom - self.bounds.top - 2 * BORDER;
        (top >= 0 && top < height).then_some((top / self.row_height) as usize)
    }

    fn row_bounds(&self, slot: usize) -> RECT {
        let mut bounds = self.bounds;
        bounds.top += BORDER + slot as i32 * self.row_height;
        bounds.bottom = bounds.top + self.row_height;
        bounds
    }

    unsafe fn highlight(&self, slot: Option<usize>) {
        if self.hot.replace(slot) != slot {
            InvalidateRect(self.hwnd, null(), 0);
        }
    }

    unsafe fn scroll(&self, forward: bool) {
        let first = self.first.get();
        let max = self.entries.len().saturating_sub(self.capacity);
        let next = if forward {
            (first + 1).min(max)
        } else {
            first.saturating_sub(1)
        };
        if self.first.replace(next) != next {
            InvalidateRect(self.hwnd, null(), 0);
        }
    }
}

fn inside(bounds: RECT, point: POINT) -> bool {
    (bounds.left..bounds.right).contains(&point.x) && (bounds.top..bounds.bottom).contains(&point.y)
}

unsafe fn screen_point(owner: HWND, mut point: POINT) -> Option<POINT> {
    (ClientToScreen(owner, &mut point) != 0).then_some(point)
}

unsafe fn screen_rect(owner: HWND, bounds: RECT) -> Option<RECT> {
    let start = screen_point(
        owner,
        POINT {
            x: bounds.left,
            y: bounds.top,
        },
    )?;
    let end = screen_point(
        owner,
        POINT {
            x: bounds.right,
            y: bounds.bottom,
        },
    )?;
    Some(RECT {
        left: start.x,
        top: start.y,
        right: end.x,
        bottom: end.y,
    })
}

pub(super) fn drag_hover(owner: HWND, point: POINT, folder: Option<(&str, RECT)>) {
    let Some(state) = host(owner) else { return };
    unsafe {
        let folder =
            folder.and_then(|(path, bounds)| screen_rect(owner, bounds).map(|r| (path, r)));
        if let Some(point) = screen_point(owner, point) {
            state.bookmark_flyouts.hover(owner, point, folder);
        }
    }
}

pub(super) fn drag_destination(owner: HWND, point: POINT) -> Option<String> {
    let point = unsafe { screen_point(owner, point) }?;
    let owner = host(owner)?;
    let (_, panel) = owner.bookmark_flyouts.panel_at(point)?;
    match panel.row(panel.row_at(point)?) {
        Row::Entry(Entry {
            item: Item::Folder(path),
            ..
        }) => Some(path.clone()),
        Row::Entry(_) | Row::Empty => Some(panel.path.clone()),
        Row::Scroll { .. } => None,
    }
}

pub(super) fn end_drag(owner: HWND) {
    if let Some(state) = host(owner) {
        unsafe {
            state.bookmark_flyouts.clear_target(owner);
            state.bookmark_flyouts.trim(0);
        }
    }
}

impl DragFlyouts {
    fn panel_for_window(&self, hwnd: HWND) -> Option<Rc<Panel>> {
        self.panels
            .borrow()
            .iter()
            .find(|p| p.hwnd == hwnd)
            .cloned()
    }

    fn panel_at(&self, point: POINT) -> Option<(usize, Rc<Panel>)> {
        self.panels
            .borrow()
            .iter()
            .enumerate()
            .rev()
            .find(|(_, panel)| inside(panel.bounds, point))
            .map(|(index, panel)| (index, panel.clone()))
    }

    unsafe fn clear_target(&self, owner: HWND) {
        if self.pending.take().is_some() {
            KillTimer(owner, TIMER);
        }
    }

    unsafe fn target(&self, owner: HWND, target: Target, bounds: RECT) {
        if self
            .pending
            .borrow()
            .as_ref()
            .is_some_and(|pending| pending.target == target && same_rect(pending.bounds, bounds))
        {
            return;
        }
        self.clear_target(owner);
        if SetTimer(owner, TIMER, target.delay(), None) != 0 {
            self.pending.replace(Some(Pending {
                target,
                bounds,
                armed: Instant::now(),
            }));
        }
    }

    unsafe fn trim(&self, keep: usize) {
        let removed = {
            let mut panels = self.panels.borrow_mut();
            let keep = keep.min(panels.len());
            panels.split_off(keep)
        };
        for panel in removed.iter().rev() {
            DestroyWindow(panel.hwnd);
        }
    }

    unsafe fn hover(&self, owner: HWND, point: POINT, folder: Option<(&str, RECT)>) {
        if let Some((index, panel)) = self.panel_at(point) {
            let slot = panel.row_at(point);
            panel.highlight(slot);
            if let Some(slot) = slot {
                let bounds = panel.row_bounds(slot);
                match panel.row(slot) {
                    Row::Entry(Entry {
                        item: Item::Folder(path),
                        ..
                    }) => {
                        self.hover_folder(owner, path, index + 1, bounds);
                        return;
                    }
                    Row::Scroll {
                        forward,
                        enabled: true,
                    } => {
                        self.trim(index + 1);
                        self.target(owner, Target::Scroll { index, forward }, bounds);
                        return;
                    }
                    _ => {}
                }
            }
            self.clear_target(owner);
            self.trim(index + 1);
        } else if let Some((path, bounds)) = folder {
            self.hover_folder(owner, path, 0, bounds);
        } else {
            self.clear_target(owner);
            self.trim(0);
        }
    }

    unsafe fn hover_folder(&self, owner: HWND, path: &str, keep: usize, bounds: RECT) {
        if self
            .panels
            .borrow()
            .get(keep)
            .is_some_and(|panel| panel.path == path)
        {
            self.clear_target(owner);
            self.trim(keep + 1);
        } else {
            self.trim(keep);
            self.target(
                owner,
                Target::Expand {
                    path: path.to_owned(),
                    keep,
                },
                bounds,
            );
        }
    }

    pub(super) unsafe fn timer(&self, owner: HWND, dpi: u32) {
        KillTimer(owner, TIMER);
        let Some(pending) = self.pending.take() else {
            return;
        };
        let mut point = POINT::default();
        if GetCapture() != owner || GetCursorPos(&mut point) == 0 || !inside(pending.bounds, point)
        {
            return;
        }
        let remaining = Duration::from_millis(u64::from(pending.target.delay()))
            .saturating_sub(pending.armed.elapsed());
        if !remaining.is_zero() {
            if SetTimer(owner, TIMER, remaining.as_millis() as u32 + 1, None) != 0 {
                self.pending.replace(Some(pending));
            }
            return;
        }
        match pending.target {
            Target::Expand { path, keep } => {
                self.show(owner, path, pending.bounds, keep != 0, dpi);
            }
            Target::Scroll { index, forward } => {
                let panel = self.panels.borrow().get(index).cloned();
                if let Some(panel) = panel {
                    panel.scroll(forward);
                    self.hover(owner, point, None);
                }
            }
        }
    }

    unsafe fn show(&self, owner: HWND, path: String, anchor: RECT, nested: bool, dpi: u32) {
        let Some(entries) =
            bookmark_folders::current().and_then(|contents| contents.entries(&path))
        else {
            return;
        };
        let monitor = MonitorFromRect(&anchor, MONITOR_DEFAULTTONEAREST);
        let Some(info) = monitor_info(monitor) else {
            return;
        };
        let work = info.rcWork;
        let row_height = pixels(25, dpi).max(1);
        let width = pixels(250, dpi).min(work.right - work.left).max(1);
        let available_height = if nested {
            work.bottom - work.top
        } else {
            (work.bottom - anchor.bottom).max(anchor.top - work.top)
        };
        let slots = ((available_height - 2 * BORDER) / row_height).max(0) as usize;
        if slots < 3 {
            return;
        }
        let capacity = if entries.len() > slots {
            slots - 2
        } else {
            slots
        };
        let visible = if entries.len() > capacity {
            capacity + 2
        } else {
            entries.len().max(1)
        };
        let height = visible as i32 * row_height + 2 * BORDER;
        let x = if !nested {
            anchor.left
        } else if anchor.right + width <= work.right {
            anchor.right
        } else {
            anchor.left - width
        };
        let y = if nested {
            anchor.top
        } else if anchor.bottom + height <= work.bottom {
            anchor.bottom
        } else {
            anchor.top - height
        };
        let x = x.clamp(work.left, work.right - width);
        let y = y.clamp(work.top, work.bottom - height);
        let popup = CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT,
            FLYOUT_CLASS,
            null(),
            WS_POPUP,
            x,
            y,
            width,
            height,
            owner,
            null_mut(),
            GetModuleHandleW(null()),
            null(),
        );
        if !popup.is_null() {
            let panel = Rc::new(Panel {
                hwnd: popup,
                path,
                bounds: RECT {
                    left: x,
                    top: y,
                    right: x + width,
                    bottom: y + height,
                },
                entries,
                row_height,
                capacity,
                first: Cell::default(),
                hot: Cell::default(),
            });
            self.panels.borrow_mut().push(panel);
            ShowWindow(popup, SW_SHOWNOACTIVATE);
        }
    }
}

unsafe fn fill(dc: HDC, rect: &RECT, color: u32) {
    SetDCBrushColor(dc, color);
    FillRect(dc, rect, GetStockObject(DC_BRUSH));
}

unsafe fn paint(popup: HWND, owner: HWND, panel: &Panel) {
    let mut ps = PAINTSTRUCT::default();
    let dc = BeginPaint(popup, &mut ps);
    if !dc.is_null() {
        let mut bounds = RECT::default();
        GetClientRect(popup, &mut bounds);
        let theme = Theme::for_window(owner);
        fill(dc, &bounds, theme.edge);
        InflateRect(&mut bounds, -BORDER, -BORDER);
        fill(dc, &bounds, theme.surface);
        let font = host(owner).map_or(null_mut(), |host| host.edit_font.get().1);
        let old_font = if font.is_null() {
            null_mut()
        } else {
            SelectObject(dc, font)
        };
        SetBkMode(dc, TRANSPARENT as i32);
        let slots = (bounds.bottom - bounds.top) / panel.row_height;
        for slot in 0..slots {
            let row = panel.row(slot as usize);
            let mut rect = RECT {
                top: bounds.top + slot * panel.row_height,
                bottom: bounds.top + (slot + 1) * panel.row_height,
                ..bounds
            };
            let (title, color, arrow) = match row {
                Row::Entry(entry) => (
                    entry.title.as_str(),
                    theme.text,
                    matches!(entry.item, Item::Folder(_)),
                ),
                Row::Empty => ("No bookmarks", theme.muted, false),
                Row::Scroll { forward, enabled } => (
                    if forward { "Scroll down" } else { "Scroll up" },
                    if enabled { theme.text } else { theme.muted },
                    false,
                ),
            };
            let text_color = if panel.hot.get() == Some(slot as usize) {
                fill(dc, &rect, theme.hover);
                theme.hover_text
            } else {
                color
            };
            let inset = panel.row_height / 3;
            rect.left += inset;
            rect.right -= inset;
            SetTextColor(dc, text_color);
            let flags = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS;
            if arrow {
                DrawTextW(dc, w!("›"), -1, &mut rect, flags | DT_RIGHT);
                rect.right -= inset * 2;
            }
            DrawTextW(dc, wide(title).as_ptr(), -1, &mut rect, flags);
        }
        if !old_font.is_null() {
            SelectObject(dc, old_font);
        }
    }
    EndPaint(popup, &ps);
}

unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match message {
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_NCHITTEST => HTTRANSPARENT as LRESULT,
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let owner = GetWindow(hwnd, GW_OWNER);
            let panel = host(owner).and_then(|host| host.bookmark_flyouts.panel_for_window(hwnd));
            if let Some(panel) = panel {
                paint(hwnd, owner, &panel);
                return 0;
            }
            DefWindowProcW(hwnd, message, wp, lp)
        }
        _ => DefWindowProcW(hwnd, message, wp, lp),
    }
}
