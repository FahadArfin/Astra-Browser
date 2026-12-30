//! Hardware Direct2D drawing into the window's DirectComposition strip.

use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};
use windows::{
    core::{Error, Interface, Result, HRESULT},
    Win32::{
        Foundation::{D2DERR_RECREATE_TARGET, HMODULE, HWND, POINT},
        Graphics::{
            Direct2D::{
                Common::D2D_RECT_F, D2D1CreateDevice, ID2D1Device, ID2D1DeviceContext,
                D2D1_ANTIALIAS_MODE_ALIASED, D2D1_UNIT_MODE_PIXELS,
            },
            Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
            Direct3D11::{
                D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                D3D11_SDK_VERSION,
            },
            DirectComposition::{
                DCompositionCreateDevice2, IDCompositionDesktopDevice, IDCompositionSurface,
                IDCompositionTarget, IDCompositionVisual, IDCompositionVisual2,
            },
            Dxgi::{
                Common::{
                    DXGI_ALPHA_MODE_IGNORE, DXGI_ALPHA_MODE_PREMULTIPLIED,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                },
                CreateDXGIFactory1, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1, IDXGIFactory6,
                DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED,
                DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_DRIVER_INTERNAL_ERROR,
                DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
            },
        },
    },
};
use windows_numerics::Matrix3x2;

thread_local! {
    static GPU: RefCell<Weak<Gpu>> = const { RefCell::new(Weak::new()) };
}

struct Gpu {
    d3d: ID3D11Device,
    d2d: ID2D1Device,
    adapter: String,
    lost: Cell<bool>,
}

fn is_device_loss(code: HRESULT) -> bool {
    matches!(
        code,
        D2DERR_RECREATE_TARGET
            | DXGI_ERROR_DEVICE_HUNG
            | DXGI_ERROR_DEVICE_REMOVED
            | DXGI_ERROR_DEVICE_RESET
            | DXGI_ERROR_DRIVER_INTERNAL_ERROR
    )
}

impl Gpu {
    unsafe fn acquire() -> Option<Rc<Self>> {
        GPU.try_with(|slot| {
            if let Some(gpu) = slot.borrow().upgrade() {
                if gpu.check_device() {
                    return Some(gpu);
                }
            }
            let gpu = Rc::new(Self::create()?);
            slot.replace(Rc::downgrade(&gpu));
            Some(gpu)
        })
        .ok()
        .flatten()
    }

    unsafe fn create() -> Option<Self> {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let preferred = factory.cast::<IDXGIFactory6>().ok();
        for index in 0.. {
            let adapter = match &preferred {
                Some(factory) => {
                    factory.EnumAdapterByGpuPreference(index, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)
                }
                None => factory.EnumAdapters1(index),
            }
            .ok()?;
            if let Some(gpu) = Self::open_adapter(&adapter) {
                return Some(gpu);
            }
        }
        None
    }

    unsafe fn open_adapter(adapter: &IDXGIAdapter1) -> Option<Self> {
        let desc = adapter.GetDesc1().ok()?;
        if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
            return None;
        }
        let mut device = None;
        D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )
        .ok()?;
        let d3d = device?;
        let dxgi: IDXGIDevice = d3d.cast().ok()?;
        let d2d = D2D1CreateDevice(&dxgi, None).ok()?;
        // Limit the Direct2D intermediate texture pool. The front surface
        // and the separate bounded icon cache are managed independently.
        d2d.SetMaximumTextureMemory(4 * 1024 * 1024);
        let name_end = desc
            .Description
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(desc.Description.len());
        Some(Self {
            d3d,
            d2d,
            adapter: String::from_utf16_lossy(&desc.Description[..name_end]),
            lost: Cell::new(false),
        })
    }

    unsafe fn check_device(&self) -> bool {
        if !self.lost.get() && self.d3d.GetDeviceRemovedReason().is_err() {
            self.lost.set(true);
        }
        !self.lost.get()
    }

    unsafe fn record_failure(&self, error: &Error) {
        if is_device_loss(error.code()) {
            self.lost.set(true);
        } else {
            self.check_device();
        }
    }
}

struct Strip {
    surface: IDCompositionSurface,
    size: (u32, u32),
}

pub(crate) struct Compositor {
    target: Option<IDCompositionTarget>,
    visual: IDCompositionVisual2,
    strip: Option<Strip>,
    device: IDCompositionDesktopDevice,
    gpu: Rc<Gpu>,
}

impl Compositor {
    /// Use on the HWND's owning UI thread, with one compositor per window.
    pub(crate) unsafe fn new(hwnd: windows_sys::Win32::Foundation::HWND) -> Option<Self> {
        let gpu = Gpu::acquire()?;
        match Self::attach(hwnd, &gpu) {
            Ok(compositor) => Some(compositor),
            Err(error) => {
                gpu.record_failure(&error);
                None
            }
        }
    }

    unsafe fn attach(hwnd: windows_sys::Win32::Foundation::HWND, gpu: &Rc<Gpu>) -> Result<Self> {
        let device: IDCompositionDesktopDevice = DCompositionCreateDevice2(&gpu.d2d)?;
        let target = device.CreateTargetForHwnd(HWND(hwnd), false)?;
        let visual = device.CreateVisual()?;
        target.SetRoot(&visual)?;
        Ok(Self {
            target: Some(target),
            visual,
            strip: None,
            device,
            gpu: Rc::clone(gpu),
        })
    }

