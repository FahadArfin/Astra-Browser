use serde_json::{json, Value};
use std::{error::Error, ffi::c_void, time::Instant};
use windows::{
    core::{Interface, Result as WinResult},
    Win32::{
        Foundation::{HMODULE, HWND, LUID, POINT, RECT},
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_UNKNOWN, D3D_DRIVER_TYPE_WARP},
            Direct3D11::*,
            Dxgi::{Common::*, *},
            Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONULL},
        },
        UI::{
            HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2},
            WindowsAndMessaging::{
                GetAncestor, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId,
                IsWindowVisible, WindowFromPoint, GA_ROOT,
            },
        },
    },
};

type ProbeResult<T> = Result<T, Box<dyn Error>>;
type PatchSamples = [[f32; 3]; PATCH_COUNT];

const PATCH_SIDE: u32 = 5;
const PATCH_COUNT: usize = 5;

fn main() {
    match run() {
        Ok(result) => {
            println!("{result}");
            if result.get("status").and_then(Value::as_str) == Some("failed") {
                std::process::exit(1);
            }
        }
        Err(error) => {
            println!(
                "{}",
                json!({"status": "unavailable", "reason": error.to_string()})
            );
            std::process::exit(1);
        }
    }
}

fn run() -> ProbeResult<Value> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if args.as_slice() == ["--offscreen-control"] {
        return offscreen_control();
    }

    // Physical coordinates are required for mixed-DPI desktops.
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)? };
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
    let outputs = outputs(&factory)?;
    if args.as_slice() == ["--list"] {
        return Ok(json!(outputs
            .iter()
            .map(Output::describe)
            .collect::<Vec<_>>()));
    }

    let [root, renderer, pid] = args.as_slice() else {
        return Err(
            "Expected --list, --offscreen-control or parent HWND, render HWND and parent PID"
                .into(),
        );
    };
    let root = HWND(root.parse::<usize>()? as *mut c_void);
    let renderer = HWND(renderer.parse::<usize>()? as *mut c_void);
    let pid = pid.parse::<u32>()?;
    let bounds = window_bounds(root, renderer, pid)?;
    let monitor = unsafe { MonitorFromWindow(renderer, MONITOR_DEFAULTTONULL) };
    let mut matching = outputs
        .iter()
        .filter(|output| output.desc.Monitor == monitor);
    let output = matching.next().ok_or("No matching DXGI output")?;
    if matching.next().is_some() {
        return Err("Multiple DXGI outputs match the playback fixture".into());
    }
    let desktop = output.desc.DesktopCoordinates;
    if bounds.left < desktop.left
        || bounds.top < desktop.top
        || bounds.right > desktop.right
        || bounds.bottom > desktop.bottom
    {
        return Err("The playback fixture spans or extends past its output".into());
    }
    let mut report = output.describe();
    let captured = output.sample(root, bounds)?;
    if !unsafe { factory.IsCurrent() }.as_bool() || window_bounds(root, renderer, pid)? != bounds {
        return Err("Window geometry or desktop configuration changed while sampling".into());
    }
    let current = unsafe { output.output.cast::<IDXGIOutput6>()?.GetDesc1()? };
    if !same_output(&output.desc, &current)
        || unsafe { MonitorFromWindow(renderer, MONITOR_DEFAULTTONULL) } != monitor
    {
        return Err("Output identity or color mode changed while sampling".into());
    }
    report["capture_format"] = json!(captured.0);
    report["samples"] = json!(captured.1);
    report["status"] = json!("sampled");
    Ok(report)
}

fn window_bounds(root: HWND, renderer: HWND, expected_pid: u32) -> ProbeResult<RECT> {
    let mut pid = 0;
    let mut bounds = RECT::default();
    unsafe {
        GetWindowThreadProcessId(root, Some(&mut pid));
        if pid == 0
            || pid != expected_pid
            || GetForegroundWindow() != root
            || GetAncestor(renderer, GA_ROOT) != root
            || !IsWindowVisible(renderer).as_bool()
        {
            return Err(
                "The fixture render widget is not in the expected foreground window".into(),
            );
        }
        GetWindowRect(renderer, &mut bounds)?;
    }
    if bounds.right - bounds.left < 256 || bounds.bottom - bounds.top < 200 {
        return Err("Fixture render widget is too small".into());
    }
    Ok(bounds)
}

