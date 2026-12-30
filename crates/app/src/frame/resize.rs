//! Windows owns the message pump during a sizing drag. Keep a small, transient
//! layout for that loop and let the normal app sync reconcile the full tab list.
mod compositor;

use super::*;
use std::time::{Duration, Instant};
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller;

pub(super) const TIMER: usize = 0xA53B;
const DEFAULT_INTERVAL: Duration = Duration::from_nanos(16_666_667);
const SLOWEST: Duration = Duration::from_nanos(33_333_333);

// A small edge movement can require a whole new WebView surface. Pace
// intermediate size changes against the area of a 1080p pane at 60 Hz,
// allowing at least 30 previews per second on larger displays. This is a
// scheduling hint, not a measure of resident memory or a video frame cap.
fn surface_interval(pixels: u64) -> Duration {
    const PIXELS_PER_SECOND: u64 = 1920 * 1080 * 60;
    Duration::from_nanos(
        pixels
            .saturating_mul(1_000_000_000)
            .div_ceil(PIXELS_PER_SECOND),
    )
    .min(SLOWEST)
}

fn refresh_interval(n: u32, d: u32) -> Option<Duration> {
    if n == 0 || d == 0 {
        return None;
    }
    Some(Duration::from_nanos((u64::from(d) * 1_000_000_000).div_ceil(u64::from(n))).min(SLOWEST))
}

fn next_preview(started: Instant, finished: Instant, cadence: Duration, pixels: u64) -> Instant {
    let surface = surface_interval(pixels);
    // Large surface updates retain a rest period of at least half the
    // default interval, including on a fast monitor.
    let rest = cadence.max(surface.min(DEFAULT_INTERVAL)) / 2;
    (started + cadence.max(surface)).max(finished + rest)
}

// Desktop timing is a fallback when the window's monitor mode is unavailable.
fn desktop_interval() -> Duration {
    let mut timing = DWM_TIMING_INFO {
        cbSize: size_of::<DWM_TIMING_INFO>() as u32,
        ..Default::default()
    };
    if unsafe { DwmGetCompositionTimingInfo(null_mut(), &mut timing) } != 0 {
        return DEFAULT_INTERVAL;
    }
    let rate = timing.rateCompose;
    refresh_interval(rate.uiNumerator, rate.uiDenominator).unwrap_or(DEFAULT_INTERVAL)
}

struct Pane {
    id: u64,
    controller: ICoreWebView2Controller,
    bounds: [i32; 4],
    resized: bool,
}

// Only submit a positive, changed rectangle for the controller currently
// published in this slot. Moving a split pane need not resize its surface.
fn pane_change(
    tracked: u64,
    visible: Option<u64>,
    rect: Option<RECT>,
    previous: [i32; 4],
) -> Option<([i32; 4], u64)> {
    let r = rect?;
    let bounds = [r.left, r.top, r.right, r.bottom];
    if visible != Some(tracked) || r.left >= r.right || r.top >= r.bottom || bounds == previous {
        return None;
    }
    let [left, top, right, bottom] = previous;
    let old_width = right.abs_diff(left);
    let old_height = bottom.abs_diff(top);
    let width = r.right.abs_diff(r.left);
    let height = r.bottom.abs_diff(r.top);
    let pixels = if (width, height) == (old_width, old_height) {
        0
    } else {
        // The outgoing surface can still be in flight when a pane shrinks.
        let previous_area = u64::from(old_width) * u64::from(old_height);
        let next_area = u64::from(width) * u64::from(height);
        previous_area.max(next_area)
    };
    Some((bounds, pixels))
}

#[derive(Default)]
pub(super) struct Resize {
    moved: Cell<bool>,
    relayout: Cell<bool>,
    active: Cell<bool>,
    size_changed: Cell<bool>,
    busy: Cell<bool>,
    pending: Cell<bool>,
    armed: Cell<bool>,
    next: Cell<Option<Instant>>,
    compositor_deadline: Cell<Option<Instant>>,
    cadence: Cell<Option<(HMONITOR, Duration)>>,
    clock: Cell<Option<compositor::Clock>>,
    clock_attempted: Cell<bool>,
    submitted: Cell<Option<(u64, Instant)>>,
    geometry: Cell<Option<(i32, i32, u32)>>,
    pub(super) layout: RefCell<Option<(Rc<ui::Layout>, u32)>>,
    panes: [Cell<Option<Pane>>; 2],
}

