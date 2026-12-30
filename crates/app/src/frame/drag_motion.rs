//! Temporary tab-strip positions during a native captured drag.

use super::{
    in_tab_strip, same_rect, Action, Cell, InvalidateRect, KillTimer, RefCell, SetTimer, Snapshot,
    HWND, POINT, RECT,
};
use std::{
    rc::Rc,
    time::{Duration, Instant},
};

pub(super) const TIMER: usize = 0xa52b;
pub(super) const PEEK_TIMER: usize = 0xa52e;
const PEEK_MS: u32 = 400;
const RETRACT_MS: u32 = 320;
const HINT_DELAY: Duration = Duration::from_millis(75);
const HOLD: Duration = Duration::from_millis(250);
// Once a target is acquired, a small retreat should not restart the dwell.
const ENTER_PERCENT: i32 = 18;
const KEEP_PERCENT: i32 = 10;
const SLIDE: Duration = Duration::from_millis(105);

#[derive(Default)]
pub(super) struct DragMotion {
    preview: RefCell<Option<Preview>>,
    running: Cell<bool>,
    pending_move: Cell<bool>,
    finishing_slide: Cell<bool>,
    hover: Cell<Option<(u64, u64, Instant, POINT)>>,
    expanded: RefCell<Option<(u64, Rc<Snapshot>)>>,
    // Preserve the intended label while folding shifts the strip beneath the pointer.
    label: Cell<Option<(u64, POINT)>>,
}

struct Preview {
    layout: Rc<ui::Layout>,
    vertical: bool,
    start: POINT,
    grip: i32,
    bounds: RECT,
    dragged: usize,
    dragged_index: usize,
    dragged_offset: i32,
    limit: i32,
    plus_edge: i32,
    squeeze: Option<(u64, Slide)>,
    min_width: i32,
    candidate: Option<(u64, Instant, i32)>,
    group_hint: Option<(u64, Slide)>,
    group_slop: i32,
    group: Option<u64>,
    can_group: bool,
    rail: Option<u64>,
    rail_fade: Slide,
    previous_rail: Option<(u64, Slide)>,
    pinned: bool,
    tabs: Vec<Slot>,
    stride: i32,
    runs: Vec<Run>,
}

struct Run {
    gid: u64,
    first: usize,
    collapsed: bool,
    shift: Slide,
    grow: Slide,
}

struct Slot {
    id: u64,
    // Full-list index after the dragged tab is removed.
    index: usize,
    axis: i32,
    width: i32,
    group: Option<u64>,
    offset: Slide,
}

#[derive(Clone, Copy)]
struct Slide {
    from: i32,
    to: i32,
    started: Instant,
}

impl Slide {
    fn active(&self, now: Instant) -> bool {
        self.from != self.to && now.duration_since(self.started) < SLIDE
    }

    fn value(&self, now: Instant) -> i32 {
        if !self.active(now) {
            return self.to;
        }
        let elapsed = now.duration_since(self.started).as_secs_f64() / SLIDE.as_secs_f64();
        let ease = elapsed * elapsed * (3.0 - 2.0 * elapsed);
        (f64::from(self.from) + f64::from(self.to - self.from) * ease).round() as i32
    }

    fn retarget(&mut self, target: i32, animate: bool, now: Instant) -> bool {
        if target == self.to && (animate || self.from == self.to) {
            return false;
        }
        self.from = if animate { self.value(now) } else { target };
        self.to = target;
        self.started = now;
        true
    }
}

fn axis(p: POINT, vertical: bool) -> i32 {
    if vertical {
        p.y
    } else {
        p.x
    }
}

impl Preview {
    fn new(
        view: &Snapshot,
        id: u64,
        start: POINT,
        previous: Option<&Self>,
        now: Instant,
    ) -> Option<Self> {
        let source = view.tab_order.iter().position(|tab| tab.id == id)?;
        let pinned = view.tab_order[source].pinned;
        let vertical = view.settings.vertical;
        let origin = |r: RECT| if vertical { r.top } else { r.left };
        let length = |r: RECT| {
            if vertical {
                r.bottom - r.top
            } else {
                r.right - r.left
            }
        };
        let mut tabs = Vec::new();
        let mut bounds: Option<RECT> = None;
        let mut dragged = None;
        let mut grip = 0;
        for &(r, action) in &view.layout.hits {
            let Action::Select(tab_id) = action else {
                continue;
            };
            if !in_tab_strip(
                &view.layout,
                POINT {
                    x: r.left,
                    y: r.top,
                },
            ) {
                continue;
            }
            let Some((tab, &index)) = view
                .window
                .tabs
                .iter()
                .zip(view.displayed_indices.iter())
                .find(|(tab, _)| tab.id == tab_id && tab.pinned == pinned)
            else {
                continue;
            };

            // A collapsed group displays its active member at the first
            // member's position. Use that same anchor for the visible slot.
            let index = tab
                .group
                .filter(|group| {
                    view.window
                        .groups
                        .iter()
                        .any(|item| item.id == *group && item.collapsed)
                })
                .and_then(|group| {
                    view.tab_order
                        .iter()
                        .position(|tab| tab.group == Some(group) && tab.pinned == pinned)
                })
                .unwrap_or(index);
            let pos = origin(r);
            if tab_id == id {
                dragged = Some(tabs.len());
                grip = previous
                    .filter(|p| p.vertical == vertical && p.same_drag(id, start))
                    .map_or(axis(start, vertical) - pos, |p| p.grip)
                    .clamp(0, length(r) - 1);
            }
            tabs.push(Slot {
                id: tab_id,
                index: index - usize::from(index > source),
                axis: pos,
                width: length(r),
                group: tab.group,
                offset: Slide {
                    from: 0,
                    to: 0,
                    started: now,
                },
            });
            bounds = Some(bounds.map_or(r, |b| RECT {
                left: b.left.min(r.left),
                top: b.top.min(r.top),
                right: b.right.max(r.right),
                bottom: b.bottom.max(r.bottom),
            }));
        }
        let dragged = dragged?;
        let mut bounds = bounds?;
        let mut limit = tabs.last()?.axis;
        let gap = super::pixels(4, view.geometry.2);
        let mut plus_edge = bounds.right;
        if !vertical && !pinned {
            let button = |a| {
                view.layout
                    .hits
                    .iter()
                    .find_map(|(r, action)| (*action == a).then_some(*r))
            };
            if let (Some(plus), Some(search)) = (button(Action::NewTab), button(Action::SearchTabs))
            {
                plus_edge = plus.left - gap;
                limit =
                    limit.max(search.left - (plus.right - plus_edge) - tabs[dragged].width - gap);
                bounds.right = search.left;
                bounds.top = 0;
                bounds.bottom = view.layout.address.top;
            }
        }
        let stride = tabs[dragged].width + gap;
        let runs =
            view.layout
                .hits
                .iter()
                .filter_map(|(r, action)| {
                    let Action::ToggleGroup(gid) = *action else {
                        return None;
                    };
                    let first = view.tab_order.iter().position(|t| {
                        t.in_workspace && t.group == Some(gid) && t.pinned == pinned
                    })?;
                    let collapsed = view.window.groups.iter().find(|g| g.id == gid)?.collapsed;
                    if vertical {
                        bounds.top = bounds.top.min(r.top);
                    } else {
                        bounds.left = bounds.left.min(r.left);
                    }
                    let slide = || Slide {
                        from: 0,
                        to: 0,
                        started: now,
                    };
                    Some(Run {
                        gid,
                        first,
                        collapsed,
                        shift: slide(),
                        grow: slide(),
                    })
                })
                .collect();
        Some(Self {
            stride,
            runs,
            limit,
            plus_edge,
            squeeze: None,
            min_width: super::pixels(86, view.geometry.2),
            candidate: None,
            group_hint: None,
            group_slop: super::pixels(22, view.geometry.2),
            group: None,
            can_group: !vertical && !pinned,
            pinned,
            rail: None,
            previous_rail: None,
            rail_fade: Slide {
                from: 0,
                to: 0,
                started: now,
            },
            layout: view.layout.clone(),
            vertical,
            start,
            grip,
            bounds,
            dragged,
            dragged_index: source,
            dragged_offset: 0,
            tabs,
        })
    }

