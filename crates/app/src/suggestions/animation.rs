use super::{Popup, MAX_ROWS};
use std::{
    cell::RefCell,
    time::{Duration, Instant},
};
use ui::popup_motion::{ease, progress, DISMISS, REVEAL, TICK_MS};
use windows_sys::Win32::{
    Foundation::HWND, Graphics::Gdi::InvalidateRect, UI::WindowsAndMessaging::*,
};

pub(super) const TIMER: usize = 0xA524;
const SELECTION: Duration = Duration::from_millis(100);

#[derive(Clone, Copy)]
struct Flight {
    start: Instant,
    from: u8,
    closing: bool,
}

#[derive(Clone, Copy)]
struct Selection {
    start: Instant,
    from: [u8; MAX_ROWS],
}

#[derive(Default)]
pub(super) struct Animation {
    enabled: bool,
    running: bool,
    flight: Option<Flight>,
    alpha: Option<u8>,
    selection: Option<Selection>,
}

impl Animation {
    pub(super) fn alpha(&self) -> u8 {
        self.alpha.unwrap_or(255)
    }

    fn schedule(&mut self, window: HWND) -> bool {
        if !self.running {
            self.running = unsafe { SetTimer(window, TIMER, TICK_MS, None) != 0 };
        }
        self.running
    }

    fn stop_if_idle(&mut self, window: HWND) {
        if self.running && self.flight.is_none() && self.selection.is_none() {
            unsafe { KillTimer(window, TIMER) };
            self.running = false;
        }
    }

    pub(super) fn clear_selection(&mut self) {
        self.selection = None;
    }

    pub(super) fn selection_changed(&mut self, window: HWND, previous: Option<usize>) {
        if !self.enabled || !self.schedule(window) {
            return;
        }
        let start = Instant::now();
        self.selection = Some(Selection {
            start,
            from: self.selection_levels(previous, start),
        });
    }

    pub(super) fn selection_levels(&self, selected: Option<usize>, now: Instant) -> [u8; MAX_ROWS] {
        let mut target = [0; MAX_ROWS];
        if let Some(row) = selected {
            target[row] = 255;
        }
        if let Some(selection) = self.selection {
            let fraction = ease(progress(
                now.saturating_duration_since(selection.start),
                SELECTION,
            ));
            for (level, from) in target.iter_mut().zip(selection.from) {
                *level = interpolate(from, *level, fraction);
            }
        }
        target
    }
}

pub(super) fn reveal(data: &RefCell<Popup>) {
    refresh_preference(data);
    let from = data.borrow().animation.alpha.unwrap_or(0);
    if !start(data, from, false) {
        settle(data);
    }
}

pub(super) fn dismiss(data: &RefCell<Popup>) {
    let (window, alpha) = {
        let popup = data.borrow();
        (popup.window, popup.animation.alpha())
    };
    if alpha == 0 || unsafe { IsWindowVisible(window) } == 0 || !start(data, alpha, true) {
        settle(data);
    }
}

fn start(data: &RefCell<Popup>, from: u8, closing: bool) -> bool {
    let window = {
        let mut popup = data.borrow_mut();
        let window = popup.window;
        if !popup.animation.enabled || !popup.animation.schedule(window) {
            return false;
        }
        window
    };
    if !unsafe { layer(window, Some(from), closing) } {
        return false;
    }
    let mut popup = data.borrow_mut();
    popup.animation.alpha = Some(from);
    popup.animation.flight = Some(Flight {
        start: Instant::now(),
        from,
        closing,
    });
    true
}

pub(super) fn refresh_preference(data: &RefCell<Popup>) {
    let enabled = ui::animations_enabled();
    let animating = {
        let mut popup = data.borrow_mut();
        popup.animation.enabled = enabled;
        popup.animation.running
    };
    if animating && !enabled {
        data.borrow_mut().animation.clear_selection();
        settle(data);
    }
}

pub(super) fn settle(data: &RefCell<Popup>) {
    let (window, active, placement) = {
        let mut popup = data.borrow_mut();
        popup.animation.flight = None;
        popup.animation.alpha = None;
        if !popup.active {
            popup.clear();
        }
        let window = popup.window;
        popup.animation.stop_if_idle(window);
        (window, popup.active, popup.placement)
    };
    unsafe {
        if !active {
            ShowWindow(window, SW_HIDE);
        }
        layer(window, None, false);
        if active {
            if let Some(placement) = placement {
                placement.position(window, 255, false);
            }
            InvalidateRect(window, std::ptr::null(), 0);
        }
    }
}

pub(super) fn tick(data: &RefCell<Popup>) {
    let (window, placement, flight, old_alpha) = {
        let mut popup = data.borrow_mut();
        if let Some(selection) = popup.animation.selection {
            for (row, from) in selection
                .from
                .into_iter()
                .take(popup.items.len())
                .enumerate()
            {
                let target = if popup.selected == Some(row) { 255 } else { 0 };
                if from != target {
                    popup.invalidate_row(Some(row));
                }
            }
            if selection.start.elapsed() >= SELECTION {
                popup.animation.clear_selection();
            }
        }
        let window = popup.window;
        popup.animation.stop_if_idle(window);
        (
            window,
            popup.placement,
            popup.animation.flight,
            popup.animation.alpha(),
        )
    };
    let (Some(placement), Some(flight)) = (placement, flight) else {
        return;
    };
    let duration = if flight.closing { DISMISS } else { REVEAL };
    let fraction = progress(flight.start.elapsed(), duration);
    if fraction >= 1.0 {
        settle(data);
        return;
    }
    let target = if flight.closing { 0 } else { 255 };
    let alpha = interpolate(flight.from, target, ease(fraction));
    if alpha == old_alpha {
        return;
    }
    data.borrow_mut().animation.alpha = Some(alpha);
    unsafe {
        let resized = placement.clipped_height(old_alpha) != placement.clipped_height(alpha);
        if SetLayeredWindowAttributes(window, 0, alpha, LWA_ALPHA) == 0
            || (resized && !placement.position(window, alpha, false))
        {
            settle(data);
        }
    }
}

// Keep the compositor's layered backing only while alpha is changing. During
// dismissal the layered window also passes pointer input to windows beneath it.
unsafe fn layer(window: HWND, alpha: Option<u8>, closing: bool) -> bool {
    let previous = GetWindowLongW(window, GWL_EXSTYLE) as u32;
    let mut styles = previous & !(WS_EX_LAYERED | WS_EX_TRANSPARENT);
    if alpha.is_some() {
        styles |= WS_EX_LAYERED;
    }
    if closing {
        styles |= WS_EX_TRANSPARENT;
    }
    if previous != styles {
        SetWindowLongW(window, GWL_EXSTYLE, styles as i32);
    }
    alpha.is_none_or(|alpha| SetLayeredWindowAttributes(window, 0, alpha, LWA_ALPHA) != 0)
}

fn interpolate(from: u8, to: u8, fraction: f32) -> u8 {
    (f32::from(from) + (f32::from(to) - f32::from(from)) * fraction).round() as u8
}
