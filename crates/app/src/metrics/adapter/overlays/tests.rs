use super::super::hdr::Displays;
use super::*;

#[test]
fn format_cache_requires_only_relevant_color_results() {
    assert!(!Support::default().complete(4));
    let mut result = Support {
        modes: Some(0),
        ..Default::default()
    };
    assert!(result.complete(4));
    for mode in [
        DXGI_OVERLAY_SUPPORT_FLAG_DIRECT,
        DXGI_OVERLAY_SUPPORT_FLAG_SCALING,
    ] {
        result.modes = Some(mode.0 as u32);
        result.colors = [Some(true), Some(false), Some(true), None];
        assert!(result.complete(3));
        assert!(!result.complete(4));
        result.colors[3] = Some(false);
        assert!(result.complete(4));
    }
}

#[test]
fn format_cache_distinguishes_desktop_routes_without_plane_limits() {
    let adapter = LUID {
        LowPart: 1,
        ..Default::default()
    };
    let source = DesktopSource {
        adapter: LUID {
            LowPart: 2,
            ..Default::default()
        },
        id: 5,
    };
    let key = OutputKey {
        generation: 0,
        adapter,
        monitor: 1,
        name: [0; 32],
        bounds: RECT::default(),
        rotation: DXGI_MODE_ROTATION_IDENTITY,
        bits: 8,
        space: DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
        source: Some(source),
        planes: None,
        composition: None,
    };
    for other_source in [
        None,
        Some(DesktopSource { id: 6, ..source }),
        Some(DesktopSource { adapter, ..source }),
    ] {
        assert!(
            key != OutputKey {
                source: other_source,
                ..key
            }
        );
    }
}

#[test]
fn format_cache_discards_samples_after_hardware_composition_changes() {
    let key = OutputKey {
        generation: display_generation(),
        adapter: LUID::default(),
        monitor: usize::MAX,
        name: [0; 32],
        bounds: RECT::default(),
        rotation: DXGI_MODE_ROTATION_IDENTITY,
        bits: 8,
        space: DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
        source: None,
        planes: None,
        composition: Some(0),
    };
    for composition in [
        None,
        Some(DXGI_HARDWARE_COMPOSITION_SUPPORT_FLAG_WINDOWED.0 as u32),
        Some(DXGI_HARDWARE_COMPOSITION_SUPPORT_FLAG_FULLSCREEN.0 as u32),
    ] {
        remember(Sample {
            key,
            time: Instant::now(),
            formats: [Support::default(); 5],
        });
        assert!(recent(key, true).is_some());
        assert!(recent(OutputKey { composition, ..key }, true).is_none());
        assert!(recent(key, true).is_none());
    }
}

