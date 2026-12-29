use super::*;

fn shift(r: &mut RECT, vertical: bool, delta: i32) {
    if vertical {
        r.top += delta;
        r.bottom += delta;
    } else {
        r.left += delta;
        r.right += delta;
    }
}
pub(super) fn axis(r: RECT, vertical: bool) -> (i32, i32) {
    if vertical {
        (r.top, r.bottom)
    } else {
        (r.left, r.right)
    }
}
pub(super) fn blend(a: RECT, b: RECT, t: f32) -> RECT {
    let mix = |x: i32, y: i32| x + ((y - x) as f32 * t).round() as i32;
    rect(
        mix(a.left, b.left),
        mix(a.top, b.top),
        mix(a.right, b.right),
        mix(a.bottom, b.bottom),
    )
}

impl Layout {
    /// Only the paint geometry changes. Native children and input use the settled layout.
    pub fn group_slide(
        &self,
        old: &Layout,
        w: &Window,
        gid: u64,
        closing: bool,
        t: f32,
    ) -> Option<Self> {
        let vertical = self.toolbar.left > 0;
        let run = self.group_runs.iter().find(|g| g.id == gid)?;
        let before = old.group_runs.iter().find(|g| g.id == gid)?;
        let mut out = self.clone();
        let start: HashMap<_, _> = old.hits[..old.chrome_count]
            .iter()
            .map(|&(r, a)| (a, r))
            .collect();
        let member = |a: Action| match a {
            Action::Select(id) | Action::Close(id) => w
                .tabs
                .iter()
                .any(|tab| tab.id == id && tab.group == Some(gid)),
            _ => false,
        };
        let (full, amount) = if closing { (before, 1.0 - t) } else { (run, t) };
        let end = axis(full.rail, vertical).1;
        let chip = blend(before.chip, run.chip, t);
        let edge = axis(chip, vertical).1;
        let extent = end - axis(full.chip, vertical).1;
        let offset =
            edge - axis(full.chip, vertical).1 - ((1.0 - amount) * extent as f32).round() as i32;
        let mut clip = if vertical {
            rect(0, edge, self.content.left, edge + extent)
        } else {
            rect(edge, 0, edge + extent, self.toolbar.top)
        };
        if vertical {
            clip.bottom = end + offset;
        } else {
            clip.right = end + offset;
        }
        out.fold_clip = Some((gid, clip));
        for group in &mut out.group_runs {
            if let Some(prev) = old.group_runs.iter().find(|g| g.id == group.id) {
                group.chip = blend(prev.chip, group.chip, t);
                group.rail = blend(prev.rail, group.rail, t);
            }
        }
        for (r, a) in &mut out.hits[..out.chrome_count] {
            if member(*a) {
                shift(r, vertical, offset);
            } else if let Some(prev) = start.get(a).copied() {
                *r = blend(prev, *r, t);
            } else if closing && !vertical && matches!(a, Action::Select(_) | Action::Close(_)) {
                // Tabs returning from overflow have no starting rectangle.
                // Reveal them in the space opening before the new-tab button
                // instead of painting them across the moving neighbors.
                if let Some(plus) = start.get(&Action::NewTab) {
                    *r = blend(rect(plus.left, r.top, plus.left, r.bottom), *r, t);
                }
            }
        }
        if closing {
            let ghosts: Vec<_> = old.hits[..old.chrome_count]
                .iter()
                .filter_map(|&(mut r, a)| {
                    if !member(a) {
                        return None;
                    }
                    shift(&mut r, vertical, offset);
                    Some((r, a))
                })
                .collect();
            out.hits
                .splice(out.chrome_count..out.chrome_count, ghosts.iter().copied());
            out.chrome_count += ghosts.len();
        }
        Some(out)
    }