struct Output {
    adapter: IDXGIAdapter1,
    adapter_luid: LUID,
    output: IDXGIOutput,
    desc: DXGI_OUTPUT_DESC1,
}

fn same_output(before: &DXGI_OUTPUT_DESC1, current: &DXGI_OUTPUT_DESC1) -> bool {
    current.AttachedToDesktop.as_bool()
        && current.Monitor == before.Monitor
        && current.DeviceName == before.DeviceName
        && current.DesktopCoordinates == before.DesktopCoordinates
        && current.Rotation == before.Rotation
        && current.ColorSpace == before.ColorSpace
        && current.BitsPerColor == before.BitsPerColor
}

fn capture_mode(space: DXGI_COLOR_SPACE_TYPE) -> Option<(&'static str, DXGI_FORMAT)> {
    match space {
        DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 => Some(("hdr", DXGI_FORMAT_R16G16B16A16_FLOAT)),
        DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709 | DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P2020 => {
            Some(("sdr", DXGI_FORMAT_B8G8R8A8_UNORM))
        }
        _ => None,
    }
}

fn outputs(factory: &IDXGIFactory1) -> WinResult<Vec<Output>> {
    let mut found = Vec::new();
    for adapter_index in 0..32 {
        let adapter = match unsafe { factory.EnumAdapters1(adapter_index) } {
            Ok(adapter) => adapter,
            Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(error) => return Err(error),
        };
        let adapter_luid = unsafe { adapter.GetDesc1()? }.AdapterLuid;
        for output_index in 0..32 {
            let output = match unsafe { adapter.EnumOutputs(output_index) } {
                Ok(output) => output,
                Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(error) => return Err(error),
            };
            if let Ok(desc) = unsafe { output.cast::<IDXGIOutput6>().and_then(|v| v.GetDesc1()) } {
                if desc.AttachedToDesktop.as_bool() {
                    found.push(Output {
                        adapter: adapter.clone(),
                        adapter_luid,
                        output,
                        desc,
                    });
                }
            }
        }
    }
    Ok(found)
}

impl Output {
    fn describe(&self) -> Value {
        let desc = &self.desc;
        let bounds = desc.DesktopCoordinates;
        let mode = capture_mode(desc.ColorSpace).map_or("unavailable", |(mode, _)| mode);
        let name_end = desc.DeviceName.iter().position(|&c| c == 0).unwrap_or(32);
        json!({
            "output": String::from_utf16_lossy(&desc.DeviceName[..name_end]),
            "adapter_luid": [self.adapter_luid.HighPart, self.adapter_luid.LowPart],
            "desktop_mode": mode,
            "desktop_color_space": desc.ColorSpace.0,
            "rotation": desc.Rotation.0,
            "desktop_rect": [bounds.left, bounds.top, bounds.right, bounds.bottom],
            "bits_per_color": desc.BitsPerColor,
        })
    }

    fn sample(&self, root: HWND, bounds: RECT) -> ProbeResult<(&'static str, PatchSamples)> {
        let (mode, format) = capture_mode(self.desc.ColorSpace)
            .ok_or("Desktop color space has no qualified capture format")?;
        let hdr = mode == "hdr";
        let (device, context) = d3d11_device(&self.adapter, D3D_DRIVER_TYPE_UNKNOWN)?;
        let output = self.output.cast::<IDXGIOutput5>()?;
        // BGRA is the required fallback for DuplicateOutput1. Reject it below
        // for HDR measurements, since it cannot retain over-range values.
        let formats = [format, DXGI_FORMAT_B8G8R8A8_UNORM];
        let available = &formats[..if hdr { 2 } else { 1 }];
        let duplication = unsafe { output.DuplicateOutput1(&device, 0, available)? };
        if unsafe { duplication.GetDesc() }.Rotation != self.desc.Rotation {
            return Err("Desktop duplication rotation differs from the target output".into());
        }
        let (mut info, mut frame) = (DXGI_OUTDUPL_FRAME_INFO::default(), None);
        let started = Instant::now();
        let frame = loop {
            unsafe { duplication.AcquireNextFrame(275, &mut info, &mut frame)? };
            if info.LastPresentTime != 0 && !info.ProtectedContentMaskedOut.as_bool() {
                break frame.ok_or("Desktop frame unavailable")?;
            }
            frame = None;
            unsafe { duplication.ReleaseFrame()? };
            if started.elapsed().as_millis() > 450 {
                return Err("No fresh unmasked desktop frame".into());
            }
        };
        let samples = self.read_patches(&device, &context, frame, format, root, bounds);
        let released = unsafe { duplication.ReleaseFrame() };
        let samples = samples?;
        released?;
        let name = if hdr { "scRGB-fp16" } else { "sRGB-bgra8" };
        Ok((name, samples))
    }

