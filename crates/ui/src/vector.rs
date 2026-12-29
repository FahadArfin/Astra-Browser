//! Shared native vector renderer. Coordinates and widths are physical pixels.
//! Per UI thread, keep at most one bounded target and brush per backend.
use std::{cell::RefCell, time::Instant};
use windows::Win32::{
    Foundation::RECT as Bounds,
    Graphics::{
        Direct2D::{Common::*, *},
        Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
        Gdi::HDC as Dc,
    },
};
use windows_numerics::Vector2;
use windows_sys::Win32::{
    Foundation::{COLORREF, RECT},
    Graphics::Gdi::{GetLayout, RectVisible, HDC, LAYOUT_RTL},
};

#[derive(Default)]
struct Pool {
    factory: Option<ID2D1Factory>,
    slots: [Slot; 2],
}
#[derive(Default)]
struct Slot {
    target: Option<Surface>,
    failed: Option<Instant>,
}
pub(crate) struct Surface {
    timer: usize,
    last: Instant,
    pub(crate) target: ID2D1DCRenderTarget,
    pub(crate) brush: ID2D1SolidColorBrush,
}
use windows_sys::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{KillTimer, SetTimer},
};
const IDLE: u32 = 5000;
impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            KillTimer(std::ptr::null_mut(), self.timer);
        }
    }
}
unsafe extern "system" fn expire(_: HWND, _: u32, timer: usize, _: u32) {
    let _ = POOL.try_with(|pool| {
        if let Ok(mut p) = pool.try_borrow_mut() {
            for p in &mut p.slots {
                if p.target.as_ref().is_some_and(|s| {
                    s.timer == timer && s.last.elapsed().as_millis() >= u128::from(IDLE)
                }) {
                    p.target = None;
                }
            }
        }
    });
}
thread_local! {
    static POOL:RefCell<Pool>=RefCell::new(Pool::default());
    static LARGE_GPU:std::cell::Cell<bool>=const{std::cell::Cell::new(false)};
}
pub(crate) fn performance(on: bool) {
    if LARGE_GPU.replace(on) && !on {
        POOL.with(|pool| {
            if let Ok(mut p) = pool.try_borrow_mut() {
                p.slots[1].target = None;
            }
        });
    }
}
impl Pool {
    unsafe fn factory(&mut self) -> Option<ID2D1Factory> {
        if self.factory.is_none() {
            self.factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).ok();
        }
        self.factory.clone()
    }
    unsafe fn create(&mut self, gpu: bool) -> Option<Surface> {
        let factory = self.factory()?;
        let kind = if gpu {
            D2D1_RENDER_TARGET_TYPE_HARDWARE
        } else {
            D2D1_RENDER_TARGET_TYPE_SOFTWARE
        };
        let target = factory
            .CreateDCRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES {
                r#type: kind,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: 96.,
                dpiY: 96.,
                ..Default::default()
            })
            .ok()?;
        target.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        let brush = target
            .CreateSolidColorBrush(&D2D1_COLOR_F::default(), None)
            .ok()?;
        target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        let timer = SetTimer(std::ptr::null_mut(), 0, IDLE, Some(expire));
        if timer == 0 {
            return None;
        }
        Some(Surface {
            timer,
            last: Instant::now(),
            target,
            brush,
        })
    }
}
/// Returns this thread’s single-threaded Direct2D factory.
/// # Safety
/// Use the result only on the calling thread.
pub unsafe fn factory() -> Option<ID2D1Factory> {
    POOL.try_with(|pool| pool.try_borrow_mut().ok()?.factory())
        .ok()
        .flatten()
}
pub(crate) fn release() {
    let _ = POOL.try_with(|pool| {
        if let Ok(mut p) = pool.try_borrow_mut() {
            p.slots = Default::default();
            p.factory = None;
        }
    });
}
pub fn backend() -> &'static str {
    POOL.try_with(|p| {
        let Ok(p) = p.try_borrow() else { return "Busy" };
        match (p.slots[0].target.is_some(), p.slots[1].target.is_some()) {
            (true, true) => "Direct2D hardware + software",
            (_, true) => "Direct2D hardware",
            (true, false) => "Direct2D software",
            _ => "Idle",
        }
    })
    .unwrap_or("Idle")
}
fn ink(c: COLORREF) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: (c & 255) as f32 / 255.,
        g: ((c >> 8) & 255) as f32 / 255.,
        b: ((c >> 16) & 255) as f32 / 255.,
        a: 1.,
    }
}
pub(crate) unsafe fn draw(dc: HDC, r: RECT, f: impl Fn(&Surface, f32, f32)) -> bool {
    // A hardware DC round trip per tiny glyph stalls the UI. Reserve GPU
    // submissions for large surfaces and batched layers in Performance mode.
    let area =
        i64::from(r.right.saturating_sub(r.left)) * i64::from(r.bottom.saturating_sub(r.top));
    (area >= 65536 && LARGE_GPU.get() && render(dc, r, true, &f)) || render(dc, r, false, f)
}
pub(crate) unsafe fn render(dc: HDC, r: RECT, gpu: bool, f: impl Fn(&Surface, f32, f32)) -> bool {
    let w = r.right.saturating_sub(r.left);
    let h = r.bottom.saturating_sub(r.top);
    if dc.is_null()
        || w <= 0
        || h <= 0
        || w > 8192
        || h > 8192
        || w * h > 16777216
        || GetLayout(dc) & LAYOUT_RTL != 0
    {
        return false;
    }
    if RectVisible(dc, &r) == 0 {
        return true;
    }
    POOL.try_with(|pool| {
        let Ok(mut p) = pool.try_borrow_mut() else {
            return false;
        };
        let index = usize::from(gpu);
        if p.slots[index].target.is_none() {
            if p.slots[index]
                .failed
                .is_some_and(|t| t.elapsed().as_secs() < 10)
            {
                return false;
            }
            let target = p.create(gpu);
            p.slots[index] = Slot {
                failed: target.is_none().then(Instant::now),
                target,
            };
        }
        let p = &mut p.slots[index];
        let Some(s) = p.target.as_mut() else {
            return false;
        };
        s.last = Instant::now();
        // Bind only the damaged tiles, keeping the backing bitmap below 512 KiB.
        // Continue to draw in the original coordinates to avoid seams on arcs.
        let tw = w.min(4096);
        let th = h.min(131072 / tw).min(4096);
        let mut failed = false;
        'tiles: for y in (0..h).step_by(th as usize) {
            for x in (0..w).step_by(tw as usize) {
                let tile = RECT {
                    left: r.left + x,
                    top: r.top + y,
                    right: r.left + (x + tw).min(w),
                    bottom: r.top + (y + th).min(h),
                };
                if RectVisible(dc, &tile) == 0 {
                    continue;
                }
                let bounds = Bounds {
                    left: tile.left,
                    right: tile.right,
                    top: tile.top,
                    bottom: tile.bottom,
                };
                if s.target.BindDC(Dc(dc), &bounds).is_err() {
                    failed = true;
                    break 'tiles;
                }
                s.target.BeginDraw();
                s.target.SetTransform(&windows_numerics::Matrix3x2 {
                    M11: 1.,
                    M22: 1.,
                    M31: -x as f32,
                    M32: -y as f32,
                    ..Default::default()
                });
                f(s, w as f32, h as f32);
                if s.target.EndDraw(None, None).is_err() {
                    failed = true;
                    break 'tiles;
                }
            }
        }
        if !failed {
            return true;
        }
        p.target = None;
        p.failed = Some(Instant::now());
        false
    })
    .unwrap_or(false)
}
type Stroke = Option<(COLORREF, f32)>;
unsafe fn shape(
    dc: HDC,
    r: RECT,
    radius: Option<f32>,
    fill: Option<COLORREF>,
    stroke: Stroke,
) -> bool {
    draw(dc, r, |s, w, h| {
        let paint = |color, width: f32| {
            let d = width / 2.;
            s.brush.SetColor(&ink(color));
            if let Some(radius) = radius {
                let rad = (radius.min(w.min(h) / 2.) - d).max(0.);
                let path = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: d,
                        top: d,
                        right: w - d,
                        bottom: h - d,
                    },
                    radiusX: rad,
                    radiusY: rad,
                };
                if width == 0. {
                    s.target.FillRoundedRectangle(&path, &s.brush)
                } else {
                    s.target.DrawRoundedRectangle(&path, &s.brush, width, None)
                }
            } else {
                let path = D2D1_ELLIPSE {
                    point: Vector2 {
                        X: w / 2.,
                        Y: h / 2.,
                    },
                    radiusX: w / 2. - d,
                    radiusY: h / 2. - d,
                };
                if width == 0. {
                    s.target.FillEllipse(&path, &s.brush)
                } else {
                    s.target.DrawEllipse(&path, &s.brush, width, None)
                }
            }
        };
        if let Some(c) = fill {
            paint(c, 0.)
        }
        if let Some((c, width)) = stroke {
            paint(c, if width >= w.min(h) { 0. } else { width })
        }
    })
}
/// # Safety
/// Pass a valid writable paint DC for the calling thread.
pub unsafe fn rounded(dc: HDC, r: RECT, radius: f32, fill: COLORREF, stroke: Stroke) -> bool {
    shape(dc, r, Some(radius), Some(fill), stroke)
}
/// # Safety
/// Pass a valid writable paint DC for the calling thread.
pub unsafe fn rounded_outline(dc: HDC, r: RECT, radius: f32, c: COLORREF, width: f32) -> bool {
    shape(dc, r, Some(radius), None, Some((c, width)))
}
/// # Safety
/// Pass a valid writable paint DC for the calling thread.
pub unsafe fn ellipse(dc: HDC, r: RECT, fill: COLORREF, stroke: Stroke) -> bool {
    shape(dc, r, None, Some(fill), stroke)
}
/// # Safety
/// Pass a valid writable paint DC for the calling thread.
pub unsafe fn ellipse_outline(dc: HDC, r: RECT, c: COLORREF, width: f32) -> bool {
    shape(dc, r, None, None, Some((c, width)))
}
/// # Safety
/// Pass a valid writable paint DC for the calling thread.
pub unsafe fn line(dc: HDC, a: (i32, i32), b: (i32, i32), c: COLORREF, width: f32) -> bool {
    polyline(dc, &[a, b], c, width)
}
/// # Safety
/// Pass a valid writable paint DC for the calling thread.
pub unsafe fn polyline(dc: HDC, points: &[(i32, i32)], c: COLORREF, width: f32) -> bool {
    let Some(&(x, y)) = points.first() else {
        return false;
    };
    if points.len() < 2 || !(0.0..=64.).contains(&width) {
        return false;
    }
    let mut r = RECT {
        left: x,
        top: y,
        right: x,
        bottom: y,
    };
    for &(x, y) in points {
        r.left = r.left.min(x);
        r.right = r.right.max(x);
        r.top = r.top.min(y);
        r.bottom = r.bottom.max(y);
    }
    let pad = width.ceil() as i32 + 1;
    r.left = r.left.saturating_sub(pad);
    r.top = r.top.saturating_sub(pad);
    r.right = r.right.saturating_add(pad);
    r.bottom = r.bottom.saturating_add(pad);
    draw(dc, r, |s, _, _| {
        let pt = |(x, y): (i32, i32)| Vector2 {
            X: (x - r.left) as f32 + 0.5,
            Y: (y - r.top) as f32 + 0.5,
        };
        s.brush.SetColor(&ink(c));
        for pair in points.windows(2) {
            s.target
                .DrawLine(pt(pair[0]), pt(pair[1]), &s.brush, width, None)
        }
    })
}