    /// Returns the preview and the stable insertion anchor for a group drag.
    pub fn group_drag(
        &self,
        w: &Window,
        gid: u64,
        delta: i32,
    ) -> Option<(Self, Option<(Action, bool)>)> {
        let vertical = self.toolbar.left > 0;
        let key = |a: Action| match a {
            Action::Select(id) | Action::Close(id) => w
                .tabs
                .iter()
                .find(|t| t.id == id)
                .and_then(|t| t.group)
                .map_or(Action::Select(id), Action::ToggleGroup),
            _ => a,
        };
        let source = Action::ToggleGroup(gid);
        let pinned = w.group_tabs(gid).next().is_some_and(|t| t.pinned);
        let mut blocks: Vec<(Action, i32, i32)> = Vec::new();
        for &(r, a) in &self.hits[..self.chrome_count] {
            if !matches!(a, Action::Select(_) | Action::ToggleGroup(_)) {
                continue;
            }
            let k = key(a);
            let lane = match k {
                Action::Select(id) => w.tabs.iter().find(|t| t.id == id).is_some_and(|t| t.pinned),
                Action::ToggleGroup(id) => w.group_tabs(id).next().is_some_and(|t| t.pinned),
                _ => false,
            };
            if pinned != lane {
                continue;
            }
            let (left, right) = axis(r, vertical);
            if let Some(last) = blocks.last_mut().filter(|b| b.0 == k) {
                last.2 = right;
            } else {
                blocks.push((k, left, right));
            }
        }
        let i = blocks.iter().position(|b| b.0 == source)?;
        let (_, left, right) = blocks[i];
        let dx = delta.clamp(blocks.first()?.1 - left, blocks.last()?.2 - right);
        let width = if dx > 0 {
            blocks.get(i + 1).map_or(0, |b| b.1 - left)
        } else if i > 0 {
            right - blocks[i - 1].2
        } else {
            0
        };
        let mut dest = None;
        let mut offsets = HashMap::from([(source, dx)]);
        if dx > 0 {
            for &(k, a, b) in &blocks[i + 1..] {
                if right + dx < (a + b) / 2 {
                    break;
                }
                offsets.insert(k, -width);
                dest = Some((k, true));
            }
        } else {
            for &(k, a, b) in blocks[..i].iter().rev() {
                if left + dx > (a + b) / 2 {
                    break;
                }
                offsets.insert(k, width);
                dest = Some((k, false));
            }
        }
        let mut out = self.clone();
        let hits = &mut out.hits[..out.chrome_count];
        for (r, a) in hits.iter_mut() {
            if let Some(&d) = offsets.get(&key(*a)) {
                shift(r, vertical, d);
            }
        }
        // The painter traverses hits in reverse, so the dragged tabs sit on top.
        hits.sort_by_key(|(_, a)| key(*a) != source);
        let count = hits.iter().take_while(|(_, a)| key(*a) == source).count();
        let cover = if vertical {
            rect(0, left + dx, self.content.left, right + dx)
        } else {
            rect(left + dx, 0, right + dx, self.toolbar.top)
        };
        out.raised_group = Some((gid, count, cover));
        for run in &mut out.group_runs {
            if let Some(&d) = offsets.get(&Action::ToggleGroup(run.id)) {
                shift(&mut run.chip, vertical, d);
                shift(&mut run.rail, vertical, d);
            }
        }
        out.group_runs.sort_by_key(|run| run.id == gid);
        Some((out, dest))
    }
}

impl Layout {
    /// Reserve room for an incoming group, keeping the address bar and window
    /// controls fixed. Use spare space first, compress only on a crowded strip.
    pub fn incoming_group(&self, marker: RECT, extent: i32) -> Self {
        let mut out = self.clone();
        let vertical = self.toolbar.left > 0;
        let at = if vertical {
            (marker.top + marker.bottom) / 2
        } else {
            (marker.left + marker.right) / 2
        };
        let controls = &mut out.hits[..out.chrome_count];
        let Some(plus) = controls
            .iter()
            .find(|(_, a)| *a == Action::NewTab)
            .map(|(r, _)| *r)
        else {
            return out;
        };
        let first = controls
            .iter()
            .filter(|(_, a)| matches!(a, Action::Select(_) | Action::ToggleGroup(_)))
            .map(|(r, _)| axis(*r, vertical).0)
            .min()
            .unwrap_or(axis(plus, vertical).0);
        let end = axis(plus, vertical).1;
        let limit = if vertical {
            controls
                .iter()
                .filter(|(r, a)| matches!(a, Action::Vertical | Action::SearchTabs) && r.top >= end)
                .map(|(r, _)| r.top)
                .min()
                .unwrap_or(self.content.bottom)
        } else {
            self.caption_backdrop.right
        };
        let spare = (limit - end - 4).max(0);
        let span = (axis(plus, vertical).0 - first).max(1);
        let width = extent.min(spare + span / 3).max(0);
        let squeeze = (width - spare).max(0);
        let project = |x: i32| {
            x - (((x - first).clamp(0, span) as i64 * squeeze as i64) / span as i64) as i32
                + if x >= at { width } else { 0 }
        };
        let adjust = |r: &mut RECT| {
            let (lo, hi) = axis(*r, vertical);
            let a = project(lo);
            let b = project(hi - 1) + 1;
            if vertical {
                r.top = a;
                r.bottom = b;
            } else {
                r.left = a;
                r.right = b;
            }
        };
        for (r, action) in controls {
            match action {
                Action::ToggleGroup(_) | Action::Select(_) | Action::Close(_) => adjust(r),
                Action::NewTab => shift(r, vertical, width - squeeze),
                _ => {}
            }
        }
        for run in &mut out.group_runs {
            adjust(&mut run.chip);
            adjust(&mut run.rail);
        }
        out
    }

