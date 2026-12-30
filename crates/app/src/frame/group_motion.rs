use super::{motion, InvalidateRect, Rc, RefCell, Snapshot, HWND, RECT};
use model::Window;
use std::time::Instant;

pub(super) const TIMER: usize = 0xa52c;
const SECONDS: f32 = 0.2;

struct LeadOut {
    layout: Rc<ui::Layout>,
    window: Rc<Window>,
    gid: u64,
}

struct Slide {
    lead_out: Option<LeadOut>,
    old: Rc<ui::Layout>,
    window: Rc<Window>,
    gid: u64,
    closing: bool,
    start: Instant,
    from: f32,
}
impl Slide {
    fn retarget_fold(&mut self, prev: &Snapshot, next: &Snapshot) -> bool {
        if !self.closing
            || prev.geometry != next.geometry
            || prev.settings.vertical != next.settings.vertical
            || prev.window.id != next.window.id
            || prev.tab_order.len() != next.tab_order.len() + 1
            || next.tab_order.iter().any(|t| t.id == prev.window.active)
            || ![prev, next].iter().all(|v| {
                v.window
                    .groups
                    .iter()
                    .any(|g| g.id == self.gid && g.collapsed)
            })
        {
            return false;
        }
        let mut window = next.window.clone();
        for tab in self.window.group_tabs(self.gid) {
            if !window.tabs.iter().any(|t| t.id == tab.id)
                && next
                    .tab_order
                    .iter()
                    .any(|t| t.id == tab.id && t.group == Some(self.gid))
            {
                Rc::make_mut(&mut window).tabs.push(tab.clone());
            }
        }
        self.window = window;
        true
    }

    fn phase(&self) -> (Option<&LeadOut>, f32) {
        let elapsed = self.start.elapsed().as_secs_f32();
        let (closing, t) = match &self.lead_out {
            Some(first) => {
                let t = elapsed / (SECONDS * 0.8);
                if t < 1. {
                    (Some(first), t)
                } else {
                    (None, (t - 1.).min(1.))
                }
            }
            None => (None, (elapsed / SECONDS).min(1.)),
        };
        (
            closing,
            self.from + (1.0 - self.from) * t * t * (3.0 - 2.0 * t),
        )
    }
    fn progress(&self) -> f32 {
        let (first, t) = self.phase();
        if first.is_some() {
            0.
        } else {
            t
        }
    }
}

#[derive(Default)]
pub(super) struct GroupMotion {
    slide: RefCell<Option<Slide>>,
    gap: RefCell<Option<Gap>>,
    flight: Cell<Option<Flight>>,
    pending: Cell<bool>,
    docked: Cell<Option<Payload>>,
    drag: RefCell<Option<GroupPreview>>,
}

struct GroupPreview {
    layout: Rc<ui::Layout>,
    anchor: Option<(Action, bool)>,
}

