//! Match DXGI desktop outputs to Windows display targets for the on-demand report.

use super::Signal;
use std::{fmt::Write, mem::size_of};
use windows::Win32::{
    Devices::Display::{
        DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig,
        DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
        DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
        DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
        DISPLAYCONFIG_DEVICE_INFO_TYPE, DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO,
        DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SDR_WHITE_LEVEL,
        DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS,
    },
    Foundation::{
        ERROR_ACCESS_DENIED, ERROR_GEN_FAILURE, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_PARAMETER,
        ERROR_NOT_SUPPORTED, ERROR_SUCCESS, LUID, WIN32_ERROR,
    },
    Graphics::Gdi::{
        DISPLAYCONFIG_COLOR_ENCODING, DISPLAYCONFIG_COLOR_ENCODING_INTENSITY,
        DISPLAYCONFIG_COLOR_ENCODING_RGB, DISPLAYCONFIG_COLOR_ENCODING_YCBCR420,
        DISPLAYCONFIG_COLOR_ENCODING_YCBCR422, DISPLAYCONFIG_COLOR_ENCODING_YCBCR444,
    },
};

// The Windows SDK defines this packet in wingdi.h. windows 0.61.3 only
// exposes the older packet, which cannot distinguish HDR from wide color.
const GET_ADVANCED_COLOR_INFO_2: DISPLAYCONFIG_DEVICE_INFO_TYPE =
    DISPLAYCONFIG_DEVICE_INFO_TYPE(15);
const HDR_SUPPORTED: u32 = 1 << 4;
const HDR_USER_ENABLED: u32 = 1 << 5;
const LIMITED_BY_POLICY: u32 = 1 << 3;
const LEGACY_WIDE_COLOR_ENABLED: u32 = 1 << 2;
const ADVANCED_COLOR_ACTIVE: u32 = 1 << 1;
const ACTIVE_MODE_HDR: i32 = 2;

#[repr(C)]
#[derive(Default)]
struct AdvancedColorInfo2 {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    flags: u32,
    color_encoding: DISPLAYCONFIG_COLOR_ENCODING,
    bits_per_color_channel: u32,
    active_color_mode: i32,
}

struct Target {
    source_adapter: LUID,
    source_id: u32,
    source_name: Option<[u16; 32]>,
    adapter: LUID,
    id: u32,
    available: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct DesktopSource {
    pub(super) adapter: LUID,
    pub(super) id: u32,
}

pub(super) struct Displays(Result<Vec<Target>, WIN32_ERROR>);

impl Displays {
    pub(super) fn snapshot() -> Self {
        // The common desktop fits in one query with no heap buffers for topology.
        let mut inline_paths = [DISPLAYCONFIG_PATH_INFO::default(); 4];
        let mut inline_modes = [DISPLAYCONFIG_MODE_INFO::default(); 8];
        match active_paths(&mut inline_paths, &mut inline_modes) {
            Ok(paths) => return Self::from_paths(paths),
            Err(ERROR_INSUFFICIENT_BUFFER) => {}
            Err(error) => return Self(Err(error)),
        }

        let flags = QDC_ONLY_ACTIVE_PATHS;
        // The topology can change between sizing the arrays and filling them.
        let (mut paths, mut modes) = (Vec::new(), Vec::new());
        for _ in 0..3 {
            let (mut path_count, mut mode_count) = (0, 0);
            let result =
                unsafe { GetDisplayConfigBufferSizes(flags, &mut path_count, &mut mode_count) };
            if result != ERROR_SUCCESS {
                return Self(Err(result));
            }
            if path_count == 0 {
                return Self(Ok(Vec::new()));
            }
            paths.resize(path_count as usize, DISPLAYCONFIG_PATH_INFO::default());
            modes.resize(
                mode_count.max(1) as usize,
                DISPLAYCONFIG_MODE_INFO::default(),
            );
            match active_paths(&mut paths, &mut modes) {
                Ok(paths) => {
                    drop(modes);
                    return Self::from_paths(paths);
                }
                Err(ERROR_INSUFFICIENT_BUFFER) => continue,
                Err(error) => return Self(Err(error)),
            }
        }
        Self(Err(ERROR_INSUFFICIENT_BUFFER))
    }