    fn read_patches(
        &self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        frame: IDXGIResource,
        format: DXGI_FORMAT,
        root: HWND,
        bounds: RECT,
    ) -> ProbeResult<PatchSamples> {
        let frame = frame.cast::<ID3D11Texture2D>()?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { frame.GetDesc(&mut desc) };
        if desc.Format != format {
            return Err("Capture did not retain the requested desktop format".into());
        }
        let desktop = self.desc.DesktopCoordinates;
        let desktop_size = [
            desktop.right.abs_diff(desktop.left),
            desktop.bottom.abs_diff(desktop.top),
        ];
        let texture_size = match self.desc.Rotation {
            DXGI_MODE_ROTATION_ROTATE90 | DXGI_MODE_ROTATION_ROTATE270 => {
                [desktop_size[1], desktop_size[0]]
            }
            _ => desktop_size,
        };
        if [desc.Width, desc.Height] != texture_size {
            return Err("Desktop texture dimensions differ from the target output".into());
        }

        let staging = staging_texture(device, format)?;
        // The fixture lays out three columns of video in its top 75%, followed
        // by black and white CSS references. Copy a tiny patch at each center.
        let width = bounds.right - bounds.left;
        let height = bounds.bottom - bounds.top;
        let rows = [(4, 9), (12, 9), (20, 9), (6, 21), (18, 21)];
        for (index, (x_num, y_num)) in rows.into_iter().enumerate() {
            let x = bounds.left + width * x_num / 24;
            let y = bounds.top + height * y_num / 24;
            if unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) } != root {
                return Err("A fixture sample point is obscured".into());
            }
            let [x, y] = desktop_to_texture(
                self.desc.Rotation,
                desktop_size,
                [(x - desktop.left) as u32, (y - desktop.top) as u32],
            )
            .ok_or("Fixture sample point could not be mapped to the desktop texture")?;
            // Rotation leaves the square patch's RGB medians unchanged.
            let radius = PATCH_SIDE / 2;
            if x < radius || y < radius || x + radius >= desc.Width || y + radius >= desc.Height {
                return Err("Fixture sample patch extends past the desktop texture".into());
            }
            copy_patch(context, &frame, &staging, index, x - radius, y - radius);
        }

        read_staged_patches(context, &staging, format)
    }
}

// DXGI supplies a texture in the unrotated orientation. Undo the monitor's
// clockwise rotation to locate a physical desktop pixel in that texture.
fn desktop_to_texture(
    rotation: DXGI_MODE_ROTATION,
    [width, height]: [u32; 2],
    [x, y]: [u32; 2],
) -> Option<[u32; 2]> {
    if x >= width || y >= height {
        return None;
    }
    match rotation {
        DXGI_MODE_ROTATION_IDENTITY => Some([x, y]),
        DXGI_MODE_ROTATION_ROTATE90 => Some([y, width - 1 - x]),
        DXGI_MODE_ROTATION_ROTATE180 => Some([width - 1 - x, height - 1 - y]),
        DXGI_MODE_ROTATION_ROTATE270 => Some([height - 1 - y, x]),
        _ => None,
    }
}

