//! A single DXGI snapshot on request. Overlay queries use a temporary D3D11 device.
mod overlays;

use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller;
use windows::{
    core::Interface,
    Win32::{
        Foundation::LUID,
        Graphics::{
            Dxgi::{Common::*, *},
            Gdi::HMONITOR,
        },
    },
};
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Gdi::{
        ClientToScreen, GetMonitorInfoW, MonitorFromRect, MonitorFromWindow,
        HMONITOR as MonitorHandle, MONITORINFOEXW, MONITOR_DEFAULTTONULL,
    },
    UI::WindowsAndMessaging::{GetAncestor, GetClientRect, IsIconic, IsWindowVisible, GA_ROOT},
};

mod d3d12;
mod hdr;

const MIB: u64 = 1024 * 1024;

#[derive(PartialEq, Eq)]
pub(super) struct WindowOutput {
    monitor: usize,
    device_name: [u16; 32],
}

impl WindowOutput {
    pub(super) fn capture(hwnd: HWND) -> Option<Self> {
        // Select the monitor intersecting most of the invoking browser window.
        // Keep only its identity across the worker boundary.
        Self::from_monitor(
            unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) },
            None,
        )
    }

    fn from_monitor(monitor: MonitorHandle, pane: Option<RECT>) -> Option<Self> {
        if monitor.is_null() {
            return None;
        }
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(monitor, std::ptr::from_mut(&mut info).cast()) } == 0
            || info.szDevice[0] == 0
        {
            return None;
        }
        let bounds = info.monitorInfo.rcMonitor;
        if pane.is_some_and(|pane| {
            pane.left < bounds.left
                || pane.top < bounds.top
                || pane.right > bounds.right
                || pane.bottom > bounds.bottom
        }) {
            return None;
        }
        Some(Self {
            monitor: monitor as usize,
            device_name: info.szDevice,
        })
    }

    fn matches(&self, monitor: HMONITOR, name: &[u16]) -> bool {
        // Check both identities to guard against a changing display topology.
        self.monitor == monitor.0 as usize
            && hdr::without_nul(&self.device_name) == hdr::without_nul(name)
    }

    fn desktop_color(
        &self,
        factory: &IDXGIFactory1,
    ) -> Option<(LUID, IDXGIOutput6, DXGI_OUTPUT_DESC1)> {
        let mut matched = None;
        for index in 0.. {
            let adapter = match unsafe { factory.EnumAdapters1(index) } {
                Ok(adapter) => adapter,
                Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(_) => return None,
            };
            for index in 0.. {
                let output = match unsafe { adapter.EnumOutputs(index) } {
                    Ok(output) => output,
                    Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
                    Err(_) => return None,
                };
                let desc = unsafe { output.GetDesc().ok()? };
                if !desc.AttachedToDesktop.as_bool()
                    || !self.matches(desc.Monitor, &desc.DeviceName)
                {
                    continue;
                }
                if matched.is_some() {
                    return None;
                }

                let output = output.cast::<IDXGIOutput6>().ok()?;
                let desc = unsafe { output.GetDesc1().ok()? };
                if !desc.AttachedToDesktop.as_bool()
                    || !self.matches(desc.Monitor, &desc.DeviceName)
                {
                    return None;
                }
                let adapter = unsafe { adapter.GetDesc1().ok()? };
                matched = Some((adapter.AdapterLuid, output, desc));
            }
        }
        matched
    }

    fn unavailable(window: Option<&Self>) -> String {
        match window {
            Some(window) => format!(
                "Browser window display at request • {} • DXGI output unavailable",
                display_name(&window.device_name, 0)
            ),
            None => "Browser window display at request • monitor unavailable".into(),
        }
    }
}