    fn same_drag(&self, id: u64, start: POINT) -> bool {
        self.tabs[self.dragged].id == id && self.start.x == start.x && self.start.y == start.y
    }

    fn position(&self, pointer: POINT) -> i32 {
        let first = if self.vertical {
            self.bounds.top
        } else {
            self.bounds.left
        };
        (axis(pointer, self.vertical) - self.grip).clamp(first, self.limit)
    }

    fn group_destination(&self, pointer: POINT, (gid, destination): (u64, usize)) -> (u64, usize) {
        if !self.runs.iter().any(|run| run.gid == gid && !run.collapsed) {
            return (gid, destination);
        }
        // Compare the leading edge of the lifted tab with the compacted group.
        // The held tab has already vacated its old slot, including when it was
        // outside the group. Using the original pointer/slot midpoints opens a
        // second tab-sized hole when the chip moves across that old slot.
        let position = self.position(pointer);
        let gap = self.stride - self.tabs[self.dragged].width;
        let mut after = None;
        for (i, tab) in self.tabs.iter().enumerate() {
            if i == self.dragged || tab.group != Some(gid) {
                continue;
            }
            let edge = tab.axis - i32::from(i > self.dragged) * self.stride;
            if position < edge + (tab.width + gap) / 2 {
                return (gid, after.unwrap_or(tab.index));
            }
            after = Some(tab.index + 1);
        }
        (gid, after.unwrap_or(destination))
    }