    fn from_paths(paths: &[DISPLAYCONFIG_PATH_INFO]) -> Self {
        let mut targets: Vec<Target> = Vec::with_capacity(paths.len());
        for path in paths {
            let source = &path.sourceInfo;
            // Mirrored paths share one source-name lookup. Retain all active targets
            // even if the lookup fails, so a clone cannot appear to be a single output.
            let source_name = targets
                .iter()
                .find(|target| {
                    target.source_adapter == source.adapterId && target.source_id == source.id
                })
                .map_or_else(
                    || source_name(source.adapterId, source.id),
                    |target| target.source_name,
                );
            targets.push(Target {
                source_adapter: source.adapterId,
                source_id: source.id,
                source_name,
                adapter: path.targetInfo.adapterId,
                id: path.targetInfo.id,
                available: path.targetInfo.targetAvailable.as_bool(),
            });
        }
        Self(Ok(targets))
    }

    pub(super) fn append(
        &self,
        adapter: Option<LUID>,
        name: &[u16],
        desktop_signal: Option<Signal>,
        show_target_name: bool,
        line: &mut String,
    ) -> Option<DesktopSource> {
        let targets = match &self.0 {
            Ok(targets) => targets,
            Err(error) => {
                let reason = match *error {
                    ERROR_ACCESS_DENIED => "Windows denied access to the display configuration",
                    ERROR_NOT_SUPPORTED => "display driver lacks Windows configuration support",
                    ERROR_INSUFFICIENT_BUFFER => "Windows display topology could not be captured",
                    _ => "Windows display configuration query failed",
                };
                let _ = write!(line, "\r\n    Windows HDR state unavailable ({reason})");
                return None;
            }
        };
        let name = without_nul(name);
        let named_targets = targets.iter().filter(|target| {
            !name.is_empty()
                && target
                    .source_name
                    .as_ref()
                    .is_some_and(|source| without_nul(source) == name)
        });
        let source = match adapter {
            Some(adapter) => matching_source(named_targets.clone(), adapter),
            // A GDI window can identify a desktop source by name. Reject a
            // name that identifies multiple sources, even on one adapter.
            None => unambiguous_source(named_targets.clone()),
        };
        let Some(source) = source else {
            line.push_str("\r\n    Windows HDR state unavailable");
            return None;
        };
        let mut matches = targets
            .iter()
            .filter(|target| target.same_source(source))
            .peekable();
        let target = matches.next().unwrap_or(source);
        if matches.peek().is_none() {
            line.push_str("\r\n    ");
            if show_target_name {
                target.append_name(line);
            }
            target.append_color_info(desktop_signal, line);
        } else {
            for (index, target) in std::iter::once(target).chain(matches).enumerate() {
                let _ = write!(line, "\r\n    Mirrored target {} • ", index + 1);
                target.append_name(line);
                // The DXGI desktop signal is shared by the mirrored source.
                target.append_color_info(None, line);
            }
        }
        Some(DesktopSource {
            adapter: source.source_adapter,
            id: source.source_id,
        })
    }
}

fn unambiguous_source<'a>(mut targets: impl Iterator<Item = &'a Target>) -> Option<&'a Target> {
    let first = targets.next()?;
    targets
        .all(|target| target.same_source(first))
        .then_some(first)
}

fn matching_source<'a>(
    named_targets: impl Iterator<Item = &'a Target> + Clone,
    adapter: LUID,
) -> Option<&'a Target> {
    // Prefer the desktop source. If DXGI identifies the physical target adapter,
    // recover the source only when those paths agree on its adapter and ID.
    let mut source_matches = named_targets
        .clone()
        .filter(|target| target.source_adapter == adapter);
    if let Some(first) = source_matches.next() {
        return source_matches
            .all(|target| target.same_source(first))
            .then_some(first);
    }
    let mut physical_matches =
        named_targets.filter(|target| target.adapter == adapter && target.available);
    let first = physical_matches.next()?;
    physical_matches
        .all(|target| target.same_source(first))
        .then_some(first)
}

fn active_paths<'a>(
    paths: &'a mut [DISPLAYCONFIG_PATH_INFO],
    modes: &mut [DISPLAYCONFIG_MODE_INFO],
) -> Result<&'a [DISPLAYCONFIG_PATH_INFO], WIN32_ERROR> {
    let mut path_count = paths.len() as u32;
    let mut mode_count = modes.len() as u32;
    // Both buffers are writable for the supplied element counts.
    let result = unsafe {
        QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut path_count,
            paths.as_mut_ptr(),
            &mut mode_count,
            modes.as_mut_ptr(),
            None,
        )
    };
    if result == ERROR_SUCCESS {
        Ok(paths.get(..path_count as usize).unwrap_or_default())
    } else {
        Err(result)
    }
}