fn playback_output(controller: &ICoreWebView2Controller) -> Option<WindowOutput> {
    let mut visible = windows::core::BOOL::default();
    unsafe { controller.IsVisible(&mut visible) }.ok()?;
    if !visible.as_bool() {
        return None;
    }

    let mut parent = windows::Win32::Foundation::HWND::default();
    let mut bounds = windows::Win32::Foundation::RECT::default();
    unsafe {
        controller.ParentWindow(&mut parent).ok()?;
        controller.Bounds(&mut bounds).ok()?;
    }
    let hwnd = parent.0;
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    let mut client = RECT::default();
    if root.is_null()
        || unsafe { IsIconic(root) } != 0
        || unsafe { IsWindowVisible(hwnd) } == 0
        || unsafe { GetClientRect(hwnd, &mut client) } == 0
    {
        return None;
    }

    // WebView2 bounds are relative to the parent client area. Use the visible
    // pane for monitor selection, including when the browser spans displays.
    let mut top_left = POINT {
        x: bounds.left.max(client.left),
        y: bounds.top.max(client.top),
    };
    let mut bottom_right = POINT {
        x: bounds.right.min(client.right),
        y: bounds.bottom.min(client.bottom),
    };
    if top_left.x >= bottom_right.x
        || top_left.y >= bottom_right.y
        || unsafe { ClientToScreen(hwnd, &mut top_left) } == 0
        || unsafe { ClientToScreen(hwnd, &mut bottom_right) } == 0
    {
        return None;
    }
    let screen = RECT {
        left: top_left.x,
        top: top_left.y,
        right: bottom_right.x,
        bottom: bottom_right.y,
    };
    WindowOutput::from_monitor(
        unsafe { MonitorFromRect(&screen, MONITOR_DEFAULTTONULL) },
        Some(screen),
    )
}

/// Read desktop color state for one output containing the visible WebView pane.
pub(crate) fn playback_display(controller: &ICoreWebView2Controller) -> String {
    let Some(window) = playback_output(controller) else {
        return "WebView pane display at probe • single visible output unavailable".into();
    };
    let factory = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }.ok();
    let output = factory
        .as_ref()
        .and_then(|factory| window.desktop_color(factory));
    let (adapter, signal, details) = match &output {
        Some((adapter, _, desc)) => {
            let signal = desktop_signal(desc.ColorSpace);
            (Some(*adapter), Some(signal), display_color(desc, 0, signal))
        }
        None => (
            None,
            None,
            format!(
                "{} • DXGI desktop signal unavailable",
                display_name(&window.device_name, 0)
            ),
        ),
    };
    let mut line = format!("WebView pane display at probe • {details}");
    // DisplayConfig can still identify an unambiguous desktop source by its
    // GDI name when DXGI supplies no usable output interface.
    hdr::Displays::snapshot().append(adapter, &window.device_name, signal, true, &mut line);

    // A monitor handle can stay valid while Windows changes its desktop mode.
    let stable = output.as_ref().is_none_or(|(_, output, desc)| {
        unsafe { output.GetDesc1() }.is_ok_and(|current| {
            current.AttachedToDesktop.as_bool()
                && window.matches(current.Monitor, &current.DeviceName)
                && current.DesktopCoordinates == desc.DesktopCoordinates
                && current.Rotation == desc.Rotation
                && current.ColorSpace == desc.ColorSpace
                && current.BitsPerColor == desc.BitsPerColor
        })
    });
    if !stable
        || factory
            .as_ref()
            .is_some_and(|factory| !unsafe { factory.IsCurrent() }.as_bool())
        || playback_output(controller).as_ref() != Some(&window)
    {
        return "WebView pane display at probe • output changed or became unavailable".into();
    }
    line
}

pub(crate) fn display_changed() {
    overlays::display_changed();
}

