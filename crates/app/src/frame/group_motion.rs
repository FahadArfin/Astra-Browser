use super::{motion, InvalidateRect, KillTimer, Rc, RefCell, SetTimer, Snapshot, HWND, RECT};
use model::Window;
use std::time::Instant;

pub(super) const TIMER: usize = 0xa52c;
const SECONDS: f32 = 0.2;

struct Slide {
    old: Rc<ui::Layout>,
    window: Rc<Window>,
    gid: u64,
    closing: bool,
    start: Instant,
    from: f32,
}
impl Slide {
    fn progress(&self) -> f32 {
        let t = (self.start.elapsed().as_secs_f32() / SECONDS).min(1.0);
        self.from + (1.0 - self.from) * t * t * (3.0 - 2.0 * t)
    }
}

#[derive(Default)]
pub(super) struct GroupMotion {
    slide: RefCell<Option<Slide>>,
    drag: RefCell<Option<Rc<ui::Layout>>>,
}

fn repaint(hwnd: HWND, view: &Snapshot) {
    let mut r = RECT {
        left: 0,
        top: 0,
        right: view.geometry.0,
        bottom: view.layout.toolbar_bottom(),
    };
    if view.settings.vertical {
        r.right = view.layout.content.left;
        r.bottom = view.geometry.1;
    }
    unsafe {
        InvalidateRect(hwnd, &r, 0);
    }
}

impl GroupMotion {
    pub(super) fn change(&self, hwnd: HWND, prev: &Snapshot, next: &Snapshot) {
        let previous = self.slide.borrow_mut().take();
        if previous.is_some() {
            unsafe {
                KillTimer(hwnd, TIMER);
            }
        }
        if prev.geometry != next.geometry
            || next.geometry.3
            || prev.settings.vertical != next.settings.vertical
        {
            return;
        }
        let Some(group) = next.window.groups.iter().find(|g| {
            prev.window
                .groups
                .iter()
                .any(|old| old.id == g.id && old.collapsed != g.collapsed)
        }) else {
            return;
        };
        if !motion::animations_enabled() {
            return;
        }
        let from = previous
            .filter(|s| s.gid == group.id && s.closing != group.collapsed)
            .map_or(0., |s| 1. - s.progress());
        let mut window = next.window.clone();
        if group.collapsed {
            let combined = Rc::make_mut(&mut window);
            for tab in prev.window.group_tabs(group.id) {
                if !combined.tabs.iter().any(|t| t.id == tab.id) {
                    combined.tabs.push(tab.clone());
                }
            }
        }
        if unsafe { SetTimer(hwnd, TIMER, 12, None) } != 0 {
            *self.slide.borrow_mut() = Some(Slide {
                old: prev.layout.clone(),
                window,
                gid: group.id,
                closing: group.collapsed,
                start: Instant::now(),
                from,
            });
            repaint(hwnd, next);
        }
    }
    pub(super) fn tick(&self, hwnd: HWND, view: &Snapshot) {
        if self
            .slide
            .borrow()
            .as_ref()
            .is_none_or(|s| s.progress() >= 1.)
        {
            self.slide.borrow_mut().take();
            unsafe {
                KillTimer(hwnd, TIMER);
            }
        }
        repaint(hwnd, view);
    }
    pub(super) fn preview(&self, hwnd: HWND, view: &Snapshot, layout: Option<ui::Layout>) {
        self.drag.replace(layout.map(Rc::new));
        repaint(hwnd, view);
    }
    pub(super) fn clear_drag(&self, hwnd: HWND, view: &Snapshot) {
        if self.drag.borrow_mut().take().is_some() {
            repaint(hwnd, view);
        }
    }
    pub(super) fn frame(&self, view: &Snapshot) -> Option<(Rc<ui::Layout>, Rc<Window>)> {
        if let Some(layout) = self.drag.borrow().as_ref() {
            return Some((layout.clone(), view.window.clone()));
        }
        let slide = self.slide.borrow();
        let s = slide.as_ref()?;
        let layout = view
            .layout
            .group_slide(&s.old, &s.window, s.gid, s.closing, s.progress())?;
        Some((Rc::new(layout), s.window.clone()))
    }
}

use super::{
    boundary_marker, drag_preview, in_tab_strip, null_mut, queue, tab_drop_target,
    update_tab_drop_marker, Action, ClientToScreen, Host, LoadCursorW, Msg, SetCursor,
    TabDropMarker, TabDropTarget, IDC_NO, IDC_SIZEALL, POINT,
};