/// Render a complete 16-DIP icon with one DC binding, including its circles.
/// # Safety
/// The DC must be valid on the calling thread.
pub unsafe fn icon(
    dc: HDC,
    origin: windows_sys::Win32::Foundation::POINT,
    dpi: u32,
    c: COLORREF,
    paths: &[&[(i32, i32)]],
    rings: &[(i32, i32, i32, i32)],
) -> bool {
    let scale = dpi as f32 / 96.;
    let pad = (scale * 2.).ceil() as i32;
    let side = (16. * scale).ceil() as i32;
    let r = RECT {
        left: origin.x - pad,
        top: origin.y - pad,
        right: origin.x + side + pad,
        bottom: origin.y + side + pad,
    };
    draw(dc, r, |s, _, _| {
        let width = scale.round().max(1.);
        let pos = |n: i32| pad as f32 + n as f32 * scale;
        let pt = |(x, y)| Vector2 {
            X: pos(x) + 0.5,
            Y: pos(y) + 0.5,
        };
        s.brush.SetColor(&ink(c));
        for path in paths {
            for pair in path.windows(2) {
                s.target
                    .DrawLine(pt(pair[0]), pt(pair[1]), &s.brush, width, None);
            }
        }
        for &(l, t, right, b) in rings {
            let ellipse = D2D1_ELLIPSE {
                point: Vector2 {
                    X: (pos(l) + pos(right)) * 0.5,
                    Y: (pos(t) + pos(b)) * 0.5,
                },
                radiusX: ((pos(right) - pos(l) - width) * 0.5).max(0.5),
                radiusY: ((pos(b) - pos(t) - width) * 0.5).max(0.5),
            };
            s.target.DrawEllipse(&ellipse, &s.brush, width, None);
        }
    })
}