pub(super) fn report(window: Option<&WindowOutput>) -> String {
    let generation = overlays::display_generation();
    // DXGI returns owned interfaces. Keep this snapshot local to the calling thread.
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        return format!(
            "{}\r\n\r\nDXGI hardware information unavailable.",
            WindowOutput::unavailable(window)
        );
    };
    let mut blocks = Vec::new();
    let mut seen = Vec::new();
    let mut window_status = None;
    let displays = hdr::Displays::snapshot();
    for index in 0.. {
        let adapter = match unsafe { factory.EnumAdapters1(index) } {
            Ok(adapter) => adapter,
            Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(_) => {
                blocks.push("DXGI adapter list incomplete.".into());
                break;
            }
        };
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            blocks.push("DXGI adapter details unavailable.".into());
            continue;
        };
        let Some(ordinal) = logical_adapter(&mut seen, &desc) else {
            continue;
        };

        let newer = adapter.cast::<IDXGIAdapter3>().ok();
        let local = memory(newer.as_ref(), DXGI_MEMORY_SEGMENT_GROUP_LOCAL);
        let nonlocal = memory(newer.as_ref(), DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL);
        let mut lines = vec![
            format!("Logical adapter {ordinal}"),
            name(&desc.Description),
            capacity(&desc),
            d3d12::capability(
                &adapter,
                newer.as_ref(),
                desc.AdapterLuid,
                [local, nonlocal],
            ),
            format!(
                "Astra host only (node 0) • usage / budget • local {} • non-local {}",
                usage(local),
                usage(nonlocal)
            ),
        ];
        let mut overlays = overlays::Probe::new(&adapter, generation);
        for output_index in 0.. {
            match unsafe { adapter.EnumOutputs(output_index) } {
                Ok(output) => {
                    lines.push(display(
                        &output,
                        output_index,
                        desc.AdapterLuid,
                        &displays,
                        &mut overlays,
                        window.filter(|_| window_status.is_none()),
                        &mut window_status,
                    ));
                }
                Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(_) => {
                    lines.push("Display list incomplete.".into());
                    break;
                }
            }
        }
        // Release the temporary D3D11 device before allocating the combined report.
        drop(overlays);
        blocks.push(lines.join("\r\n"));
    }
    if !unsafe { factory.IsCurrent() }.as_bool() {
        display_changed();
    }
    if overlays::display_generation() != generation {
        return format!(
            "{}\r\n\r\nDisplay configuration changed during capture. Reopen the GPU report.",
            WindowOutput::unavailable(window)
        );
    }
    if blocks.is_empty() {
        blocks.push("DXGI found no hardware adapters.".into());
    }
    blocks.insert(
        0,
        window_status.unwrap_or_else(|| WindowOutput::unavailable(window)),
    );
    if seen.len() > 1 {
        blocks.push(
            "Logical adapters can share physical memory. Their capacities may overlap.".into(),
        );
    }
    blocks.push(
        "Windows sets each process budget separately. WebView2 runs in other processes.\r\n\
         Local memory uses VRAM on discrete GPUs and system RAM on unified-memory GPUs (UMA)."
            .into(),
    );
    blocks.join("\r\n\r\n")
}

// A model name can refer to several logical adapters. Keep the complete LUID
// local to this snapshot and assign a display ordinal only on first sight.
fn logical_adapter(seen: &mut Vec<LUID>, desc: &DXGI_ADAPTER_DESC1) -> Option<usize> {
    if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 || seen.contains(&desc.AdapterLuid) {
        return None;
    }
    seen.push(desc.AdapterLuid);
    Some(seen.len())
}

fn name(raw: &[u16]) -> String {
    let end = raw.iter().position(|&ch| ch == 0).unwrap_or(raw.len());
    String::from_utf16_lossy(&raw[..end]).trim().to_owned()
}

fn memory(
    adapter: Option<&IDXGIAdapter3>,
    group: DXGI_MEMORY_SEGMENT_GROUP,
) -> Option<DXGI_QUERY_VIDEO_MEMORY_INFO> {
    let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
    // The output buffer is live for this synchronous query of the first node.
    unsafe { adapter?.QueryVideoMemoryInfo(0, group, &mut info) }.ok()?;
    Some(info)
}

fn capacity(desc: &DXGI_ADAPTER_DESC1) -> String {
    // These are DXGI adapter capacities. The D3D12 architecture query
    // identifies the memory backing the sampled node's DXGI segments.
    format!(
        "Dedicated video memory {} MiB • shared system memory limit {} MiB",
        desc.DedicatedVideoMemory as u64 / MIB,
        desc.SharedSystemMemory as u64 / MIB,
    )
}

fn usage(info: Option<DXGI_QUERY_VIDEO_MEMORY_INFO>) -> String {
    match info {
        Some(m) => format!(
            "{:.1} / {:.1} MiB",
            m.CurrentUsage as f64 / MIB as f64,
            m.Budget as f64 / MIB as f64
        ),
        None => "unavailable".into(),
    }
}

