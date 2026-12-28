//! Per-output overlay capabilities. WebView2 and Windows select the actual presentation path.
use std::{
    cell::OnceCell,
    fmt::Write,
    sync::Mutex,
    time::{Duration, Instant},
};
use windows::Win32::Foundation::{LUID, RECT};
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
}

#[derive(Clone, Copy, Default)]
struct Support {
    modes: Option<u32>,
    colors: [Option<bool>; 3],
}

#[derive(Clone, Copy)]
struct Sample {
    key: OutputKey,
    time: Instant,
    formats: [Support; 5],
}

const REUSE: Duration = Duration::from_secs(30);
static RECENT: Mutex<[Option<Sample>; 8]> = Mutex::new([None; 8]);

fn recent(key: OutputKey, supported: bool) -> Option<Sample> {
    let mut cache = RECENT.lock().ok()?;
    let slot = cache.iter_mut().find(|slot| {
        slot.is_some_and(|s| s.key.adapter == key.adapter && s.key.monitor == key.monitor)
    })?;
    if !supported || slot.is_some_and(|s| s.key != key || s.time.elapsed() >= REUSE) {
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

    pub(super) fn append(
        &self,
        output: &IDXGIOutput,
        extended: Option<&IDXGIOutput6>,
        signal: Option<(LUID, &DXGI_OUTPUT_DESC1)>,
        line: &mut String,
    ) {
        // The desktop signal query already acquired Output6 on modern systems.
        // Its inherited interfaces cover all three overlay queries.
        if let Some(o) = extended {
            let key = signal.and_then(|(adapter, desc)| {
                (!desc.Monitor.0.is_null()).then_some(OutputKey {
                    adapter,
                    monitor: desc.Monitor.0 as usize,
                    bounds: desc.DesktopCoordinates,
                    rotation: desc.Rotation,
                    bits: desc.BitsPerColor,
                    space: desc.ColorSpace,
                })
            });
            self.append_formats(o, Some(o), key, line);
        } else if let Ok(o) = output.cast::<IDXGIOutput4>() {
            self.append_formats(&o, Some(&o), None, line);
        } else if let Ok(o) = output.cast::<IDXGIOutput3>() {
            self.append_formats(&o, None, None, line);
        } else {
            let support = match output.cast::<IDXGIOutput2>() {
                Ok(o) if unsafe { o.SupportsOverlays() }.as_bool() => "yes",
                Ok(_) => "no",
                Err(_) => "unknown",
            };
            let _ = write!(
                line,
                "\r\n    Overlay support {support} • format queries unavailable"
            );
        }
    }

    fn append_formats(
        &self,
        output: &IDXGIOutput3,
        color_output: Option<&IDXGIOutput4>,
        key: Option<OutputKey>,
        line: &mut String,
    ) {
        let supported = unsafe { output.SupportsOverlays() }.as_bool();
        let cached = key.and_then(|key| recent(key, supported));
        if !supported {
            line.push_str("\r\n    Overlay support no");
            return;
        }
        line.push_str(
            "\r\n    Overlay support yes\r\n    Video overlay capability • actual use unknown",
        );
        let limited = (
            "SDR BT.709 limited",
            DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
        );
        let nv12 = [
            limited,
            ("SDR BT.709 full", DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709),
        ];
        let p010 = [
            ("PQ BT.2020", DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020),
            (
                "HLG BT.2020",
                DXGI_COLOR_SPACE_YCBCR_STUDIO_GHLG_TOPLEFT_P2020,
            ),
            limited,
        ];
        let bgra = [("SDR BT.709", DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709)];
        let rgb10 = [("PQ BT.2020", DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020)];
        let formats = [
            ("NV12", DXGI_FORMAT_NV12, nv12.as_slice()),
            ("P010", DXGI_FORMAT_P010, p010.as_slice()),
            ("YUY2", DXGI_FORMAT_YUY2, std::slice::from_ref(&limited)),
            ("BGRA8", DXGI_FORMAT_B8G8R8A8_UNORM, bgra.as_slice()),
            ("RGB10A2", DXGI_FORMAT_R10G10B10A2_UNORM, rgb10.as_slice()),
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
            let mut complete = true;
            let results = formats.map(|(_, format, spaces)| {
                let modes = unsafe { output.CheckOverlaySupport(format, device) }.ok();
                complete &= modes.is_some();
                let mut result = Support {
                    modes,
                    ..Default::default()
                };
                let mask = (DXGI_OVERLAY_SUPPORT_FLAG_DIRECT.0
                    | DXGI_OVERLAY_SUPPORT_FLAG_SCALING.0) as u32;
                if let Some(colors) =
                    color_output.filter(|_| modes.is_some_and(|flags| flags & mask != 0))
                {
                    let present = DXGI_OVERLAY_COLOR_SPACE_SUPPORT_FLAG_PRESENT.0 as u32;
                    for (answer, &(_, space)) in result.colors.iter_mut().zip(spaces) {
                        *answer =
                            unsafe { colors.CheckOverlayColorSpaceSupport(format, space, device) }
                                .ok()
                                .map(|flags| flags & present != 0);
                        complete &= answer.is_some();
                    }
                }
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
        for ((name, _, spaces), result) in formats.into_iter().zip(capabilities) {
            let _ = write!(line, "\r\n      {name} • ");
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
