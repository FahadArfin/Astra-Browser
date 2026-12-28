//! Per-output overlay capabilities. WebView2 and Windows select the actual presentation path.
mod planes;
#[cfg(test)]
mod tests;

use super::hdr::DesktopSource;
use planes::Family::{Rgb, Yuv};
use std::{
    cell::OnceCell,
    ffi::c_void,
    fmt::Write,
    ptr,
    sync::Mutex,
    time::{Duration, Instant},
};
use windows::Win32::Foundation::{HMODULE, LUID, RECT};
use windows::{
    core::{Interface, HRESULT},
    Win32::Graphics::{
        Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL},
        Direct3D11::{
            ID3D11Device, D3D11_CREATE_DEVICE_FLAG,
            D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS,
            D3D11_CREATE_DEVICE_SINGLETHREADED, D3D11_SDK_VERSION,
        },
        Dxgi::{Common::*, *},
    },
};
use windows_sys::{
    core::{s, w},
    Win32::{
        Foundation::FreeLibrary,
        System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32},
    },
};

// Keep only complete numerical answers across consecutive openings of the
// GPU dialog. No formatted reports, driver objects or errors survive the probe.
#[derive(Clone, Copy, PartialEq)]
struct OutputKey {
    adapter: LUID,
    monitor: usize,
    bounds: RECT,
    rotation: DXGI_MODE_ROTATION,
    bits: u32,
    space: DXGI_COLOR_SPACE_TYPE,
    source: Option<DesktopSource>,
    planes: Option<planes::Limits>,
    composition: Option<u32>,
}

pub(super) struct Display<'a> {
    pub(super) adapter: LUID,
    pub(super) name: &'a [u16; 32],
    pub(super) signal: Option<&'a DXGI_OUTPUT_DESC1>,
    pub(super) source: Option<DesktopSource>,
    pub(super) composition: Option<u32>,
    pub(super) requesting: bool,
}

#[derive(Clone, Copy, Default)]
struct Support {
    modes: Option<u32>,
    colors: [Option<bool>; 4],
}

const MODE_MASK: u32 =
    (DXGI_OVERLAY_SUPPORT_FLAG_DIRECT.0 | DXGI_OVERLAY_SUPPORT_FLAG_SCALING.0) as u32;

// Only the named combination of format, presentation mode and color space
// is a candidate. Generic overlay support does not establish any of these.
fn check_format(
    output: &IDXGIOutput3,
    colors: Option<&IDXGIOutput4>,
    device: &ID3D11Device,
    format: DXGI_FORMAT,
    spaces: &[(&str, DXGI_COLOR_SPACE_TYPE)],
) -> Support {
    let modes = unsafe { output.CheckOverlaySupport(format, device) }.ok();
    let mut result = Support {
        modes,
        ..Default::default()
    };
    if let Some(colors) = colors.filter(|_| modes.is_some_and(|flags| flags & MODE_MASK != 0)) {
        let present = DXGI_OVERLAY_COLOR_SPACE_SUPPORT_FLAG_PRESENT.0 as u32;
        for (answer, &(_, space)) in result.colors.iter_mut().zip(spaces) {
            *answer = unsafe { colors.CheckOverlayColorSpaceSupport(format, space, device) }
                .ok()
                .map(|flags| flags & present != 0);
        }
    }
    result
}

impl Support {
    fn complete(self, spaces: usize) -> bool {
        self.modes.is_some_and(|flags| {
            flags & MODE_MASK == 0
                || self
                    .colors
                    .get(..spaces)
                    .is_some_and(|answers| answers.iter().all(Option::is_some))
        })
    }
}

#[derive(Clone, Copy)]
struct Sample {
    key: OutputKey,
    time: Instant,
    formats: [Support; 5],
}

const REUSE: Duration = Duration::from_secs(30);
static RECENT: Mutex<[Option<Sample>; 8]> = Mutex::new([None; 8]);

fn recent(key: OutputKey, eligible: bool) -> Option<Sample> {
    let mut cache = RECENT.lock().ok()?;
    let slot = cache.iter_mut().find(|slot| {
        slot.is_some_and(|s| s.key.adapter == key.adapter && s.key.monitor == key.monitor)
    })?;
    if !eligible || slot.is_some_and(|s| s.key != key || s.time.elapsed() >= REUSE) {
        *slot = None;
    }
    *slot
}

fn remember(sample: Sample) {
    if let Ok(mut cache) = RECENT.lock() {
        let slot = cache.iter_mut().min_by_key(|slot| slot.map(|s| s.time));
        if let Some(slot) = slot {
            *slot = Some(sample);
        }
    }
}

struct Runtime(windows_sys::Win32::Foundation::HMODULE);