fn display(
    output: &IDXGIOutput,
    index: u32,
    adapter: LUID,
    displays: &hdr::Displays,
    overlays: &mut overlays::Probe<'_>,
    window: Option<&WindowOutput>,
    window_status: &mut Option<String>,
) -> String {
    let extended = output.cast::<IDXGIOutput6>().ok();
    let output_desc = extended.as_ref().and_then(|o| unsafe { o.GetDesc1() }.ok());
    let (mut line, attached) = if let Some(desc) = output_desc.as_ref() {
        let signal = desktop_signal(desc.ColorSpace);
        (
            display_color(desc, index, signal),
            desc.AttachedToDesktop.as_bool().then_some((
                desc.DeviceName,
                desc.Monitor,
                Some(signal),
            )),
        )
    } else if let Ok(desc) = unsafe { output.GetDesc() } {
        let mut line = display_name(&desc.DeviceName, index);
        let attached = desc.AttachedToDesktop.as_bool();
        if attached {
            line.push_str(" • DXGI desktop signal unavailable");
        } else {
            line.push_str(" • detached from desktop");
        }
        (
            line,
            attached.then_some((desc.DeviceName, desc.Monitor, None)),
        )
    } else {
        (format!("Output {index} • display state unavailable"), None)
    };
    let composition = extended
        .as_ref()
        .and_then(|o| unsafe { o.CheckHardwareCompositionSupport() }.ok());
    if let Some((name, monitor, desktop_signal)) = attached {
        let is_window = window.is_some_and(|window| window.matches(monitor, &name));
        let hdr_start = line.len();
        let source = displays.append(Some(adapter), &name, desktop_signal, is_window, &mut line);
        if is_window {
            let headline = line[..hdr_start].lines().next().unwrap_or_default();
            let hdr_details = &line[hdr_start..];
            *window_status = Some(format!(
                "Browser window display at request • {headline}{hdr_details}"
            ));
        }
        overlays.append(
            output,
            extended.as_ref(),
            overlays::Display {
                adapter,
                name: &name,
                signal: output_desc.as_ref(),
                source,
                composition,
                requesting: is_window,
            },
            &mut line,
        );
    } else {
        line.push_str("\r\n    Overlay support • skipped without a confirmed desktop output");
    }
    if let Some(flags) = composition {
        let modes = match (
            flags & DXGI_HARDWARE_COMPOSITION_SUPPORT_FLAG_WINDOWED.0 as u32 != 0,
            flags & DXGI_HARDWARE_COMPOSITION_SUPPORT_FLAG_FULLSCREEN.0 as u32 != 0,
        ) {
            (true, true) => "windowed and fullscreen",
            (true, false) => "windowed",
            (false, true) => "fullscreen",
            (false, false) => "none reported",
        };
        line.push_str(&format!("\r\n    Hardware composition support • {modes}"));
    }
    line
}

