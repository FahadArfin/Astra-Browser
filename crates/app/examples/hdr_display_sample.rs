use serde_json::{json, Value};
use std::{error::Error, ffi::c_void, time::Instant};
use windows::{
    core::{Interface, Result as WinResult},
    Win32::{
        Foundation::{HMODULE, HWND, POINT, RECT},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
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

fn main() {
    match run() {
        Ok(result) => println!("{result}"),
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
        return Err("Expected --list or parent HWND, render HWND and parent PID".into());
    };
    let root = HWND(root.parse::<usize>()? as *mut c_void);
    let renderer = HWND(renderer.parse::<usize>()? as *mut c_void);
    let pid = pid.parse::<u32>()?;
    let bounds = window_bounds(root, renderer, pid)?;
    let monitor = unsafe { MonitorFromWindow(renderer, MONITOR_DEFAULTTONULL) };
    let output = outputs
        .iter()
        .find(|output| output.desc.Monitor == monitor)
        .ok_or("No matching DXGI output")?;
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
    if unsafe { output.output.cast::<IDXGIOutput6>()?.GetDesc1()? }.ColorSpace
        != output.desc.ColorSpace
    {
        return Err("Output color space changed while sampling".into());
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
    output: IDXGIOutput,
    desc: DXGI_OUTPUT_DESC1,
}

fn outputs(factory: &IDXGIFactory1) -> WinResult<Vec<Output>> {
    let mut found = Vec::new();
    for adapter_index in 0..32 {
        let adapter = match unsafe { factory.EnumAdapters1(adapter_index) } {
            Ok(adapter) => adapter,
            Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(error) => return Err(error),
        };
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
        let mode = match desc.ColorSpace {
            DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 => "hdr",
            DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709 | DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P2020 => {
                "sdr"
            }
            _ => "unavailable",
        };
        let name_end = desc.DeviceName.iter().position(|&c| c == 0).unwrap_or(32);
        json!({
            "output": String::from_utf16_lossy(&desc.DeviceName[..name_end]),
            "desktop_mode": mode,
            "desktop_color_space": desc.ColorSpace.0,
            "desktop_rect": [bounds.left, bounds.top, bounds.right, bounds.bottom],
            "bits_per_color": desc.BitsPerColor,
        })
    }

    fn sample(&self, root: HWND, bounds: RECT) -> ProbeResult<(&'static str, [[f32; 3]; 5])> {
        let (mut device, mut context) = (None, None);
        // SAFETY: Use the adapter attached to the target monitor. Interfaces are
        // kept on this thread and no desktop pixels are written to a file.
        unsafe {
            D3D11CreateDevice(
                &self.adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
        }
        let device = device.ok_or("D3D11 device unavailable")?;
        let context = context.ok_or("D3D11 context unavailable")?;
        let hdr = self.desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
        let format = if hdr {
            DXGI_FORMAT_R16G16B16A16_FLOAT
        } else {
            DXGI_FORMAT_B8G8R8A8_UNORM
        };
        let output = self.output.cast::<IDXGIOutput5>()?;
        // BGRA is the required fallback for DuplicateOutput1. Reject it below
        // for HDR measurements, since it cannot retain over-range values.
        let formats = [format, DXGI_FORMAT_B8G8R8A8_UNORM];
        let available = &formats[..if hdr { 2 } else { 1 }];
        let duplication = unsafe { output.DuplicateOutput1(&device, 0, available)? };
        if unsafe { duplication.GetDesc() }.Rotation != DXGI_MODE_ROTATION_IDENTITY {
            return Err("Rotated outputs are unsupported by this pixel probe".into());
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
    ) -> ProbeResult<[[f32; 3]; 5]> {
        let frame = frame.cast::<ID3D11Texture2D>()?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { frame.GetDesc(&mut desc) };
        if desc.Format != format {
            return Err("Capture did not retain the requested desktop format".into());
        }
        let desktop = self.desc.DesktopCoordinates;
        if desc.Width != desktop.right.abs_diff(desktop.left)
            || desc.Height != desktop.bottom.abs_diff(desktop.top)
        {
            return Err("Desktop texture dimensions differ from the target output".into());
        }

        const PATCH: u32 = 5;
        let desc = D3D11_TEXTURE2D_DESC {
            Width: PATCH * 5,
            Height: PATCH,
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
        let staging = staging.ok_or("D3D11 staging texture unavailable")?;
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
            let left = (x - desktop.left) as u32 - PATCH / 2;
            let top = (y - desktop.top) as u32 - PATCH / 2;
            let source = D3D11_BOX {
                left,
                top,
                front: 0,
                right: left + PATCH,
                bottom: top + PATCH,
                back: 1,
            };
            unsafe {
                context.CopySubresourceRegion(
                    &staging,
                    0,
                    index as u32 * PATCH,
                    0,
                    0,
                    &frame,
                    0,
                    Some(&source),
                );
            }
        }

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe { context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))? };
        let samples = read_medians(mapped, PATCH as usize, format);
        unsafe { context.Unmap(&staging, 0) };
        samples
    }
}

fn read_medians(
    mapped: D3D11_MAPPED_SUBRESOURCE,
    patch: usize,
    format: DXGI_FORMAT,
) -> ProbeResult<[[f32; 3]; 5]> {
    let fp16 = format == DXGI_FORMAT_R16G16B16A16_FLOAT;
    let stride = if fp16 { 8 } else { 4 };
    let row_pitch = mapped.RowPitch as usize;
    if mapped.pData.is_null() || row_pitch < patch * 5 * stride {
        return Err("Invalid D3D11 staging texture mapping".into());
    }
    let mut result = [[0.0; 3]; 5];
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