/// Resolve a label or any of its members to the outside edge of the entire group.
/// Include hidden members in the model index, but only drawn controls in the marker.
fn destination(view: &Snapshot, p: POINT, pinned: bool) -> (usize, Option<RECT>) {
    let axis = |r: RECT| {
        if view.settings.vertical {
            (r.top, r.bottom)
        } else {
            (r.left, r.right)
        }
    };
    let pos = if view.settings.vertical { p.y } else { p.x };
    let mut blocks: Vec<(Action, RECT)> = Vec::new();
    for &(r, a) in &view.layout.hits {
        if !in_tab_strip(
            &view.layout,
            POINT {
                x: r.left,
                y: r.top,
            },
        ) {
            continue;
        }
        let key = match a {
            Action::Select(id) => view
                .window
                .tabs
                .iter()
                .find(|t| t.id == id)
                .and_then(|t| t.group)
                .map_or(a, Action::ToggleGroup),
            Action::ToggleGroup(_) => a,
            _ => continue,
        };
        if let Some((_, last)) = blocks.last_mut().filter(|(k, _)| *k == key) {
            last.left = last.left.min(r.left);
            last.right = last.right.max(r.right);
            last.top = last.top.min(r.top);
            last.bottom = last.bottom.max(r.bottom);
        } else {
            blocks.push((key, r));
        }
    }
    let mut result = None;
    for (key, r) in blocks {
        let member = |t: &super::TabPosition| {
            t.in_workspace
                && t.pinned == pinned
                && match key {
                    Action::Select(id) => t.id == id,
                    Action::ToggleGroup(g) => t.group == Some(g),
                    _ => false,
                }
        };
        let (lo, hi) = axis(r);
        let after = pos >= (lo + hi) / 2;
        let index = if after {
            view.tab_order.iter().rposition(member).map(|i| i + 1)
        } else {
            view.tab_order.iter().position(member)
        };
        if let Some(i) = index {
            result = Some((i, Some(boundary_marker(view, r, after))));
            if pos < hi {
                break;
            }
        }
    }
    result.unwrap_or_else(|| {
        let index = if pinned { 0 } else { view.tab_order.len() };
        let marker = view
            .layout
            .hits
            .iter()
            .find(|(_, a)| *a == Action::NewTab)
            .map(|(r, _)| boundary_marker(view, *r, false));
        (index, marker)
    })
}

pub(super) unsafe fn drag(
    hwnd: HWND,
    state: &Host,
    view: &Snapshot,
    gid: u64,
    start: POINT,
    p: POINT,
    release: bool,
) {
    let target = tab_drop_target(hwnd, state, view, None, p);
    let wid = view.window.id;
    let mut marker = None;
    let mut preview = None;
    let mut allowed = true;
    if !matches!(target, Some(TabDropTarget::Detach)) {
        drag_preview::hide(hwnd);
    }
    match target {
        Some(TabDropTarget::Window(dest, _, Some(_))) if dest == hwnd => {
            let delta = if view.settings.vertical {
                p.y - start.y
            } else {
                p.x - start.x
            };
            if let Some((layout, anchor)) = view.layout.group_drag(&view.window, gid, delta) {
                if release {
                    if let Some((a, after)) = anchor {
                        queue(Msg::MoveGroup(wid, gid, a, after));
                    }
                } else {
                    preview = Some(layout);
                }
            }
        }
        Some(TabDropTarget::Window(dest, target, Some(at))) => {
            let pinned = view
                .tab_order
                .iter()
                .filter(|t| t.group == Some(gid))
                .all(|t| t.pinned);
            let (index, bounds) = destination(&target, at, pinned);
            if release {
                queue(Msg::TransferGroup(wid, gid, target.window.id, index));
            } else {
                marker = bounds.map(|rect| TabDropMarker {
                    source: hwnd,
                    destination: dest,
                    rect,
                });
            }
        }
        Some(TabDropTarget::Detach) => {
            let mut screen = p;
            if ClientToScreen(hwnd, &mut screen) != 0 {
                if release {
                    queue(Msg::TearGroup(wid, gid, screen.x, screen.y));
                } else if let Some(group) = view.window.groups.iter().find(|g| g.id == gid) {
                    let count = view
                        .tab_order
                        .iter()
                        .filter(|t| t.group == Some(gid))
                        .count();
                    let title = format!(
                        "{} · {count} {}",
                        group.name,
                        if count == 1 { "tab" } else { "tabs" }
                    );
                    drag_preview::show(
                        hwnd,
                        screen,
                        view.geometry.2,
                        &title,
                        gid,
                        ui::theme::Theme::for_window(hwnd).dark,
                    );
                }
            }
        }
        _ => allowed = false,
    }
    if !release {
        state.group_motion.preview(hwnd, view, preview);
        update_tab_drop_marker(marker);
        SetCursor(LoadCursorW(
            null_mut(),
            if allowed { IDC_SIZEALL } else { IDC_NO },
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn group_drop_uses_outer_boundaries_even_when_members_are_hidden() {
        let mut s = model::Session::default();
        let w = s.new_window(String::new());
        let a = s.new_tab(w, String::new(), false);
        let b = s.new_tab(w, String::new(), false);
        let gid = s.create_group(a, "Group".into(), "blue".into()).unwrap();
        s.set_group(b, Some(gid));
        s.new_tab(w, String::new(), false);
        for collapsed in [false, true] {
            s.window_mut(w).unwrap().groups[0].collapsed = collapsed;
            for vertical in [false, true] {
                let settings = model::Settings {
                    vertical,
                    ..Default::default()
                };
                let view = Snapshot::new(
                    s.window(w).unwrap(),
                    &settings,
                    (1280, 800, 96, false),
                    None,
                );
                let bounds = |a| {
                    view.layout
                        .hits
                        .iter()
                        .find(|(_, action)| *action == a)
                        .unwrap()
                        .0
                };
                let head = bounds(Action::ToggleGroup(gid));
                let tail = if collapsed {
                    head
                } else {
                    bounds(Action::Select(b))
                };
                assert_eq!(
                    destination(
                        &view,
                        POINT {
                            x: head.left + 1,
                            y: head.top + 1
                        },
                        false
                    )
                    .0,
                    1
                );
                assert_eq!(
                    destination(
                        &view,
                        POINT {
                            x: tail.right - 1,
                            y: tail.bottom - 1
                        },
                        false
                    )
                    .0,
                    3
                );
            }
        }
    }
}