pub(super) fn repaint(hwnd: HWND, view: &Snapshot) {
    let mut r = RECT {
        left: 0,
        top: 0,
        right: view.geometry.0,
        bottom: view.layout.address.top,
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
    fn settle_strip(&self, hwnd: HWND, from: Rc<ui::Layout>, view: &Snapshot) {
        self.animate_to(hwnd, from, view.layout.clone());
        repaint(hwnd, view);
    }

    fn animate_to(&self, hwnd: HWND, from: Rc<ui::Layout>, to: Rc<ui::Layout>) {
        if motion::animations_enabled() && unsafe { super::start_animation(hwnd, GAP_TIMER) } {
            self.gap.replace(Some(Gap {
                from,
                to,
                started: Instant::now(),
                closing: true,
                animate: true,
            }));
        } else {
            self.gap.take();
        }
    }

    pub(super) fn change(&self, hwnd: HWND, prev: &Snapshot, next: &Snapshot) {
        let prior_gap = self.gap.take();
        unsafe {
            super::stop_animation(hwnd, GAP_TIMER);
        }
        // Leaving a receiver starts a fold before the captured tab moves
        // out of its model. Keep that clock and the expanded starting layout
        // through the subsequent sync, but paint against the new tab list.
        if let Some(slide) = self.slide.borrow_mut().as_mut() {
            if slide.retarget_fold(prev, next) {
                repaint(hwnd, next);
                return;
            }
        }
        let previous = self.slide.borrow_mut().take();
        if previous.is_some() {
            unsafe {
                super::stop_animation(hwnd, TIMER);
            }
        }
        if prev.geometry != next.geometry
            || next.geometry.3
            || prev.settings.vertical != next.settings.vertical
        {
            return;
        }
        // A release can arrive mid-slide. Finish from the painted positions
        // when the model commits the new order.
        if let Some(gap) = prior_gap.as_ref().filter(|gap| {
            gap.closing
                && prev.tab_order.len() == next.tab_order.len()
                && prev
                    .tab_order
                    .iter()
                    .zip(next.tab_order.iter())
                    .any(|(a, b)| a.id != b.id)
        }) {
            self.settle_strip(hwnd, gap.layout(), next);
            return;
        }
        if prev.window.groups.iter().any(|g| {
            !next.window.groups.iter().any(|n| n.id == g.id)
                && prev.tab_order.iter().any(|t| t.group == Some(g.id))
                && !next.tab_order.iter().any(|t| t.group == Some(g.id))
        }) && prev.tab_order.len() > next.tab_order.len()
        {
            // Continue from the current on-screen positions on a quick reversal.
            let from = prior_gap
                .as_ref()
                .map_or_else(|| prev.layout.clone(), Gap::layout);
            self.settle_strip(hwnd, from, next);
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
        if unsafe { super::start_animation(hwnd, TIMER) } {
            *self.slide.borrow_mut() = Some(Slide {
                lead_out: None,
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
    // Both phases use the folded strip as their shared endpoint. One
    // clock keeps the handoff continuous even if a timer tick is missed.
    pub(super) fn handoff(&self, hwnd: HWND, prev: &Snapshot, base: &Snapshot, next: &Snapshot) {
        self.change(hwnd, prev, base);
        let first = self.slide.take();
        self.change(hwnd, base, next);
        if let (Some(first), Some(second)) = (first, self.slide.borrow_mut().as_mut()) {
            second.lead_out = Some(LeadOut {
                layout: first.old,
                window: first.window,
                gid: first.gid,
            });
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
                super::stop_animation(hwnd, TIMER);
            }
        }
        repaint(hwnd, view);
    }
    fn preview(&self, hwnd: HWND, view: &Snapshot, next: Option<GroupPreview>) {
        let Some(next) = next else {
            self.clear_drag(hwnd, view);
            return;
        };
        let previous = self.drag.take();
        // Only crossing a slot starts a new slide. Pointer motion inside
        // the same slot updates the raised block without resetting the clock.
        if previous.as_ref().and_then(|p| p.anchor) != next.anchor {
            let from = self.gap.borrow().as_ref().map_or_else(
                || previous.map_or_else(|| view.layout.clone(), |p| p.layout),
                Gap::layout,
            );
            self.animate_to(hwnd, from, next.layout.clone());
        } else if let Some(gap) = self.gap.borrow_mut().as_mut() {
            gap.to = next.layout.clone();
        }
        self.drag.replace(Some(next));
        repaint(hwnd, view);
    }

    pub(super) fn clear_drag(&self, hwnd: HWND, view: &Snapshot) {
        if let Some(held) = self.drag.take() {
            let from = self.gap.borrow().as_ref().map_or(held.layout, Gap::layout);
            self.settle_strip(hwnd, from, view);
        }
    }
    pub(super) fn frame(
        &self,
        view: &Snapshot,
        held: Option<u64>,
    ) -> Option<(Rc<ui::Layout>, Rc<Window>)> {
        if let Some(gap) = self.gap.borrow().as_ref() {
            let mut layout = gap.layout();
            if let Some(id) = held.filter(|_| !Rc::ptr_eq(&layout, &view.layout)) {
                align_held_tab(Rc::make_mut(&mut layout), &view.layout, id);
            }
            return Some((layout, view.window.clone()));
        }
        if let Some(held) = self.drag.borrow().as_ref() {
            return Some((held.layout.clone(), view.window.clone()));
        }
        let slide = self.slide.borrow();
        let s = slide.as_ref()?;
        let (first, t) = s.phase();
        let (mut layout, window) = match first {
            Some(f) => (
                s.old.group_slide(&f.layout, &f.window, f.gid, true, t)?,
                &f.window,
            ),
            None => (
                view.layout
                    .group_slide(&s.old, &s.window, s.gid, s.closing, t)?,
                &s.window,
            ),
        };
        // Drag offsets use final slot coordinates. Don't add the reveal
        // animation's displacement to the tab held under the pointer.
        if let Some(id) = held {
            align_held_tab(&mut layout, &view.layout, id);
        }
        Some((Rc::new(layout), window.clone()))
    }
}

fn align_held_tab(layout: &mut ui::Layout, base: &ui::Layout, id: u64) {
    for (r, action) in &mut layout.hits {
        if matches!(*action, Action::Select(t) | Action::Close(t) if t == id) {
            if let Some((actual, _)) = base.hits.iter().find(|(_, a)| a == action) {
                *r = *actual;
            }
        }
    }
}

use super::{
    boundary_marker, in_tab_strip, null_mut, queue, tab_drop_target, update_tab_drop_marker,
    Action, ClientToScreen, Host, LoadCursorW, Msg, SetCursor, TabDropMarker, TabDropTarget,
    IDC_NO, IDC_SIZEALL, POINT,
};

use super::{
    host, pixels, Cell, GetCapture, Press, ScreenToClient, SetCapture, SetWindowPos,
    SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER,
};
pub(super) const GAP_TIMER: usize = 0xa52d;
struct Gap {
    from: Rc<ui::Layout>,
    to: Rc<ui::Layout>,
    started: Instant,
    closing: bool,
    animate: bool,
}
impl Gap {
    fn time(&self) -> f32 {
        if self.animate {
            (self.started.elapsed().as_secs_f32() / 0.145).min(1.)
        } else {
            1.
        }
    }
    fn layout(&self) -> Rc<ui::Layout> {
        let t = self.time();
        if t >= 1. {
            self.to.clone()
        } else {
            Rc::new(self.to.tween_strip(&self.from, 1. - (1. - t).powi(3)))
        }
    }
}
pub(super) fn gap(hwnd: HWND, next: Option<(RECT, i32)>) {
    let Some(state) = host(hwnd) else { return };
    let Some(view) = state.view.borrow().clone() else {
        return;
    };
    let g = &state.group_motion.gap;
    let from = g
        .borrow()
        .as_ref()
        .map_or_else(|| view.layout.clone(), Gap::layout);
    let to = next.map_or_else(
        || view.layout.clone(),
        |(r, n)| Rc::new(view.layout.incoming_group(r, n)),
    );
    let animate =
        motion::animations_enabled() && unsafe { super::start_animation(hwnd, GAP_TIMER) };
    g.replace((animate || next.is_some()).then_some(Gap {
        from,
        to,
        started: Instant::now(),
        closing: next.is_none(),
        animate,
    }));
    repaint(hwnd, &view);
}
impl GroupMotion {
    pub(super) fn tick_gap(&self, hwnd: HWND, view: &Snapshot) {
        let mut gap = self.gap.borrow_mut();
        if gap.as_ref().is_none_or(|g| g.time() >= 1.) {
            unsafe {
                super::stop_animation(hwnd, GAP_TIMER);
            }
            if gap.as_ref().is_some_and(|g| g.closing) {
                gap.take();
            }
        }
        drop(gap);
        repaint(hwnd, view);
    }
}

/// Resolve a label or any of its members to the outside edge of the entire group.
/// Include hidden members in the model index, but only drawn controls in the marker.
pub(super) fn destination(view: &Snapshot, p: POINT, pinned: bool) -> (usize, Option<RECT>) {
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

#[derive(Clone, Copy)]
pub(crate) struct DragOrigin {
    pub solo: bool,
    pub bounds: Option<[i32; 4]>,
    pub window: u64,
    pub index: usize,
    pub active: u64,
    pub group: Option<u64>,
    pub split: Option<u64>,
    pub pair: Option<[u64; 2]>,
    pub receiver: Option<(u64, u64)>,
}

#[derive(Clone, Copy)]
pub(crate) struct DragGrip {
    offset: POINT,
    dpi: u32,
}

impl DragGrip {
    pub(super) fn capture(layout: &ui::Layout, dpi: u32, action: Action, at: POINT) -> Self {
        let offset = layout
            .hits
            .iter()
            .find(|(r, a)| {
                *a == action
                    && (r.left..r.right).contains(&at.x)
                    && (r.top..r.bottom).contains(&at.y)
            })
            .map_or_else(POINT::default, |(r, _)| POINT {
                x: at.x - r.left,
                y: at.y - r.top,
            });
        Self {
            offset,
            dpi: dpi.max(1),
        }
    }

    pub(super) fn anchor(self, layout: &ui::Layout, dpi: u32, action: Action) -> Option<POINT> {
        let (r, _) = layout
            .hits
            .iter()
            .find(|(r, a)| *a == action && r.left < r.right && r.top < r.bottom)?;
        let scale = |offset| {
            ((i64::from(offset) * i64::from(dpi) + i64::from(self.dpi) / 2) / i64::from(self.dpi))
                as i32
        };
        Some(POINT {
            x: r.left + scale(self.offset.x).min(r.right - r.left - 1),
            y: r.top + scale(self.offset.y).min(r.bottom - r.top - 1),
        })
    }
}

impl DragOrigin {
    // Removing the temporary active tab would otherwise select its nearest
    // neighbor, which can silently open a different collapsed group.
    pub(crate) fn leave_receiver(&mut self, session: &mut model::Session, wid: u64, id: u64) {
        let Some((receiver, active)) = self.receiver.take() else {
            return;
        };
        if receiver == wid
            && session.window(wid).is_some_and(|w| {
                w.active == id
                    && w.tabs
                        .iter()
                        .any(|t| t.id == active && t.workspace == w.workspace)
            })
        {
            session.select(active);
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Payload {
    Group(u64, DragOrigin),
    Tab(u64, DragOrigin),
}
impl Payload {
    fn action(self) -> Action {
        match self {
            Self::Group(id, _) => Action::ToggleGroup(id),
            Self::Tab(id, _) => Action::Select(id),
        }
    }
}
#[derive(Clone, Copy)]
struct Flight {
    payload: Payload,
    placement: super::WINDOWPLACEMENT,
}
impl super::Frame {
    pub(crate) fn owns_drag(&self, action: Action) -> bool {
        self.host.group_motion.pending.set(false);
        (unsafe { GetCapture() == self.hwnd })
            && self
                .host
                .press
                .get()
                .is_some_and(|p| p.dragging && p.action == action)
    }
    pub(crate) fn receiver_selection(&self, wid: u64) -> Option<u64> {
        let Payload::Group(_, origin) = self.host.group_motion.docked.get()? else {
            return None;
        };
        origin.receiver.filter(|r| r.0 == wid).map(|r| r.1)
    }

    pub(crate) fn take_drag_origin(&self) -> Option<DragOrigin> {
        let motion = &self.host.group_motion;
        match motion
            .flight
            .take()
            .map(|f| f.payload)
            .or_else(|| motion.docked.take())?
        {
            Payload::Tab(_, origin) | Payload::Group(_, origin) => Some(origin),
        }
    }

    pub(crate) fn snap_drag(
        &self,
        payload: Payload,
        grip: DragGrip,
        at: (i32, i32),
        old: Rc<ui::Layout>,
        target_group: Option<u64>,
    ) {
        let mut at = POINT { x: at.0, y: at.1 };
        let Some(view) = self.host.view.borrow().clone() else {
            return;
        };
        unsafe {
            if ScreenToClient(self.hwnd, &mut at) == 0 || GetCapture() != self.hwnd {
                return;
            }
        }
        let motion = &self.host.group_motion;
        motion.docked.set(Some(payload));
        let action = payload.action();
        let start = grip
            .anchor(&view.layout, view.geometry.2, action)
            .unwrap_or(at);
        motion.settle_strip(self.hwnd, old, &view);
        if let Payload::Group(gid, _) = payload {
            let delta = if view.settings.vertical {
                at.y - start.y
            } else {
                at.x - start.x
            };
            if let Some((layout, anchor)) = view.layout.group_drag(&view.window, gid, delta) {
                motion.preview(
                    self.hwnd,
                    &view,
                    Some(GroupPreview {
                        layout: Rc::new(layout),
                        anchor,
                    }),
                );
            }
        }
        self.host.press.set(Some(Press {
            action,
            start,
            grip,
            dragging: true,
            selection: None,
            close_bounds: None,
        }));
        if let Payload::Tab(id, _) = payload {
            self.host
                .drag_motion
                .anchor_incoming(&view, target_group, at);
            self.host.drag_motion.update(
                self.hwnd,
                &view,
                id,
                start,
                at,
                super::insertion_index(&view, id, at),
            );
        }
        repaint(self.hwnd, &view);
    }

    pub(crate) fn drag_layout(&self) -> Option<Rc<ui::Layout>> {
        let view = self.host.view.borrow();
        let view = view.as_ref()?;
        Some(
            self.host
                .group_motion
                .gap
                .borrow()
                .as_ref()
                .map_or_else(|| view.layout.clone(), Gap::layout),
        )
    }

    pub(crate) fn capture_drag(&self) {
        unsafe {
            SetCapture(self.hwnd);
        }
    }

    pub(crate) fn begin_live_drag(&self, payload: Payload, grip: DragGrip, x: i32, y: i32) {
        unsafe {
            let mut placement = super::WINDOWPLACEMENT {
                length: std::mem::size_of::<super::WINDOWPLACEMENT>() as u32,
                ..Default::default()
            };
            super::GetWindowPlacement(self.hwnd, &mut placement);
            if super::IsZoomed(self.hwnd) != 0 {
                super::ShowWindow(self.hwnd, super::SW_RESTORE);
            }
            let Some(view) = self.host.view.borrow().clone() else {
                return;
            };
            SetCapture(self.hwnd);
            if GetCapture() != self.hwnd {
                return;
            }
            let action = payload.action();
            let press = Press {
                action,
                start: grip
                    .anchor(&view.layout, view.geometry.2, action)
                    .unwrap_or_default(),
                grip,
                dragging: true,
                selection: None,
                close_bounds: None,
            };
            self.host.press.set(Some(press));
            self.host
                .group_motion
                .flight
                .set(Some(Flight { payload, placement }));
            follow(self.hwnd, &self.host, &view, press, POINT { x, y });
        }
    }
}
unsafe fn follow(hwnd: HWND, state: &Host, view: &Snapshot, press: Press, screen: POINT) {
    let interim = state.resize.layout.borrow().clone();
    let (layout, dpi) = interim
        .as_ref()
        .map_or((&view.layout, view.geometry.2), |(layout, dpi)| {
            (layout, *dpi)
        });
    let Some(mut anchor) = press.grip.anchor(layout, dpi, press.action) else {
        return;
    };
    if ClientToScreen(hwnd, &mut anchor) == 0 || (anchor.x == screen.x && anchor.y == screen.y) {
        return;
    }
    let mut r = RECT::default();
    if super::GetWindowRect(hwnd, &mut r) != 0 {
        SetWindowPos(
            hwnd,
            null_mut(),
            r.left + screen.x - anchor.x,
            r.top + screen.y - anchor.y,
            0,
            0,
            SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER,
        );
    }
}

pub(super) unsafe fn window_beneath_drag(hwnd: HWND, at: POINT) -> HWND {
    use super::{
        DwmGetWindowAttribute, GetAncestor, GetWindow, GetWindowLongW, GetWindowRect, IsIconic,
        IsWindowEnabled, IsWindowVisible, PtInRect, WindowFromPoint, DWMWA_CLOAKED, GA_ROOT,
        GWL_EXSTYLE, GW_HWNDNEXT, WS_EX_LAYERED, WS_EX_TRANSPARENT,
    };

    let hit = WindowFromPoint(at);
    if GetAncestor(hit, GA_ROOT) != hwnd {
        return hit;
    }
    // The moving frame now sits directly under the pointer. Look through it
    // while still respecting the z-order of the remaining windows.
    let mut next = GetWindow(hwnd, GW_HWNDNEXT);
    while !next.is_null() {
        let mut bounds = RECT::default();
        if IsWindowVisible(next) != 0
            && IsWindowEnabled(next) != 0
            && IsIconic(next) == 0
            && GetWindowRect(next, &mut bounds) != 0
            && PtInRect(&bounds, at) != 0
        {
            let mut cloaked = 0_u32;
            DwmGetWindowAttribute(
                next,
                DWMWA_CLOAKED as u32,
                std::ptr::from_mut(&mut cloaked).cast(),
                std::mem::size_of::<u32>() as u32,
            );
            let transparent = WS_EX_LAYERED | WS_EX_TRANSPARENT;
            if cloaked == 0 && GetWindowLongW(next, GWL_EXSTYLE) as u32 & transparent != transparent
            {
                return next;
            }
        }
        next = GetWindow(next, GW_HWNDNEXT);
    }
    null_mut()
}
unsafe fn hide_origin_hint(wid: u64) {
    let owner = super::HOSTS.with(|hosts| {
        hosts.borrow().iter().find_map(|(&hwnd, host)| {
            host.view
                .try_borrow()
                .ok()?
                .as_ref()
                .filter(|s| s.window.id == wid)
                .map(|_| hwnd)
        })
    });
    if let Some(hwnd) = owner {
        super::split_hint::hide(hwnd);
    }
}
pub(super) unsafe fn cancel(hwnd: HWND, state: &Host) {
    state.group_motion.pending.set(false);
    if let Some(payload) = state.group_motion.docked.take() {
        if let Some(view) = state.view.borrow().as_ref() {
            queue(match payload {
                Payload::Tab(id, origin) => Msg::ReturnTab(view.window.id, id, origin, None),
                Payload::Group(gid, origin) => Msg::CancelGroup(view.window.id, gid, origin),
            });
        }
    }
    if let Some(f) = state.group_motion.flight.take() {
        let wid = state.view.borrow().as_ref().map(|v| v.window.id);
        if let Some(wid) = wid {
            match f.payload {
                Payload::Tab(id, origin) if origin.window != wid => {
                    hide_origin_hint(origin.window);
                    queue(Msg::ReturnTab(wid, id, origin, None))
                }
                Payload::Group(gid, origin) if origin.window != wid => {
                    queue(Msg::CancelGroup(wid, gid, origin))
                }
                _ => {
                    super::SetWindowPlacement(hwnd, &f.placement);
                }
            }
        }
    }
}

pub(super) fn tab_extent(target: &Snapshot, pinned: bool) -> i32 {
    let compact = target.settings.compact;
    pixels(
        if target.settings.vertical {
            if compact {
                32
            } else {
                38
            }
        } else if pinned {
            if compact {
                40
            } else {
                44
            }
        } else if compact {
            202
        } else {
            236
        },
        target.geometry.2,
    )
}
impl GroupMotion {
    pub(super) fn commit_snap(&self) {
        self.docked.set(None);
    }
    pub(super) fn flying(&self) -> bool {
        self.flight.get().is_some()
    }
    pub(super) fn request(&self) -> bool {
        !self.pending.replace(true)
    }
}
pub(super) unsafe fn drag(
    hwnd: HWND,
    state: &Host,
    view: &Snapshot,
    press: Press,
    p: POINT,
    release: bool,
) {
    let Press {
        action,
        start,
        grip,
        ..
    } = press;
    let wid = view.window.id;
    let mut screen = p;
    if ClientToScreen(hwnd, &mut screen) == 0 {
        return;
    }
    let flying = state.group_motion.flight.get().is_some();
    let mut point = p;
    if flying {
        follow(hwnd, state, view, press, screen);
        point = screen;
        if ScreenToClient(hwnd, &mut point) == 0 {
            return;
        }
    }
    let target = tab_drop_target(hwnd, state, view, None, point);
    if let Some(Flight {
        payload: Payload::Tab(id, origin),
        ..
    }) = state.group_motion.flight.get()
    {
        if let Some(TabDropTarget::Window(dest, receiver, None)) = &target {
            if receiver.window.id == origin.window
                && *dest != hwnd
                && [view, receiver.as_ref()].iter().all(|s| {
                    s.window
                        .active_tab()
                        .is_some_and(|t| model::navigation::allowed(&t.url))
                })
            {
                let mut at = screen;
                if ScreenToClient(*dest, &mut at) != 0 {
                    if let Some(left) =
                        super::split_hint::side(&receiver.layout, receiver.geometry.2, at)
                    {
                        update_tab_drop_marker(None);
                        if release {
                            state.group_motion.flight.take();
                            super::split_hint::hide(*dest);
                            queue(Msg::ReturnTab(wid, id, origin, Some(left)));
                        } else {
                            super::split_hint::show(
                                *dest,
                                &receiver.layout,
                                receiver.geometry.2,
                                left,
                            );
                        }
                        return;
                    }
                }
            }
        }
        hide_origin_hint(origin.window);
    }
    let mut marker = None;
    let mut preview = None;
    let mut allowed = true;
    if flying && release {
        state.group_motion.flight.take();
    }
    if flying && !matches!(&target, Some(TabDropTarget::Window(dest, _, Some(_))) if *dest != hwnd)
    {
        update_tab_drop_marker(None);
        if release {
            if let Some(work) = super::monitor_info(super::MonitorFromPoint(
                screen,
                super::MONITOR_DEFAULTTONEAREST,
            )) {
                let mut r = RECT::default();
                if super::GetWindowRect(hwnd, &mut r) != 0 {
                    let [x, y, _, _] = super::fit(
                        [r.left, r.top, r.right - r.left, r.bottom - r.top],
                        work.rcWork,
                        super::GetDpiForWindow(hwnd),
                        false,
                    );
                    SetWindowPos(
                        hwnd,
                        null_mut(),
                        x,
                        y,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                    );
                }
            }
        } else {
            SetCursor(LoadCursorW(null_mut(), IDC_SIZEALL));
        }
        return;
    }
    if let Action::Select(id) = action {
        if let Some(TabDropTarget::Window(dest, target, Some(at))) = target {
            let pinned = view.tab_order.iter().any(|t| t.id == id && t.pinned);
            let (index, bounds) = destination(&target, at, pinned);
            let slot = super::group_slot(&target, id, at, pinned);
            let index = slot.map_or(index, |v| v.1);
            let group = slot.map(|v| v.0);
            if release {
                queue(Msg::Drag(wid, id, target.window.id, index, group));
            } else {
                if state.group_motion.request() {
                    queue(Msg::SnapDrag(
                        wid,
                        action,
                        target.window.id,
                        index,
                        group,
                        screen.x,
                        screen.y,
                        grip,
                    ));
                }
                update_tab_drop_marker(bounds.map(|rect| TabDropMarker {
                    source: hwnd,
                    destination: dest,
                    rect,
                    group_extent: tab_extent(&target, pinned),
                }));
                SetCursor(LoadCursorW(null_mut(), IDC_SIZEALL));
            }
        }
        return;
    }
    let Action::ToggleGroup(gid) = action else {
        return;
    };
    match target {
        Some(TabDropTarget::Window(dest, _, Some(_))) if dest == hwnd => {
            let start = grip
                .anchor(&view.layout, view.geometry.2, action)
                .unwrap_or(start);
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
                    preview = Some(GroupPreview {
                        layout: Rc::new(layout),
                        anchor,
                    });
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
                if state.group_motion.request() {
                    queue(Msg::SnapDrag(
                        wid,
                        action,
                        target.window.id,
                        index,
                        None,
                        screen.x,
                        screen.y,
                        grip,
                    ));
                }
                let count = view
                    .tab_order
                    .iter()
                    .filter(|t| t.group == Some(gid))
                    .count();
                let collapsed = view
                    .window
                    .groups
                    .iter()
                    .any(|g| g.id == gid && g.collapsed);
                let extent = if target.settings.vertical {
                    if collapsed {
                        26
                    } else {
                        26 + 38 * count.min(4) as i32
                    }
                } else if collapsed {
                    84
                } else {
                    76 + (if target.settings.compact { 202 } else { 236 }) * count.min(3) as i32
                };
                marker = bounds.map(|rect| TabDropMarker {
                    group_extent: pixels(extent, target.geometry.2),
                    source: hwnd,
                    destination: dest,
                    rect,
                });
            }
        }
        Some(TabDropTarget::Detach) => {
            if release || state.group_motion.request() {
                queue(Msg::TearGroup(wid, gid, screen.x, screen.y, !release, grip));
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
    fn tab_and_group_grips_survive_receiver_resize_and_dpi_changes() {
        for vertical in [false, true] {
            let mut session = model::Session::default();
            let wid = session.new_window(String::new());
            let tab = session.window(wid).unwrap().active;
            let group = session
                .create_group(tab, "Travel".into(), "#5998F6".into())
                .unwrap();
            let settings = model::Settings {
                vertical,
                ..Default::default()
            };
            let mut layout = ui::layout(
                1280,
                800,
                96,
                session.window(wid).unwrap(),
                &settings,
                false,
            );
            for action in [Action::Select(tab), Action::ToggleGroup(group)] {
                let source = layout
                    .hits
                    .iter()
                    .find(|(_, hit)| *hit == action)
                    .unwrap()
                    .0;
                let grip = DragGrip::capture(
                    &layout,
                    96,
                    action,
                    POINT {
                        x: source.left + 11,
                        y: source.top + 6,
                    },
                );
                let relocated = RECT {
                    left: 250,
                    top: 170,
                    right: 300,
                    bottom: 200,
                };
                layout
                    .hits
                    .iter_mut()
                    .find(|(_, hit)| *hit == action)
                    .unwrap()
                    .0 = relocated;
                let at = grip.anchor(&layout, 144, action).unwrap();
                assert_eq!((at.x, at.y), (267, 179));
                let narrow = RECT {
                    right: 258,
                    bottom: 175,
                    ..relocated
                };
                layout
                    .hits
                    .iter_mut()
                    .find(|(_, hit)| *hit == action)
                    .unwrap()
                    .0 = narrow;
                let at = grip.anchor(&layout, 144, action).unwrap();
                assert_eq!((at.x, at.y), (257, 174));
                layout
                    .hits
                    .iter_mut()
                    .find(|(_, hit)| *hit == action)
                    .unwrap()
                    .0 = relocated;
                let at = grip.anchor(&layout, 144, action).unwrap();
                assert_eq!((at.x, at.y), (267, 179));
            }
        }
    }

    #[test]
    fn group_round_trip_restores_receiver_without_expanding_its_neighbor() {
        for floating in [false, true] {
            let mut s = model::Session::default();
            let home = s.new_window(String::new());
            let a = s.new_tab(home, String::new(), false);
            let b = s.new_tab(home, String::new(), false);
            let gid = s.create_group(a, "Music".into(), "#F59667".into()).unwrap();
            s.set_group(b, Some(gid));
            s.select(b);
            let dest = s.new_window(String::new());
            let active = s.window(dest).unwrap().active;
            let neighbor = s.new_tab(dest, String::new(), false);
            s.create_group(neighbor, "Work".into(), "#5998F6".into())
                .unwrap();
            s.select(active);
            s.window_mut(dest).unwrap().groups[0].collapsed = true;
            assert!(s.transfer_dragged_group(home, gid, dest, 1, None));
            assert_eq!(s.window(dest).unwrap().active, b);
            if floating {
                let detached = s.detach_dragged_group(dest, gid, Some(active)).unwrap();
                assert!(s.transfer_dragged_group(detached, gid, home, 1, None));
                assert!(s.window(detached).is_none());
            } else {
                assert!(s.transfer_dragged_group(dest, gid, home, 1, Some(active)));
            }
            let receiver = s.window(dest).unwrap();
            assert_eq!(receiver.active, active);
            assert!(receiver.groups[0].collapsed);
            let original = s.window(home).unwrap();
            assert_eq!(original.active, b);
            assert_eq!(
                original.group_tabs(gid).map(|t| t.id).collect::<Vec<_>>(),
                [a, b]
            );
        }
    }

    #[test]
    fn leaving_receiver_keeps_fold_clock_and_removes_departing_tab() {
        for vertical in [false, true] {
            let mut s = model::Session::default();
            let w = s.new_window(String::new());
            let home = s.window(w).unwrap().active;
            let a = s.new_tab(w, String::new(), false);
            let gid = s
                .create_group(a, "Travel".into(), "#5998F6".into())
                .unwrap();
            let dragged = s.new_tab(w, String::new(), false);
            s.select(dragged);
            let settings = model::Settings {
                vertical,
                ..Default::default()
            };
            let snapshot = |s: &model::Session| {
                Snapshot::new(
                    s.window(w).unwrap(),
                    &settings,
                    (1280, 800, 96, false),
                    None,
                )
            };
            let expanded = snapshot(&s);
            s.window_mut(w).unwrap().groups[0].collapsed = true;
            let before = snapshot(&s);
            let start = Instant::now();
            let mut slide = Slide {
                old: expanded.layout.clone(),
                window: expanded.window.clone(),
                gid,
                start,
                closing: true,
                from: 0.,
                lead_out: None,
            };
            s.select(home);
            s.detach(dragged).unwrap();
            let after = snapshot(&s);
            assert!(slide.retarget_fold(&before, &after));
            assert_eq!(slide.start, start);
            let mid = after
                .layout
                .group_slide(&slide.old, &slide.window, gid, true, 0.5)
                .unwrap();
            assert!(mid
                .hits
                .iter()
                .any(|(_, action)| *action == Action::Select(a)));
            assert!(!mid
                .hits
                .iter()
                .any(|(_, action)| *action == Action::Select(dragged)));
            assert!(!slide.retarget_fold(&after, &after));
        }
    }

    #[test]
    fn tab_crosses_group_boundaries_at_the_previewed_slot() {
        for vertical in [false, true] {
            let mut s = model::Session::default();
            let w = s.new_window(String::new());
            let dragged = s.window(w).unwrap().active;
            let a = s.new_tab(w, String::new(), false);
            let b = s.new_tab(w, String::new(), false);
            let gid = s
                .create_group(a, "Travel".into(), "#5998F6".into())
                .unwrap();
            s.set_group(b, Some(gid));
            let end = s.new_tab(w, String::new(), false);
            let settings = model::Settings {
                vertical,
                ..Default::default()
            };
            let snapshot = |s: &model::Session| {
                Snapshot::new(
                    s.window(w).unwrap(),
                    &settings,
                    (1280, 800, 96, false),
                    None,
                )
            };
            let point = |view: &Snapshot, action| {
                let r = view
                    .layout
                    .hits
                    .iter()
                    .find(|(_, a)| *a == action)
                    .unwrap()
                    .0;
                POINT {
                    x: r.left + 2,
                    y: r.top + 2,
                }
            };
            let v = snapshot(&s);
            let at = point(&v, Action::Select(b));
            assert_eq!(
                super::super::group_slot(&v, dragged, at, false),
                Some((gid, 1))
            );
            assert_eq!(super::super::group_slot(&v, dragged, at, true), None);
            s.place_dragged_tab(dragged, w, 1, Some(gid));
            assert_eq!(
                s.window(w)
                    .unwrap()
                    .group_tabs(gid)
                    .map(|t| t.id)
                    .collect::<Vec<_>>(),
                [a, dragged, b]
            );
            let v = snapshot(&s);
            let out = point(&v, Action::Select(end));
            assert_eq!(super::super::group_slot(&v, dragged, out, false), None);
            s.place_dragged_tab(
                dragged,
                w,
                super::super::insertion_index(&v, dragged, out),
                None,
            );
            assert_eq!(s.tab(dragged).unwrap().group, None);
            assert_eq!(
                s.window(w)
                    .unwrap()
                    .tabs
                    .iter()
                    .map(|t| t.id)
                    .collect::<Vec<_>>(),
                [a, b, dragged, end]
            );
            s.toggle_group(w, gid);
            let v = snapshot(&s);
            let label = point(&v, Action::ToggleGroup(gid));
            assert_eq!(
                super::super::group_slot(&v, dragged, label, false),
                Some((gid, 0))
            );
        }
    }

    #[test]
    fn snapped_group_can_cross_a_neighbor_without_expanding_or_losing_members() {
        for collapsed in [false, true] {
            for vertical in [false, true] {
                let mut session = model::Session::default();
                let src = session.new_window(String::new());
                let a = session.new_tab(src, String::new(), false);
                let b = session.new_tab(src, String::new(), false);
                let gid = session
                    .create_group(a, "Travel".into(), "#5998F6".into())
                    .unwrap();
                session.set_group(b, Some(gid));
                session.window_mut(src).unwrap().groups[0].collapsed = collapsed;
                let dest = session.new_window(String::new());
                let peer = session.window(dest).unwrap().active;
                assert!(session.transfer_group(src, gid, dest, 0));
                let view = Snapshot::new(
                    session.window(dest).unwrap(),
                    &model::Settings {
                        vertical,
                        ..Default::default()
                    },
                    (1280, 800, 96, false),
                    None,
                );
                let (_, anchor) = view.layout.group_drag(&view.window, gid, 1000).unwrap();
                let (action, after) = anchor.unwrap();
                assert_eq!(action, Action::Select(peer));
                assert!(after && session.reorder_group(dest, gid, action, after));
                let w = session.window(dest).unwrap();
                assert_eq!(
                    w.tabs.iter().map(|t| t.id).collect::<Vec<_>>(),
                    [peer, a, b]
                );
                assert_eq!(w.groups[0].collapsed, collapsed);
                assert_eq!(w.group_tabs(gid).count(), 2);
            }
        }
    }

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
