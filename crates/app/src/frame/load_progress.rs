//! Paint a small, demand-driven activity indicator for the active navigation.

use super::{Snapshot, HWND};
use std::{cell::Cell, time::Instant};
use windows_sys::Win32::{
    Graphics::Gdi::InvalidateRect,
    UI::WindowsAndMessaging::{IsIconic, IsWindowVisible, KillTimer, SetTimer},
};

pub(super) const TIMER: usize = 0xA572;
const FRAME_MS: u32 = 33;

#[derive(Default)]
pub(super) struct LoadProgress {
    started: Cell<Option<Instant>>,
}

fn active_tab(view: &Snapshot) -> Option<u64> {
    view.layout
        .load_progress_bounds(view.geometry.2)
        .and_then(|_| view.window.active_tab())
        .filter(|tab| tab.loading)
        .map(|tab| tab.id)
}

impl LoadProgress {
    pub(super) unsafe fn changed(&self, hwnd: HWND, previous: Option<&Snapshot>, view: &Snapshot) {
        if previous.and_then(active_tab) != active_tab(view) {
            self.stop(hwnd);
            self.resume(hwnd, view);
        }
    }

    pub(super) unsafe fn resume(&self, hwnd: HWND, view: &Snapshot) {
        if self.started.get().is_none()
            && active_tab(view).is_some()
            && IsIconic(hwnd) == 0
            && IsWindowVisible(hwnd) != 0
            && ui::animations_enabled()
            && SetTimer(hwnd, TIMER, FRAME_MS, None) != 0
        {
            self.started.set(Some(Instant::now()));
        }
    }

    pub(super) unsafe fn stop(&self, hwnd: HWND) {
        if self.started.take().is_some() {
            KillTimer(hwnd, TIMER);
        }
    }

    pub(super) unsafe fn preferences_changed(&self, hwnd: HWND, view: &Snapshot) {
        let was_running = self.started.get().is_some();
        if was_running && !ui::animations_enabled() {
            self.stop(hwnd);
        } else if !was_running {
            self.resume(hwnd, view);
        }
        if was_running != self.started.get().is_some() {
            self.invalidate(hwnd, &view.layout, view.geometry.2);
        }
    }

    pub(super) unsafe fn tick(&self, hwnd: HWND, layout: &ui::Layout, dpi: u32) {
        if self.started.get().is_some() {
            self.invalidate(hwnd, layout, dpi);
        }
    }

    unsafe fn invalidate(&self, hwnd: HWND, layout: &ui::Layout, dpi: u32) {
        if let Some(bounds) = layout.load_progress_bounds(dpi) {
            InvalidateRect(hwnd, &bounds, 0);
        }
    }

    /// Segment position in thousandths of its travel. The center is static.
    pub(super) fn position(&self, view: &Snapshot) -> Option<u32> {
        active_tab(view)?;
        Some(self.started.get().map_or(500, |started| {
            let leg = 1_200;
            let elapsed = started.elapsed().as_millis() % (2 * leg);
            let travel = elapsed.min(2 * leg - elapsed);
            (travel * 1_000 / leg) as u32
        }))
    }
}
