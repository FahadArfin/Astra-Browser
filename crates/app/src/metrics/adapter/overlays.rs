//! Per-output overlay capabilities. WebView2 and Windows select the actual presentation path.
use std::{cell::OnceCell, fmt::Write};
use windows::{
    core::Interface,
    Win32::Graphics::{
        Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
        Direct3D11::{
            D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_SINGLETHREADED, D3D11_SDK_VERSION,
        },
        Dxgi::{Common::*, *},
    },
};

// Cache even a failed creation for this adapter's output loop. Only outputs
// that report overlay support and expose per-format queries need a device.
pub(super) struct Probe<'a> {
    adapter: &'a IDXGIAdapter1,
    device: OnceCell<Option<ID3D11Device>>,
}

impl<'a> Probe<'a> {
    pub(super) fn new(adapter: &'a IDXGIAdapter1) -> Self {
        Self {
            adapter,
            device: OnceCell::new(),
        }
    }

    fn create_device(&self) -> Option<ID3D11Device> {
        let mut device = None;
        // An explicit adapter requires UNKNOWN. All calls and the final release
        // run on the snapshot thread. No swap chain, textures or context requested.
        unsafe {
            D3D11CreateDevice(
                self.adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                Default::default(),
                D3D11_CREATE_DEVICE_SINGLETHREADED,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )
        }
        .ok()?;
        device
    }

    pub(super) fn append(&self, output: &IDXGIOutput, line: &mut String) {
        line.push_str("\r\n    Video overlay capability");
        let Ok(output) = output.cast::<IDXGIOutput3>() else {
            line.push_str(" • format queries unavailable");
            return;
        };
        if !unsafe { output.SupportsOverlays() }.as_bool() {
            line.push_str(" • no overlay support reported");
            return;
        }
        let Some(device) = self.device.get_or_init(|| self.create_device()) else {
            line.push_str(" • D3D11 device unavailable");
            return;
        };
        let color_output = output.cast::<IDXGIOutput4>().ok();
        let formats = [
            (
                "NV12",
                DXGI_FORMAT_NV12,
                "SDR BT.709",
                DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
            ),
            (
                "P010",
                DXGI_FORMAT_P010,
                "PQ BT.2020",
                DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020,
            ),
            (
                "YUY2",
                DXGI_FORMAT_YUY2,
                "SDR BT.709",
                DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
            ),
            (
                "BGRA8",
                DXGI_FORMAT_B8G8R8A8_UNORM,
                "SDR BT.709",
                DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            ),
            (
                "RGB10A2",
                DXGI_FORMAT_R10G10B10A2_UNORM,
                "PQ BT.2020",
                DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
            ),
        ];
        for (name, format, color_name, space) in formats {
            // The device belongs to the adapter that enumerated this output.
            // A successful zero mask differs from a failed or unavailable query.
            let modes = match unsafe { output.CheckOverlaySupport(format, device) } {
                Ok(flags) => match (
                    flags & DXGI_OVERLAY_SUPPORT_FLAG_DIRECT.0 as u32 != 0,
                    flags & DXGI_OVERLAY_SUPPORT_FLAG_SCALING.0 as u32 != 0,
                ) {
                    (true, true) => "direct and scaled",
                    (true, false) => "direct",
                    (false, true) => "scaled",
                    (false, false) => "none reported",
                },
                Err(_) => "unavailable",
            };
            let color_flags = color_output.as_ref().and_then(|o| {
                unsafe { o.CheckOverlayColorSpaceSupport(format, space, device) }.ok()
            });
            let present = DXGI_OVERLAY_COLOR_SPACE_SUPPORT_FLAG_PRESENT.0 as u32;
            let color = match color_flags {
                Some(flags) if flags & present != 0 => "yes",
                Some(_) => "no",
                None => "unknown",
            };
            let _ = write!(
                line,
                "\r\n      {name} • {modes} • {color_name} support {color}"
            );
        }
    }
}
