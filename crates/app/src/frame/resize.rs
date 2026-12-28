//! Windows owns the message pump during a sizing drag. Keep a small, transient
//! layout for that loop and let the normal app sync reconcile the full tab list.
use super::*;
use std::time::{Duration, Instant};
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller;

pub(super) const TIMER: usize = 0xA53B;
const FASTEST: Duration = Duration::from_nanos(16_666_667);
const SLOWEST: Duration = Duration::from_nanos(33_333_333);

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

#[derive(Default)]
pub(super) struct Resize {
    moved: Cell<bool>,
    relayout: Cell<bool>,
    active: Cell<bool>,
    busy: Cell<bool>,
    armed: Cell<bool>,
    next: Cell<Option<Instant>>,
    interval: Cell<Duration>,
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

    pub(super) fn begin(&self) {
        self.active.set(true);
        self.next.set(None);
        self.geometry.set(None);
    }

    unsafe fn disarm(&self, hwnd: HWND) {
        if self.armed.take() {
            KillTimer(hwnd, TIMER);
        }
    }

    pub(super) unsafe fn shutdown(&self, hwnd: HWND) {
        self.active.set(false);
        self.disarm(hwnd);
        self.layout.take();
        for pane in &self.panes {
            pane.set(None);
        }
    }

    pub(super) unsafe fn end(&self, hwnd: HWND, wid: u64) {
        self.active.set(false);
        self.disarm(hwnd);
        if self.geometry.take().is_some() {
            self.request(wid, false);
        }
    }

    pub(super) unsafe fn tick(&self, hwnd: HWND, edit: HWND, view: &Snapshot) {
        if self.armed.get() {
            self.disarm(hwnd);
            self.update(hwnd, edit, view);
        }
    }

    pub(super) unsafe fn update(&self, hwnd: HWND, edit: HWND, view: &Snapshot) {
        if !self.active.get() || self.busy.get() {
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
            if now < next {
                let delay = (next - now).as_nanos().div_ceil(1_000_000) as u32;
                if self.armed.get() || SetTimer(hwnd, TIMER, delay, None) != 0 {
                    self.armed.set(true);
                    return;
                }
            }
        } else {
            self.interval.set(preview_interval());
        }
        self.disarm(hwnd);
        self.geometry.set(Some(geometry));
        self.busy.set(true);
        self.next.set(Some(now + self.interval.get()));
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
        // Take each handle out of its slot before calling COM. No application
        // borrow or RefCell guard may cross a reentrant window callback.
        for (slot, (id, rect)) in self.panes.iter().zip([
            (Some(view.window.active), Some(layout.content)),
            (view.window.split, layout.second),
        ]) {
            let Some(mut pane) = slot.take() else {
                continue;
            };
            if let Some(r) = rect.filter(|_| id == Some(pane.id)) {
                let bounds = [r.left, r.top, r.right, r.bottom];
                if pane.bounds != bounds && crate::browser::set_bounds(&pane.controller, bounds) {
                    pane.bounds = bounds;
                    pane.resized = true;
                }
            }
            slot.set(Some(pane));
        }
        // As in Snapshot::toolbar_damage, a shrinking single web pane has
        // a uniform native background. Preserve Windows' own pending damage.
        let chrome_only = !view.geometry.3
            && !view.settings.vertical
            && dpi == previous_geometry.2
            && client.right <= previous_geometry.0
            && client.bottom <= previous_geometry.1
            && old.content.top == layout.content.top
            && old.second.is_none()
            && layout.second.is_none()
            && view.window.active_tab().is_some_and(|t| !t.url.is_empty());
        if chrome_only {
            client.bottom = layout.content.top;
            InvalidateRect(hwnd, &client, 0);
        } else {
            InvalidateRect(hwnd, null(), 0);
        }
        self.busy.set(false);
    }
}