// Opt in on an interactive Windows desktop. Exercise the same probe as the
// GPU dialog, then cross-check its labels against the driver's raw answers.
#[test]
#[ignore = "requires a Windows desktop with an attached hardware output"]
fn live_windows_overlay_capabilities() -> windows::core::Result<()> {
    let factory = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }?;
    let displays = Displays::snapshot();
    let mut attached = 0;
    let mut queried = 0;
    for index in 0.. {
        let adapter = match unsafe { factory.EnumAdapters1(index) } {
            Ok(adapter) => adapter,
            Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(e) => return Err(e),
        };
        let adapter_desc = unsafe { adapter.GetDesc1() }?;
        if adapter_desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
            continue;
        }
        let mut probe = Probe::new(&adapter, display_generation());
        for output_index in 0.. {
            let output = match unsafe { adapter.EnumOutputs(output_index) } {
                Ok(output) => output,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => return Err(e),
            };
            let extended = output.cast::<IDXGIOutput6>()?;
            let desc = unsafe { extended.GetDesc1() }?;
            if !desc.AttachedToDesktop.as_bool() {
                continue;
            }
            attached += 1;
            let mut report = String::new();
            let source = displays.append(
                Some(adapter_desc.AdapterLuid),
                &desc.DeviceName,
                None,
                false,
                &mut report,
            );
            let device_was_initialized = probe.device.get().is_some();
            let composition = unsafe { extended.CheckHardwareCompositionSupport() }.ok();
            probe.append(
                &output,
                Some(&extended),
                Display {
                    adapter: adapter_desc.AdapterLuid,
                    name: &desc.DeviceName,
                    signal: Some(&desc),
                    source,
                    composition,
                    requesting: true,
                },
                &mut report,
            );
            println!("Adapter {index}, output {output_index}{report}");
            let limits = planes::limits(adapter_desc.AdapterLuid, &desc.DeviceName, source);
            if let Some(limits) = limits {
                let mut expected = String::new();
                limits.append(&mut expected);
                assert!(report.contains(&expected));
            } else {
                assert!(report.contains("Desktop source plane limits unavailable"));
            }
            assert_eq!(
                report.contains("Desktop source plane limits queried on a different adapter"),
                limits.is_some()
                    && source.is_some_and(|source| source.adapter != adapter_desc.AdapterLuid)
            );
            let primary_support = unsafe { extended.SupportsOverlays() }.as_bool();
            let support = if primary_support { "yes" } else { "no" };
            assert!(report.contains(&format!("DXGI primary-adapter overlay check • {support}")));
            if limits.is_some_and(|limits| {
                !Yuv.allows_probe(Some(limits)) && !Rgb.allows_probe(Some(limits))
            }) {
                assert!(report.contains(
                    "Format probes skipped • no overlay plane alongside the desktop primary"
                ));
                assert_eq!(probe.device.get().is_some(), device_was_initialized);
                continue;
            }
            assert!(!report.contains("Format probes skipped"));
            assert!(report.contains("Windowed overlay formats"));
            let device = &probe
                .device
                .get()
                .and_then(Option::as_ref)
                .expect("the overlay probe must obtain a hardware D3D11 device")
                .interface;
            for (name, family, format, label, space) in [
                (
                    "NV12",
                    Yuv,
                    DXGI_FORMAT_NV12,
                    "SDR BT.709 limited",
                    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
                ),
                (
                    "NV12",
                    Yuv,
                    DXGI_FORMAT_NV12,
                    "SDR BT.601 limited",
                    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601,
                ),
                (
                    "P010",
                    Yuv,
                    DXGI_FORMAT_P010,
                    "PQ BT.2020 left",
                    DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020,
                ),
                (
                    "P010",
                    Yuv,
                    DXGI_FORMAT_P010,
                    "PQ BT.2020 top-left",
                    DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_TOPLEFT_P2020,
                ),
                (
                    "YUY2",
                    Yuv,
                    DXGI_FORMAT_YUY2,
                    "SDR BT.709 limited",
                    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
                ),
                (
                    "BGRA8",
                    Rgb,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    "SDR BT.709",
                    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
                ),
                (
                    "RGB10A2",
                    Rgb,
                    DXGI_FORMAT_R10G10B10A2_UNORM,
                    "PQ BT.2020",
                    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
                ),
            ] {
                let remaining = report
                    .split_once(&format!("\r\n      {name} • "))
                    .expect("format row")
                    .1;
                let end = remaining
                    .match_indices("\r\n      ")
                    .find(|(start, marker)| !remaining[start + marker.len()..].starts_with("  "))
                    .map_or(remaining.len(), |(start, _)| start);
                let row = &remaining[..end];
                if !family.allows_probe(limits) {
                    assert!(row.starts_with("skipped"));
                    continue;
                }
                let modes = match unsafe { extended.CheckOverlaySupport(format, device) } {
                    Ok(modes) => modes,
                    Err(error) => {
                        assert!(row.starts_with("unavailable"));
                        println!("{name} query unavailable ({error})");
                        continue;
                    }
                };
                queried += 1;
                if modes & MODE_MASK == 0 {
                    assert!(row.starts_with("none reported"));
                    assert!(!row.contains(label));
                    continue;
                }
                assert_eq!(
                    row.starts_with("direct"),
                    modes & DXGI_OVERLAY_SUPPORT_FLAG_DIRECT.0 as u32 != 0
                );
                assert_eq!(
                    row.contains("scaled"),
                    modes & DXGI_OVERLAY_SUPPORT_FLAG_SCALING.0 as u32 != 0
                );
                let color =
                    unsafe { extended.CheckOverlayColorSpaceSupport(format, space, device) };
                let expected = match color {
                    Ok(bits)
                        if bits & DXGI_OVERLAY_COLOR_SPACE_SUPPORT_FLAG_PRESENT.0 as u32 != 0 =>
                    {
                        "yes"
                    }
                    Ok(_) => "no",
                    Err(_) => "unknown",
                };
                assert!(row.contains(&format!("{label} support {expected}")));
            }
        }
    }
    assert!(attached > 0, "no attached hardware outputs were checked");
    println!("{attached} attached outputs, {queried} format checks. Playback path unmeasured.");
    Ok(())
}