fn d3d11_device(
    adapter: impl windows::core::Param<IDXGIAdapter>,
    driver: D3D_DRIVER_TYPE,
) -> ProbeResult<(ID3D11Device, ID3D11DeviceContext)> {
    let (mut device, mut context) = (None, None);
    unsafe {
        D3D11CreateDevice(
            adapter,
            driver,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
    }
    Ok((
        device.ok_or("D3D11 device unavailable")?,
        context.ok_or("D3D11 context unavailable")?,
    ))
}

fn staging_texture(device: &ID3D11Device, format: DXGI_FORMAT) -> ProbeResult<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: PATCH_SIDE * PATCH_COUNT as u32,
        Height: PATCH_SIDE,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        ..Default::default()
    };
    let mut staging = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut staging))? };
    Ok(staging.ok_or("D3D11 staging texture unavailable")?)
}

fn copy_patch(
    context: &ID3D11DeviceContext,
    texture: &ID3D11Texture2D,
    staging: &ID3D11Texture2D,
    index: usize,
    left: u32,
    top: u32,
) {
    let source = D3D11_BOX {
        left,
        top,
        front: 0,
        right: left + PATCH_SIDE,
        bottom: top + PATCH_SIDE,
        back: 1,
    };
    unsafe {
        context.CopySubresourceRegion(
            staging,
            0,
            index as u32 * PATCH_SIDE,
            0,
            0,
            texture,
            0,
            Some(&source),
        );
    }
}

fn read_staged_patches(
    context: &ID3D11DeviceContext,
    staging: &ID3D11Texture2D,
    format: DXGI_FORMAT,
) -> ProbeResult<PatchSamples> {
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe { context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))? };
    let samples = read_medians(mapped, format);
    unsafe { context.Unmap(staging, 0) };
    samples
}

fn offscreen_control() -> ProbeResult<Value> {
    // Compare the live probe's two numeric formats through its real D3D11
    // copy and readback. Nothing is attached to a window or output.
    const INPUT_RGB: PatchSamples = [
        [0.0, 0.0, 0.0],
        [0.25, 0.5, 0.75],
        [2.0, 5.0, 7.5],
        [-0.25, 0.5, 1.25],
        [1.0, 1.0, 1.0],
    ];
    // BGRA8 receives the same numeric clear inputs. Its UNORM values clip to
    // [0, 1], and the sampler decodes the remaining values as sRGB.
    const EXPECTED_SDR: PatchSamples = [
        [0.0, 0.0, 0.0],
        [0.050876, 0.214041, 0.522522],
        [1.0, 1.0, 1.0],
        [0.0, 0.214041, 1.0],
        [1.0, 1.0, 1.0],
    ];
    let (device, context) = d3d11_device(None::<&IDXGIAdapter>, D3D_DRIVER_TYPE_WARP)?;
    let fp16 =
        render_control_patches(&device, &context, DXGI_FORMAT_R16G16B16A16_FLOAT, INPUT_RGB)?;
    let bgra8 = render_control_patches(&device, &context, DXGI_FORMAT_B8G8R8A8_UNORM, INPUT_RGB)?;
    let matches = |observed: PatchSamples, expected: PatchSamples, tolerance: f32| {
        observed
            .into_iter()
            .flatten()
            .zip(expected.into_iter().flatten())
            .all(|(value, reference)| (value - reference).abs() <= tolerance)
    };
    // The chosen FP16 inputs are exact. BGRA8 allows 8-bit quantization.
    let passed = matches(fp16, INPUT_RGB, 0.0) && matches(bgra8, EXPECTED_SDR, 0.01);
    Ok(json!({
        "status": if passed { "passed" } else { "failed" },
        "scope": "D3D11 WARP offscreen render target and probe readback",
        "desktop_composition": "unmeasured",
        "physical_display_output": "unmeasured",
        "webview2_playback": "unmeasured",
        "inputs": INPUT_RGB,
        "fp16_linear_rgb": fp16,
        "bgra8_linear_rgb": bgra8,
    }))
}

