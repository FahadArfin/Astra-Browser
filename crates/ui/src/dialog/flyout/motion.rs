//! Fade live flyouts. Tab menus also slide a few pixels with their hit targets.
use std::{cell::Cell, time::Instant};
use windows_sys::Win32::{Foundation::HWND, UI::WindowsAndMessaging::*};

use crate::popup_motion::{ease, progress, DISMISS, REVEAL, TICK_MS};

pub(super) const TIMER: usize = 0x4173;

fn opacity(from: u8, to: u8, t: f32) -> u8 {
    (f32::from(from) + (f32::from(to) - f32::from(from)) * ease(t)).round() as u8
}

#[derive(Clone, Copy)]
struct Flight {
    start: Instant,
    from: u8,
    closing: bool,
}

#[derive(Clone, Copy)]
struct Slide {
    left: i32,
    top: i32,
    travel: i32,
    offset: i32,
}

pub(super) struct Motion {
    enabled: Cell<bool>,
    slide: bool,
    origin: Cell<Option<Slide>>,
    flight: Cell<Option<Flight>>,
    alpha: Cell<u8>,
}

impl Motion {
    pub(super) fn new(enabled: bool, slide: bool) -> Self {
        Self {
            enabled: Cell::new(enabled),
            slide,
            origin: Cell::new(None),
            flight: Cell::new(None),
            alpha: Cell::new(255),
        }
    }

    pub(super) fn closing(&self) -> bool {
        self.flight.get().is_some_and(|f| f.closing)
    }

    // Prime before Windows makes the dialog visible. Start the clock only
    // after creation and focus setup so they cannot consume the first frames.
    pub(super) unsafe fn prime(&self, hwnd: HWND) {
        if self.enabled.get() {
            if SetLayeredWindowAttributes(hwnd, 0, 0, LWA_ALPHA) == 0 {
                self.disable(hwnd);
            } else {
                self.alpha.set(0);
            }
        }
    }

    unsafe fn translate(&self, hwnd: HWND, alpha: u8) {
        let Some(mut slide) = self.origin.get() else {
            return;
        };
        let offset = (slide.travel * (255 - i32::from(alpha)) + 127) / 255;
        if slide.offset == offset {
            return;
        }
        slide.offset = offset;
        self.origin.set(Some(slide));
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            slide.left,
            slide.top - offset,
            0,
            0,
            SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER,
        );
    }

    pub(super) unsafe fn reveal(&self, hwnd: HWND) {
        if !self.enabled.get() || self.alpha.get() != 0 {
            return;
        }
        if SetTimer(hwnd, TIMER, TICK_MS, None) == 0 {
            self.disable(hwnd);
            return;
        }
        self.prepare_slide(hwnd);
        self.flight.set(Some(Flight {
            start: Instant::now(),
            from: 0,
            closing: false,
        }));
        self.translate(hwnd, 0);
    }

    pub(super) unsafe fn dismiss(&self, hwnd: HWND) -> bool {
        let alpha = self.alpha.get();
        if !self.enabled.get()
            || alpha == 0
            || !crate::animations_enabled()
            || (self.flight.get().is_none() && SetTimer(hwnd, TIMER, TICK_MS, None) == 0)
        {
            return false;
        }
        self.prepare_slide(hwnd);
        // A fast Escape reverses from the visible opacity, without a flash.
        self.flight.set(Some(Flight {
            start: Instant::now(),
            from: alpha,
            closing: true,
        }));
        true
    }

    unsafe fn prepare_slide(&self, hwnd: HWND) {
        if !self.slide || self.origin.get().is_some() {
            return;
        }
        let mut bounds = Default::default();
        if GetWindowRect(hwnd, &mut bounds) != 0 {
            self.origin.set(Some(Slide {
                left: bounds.left,
                top: bounds.top,
                travel: super::scale(super::window_dpi(hwnd), 8),
                offset: 0,
            }));
        }
    }

    pub(super) unsafe fn tick(&self, hwnd: HWND) {
        let Some(flight) = self.flight.get() else {
            return;
        };
        let (duration, target) = if flight.closing {
            (DISMISS, 0)
        } else {
            (REVEAL, 255)
        };
        let t = progress(flight.start.elapsed(), duration);
        let alpha = opacity(flight.from, target, t);
        self.apply_alpha(hwnd, alpha);
        if alpha == target {
            self.stop(hwnd);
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
                self.apply_alpha(hwnd, 255);
            }
        }
    }

    pub(super) unsafe fn reanchor(&self, hwnd: HWND) {
        // A fade does not depend on the dialog bounds and can continue during layout.
        if self.slide {
            self.settle(hwnd);
            self.origin.set(None);
        }
    }

    unsafe fn apply_alpha(&self, hwnd: HWND, alpha: u8) {
        if self.alpha.get() == alpha {
            return;
        }
        if SetLayeredWindowAttributes(hwnd, 0, alpha, LWA_ALPHA) == 0 {
            self.disable(hwnd);
            return;
        }
        self.alpha.set(alpha);
        self.translate(hwnd, alpha);
    }

    unsafe fn disable(&self, hwnd: HWND) {
        self.stop(hwnd);
        self.translate(hwnd, 255);
        self.enabled.set(false);
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        SetWindowLongW(hwnd, GWL_EXSTYLE, (ex & !WS_EX_LAYERED) as i32);
    }
}

#[test]
fn fade_has_soft_endpoints_and_reverses_without_flashing() {
    assert_eq!(opacity(0, 255, 0.0), 0);
    assert!(opacity(0, 255, 0.1) < 10);
    assert_eq!(opacity(0, 255, 0.5), 128);
    assert!(opacity(0, 255, 0.9) > 245);
    assert_eq!(opacity(0, 255, 1.1), 255);
    for from in 0..=255 {
        assert_eq!(opacity(from, 0, 0.0), from);
        assert_eq!(opacity(from, 0, 1.0), 0);
    }
}