pub(super) fn without_nul(name: &[u16]) -> &[u16] {
    &name[..name
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(name.len())]
}

fn source_name(adapter: LUID, id: u32) -> Option<[u16; 32]> {
    let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
            size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
            adapterId: adapter,
            id,
        },
        ..Default::default()
    };
    // Pass the pointer to the whole packet and the size in its first field.
    let result = unsafe { DisplayConfigGetDeviceInfo(std::ptr::from_mut(&mut source).cast()) };
    (result == 0).then_some(source.viewGdiDeviceName)
}

impl Target {
    fn same_source(&self, other: &Self) -> bool {
        self.source_adapter == other.source_adapter && self.source_id == other.source_id
    }

    fn header(
        &self,
        r#type: DISPLAYCONFIG_DEVICE_INFO_TYPE,
        size: u32,
    ) -> DISPLAYCONFIG_DEVICE_INFO_HEADER {
        DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type,
            size,
            adapterId: self.adapter,
            id: self.id,
        }
    }

    fn append_name(&self, line: &mut String) {
        if !self.available {
            return;
        }
        let mut info = DISPLAYCONFIG_TARGET_DEVICE_NAME {
            header: self.header(
                DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
            ),
            ..Default::default()
        };
        // Report only the friendly name, omitting the device path and EDID identifiers.
        if unsafe { DisplayConfigGetDeviceInfo(std::ptr::from_mut(&mut info).cast()) } == 0 {
            let name = String::from_utf16_lossy(without_nul(&info.monitorFriendlyDeviceName));
            let name = name.trim();
            if !name.is_empty() && !name.chars().any(char::is_control) {
                let _ = write!(line, "{name} • ");
            }
        }
    }

    fn append_color_info(&self, desktop_signal: Option<Signal>, line: &mut String) {
        if !self.available {
            line.push_str("Windows HDR state unavailable (display target unavailable)");
            return;
        }
        let Err(hdr_error) = self.append_advanced_color(desktop_signal, line) else {
            return;
        };
        // The newer query is optional. Legacy Advanced Color can still be reported
        // while the reason HDR-specific state is unavailable remains visible.
        if let Err(legacy_error) = self.append_legacy_color(hdr_error, desktop_signal, line) {
            line.push_str("Windows HDR state unavailable");
            append_color_query_error(hdr_error, line);
            if legacy_error != hdr_error {
                line.push_str(" • legacy Advanced Color query unavailable");
                append_color_query_error(legacy_error, line);
            }
        }
    }

    fn append_advanced_color(
        &self,
        desktop_signal: Option<Signal>,
        line: &mut String,
    ) -> Result<(), WIN32_ERROR> {
        let mut info = AdvancedColorInfo2 {
            header: self.header(
                GET_ADVANCED_COLOR_INFO_2,
                size_of::<AdvancedColorInfo2>() as u32,
            ),
            ..Default::default()
        };
        let status =
            WIN32_ERROR(
                unsafe { DisplayConfigGetDeviceInfo(std::ptr::from_mut(&mut info).cast()) } as u32,
            );
        if status != ERROR_SUCCESS {
            return Err(status);
        }
        let hdr_supported = info.flags & HDR_SUPPORTED != 0;
        let support = if hdr_supported {
            "supported"
        } else {
            "unsupported"
        };
        let setting = if info.flags & HDR_USER_ENABLED != 0 {
            "on"
        } else if hdr_supported {
            "off"
        } else {
            "unavailable"
        };
        let advanced_color_active = info.flags & ADVANCED_COLOR_ACTIVE != 0;
        let mode = match (info.active_color_mode, advanced_color_active) {
            (0, false) => "SDR",
            (1, true) => "wide color gamut",
            (ACTIVE_MODE_HDR, true) => "HDR",
            (0 | 1 | ACTIVE_MODE_HDR, _) => "indeterminate (Windows flag and mode differ)",
            _ => "unknown",
        };
        let _ = write!(
            line,
            "Windows HDR • {support} • setting {setting} • active mode {mode}"
        );
        append_target_encoding(info.color_encoding, info.bits_per_color_channel, line);
        if info.flags & LIMITED_BY_POLICY != 0 {
            line.push_str(" • advanced color limited by policy");
        }
        line.push_str(dxgi_consistency(
            info.active_color_mode,
            advanced_color_active,
            desktop_signal,
        ));
        if info.active_color_mode == ACTIVE_MODE_HDR && advanced_color_active {
            self.append_sdr_white(line);
        }
        Ok(())
    }

    fn append_sdr_white(&self, line: &mut String) {
        let mut info = DISPLAYCONFIG_SDR_WHITE_LEVEL {
            header: self.header(
                DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
                size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32,
            ),
            ..Default::default()
        };
        if unsafe { DisplayConfigGetDeviceInfo(std::ptr::from_mut(&mut info).cast()) } == 0
            && info.SDRWhiteLevel > 0
        {
            // The SDK expresses reference white as thousandths of 80 nits.
            let nits = f64::from(info.SDRWhiteLevel) * 80.0 / 1000.0;
            let _ = write!(line, " • SDR reference white {nits:.1} nits");
        }
    }

    fn append_legacy_color(
        &self,
        hdr_error: WIN32_ERROR,
        desktop_signal: Option<Signal>,
        line: &mut String,
    ) -> Result<(), WIN32_ERROR> {
        let mut legacy = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO {
            header: self.header(
                DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
                size_of::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>() as u32,
            ),
            ..Default::default()
        };
        let status = WIN32_ERROR(unsafe {
            DisplayConfigGetDeviceInfo(std::ptr::from_mut(&mut legacy).cast())
        } as u32);
        if status != ERROR_SUCCESS {
            return Err(status);
        }
        // The legacy flags share the same storage as this raw u32.
        let flags = unsafe { legacy.Anonymous.value };
        let advanced = match flags & 0b11 {
            0b01 => "supported, off",
            0b10 | 0b11 => "on",
            _ => "unsupported",
        };
        let _ = write!(
            line,
            "Windows Advanced Color • {advanced} • HDR-specific status unavailable"
        );
        append_color_query_error(hdr_error, line);
        append_target_encoding(legacy.colorEncoding, legacy.bitsPerColorChannel, line);
        if flags & LEGACY_WIDE_COLOR_ENABLED != 0 {
            line.push_str(" • wide color gamut enabled");
        }
        if flags & LIMITED_BY_POLICY != 0 {
            line.push_str(" • advanced color disabled by policy");
        }
        let active = flags & ADVANCED_COLOR_ACTIVE != 0;
        line.push_str(legacy_dxgi_consistency(active, desktop_signal));
        if active && matches!(desktop_signal, Some(Signal::Hdr(_))) {
            self.append_sdr_white(line);
        }
        Ok(())
    }
}

