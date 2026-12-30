use super::{
    groups::{axis, blend as tween},
    *,
};
use std::rc::Rc;

#[derive(Clone)]
pub(crate) struct Paint {
    pub(crate) id: u64,
    pub(crate) bounds: RECT,
    pub(crate) clip: RECT,
    pub(crate) closed: Option<Rc<Tab>>,
}

fn collapsed(mut r: RECT, at: i32, vertical: bool) -> RECT {
    if vertical {
        r.top = at;
        r.bottom = at;
    } else {
        r.left = at;
        r.right = at;
    }
    r
}

impl Layout {
    fn strip_action(&self, action: Action) -> Option<RECT> {
        self.hits[..self.chrome_count]
            .iter()
            .find_map(|&(r, candidate)| (candidate == action).then_some(r))
    }

    /// A selected split pane or an overflow tab need not be visible in the strip.
    pub fn has_strip_tab(&self, id: u64) -> bool {
        self.strip_action(Action::Select(id)).is_some()
    }

    pub fn forget_tab_lifecycle_paint(&mut self) {
        self.tab_lifecycle = None;
    }

    pub fn same_strip_slots(&self, other: &Self) -> bool {
        fn slots(layout: &Layout) -> impl Iterator<Item = Action> + '_ {
            layout.hits[..layout.chrome_count]
                .iter()
                .map(|&(_, a)| a)
                .filter(|a| matches!(a, Action::Select(_) | Action::ToggleGroup(_)))
        }
        slots(self).eq(slots(other))
    }

    pub fn tab_strip_damage(&self, dpi: u32) -> RECT {
        if self.toolbar.left > 0 {
            rect(
                0,
                self.toolbar.bottom,
                self.toolbar.left,
                self.content.bottom,
            )
        } else {
            rect(
                0,
                0,
                self.caption_backdrop.right,
                self.toolbar.top + px(2, dpi),
            )
        }
    }

    /// Find the boundary in the layout without the tab. The two endpoints
    /// keep the changing tab between the same neighbors throughout the tween.
    fn tab_boundary(&self, other: &Self, tab: RECT, vertical: bool) -> i32 {
        let (start, end) = axis(tab, vertical);
        self.hits[..self.chrome_count]
            .iter()
            .filter(|(_, a)| {
                matches!(
                    a,
                    Action::Select(_) | Action::ToggleGroup(_) | Action::NewTab
                )
            })
            .filter_map(|&(r, a)| Some((axis(r, vertical), axis(other.strip_action(a)?, vertical))))
            .filter_map(|((left, right), (old_left, old_right))| {
                if left >= end {
                    Some((false, left - end, old_left))
                } else {
                    (right <= start).then_some((true, start - right, old_right))
                }
            })
            .min()
            .map_or(start, |(_, _, edge)| edge)
    }

    fn tween_lifecycle_strip(&self, previous: &Self, progress: f32) -> Self {
        let vertical = self.toolbar.left > 0;
        let mut out = self.tween_strip(previous, progress);
        for (bounds, action) in &mut out.hits[..out.chrome_count] {
            if previous.strip_action(*action).is_some() {
                continue;
            }
            let slot = match *action {
                Action::Close(id) => self.strip_action(Action::Select(id)).unwrap_or(*bounds),
                Action::Select(_) | Action::ToggleGroup(_) | Action::NewTab => *bounds,
                _ => continue,
            };
            // Pagination can reveal additional slots as a tab closes. Grow
            // them from the same old boundary used for an ordinary insertion.
            let edge = self.tab_boundary(previous, slot, vertical);
            *bounds = tween(collapsed(*bounds, edge, vertical), *bounds, progress);
        }
        for run in &mut out.group_runs {
            if previous.strip_action(Action::ToggleGroup(run.id)).is_none() {
                let edge = self.tab_boundary(previous, run.chip, vertical);
                run.chip = tween(collapsed(run.chip, edge, vertical), run.chip, progress);
                run.rail = tween(collapsed(run.rail, edge, vertical), run.rail, progress);
            }
        }
        out
    }

    fn set_tab_lifecycle(&mut self, id: u64, bounds: RECT, closed: Option<Rc<Tab>>) {
        // Mask the animated axis so the tab's glyphs and curved foot cannot
        // cover a neighbor. Preserve the ordinary cross-axis extent.
        let mut clip = bounds;
        if self.toolbar.left > 0 {
            clip.left = 0;
            clip.right = self.toolbar.left;
        } else {
            clip.top = 0;
            clip.bottom = self.toolbar.bottom;
        }
        self.tab_lifecycle = Some(Paint {
            id,
            bounds,
            clip,
            closed,
        });
    }

    /// Paint-only insertion grows the new slot while neighbors reflow.
    pub fn tab_opening(&self, previous: &Self, id: u64, progress: f32) -> Option<Self> {
        let mut out = self.tween_lifecycle_strip(previous, progress);
        let bounds = out.strip_action(Action::Select(id))?;
        out.set_tab_lifecycle(id, bounds, None);
        Some(out)
    }

    /// Paint-only removal. The departing tab owns one compact record, and
    /// its ghost never joins the input or accessibility layout.
    pub fn tab_closing(&self, previous: &Self, tab: &Rc<Tab>, progress: f32) -> Option<Self> {
        let id = tab.id;
        let start = previous.strip_action(Action::Select(id))?;
        let vertical = self.toolbar.left > 0;
        let edge = previous.tab_boundary(self, start, vertical);
        let bounds = tween(start, collapsed(start, edge, vertical), progress);
        let mut out = self.tween_lifecycle_strip(previous, progress);
        out.set_tab_lifecycle(id, bounds, Some(tab.clone()));
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_lifecycle_animates_slot_and_neighbors_in_both_orientations() {
        let tab = |id| Tab {
            id,
            url: "https://example.com/".into(),
            ..Tab::default()
        };
        let before = Window {
            tabs: vec![tab(1), tab(3), tab(4), tab(5)],
            active: 1,
            ..Window::default()
        };
        let mut after = before.clone();
        after.tabs.insert(1, tab(2));
        for vertical in [false, true] {
            let settings = Settings {
                vertical,
                ..Settings::default()
            };
            let old = layout(1100, 720, 96, &before, &settings, false);
            let new = layout(1100, 720, 96, &after, &settings, false);
            let slot = |layout: &Layout, id| {
                axis(layout.strip_action(Action::Select(id)).unwrap(), vertical)
            };
            let open = new.tab_opening(&old, 2, 0.5).unwrap();
            let close = old.tab_closing(&new, &Rc::new(tab(2)), 0.5).unwrap();
            let (start, end) = slot(&new, 2);
            let departure = close.tab_lifecycle.as_ref().unwrap();
            for (frame, (left, right)) in [
                (&open, slot(&open, 2)),
                (&close, axis(departure.bounds, vertical)),
            ] {
                assert!(right - left > 0 && right - left < end - start);
                assert!(slot(frame, 1).1 <= left && right <= slot(frame, 3).0);
                let midpoint = (slot(&old, 3).0 + slot(&new, 3).0) / 2;
                assert!(slot(frame, 3).0.abs_diff(midpoint) <= 1);
                assert_eq!(frame.toolbar.left, new.toolbar.left);
                assert_eq!(frame.toolbar.top, new.toolbar.top);
            }
            assert!(open.tab_lifecycle.as_ref().unwrap().closed.is_none());
            assert_eq!(departure.closed.as_ref().unwrap().id, 2);
            let x = (departure.bounds.left + departure.bounds.right) / 2;
            let y = (departure.bounds.top + departure.bounds.bottom) / 2;
            assert!(!close.has_strip_tab(2));
            assert_eq!(close.hit(x, y), None);
            assert_eq!(close.frame_hit(x, y), HTCLIENT);
            let button = close.strip_action(Action::Close(3)).unwrap();
            assert_eq!(
                close.hit((button.left + button.right) / 2, button.top),
                Some(Action::Close(3)),
            );
            if !vertical {
                let width = |layout| {
                    let (left, right) = slot(layout, 3);
                    right - left
                };
                assert!(width(&new) < width(&close) && width(&close) < width(&old));
            }
            assert!(!old.has_strip_tab(2));
        }
    }
}