fn display_name(raw: &[u16], index: u32) -> String {
    let device = name(raw);
    let device = device.trim_start_matches(r"\\.\");
    if device.is_empty() {
        format!("Output {index}")
    } else {
        device.to_owned()
    }
}

#[derive(Clone, Copy)]
enum Signal {
    Hdr(&'static str),
    Sdr(&'static str),
    Linear,
    Unknown(i32),
}

// DXGI supplies the desktop transfer. DisplayConfig supplies the Windows
// composition mode and the target's HDR capability.
fn desktop_signal(color_space: DXGI_COLOR_SPACE_TYPE) -> Signal {
    match color_space {
        DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
        | DXGI_COLOR_SPACE_RGB_STUDIO_G2084_NONE_P2020
        | DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020
        | DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_TOPLEFT_P2020 => Signal::Hdr("PQ, BT.2020"),
        DXGI_COLOR_SPACE_YCBCR_FULL_GHLG_TOPLEFT_P2020
        | DXGI_COLOR_SPACE_YCBCR_STUDIO_GHLG_TOPLEFT_P2020 => Signal::Hdr("HLG, BT.2020"),
        DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709
        | DXGI_COLOR_SPACE_RGB_STUDIO_G22_NONE_P709
        | DXGI_COLOR_SPACE_RGB_STUDIO_G24_NONE_P709
        | DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709
        | DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709
        | DXGI_COLOR_SPACE_YCBCR_STUDIO_G24_LEFT_P709 => Signal::Sdr("BT.709"),
        DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P2020
        | DXGI_COLOR_SPACE_RGB_STUDIO_G22_NONE_P2020
        | DXGI_COLOR_SPACE_RGB_STUDIO_G24_NONE_P2020
        | DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P2020
        | DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P2020
        | DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_TOPLEFT_P2020
        | DXGI_COLOR_SPACE_YCBCR_STUDIO_G24_LEFT_P2020
        | DXGI_COLOR_SPACE_YCBCR_STUDIO_G24_TOPLEFT_P2020 => Signal::Sdr("BT.2020"),
        DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601 | DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601 => {
            Signal::Sdr("BT.601")
        }
        DXGI_COLOR_SPACE_YCBCR_FULL_G22_NONE_P709_X601 => Signal::Sdr("BT.709, BT.601 matrix"),
        DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709 => Signal::Linear,
        other => Signal::Unknown(other.0),
    }
}

fn desktop_headline(desc: &DXGI_OUTPUT_DESC1, index: u32, signal: Signal) -> String {
    use std::fmt::Write;

    let mut line = display_name(&desc.DeviceName, index);
    if !desc.AttachedToDesktop.as_bool() {
        line.push_str(" • detached from desktop");
        return line;
    }
    line.push_str(" • desktop signal ");
    let _ = match signal {
        Signal::Hdr(space) => write!(line, "HDR ({space})"),
        Signal::Sdr(space) => write!(line, "SDR ({space})"),
        Signal::Linear => write!(line, "linear RGB (BT.709)"),
        Signal::Unknown(id) => write!(line, "DXGI color space {id}"),
    };
    if desc.BitsPerColor > 0 {
        let _ = write!(line, ", {} bits per channel", desc.BitsPerColor);
    }
    line
}

fn display_color(desc: &DXGI_OUTPUT_DESC1, index: u32, signal: Signal) -> String {
    use std::fmt::Write;

    let mut line = desktop_headline(desc, index, signal);
    if !desc.AttachedToDesktop.as_bool() {
        return line;
    }
    let peak = desc.MaxLuminance;
    let full = desc.MaxFullFrameLuminance;
    let min = desc.MinLuminance;
    if peak.is_finite() && peak > 0.0 {
        let _ = write!(line, "\r\n    DXGI luminance (nits) • peak {peak:.1}");
        let has_full = full > 0.0 && full <= peak;
        if has_full {
            let _ = write!(line, " • full frame {full:.1}");
        }
        if min >= 0.0 && min < peak && (!has_full || min <= full) {
            let _ = write!(line, " • min {min:.4}");
        }
    } else {
        line.push_str("\r\n    DXGI luminance unavailable");
    }

    let [r, g, b, w] = [
        desc.RedPrimary,
        desc.GreenPrimary,
        desc.BluePrimary,
        desc.WhitePoint,
    ];
    let valid_xy = |[x, y]: [f32; 2]| x >= 0.0 && y > 0.0 && x + y <= 1.0001;
    if [r, g, b].into_iter().all(valid_xy) && r != g && g != b && b != r {
        let _ = write!(
            line,
            "\r\n    DXGI gamut (xy) • R {:.4},{:.4} • G {:.4},{:.4} • B {:.4},{:.4}",
            r[0], r[1], g[0], g[1], b[0], b[1]
        );
    } else {
        line.push_str("\r\n    DXGI gamut unavailable");
    }
    if valid_xy(w) {
        let _ = write!(line, " • white {:.4},{:.4}", w[0], w[1]);
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_output_requires_matching_handle_and_device_name() {
        let mut device_name = [0; 32];
        device_name[..2].copy_from_slice(&[68, 50]);
        let window = WindowOutput {
            monitor: 1,
            device_name,
        };
        let monitor = HMONITOR(std::ptr::without_provenance_mut(1));
        let other_monitor = HMONITOR(std::ptr::without_provenance_mut(2));
        assert!(window.matches(monitor, &[68, 50, 0, 42]));
        assert!(!window.matches(other_monitor, &[68, 50]));
        assert!(!window.matches(monitor, &[68, 49]));
    }

    #[test]
    fn ignores_software_and_duplicates_but_keeps_distinct_same_model_adapters() {
        let mut seen = Vec::new();
        let mut desc = DXGI_ADAPTER_DESC1 {
            Flags: DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32,
            ..Default::default()
        };
        assert_eq!(logical_adapter(&mut seen, &desc), None);
        desc.Flags = 0;
        assert_eq!(logical_adapter(&mut seen, &desc), Some(1));
        assert_eq!(logical_adapter(&mut seen, &desc), None);
        desc.AdapterLuid.HighPart = 1;
        assert_eq!(logical_adapter(&mut seen, &desc), Some(2));
        desc.AdapterLuid.LowPart = 1;
        assert_eq!(logical_adapter(&mut seen, &desc), Some(3));
    }

    #[test]
    fn dedicated_capacity_alone_does_not_identify_discrete_vram() {
        let desc = DXGI_ADAPTER_DESC1 {
            DedicatedVideoMemory: 512 * MIB as usize,
            SharedSystemMemory: 2048 * MIB as usize,
            ..Default::default()
        };
        assert_eq!(
            capacity(&desc),
            "Dedicated video memory 512 MiB • shared system memory limit 2048 MiB"
        );
    }

    #[test]
    fn distinguishes_missing_zero_and_over_budget() {
        assert_eq!(usage(None), "unavailable");
        assert_eq!(usage(Some(Default::default())), "0.0 / 0.0 MiB");
        let info = DXGI_QUERY_VIDEO_MEMORY_INFO {
            CurrentUsage: 3 * MIB / 2,
            Budget: MIB,
            ..Default::default()
        };
        assert_eq!(usage(Some(info)), "1.5 / 1.0 MiB");
    }
}
