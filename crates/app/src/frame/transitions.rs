#[cfg(test)]
use super::KillTimer;
use super::{
    motion, redraw_action, Action, Cell, InvalidateRect, Rc, RefCell, Snapshot, TabPosition, HWND,
    RECT,
};
use model::Tab;
use std::time::{Duration, Instant};

pub(super) const TIMER: usize = 0xA518;
const FULL_DURATION: Duration = Duration::from_millis(100);
const FULL_LEVEL: u32 = 100;
const TAB_DURATION: Duration = Duration::from_millis(170);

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

enum TabChange {
    Open(u64),
    Close(Rc<Tab>),
}

struct TabSlide {
    from: Rc<ui::Layout>,
    presented: Option<Rc<ui::Layout>>,
    change: TabChange,
    damage: RECT,
    started: Instant,
    finished: bool,
}

impl TabSlide {
    fn frame(&self, layout: &ui::Layout, now: Instant) -> Option<ui::Layout> {
        let elapsed = now.saturating_duration_since(self.started);
        if elapsed >= TAB_DURATION {
            return None;
        }
        let t = elapsed.as_secs_f32() / TAB_DURATION.as_secs_f32();
        let eased = t * t * (3. - 2. * t);
        match &self.change {
            TabChange::Open(id) => layout.tab_opening(&self.from, *id, eased),
            TabChange::Close(tab) => layout.tab_closing(&self.from, tab, eased),
        }
    }
}

fn inserted_tab(shorter: &[TabPosition], longer: &[TabPosition]) -> Option<u64> {
    if longer.len().checked_sub(shorter.len()) != Some(1) {
        return None;
    }
    let index = shorter
        .iter()
        .zip(longer)
        .position(|(a, b)| a != b)
        .unwrap_or(shorter.len());
    let inserted = &longer[index];
    (inserted.in_workspace && shorter[index..] == longer[index + 1..]).then_some(inserted.id)
}

fn tab_change(prev: &Snapshot, next: &Snapshot) -> Option<TabChange> {
    if let Some(id) = inserted_tab(&prev.tab_order, &next.tab_order) {
        return next.layout.has_strip_tab(id).then_some(TabChange::Open(id));
    }
    let id = inserted_tab(&next.tab_order, &prev.tab_order)?;
    if !prev.layout.has_strip_tab(id) {
        return None;
    }
    let tab = prev.window.tabs.iter().find(|tab| tab.id == id)?;
    // Keep a bounded record for the departing tab's chrome cues.
    let ghost = Tab {
        id,
        title: tab.title.chars().take(256).collect(),
        url: tab.url.chars().take(256).collect(),
        pinned: tab.pinned,
        muted: tab.muted || prev.site_muted_tabs.contains(&id),
        group: tab.group,
        loading: tab.loading,
        audio: tab.audio,
        sleeping: tab.sleeping,
        discarded: tab.discarded,
        failed: tab.failed,
        ..Tab::default()
    };
    Some(TabChange::Close(Rc::new(ghost)))
}

