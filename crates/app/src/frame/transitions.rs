use super::{motion, redraw_action, Action, Cell, InvalidateRect, KillTimer, SetTimer, HWND};
use std::time::{Duration, Instant};

pub(super) const TIMER: usize = 0xA518;
const DURATION: Duration = Duration::from_millis(100);

#[derive(Clone, Copy)]
struct Fade {
    started: Instant,
    from: u32,
    to: u32,
}

impl Fade {
    fn level(self, now: Instant) -> u32 {
        let elapsed = now.saturating_duration_since(self.started).min(DURATION);
        let progress = (elapsed.as_micros() * 100 / DURATION.as_micros()) as u32;
        (self.from * (100 - progress) + self.to * progress) / 100
    }

    fn finished(self, now: Instant) -> bool {
        now.saturating_duration_since(self.started) >= DURATION
    }
}

#[derive(Default)]
pub(super) struct Transitions {
    // Keep a small number of outgoing highlights when the pointer crosses
    // several controls before their fades complete.
    hover: Cell<[Option<(Action, Fade)>; 4]>,
    focus: Cell<Option<Fade>>,
    running: Cell<bool>,
}

fn animate_hover(action: Action) -> bool {
    !matches!(action, Action::Quick(_) | Action::Import)
}

fn level(on: bool) -> u32 {
    if on {
        100
    } else {
        0
    }
}

impl Transitions {
    pub(super) fn time(&self) -> Option<Instant> {
        self.running.get().then(Instant::now)
    }

    pub(super) fn hover_level(&self, action: Action, hot: bool, now: Option<Instant>) -> u32 {
        now.and_then(|now| {
            self.hover
                .get()
                .into_iter()
                .flatten()
                .find_map(|(target, fade)| (action == target).then(|| fade.level(now)))
        })
        .unwrap_or_else(|| level(hot))
    }

    pub(super) fn focus_level(&self, focused: bool, now: Option<Instant>) -> u32 {
        now.zip(self.focus.get())
            .map_or_else(|| level(focused), |(now, fade)| fade.level(now))
    }

    pub(super) unsafe fn hover_changed(
        &self,
        hwnd: HWND,
        layout: &ui::Layout,
        old: Option<Action>,
        next: Option<Action>,
    ) {
        let eligible = [old, next].into_iter().flatten().any(animate_hover);
        if !eligible {
            return;
        }
        if !motion::animations_enabled() {
            self.clear(hwnd, layout);
            return;
        }
        let now = Instant::now();
        let mut entries = self.hover.get();
        for (action, on) in [(old, false), (next, true)] {
            let Some(action) = action.filter(|action| animate_hover(*action)) else {
                continue;
            };
            let existing = entries
                .iter()
                .position(|entry| entry.is_some_and(|(target, _)| target == action));
            let slot = existing
                .or_else(|| entries.iter().position(Option::is_none))
                .unwrap_or_else(|| {
                    entries
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, entry)| entry.map(|(_, fade)| fade.started))
                        .map_or(0, |(slot, _)| slot)
                });
            let from = if let Some((target, fade)) = entries[slot] {
                if target == action {
                    fade.level(now)
                } else {
                    self.redraw_hover(hwnd, layout, target);
                    level(!on)
                }
            } else {
                level(!on)
            };
            let to = level(on);
            entries[slot] = (from != to).then_some((
                action,
                Fade {
                    started: now,
                    from,
                    to,
                },
            ));
        }
        self.hover.set(entries);
        self.schedule(hwnd, layout);
    }

    pub(super) unsafe fn focus_changed(&self, hwnd: HWND, layout: &ui::Layout, focused: bool) {
        if motion::animations_enabled() {
            let now = Instant::now();
            let from = self.focus_level(!focused, Some(now));
            let to = level(focused);
            self.focus.set((from != to).then_some(Fade {
                started: now,
                from,
                to,
            }));
            self.schedule(hwnd, layout);
        } else {
            self.clear(hwnd, layout);
        }
        Self::redraw_address(hwnd, layout);
    }

    unsafe fn redraw_address(hwnd: HWND, layout: &ui::Layout) {
        // The new-tab search target shares FocusAddress but draws its own hover.
        if let Some((rect, _)) = layout.hits.iter().find(|(rect, action)| {
            *action == Action::FocusAddress && rect.bottom <= layout.content.top
        }) {
            InvalidateRect(hwnd, rect, 0);
        }
    }

    unsafe fn redraw_hover(&self, hwnd: HWND, layout: &ui::Layout, action: Action) {
        if action == Action::FocusAddress {
            Self::redraw_address(hwnd, layout);
        } else {
            redraw_action(hwnd, layout, action);
        }
    }

    unsafe fn schedule(&self, hwnd: HWND, layout: &ui::Layout) {
        let active = self.hover.get().iter().any(Option::is_some) || self.focus.get().is_some();
        if active && !self.running.get() {
            if SetTimer(hwnd, TIMER, 16, None) != 0 {
                self.running.set(true);
            } else {
                self.clear(hwnd, layout);
            }
        } else if !active && self.running.replace(false) {
            KillTimer(hwnd, TIMER);
        }
    }

    pub(super) unsafe fn tick(&self, hwnd: HWND, layout: &ui::Layout) {
        if !self.running.get() {
            return;
        }
        let now = Instant::now();
        let mut entries = self.hover.get();
        for entry in &mut entries {
            if let Some((action, fade)) = *entry {
                self.redraw_hover(hwnd, layout, action);
                if fade.finished(now) {
                    *entry = None;
                }
            }
        }
        self.hover.set(entries);
        if let Some(fade) = self.focus.get() {
            Self::redraw_address(hwnd, layout);
            if fade.finished(now) {
                self.focus.set(None);
            }
        }
        self.schedule(hwnd, layout);
    }

    pub(super) unsafe fn clear(&self, hwnd: HWND, layout: &ui::Layout) {
        for (action, _) in self.hover.take().into_iter().flatten() {
            self.redraw_hover(hwnd, layout, action);
        }
        if self.focus.take().is_some() {
            Self::redraw_address(hwnd, layout);
        }
        if self.running.replace(false) {
            KillTimer(hwnd, TIMER);
        }
    }
}