    fn update(
        &mut self,
        pointer: POINT,
        destination: usize,
        rail: Option<u64>,
        animate: bool,
        now: Instant,
    ) -> bool {
        let source = self.dragged;
        let target = if destination == self.dragged_index {
            source
        } else {
            self.tabs
                .iter()
                .enumerate()
                .filter(|&(slot, tab)| slot != source && tab.index < destination)
                .count()
        };
        let position = self.position(pointer);
        let dragged_offset = position - self.tabs[source].axis;
        let mut changed = self.dragged_offset != dragged_offset;
        self.dragged_offset = dragged_offset;

        // When the pointer is on the chip the lifted tab can straddle it.
        // Borrow space from a plain preceding tab, keeping the grip fixed and
        // moving the chip, rail and trailing tabs together. Never compress a
        // pinned tab or another group's members.
        let squeeze = rail.filter(|_| self.can_group).and_then(|gid| {
            let run = self
                .runs
                .iter()
                .find(|run| run.gid == gid && !run.collapsed)?;
            let first = run.first - usize::from(self.dragged_index < run.first);
            if destination != first {
                return None;
            }
            let (i, prev) = self
                .tabs
                .iter()
                .enumerate()
                .rev()
                .find(|(i, t)| *i != source && t.index < first)?;
            if prev.group.is_some() {
                return None;
            }
            let (chip, _) = self
                .layout
                .hits
                .iter()
                .find(|(_, a)| *a == Action::ToggleGroup(gid))?;
            let gap = self.stride - self.tabs[source].width;
            let prev_end = prev.axis + prev.width - i32::from(i > source) * self.stride;
            let slot = chip.right + gap - i32::from(self.dragged_index < run.first) * self.stride;
            let min_width = self.min_width;
            if (chip.left - i32::from(self.dragged_index < run.first) * self.stride - prev_end)
                .abs()
                > gap * 3
            {
                return None;
            }
            Some((
                prev.id,
                (slot - position).clamp(0, (prev.width - min_width).max(0)),
            ))
        });
        let shrink = squeeze.map_or(0, |(_, amount)| amount);
        if let Some((id, _)) = squeeze.filter(|(_, amount)| *amount > 0) {
            if self.squeeze.is_none_or(|(old, _)| old != id) {
                self.squeeze = Some((
                    id,
                    Slide {
                        from: 0,
                        to: 0,
                        started: now,
                    },
                ));
            }
        }
        if let Some((_, slide)) = &mut self.squeeze {
            changed |= slide.retarget(shrink, animate, now);
        }

        // A tab takes one stride. Group labels are independent of that
        // stride and must travel with their members as the tab crosses them.
        for i in 0..self.tabs.len() {
            let distance = if source < i && i <= target {
                -self.stride
            } else if target <= i && i < source {
                self.stride
            } else {
                0
            };
            let compress = if i != source && self.tabs[i].index >= destination {
                shrink
            } else {
                0
            };
            changed |= self.tabs[i]
                .offset
                .retarget(distance - compress, animate, now);
        }
        for run in &mut self.runs {
            let was_before = self.dragged_index < run.first;
            let first = run.first - usize::from(was_before);
            let joining = rail == Some(run.gid);
            let before = destination < first || (destination == first && !joining);
            let shift = (i32::from(before) - i32::from(was_before)) * self.stride;
            let member = self.tabs[source].group == Some(run.gid);
            let grow = if run.collapsed {
                0
            } else {
                (i32::from(joining) - i32::from(member)) * self.stride
            };
            let compress = if first >= destination { shrink } else { 0 };
            changed |= run.shift.retarget(shift - compress, animate, now);
            changed |= run.grow.retarget(grow, animate, now);
        }
        if let Some(gid) = rail {
            if self.rail != rail {
                // Reverse from the visible amount when crossing back quickly.
                let from = self
                    .previous_rail
                    .filter(|(id, _)| *id == gid)
                    .map_or(0, |(_, fade)| fade.value(now));
                self.previous_rail = self.rail.map(|id| {
                    let mut fade = self.rail_fade;
                    fade.retarget(0, animate, now);
                    (id, fade)
                });
                self.rail = Some(gid);
                self.rail_fade = Slide {
                    from,
                    to: from,
                    started: now,
                };
                changed = true;
            }
        }
        changed |= self
            .rail_fade
            .retarget(if rail.is_some() { 100 } else { 0 }, animate, now);
        if rail.is_some() {
            self.candidate = None;
            changed |= self.group.take().is_some();
        } else if self.can_group && self.tabs[source].group.is_none() {
            let dragged = &self.tabs[source];
            let candidate = self
                .tabs
                .iter()
                .filter(|slot| slot.id != dragged.id && slot.group.is_none())
                .filter_map(|slot| {
                    let left = slot.axis + slot.offset.to;
                    let overlap =
                        (position + dragged.width).min(left + slot.width) - position.max(left);
                    let threshold = if self.candidate.is_some_and(|(id, _, _)| id == slot.id) {
                        KEEP_PERCENT
                    } else {
                        ENTER_PERCENT
                    };
                    (overlap * 100 >= dragged.width.min(slot.width) * threshold)
                        .then_some((overlap, slot.id))
                })
                .max()
                .map(|(_, id)| id);
            if candidate != self.candidate.map(|(id, _, _)| id)
                || (self.group.is_none()
                    && self
                        .candidate
                        .is_some_and(|(_, _, x)| (position - x).abs() > self.group_slop))
            {
                self.candidate = candidate.map(|id| (id, now, position));
                changed |= self.group.take().is_some();
            }
        }
        if let Some((target, fade)) = &mut self.group_hint {
            if self.candidate.map(|c| c.0) != Some(*target)
                || (self.group.is_none() && fade.to == 100)
            {
                changed |= fade.retarget(0, animate, now);
            }
        }
        changed
    }

    fn advance_group(&mut self, now: Instant, animate: bool) {
        let Some((target, since, _)) = self.candidate else {
            return;
        };
        let elapsed = now.duration_since(since);
        if elapsed >= HOLD {
            self.group = Some(target);
        } else if !animate || elapsed < HINT_DELAY {
            return;
        }
        let level = if self.group.is_some() { 100 } else { 62 };
        if let Some((id, fade)) = &mut self.group_hint {
            if *id == target {
                fade.retarget(level, animate, now);
                return;
            }
        }
        self.group_hint = Some((
            target,
            Slide {
                from: if animate { 0 } else { level },
                to: level,
                started: now,
            },
        ));
    }

    fn active(&self, now: Instant) -> bool {
        self.group_hint.is_some_and(|(_, fade)| fade.active(now))
            || (self.candidate.is_some() && self.group.is_none())
            || self
                .runs
                .iter()
                .any(|r| r.shift.active(now) || r.grow.active(now))
            || self.squeeze.is_some_and(|(_, s)| s.active(now))
            || self.rail_fade.active(now)
            || self.previous_rail.is_some_and(|(_, fade)| fade.active(now))
            || self.tabs.iter().any(|tab| tab.offset.active(now))
    }
}

