//! Bounds for live tabs moved into topmost browser windows.
use super::*;

const DEFAULT_WIDTH: i32 = 720;
const DEFAULT_HEIGHT: i32 = 500;
const MARGIN: i32 = 16;

pub(super) unsafe fn window_dpi(hwnd: HWND) -> u32 {
    match GetDpiForWindow(hwnd) {
        0 => 96,
        dpi => dpi,
    }
}

pub(super) fn minimum_size(dpi: u32) -> SIZE {
    SIZE {
        cx: pixels(320, dpi),
        cy: pixels(200, dpi),
    }
}

fn work_area(hwnd: HWND) -> Option<RECT> {
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    monitor_info(monitor).map(|info| info.rcWork)
}

pub(super) fn track_minimum(hwnd: HWND, dpi: u32) -> SIZE {
    let min = minimum_size(dpi);
    work_area(hwnd).map_or(min, |work| SIZE {
        cx: min.cx.min((work.right - work.left).max(1)),
        cy: min.cy.min((work.bottom - work.top).max(1)),
    })
}

pub(super) fn monitor_bounds(hwnd: HWND) -> Option<[i32; 4]> {
    initial_bounds(work_area(hwnd)?, unsafe { window_dpi(hwnd) })
}

pub(super) fn initial_bounds(work: RECT, dpi: u32) -> Option<[i32; 4]> {
    let work_width = work.right.checked_sub(work.left)?;
    let work_height = work.bottom.checked_sub(work.top)?;
    if work_width <= 0 || work_height <= 0 {
        return None;
    }

    let min = minimum_size(dpi);
    let margin = pixels(MARGIN, dpi);
    let margin_x = margin.min((work_width - min.cx).max(0) / 2);
    let margin_y = margin.min((work_height - min.cy).max(0) / 2);
    let available_width = work_width - 2 * margin_x;
    let available_height = work_height - 2 * margin_y;
    let width = pixels(DEFAULT_WIDTH, dpi);
    let height = pixels(DEFAULT_HEIGHT, dpi);
    let scale = 1.0_f64
        .min(f64::from(available_width) / f64::from(width))
        .min(f64::from(available_height) / f64::from(height));
    let width = ((f64::from(width) * scale).round() as i32)
        .max(min.cx)
        .min(available_width);
    let height = ((f64::from(height) * scale).round() as i32)
        .max(min.cy)
        .min(available_height);
    Some([
        work.right - width - margin_x,
        work.bottom - height - margin_y,
        width,
        height,
    ])
}

pub(super) struct Sizing {
    pub(super) enabled: Cell<bool>,
    reference: Cell<Option<RECT>>,
}

impl Sizing {
    pub(super) fn new(enabled: bool) -> Self {
        Self {
            enabled: Cell::new(enabled),
            reference: Cell::new(None),
        }
    }

    pub(super) fn reset(&self) {
        self.reference.set(None);
    }

    pub(super) unsafe fn constrain(&self, hwnd: HWND, edge: u32, bounds: &mut RECT) -> bool {
        if GetKeyState(VK_SHIFT as i32) >= 0 {
            self.reset();
            return false;
        }
        // Capture the current window each time Shift is pressed, so a free
        // resize in the same drag can establish a new aspect ratio.
        let reference = match self.reference.get() {
            Some(reference) => reference,
            None => {
                let mut reference = RECT::default();
                if GetWindowRect(hwnd, &mut reference) == 0 {
                    return false;
                }
                self.reference.set(Some(reference));
                reference
            }
        };
        let dpi = window_dpi(hwnd);
        let min = track_minimum(hwnd, dpi);
        let max = SIZE {
            cx: GetSystemMetricsForDpi(SM_CXMAXTRACK, dpi).max(min.cx),
            cy: GetSystemMetricsForDpi(SM_CYMAXTRACK, dpi).max(min.cy),
        };
        constrain_bounds(bounds, reference, edge, min, max)
    }
}

