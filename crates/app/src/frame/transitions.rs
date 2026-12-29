use super::{motion, redraw_action, Action, Cell, InvalidateRect, KillTimer, SetTimer, HWND};
use std::time::{Duration, Instant};
use windows_sys::Win32::{
    Graphics::Gdi::{MonitorFromWindow, HMONITOR, MONITOR_DEFAULTTONEAREST},
    UI::WindowsAndMessaging::USER_TIMER_MINIMUM,
};

pub(super) const TIMER: usize = 0xA518;
const FULL_DURATION: Duration = Duration::from_millis(100);
const FULL_LEVEL: u32 = 100;
const DEFAULT_INTERVAL_MS: u32 = 17;

#[derive(Clone, Copy)]
struct Fade {
    started: Instant,
    from: u32,
    to: u32,
}

impl Fade {
    fn level(self, now: Instant) -> u32 {
        let elapsed = now
            .saturating_duration_since(self.started)
            .min(FULL_DURATION);
        // A reversal covers only the remaining distance at the full fade's rate.
        let steps =
            (elapsed.as_micros() * u128::from(FULL_LEVEL) / FULL_DURATION.as_micros()) as u32;
        if self.from < self.to {
            (self.from + steps).min(self.to)
        } else {
            self.from.saturating_sub(steps).max(self.to)
        }
    }

    fn finished(self, now: Instant) -> bool {
        self.level(now) == self.to
    }
}

#[derive(Default)]
pub(super) struct Transitions {
    // Keep a small number of outgoing highlights when the pointer crosses
    // several controls before their fades complete.
    hover: Cell<[Option<(Action, Fade)>; 4]>,
    focus: Cell<Option<Fade>>,
    selected: Cell<Option<(u64, u64, Instant)>>,
    enabled: Cell<Option<bool>>,
    cadence: Cell<Option<(HMONITOR, u32)>>,
    running: Cell<bool>,
}

fn level(on: bool) -> u32 {
    if on {
        FULL_LEVEL
    } else {
        0
    }
}

fn hover_slot(entries: &[Option<(Action, Fade)>], action: Action, now: Instant) -> usize {
    entries
        .iter()
        .position(|entry| entry.is_some_and(|(target, _)| target == action))
        .or_else(|| entries.iter().position(Option::is_none))
        .unwrap_or_else(|| {
            // Eviction snaps a highlight to its endpoint. Keep the fades
            // with the largest visible change left when the pointer moves fast.
            entries
                .iter()
                .enumerate()
                .min_by_key(|(_, entry)| {
                    entry.map(|(_, fade)| (fade.level(now).abs_diff(fade.to), fade.started))
                })
                .map_or(0, |(slot, _)| slot)
        })
}

impl Transitions {
    fn enabled(&self) -> bool {
        self.enabled.get().unwrap_or_else(|| {
            let enabled = motion::animations_enabled();
            self.enabled.set(Some(enabled));
            enabled
        })
    }

    unsafe fn interval_ms(&self, hwnd: HWND) -> u32 {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if let Some((_, interval)) = self.cadence.get().filter(|(cached, _)| *cached == monitor) {
            return interval;
        }
        let interval = if let Some(hz) = motion::display_frequency(monitor) {
            // WM_TIMER provides a pacing hint. Its 10 ms floor still permits
            // more animation updates on fast displays without a global timer change.
            ((1_000 + hz / 2) / hz).clamp(USER_TIMER_MINIMUM, DEFAULT_INTERVAL_MS)
        } else {
            DEFAULT_INTERVAL_MS
        };
        self.cadence.set(Some((monitor, interval)));
        interval
    }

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

    pub(super) unsafe fn switched(&self, hwnd: HWND, layout: &ui::Layout, old: u64, new: u64) {
        if old == new || !self.enabled() {
            return;
        }
        self.selected.set(Some((old, new, Instant::now())));
        self.schedule(hwnd, layout);
    }