fn append_color_query_error(error: WIN32_ERROR, line: &mut String) {
    let reason = match error {
        ERROR_ACCESS_DENIED => "display configuration access denied",
        ERROR_GEN_FAILURE => "Windows could not read target state",
        ERROR_INVALID_PARAMETER | ERROR_NOT_SUPPORTED => "display configuration query rejected",
        _ => "display configuration query failed",
    };
    let _ = write!(line, " ({reason}, Windows error {})", error.0);
}

fn dxgi_consistency(mode: i32, active: bool, signal: Option<Signal>) -> &'static str {
    match (mode, active, signal) {
        (ACTIVE_MODE_HDR, true, Some(Signal::Hdr(_))) => {
            " • HDR desktop transfer confirmed by DXGI"
        }
        (ACTIVE_MODE_HDR, true, Some(Signal::Sdr(_)))
        | (0, false, Some(Signal::Hdr(_)))
        | (1, true, Some(Signal::Hdr(_))) => " • Windows mode differs from DXGI desktop transfer",
        _ => "",
    }
}

fn legacy_dxgi_consistency(active: bool, signal: Option<Signal>) -> &'static str {
    match (active, signal) {
        (true, Some(Signal::Hdr(_))) => " • DXGI HDR desktop transfer with active Advanced Color",
        (false, Some(Signal::Hdr(_))) => " • DXGI HDR desktop transfer differs from Windows state",
        _ => "",
    }
}

