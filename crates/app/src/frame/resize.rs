//! Windows owns the message pump during a sizing drag. Keep a small, transient
//! layout for that loop and let the normal app sync reconcile the full tab list.
mod compositor;

use super::*;
use std::time::{Duration, Instant};
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller;

pub(super) const TIMER: usize = 0xA53B;
const FASTEST: Duration = Duration::from_nanos(16_666_667);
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

// Consult DWM once on the first real size change of a drag. Its desktop
// rate is a pacing hint only. Never block the window thread on a present.
fn preview_interval() -> Duration {
    let mut timing = DWM_TIMING_INFO {
        cbSize: size_of::<DWM_TIMING_INFO>() as u32,
        ..Default::default()
    };
    if unsafe { DwmGetCompositionTimingInfo(null_mut(), &mut timing) } != 0 {
        return FASTEST;
    }
    let rate = timing.rateCompose;
    let (n, d) = (rate.uiNumerator, rate.uiDenominator);
    if n == 0 || d == 0 {
        return FASTEST;
    }
    Duration::from_nanos((u64::from(d) * 1_000_000_000).div_ceil(u64::from(n)))
        .clamp(FASTEST, SLOWEST)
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
    let width = r.right.abs_diff(r.left);
    let height = r.bottom.abs_diff(r.top);
    let pixels = if width == right.abs_diff(left) && height == bottom.abs_diff(top) {
        0
    } else {
        u64::from(width) * u64::from(height)
    };
    Some((bounds, pixels))
}

#[derive(Default)]
pub(super) struct Resize {
    moved: Cell<bool>,
    relayout: Cell<bool>,
    active: Cell<bool>,
    busy: Cell<bool>,
    pending: Cell<bool>,
    armed: Cell<bool>,
    next: Cell<Option<Instant>>,
    interval: Cell<Duration>,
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
        self.pending.set(false);
        self.next.set(None);
        self.geometry.set(None);
        self.submitted.set(None);
        self.clock.set(None);
        self.clock_attempted.set(false);
    }

    pub(super) fn begin(&self) {
        self.reset_pacing();
        self.active.set(true);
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
        let previewed = self.geometry.get().is_some();
        self.stop(hwnd);
        // Preserve submitted bounds until collect_panes reconciles them,
        // including a restore that returns to the exact pre-drag size.
        if previewed {
            self.request(wid, false);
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
        if view.settings.vertical || view.window.active_tab().is_none_or(|t| t.url.is_empty()) {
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

    pub(super) unsafe fn update(&self, hwnd: HWND, edit: HWND, view: &Snapshot) {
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
        // Keep exactly one trailing wakeup for the latest client rectangle.
        // A fixed short timer can fire twice before a slow desktop refresh.
        let now = Instant::now();
        if let Some(next) = self.next.get() {
            if now < next && self.schedule(hwnd, next - now) {
                return;
            }
        } else {
            self.interval.set(preview_interval());
        }
        // Once the deadline passes, no counter value can defer this update.
        let previous = self.submitted.get();
        let completed = previous
            .filter(|&(_, submitted)| now < submitted + SLOWEST)
            .and_then(|_| self.completed_frame());
        if let Some(deadline) = compositor::defer_until(previous, completed, now) {
            if self.schedule(hwnd, deadline - now) {
                self.next.set(Some(deadline));
                return;
            }
        }
        self.disarm(hwnd);
        self.busy.set(true);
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
            let layout = Rc::new(ui::layout(
                client.right,
                client.bottom,
                dpi,
                &view.window,
                &view.settings,
                view.geometry.3,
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
        for (slot, (id, rect)) in self.panes.iter().zip([
            (Some(view.window.active), Some(layout.content)),
            (view.window.split, layout.second),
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
        let desktop = self.interval.get();
        let interval = desktop.max(surface_interval(resized_pixels));
        let next = (now + interval).max(finished + desktop / 2);
        // Large surfaces can already span the full deferral window. Open
        // DirectComposition only when another resize could arrive sooner.
        let baseline = if self.active.get() && resized_pixels != 0 && next < now + SLOWEST {
            completed
                .or_else(|| self.completed_frame())
                .map(|id| (id, now))
        } else {
            None
        };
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
    fn interrupted_drag_drops_pacing_but_keeps_layout_for_reconciliation() {
        let resize = Resize::default();
        resize.begin();
        resize.pending.set(true);
        resize.clock_attempted.set(true);
        resize.geometry.set(Some((1024, 768, 96)));
        resize.layout.replace(Some((Rc::default(), 96)));
        resize.submitted.set(Some((1, Instant::now())));
        resize.next.set(Some(Instant::now() + SLOWEST));
        // No native timer is armed in this test.
        unsafe { resize.stop(null_mut()) };
        assert!(!resize.active.get());
        assert!(!resize.pending.get());
        assert!(!resize.clock_attempted.get());
        assert!(resize.geometry.get().is_none());
        assert!(resize.submitted.get().is_none());
        assert!(resize.next.get().is_none());
        assert!(resize.layout.borrow().is_some());
    }
}