fn constrain_bounds(bounds: &mut RECT, reference: RECT, edge: u32, min: SIZE, max: SIZE) -> bool {
    let (x, y) = match edge {
        WMSZ_LEFT => (-1, 0),
        WMSZ_RIGHT => (1, 0),
        WMSZ_TOP => (0, -1),
        WMSZ_BOTTOM => (0, 1),
        WMSZ_TOPLEFT => (-1, -1),
        WMSZ_TOPRIGHT => (1, -1),
        WMSZ_BOTTOMLEFT => (-1, 1),
        WMSZ_BOTTOMRIGHT => (1, 1),
        _ => return false,
    };
    let width = f64::from(reference.right) - f64::from(reference.left);
    let height = f64::from(reference.bottom) - f64::from(reference.top);
    if width <= 0.0 || height <= 0.0 {
        return false;
    }
    let requested_width = f64::from(bounds.right) - f64::from(bounds.left);
    let requested_height = f64::from(bounds.bottom) - f64::from(bounds.top);
    let scale = match (x, y) {
        (0, _) => requested_height / height,
        (_, 0) => requested_width / width,
        // Project the requested corner onto the reference aspect's diagonal.
        _ => {
            (requested_width * width + requested_height * height)
                / (width * width + height * height)
        }
    };
    let lower = (f64::from(min.cx) / width).max(f64::from(min.cy) / height);
    let upper = (f64::from(max.cx) / width).min(f64::from(max.cy) / height);
    if lower > upper {
        return false;
    }
    let scale = scale.clamp(lower, upper);
    let new_width = (width * scale).round() as i32;
    let new_height = (height * scale).round() as i32;
    (bounds.left, bounds.right) = resize_axis(
        bounds.left,
        bounds.right,
        reference.left,
        reference.right,
        new_width,
        x,
    );
    (bounds.top, bounds.bottom) = resize_axis(
        bounds.top,
        bounds.bottom,
        reference.top,
        reference.bottom,
        new_height,
        y,
    );
    true
}

fn resize_axis(
    start: i32,
    end: i32,
    ref_start: i32,
    ref_end: i32,
    length: i32,
    edge: i32,
) -> (i32, i32) {
    match edge {
        -1 => (end.saturating_sub(length), end),
        1 => (start, start.saturating_add(length)),
        _ => {
            let start =
                (i64::from(ref_start) + i64::from(ref_end) - i64::from(length)).div_euclid(2);
            let start = start.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
            (start, start.saturating_add(length))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floating_bounds_respect_secondary_monitor_origin_dpi_and_work_area() {
        let work = RECT {
            left: -1_920,
            top: -160,
            right: 0,
            bottom: 880,
        };
        assert_eq!(initial_bounds(work, 144), Some([-1_104, 106, 1_080, 750]));
    }

    #[test]
    fn floating_bounds_shrink_with_small_work_areas() {
        let work = RECT {
            left: 1_920,
            top: 64,
            right: 2_480,
            bottom: 464,
        };
        assert_eq!(initial_bounds(work, 96), Some([1_936, 81, 528, 367]));
        assert_eq!(initial_bounds(RECT::default(), 96), None);
    }

    #[test]
    fn aspect_resize_pins_corner_and_enforces_both_minima() {
        let reference = RECT {
            left: -800,
            top: 100,
            right: -200,
            bottom: 500,
        };
        let mut bounds = RECT {
            left: -210,
            top: 493,
            ..reference
        };
        let max = SIZE {
            cx: 1_920,
            cy: 1_080,
        };
        assert!(constrain_bounds(
            &mut bounds,
            reference,
            WMSZ_TOPLEFT,
            minimum_size(144),
            max,
        ));
        assert_eq!(
            [bounds.left, bounds.top, bounds.right, bounds.bottom],
            [-680, 180, -200, 500],
        );
    }

    #[test]
    fn aspect_resize_centers_an_axis_perpendicular_to_drag() {
        let reference = RECT {
            left: 100,
            top: 100,
            right: 700,
            bottom: 500,
        };
        let mut bounds = RECT {
            right: 1_000,
            ..reference
        };
        let max = SIZE {
            cx: 1_920,
            cy: 1_080,
        };
        assert!(constrain_bounds(
            &mut bounds,
            reference,
            WMSZ_RIGHT,
            minimum_size(96),
            max,
        ));
        assert_eq!(
            [bounds.left, bounds.top, bounds.right, bounds.bottom],
            [100, 0, 1_000, 600],
        );
    }
}