    pub fn tween_strip(&self, from: &Self, t: f32) -> Self {
        let mut out = self.clone();
        for (i, (r, a)) in out.hits[..out.chrome_count].iter_mut().enumerate() {
            // The raised block already follows the pointer at full speed.
            if out.raised_group.is_some_and(|(_, count, _)| i < count) {
                continue;
            }
            // Docking inserts new controls. Match existing tabs by identity across the shift.
            let previous = from
                .hits
                .get(i)
                .filter(|(_, b)| a == b)
                .or_else(|| from.hits[..from.chrome_count].iter().find(|(_, b)| a == b));
            let Some((old, _)) = previous else { continue };
            if matches!(
                a,
                Action::NewTab | Action::ToggleGroup(_) | Action::Select(_) | Action::Close(_)
            ) {
                *r = blend(*old, *r, t);
            }
        }
        // A whole group entering or leaving changes every subsequent
        // index. Keep each rail attached to its own animated label.
        for r in &mut out.group_runs {
            if out.raised_group.is_some_and(|(gid, _, _)| gid == r.id) {
                continue;
            }
            if let Some(old) = from.group_runs.iter().find(|old| old.id == r.id) {
                r.chip = blend(old.chip, r.chip, t);
                r.rail = blend(old.rail, r.rail, t);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn receiving_tabs_make_room_and_reverse_without_moving_the_toolbar() {
        let w = Window {
            active: 1,
            tabs: (1..=3)
                .map(|id| Tab {
                    id,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        for vertical in [false, true] {
            let base = layout(
                1260,
                820,
                96,
                &w,
                &Settings {
                    vertical,
                    ..Default::default()
                },
                false,
            );
            let position = |l: &Layout, id| {
                axis(
                    l.hits
                        .iter()
                        .find(|(_, a)| *a == Action::Select(id))
                        .unwrap()
                        .0,
                    vertical,
                )
                .0
            };
            let x = position(&base, 2);
            let open = base.incoming_group(rect(x - 2, x - 2, x + 2, x + 2), 110);
            let mid = open.tween_strip(&base, 0.5);
            assert_eq!(position(&open, 1), position(&base, 1));
            assert!(position(&mid, 2) > x && position(&mid, 2) < position(&open, 2));
            assert_eq!(position(&base.tween_strip(&open, 1.), 2), x);
            assert_eq!(base.address.left, mid.address.left);
            assert_eq!(base.address.top, mid.address.top);
        }
    }

    #[test]
    fn slide_and_drag_follow_the_whole_block_on_both_axes() {
        let mut w = Window {
            active: 3,
            tabs: (1..=3)
                .map(|id| Tab {
                    id,
                    group: (id != 3).then_some(9),
                    ..Default::default()
                })
                .collect(),
            groups: vec![Group {
                id: 9,
                name: "YouTube".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        for vertical in [false, true] {
            let settings = Settings {
                vertical,
                ..Default::default()
            };
            w.groups[0].collapsed = false;
            let open = layout(1250, 820, 96, &w, &settings, false);
            let start = |l: &Layout, a: Action| {
                axis(
                    l.hits.iter().find(|(_, action)| *action == a).unwrap().0,
                    vertical,
                )
                .0
            };
            let (preview, dest) = open.group_drag(&w, 9, 1000).unwrap();
            assert_eq!(dest, Some((Action::Select(3), true)));
            let chip = Action::ToggleGroup(9);
            let dx = start(&preview, chip) - start(&open, chip);
            assert!(dx > 0);
            let sliding = preview.tween_strip(&open, 0.5);
            let peer = Action::Select(3);
            assert!(start(&preview, peer) < start(&sliding, peer));
            assert!(start(&sliding, peer) < start(&open, peer));
            assert_eq!(start(&sliding, chip), start(&preview, chip));
            for a in [Action::Select(1), Action::Select(2), Action::Close(1)] {
                assert_eq!(start(&preview, a) - start(&open, a), dx);
                assert_eq!(start(&sliding, a), start(&preview, a));
            }
            w.groups[0].collapsed = true;
            let closed = layout(1250, 820, 96, &w, &settings, false);
            let mid = closed.group_slide(&open, &w, 9, true, 0.5).unwrap();
            let reverse = open.group_slide(&closed, &w, 9, false, 0.5).unwrap();
            let neighbor = Action::Select(3);
            assert!(start(&closed, neighbor) < start(&mid, neighbor));
            assert!(start(&mid, neighbor) < start(&open, neighbor));
            assert!((start(&mid, neighbor) - start(&reverse, neighbor)).abs() <= 1);
            assert_eq!(closed.group_drag(&w, 9, 1000).unwrap().1, dest);
        }
    }
}
