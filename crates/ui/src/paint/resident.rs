//! DirectComposition owns just the browser strip. Web content and native edit
//! controls remain child windows, above the visual in z order.
use super::*;
use crate::compositor::Compositor;
use std::time::Instant;
use windows::Win32::Graphics::Direct2D::{Common::*, *};
use windows_numerics::Vector2;

#[derive(Default)]
pub struct ChromeSurface {
    active: RefCell<Option<LayerState>>,
    retry: Cell<Option<Instant>>,
    frames: Cell<u64>,
}
struct LayerState {
    compositor: Compositor,
    icons: RefCell<gpu_icons::Icons>,
    size: (u32, u32),
    brush: Option<ID2D1SolidColorBrush>,
}

impl ChromeSurface {
    pub fn active(&self) -> bool {
        self.active.try_borrow().is_ok_and(|s| s.is_some())
    }
    pub fn release(&self) {
        if let Ok(mut state) = self.active.try_borrow_mut() {
            state.take();
        }
    }
    pub fn summary(&self) -> String {
        let adapter = self
            .active
            .try_borrow()
            .ok()
            .and_then(|s| s.as_ref().map(|s| s.compositor.adapter().to_owned()));
        format!(
            "Native strip    {} · {} frames submitted",
            adapter.map_or("DC fallback".into(), |a| format!(
                "DirectComposition / D3D11 · {a}"
            )),
            self.frames.get()
        )
    }
    pub(super) unsafe fn paint(
        &self,
        hwnd: HWND,
        bounds: RECT,
        dirty: RECT,
        draw: impl FnOnce(&Gpu<'_>, RECT),
    ) -> bool {
        let size = (bounds.right as u32, bounds.bottom as u32);
        if self.retry.get().is_some_and(|t| t.elapsed().as_secs() < 15) {
            return false;
        }
        let Ok(mut state) = self.active.try_borrow_mut() else {
            return false;
        };
        if state.as_ref().is_some_and(|s| s.size == size) && !overlaps(bounds, dirty) {
            return true;
        }
        let damage = if state.as_ref().is_some_and(|s| s.size == size) {
            intersection(dirty, bounds).unwrap_or(bounds)
        } else {
            bounds
        };
        if state.is_none() {
            let Some(compositor) = Compositor::new(hwnd) else {
                self.retry.set(Some(Instant::now()));
                return false;
            };
            *state = Some(LayerState {
                compositor,
                icons: Default::default(),
                size,
                brush: None,
            });
        }
        let layer = state.as_mut().unwrap();
        layer.icons.borrow_mut().prune_favicons();
        let ok = layer.compositor.present(size.0, size.1, damage, |ctx| {
            if layer.brush.is_none() {
                layer.brush = ctx
                    .CreateSolidColorBrush(&D2D1_COLOR_F::default(), None)
                    .ok();
            }
            let Some(brush) = layer.brush.clone() else {
                return false;
            };
            let gpu = Gpu {
                ctx,
                brush,
                icons: &layer.icons,
                ok: Cell::new(true),
            };
            ctx.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            ctx.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            draw(&gpu, damage);
            gpu.ok.get()
        });
        if ok {
            layer.size = size;
            self.frames.set(self.frames.get().saturating_add(1));
            self.retry.set(None);
        } else {
            state.take();
            self.retry.set(Some(Instant::now()));
            InvalidateRect(hwnd, &bounds, 0);
        }
        ok
    }
}

pub(super) struct Gpu<'a> {
    pub(super) ctx: &'a ID2D1DeviceContext,
    pub(super) brush: ID2D1SolidColorBrush,
    pub(super) icons: &'a RefCell<gpu_icons::Icons>,
    pub(super) ok: Cell<bool>,
}
pub(super) fn bounds(r: RECT) -> D2D_RECT_F {
    D2D_RECT_F {
        left: r.left as f32,
        top: r.top as f32,
        right: r.right as f32,
        bottom: r.bottom as f32,
    }
}
impl Gpu<'_> {
    pub(super) unsafe fn ink(&self, color: u32) -> &ID2D1SolidColorBrush {
        self.brush.SetColor(&D2D1_COLOR_F {
            r: ((color >> 16) & 255) as f32 / 255.,
            g: ((color >> 8) & 255) as f32 / 255.,
            b: (color & 255) as f32 / 255.,
            a: 1.,
        });
        &self.brush
    }
    pub(super) unsafe fn rounded(&self, r: RECT, radius: f32, c: u32, stroke: bool) {
        let path = D2D1_ROUNDED_RECT {
            rect: bounds(r),
            radiusX: radius,
            radiusY: radius,
        };
        if stroke {
            self.ctx.DrawRoundedRectangle(&path, self.ink(c), 1., None)
        } else {
            self.ctx.FillRoundedRectangle(&path, self.ink(c))
        }
    }
    pub(super) unsafe fn oval(&self, r: RECT, c: u32) {
        let ellipse = D2D1_ELLIPSE {
            point: Vector2 {
                X: (r.right + r.left) as f32 / 2.,
                Y: (r.bottom + r.top) as f32 / 2.,
            },
            radiusX: (r.right - r.left) as f32 / 2.,
            radiusY: (r.bottom - r.top) as f32 / 2.,
        };
        self.ctx.FillEllipse(&ellipse, self.ink(c));
    }
    pub(super) unsafe fn polygon(&self, points: &[POINT], c: u32) -> Option<()> {
        let factory = self.ctx.GetFactory().ok()?;
        let path = factory.CreatePathGeometry().ok()?;
        let sink = path.Open().ok()?;
        let pt = |p: &POINT| Vector2 {
            X: p.x as f32,
            Y: p.y as f32,
        };
        sink.BeginFigure(pt(points.first()?), D2D1_FIGURE_BEGIN_FILLED);
        for p in &points[1..] {
            sink.AddLine(pt(p));
        }
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        sink.Close().ok()?;
        self.ctx.FillGeometry(&path, self.ink(c), None);
        Some(())
    }
}