fn render_control_patches(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    format: DXGI_FORMAT,
    inputs: PatchSamples,
) -> ProbeResult<PatchSamples> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: PATCH_SIDE,
        Height: PATCH_SIDE,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
        ..Default::default()
    };
    let mut texture = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture))? };
    let texture = texture.ok_or("D3D11 offscreen render target unavailable")?;
    let mut view = None;
    unsafe { device.CreateRenderTargetView(&texture, None, Some(&mut view))? };
    let view = view.ok_or("D3D11 offscreen render target view unavailable")?;
    let staging = staging_texture(device, format)?;
    for (index, [r, g, b]) in inputs.into_iter().enumerate() {
        unsafe { context.ClearRenderTargetView(&view, &[r, g, b, 1.0]) };
        copy_patch(context, &texture, &staging, index, 0, 0);
    }
    read_staged_patches(context, &staging, format)
}

fn read_medians(
    mapped: D3D11_MAPPED_SUBRESOURCE,
    format: DXGI_FORMAT,
) -> ProbeResult<PatchSamples> {
    let patch = PATCH_SIDE as usize;
    let fp16 = format == DXGI_FORMAT_R16G16B16A16_FLOAT;
    let stride = if fp16 { 8 } else { 4 };
    let row_pitch = mapped.RowPitch as usize;
    if mapped.pData.is_null() || row_pitch < patch * PATCH_COUNT * stride {
        return Err("Invalid D3D11 staging texture mapping".into());
    }
    let mut result = [[0.0; 3]; PATCH_COUNT];
    for (index, channels) in result.iter_mut().enumerate() {
        let mut patch_channels = [[0.0; 25]; 3];
        for y in 0..patch {
            let offset = row_pitch * y + index * patch * stride;
            // SAFETY: This row is part of a live staging map of exactly five
            // patches. Only the sampled texels of this row are accessed.
            let row = unsafe {
                std::slice::from_raw_parts(mapped.pData.cast::<u8>().add(offset), patch * stride)
            };
            for (x, pixel) in row.chunks_exact(stride).enumerate() {
                for (channel, values) in patch_channels.iter_mut().enumerate() {
                    values[y * patch + x] = if fp16 {
                        half(u16::from_le_bytes([
                            pixel[channel * 2],
                            pixel[channel * 2 + 1],
                        ]))
                    } else {
                        let v = f32::from(pixel[2 - channel]) / 255.0;
                        if v <= 0.04045 {
                            v / 12.92
                        } else {
                            ((v + 0.055) / 1.055).powf(2.4)
                        }
                    };
                }
            }
        }
        for (value, mut pixels) in channels.iter_mut().zip(patch_channels) {
            if !pixels.iter().all(|v| v.is_finite()) {
                return Err("Capture returned a non-finite pixel".into());
            }
            pixels.sort_unstable_by(f32::total_cmp);
            *value = pixels[12];
        }
    }
    Ok(result)
}

fn half(bits: u16) -> f32 {
    let sign = if bits & 0x8000 == 0 { 1.0 } else { -1.0 };
    let exponent = i32::from((bits >> 10) & 0x1f);
    let fraction = f32::from(bits & 0x03ff) / 1024.0;
    match exponent {
        0 => sign * fraction * 2.0_f32.powi(-14),
        31 if fraction == 0.0 => sign * f32::INFINITY,
        31 => f32::NAN,
        _ => sign * (1.0 + fraction) * 2.0_f32.powi(exponent - 15),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_rotated_desktop_patch_centers_to_unrotated_texture() {
        let size = [768, 1024];
        let point = [80, 160];
        for (rotation, expected) in [
            (DXGI_MODE_ROTATION_IDENTITY, [80, 160]),
            (DXGI_MODE_ROTATION_ROTATE90, [160, 687]),
            (DXGI_MODE_ROTATION_ROTATE180, [687, 863]),
            (DXGI_MODE_ROTATION_ROTATE270, [863, 80]),
        ] {
            assert_eq!(desktop_to_texture(rotation, size, point), Some(expected));
            assert_eq!(desktop_to_texture(rotation, size, [768, 160]), None);
        }
        assert_eq!(
            desktop_to_texture(DXGI_MODE_ROTATION_UNSPECIFIED, size, point),
            None
        );
    }
}