impl Frame {
    pub(crate) fn take_resize(&self) -> (bool, bool) {
        (
            self.host.resize.moved.take(),
            self.host.resize.relayout.take(),
        )
    }

    pub(crate) fn track_pane(
        &self,
        second: bool,
        id: u64,
        controller: &ICoreWebView2Controller,
        bounds: [i32; 4],
    ) {
        self.host.resize.panes[usize::from(second)].set(Some(Pane {
            id,
            controller: controller.clone(),
            bounds,
            resized: false,
        }));
    }

    pub(crate) fn collect_panes(
        &self,
        mut update: impl FnMut(u64, &ICoreWebView2Controller, [i32; 4]),
    ) {
        for slot in &self.host.resize.panes {
            if let Some(pane) = slot.take().filter(|p| p.resized) {
                update(pane.id, &pane.controller, pane.bounds);
            }
        }
    }
}

pub(super) unsafe fn place_edit(edit: HWND, r: RECT, fullscreen: bool) {
    if fullscreen || r.right <= r.left {
        ShowWindow(edit, SW_HIDE);
    } else {
        SetWindowPos(
            edit,
            null_mut(),
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            NO_REORDER | SWP_SHOWWINDOW,
        );
    }
}

impl Resize {
    pub(super) fn clear_preview(&self) -> bool {
        // Full sync replaces the preview with its own measured client size.
        // The next preview must compare against that published snapshot.
        self.geometry.set(None);
        self.submitted.set(None);
        self.layout.take().is_some()
    }

    pub(super) fn request(&self, wid: u64, moved: bool) {
        let pending = self.moved.get() || self.relayout.get();
        if moved {
            self.moved.set(true);
        } else {
            self.relayout.set(true);
        }
        if !pending {
            queue(Msg::Resize(wid));
        }
    }

    fn reset_pacing(&self) {
        self.size_changed.set(false);
        self.pending.set(false);
        self.next.set(None);
        self.geometry.set(None);
        self.display_changed();
    }

    pub(super) fn begin(&self) {
        self.reset_pacing();
        self.active.set(true);
    }

    pub(super) fn display_changed(&self) {
        self.cadence.set(None);
        self.submitted.set(None);
        self.compositor_deadline.set(None);
        self.clock.set(None);
        self.clock_attempted.set(false);
    }

    fn preview_interval(
        &self,
        monitor: HMONITOR,
        measure: impl FnOnce() -> Duration,
    ) -> (Duration, bool) {
        if let Some((_, interval)) = self.cadence.get().filter(|&(cached, _)| cached == monitor) {
            return (interval, false);
        }
        // A submission on the old output must not defer the new output.
        // Keep the surface pacing deadline from the last bounds update.
        self.submitted.set(None);
        self.compositor_deadline.set(None);
        let interval = measure();
        self.cadence.set(Some((monitor, interval)));
        (interval, true)
    }

    // A missing export or failed query disables the counter for this drag.
    fn completed_frame(&self) -> Option<u64> {
        let clock = if self.clock_attempted.replace(true) {
            self.clock.take()?
        } else {
            compositor::Clock::open()?
        };
        let frame = clock.completed()?;
        self.clock.set(Some(clock));
        Some(frame)
    }

    unsafe fn disarm(&self, hwnd: HWND) {
        if self.armed.take() {
            KillTimer(hwnd, TIMER);
        }
    }

    unsafe fn stop(&self, hwnd: HWND) {
        self.active.set(false);
        self.disarm(hwnd);
        self.reset_pacing();
    }

    pub(super) unsafe fn shutdown(&self, hwnd: HWND) {
        self.stop(hwnd);
        self.layout.take();
        for pane in &self.panes {
            pane.set(None);
        }
    }

