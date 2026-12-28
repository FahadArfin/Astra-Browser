//! Move the actual live popup a few DIPs from the anchor and fade it.
//! No captured desktop pixels, placeholder windows or animation threads.
use super::{scale, window_dpi};
use std::{cell::Cell, ptr::null_mut, time::Instant};
use windows_sys::Win32::{
    Foundation::{HWND, RECT},
    UI::WindowsAndMessaging::*,
};

pub(super) const TIMER: usize = 0x4173;
const REVEAL_MS: f32 = 135.0;
const DISMISS_MS: f32 = 80.0;
const FIRST_ALPHA: u8 = 36;

#[derive(Clone, Copy)]
struct Flight {
    start: Instant,
    y: i32,
    offset: i32,
    from: u8,
    closing: bool,
}

pub(super) struct Motion {
    enabled: Cell<bool>,
    flight: Cell<Option<Flight>>,
    alpha: Cell<u8>,
}

impl Motion {
    pub(super) fn new(enabled: bool) -> Self {
        Self {
            enabled: Cell::new(enabled),
            flight: Cell::new(None),
            alpha: Cell::new(255),
        }
    }

    pub(super) fn closing(&self) -> bool {
        self.flight.get().is_some_and(|f| f.closing)
    }

    pub(super) unsafe fn reveal(&self, hwnd: HWND, anchor: RECT) {
        if !self.enabled.get() {
            return;
        }
        let mut bounds = RECT::default();
        if GetWindowRect(hwnd, &mut bounds) == 0 || SetTimer(hwnd, TIMER, 12, None) == 0 {
            self.disable(hwnd);
            return;
        }
        let distance = scale(window_dpi(hwnd), 5);
        let offset = if bounds.bottom <= anchor.top {
            distance
        } else {
            -distance
        };
        self.flight.set(Some(Flight {
            start: Instant::now(),
            y: bounds.top,
            offset,
            from: FIRST_ALPHA,
            closing: false,
        }));
        self.tick(hwnd);
    }

    pub(super) unsafe fn dismiss(&self, hwnd: HWND) -> bool {
        if !self.enabled.get()
            || !crate::animations_enabled()
            || SetTimer(hwnd, TIMER, 12, None) == 0
        {
            return false;
        }
        // A fast Escape reverses from the visible opacity, without a flash.
        self.flight.set(Some(Flight {
            start: Instant::now(),
            y: 0,
            offset: 0,
            from: self.alpha.get(),
            closing: true,
        }));
        true
    }

    pub(super) unsafe fn tick(&self, hwnd: HWND) {
        let Some(flight) = self.flight.get() else {
            return;
        };
        let ms = flight.start.elapsed().as_secs_f32() * 1000.0;
        let duration = if flight.closing {
            DISMISS_MS
        } else {
            REVEAL_MS
        };
        let t = (ms / duration).clamp(0.0, 1.0);
        let remaining = (1.0 - t).powi(3);
        let alpha = if flight.closing {
            f32::from(flight.from) * (1.0 - t * t)
        } else {
            255.0 - f32::from(255 - flight.from) * remaining
        }
        .round() as u8;
        if SetLayeredWindowAttributes(hwnd, 0, alpha, LWA_ALPHA) == 0 {
            self.disable(hwnd);
            return;
        }
        self.alpha.set(alpha);
        if t >= 1.0 {
            self.stop(hwnd);
        }
        if !flight.closing {
            let y = flight.y + (flight.offset as f32 * remaining).round() as i32;
            move_to(hwnd, y);
        }
    }

    pub(super) unsafe fn stop(&self, hwnd: HWND) {
        if self.flight.take().is_some() {
            KillTimer(hwnd, TIMER);
        }
    }

    pub(super) unsafe fn settle(&self, hwnd: HWND) {
        if let Some(flight) = self.flight.get() {
            self.stop(hwnd);
            if !flight.closing {
                move_to(hwnd, flight.y);
                self.alpha.set(255);
                if SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA) == 0 {
                    self.disable(hwnd);
                }
            }
        }
    }

    unsafe fn disable(&self, hwnd: HWND) {
        let flight = self.flight.get();
        self.stop(hwnd);
        self.enabled.set(false);
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        SetWindowLongW(hwnd, GWL_EXSTYLE, (ex & !WS_EX_LAYERED) as i32);
        if let Some(flight) = flight.filter(|f| !f.closing) {
            move_to(hwnd, flight.y);
        }
    }
}

unsafe fn move_to(hwnd: HWND, top: i32) {
    let mut bounds = RECT::default();
    if GetWindowRect(hwnd, &mut bounds) != 0 && bounds.top != top {
        SetWindowPos(
            hwnd,
            null_mut(),
            bounds.left,
            top,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE,
        );
    }
}
