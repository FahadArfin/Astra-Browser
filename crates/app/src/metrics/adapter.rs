//! A single DXGI snapshot on request. Overlay queries use a temporary D3D11 device.
mod overlays;

use windows::{
    core::Interface,
    Win32::{
        Foundation::LUID,
        Graphics::Dxgi::{Common::*, *},
    },
};

mod d3d12;
mod hdr;

const MIB: u64 = 1024 * 1024;

pub(crate) fn report() -> String {
    // DXGI returns owned interfaces. Keep this snapshot local to the calling thread.
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        return "DXGI hardware information unavailable.".into();
    };
    let mut blocks = Vec::new();
    let mut seen = Vec::new();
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
            capacity(&desc, nonlocal),
            d3d12::capability(&adapter, desc.AdapterLuid, [local, nonlocal]),
            format!(
                "Astra host only (node 0) • usage / budget • local {} • non-local {}",
                usage(local),
                usage(nonlocal)
            ),
        ];
        let overlays = overlays::Probe::new(&adapter);
        for output_index in 0.. {
            match unsafe { adapter.EnumOutputs(output_index) } {
                Ok(output) => {
                    lines.push(display(
                        &output,
                        output_index,
                        desc.AdapterLuid,
                        &displays,
                        &overlays,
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
    if blocks.is_empty() {
        return "DXGI found no hardware adapters.".into();
    }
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

fn capacity(desc: &DXGI_ADAPTER_DESC1, nonlocal: Option<DXGI_QUERY_VIDEO_MEMORY_INFO>) -> String {
    // UMA adapters can report dedicated memory too. Only label it VRAM when
    // DXGI also reports a distinct non-local memory pool.
    let label = if nonlocal.is_some_and(|m| m.Budget > 0 || m.CurrentUsage > 0) {
        "Dedicated VRAM"
    } else {
        "Dedicated video memory"
    };
    format!(
        "{label} {} MiB • shared system memory limit {} MiB",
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
    overlays: &overlays::Probe<'_>,
) -> String {
    let extended = output.cast::<IDXGIOutput6>().ok();
    let mut attached = false;
    let signal = extended.as_ref().and_then(|o| unsafe { o.GetDesc1() }.ok());
    let mut line = if let Some(desc) = signal.as_ref() {
        let mut line = display_color(desc, index);
        attached = desc.AttachedToDesktop.as_bool();
        if attached {
            displays.append(adapter, &desc.DeviceName, Some(desc.ColorSpace), &mut line);
        }
        line
    } else if let Ok(desc) = unsafe { output.GetDesc() } {
        let mut line = display_name(&desc.DeviceName, index);
        attached = desc.AttachedToDesktop.as_bool();
        if attached {
            line.push_str(" • DXGI desktop signal unavailable");
            displays.append(adapter, &desc.DeviceName, None, &mut line);
        } else {
            line.push_str(" • detached from desktop");
        }
        line
    } else {
        format!("Output {index} • display state unavailable")
    };
    if attached {
        overlays.append(
            output,
            extended.as_ref(),
            signal.as_ref().map(|desc| (adapter, desc)),
            &mut line,
        );
    } else {
        line.push_str("\r\n    Overlay support • skipped without a confirmed desktop output");
    }
    if let Some(flags) = extended.and_then(|o| unsafe { o.CheckHardwareCompositionSupport() }.ok())
    {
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

// DXGI reports the current desktop signal. DisplayConfig separately reports
// the Windows composition mode and the target's HDR capability.
fn display_color(desc: &DXGI_OUTPUT_DESC1, index: u32) -> String {
    use std::fmt::Write;

    let mut line = display_name(&desc.DeviceName, index);
    if !desc.AttachedToDesktop.as_bool() {
        line.push_str(" • detached from desktop");
        return line;
    }

    enum Signal {
        Hdr(&'static str),
        Sdr(&'static str),
        Linear,
        Unknown(i32),
    }
    let signal = match desc.ColorSpace {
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
    };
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
        let mut pool = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        assert!(!capacity(&desc, Some(pool)).contains("VRAM"));
        pool.Budget = MIB;
        assert_eq!(
            capacity(&desc, Some(pool)),
            "Dedicated VRAM 512 MiB • shared system memory limit 2048 MiB"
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