    pub(super) unsafe fn end(&self, hwnd: HWND, wid: u64) {
        let size_changed = self.size_changed.get();
        self.stop(hwnd);
        // Reconcile even if the last client size was still waiting for its
        // preview timer or the final size equals the pre-drag size.
        if size_changed {
            self.request(wid, false);
        }
    }

    pub(super) unsafe fn size(&self, hwnd: HWND, edit: HWND, view: &Snapshot) {
        if self.active.get() {
            // A full sync could submit bounds around the compositor timer
            // if the app queue is serviced during sizing.
            self.size_changed.set(true);
            self.update(hwnd, edit, view);
        } else {
            self.request(view.window.id, false);
        }
    }

    pub(super) unsafe fn tick(&self, hwnd: HWND, edit: HWND, view: &Snapshot) {
        if self.armed.get() {
            self.disarm(hwnd);
            self.update(hwnd, edit, view);
        }
    }

    // Horizontal tabs and split headers do not depend on the client height.
    // Native new-tab pages do, as do the hit targets in a vertical tab strip.
    // Only mutate an unshared preview, never the published frame snapshot.
    fn stretch_web_panes(&self, view: &Snapshot, height: i32) -> Option<Rc<ui::Layout>> {
        if view.side_panel
            || view.settings.vertical
            || view.window.active_tab().is_none_or(|t| t.url.is_empty())
        {
            return None;
        }
        let mut preview = self.layout.borrow_mut();
        let (layout, _) = preview.as_mut()?;
        let panes = Rc::get_mut(layout)?;
        if panes.content.top >= height || panes.content.top >= panes.content.bottom {
            return None;
        }
        if let Some(second) = &mut panes.second {
            let id = view.window.split?;
            if !view
                .window
                .tabs
                .iter()
                .any(|t| t.id == id && !t.url.is_empty())
            {
                return None;
            }
            second.bottom = height;
        }
        panes.content.bottom = height;
        Some(layout.clone())
    }

    unsafe fn schedule(&self, hwnd: HWND, delay: Duration) -> bool {
        let ms = delay.as_nanos().div_ceil(1_000_000) as u32;
        if !self.armed.get() && SetTimer(hwnd, TIMER, ms.max(1), None) != 0 {
            self.armed.set(true);
        }
        self.armed.get()
    }