impl Drop for Runtime {
    fn drop(&mut self) {
        unsafe { FreeLibrary(self.0) };
    }
}

// Field order releases the COM interface before the loader reference.
struct Device {
    interface: ID3D11Device,
    _runtime: Runtime,
}

// Cache even a failed creation for this adapter's output loop. Only eligible
// outputs that expose per-format queries need a device.
pub(super) struct Probe<'a> {
    adapter: &'a IDXGIAdapter1,
    device: OnceCell<Option<Device>>,
}

impl<'a> Probe<'a> {
    pub(super) fn new(adapter: &'a IDXGIAdapter1) -> Self {
        Self {
            adapter,
            device: OnceCell::new(),
        }
    }

    fn create_device(&self) -> Option<Device> {
        // Keep the diagnostic from importing D3D11 at host startup. WebView2
        // owns its own device and is unaffected by this loader reference.
        let handle = unsafe {
            LoadLibraryExW(
                w!("d3d11.dll"),
                ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if handle.is_null() {
            return None;
        }
        let runtime = Runtime(handle);
        // Raw ABI of D3D11CreateDevice in d3d11.h. An explicit adapter
        // requires UNKNOWN. No context, swap chain or textures requested.
        type Create = unsafe extern "system" fn(
            *mut c_void,
            D3D_DRIVER_TYPE,
            HMODULE,
            D3D11_CREATE_DEVICE_FLAG,
            *const D3D_FEATURE_LEVEL,
            u32,
            u32,
            *mut *mut c_void,
            *mut D3D_FEATURE_LEVEL,
            *mut *mut c_void,
        ) -> HRESULT;
        let interface = unsafe {
            let export = GetProcAddress(handle, s!("D3D11CreateDevice"))?;
            let create =
                std::mem::transmute::<unsafe extern "system" fn() -> isize, Create>(export);
            // This device answers synchronous DXGI queries and submits no work.
            // Ask the runtime and driver to omit additional worker threads.
            // Drivers that reject the flag retain the standard hardware probe.
            let single_threaded = D3D11_CREATE_DEVICE_SINGLETHREADED;
            let query_only = D3D11_CREATE_DEVICE_FLAG(
                single_threaded.0 | D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS.0,
            );
            [query_only, single_threaded]
                .into_iter()
                .find_map(|flags| {
                    let mut raw = ptr::null_mut();
                    let status = create(
                        self.adapter.as_raw(),
                        D3D_DRIVER_TYPE_UNKNOWN,
                        Default::default(),
                        flags,
                        ptr::null(),
                        0,
                        D3D11_SDK_VERSION,
                        &mut raw,
                        ptr::null_mut(),
                        ptr::null_mut(),
                    );
                    (status.is_ok() && !raw.is_null()).then(|| ID3D11Device::from_raw(raw))
                })?
        };
        Some(Device {
            interface,
            _runtime: runtime,
        })
    }

    pub(super) fn append(
        &self,
        output: &IDXGIOutput,
        extended: Option<&IDXGIOutput6>,
        display: Display<'_>,
        line: &mut String,
    ) {
        // The desktop signal query already acquired Output6 on modern systems.
        // Its inherited interfaces cover all three overlay queries.
        if let Some(o) = extended {
            self.append_formats(o, Some(o), display, line);
        } else if let Ok(o) = output.cast::<IDXGIOutput4>() {
            self.append_formats(&o, Some(&o), display, line);
        } else if let Ok(o) = output.cast::<IDXGIOutput3>() {
            self.append_formats(&o, None, display, line);
        } else {
            let support = match output.cast::<IDXGIOutput2>() {
                Ok(o) if unsafe { o.SupportsOverlays() }.as_bool() => "yes",
                Ok(_) => "no",
                Err(_) => "unknown",
            };
            let _ = write!(
                line,
                "\r\n    DXGI primary-adapter overlay check • {support} • format queries unavailable"
            );
        }
    }

    fn append_formats(
        &self,
        output: &IDXGIOutput3,
        color_output: Option<&IDXGIOutput4>,
        display: Display<'_>,
        line: &mut String,
    ) {
        let Display {
            adapter,
            name,
            signal,
            source,
            composition,
            requesting,
        } = display;
        let supported = unsafe { output.SupportsOverlays() }.as_bool();
        // The DXGI boolean is specific to the primary adapter. Query the
        // desktop source limits independently using the confirmed GDI name.
        // The basic DXGI output descriptor also provides that name.
        let planes = planes::limits(adapter, name, source);
        let key = signal.and_then(|desc| {
            (!desc.Monitor.0.is_null()).then_some(OutputKey {
                adapter,
                monitor: desc.Monitor.0 as usize,
                bounds: desc.DesktopCoordinates,
                rotation: desc.Rotation,
                bits: desc.BitsPerColor,
                space: desc.ColorSpace,
                source,
                planes,
                composition,
            })
        });
        let skip = planes::format_probe_skip(planes, supported, requesting);
        let cached = key.and_then(|key| recent(key, skip.is_none()));
        let support = if supported { "yes" } else { "no" };
        let _ = write!(
            line,
            "\r\n    DXGI primary-adapter overlay check • {support}"
        );
        if let Some(limits) = planes {
            if source.is_some_and(|source| source.adapter != adapter) {
                line.push_str("\r\n    Desktop source plane limits queried on a different adapter than the DXGI output");
            }
            limits.append(line);
        } else {
            line.push_str("\r\n    Desktop source plane limits unavailable");
        }
        if let Some(reason) = skip {
            let _ = write!(line, "\r\n    Format probes skipped • {reason}");
            return;
        }
        line.push_str("\r\n    Windowed overlay formats • WebView2 presentation mode unknown");
        let limited = (
            "SDR BT.709 limited",
            DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
        );
        let nv12 = [
            limited,
            ("SDR BT.709 full", DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709),
            (
                "SDR BT.601 limited",
                DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601,
            ),
        ];
        let p010 = [
            (
                "PQ BT.2020 left",
                DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020,
            ),
            (
                "PQ BT.2020 top-left",
                DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_TOPLEFT_P2020,
            ),
            (
                "HLG BT.2020",
                DXGI_COLOR_SPACE_YCBCR_STUDIO_GHLG_TOPLEFT_P2020,
            ),
            limited,
        ];
        let bgra = [("SDR BT.709", DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709)];
        let rgb10 = [("PQ BT.2020", DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020)];
        let formats = [
            ("NV12", Yuv, DXGI_FORMAT_NV12, nv12.as_slice()),
            ("P010", Yuv, DXGI_FORMAT_P010, p010.as_slice()),
            (
                "YUY2",
                Yuv,
                DXGI_FORMAT_YUY2,
                std::slice::from_ref(&limited),
            ),
            ("BGRA8", Rgb, DXGI_FORMAT_B8G8R8A8_UNORM, bgra.as_slice()),
            (
                "RGB10A2",
                Rgb,
                DXGI_FORMAT_R10G10B10A2_UNORM,
                rgb10.as_slice(),
            ),
        ];
        let capabilities = if let Some(sample) = cached {
            let age = sample.time.elapsed().as_secs();
            let _ = write!(line, " • formats sampled {age} s ago");
            sample.formats
        } else {
            let Some(device) = self.device.get_or_init(|| self.create_device()) else {
                line.push_str(" • D3D11 device unavailable");
                return;
            };
            let device = &device.interface;
            let mut complete = true;
            let results = formats.map(|(_, family, format, spaces)| {
                // The cache key includes the live plane counts. A newly
                // available family always gets fresh format and color queries.
                if !family.allows_probe(planes) {
                    return Support::default();
                }
                let result = check_format(output, color_output, device, format, spaces);
                complete &= result.complete(spaces.len());
                result
            });
            if let Some(key) = key.filter(|_| complete) {
                remember(Sample {
                    key,
                    time: Instant::now(),
                    formats: results,
                });
            }
            results
        };
        for ((name, family, _, spaces), result) in formats.into_iter().zip(capabilities) {
            let _ = write!(line, "\r\n      {name} • ");
            if !family.allows_probe(planes) {
                let _ = write!(
                    line,
                    "skipped • no {} overlay plane alongside the desktop primary",
                    family.name()
                );
                continue;
            }
            let Some(flags) = result.modes else {
                line.push_str("unavailable");
                continue;
            };
            match (
                flags & DXGI_OVERLAY_SUPPORT_FLAG_DIRECT.0 as u32 != 0,
                flags & DXGI_OVERLAY_SUPPORT_FLAG_SCALING.0 as u32 != 0,
            ) {
                (true, true) => line.push_str("direct and scaled"),
                (true, false) => line.push_str("direct"),
                (false, true) => line.push_str("scaled"),
                (false, false) => {
                    line.push_str("none reported");
                    continue;
                }
            }
            if color_output.is_none() {
                line.push_str(" • color queries unavailable");
                continue;
            }
            for (index, &(label, _)) in spaces.iter().enumerate() {
                let color = match result.colors[index] {
                    Some(true) => "yes",
                    Some(false) => "no",
                    None => "unknown",
                };
                if index > 0 {
                    line.push_str("\r\n        ");
                }
                let _ = write!(line, " • {label} support {color}");
            }
        }
    }
}