    pub(crate) fn adapter(&self) -> &str {
        &self.gpu.adapter
    }

    pub(crate) fn device_lost(&self) -> bool {
        self.gpu.lost.get()
    }

    /// Fill the damaged area of the strip in client pixels. The callback uses the supplied
    /// transform, sets its antialias modes, and leaves the drawing session open for DirectComposition.
    /// A failed update detaches the visual so the caller can paint the HWND.
    pub(crate) unsafe fn present(
        &mut self,
        width: u32,
        height: u32,
        damage: windows_sys::Win32::Foundation::RECT,
        draw: impl FnOnce(&ID2D1DeviceContext) -> Result<bool>,
    ) -> bool {
        if self.target.is_none() {
            return false;
        }
        if width != 0 && height != 0 && !self.device_lost() {
            match self.draw_strip(width, height, damage, draw) {
                Ok(true) => return true,
                Ok(false) => {
                    self.gpu.check_device();
                }
                Err(error) => self.gpu.record_failure(&error),
            }
        }
        self.detach();
        false
    }

    unsafe fn draw_strip(
        &mut self,
        width: u32,
        height: u32,
        damage: windows_sys::Win32::Foundation::RECT,
        draw: impl FnOnce(&ID2D1DeviceContext) -> Result<bool>,
    ) -> Result<bool> {
        let size = (width, height);
        let fresh = self.strip.as_ref().is_none_or(|strip| strip.size != size);
        if fresh {
            let create = |alpha| {
                self.device
                    .CreateSurface(width, height, DXGI_FORMAT_B8G8R8A8_UNORM, alpha)
            };
            let surface = create(DXGI_ALPHA_MODE_IGNORE)
                .or_else(|_| create(DXGI_ALPHA_MODE_PREMULTIPLIED))?;
            self.visual.SetContent(&surface)?;
            self.strip = Some(Strip { surface, size });
        }
        let strip = self.strip.as_ref().unwrap();
        // The first update must cover the entire surface. On later updates
        // BeginDraw returns a texture offset relative to the damaged rectangle.
        let area = if fresh {
            windows::Win32::Foundation::RECT {
                left: 0,
                top: 0,
                right: width as i32,
                bottom: height as i32,
            }
        } else {
            windows::Win32::Foundation::RECT {
                left: damage.left,
                top: damage.top,
                right: damage.right,
                bottom: damage.bottom,
            }
        };
        let mut offset = POINT::default();
        let context = strip.surface.BeginDraw(Some(&area), &mut offset)?;
        let update = SurfaceUpdate {
            surface: &strip.surface,
            context: Some(context),
        };
        let context = update.context.as_ref().unwrap();
        context.SetDpi(96., 96.);
        context.SetUnitMode(D2D1_UNIT_MODE_PIXELS);
        context.SetTransform(&Matrix3x2 {
            M11: 1.,
            M22: 1.,
            M31: (offset.x - area.left) as f32,
            M32: (offset.y - area.top) as f32,
            ..Default::default()
        });
        let bounds = D2D_RECT_F {
            left: area.left as f32,
            top: area.top as f32,
            right: area.right as f32,
            bottom: area.bottom as f32,
        };
        context.PushAxisAlignedClip(&bounds, D2D1_ANTIALIAS_MODE_ALIASED);
        let drawn = draw(context);
        context.PopAxisAlignedClip();
        update.finish()?;
        let drawn = drawn?;
        if drawn {
            self.device.Commit()?;
        }
        Ok(drawn)
    }

    unsafe fn detach(&mut self) {
        if let Some(target) = self.target.take() {
            let _ = target.SetRoot(None::<&IDCompositionVisual>);
            let _ = self.device.Commit();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG};

    #[test]
    fn only_device_failure_codes_invalidate_the_shared_gpu_directly() {
        for error in [
            D2DERR_RECREATE_TARGET,
            DXGI_ERROR_DEVICE_HUNG,
            DXGI_ERROR_DEVICE_REMOVED,
            DXGI_ERROR_DEVICE_RESET,
            DXGI_ERROR_DRIVER_INTERNAL_ERROR,
        ] {
            assert!(is_device_loss(error));
        }
        assert!(!is_device_loss(E_FAIL));
        assert!(!is_device_loss(E_INVALIDARG));
    }
}

impl Drop for Compositor {
    fn drop(&mut self) {
        unsafe { self.detach() };
    }
}

struct SurfaceUpdate<'a> {
    surface: &'a IDCompositionSurface,
    context: Option<ID2D1DeviceContext>,
}

impl SurfaceUpdate<'_> {
    unsafe fn finish(mut self) -> Result<()> {
        drop(self.context.take());
        self.surface.EndDraw()
    }
}

impl Drop for SurfaceUpdate<'_> {
    fn drop(&mut self) {
        if let Some(context) = self.context.take() {
            unsafe {
                context.PopAxisAlignedClip();
                drop(context);
                let _ = self.surface.EndDraw();
            }
        }
    }
}