fn append_target_encoding(encoding: DISPLAYCONFIG_COLOR_ENCODING, bits: u32, line: &mut String) {
    if bits == 0 {
        return;
    }
    let encoding = match encoding {
        DISPLAYCONFIG_COLOR_ENCODING_RGB => "RGB",
        DISPLAYCONFIG_COLOR_ENCODING_YCBCR444 => "YCbCr 4:4:4",
        DISPLAYCONFIG_COLOR_ENCODING_YCBCR422 => "YCbCr 4:2:2",
        DISPLAYCONFIG_COLOR_ENCODING_YCBCR420 => "YCbCr 4:2:0",
        DISPLAYCONFIG_COLOR_ENCODING_INTENSITY => "intensity",
        _ => "unknown encoding",
    };
    let _ = write!(line, " • target {encoding}, {bits} bits per channel");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_adapter_and_name_cannot_merge_different_sources() {
        let adapter = LUID::default();
        let mut source_name = [0; 32];
        source_name[0] = u16::from(b'D');
        let make_target = |source_id| Target {
            source_adapter: adapter,
            source_id,
            source_name: Some(source_name),
            adapter,
            id: source_id,
            available: false,
        };
        let mut text = String::new();
        let source = Displays(Ok(vec![make_target(2), make_target(3)])).append(
            Some(adapter),
            &source_name,
            None,
            true,
            &mut text,
        );
        assert_eq!(source, None);
        assert_eq!(text.trim(), "Windows HDR state unavailable");
    }

    #[test]
    fn window_display_name_keeps_mirrors_and_rejects_ambiguous_sources() {
        let adapter = LUID::default();
        let mut name = [0; 32];
        name[0] = u16::from(b'D');
        let make_target = |id, source_id| Target {
            source_adapter: adapter,
            source_id,
            source_name: Some(name),
            adapter,
            id,
            // Pure test. No target or Advanced Color system calls.
            available: false,
        };

        let mirrors = Displays(Ok(vec![make_target(4, 2), make_target(5, 2)]));
        let mut text = String::new();
        let source = mirrors.append(None, &name, None, true, &mut text);
        assert_eq!(source, Some(DesktopSource { adapter, id: 2 }));
        assert!(text.contains("Mirrored target 1"));
        assert!(text.contains("Mirrored target 2"));

        let ambiguous = Displays(Ok(vec![make_target(4, 2), make_target(5, 3)]));
        text.clear();
        assert_eq!(ambiguous.append(None, &name, None, true, &mut text), None);
        assert_eq!(text.trim(), "Windows HDR state unavailable");
        text.clear();
        assert_eq!(mirrors.append(None, &[], None, true, &mut text), None);
    }

    #[test]
    fn hybrid_targets_must_agree_on_the_desktop_source() {
        let source_adapter = LUID {
            LowPart: 1,
            ..Default::default()
        };
        let target_adapter = LUID {
            LowPart: 2,
            ..Default::default()
        };
        let make_target = |id, source_id, available| Target {
            source_adapter,
            source_id,
            source_name: None,
            adapter: target_adapter,
            id,
            available,
        };
        let mut targets = [make_target(10, 4, true), make_target(12, 4, true)];
        let source = matching_source(targets.iter(), target_adapter).unwrap();
        assert_eq!(source.source_adapter, source_adapter);
        assert_eq!(source.source_id, 4);

        targets[1].source_id = 6;
        assert!(matching_source(targets.iter(), target_adapter).is_none());
        targets[1].available = false;
        let source = matching_source(targets.iter(), target_adapter).unwrap();
        assert_eq!(source.source_id, 4);
    }

    #[test]
    fn dxgi_transfer_only_confirms_consistent_unambiguous_modes() {
        let pq = Some(Signal::Hdr("PQ"));
        let sdr = Some(Signal::Sdr("BT.709"));
        assert!(dxgi_consistency(ACTIVE_MODE_HDR, true, pq).contains("confirmed"));
        assert!(dxgi_consistency(ACTIVE_MODE_HDR, true, sdr).contains("differs"));
        assert!(dxgi_consistency(0, false, pq).contains("differs"));
        assert!(dxgi_consistency(1, true, pq).contains("differs"));
        assert!(dxgi_consistency(ACTIVE_MODE_HDR, false, pq).is_empty());
        assert!(dxgi_consistency(ACTIVE_MODE_HDR, true, Some(Signal::Linear)).is_empty());
        assert!(dxgi_consistency(ACTIVE_MODE_HDR, true, None).is_empty());
    }

    #[test]
    fn legacy_advanced_color_needs_an_explicit_dxgi_hdr_transfer() {
        let pq = Some(Signal::Hdr("PQ"));
        assert!(legacy_dxgi_consistency(true, pq).contains("with active Advanced Color"));
        assert!(legacy_dxgi_consistency(false, pq).contains("differs"));
        assert!(legacy_dxgi_consistency(true, Some(Signal::Sdr("BT.2020"))).is_empty());
        assert!(legacy_dxgi_consistency(true, Some(Signal::Linear)).is_empty());
        assert!(legacy_dxgi_consistency(true, None).is_empty());
    }
}
