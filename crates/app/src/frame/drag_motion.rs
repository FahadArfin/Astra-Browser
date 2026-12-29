//! Temporary tab-strip positions during a native captured drag.

use super::{
    in_tab_strip, motion, same_rect, Action, Cell, InvalidateRect, KillTimer, RefCell, SetTimer,
    Snapshot, HWND, POINT, RECT,
};
use std::{
    rc::Rc,
    time::{Duration, Instant},
};

pub(super) const TIMER: usize = 0xa52b;
const FRAME_MS: u32 = 12;
const HOLD: Duration = Duration::from_millis(340);
const SLIDE: Duration = Duration::from_millis(105);

#[derive(Default)]
pub(super) struct DragMotion {
    preview: RefCell<Option<Preview>>,
    running: Cell<bool>,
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
    candidate: Option<(u64, Instant, i32)>,
    group: Option<u64>,
    can_group: bool,
    rail: Option<u64>,
    rail_fade: Slide,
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
        let plus_edge = bounds.right;
        if !vertical && !pinned {
            let button = |a| {
                view.layout
                    .hits
                    .iter()
                    .find_map(|(r, action)| (*action == a).then_some(*r))
            };
            if let (Some(plus), Some(search)) = (button(Action::NewTab), button(Action::SearchTabs))
            {
                limit = limit.max(
                    search.left
                        - (plus.right - bounds.right)
                        - tabs[dragged].width
                        - super::pixels(4, view.geometry.2),
                );
                bounds.right = search.left;
                bounds.top = 0;
                bounds.bottom = view.layout.address.top;
            }
        }
        let stride = tabs[dragged].width + super::pixels(4, view.geometry.2);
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
            candidate: None,
            group: None,
            can_group: !vertical && !pinned,
            pinned,
            rail: None,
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
        let position =
            (axis(pointer, self.vertical) - self.grip).clamp(self.tabs[0].axis, self.limit);
        let dragged_offset = position - self.tabs[source].axis;
        let mut changed = self.dragged_offset != dragged_offset;
        self.dragged_offset = dragged_offset;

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
            changed |= self.tabs[i].offset.retarget(distance, animate, now);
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
            changed |= run.shift.retarget(shift, animate, now);
            changed |= run.grow.retarget(grow, animate, now);
        }
        if let Some(gid) = rail {
            if self.rail != rail {
                self.rail = Some(gid);
                self.rail_fade.from = 0;
                self.rail_fade.to = 0;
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
                    (overlap * 100 >= dragged.width.min(slot.width) * 30)
                        .then_some((overlap, slot.id))
                })
                .max()
                .map(|(_, id)| id);
            if candidate != self.candidate.map(|(id, _, _)| id)
                || (self.group.is_none()
                    && self
                        .candidate
                        .is_some_and(|(_, _, x)| (position - x).abs() > 8))
            {
                self.candidate = candidate.map(|id| (id, now, position));
                changed |= self.group.take().is_some();
            }
        }
        changed
    }

    fn active(&self, now: Instant) -> bool {
        (self.candidate.is_some() && self.group.is_none())
            || self
                .runs
                .iter()
                .any(|r| r.shift.active(now) || r.grow.active(now))
            || self.rail_fade.active(now)
            || self.tabs.iter().any(|tab| tab.offset.active(now))
    }
}

impl DragMotion {
    pub(super) fn update(
        &self,
        hwnd: HWND,
        view: &Snapshot,
        id: u64,
        start: POINT,
        pointer: POINT,
        destination: usize,
    ) {
        let animate = motion::animations_enabled();
        let now = Instant::now();
        let (old, next, active) = {
            let mut state = self.preview.borrow_mut();
            let rebuild = state
                .as_ref()
                .is_none_or(|p| !p.same_drag(id, start) || !Rc::ptr_eq(&p.layout, &view.layout));
            let old = if rebuild {
                let previous = state.take();
                *state = Preview::new(view, id, start, previous.as_ref(), now);
                previous.map(|p| p.bounds)
            } else {
                None
            };
            let (next, active) = state.as_mut().map_or((None, false), |p| {
                let slot = super::group_slot(view, id, pointer, p.pinned);
                let changed = p.update(
                    pointer,
                    slot.map_or(destination, |v| v.1),
                    slot.map(|v| v.0),
                    animate,
                    now,
                );
                let active = p.active(now);
                let redraw = rebuild || changed || (self.running.get() && !active);
                (redraw.then_some(p.bounds), active)
            });
            (old, next, active)
        };

        self.schedule(hwnd, active);
        let old = old.filter(|r| next.is_none_or(|next| !same_rect(*r, next)));
        for bounds in [old, next].into_iter().flatten() {
            unsafe { InvalidateRect(hwnd, &bounds, 0) };
        }
    }

    fn schedule(&self, hwnd: HWND, active: bool) {
        if active && !self.running.get() {
            if unsafe { SetTimer(hwnd, TIMER, FRAME_MS, None) } != 0 {
                self.running.set(true);
            } else if let Some(p) = self.preview.borrow_mut().as_mut() {
                for tab in &mut p.tabs {
                    tab.offset.from = tab.offset.to;
                }
            }
        } else if !active && self.running.replace(false) {
            unsafe { KillTimer(hwnd, TIMER) };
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
                if let Some((target, since, _)) = p.candidate {
                    if now.duration_since(since) >= HOLD {
                        p.group = Some(target);
                    }
                }
                (Some(p.bounds), p.active(now))
            });
        self.schedule(hwnd, active);
        if let Some(bounds) = bounds {
            unsafe { InvalidateRect(hwnd, &bounds, 0) };
        }
    }

    pub(super) fn drop_intent(&self, id: u64, point: POINT) -> Option<u64> {
        let state = self.preview.borrow();
        let Some(p) = state
            .as_ref()
            .filter(|p| p.can_group && p.tabs[p.dragged].id == id)
        else {
            return None;
        };
        let left = p.tabs[p.dragged].axis + p.dragged_offset;
        if ((point.x - p.grip).clamp(p.tabs[0].axis, p.limit) - left).abs() > 12 {
            return None;
        }
        p.group
    }

    pub(super) fn clear(&self, hwnd: HWND) {
        let old = self.preview.take();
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
        let plus_shift = if p.can_group {
            (p.tabs[p.dragged].axis + p.dragged_offset + p.tabs[p.dragged].width - p.plus_edge)
                .max(0)
        } else {
            0
        };
        Some(ui::TabMotion {
            dragged,
            offsets,
            plus_shift,
            group_target: p.group,
            runs: p
                .runs
                .iter()
                .map(|r| (r.gid, r.shift.value(now), r.grow.value(now)))
                .collect(),
            rail: p.rail.map(|gid| (gid, p.rail_fade.value(now) as u32)),
        })
    }
}