    unsafe fn update(&self, hwnd: HWND, edit: HWND, view: &Snapshot) {
        if !self.active.get() {
            return;
        }
        if self.busy.get() {
            // SetBounds can dispatch a newer WM_SIZE before returning.
            self.pending.set(true);
            return;
        }
        let mut client = RECT::default();
        if GetClientRect(hwnd, &mut client) == 0
            || client.right <= 0
            || client.bottom <= 0
            || IsIconic(hwnd) != 0
        {
            self.disarm(hwnd);
            return;
        }
        let dpi = GetDpiForWindow(hwnd);
        let geometry = (client.right, client.bottom, dpi);
        let original = (view.geometry.0, view.geometry.1, view.geometry.2);
        let previous_geometry = self.geometry.get().unwrap_or(original);
        if previous_geometry == geometry {
            self.disarm(hwnd);
            return;
        }
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let (cadence, changed_monitor) = self.preview_interval(monitor, || {
            motion::display_frequency(monitor)
                .and_then(|hz| refresh_interval(hz, 1))
                .unwrap_or_else(desktop_interval)
        });
        if changed_monitor {
            self.disarm(hwnd);
        }
        // Keep exactly one trailing wakeup for the latest client rectangle.
        // A fixed short timer can fire twice before a slow desktop refresh.
        let now = Instant::now();
        if self
            .next
            .get()
            .max(self.compositor_deadline.get())
            .filter(|&next| now < next)
            .is_some_and(|next| self.schedule(hwnd, next - now))
        {
            return;
        }
        // Once the deadline passes, no counter value can defer this update.
        let previous = self.submitted.get();
        let completed = previous
            .filter(|&(_, submitted)| now < submitted + SLOWEST)
            .and_then(|_| self.completed_frame());
        if let Some(deadline) = compositor::defer_until(previous, completed, now) {
            if self.schedule(hwnd, deadline - now) {
                self.compositor_deadline.set(Some(deadline));
                return;
            }
        }
        self.disarm(hwnd);
        self.busy.set(true);
        self.compositor_deadline.set(None);
        let stretched = self
            .geometry
            .replace(Some(geometry))
            .filter(|&(width, _, scale)| width == client.right && scale == dpi)
            .and_then(|_| self.stretch_web_panes(view, client.bottom));
        let layout = if let Some(layout) = stretched {
            // Only a newly exposed bottom strip needs native background paint.
            client.top = previous_geometry.1;
            layout
        } else {
            let layout = Rc::new(ui::layout_with_tools(
                client.right,
                client.bottom,
                dpi,
                &view.window,
                &view.settings,
                view.geometry.3,
                ui::LayoutTools {
                    private: view.private,
                    bookmarks: Rc::clone(&view.bookmarks.buttons),
                    side_panel: view.side_panel,
                },
            ));
            let previous = self.layout.replace(Some((layout.clone(), dpi)));
            let old = previous.as_ref().map_or(&view.layout, |(layout, _)| layout);
            if !same_rect(old.address, layout.address) {
                place_edit(edit, layout.address, view.geometry.3);
            }
            // Shrinking a single web pane preserves its uniform background.
            if !view.geometry.3
                && !view.settings.vertical
                && dpi == previous_geometry.2
                && client.right <= previous_geometry.0
                && client.bottom <= previous_geometry.1
                && old.content.top == layout.content.top
                && old.second.is_none()
                && layout.second.is_none()
                && view.window.active_tab().is_some_and(|t| !t.url.is_empty())
            {
                client.bottom = layout.content.top;
            }
            layout
        };
        // Take each handle out of its slot before calling COM. No application
        // borrow or RefCell guard may cross a reentrant window callback.
        let mut resized_pixels = 0_u64;
        let (first, second) = child_bounds(hwnd, &layout, dpi, view.geometry.3);
        if let Some(state) = host(hwnd) {
            state.side_panel.place(hwnd, layout.side_panel, dpi);
        }
        if let Some(child) = host(hwnd)
            .map(|state| state.content_panel.get())
            .filter(|child| !child.is_null() && GetParent(*child) == hwnd)
        {
            SetWindowPos(
                child,
                null_mut(),
                first.left,
                first.top,
                (first.right - first.left).max(1),
                (first.bottom - first.top).max(1),
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
        }
        for (slot, (id, rect)) in self.panes.iter().zip([
            (Some(view.window.active), Some(first)),
            (view.window.split, second),
        ]) {
            if !self.active.get() {
                break;
            }
            let Some(mut pane) = slot.take() else {
                continue;
            };
            if let Some((bounds, pixels)) = pane_change(pane.id, id, rect, pane.bounds) {
                if crate::browser::set_bounds(&pane.controller, bounds) {
                    resized_pixels = resized_pixels.saturating_add(pixels);
                    pane.bounds = bounds;
                    pane.resized = true;
                }
            }
            // A nested shutdown or sync took the preview. Do not republish
            // its controller into the next layout or resize another pane.
            if self
                .layout
                .borrow()
                .as_ref()
                .is_none_or(|(current, _)| !Rc::ptr_eq(current, &layout))
            {
                self.busy.set(false);
                return;
            }
            slot.set(Some(pane));
        }
        if !self.active.get() {
            self.busy.set(false);
            return;
        }
        if client.top < client.bottom {
            InvalidateRect(hwnd, &client, 0);
        }
        self.busy.set(false);
        // Leave input and paint room when a slow bounds call consumes the
        // entire composition interval. Never run a burst of overdue previews.
        let finished = Instant::now();
        let next = next_preview(now, finished, cadence, resized_pixels);
        // Sample after both bounds calls. A frame that completed while COM
        // was updating a pane may predate its submitted surface change.
        let baseline = compositor::observe_submission(
            self.active.get() && resized_pixels != 0,
            now,
            next,
            || self.completed_frame(),
        );
        self.submitted.set(baseline);
        self.next.set(Some(next));
        if self.pending.take() && self.active.get() {
            self.schedule(hwnd, next - finished);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_interval_uses_high_and_fractional_refresh_rates() {
        assert_eq!(refresh_interval(0, 1), None);
        assert_eq!(refresh_interval(60, 0), None);
        for (hz, ns) in [
            (60, 16_666_667),
            (120, 8_333_334),
            (144, 6_944_445),
            (165, 6_060_607),
            (240, 4_166_667),
            (360, 2_777_778),
        ] {
            assert_eq!(refresh_interval(hz, 1), Some(Duration::from_nanos(ns)));
        }
        assert_eq!(
            refresh_interval(60_000, 1_001),
            Some(Duration::from_nanos(16_683_334))
        );
        assert_eq!(refresh_interval(50, 1), Some(Duration::from_millis(20)));
        assert_eq!(refresh_interval(24, 1), Some(SLOWEST));
    }

    #[test]
    fn fast_monitor_advances_small_previews_within_the_surface_budget() {
        let started = Instant::now();
        let cadence = refresh_interval(240, 1).unwrap();
        for pixels in [0, 640 * 360] {
            assert_eq!(
                next_preview(started, started, cadence, pixels),
                started + cadence
            );
        }
        assert_eq!(
            next_preview(started, started, cadence, 1920 * 1080),
            started + DEFAULT_INTERVAL
        );
        assert_eq!(
            next_preview(started, started, cadence, 3840 * 2160),
            started + SLOWEST
        );
        let finished = started + Duration::from_millis(20);
        assert_eq!(
            next_preview(started, finished, cadence, 1920 * 1080),
            finished + DEFAULT_INTERVAL / 2
        );
    }

    #[test]
    fn crossing_monitors_switches_refresh_without_inheriting_compositor_deferral() {
        let resize = Resize::default();
        resize.begin();
        let fast = std::ptr::without_provenance_mut(1);
        let slow = std::ptr::without_provenance_mut(2);
        let slow_interval = refresh_interval(60, 1).unwrap();
        let fast_interval = refresh_interval(144, 1).unwrap();
        let now = Instant::now();
        let next = now + slow_interval;
        let compositor_deadline = now + SLOWEST;

        assert_eq!(
            resize.preview_interval(slow, || slow_interval),
            (slow_interval, true)
        );
        resize.next.set(Some(next));
        resize.submitted.set(Some((1, now)));
        resize.compositor_deadline.set(Some(compositor_deadline));

        assert_eq!(
            resize.preview_interval(slow, || panic!("cached monitor")),
            (slow_interval, false)
        );
        assert_eq!(resize.compositor_deadline.get(), Some(compositor_deadline));
        assert_eq!(
            resize.preview_interval(fast, || fast_interval),
            (fast_interval, true)
        );
        assert!(resize.submitted.get().is_none());
        assert!(resize.compositor_deadline.get().is_none());
        assert_eq!(resize.next.get(), Some(next));
        assert_eq!(
            resize.preview_interval(slow, || slow_interval),
            (slow_interval, true)
        );
    }

    #[test]
    fn only_visible_nonempty_panes_submit_changed_bounds() {
        let old = [0, 30, 640, 390];
        let mut r = RECT {
            left: 646,
            top: 30,
            right: 1286,
            bottom: 390,
        };
        assert_eq!(pane_change(7, None, Some(r), old), None);
        assert_eq!(pane_change(7, Some(8), Some(r), old), None);
        assert_eq!(pane_change(7, Some(7), None, old), None);
        let moved = [646, 30, 1286, 390];
        assert_eq!(pane_change(7, Some(7), Some(r), old), Some((moved, 0)));
        assert_eq!(pane_change(7, Some(7), Some(r), moved), None);
        r.bottom = r.top;
        assert_eq!(pane_change(7, Some(7), Some(r), moved), None);
        r.bottom = 430;
        assert_eq!(
            pane_change(7, Some(7), Some(r), moved),
            Some(([646, 30, 1286, 430], 640 * 400))
        );
    }

    #[test]
    fn full_sync_clears_preview_geometry_without_cancelling_drag() {
        let resize = Resize::default();
        resize.begin();
        resize.size_changed.set(true);
        resize.geometry.set(Some((1024, 768, 96)));
        resize.layout.replace(Some((Rc::default(), 96)));
        let now = Instant::now();
        let deadline = now + DEFAULT_INTERVAL;
        resize.next.set(Some(deadline));
        resize.submitted.set(Some((1, now)));

        assert!(resize.clear_preview());
        assert!(resize.layout.borrow().is_none());
        assert!(resize.geometry.get().is_none());
        assert!(resize.submitted.get().is_none());
        assert!(resize.active.get());
        assert!(resize.size_changed.get());
        assert_eq!(resize.next.get(), Some(deadline));
    }

    #[test]
    fn shrinking_webview_accounts_for_the_previous_surface_size() {
        let previous = [0, 72, 3840, 2232];
        let target = RECT {
            left: 0,
            top: 72,
            right: 1024,
            bottom: 648,
        };
        let (_, pixels) = pane_change(7, Some(7), Some(target), previous).unwrap();
        assert_eq!(pixels, 3840 * 2160);
        assert_eq!(surface_interval(pixels), SLOWEST);
    }

    #[test]
    fn mixed_axis_resize_charges_the_larger_full_surface_area() {
        let tall = RECT {
            left: -1280,
            top: 72,
            right: 0,
            bottom: 1152,
        };
        let wide = RECT {
            left: -1600,
            top: 72,
            right: 0,
            bottom: 792,
        };
        let tall_bounds = [-1280, 72, 0, 1152];
        let wide_bounds = [-1600, 72, 0, 792];
        let larger_area = 1280 * 1080;

        assert_eq!(
            pane_change(7, Some(7), Some(wide), tall_bounds),
            Some((wide_bounds, larger_area))
        );
        assert_eq!(
            pane_change(7, Some(7), Some(tall), wide_bounds),
            Some((tall_bounds, larger_area))
        );
    }

    #[test]
    fn display_change_clears_the_counter_baseline_during_drag() {
        let resize = Resize::default();
        resize.begin();
        let now = Instant::now();
        resize.cadence.set(Some((null_mut(), DEFAULT_INTERVAL)));
        resize.clock_attempted.set(true);
        resize.submitted.set(Some((1, now)));
        resize.next.set(Some(now + DEFAULT_INTERVAL));

        resize.display_changed();

        assert!(resize.active.get());
        assert!(resize.cadence.get().is_none());
        assert!(!resize.clock_attempted.get());
        assert!(resize.submitted.get().is_none());
        assert_eq!(resize.next.get(), Some(now + DEFAULT_INTERVAL));
    }

    #[test]
    fn interrupted_drag_drops_pacing_but_keeps_layout_for_reconciliation() {
        let resize = Resize::default();
        resize.begin();
        resize.pending.set(true);
        resize.clock_attempted.set(true);
        resize.geometry.set(Some((1024, 768, 96)));
        resize.cadence.set(Some((null_mut(), DEFAULT_INTERVAL)));
        resize.layout.replace(Some((Rc::default(), 96)));
        resize.submitted.set(Some((1, Instant::now())));
        resize.next.set(Some(Instant::now() + SLOWEST));
        // No native timer is armed in this test.
        unsafe { resize.stop(null_mut()) };
        assert!(!resize.active.get());
        assert!(!resize.pending.get());
        assert!(!resize.clock_attempted.get());
        assert!(resize.geometry.get().is_none());
        assert!(resize.cadence.get().is_none());
        assert!(resize.submitted.get().is_none());
        assert!(resize.next.get().is_none());
        assert!(resize.layout.borrow().is_some());
    }
}
