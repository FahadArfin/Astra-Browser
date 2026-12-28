//! Current source limits. Plane counts are maxima, not usage or free slots.
use std::fmt::Write;
use windows::{
    Wdk::Graphics::Direct3D::{
        D3DKMTCloseAdapter, D3DKMTOpenAdapterFromGdiDisplayName, D3DKMT_CLOSEADAPTER,
        D3DKMT_GET_MULTIPLANE_OVERLAY_CAPS, D3DKMT_OPENADAPTERFROMGDIDISPLAYNAME,
    },
    Win32::Foundation::{LUID, NTSTATUS},
};
use windows_sys::{
    core::{s, w},
    Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress},
};

#[derive(Clone, Copy)]
pub(super) enum Family {
    Yuv,
    Rgb,
}

impl Family {
    pub(super) fn allows_probe(self, limits: Option<Limits>) -> bool {
        // Older drivers can lack the plane query entirely. Let DXGI answer
        // in that case rather than treating missing counts as zero.
        limits.is_none_or(|limits| {
            // WDDM includes the DWM primary plane in the total and RGB
            // maxima. A windowed overlay must coexist with that plane.
            limits.total > 1
                && match self {
                    Self::Yuv => limits.yuv > 0,
                    Self::Rgb => limits.rgb > 1,
                }
        })
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Yuv => "YUV",
            Self::Rgb => "RGB",
        }
    }
}

pub(super) fn format_probe_skip(
    limits: Option<Limits>,
    primary_support: bool,
) -> Option<&'static str> {
    // SupportsOverlays also returns false for outputs on non-primary
    // adapters. A reported source plane warrants per-device format queries.
    if !primary_support && limits.is_none() {
        return Some("primary-adapter check returned no and desktop source limits are unavailable");
    }
    if !Family::Yuv.allows_probe(limits) && !Family::Rgb.allows_probe(limits) {
        return Some("no overlay plane alongside the desktop primary");
    }
    None
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Limits {
    source: u32,
    total: u32,
    rgb: u32,
    yuv: u32,
    flags: u32,
    stretch: f32,
    shrink: f32,
}

pub(super) fn limits(adapter: LUID, name: &[u16; 32]) -> Option<Limits> {
    if name[0] == 0 || !name.contains(&0) {
        return None;
    }
    // gdi32 is an import of the host. The WDDM 2.2 query is optional and
    // must not prevent the existing DXGI path on older systems.
    type Query = unsafe extern "system" fn(*mut D3DKMT_GET_MULTIPLANE_OVERLAY_CAPS) -> NTSTATUS;
    let query = unsafe {
        let module = GetModuleHandleW(w!("gdi32.dll"));
        if module.is_null() {
            return None;
        }
        let export = GetProcAddress(module, s!("D3DKMTGetMultiPlaneOverlayCaps"))?;
        std::mem::transmute::<unsafe extern "system" fn() -> isize, Query>(export)
    };
    let mut open = D3DKMT_OPENADAPTERFROMGDIDISPLAYNAME {
        DeviceName: *name,
        ..Default::default()
    };
    if unsafe { D3DKMTOpenAdapterFromGdiDisplayName(&mut open) }.0 != 0 {
        return None;
    }
    let mut caps = D3DKMT_GET_MULTIPLANE_OVERLAY_CAPS {
        hAdapter: open.hAdapter,
        VidPnSourceId: open.VidPnSourceId,
        ..Default::default()
    };
    // Topology can change while the report is open. Only query the source
    // returned for this adapter and close its handle even on a mismatch.
    let valid = open.AdapterLuid == adapter && unsafe { query(&mut caps) }.0 == 0;
    let _ = unsafe {
        D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER {
            hAdapter: open.hAdapter,
        })
    };
    if !valid || caps.MaxRGBPlanes > caps.MaxPlanes || caps.MaxYUVPlanes > caps.MaxPlanes {
        return None;
    }
    Some(Limits {
        source: open.VidPnSourceId,
        total: caps.MaxPlanes,
        rgb: caps.MaxRGBPlanes,
        yuv: caps.MaxYUVPlanes,
        flags: unsafe { caps.OverlayCaps.Anonymous.Value },
        stretch: caps.MaxStretchFactor,
        shrink: caps.MaxShrinkFactor,
    })
}

impl Limits {
    pub(super) fn append(self, line: &mut String) {
        // D3DKMT_MULTIPLANE_OVERLAY_CAPS in d3dkmthk.h
        const STRETCH_YUV: u32 = 1 << 5;
        const SHARED: u32 = 1 << 8;
        let _ = write!(
            line,
            "\r\n    Current plane limits • {} total • {} YUV • {} RGB • total and RGB include the desktop primary",
            self.total, self.yuv, self.rgb
        );
        if self.flags & SHARED != 0 {
            line.push_str(" • shared across desktop sources");
        }
        if Family::Yuv.allows_probe(Some(self)) && self.flags & STRETCH_YUV != 0 {
            line.push_str("\r\n    YUV overlay stretching supported");
        }
        if self.total > 0
            && self.stretch.is_finite()
            && self.stretch > 0.0
            && self.shrink.is_finite()
            && self.shrink > 0.0
        {
            let _ = write!(
                line,
                "\r\n    Plane scale factors • max stretch {:.2} • max shrink {:.2}",
                self.stretch, self.shrink
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windowed_overlay_counts_account_for_the_primary_plane() {
        let mut limits = Limits {
            source: 0,
            total: 1,
            rgb: 1,
            yuv: 1,
            flags: 0,
            stretch: 0.0,
            shrink: 0.0,
        };
        assert!(Family::Yuv.allows_probe(None));
        assert!(Family::Rgb.allows_probe(None));
        assert!(!Family::Yuv.allows_probe(Some(limits)));
        assert!(!Family::Rgb.allows_probe(Some(limits)));
        assert!(format_probe_skip(Some(limits), true).is_some());
        assert!(format_probe_skip(Some(limits), false).is_some());
        assert!(format_probe_skip(None, true).is_none());
        assert!(format_probe_skip(None, false).is_some());
        limits.total = 2;
        assert!(Family::Yuv.allows_probe(Some(limits)));
        assert!(!Family::Rgb.allows_probe(Some(limits)));
        assert!(format_probe_skip(Some(limits), false).is_none());
        limits.rgb = 2;
        limits.yuv = 0;
        assert!(!Family::Yuv.allows_probe(Some(limits)));
        assert!(Family::Rgb.allows_probe(Some(limits)));
    }
}