#[derive(Default)]
pub(super) struct Transitions {
    // Keep a small number of outgoing highlights when the pointer crosses
    // several controls before their fades complete.
    hover: Cell<[Option<(HoverTarget, Fade)>; 4]>,
    focus: Cell<Option<Fade>>,
    selected: Cell<Option<(u64, u64, Instant)>>,
    tabs: RefCell<Option<TabSlide>>,
    enabled: Cell<Option<bool>>,
    running: Cell<bool>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HoverTarget {
    Chrome(Action),
    Caption(u32),
}

impl HoverTarget {
    fn chrome(action: Action) -> Self {
        // Reload and Stop are two states of the same toolbar button.
        Self::Chrome(if action == Action::Stop {
            Action::Reload
        } else {
            action
        })
    }
}

fn level(on: bool) -> u32 {
    if on {
        FULL_LEVEL
    } else {
        0
    }
}

fn hover_slot(entries: &[Option<(HoverTarget, Fade)>], action: HoverTarget, now: Instant) -> usize {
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
    pub(super) fn enabled(&self) -> bool {
        self.enabled.get().unwrap_or_else(|| {
            let enabled = motion::animations_enabled();
            self.enabled.set(Some(enabled));
            enabled
        })
    }

    pub(super) fn time(&self) -> Option<Instant> {
        self.running.get().then(Instant::now)
    }

    pub(super) fn presented_tabs(&self) -> Option<Rc<ui::Layout>> {
        self.tabs.borrow().as_ref()?.presented.clone()
    }

    pub(super) fn tab_frame(
        &self,
        view: &Snapshot,
        now: Option<Instant>,
    ) -> Option<Rc<ui::Layout>> {
        let mut tabs = self.tabs.borrow_mut();
        let slide = tabs.as_mut()?;
        if slide.finished {
            tabs.take();
            return None;
        }
        let Some(frame) = slide.frame(&view.layout, now?) else {
            tabs.take();
            return None;
        };
        slide.presented = Some(Rc::new(frame));
        slide.presented.clone()
    }

    pub(super) unsafe fn tabs_changed(
        &self,
        hwnd: HWND,
        prev: &Snapshot,
        next: &Snapshot,
        allow: bool,
    ) {
        if !allow
            || next.geometry.3
            || prev.geometry != next.geometry
            || prev.window.workspace != next.window.workspace
            || !Rc::ptr_eq(&prev.settings, &next.settings)
            || prev.layout.content.left != next.layout.content.left
        {
            self.cancel_tabs(hwnd, &next.layout);
            return;
        }
        if Rc::ptr_eq(&prev.tab_order, &next.tab_order)
            && prev.window.groups == next.window.groups
            && prev.layout.same_strip_slots(&next.layout)
        {
            return;
        }
        let Some(change) = tab_change(prev, next).filter(|_| self.enabled()) else {
            self.cancel_tabs(hwnd, &next.layout);
            return;
        };
        let now = Instant::now();
        let from = self
            .tabs
            .take()
            .and_then(|prior| prior.presented)
            .map_or_else(
                || prev.layout.clone(),
                |mut layout| {
                    Rc::make_mut(&mut layout).forget_tab_lifecycle_paint();
                    layout
                },
            );
        let closing_selected =
            matches!(&change, TabChange::Close(tab) if tab.id == prev.window.active);
        let damage = next.layout.tab_strip_damage(next.geometry.2);
        let mut slide = TabSlide {
            from,
            presented: None,
            change,
            damage,
            started: now,
            finished: false,
        };
        // The first frame keeps visible controls at their previous positions
        // while immediately removing the departed tab from pointer input.
        slide.presented = slide.frame(&next.layout, now).map(Rc::new);
        self.tabs.replace(Some(slide));
        if closing_selected && !next.settings.vertical {
            self.switched(hwnd, &next.layout, prev.window.active, next.window.active);
        } else {
            self.schedule(hwnd, &next.layout);
        }
        InvalidateRect(hwnd, &damage, 0);
    }

    pub(super) unsafe fn cancel_tabs(&self, hwnd: HWND, layout: &ui::Layout) {
        if let Some(slide) = self.tabs.take() {
            InvalidateRect(hwnd, &slide.damage, 0);
            self.schedule(hwnd, layout);
        }
    }

    pub(super) fn hover_level(&self, action: Action, hot: bool, now: Option<Instant>) -> u32 {
        self.target_level(HoverTarget::chrome(action), hot, now)
    }

    pub(super) fn caption_level(&self, code: u32, hot: bool, now: Option<Instant>) -> u32 {
        self.target_level(HoverTarget::Caption(code), hot, now)
    }

    fn target_level(&self, action: HoverTarget, hot: bool, now: Option<Instant>) -> u32 {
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
        self.target_changed(
            hwnd,
            layout,
            old.map(HoverTarget::chrome),
            next.map(HoverTarget::chrome),
        );
    }

    pub(super) unsafe fn caption_changed(
        &self,
        hwnd: HWND,
        layout: &ui::Layout,
        old: u32,
        next: u32,
    ) {
        let button = |code| (code != 0).then_some(HoverTarget::Caption(code));
        self.target_changed(hwnd, layout, button(old), button(next));
    }

    pub(super) unsafe fn clear_caption_hover(&self, hwnd: HWND, layout: &ui::Layout) {
        let mut entries = self.hover.get();
        for entry in &mut entries {
            if let Some((target @ HoverTarget::Caption(_), _)) = *entry {
                self.redraw_hover(hwnd, layout, target);
                *entry = None;
            }
        }
        self.hover.set(entries);
        self.schedule(hwnd, layout);
    }

    unsafe fn target_changed(
        &self,
        hwnd: HWND,
        layout: &ui::Layout,
        old: Option<HoverTarget>,
        next: Option<HoverTarget>,
    ) {
        if !self.enabled() {
            self.clear(hwnd, layout);
            return;
        }
        if old == next {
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

    unsafe fn redraw_hover(&self, hwnd: HWND, layout: &ui::Layout, action: HoverTarget) {
        match action {
            HoverTarget::Chrome(action) => redraw_action(hwnd, layout, action),
            HoverTarget::Caption(code) => {
                if let Some((bounds, _)) = layout.controls.iter().find(|(_, hit)| *hit == code) {
                    InvalidateRect(hwnd, bounds, 0);
                }
            }
        }
    }

    unsafe fn schedule(&self, hwnd: HWND, layout: &ui::Layout) {
        let active = self.selected.get().is_some()
            || self.hover.get().iter().any(Option::is_some)
            || self.focus.get().is_some()
            || self
                .tabs
                .borrow()
                .as_ref()
                .is_some_and(|slide| !slide.finished);
        if active && !self.running.get() {
            if super::start_animation(hwnd, TIMER) {
                self.running.set(true);
            } else {
                self.clear(hwnd, layout);
            }
        } else if !active && self.running.replace(false) {
            super::stop_animation(hwnd, TIMER);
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
        let tab_damage = self.tabs.borrow_mut().as_mut().and_then(|slide| {
            if slide.finished {
                return None;
            }
            // Keep the last painted geometry available until the final paint.
            slide.finished = now.saturating_duration_since(slide.started) >= TAB_DURATION;
            Some(slide.damage)
        });
        if let Some(damage) = tab_damage {
            InvalidateRect(hwnd, &damage, 0);
        }
        self.schedule(hwnd, layout);
    }

    pub(super) unsafe fn clear(&self, hwnd: HWND, layout: &ui::Layout) {
        if let Some(slide) = self.tabs.take() {
            InvalidateRect(hwnd, &slide.damage, 0);
        }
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
            super::stop_animation(hwnd, TIMER);
        }
    }

    pub(super) unsafe fn invalidate_preferences(&self, hwnd: HWND, layout: &ui::Layout) {
        self.enabled.set(None);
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
                HoverTarget::chrome(action),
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

        let back = HoverTarget::chrome(Action::Back);
        let downloads = HoverTarget::chrome(Action::Downloads);
        assert_eq!(hover_slot(&entries, back, now), 0);
        assert_eq!(hover_slot(&entries, downloads, now), 3);

        // A newer, already invisible highlight is safe to replace even
        // before WM_TIMER gets a chance to remove it.
        entries[2] = leaving(Action::Home, 25, 9);
        assert_eq!(hover_slot(&entries, downloads, now), 2);
        entries[1] = None;
        assert_eq!(hover_slot(&entries, downloads, now), 1);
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
        use windows_sys::Win32::UI::WindowsAndMessaging::HTMAXBUTTON;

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
            transitions.hover_changed(window.0, &layout, None, Some(Action::Reload));
            transitions.caption_changed(window.0, &layout, 0, HTMAXBUTTON);
            transitions.focus_changed(window.0, &layout, true);
        }
        assert!(transitions.time().is_some());

        let fade = |target| {
            transitions
                .hover
                .get()
                .into_iter()
                .flatten()
                .find_map(|(action, fade)| (action == target).then_some(fade))
                .unwrap()
        };
        let reload = fade(HoverTarget::chrome(Action::Reload));
        let caption = fade(HoverTarget::Caption(HTMAXBUTTON));
        let focus = transitions.focus.get().unwrap();
        let intermediate = Duration::from_millis(40);
        unsafe {
            transitions.hover_changed(window.0, &layout, Some(Action::Reload), Some(Action::Stop));
        }
        assert_eq!(
            fade(HoverTarget::chrome(Action::Stop)).started,
            reload.started
        );
        assert_eq!(
            transitions.hover_level(Action::Stop, true, Some(reload.started + intermediate)),
            40
        );
        assert_eq!(
            transitions.caption_level(HTMAXBUTTON, true, Some(caption.started + intermediate)),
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
            transitions.hover_level(Action::Stop, true, transitions.time()),
            FULL_LEVEL
        );
        assert_eq!(
            transitions.caption_level(HTMAXBUTTON, true, transitions.time()),
            FULL_LEVEL
        );
        assert_eq!(
            transitions.focus_level(true, transitions.time()),
            FULL_LEVEL
        );
        assert_eq!(unsafe { KillTimer(window.0, TIMER) }, 0);

        unsafe {
            transitions.hover_changed(window.0, &layout, Some(Action::Stop), None);
            transitions.caption_changed(window.0, &layout, HTMAXBUTTON, 0);
            transitions.focus_changed(window.0, &layout, false);
        }
        assert!(transitions.time().is_some());
        unsafe { transitions.clear(window.0, &layout) };
        assert!(transitions.time().is_none());
        assert_eq!(
            transitions.hover_level(Action::Stop, false, transitions.time()),
            0
        );
        assert_eq!(
            transitions.caption_level(HTMAXBUTTON, false, transitions.time()),
            0
        );
        assert_eq!(transitions.focus_level(false, transitions.time()), 0);
        assert_eq!(unsafe { KillTimer(window.0, TIMER) }, 0);
    }
}
