//! Current source limits. Plane counts are maxima, not usage or free slots.
use super::super::hdr::DesktopSource;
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
    requesting: bool,
) -> Option<&'static str> {
    // SupportsOverlays also returns false for outputs on non-primary
    // adapters. Query the requesting output even without current plane limits;
    // a successful per-format answer can resolve that ambiguity.
    if !requesting && !primary_support && limits.is_none() {
        return Some("primary-adapter check returned no and desktop source limits are unavailable");
    }
    if !Family::Yuv.allows_probe(limits) && !Family::Rgb.allows_probe(limits) {
        return Some("no overlay plane alongside the desktop primary");
    }
    None
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Limits {
    source_adapter: LUID,
    source: u32,
    total: u32,
    rgb: u32,
    yuv: u32,
    flags: u32,
    stretch: f32,
    shrink: f32,
}

pub(super) fn limits(
    adapter: LUID,
    name: &[u16; 32],
    source: Option<DesktopSource>,
) -> Option<Limits> {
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
    // Topology can change between DisplayConfig and opening the GDI name.
    // Only query the confirmed source, and close the handle even on mismatch.
    let valid = matches_source(adapter, source, &open) && unsafe { query(&mut caps) }.0 == 0;
    let _ = unsafe {
        D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER {
            hAdapter: open.hAdapter,
        })
    };
    if !valid || caps.MaxRGBPlanes > caps.MaxPlanes || caps.MaxYUVPlanes > caps.MaxPlanes {
        return None;
    }
    Some(Limits {
        source_adapter: open.AdapterLuid,
        source: open.VidPnSourceId,
        total: caps.MaxPlanes,
        rgb: caps.MaxRGBPlanes,
        yuv: caps.MaxYUVPlanes,
        flags: unsafe { caps.OverlayCaps.Anonymous.Value },
        stretch: caps.MaxStretchFactor,
        shrink: caps.MaxShrinkFactor,
    })
}

fn matches_source(
    adapter: LUID,
    source: Option<DesktopSource>,
    open: &D3DKMT_OPENADAPTERFROMGDIDISPLAYNAME,
) -> bool {
    match source {
        Some(source) => open.AdapterLuid == source.adapter && open.VidPnSourceId == source.id,
        None => open.AdapterLuid == adapter,
    }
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
    fn accepts_a_hybrid_source_only_when_gdi_confirms_adapter_and_id() {
        let dxgi_adapter = LUID {
            LowPart: 1,
            ..Default::default()
        };
        let source_adapter = LUID {
            LowPart: 2,
            ..Default::default()
        };
        let source = Some(DesktopSource {
            adapter: source_adapter,
            id: 5,
        });
        let mut open = D3DKMT_OPENADAPTERFROMGDIDISPLAYNAME {
            AdapterLuid: source_adapter,
            VidPnSourceId: 5,
            ..Default::default()
        };

        assert!(matches_source(dxgi_adapter, source, &open));
        assert!(!matches_source(dxgi_adapter, None, &open));
        open.VidPnSourceId = 8;
        assert!(!matches_source(dxgi_adapter, source, &open));
        open.AdapterLuid = dxgi_adapter;
        open.VidPnSourceId = 5;
        assert!(!matches_source(dxgi_adapter, source, &open));
        assert!(matches_source(dxgi_adapter, None, &open));
    }

    #[test]
    fn windowed_overlay_counts_account_for_the_primary_plane() {
        let mut limits = Limits {
            source_adapter: LUID::default(),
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
        assert!(format_probe_skip(Some(limits), true, false).is_some());
        assert!(format_probe_skip(Some(limits), false, false).is_some());
        assert!(format_probe_skip(Some(limits), false, true).is_some());
        assert!(format_probe_skip(None, true, false).is_none());
        assert!(format_probe_skip(None, false, true).is_none());
        assert!(format_probe_skip(None, false, false).is_some());
        limits.total = 2;
        assert!(Family::Yuv.allows_probe(Some(limits)));
        assert!(!Family::Rgb.allows_probe(Some(limits)));
        assert!(format_probe_skip(Some(limits), false, false).is_none());
        limits.rgb = 2;
        limits.yuv = 0;
        assert!(!Family::Yuv.allows_probe(Some(limits)));
        assert!(Family::Rgb.allows_probe(Some(limits)));
    }
}
