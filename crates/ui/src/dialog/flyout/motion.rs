//! Fade live flyouts. Tab menus also slide a few pixels with their hit targets.
use std::{cell::Cell, time::Instant};
use windows_sys::Win32::{Foundation::HWND, UI::WindowsAndMessaging::*};

pub(super) const TIMER: usize = 0x4173;
const REVEAL_MS: f32 = 185.0;
const DISMISS_MS: f32 = 110.0;
fn opacity(from: u8, to: u8, t: f32) -> u8 {
    let t = t.clamp(0.0, 1.0);
    let eased = t * t * (3.0 - 2.0 * t);
    (f32::from(from) + (f32::from(to) - f32::from(from)) * eased).round() as u8
}

#[derive(Clone, Copy)]
struct Flight {
    start: Instant,
    from: u8,
    closing: bool,
}

pub(super) struct Motion {
    enabled: Cell<bool>,
    slide: bool,
    origin: Cell<Option<(i32, i32, i32)>>,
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
        if let Some((x, y, travel)) = self.origin.get() {
            let shift = (travel * (255 - alpha as i32) + 127) / 255;
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                x,
                y - shift,
                0,
                0,
                SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER,
            );
        }
    }
    pub(super) unsafe fn reveal(&self, hwnd: HWND) {
        if !self.enabled.get() || self.alpha.get() != 0 {
            return;
        }
        if SetTimer(hwnd, TIMER, 10, None) == 0 {
            self.disable(hwnd);
            return;
        }
        if self.slide {
            let mut r = Default::default();
            if GetWindowRect(hwnd, &mut r) != 0 {
                self.origin.set(Some((
                    r.left,
                    r.top,
                    super::scale(super::window_dpi(hwnd), 8),
                )));
                self.translate(hwnd, 0);
            }
        }
        self.flight.set(Some(Flight {
            start: Instant::now(),
            from: 0,
            closing: false,
        }));
    }

    pub(super) unsafe fn dismiss(&self, hwnd: HWND) -> bool {
        if !self.enabled.get()
            || !crate::animations_enabled()
            || SetTimer(hwnd, TIMER, 10, None) == 0
        {
            return false;
        }
        // A fast Escape reverses from the visible opacity, without a flash.
        self.flight.set(Some(Flight {
            start: Instant::now(),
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
        let t = ms / duration;
        let alpha = opacity(flight.from, if flight.closing { 0 } else { 255 }, t);
        if SetLayeredWindowAttributes(hwnd, 0, alpha, LWA_ALPHA) == 0 {
            self.disable(hwnd);
            return;
        }
        self.translate(hwnd, alpha);
        self.alpha.set(alpha);
        if t >= 1.0 {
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
                self.translate(hwnd, 255);
                self.alpha.set(255);
                if SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA) == 0 {
                    self.disable(hwnd);
                }
            }
        }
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