impl super::Frame {
    pub(crate) fn peek_group(
        &self,
        window: &mut super::Window,
        settings: &super::Settings,
        id: u64,
        gid: u64,
    ) {
        let motion = &self.host.drag_motion;
        let Some((tab, group, since, at)) = motion.hover.get() else {
            return;
        };
        if (tab, group) != (id, gid)
            || since.elapsed() < Duration::from_millis(motion.delay_ms().into())
            || unsafe { super::GetCapture() } != self.hwnd
        {
            return;
        }
        let Some(press) = self
            .host
            .press
            .get()
            .filter(|p| p.dragging && p.action == Action::Select(id))
        else {
            return;
        };
        motion.cancel_hover(self.hwnd);
        let Some(old) = self.host.view.borrow().clone() else {
            return;
        };
        let current = motion.expanded.borrow().clone();
        let next = if let Some((_, expanded)) = current.as_ref().filter(|(open, _)| *open == gid) {
            // Only a temporary reveal has an exit timer. Keep the same
            // capture, pointer and grip as the underlying strip slides back.
            motion.expanded.take();
            self.host.group_motion.change(self.hwnd, expanded, &old);
            old
        } else {
            let Some(index) = window
                .groups
                .iter()
                .position(|g| g.id == gid && g.collapsed)
            else {
                return;
            };
            // Project only the visible tabs. Restore the session flag before any
            // Win32 calls so neither persistence nor cancellation needs a rollback.
            window.groups[index].collapsed = false;
            let next = Rc::new(Snapshot::for_profile(
                window,
                settings,
                old.geometry,
                old.private,
                old.side_panel,
                Some(&old),
                Rc::clone(&old.bookmarks),
            ));
            window.groups[index].collapsed = true;
            if !next
                .layout
                .hits
                .iter()
                .any(|(_, a)| *a == Action::Select(id))
            {
                return;
            }
            if let Some((_, previous)) = current {
                self.host
                    .group_motion
                    .handoff(self.hwnd, &previous, &old, &next);
                motion.label.set(Some((gid, at)));
            } else {
                self.host.group_motion.change(self.hwnd, &old, &next);
            }
            motion.expanded.replace(Some((gid, next.clone())));
            next
        };
        motion.update(
            self.hwnd,
            &next,
            id,
            press.start,
            at,
            super::insertion_index(&next, id, at),
        );
        super::group_motion::repaint(self.hwnd, &next);
    }
}

impl DragMotion {
    pub(super) fn held_tab(&self) -> Option<u64> {
        self.preview.borrow().as_ref().map(|p| p.tabs[p.dragged].id)
    }

    pub(super) fn expanded(&self) -> Option<Rc<Snapshot>> {
        self.expanded
            .borrow()
            .as_ref()
            .map(|(_, view)| view.clone())
    }

    fn timer_group(&self, over: Option<u64>, runs: &[Run]) -> Option<u64> {
        // A second collapsed label takes precedence over a plain exit.
        over.filter(|gid| runs.iter().any(|r| r.gid == *gid && r.collapsed))
            .or_else(|| {
                self.expanded
                    .borrow()
                    .as_ref()
                    .and_then(|(open, _)| (over != Some(*open)).then_some(*open))
            })
    }

    // Use the receiver's hit before insertion. The extra tab can shrink
    // the strip enough to move another group under a stationary pointer.
    pub(super) fn anchor_incoming(&self, view: &Snapshot, group: Option<u64>, at: POINT) {
        self.label.set(
            group
                .filter(|gid| {
                    view.window
                        .groups
                        .iter()
                        .any(|g| g.id == *gid && g.collapsed)
                })
                .map(|gid| (gid, at)),
        );
    }

    pub(super) fn label_slot(&self, view: &Snapshot, id: u64, at: POINT) -> Option<(u64, usize)> {
        let (gid, anchor) = self.label.get()?;
        let slop = super::pixels(8, view.geometry.2);
        if !in_tab_strip(&view.layout, at)
            || (at.x - anchor.x).abs() > slop
            || (at.y - anchor.y).abs() > slop
        {
            self.label.set(None);
            return None;
        }
        let pinned = view.tab_order.iter().find(|t| t.id == id)?.pinned;
        let first = view
            .tab_order
            .iter()
            .position(|t| t.in_workspace && t.group == Some(gid) && t.pinned == pinned)?;
        // Keep the group identity through a handoff, not the old label's
        // insertion index. The previous group folding can move the entire
        // new group to the other side of the pointer before it moves again.
        let mut index = first;
        if view
            .window
            .groups
            .iter()
            .any(|g| g.id == gid && !g.collapsed)
        {
            let vertical = view.settings.vertical;
            let pos = axis(at, vertical);
            for (r, action) in &view.layout.hits {
                let Action::Select(member) = *action else {
                    continue;
                };
                let middle = if vertical {
                    (r.top + r.bottom) / 2
                } else {
                    (r.left + r.right) / 2
                };
                if member == id || pos < middle {
                    continue;
                }
                if let Some(i) = view.tab_order.iter().position(|t| {
                    t.id == member && t.in_workspace && t.group == Some(gid) && t.pinned == pinned
                }) {
                    index = index.max(i + 1);
                }
            }
        }
        Some((
            gid,
            index - usize::from(view.tab_order[..index].iter().any(|t| t.id == id)),
        ))
    }

    fn resolve_slot(
        &self,
        view: &Snapshot,
        id: u64,
        at: POINT,
        p: &Preview,
    ) -> Option<(u64, usize)> {
        let slot = self
            .label_slot(view, id, at)
            .or_else(|| super::group_slot(view, id, at, p.pinned))?;
        Some(p.group_destination(at, slot))
    }

    pub(super) fn drop_slot(&self, view: &Snapshot, id: u64, at: POINT) -> Option<(u64, usize)> {
        if let Some(p) = self
            .preview
            .borrow()
            .as_ref()
            .filter(|p| p.tabs[p.dragged].id == id && Rc::ptr_eq(&p.layout, &view.layout))
        {
            return self.resolve_slot(view, id, at, p);
        }
        self.label_slot(view, id, at)
    }

    fn delay_ms(&self) -> u32 {
        if self.expanded.borrow().is_some() {
            RETRACT_MS
        } else {
            PEEK_MS
        }
    }

    fn cancel_hover(&self, hwnd: HWND) {
        if self.hover.take().is_some() {
            unsafe {
                KillTimer(hwnd, PEEK_TIMER);
            }
        }
    }
    fn hover_group(&self, hwnd: HWND, id: u64, group: Option<u64>, point: POINT) {
        if let Some((tab, gid, since, _)) = self.hover.get() {
            if tab == id && Some(gid) == group {
                self.hover.set(Some((tab, gid, since, point)));
                return;
            }
        }
        self.cancel_hover(hwnd);
        if let Some(gid) = group {
            if unsafe { SetTimer(hwnd, PEEK_TIMER, self.delay_ms(), None) } != 0 {
                self.hover.set(Some((id, gid, Instant::now(), point)));
            }
        }
    }
    pub(super) fn peek_timer(&self, hwnd: HWND, wid: u64) {
        unsafe {
            KillTimer(hwnd, PEEK_TIMER);
        }
        let Some((id, gid, since, _)) = self.hover.get() else {
            return;
        };
        let remaining =
            Duration::from_millis(self.delay_ms().into()).saturating_sub(since.elapsed());
        if !remaining.is_zero() {
            unsafe {
                SetTimer(hwnd, PEEK_TIMER, remaining.as_millis() as u32 + 1, None);
            }
        } else {
            super::queue(super::Msg::PeekGroup(wid, id, gid));
        }
    }