    pub(super) fn selection(&self, now: Option<Instant>) -> Option<(u64, u32)> {
        let (old, _, start) = self.selected.get()?;
        let t = (now?.saturating_duration_since(start).as_secs_f64() / 0.155).min(1.);
        Some((old, (100. * t * t * (3. - 2. * t)).round() as u32))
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
        if !self.enabled() {
            self.clear(hwnd, layout);
            return;
        }
        let now = Instant::now();
        let mut entries = self.hover.get();
        for (action, on) in [(old, false), (next, true)] {
            let Some(action) = action else {
                continue;
            };
            let slot = hover_slot(&entries, action, now);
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
        if self.enabled() {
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
        redraw_action(hwnd, layout, action);
    }

    unsafe fn schedule(&self, hwnd: HWND, layout: &ui::Layout) {
        let active = self.selected.get().is_some()
            || self.hover.get().iter().any(Option::is_some)
            || self.focus.get().is_some();
        if active && !self.running.get() {
            if SetTimer(hwnd, TIMER, self.interval_ms(hwnd), None) != 0 {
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
        if let Some((old, new, _)) = self.selected.get() {
            for id in [old, new] {
                redraw_action(hwnd, layout, Action::Select(id));
            }
            if self
                .selection(Some(now))
                .is_some_and(|(_, percent)| percent >= 100)
            {
                self.selected.set(None);
            }
        }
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
        if let Some((old, new, _)) = self.selected.take() {
            for id in [old, new] {
                redraw_action(hwnd, layout, Action::Select(id));
            }
        }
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

    pub(super) unsafe fn invalidate_preferences(&self, hwnd: HWND, layout: &ui::Layout) {
        self.enabled.set(None);
        self.cadence.set(None);
        self.clear(hwnd, layout);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{ptr::null_mut, thread};
    use windows_sys::{
        core::w,
        Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, PeekMessageW, HWND_MESSAGE, MSG, PM_REMOVE, WM_TIMER,
        },
    };

    #[test]
    fn rapid_hover_preserves_the_most_visible_outgoing_highlights() {
        let start = Instant::now();
        let after = Duration::from_millis;
        let leaving = |action, offset, from| {
            Some((
                action,
                Fade {
                    started: start + after(offset),
                    from,
                    to: 0,
                },
            ))
        };
        let mut entries = [
            leaving(Action::Back, 0, FULL_LEVEL),
            leaving(Action::Forward, 15, 30),
            leaving(Action::Home, 25, 25),
            leaving(Action::Reload, 28, 9),
        ];
        let now = start + after(35);

        assert_eq!(hover_slot(&entries, Action::Back, now), 0);
        assert_eq!(hover_slot(&entries, Action::Downloads, now), 3);

        // A newer, already invisible highlight is safe to replace even
        // before WM_TIMER gets a chance to remove it.
        entries[2] = leaving(Action::Home, 25, 9);
        assert_eq!(hover_slot(&entries, Action::Downloads, now), 2);
        entries[1] = None;
        assert_eq!(hover_slot(&entries, Action::Downloads, now), 1);
    }

    #[test]
    fn preference_refresh_cancels_the_native_fade_timer() {
        struct MessageWindow(HWND);
        impl Drop for MessageWindow {
            fn drop(&mut self) {
                unsafe { DestroyWindow(self.0) };
            }
        }

        let window = MessageWindow(unsafe {
            CreateWindowExW(
                0,
                w!("STATIC"),
                w!(""),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                null_mut(),
                null_mut(),
            )
        });
        let hwnd = window.0;
        assert!(!hwnd.is_null(), "failed to create a message-only HWND");

        let transitions = Transitions::default();
        let layout = ui::Layout::default();
        let next_timer = |timeout: Duration| {
            let deadline = Instant::now() + timeout;
            let mut message = MSG::default();
            loop {
                if unsafe { PeekMessageW(&mut message, hwnd, WM_TIMER, WM_TIMER, PM_REMOVE) } != 0 {
                    return Some(message.wParam);
                }
                if Instant::now() >= deadline {
                    return None;
                }
                thread::sleep(Duration::from_millis(2));
            }
        };

        // Supply both cached preferences locally while using a real Win32 timer.
        transitions.enabled.set(Some(true));
        unsafe { transitions.focus_changed(hwnd, &layout, true) };
        assert_eq!(next_timer(Duration::from_millis(250)), Some(TIMER));

        unsafe { transitions.invalidate_preferences(hwnd, &layout) };
        assert!(transitions.enabled.get().is_none());
        assert!(transitions.time().is_none());
        assert_eq!(next_timer(Duration::from_millis(50)), None);

        transitions.enabled.set(Some(false));
        unsafe {
            transitions.focus_changed(hwnd, &layout, true);
            transitions.hover_changed(hwnd, &layout, None, Some(Action::Back));
        }
        assert_eq!(
            transitions.focus_level(true, transitions.time()),
            FULL_LEVEL
        );
        assert_eq!(
            transitions.hover_level(Action::Back, true, transitions.time()),
            FULL_LEVEL
        );
        assert_eq!(next_timer(Duration::from_millis(50)), None);
    }

    #[test]
    fn reversing_a_partial_fade_keeps_the_same_rate() {
        let started = Instant::now();
        let entering = Fade {
            started,
            from: 0,
            to: FULL_LEVEL,
        };
        assert!(!entering.finished(started + FULL_DURATION - Duration::from_millis(1)));
        assert!(entering.finished(started + FULL_DURATION));

        let reversed = started + Duration::from_millis(23);
        let leaving = Fade {
            started: reversed,
            from: entering.level(reversed),
            to: 0,
        };
        assert_eq!(leaving.level(reversed), 23);
        assert_eq!(leaving.level(reversed + Duration::from_millis(7)), 16);
        assert!(!leaving.finished(reversed + Duration::from_millis(22)));
        assert!(leaving.finished(reversed + Duration::from_millis(23)));

        let returning = reversed + Duration::from_millis(7);
        let reentering = Fade {
            started: returning,
            from: leaving.level(returning),
            to: FULL_LEVEL,
        };
        assert_eq!(reentering.level(returning), 16);
        assert_eq!(reentering.level(returning + Duration::from_millis(7)), 23);
        assert!(!reentering.finished(returning + Duration::from_millis(83)));
        assert!(reentering.finished(returning + Duration::from_millis(84)));
    }

    #[test]
    fn hover_and_focus_disarm_the_native_timer_after_settling_or_clearing() {
        struct TimerWindow(HWND);

        impl Drop for TimerWindow {
            fn drop(&mut self) {
                unsafe { DestroyWindow(self.0) };
            }
        }

        // A message-only window exercises SetTimer/KillTimer without moving the pointer,
        // activating a window, or changing Windows animation preferences.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                windows_sys::w!("STATIC"),
                windows_sys::w!("Astra transition timer test"),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                null_mut(),
                null_mut(),
            )
        };
        assert!(
            !hwnd.is_null(),
            "could not create timer window: {}",
            std::io::Error::last_os_error()
        );
        let window = TimerWindow(hwnd);
        let transitions = Transitions::default();
        let layout = ui::Layout::default();
        transitions.enabled.set(Some(true));
        unsafe {
            transitions.hover_changed(window.0, &layout, None, Some(Action::Back));
            transitions.focus_changed(window.0, &layout, true);
        }
        assert!(transitions.time().is_some());

        let (_, hover) = transitions
            .hover
            .get()
            .into_iter()
            .flatten()
            .next()
            .unwrap();
        let focus = transitions.focus.get().unwrap();
        let intermediate = Duration::from_millis(40);
        assert_eq!(
            transitions.hover_level(Action::Back, true, Some(hover.started + intermediate)),
            40
        );
        assert_eq!(
            transitions.focus_level(true, Some(focus.started + intermediate)),
            40
        );

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut message = MSG::default();
        while transitions.running.get() {
            assert!(Instant::now() < deadline, "transition timer stayed armed");
            if unsafe { PeekMessageW(&mut message, window.0, WM_TIMER, WM_TIMER, PM_REMOVE) } != 0 {
                assert_eq!(message.wParam, TIMER);
                unsafe { transitions.tick(window.0, &layout) };
            } else {
                thread::sleep(Duration::from_millis(5));
            }
        }
        assert_eq!(
            transitions.hover_level(Action::Back, true, transitions.time()),
            FULL_LEVEL
        );
        assert_eq!(
            transitions.focus_level(true, transitions.time()),
            FULL_LEVEL
        );
        assert_eq!(unsafe { KillTimer(window.0, TIMER) }, 0);

        unsafe {
            transitions.hover_changed(window.0, &layout, Some(Action::Back), None);
            transitions.focus_changed(window.0, &layout, false);
        }
        assert!(transitions.time().is_some());
        unsafe { transitions.clear(window.0, &layout) };
        assert!(transitions.time().is_none());
        assert_eq!(
            transitions.hover_level(Action::Back, false, transitions.time()),
            0
        );
        assert_eq!(transitions.focus_level(false, transitions.time()), 0);
        assert_eq!(unsafe { KillTimer(window.0, TIMER) }, 0);
    }
}