// The top two quarter-circles curve out and the two feet curve inward.
pub(crate) unsafe fn tab(dc: HDC, mut r: RECT, radius: i32, foot: i32, c: COLORREF) -> bool {
    if foot <= 0 {
        return false;
    }
    r.left -= foot;
    r.right += foot;
    let Some(factory) = factory() else {
        return false;
    };
    let Some(path) = tab_path(&factory, r, radius, foot, 0., 0.) else {
        return false;
    };
    draw(dc, r, |s, _, _| {
        s.brush.SetColor(&ink(c));
        s.target.FillGeometry(&path, &s.brush, None);
    })
}

pub(crate) unsafe fn tab_path(
    factory: &ID2D1Factory,
    r: RECT,
    radius: i32,
    foot: i32,
    ox: f32,
    oy: f32,
) -> Option<ID2D1PathGeometry> {
    let Ok(path) = factory.CreatePathGeometry() else {
        return None;
    };
    let Ok(sink) = path.Open() else { return None };
    let pt = |x, y| Vector2 {
        X: x + ox,
        Y: y + oy,
    };
    let h = (r.bottom - r.top) as f32;
    let w = (r.right - r.left) as f32;
    let f = foot as f32;
    let a = radius as f32;
    let k = 0.552_284_8;
    let curve = |point1, point2, point3| {
        sink.AddBezier(&D2D1_BEZIER_SEGMENT {
            point1,
            point2,
            point3,
        })
    };
    sink.BeginFigure(pt(0., h), D2D1_FIGURE_BEGIN_FILLED);
    curve(pt(k * f, h), pt(f, h - f + k * f), pt(f, h - f));
    sink.AddLine(pt(f, a));
    curve(pt(f, a - k * a), pt(f + a - k * a, 0.), pt(f + a, 0.));
    sink.AddLine(pt(w - f - a, 0.));
    curve(
        pt(w - f - a + k * a, 0.),
        pt(w - f, a - k * a),
        pt(w - f, a),
    );
    sink.AddLine(pt(w - f, h - f));
    curve(pt(w - f, h - f + k * f), pt(w - k * f, h), pt(w, h));
    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
    if sink.Close().is_err() {
        return None;
    }
    Some(path)
}
#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Graphics::Gdi::*;
    #[test]
    fn vector_composition_preserves_corners_and_antialiases() {
        unsafe {
            let screen = GetDC(std::ptr::null_mut());
            let dc = CreateCompatibleDC(screen);
            let bmp = CreateCompatibleBitmap(screen, 48, 48);
            let old = SelectObject(dc, bmp);
            ReleaseDC(std::ptr::null_mut(), screen);
            let area = RECT {
                left: 0,
                top: 0,
                right: 40,
                bottom: 40,
            };
            let bg = 0x282018;
            let brush = CreateSolidBrush(bg);
            FillRect(dc, &area, brush);
            DeleteObject(brush);
            let ok = ellipse(dc, area, 0xffffff, None);
            let corner = GetPixel(dc, 0, 0);
            let center = GetPixel(dc, 20, 20);
            let edge: Vec<_> = (0..20).map(|x| GetPixel(dc, x, 5)).collect();
            let second = rounded_outline(dc, area, 9., 0x0088ff, 2.);
            let after = GetPixel(dc, 20, 20);
            SelectObject(dc, old);
            DeleteObject(bmp);
            DeleteDC(dc);
            println!("{}: {corner:x} {center:x} {after:x} {edge:x?}", backend());
            assert!(ok && second);
            assert_eq!(corner, bg);
            assert_eq!(center, 0xffffff);
            assert_eq!(after, center);
            assert!(edge.iter().any(|&v| v != bg && v != center));
            release();
        }
    }
}