    pub(super) fn update(
        &self,
        hwnd: HWND,
        view: &Snapshot,
        id: u64,
        start: POINT,
        pointer: POINT,
        destination: usize,
    ) {
        let animate = super::host(hwnd).is_some_and(|owner| owner.transitions.enabled());
        let now = Instant::now();
        let mut timer_group = None;
        let (old, next, active) = {
            let mut state = self.preview.borrow_mut();
            let rebuild = state
                .as_ref()
                .is_none_or(|p| !p.same_drag(id, start) || !Rc::ptr_eq(&p.layout, &view.layout));
            let old = if rebuild {
                let previous = state.take();
                *state = Preview::new(view, id, start, previous.as_ref(), now);
                // Rebuilding against the folded layout must not restart the
                // neighboring tabs or the label at their unshifted positions.
                if let (Some(prev), Some(next)) = (previous.as_ref(), state.as_mut()) {
                    if prev.same_drag(id, start) && prev.vertical == next.vertical {
                        // A collapsed group opening rebuilds the strip mid-hover.
                        next.rail = prev.rail;
                        next.rail_fade = prev.rail_fade;
                        next.previous_rail = prev.previous_rail;
                        for tab in &mut next.tabs {
                            if let Some(old) = prev.tabs.iter().find(|t| t.id == tab.id) {
                                tab.offset = old.offset;
                            }
                        }
                        for run in &mut next.runs {
                            if let Some(old) = prev.runs.iter().find(|r| r.gid == run.gid) {
                                run.shift = old.shift;
                            }
                        }
                    }
                }
                previous.map(|p| p.bounds)
            } else {
                None
            };
            let (next, active) = state.as_mut().map_or((None, false), |p| {
                // A shifted label may be over a stationary member's slot.
                // Prefer the visible chip, then fall back to the stable layout.
                if self.label_slot(view, id, pointer).is_none()
                    && in_tab_strip(&view.layout, pointer)
                {
                    for run in p.runs.iter().filter(|r| r.collapsed) {
                        let shift = run.shift.value(now);
                        let pos = axis(pointer, p.vertical) - shift;
                        if view.layout.hits.iter().any(|(r, a)| {
                            *a == Action::ToggleGroup(run.gid)
                                && if p.vertical {
                                    (r.top..r.bottom).contains(&pos)
                                } else {
                                    (r.left..r.right).contains(&pos)
                                }
                        }) {
                            self.label.set(Some((run.gid, pointer)));
                            break;
                        }
                    }
                }
                let slot = self.resolve_slot(view, id, pointer, p);
                let over = slot.map(|v| v.0);
                timer_group = self.timer_group(over, &p.runs);
                let changed = p.update(
                    pointer,
                    slot.map_or(destination, |v| v.1),
                    slot.map(|v| v.0),
                    animate,
                    now,
                );
                let active = p.active(now);
                let redraw = rebuild || changed;
                (redraw.then_some(p.bounds), active)
            });
            (old, next, active)
        };

        self.hover_group(hwnd, id, timer_group, pointer);
        // Input can arrive many times per refresh. Resolve every hit for
        // correct dwell and drop semantics, but only paint the latest pose.
        let already_ticking = self.running.get();
        if next.is_some() && already_ticking {
            self.pending_move.set(true);
        }
        if active {
            self.finishing_slide.set(true);
        }
        self.schedule(hwnd, active || next.is_some() || already_ticking);
        if already_ticking && self.running.get() && old.is_none() {
            return;
        }
        let old = old.filter(|r| next.is_none_or(|next| !same_rect(*r, next)));
        for bounds in [old, next].into_iter().flatten() {
            unsafe { InvalidateRect(hwnd, &bounds, 0) };
        }
    }

    fn schedule(&self, hwnd: HWND, active: bool) {
        if active && !self.running.get() {
            if unsafe { super::start_animation(hwnd, TIMER) } {
                self.running.set(true);
            } else if let Some(p) = self.preview.borrow_mut().as_mut() {
                for tab in &mut p.tabs {
                    tab.offset.from = tab.offset.to;
                }
            }
        } else if !active && self.running.replace(false) {
            unsafe { super::stop_animation(hwnd, TIMER) };
        }
    }

    pub(super) fn tick(&self, hwnd: HWND) {
        if !self.running.get() {
            return;
        }
        let (bounds, active) = self
            .preview
            .borrow_mut()
            .as_mut()
            .map_or((None, false), |p| {
                let now = Instant::now();
                if p.candidate.is_some() {
                    p.advance_group(
                        now,
                        super::host(hwnd).is_some_and(|owner| owner.transitions.enabled()),
                    );
                }
                (Some(p.bounds), p.active(now))
            });
        let moved = self.pending_move.replace(false);
        // Leave one interval for the next input burst. An idle tick should
        // only disarm the clock, except for the last frame of a slide.
        let finishing = self.finishing_slide.replace(active);
        self.schedule(hwnd, active || moved);
        if let Some(bounds) = bounds.filter(|_| moved || active || finishing) {
            unsafe { InvalidateRect(hwnd, &bounds, 0) };
        }
    }

    pub(super) fn drop_intent(&self, id: u64, point: POINT) -> Option<u64> {
        let state = self.preview.borrow();
        let p = state
            .as_ref()
            .filter(|p| p.can_group && p.tabs[p.dragged].id == id)?;
        let left = p.tabs[p.dragged].axis + p.dragged_offset;
        if (p.position(point) - left).abs() > p.group_slop {
            return None;
        }
        p.group
    }

