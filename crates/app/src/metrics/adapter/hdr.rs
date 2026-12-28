//! Match DXGI desktop outputs to Windows display targets for the on-demand report.

use std::{fmt::Write, mem::size_of};
use windows::Win32::{
    Devices::Display::{
        DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig,
        DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
        DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
        DISPLAYCONFIG_DEVICE_INFO_TYPE, DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO,
        DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_PATH_TARGET_INFO,
        DISPLAYCONFIG_SOURCE_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS,
    },
    Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, LUID},
    Graphics::Gdi::DISPLAYCONFIG_COLOR_ENCODING,
};

// The Windows SDK defines this packet in wingdi.h. windows 0.61.3 only
// exposes the older packet, which cannot distinguish HDR from wide color.
const GET_ADVANCED_COLOR_INFO_2: DISPLAYCONFIG_DEVICE_INFO_TYPE =
    DISPLAYCONFIG_DEVICE_INFO_TYPE(15);
const HDR_SUPPORTED: u32 = 1 << 4;
const HDR_USER_ENABLED: u32 = 1 << 5;
const LIMITED_BY_POLICY: u32 = 1 << 3;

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
    source_name: [u16; 32],
    target: DISPLAYCONFIG_PATH_TARGET_INFO,
}

pub(super) struct Displays(Vec<Target>);

impl Displays {
    pub(super) fn snapshot() -> Self {
        let flags = QDC_ONLY_ACTIVE_PATHS;
        // The topology can change between sizing the arrays and filling them.
        for _ in 0..3 {
            let (mut path_count, mut mode_count) = (0, 0);
            if unsafe { GetDisplayConfigBufferSizes(flags, &mut path_count, &mut mode_count) }
                != ERROR_SUCCESS
                || path_count == 0
            {
                break;
            }
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count.max(1) as usize];
            // Both buffers are writable for the supplied element counts.
            let result = unsafe {
                QueryDisplayConfig(
                    flags,
                    &mut path_count,
                    paths.as_mut_ptr(),
                    &mut mode_count,
                    modes.as_mut_ptr(),
                    None,
                )
            };
            if result == ERROR_INSUFFICIENT_BUFFER {
                continue;
            }
            if result == ERROR_SUCCESS {
                return Self(
                    paths
                        .into_iter()
                        .take(path_count as usize)
                        .filter_map(target)
                        .collect(),
                );
            }
            break;
        }
        Self(Vec::new())
    }

    pub(super) fn append(&self, adapter: LUID, name: &[u16], line: &mut String) {
        let name = without_nul(name);
        let mut matches = self.0.iter().filter(|target| {
            !name.is_empty()
                && target.source_adapter == adapter
                && without_nul(&target.source_name) == name
        });
        let Some(target) = matches.next() else {
            line.push_str("\r\n    Windows HDR state unavailable");
            return;
        };
        if matches.next().is_some() {
            line.push_str("\r\n    Windows HDR state ambiguous for this mirrored output");
            return;
        }
        append_color_info(&target.target, line);
    }
}

fn without_nul(name: &[u16]) -> &[u16] {
    &name[..name
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(name.len())]
}

fn target(path: DISPLAYCONFIG_PATH_INFO) -> Option<Target> {
    if !path.targetInfo.targetAvailable.as_bool() {
        return None;
    }
    let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
            size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
            adapterId: path.sourceInfo.adapterId,
            id: path.sourceInfo.id,
        },
        ..Default::default()
    };
    // Pass the pointer to the whole packet and the size in its first field.
    let result = unsafe { DisplayConfigGetDeviceInfo(std::ptr::from_mut(&mut source).cast()) };
    (result == 0).then_some(Target {
        source_adapter: path.sourceInfo.adapterId,
        source_name: source.viewGdiDeviceName,
        target: path.targetInfo,
    })
}

fn append_color_info(target: &DISPLAYCONFIG_PATH_TARGET_INFO, line: &mut String) {
    let header = |r#type, size| DISPLAYCONFIG_DEVICE_INFO_HEADER {
        r#type,
        size,
        adapterId: target.adapterId,
        id: target.id,
    };
    let mut info = AdvancedColorInfo2 {
        header: header(
            GET_ADVANCED_COLOR_INFO_2,
            size_of::<AdvancedColorInfo2>() as u32,
        ),
        ..Default::default()
    };
    // Info2 is optional at runtime. Fall back to the legacy Advanced Color
    // query and preserve the distinction between HDR and generic wide color.
    if unsafe { DisplayConfigGetDeviceInfo(std::ptr::from_mut(&mut info).cast()) } == 0 {
        let support = if info.flags & HDR_SUPPORTED != 0 {
            "supported"
        } else {
            "unsupported"
        };
        let setting = if info.flags & HDR_USER_ENABLED != 0 {
            "on"
        } else {
            "off"
        };
        let mode = match info.active_color_mode {
            0 => "SDR",
            1 => "wide color gamut",
            2 => "HDR",
            _ => "unknown",
        };
        let _ = write!(
            line,
            "\r\n    Windows HDR • {support} • setting {setting} • active mode {mode}"
        );
        if info.flags & LIMITED_BY_POLICY != 0 {
            line.push_str(" • advanced color limited by policy");
        }
        return;
    }

    let mut legacy = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO {
        header: header(
            DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
            size_of::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>() as u32,
        ),
        ..Default::default()
    };
    if unsafe { DisplayConfigGetDeviceInfo(std::ptr::from_mut(&mut legacy).cast()) } == 0 {
        // The legacy flags share the same storage as this raw u32.
        let flags = unsafe { legacy.Anonymous.value };
        let advanced = match flags & 0b11 {
            0b01 => "supported, off",
            0b10 | 0b11 => "on",
            _ => "unsupported",
        };
        let _ = write!(
            line,
            "\r\n    Windows Advanced Color • {advanced} • HDR-specific status unavailable"
        );
    } else {
        line.push_str("\r\n    Windows HDR state unavailable");
    }
}
