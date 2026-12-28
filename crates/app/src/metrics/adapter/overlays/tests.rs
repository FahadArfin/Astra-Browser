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

// Opt in on an interactive Windows desktop. Exercise the same probe as the
// GPU dialog, then cross-check its labels against the driver's raw answers.
#[test]
#[ignore = "requires a Windows desktop with an attached hardware output"]
fn live_windows_overlay_capabilities() -> windows::core::Result<()> {
    let factory = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }?;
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
        let probe = Probe::new(&adapter);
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
            probe.append(
                &output,
                Some(&extended),
                Some((adapter_desc.AdapterLuid, &desc)),
                &mut report,
            );
            println!("Adapter {index}, output {output_index}{report}");
            if !unsafe { extended.SupportsOverlays() }.as_bool() {
                assert!(report.contains("Overlay support no"));
                continue;
            }
            assert!(report.contains("Overlay support yes"));
            if report.contains("Format probes skipped") || report.contains("NV12 • skipped") {
                println!("No YUV planes reported for this output");
                continue;
            }
            let device = &probe
                .device
                .get()
                .and_then(Option::as_ref)
                .expect("the overlay probe must obtain a hardware D3D11 device")
                .interface;
            for (name, format, label, space) in [
                (
                    "NV12",
                    DXGI_FORMAT_NV12,
                    "SDR BT.709 limited",
                    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
                ),
                (
                    "NV12",
                    DXGI_FORMAT_NV12,
                    "SDR BT.601 limited",
                    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601,
                ),
                (
                    "P010",
                    DXGI_FORMAT_P010,
                    "PQ BT.2020 left",
                    DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020,
                ),
                (
                    "P010",
                    DXGI_FORMAT_P010,
                    "PQ BT.2020 top-left",
                    DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_TOPLEFT_P2020,
                ),
            ] {
                let next = if name == "NV12" { "P010" } else { "YUY2" };
                let row = report
                    .split_once(&format!("\r\n      {name} • "))
                    .expect("format row")
                    .1
                    .split_once(&format!("\r\n      {next} • "))
                    .expect("following row")
                    .0;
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