    pub(super) fn clear(&self, hwnd: HWND) {
        self.label.set(None);
        self.cancel_hover(hwnd);
        if let Some((_, expanded)) = self.expanded.take() {
            if let Some(host) = super::host(hwnd) {
                if let Some(base) = host.view.borrow().as_ref() {
                    host.group_motion.change(hwnd, &expanded, base);
                    super::group_motion::repaint(hwnd, base);
                }
            }
        }
        let old = self.preview.take();
        self.pending_move.set(false);
        self.finishing_slide.set(false);
        self.schedule(hwnd, false);
        if let Some(p) = old {
            unsafe { InvalidateRect(hwnd, &p.bounds, 0) };
        }
    }

    pub(super) fn offsets(&self) -> Option<ui::TabMotion> {
        let now = Instant::now();
        let state = self.preview.borrow();
        let p = state.as_ref()?;
        let dragged = p.tabs[p.dragged].id;
        let mut offsets = vec![(dragged, p.dragged_offset)];
        offsets.extend(p.tabs.iter().filter_map(|slot| {
            let offset = slot.offset.value(now);
            (offset != 0).then_some((slot.id, offset))
        }));
        let squeeze = p
            .squeeze
            .map(|(id, s)| (id, s.value(now)))
            .filter(|(_, amount)| *amount > 0);
        let plus_shift = if p.can_group {
            (p.tabs[p.dragged].axis + p.dragged_offset + p.tabs[p.dragged].width - p.plus_edge)
                .max(-squeeze.map_or(0, |(_, amount)| amount))
        } else {
            0
        };
        Some(ui::TabMotion {
            dragged,
            offsets,
            plus_shift,
            squeeze,
            group_preview: p.group_hint.and_then(|(id, fade)| {
                let level = fade.value(now) as u32;
                (level > 0).then_some((id, level, p.group == Some(id)))
            }),
            runs: p
                .runs
                .iter()
                .map(|r| (r.gid, r.shift.value(now), r.grow.value(now)))
                .collect(),
            group_tints: [
                p.previous_rail
                    .map(|(gid, fade)| (gid, fade.value(now) as u32)),
                p.rail.map(|gid| (gid, p.rail_fade.value(now) as u32)),
            ],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hovering_a_chip_keeps_the_label_visible_and_the_trailing_strip_together() {
        let mut session = model::Session::default();
        let wid = session.new_window(String::new());
        let plain = session.window(wid).unwrap().active;
        let dragged = session.new_tab(wid, String::new(), false);
        let first = session.new_tab(wid, String::new(), false);
        let gid = session
            .create_group(first, "Travel".into(), "#5998F6".into())
            .unwrap();
        let view = Snapshot::new(
            session.window(wid).unwrap(),
            &Default::default(),
            (1280, 800, 96, false),
            None,
        );
        let hit = |action| {
            view.layout
                .hits
                .iter()
                .find(|(_, a)| *a == action)
                .unwrap()
                .0
        };
        let start = POINT {
            x: hit(Action::Select(dragged)).left + 86,
            y: 21,
        };
        let chip = hit(Action::ToggleGroup(gid));
        let now = Instant::now();
        let mut preview = Preview::new(&view, dragged, start, None, now).unwrap();
        let at = POINT {
            x: (chip.left + chip.right) / 2 - preview.stride,
            y: 21,
        };
        preview.update(at, 1, Some(gid), false, now);
        let motion = DragMotion::default();
        motion.preview.replace(Some(preview));
        let offsets = motion.offsets().unwrap();
        let (id, amount) = offsets.squeeze.unwrap();
        assert_eq!(id, plain);
        assert_eq!(offsets.plus_shift, -amount);
        let lifted = hit(Action::Select(dragged)).left + offsets.offsets[0].1;
        assert_eq!(lifted + 86, at.x);
        assert_eq!(chip.right + offsets.runs[0].1 + 4, lifted);
        assert!(offsets.offsets.contains(&(first, -amount)));
    }

    #[test]
    fn a_tab_before_an_expanded_group_opens_its_preview_gap_at_the_grip() {
        for (vertical, dpi) in [(false, 96), (false, 144), (true, 144)] {
            let mut session = model::Session::default();
            let wid = session.new_window(String::new());
            let dragged = session.window(wid).unwrap().active;
            let first = session.new_tab(wid, String::new(), false);
            let second = session.new_tab(wid, String::new(), false);
            let gid = session
                .create_group(first, "Travel".into(), "#5998F6".into())
                .unwrap();
            session.set_group(second, Some(gid));
            session.select(dragged);
            let settings = model::Settings {
                vertical,
                ..Default::default()
            };
            let view = Snapshot::new(
                session.window(wid).unwrap(),
                &settings,
                (1280, 800, dpi, false),
                None,
            );
            let hit = |id| {
                view.layout
                    .hits
                    .iter()
                    .find_map(|&(r, action)| (action == Action::Select(id)).then_some(r))
                    .unwrap()
            };
            let point = |r: RECT, grip| {
                if vertical {
                    POINT {
                        x: r.left + 8,
                        y: r.top + grip,
                    }
                } else {
                    POINT {
                        x: r.left + grip,
                        y: r.top + 8,
                    }
                }
            };
            let origin = hit(dragged);
            let width = if vertical {
                origin.bottom - origin.top
            } else {
                origin.right - origin.left
            };
            let grip = width / 3;
            let start = point(origin, grip);
            let at = point(hit(first), grip);
            let now = Instant::now();
            let motion = DragMotion::default();
            let mut preview = Preview::new(&view, dragged, start, None, now).unwrap();
            assert_eq!(
                super::super::group_slot(&view, dragged, at, false),
                Some((gid, 0))
            );
            let slot = motion.resolve_slot(&view, dragged, at, &preview).unwrap();
            assert_eq!(slot, (gid, 1));

            preview.update(at, slot.1, Some(slot.0), true, now);
            let left = &preview.tabs[1];
            let right = &preview.tabs[2];
            assert_eq!((left.id, right.id), (first, second));
            assert_eq!(left.offset.value(now), 0);
            assert_eq!(
                left.offset.value(now + SLIDE / 2),
                -(preview.stride + 1) / 2
            );
            let end = now + SLIDE;
            let lifted = preview.position(at);
            let gap = preview.stride - width;
            assert_eq!(
                left.axis + left.offset.value(end) + left.width + gap,
                lifted
            );
            assert_eq!(lifted + width + gap, right.axis + right.offset.value(end));

            motion.preview.replace(Some(preview));
            assert_eq!(motion.drop_slot(&view, dragged, at), Some(slot));
        }
    }

    #[test]
    fn existing_group_tints_crossfade_reverse_and_clear() {
        let mut session = model::Session::default();
        let wid = session.new_window(String::new());
        let id = session.window(wid).unwrap().active;
        let now = Instant::now();
        let view = Snapshot::new(
            session.window(wid).unwrap(),
            &model::Settings::default(),
            (1280, 800, 96, false),
            None,
        );
        let at = POINT { x: 50, y: 20 };
        let mut p = Preview::new(&view, id, at, None, now).unwrap();
        p.update(at, 0, Some(5), true, now);
        let switch = now + SLIDE;
        p.update(at, 0, Some(9), true, switch);
        let mid = switch + SLIDE / 2;
        assert_eq!(p.previous_rail.unwrap().1.value(mid), 50);
        assert_eq!(p.rail_fade.value(mid), 50);
        p.update(at, 0, Some(5), true, mid);
        assert_eq!(p.rail_fade.value(mid), 50);
        assert_eq!(p.previous_rail.unwrap().0, 9);
        p.update(at, 0, None, true, mid);
        assert_eq!(p.rail_fade.value(mid + SLIDE), 0);
        assert!(!p.active(mid + SLIDE));
    }

    #[test]
    fn tint_precedes_group_commit_and_fades_when_tabs_separate() {
        let mut session = model::Session::default();
        let wid = session.new_window(String::new());
        let dragged = session.window(wid).unwrap().active;
        let peer = session.new_tab(wid, String::new(), false);
        let view = Snapshot::new(
            session.window(wid).unwrap(),
            &model::Settings::default(),
            (1280, 800, 96, false),
            None,
        );
        let start = POINT { x: 60, y: 20 };
        let now = Instant::now();
        for animate in [true, false] {
            let mut p = Preview::new(&view, dragged, start, None, now).unwrap();
            p.candidate = Some((peer, now, 50));
            p.advance_group(now, animate);
            assert!(p.group_hint.is_none());
            p.advance_group(now + HINT_DELAY, animate);
            assert_eq!(p.group_hint.is_some(), animate);
            assert!(p.group.is_none());
            let ready = now + HOLD;
            p.advance_group(ready, animate);
            assert_eq!(p.group, Some(peer));
            let end = ready + SLIDE;
            assert_eq!(p.group_hint.unwrap().1.value(end), 100);
            p.update(start, 0, None, animate, end);
            assert!(p.group.is_none());
            let fade = p.group_hint.unwrap().1;
            assert_eq!(fade.active(end), animate);
            assert_eq!(fade.value(end + SLIDE), 0);
        }
    }

    #[test]
    fn small_overlap_and_hand_motion_keep_group_dwell_but_a_pass_does_not() {
        for dpi in [96, 144] {
            let mut session = model::Session::default();
            let wid = session.new_window(String::new());
            let dragged = session.window(wid).unwrap().active;
            let peer = session.new_tab(wid, String::new(), false);
            let view = Snapshot::new(
                session.window(wid).unwrap(),
                &model::Settings::default(),
                (1800, 900, dpi, false),
                None,
            );
            let now = Instant::now();
            let mut p = Preview::new(&view, dragged, POINT { x: 60, y: 20 }, None, now).unwrap();
            let width = p.tabs[0].width;
            let at = |percent| POINT {
                x: p.tabs[1].axis - width + p.grip + width * percent / 100,
                y: 20,
            };
            let (edge, near, retreat, past) = (at(5), at(20), at(14), at(45));
            p.update(edge, 0, None, false, now);
            assert!(p.candidate.is_none());
            p.update(near, 0, None, false, now);
            let later = now + Duration::from_millis(180);
            p.update(retreat, 0, None, false, later);
            assert_eq!(p.candidate.map(|(id, t, _)| (id, t)), Some((peer, now)));
            p.update(past, 0, None, false, later);
            assert_eq!(p.candidate.unwrap().1, later);
            assert!(p.group.is_none());
            p.update(edge, 0, None, false, later);
            assert!(p.candidate.is_none());
        }
    }

    #[test]
    fn hovering_within_a_label_preserves_dwell_and_updates_pointer() {
        let motion = DragMotion::default();
        let since = Instant::now();
        motion
            .hover
            .set(Some((12, 34, since, POINT { x: 40, y: 19 })));
        // Staying on the same chip must not restart a native timer.
        motion.hover_group(std::ptr::null_mut(), 12, Some(34), POINT { x: 51, y: 20 });
        let (tab, group, started, at) = motion.hover.get().unwrap();
        assert_eq!((tab, group, started, at.x, at.y), (12, 34, since, 51, 20));
    }

    #[test]
    fn incoming_tab_keeps_the_pre_snap_group_when_the_strip_shrinks() {
        let mut session = model::Session::default();
        let source = session.new_window(String::new());
        let dragged = session.window(source).unwrap().active;
        let dest = session.new_window(String::new());
        let a = session.new_tab(dest, String::new(), false);
        let b = session.new_tab(dest, String::new(), false);
        let first = session
            .create_group(a, "Travel".into(), "#5998F6".into())
            .unwrap();
        session
            .create_group(b, "Work".into(), "#F59667".into())
            .unwrap();
        for _ in 0..3 {
            session.new_tab(dest, String::new(), false);
        }
        let w = session.window_mut(dest).unwrap();
        w.groups.iter_mut().for_each(|g| g.collapsed = true);
        let snapshot = |w: &model::Window| {
            Snapshot::new(w, &model::Settings::default(), (1080, 650, 96, false), None)
        };
        let old = snapshot(w);
        let chip = old
            .layout
            .hits
            .iter()
            .find(|(_, a)| *a == Action::ToggleGroup(first))
            .unwrap()
            .0;
        let at = POINT {
            x: chip.right - 4,
            y: chip.top + 5,
        };
        let (gid, _) = super::super::group_slot(&old, dragged, at, false).unwrap();
        assert_eq!(gid, first);
        session.place_dragged_tab(dragged, dest, 2, None);
        let view = snapshot(session.window(dest).unwrap());
        assert_ne!(
            super::super::group_slot(&view, dragged, at, false).map(|s| s.0),
            Some(first)
        );
        let motion = DragMotion::default();
        motion.anchor_incoming(&view, Some(gid), at);
        let preview = Preview::new(&view, dragged, at, None, Instant::now()).unwrap();
        let slot = motion.label_slot(&view, dragged, at).unwrap();
        assert_eq!(slot, (first, 1));
        assert_eq!(motion.timer_group(Some(slot.0), &preview.runs), Some(first));
        assert!(motion
            .label_slot(&view, dragged, POINT { x: at.x + 50, ..at })
            .is_none());
    }

    #[test]
    fn handoff_tracks_the_second_label_across_a_fold_until_the_pointer_moves() {
        for vertical in [false, true] {
            let mut session = model::Session::default();
            let wid = session.new_window(String::new());
            let dragged = session.window(wid).unwrap().active;
            let a = session.new_tab(wid, String::new(), false);
            let extra = session.new_tab(wid, String::new(), false);
            let b = session.new_tab(wid, String::new(), false);
            let first = session
                .create_group(a, "Travel".into(), "#5998F6".into())
                .unwrap();
            session.set_group(extra, Some(first));
            let second = session
                .create_group(b, "Work".into(), "#F59667".into())
                .unwrap();
            session.select(dragged);
            let settings = model::Settings {
                vertical,
                ..Default::default()
            };
            let w = session.window_mut(wid).unwrap();
            let snapshot =
                |w: &model::Window| Snapshot::new(w, &settings, (1280, 800, 96, false), None);
            w.groups
                .iter_mut()
                .for_each(|g| g.collapsed = g.id == second);
            let from = Rc::new(snapshot(w));
            let chip = from
                .layout
                .hits
                .iter()
                .find(|(_, a)| *a == Action::ToggleGroup(second))
                .unwrap()
                .0;
            let at = POINT {
                x: chip.left + 4,
                y: chip.top + 4,
            };
            let preview = Preview::new(&from, dragged, at, None, Instant::now()).unwrap();
            let motion = DragMotion::default();
            motion.expanded.replace(Some((first, from)));
            assert_eq!(
                motion.timer_group(Some(second), &preview.runs),
                Some(second)
            );
            assert_eq!(motion.timer_group(Some(first), &preview.runs), None);
            motion.label.set(Some((second, at)));
            w.groups
                .iter_mut()
                .for_each(|g| g.collapsed = g.id == first);
            let to = snapshot(w);
            // Folding two tabs moves the chip past the stationary pointer.
            // The untouched pointer now lies beyond the revealed member.
            assert_eq!(
                motion.label_slot(&to, dragged, at),
                Some((second, 3)),
                "vertical={vertical}"
            );
            let moved = POINT {
                x: at.x + 12,
                y: at.y,
            };
            assert_eq!(motion.label_slot(&to, dragged, moved), None);
            assert_eq!(motion.label_slot(&to, dragged, at), None);
        }
    }

    #[test]
    fn revealed_members_have_distinct_drop_positions_without_committing_expansion() {
        for vertical in [false, true] {
            let mut session = model::Session::default();
            let wid = session.new_window(String::new());
            let dragged = session.window(wid).unwrap().active;
            let first = session.new_tab(wid, String::new(), false);
            let second = session.new_tab(wid, String::new(), false);
            let gid = session
                .create_group(first, "Travel".into(), "#5998F6".into())
                .unwrap();
            session.set_group(second, Some(gid));
            session.select(dragged);
            let w = session.window_mut(wid).unwrap();
            let settings = model::Settings {
                vertical,
                ..Default::default()
            };
            w.groups[0].collapsed = true;
            let base = Snapshot::new(w, &settings, (1280, 800, 96, false), None);
            w.groups[0].collapsed = false;
            let expanded = Snapshot::new(w, &settings, base.geometry, Some(&base));
            w.groups[0].collapsed = true;
            assert!(base.window.groups[0].collapsed);
            let motion = DragMotion::default();
            assert_eq!(motion.timer_group(None, &[]), None);
            motion.expanded.replace(Some((gid, Rc::new(expanded))));
            assert_eq!(motion.delay_ms(), RETRACT_MS);
            assert_eq!(motion.timer_group(None, &[]), Some(gid));
            assert_eq!(motion.timer_group(Some(gid), &[]), None);
            let expanded = motion.expanded().unwrap();
            for (index, id) in [first, second].into_iter().enumerate() {
                let r = expanded
                    .layout
                    .hits
                    .iter()
                    .find(|(_, a)| *a == Action::Select(id))
                    .unwrap()
                    .0;
                for (at, slot) in [
                    (
                        POINT {
                            x: r.left + 1,
                            y: r.top + 1,
                        },
                        index,
                    ),
                    (
                        POINT {
                            x: r.right - 2,
                            y: r.bottom - 2,
                        },
                        index + 1,
                    ),
                ] {
                    assert_eq!(
                        super::super::group_slot(&expanded, dragged, at, false),
                        Some((gid, slot))
                    );
                }
            }
        }
    }
}
