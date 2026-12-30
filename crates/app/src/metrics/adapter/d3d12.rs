//! Query hardware only when the user opens the GPU report. WebView2 selects
//! its own renderer and video decoder in a separate process.
mod residency;

use std::{
    collections::VecDeque,
    ffi::c_void,
    fmt::Write,
    mem::size_of,
    ptr,
    sync::Mutex,
    time::{Duration, Instant},
};
use windows::core::{Interface, GUID, HRESULT};
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::{
    Direct3D::{
        D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_12_0,
        D3D_FEATURE_LEVEL_12_1, D3D_FEATURE_LEVEL_12_2,
    },
    Direct3D12::{
        ID3D12Device, D3D12_FEATURE_ARCHITECTURE, D3D12_FEATURE_ARCHITECTURE1,
        D3D12_FEATURE_DATA_ARCHITECTURE, D3D12_FEATURE_DATA_ARCHITECTURE1,
        D3D12_FEATURE_DATA_FEATURE_LEVELS, D3D12_FEATURE_FEATURE_LEVELS,
    },
    Dxgi::{Common::*, IDXGIAdapter1, IDXGIAdapter3, DXGI_QUERY_VIDEO_MEMORY_INFO},
};
use windows::Win32::Media::MediaFoundation::*;
use windows_sys::{
    core::{s, w},
    Win32::{
        Foundation::{FreeLibrary, HMODULE},
        System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32},
    },
};

const LEVELS: [(D3D_FEATURE_LEVEL, &str); 5] = [
    (D3D_FEATURE_LEVEL_12_2, "12_2"),
    (D3D_FEATURE_LEVEL_12_1, "12_1"),
    (D3D_FEATURE_LEVEL_12_0, "12_0"),
    (D3D_FEATURE_LEVEL_11_1, "11_1"),
    (D3D_FEATURE_LEVEL_11_0, "11_0"),
];

const STREAMS: [(u32, u32, u32); 2] = [(1920, 1080, 8), (3840, 2160, 40)];
const PROFILES: [(&str, GUID, DXGI_FORMAT); 7] = [
    (
        "AV1",
        D3D12_VIDEO_DECODE_PROFILE_AV1_PROFILE0,
        DXGI_FORMAT_NV12,
    ),
    ("VP9", D3D12_VIDEO_DECODE_PROFILE_VP9, DXGI_FORMAT_NV12),
    ("H.264", D3D12_VIDEO_DECODE_PROFILE_H264, DXGI_FORMAT_NV12),
    (
        "HEVC",
        D3D12_VIDEO_DECODE_PROFILE_HEVC_MAIN,
        DXGI_FORMAT_NV12,
    ),
    (
        "AV1",
        D3D12_VIDEO_DECODE_PROFILE_AV1_PROFILE0,
        DXGI_FORMAT_P010,
    ),
    (
        "VP9",
        D3D12_VIDEO_DECODE_PROFILE_VP9_10BIT_PROFILE2,
        DXGI_FORMAT_P010,
    ),
    (
        "HEVC",
        D3D12_VIDEO_DECODE_PROFILE_HEVC_MAIN10,
        DXGI_FORMAT_P010,
    ),
];
#[derive(Clone, Copy)]
enum Decode {
    Unsupported,
    Supported {
        reference_only: bool,
        align_height: bool,
        heap: Option<DecoderHeapSize>,
    },
}
type DecodeMatrix = [[Option<Decode>; PROFILES.len()]; STREAMS.len()];

#[derive(Clone, Copy)]
struct DecoderHeapSize {
    l0_bytes: u64,
    l1_bytes: u64,
}

fn nv12_heap_slots(profile: GUID, format: DXGI_FORMAT) -> Option<u32> {
    // Use the same decoded-picture buffer counts as the native device benchmark.
    if format != DXGI_FORMAT_NV12 {
        return None;
    }
    match profile {
        D3D12_VIDEO_DECODE_PROFILE_AV1_PROFILE0 => Some(11),
        D3D12_VIDEO_DECODE_PROFILE_H264 => Some(16),
        _ => None,
    }
}

// Reopening the report refreshes live counters and can reuse the last D3D12
// probe. Never retain COM interfaces or HRESULTs.
#[derive(Clone, Copy)]
struct Entry {
    luid: LUID,
    sampled: Instant,
    result: Option<Capabilities>,
}

#[derive(Clone, Copy)]
struct Capabilities {
    level: Option<&'static str>,
    node_count: u32,
    memory: Option<MemoryArchitecture>,
    residency: residency::Outcome,
    matrix: Option<DecodeMatrix>,
}

#[derive(Clone, Copy)]
enum MemoryArchitecture {
    Discrete,
    Unified { cache_coherent: bool },
}

impl MemoryArchitecture {
    fn from_flags(uma: bool, cache_coherent_uma: bool) -> Option<Self> {
        match (uma, cache_coherent_uma) {
            (true, cache_coherent) => Some(Self::Unified { cache_coherent }),
            (false, false) => Some(Self::Discrete),
            (false, true) => None,
        }
    }
}

impl Entry {
    fn reusable(&self) -> bool {
        // Drivers can decline individual formats or the video interface. Avoid
        // creating another device on every quick refresh, but retry unknowns
        // sooner than a fully answered matrix. Never turn errors into "no".
        let complete = self.result.as_ref().is_some_and(|caps| {
            caps.level.is_some()
                && caps
                    .matrix
                    .as_ref()
                    .is_some_and(|rows| rows.iter().flatten().all(Option::is_some))
        });
        self.sampled.elapsed() < Duration::from_secs(if complete { 60 } else { 10 })
    }
}

static RECENT: Mutex<VecDeque<Entry>> = Mutex::new(VecDeque::new());

pub(super) fn capability(
    adapter: &IDXGIAdapter1,
    budget_adapter: Option<&IDXGIAdapter3>,
    luid: LUID,
    budgets: [Option<DXGI_QUERY_VIDEO_MEMORY_INFO>; 2],
) -> String {
    let cached = RECENT.lock().ok().and_then(|entries| {
        entries
            .iter()
            .find(|entry| entry.luid == luid && entry.reusable())
            .copied()
    });
    if let Some(entry) = cached {
        let mut text = describe(entry.result);
        let age = entry.sampled.elapsed().as_secs();
        let _ = write!(text, "\r\n    D3D12 probe attempted {age} s ago");
        return text;
    }
    // Keep probing inexpensive when the host is short on physical RAM.
    // Leave live DXGI counters and D3D11 overlay diagnostics available.
    if super::super::physical_memory().physical_used_percent >= 95 {
        return "Direct3D 12 • probe deferred due to critical system memory pressure".into();
    }
    // Reuse the host's existing node-0 samples. A zero budget with zero
    // usage is normal for the non-local segment on unified-memory adapters.
    if budgets
        .iter()
        .flatten()
        .any(|info| info.CurrentUsage > 0 && info.CurrentUsage >= info.Budget)
    {
        return "Direct3D 12 • probe deferred because Astra reached a DXGI memory budget".into();
    }
    // Throttle failed runtime loads and device creation as well. Pressure
    // deferrals above are not attempts and can retry as soon as memory frees.
    let result = probe(adapter, budget_adapter);
    remember(Entry {
        luid,
        sampled: Instant::now(),
        result,
    });
    describe(result)
}

fn remember(entry: Entry) {
    let Ok(mut entries) = RECENT.lock() else {
        return;
    };
    entries.retain(|old| old.luid != entry.luid && old.reusable());
    if entries.len() == 8 {
        entries.pop_front();
    }
    entries.push_back(entry);
}

struct Runtime(HMODULE);

impl Drop for Runtime {
    fn drop(&mut self) {
        unsafe { FreeLibrary(self.0) };
    }
}

// Avoid a load-time import of d3d12.dll solely for this diagnostic. Acquire a
// system DLL reference on a cache miss and release it after both interfaces.
fn probe(adapter: &IDXGIAdapter1, budget_adapter: Option<&IDXGIAdapter3>) -> Option<Capabilities> {
    let handle = unsafe {
        LoadLibraryExW(
            w!("d3d12.dll"),
            ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if handle.is_null() {
        return None;
    }
    let runtime = Runtime(handle);
    type Create = unsafe extern "system" fn(
        *mut c_void,
        D3D_FEATURE_LEVEL,
        *const GUID,
        *mut *mut c_void,
    ) -> HRESULT;
    // D3D12CreateDevice from d3d12.h. The adapter is borrowed and a successful
    // query transfers one owned reference of the requested interface type.
    let device = unsafe {
        let export = GetProcAddress(runtime.0, s!("D3D12CreateDevice"))?;
        let create = std::mem::transmute::<unsafe extern "system" fn() -> isize, Create>(export);
        let mut raw = ptr::null_mut();
        let status = create(
            adapter.as_raw(),
            D3D_FEATURE_LEVEL_11_0,
            &ID3D12Device::IID,
            &mut raw,
        );
        if status.is_err() || raw.is_null() {
            return None;
        }
        ID3D12Device::from_raw(raw)
    };
    let level = feature_level(&device);
    // DXGI usage and the video queries below both sample node 0.
    let node_count = unsafe { device.GetNodeCount() };
    let memory = if node_count > 0 {
        memory_architecture(&device)
    } else {
        None
    };
    let residency = residency::check(&device, budget_adapter, node_count);
    let video = device.cast::<ID3D12VideoDevice>().ok();
    drop(device);
    let matrix = video.map(|video| {
        // A linked adapter selects the first node with bit 0. For a single
        // node, use the default mask required by the decoder heap descriptor.
        let node_mask = u32::from(node_count > 1);
        STREAMS.map(|(width, height, mbps)| {
            PROFILES.map(|(_, profile, format)| {
                decode(
                    &video,
                    profile,
                    format,
                    width,
                    height,
                    mbps * 1_000_000,
                    node_mask,
                )
            })
        })
    });
    Some(Capabilities {
        level,
        node_count,
        memory,
        residency,
        matrix,
    })
}

fn memory_architecture(device: &ID3D12Device) -> Option<MemoryArchitecture> {
    let mut query = D3D12_FEATURE_DATA_ARCHITECTURE1::default();
    // NodeIndex defaults to zero. Both queries use their matching in/out structure.
    let result = unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_ARCHITECTURE1,
            ptr::from_mut(&mut query).cast(),
            size_of::<D3D12_FEATURE_DATA_ARCHITECTURE1>() as u32,
        )
    };
    if result.is_ok() {
        return MemoryArchitecture::from_flags(
            query.UMA.as_bool(),
            query.CacheCoherentUMA.as_bool(),
        );
    }

    // Older runtimes expose the same memory flags through ARCHITECTURE.
    let mut query = D3D12_FEATURE_DATA_ARCHITECTURE::default();
    unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_ARCHITECTURE,
            ptr::from_mut(&mut query).cast(),
            size_of::<D3D12_FEATURE_DATA_ARCHITECTURE>() as u32,
        )
    }
    .ok()?;
    MemoryArchitecture::from_flags(query.UMA.as_bool(), query.CacheCoherentUMA.as_bool())
}

fn feature_level(device: &ID3D12Device) -> Option<&'static str> {
    let levels = LEVELS.map(|(level, _)| level);
    // Older runtimes may reject a list containing 12_2.
    for requested in [&levels[..], &levels[1..]] {
        let mut query = D3D12_FEATURE_DATA_FEATURE_LEVELS {
            NumFeatureLevels: requested.len() as u32,
            pFeatureLevelsRequested: requested.as_ptr(),
            ..Default::default()
        };
        // Both the list and the matching in/out structure live through this call.
        let result = unsafe {
            device.CheckFeatureSupport(
                D3D12_FEATURE_FEATURE_LEVELS,
                ptr::from_mut(&mut query).cast(),
                size_of::<D3D12_FEATURE_DATA_FEATURE_LEVELS>() as u32,
            )
        };
        if result.is_ok() {
            return LEVELS.iter().find_map(|&(level, label)| {
                (query.MaxSupportedFeatureLevel == level).then_some(label)
            });
        }
    }
    None
}

fn describe(result: Option<Capabilities>) -> String {
    let Some(entry) = result else {
        return "Direct3D 12 • runtime or device unavailable".into();
    };
    // Successful creation confirms 11_0 even if the feature list was rejected.
    let level = entry.level.unwrap_or("11_0");
    // Reserve for the common four-row report and optional timestamp.
    let mut text = String::with_capacity(if entry.matrix.is_some() { 1280 } else { 272 });
    let _ = write!(
        text,
        "Direct3D 12 • feature level {level} supported • capability only"
    );
    text.push_str("\r\n    D3D12 memory architecture");
    if entry.node_count > 0 {
        let _ = write!(text, " • node 0 • {} total", entry.node_count);
    }
    let architecture = match entry.memory {
        Some(MemoryArchitecture::Discrete) => "discrete • local VRAM • non-local system RAM",
        Some(MemoryArchitecture::Unified {
            cache_coherent: true,
        }) => "cache-coherent UMA • local system RAM",
        Some(MemoryArchitecture::Unified {
            cache_coherent: false,
        }) => "UMA • local system RAM",
        None => "unavailable",
    };
    let _ = write!(text, " • {architecture}");
    entry.residency.append(&mut text);
    let Some(matrix) = entry.matrix else {
        text.push_str("\r\n    D3D12 video decode queries unavailable");
        return text;
    };
    text.push_str("\r\n    D3D12 hardware decode • node 0 • playback unverified");
    let mut has_reference_only = false;
    let mut has_alignment = false;
    for ((_, height, mbps), row) in STREAMS.into_iter().zip(matrix) {
        let mut previous = None;
        for ((codec, _, format), result) in PROFILES.into_iter().zip(row) {
            if previous != Some(format) {
                previous = Some(format);
                let label = if format == DXGI_FORMAT_NV12 {
                    "8-bit NV12"
                } else {
                    "10-bit P010"
                };
                let _ = write!(text, "\r\n    {height}p60 at {mbps} Mbps • {label}");
            }
            let _ = write!(text, " • {codec} ");
            match result {
                Some(Decode::Supported {
                    reference_only,
                    align_height,
                    ..
                }) => {
                    text.push_str("yes");
                    if reference_only {
                        has_reference_only = true;
                        text.push_str(" [R]");
                    }
                    if align_height {
                        has_alignment = true;
                        let _ = write!(text, " [{} rows]", height.next_multiple_of(32));
                    }
                }
                Some(Decode::Unsupported) => text.push_str("no"),
                None => text.push_str("unknown"),
            }
        }
    }
    if has_reference_only {
        text.push_str("\r\n    [R] Driver requires separate reference-only allocations.");
    }
    if has_alignment {
        text.push_str("\r\n    Rows show the minimum surface height after 32-row alignment.");
    }
    describe_heap_sizes(&mut text, &matrix);
    text
}

fn describe_heap_sizes(text: &mut String, matrix: &DecodeMatrix) {
    let mut heading = false;
    for ((_, height, mbps), row) in STREAMS.into_iter().zip(matrix) {
        for ((codec, profile, format), result) in PROFILES.into_iter().zip(row) {
            let (Some(slots), Some(Decode::Supported { heap, .. })) =
                (nv12_heap_slots(profile, format), result)
            else {
                continue;
            };
            if !heading {
                text.push_str("\r\n    D3D12 decoder heap estimates • node 0 • 8-bit NV12");
                heading = true;
            }
            let _ = write!(
                text,
                "\r\n    {height}p60 at {mbps} Mbps • {codec} • {slots} picture slots"
            );
            if let Some(heap) = heap {
                let _ = write!(
                    text,
                    " • L0 {} bytes • L1 {} bytes",
                    heap.l0_bytes, heap.l1_bytes
                );
            } else {
                text.push_str(" • estimate unavailable");
            }
        }
    }
    if heading {
        text.push_str("\r\n    Driver estimates for the decoder heap only. Output textures and process memory are separate.");
    }
}

fn decode(
    video: &ID3D12VideoDevice,
    profile: GUID,
    format: DXGI_FORMAT,
    width: u32,
    height: u32,
    bitrate: u32,
    node_mask: u32,
) -> Option<Decode> {
    let mut query = D3D12_FEATURE_DATA_VIDEO_DECODE_SUPPORT {
        Configuration: D3D12_VIDEO_DECODE_CONFIGURATION {
            DecodeProfile: profile,
            BitstreamEncryption: D3D12_BITSTREAM_ENCRYPTION_TYPE_NONE,
            InterlaceType: D3D12_VIDEO_FRAME_CODED_INTERLACE_TYPE_NONE,
        },
        Width: width,
        Height: height,
        DecodeFormat: format,
        FrameRate: DXGI_RATIONAL {
            Numerator: 60,
            Denominator: 1,
        },
        BitRate: bitrate,
        ..Default::default()
    };
    // The feature selects this exact in/out structure for the synchronous call.
    let result = unsafe {
        video.CheckFeatureSupport(
            D3D12_FEATURE_VIDEO_DECODE_SUPPORT,
            ptr::from_mut(&mut query).cast(),
            size_of::<D3D12_FEATURE_DATA_VIDEO_DECODE_SUPPORT>() as u32,
        )
    };
    result.ok()?;
    if !query
        .SupportFlags
        .contains(D3D12_VIDEO_DECODE_SUPPORT_FLAG_SUPPORTED)
    {
        Some(Decode::Unsupported)
    } else if query.DecodeTier == D3D12_VIDEO_DECODE_TIER_NOT_SUPPORTED {
        None
    } else {
        // Retain the allocation constraints returned by the same query.
        // No test surfaces, picture buffers or decoder heaps are created.
        let flags = query.ConfigurationFlags;
        Some(Decode::Supported {
            reference_only: flags.contains(
                D3D12_VIDEO_DECODE_CONFIGURATION_FLAG_REFERENCE_ONLY_ALLOCATIONS_REQUIRED,
            ),
            align_height: flags.contains(
                D3D12_VIDEO_DECODE_CONFIGURATION_FLAG_HEIGHT_ALIGNMENT_MULTIPLE_32_REQUIRED,
            ),
            heap: nv12_heap_slots(profile, format)
                .and_then(|slots| decode_heap_size(video, &query, node_mask, slots)),
        })
    }
}

fn decode_heap_size(
    video: &ID3D12VideoDevice,
    support: &D3D12_FEATURE_DATA_VIDEO_DECODE_SUPPORT,
    node_mask: u32,
    slots: u32,
) -> Option<DecoderHeapSize> {
    let mut query = D3D12_FEATURE_DATA_VIDEO_DECODER_HEAP_SIZE {
        VideoDecoderHeapDesc: D3D12_VIDEO_DECODER_HEAP_DESC {
            NodeMask: node_mask,
            Configuration: support.Configuration,
            DecodeWidth: support.Width,
            DecodeHeight: support.Height,
            Format: support.DecodeFormat,
            FrameRate: support.FrameRate,
            BitRate: support.BitRate,
            MaxDecodePictureBufferCount: slots,
        },
        ..Default::default()
    };
    // This feature query estimates the heap without creating a decoder or
    // allocating its heap or picture surfaces.
    unsafe {
        video.CheckFeatureSupport(
            D3D12_FEATURE_VIDEO_DECODER_HEAP_SIZE,
            ptr::from_mut(&mut query).cast(),
            size_of::<D3D12_FEATURE_DATA_VIDEO_DECODER_HEAP_SIZE>() as u32,
        )
    }
    .ok()?;
    Some(DecoderHeapSize {
        l0_bytes: query.MemoryPoolL0Size,
        l1_bytes: query.MemoryPoolL1Size,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_driver_heap_estimates_only_for_supported_nv12_av1_and_h264() {
        let supported = |heap| {
            Some(Decode::Supported {
                reference_only: false,
                align_height: false,
                heap,
            })
        };
        let av1_estimate = Some(DecoderHeapSize {
            l0_bytes: 0,
            l1_bytes: 36_688_896,
        });
        let h264_estimate = Some(DecoderHeapSize {
            l0_bytes: 67_108_864,
            l1_bytes: 0,
        });
        let mut matrix = [[None; PROFILES.len()]; STREAMS.len()];
        matrix[0][0] = supported(av1_estimate); // AV1 NV12
        matrix[0][1] = supported(None); // VP9 NV12
        matrix[0][2] = supported(None); // H.264 NV12
        matrix[0][4] = supported(None); // AV1 P010
        matrix[1][0] = Some(Decode::Unsupported);
        matrix[1][2] = supported(h264_estimate);

        let mut text = String::new();
        describe_heap_sizes(&mut text, &matrix);
        assert_eq!(
            text.lines().map(str::trim).collect::<Vec<_>>(),
            [
                "",
                "D3D12 decoder heap estimates • node 0 • 8-bit NV12",
                "1080p60 at 8 Mbps • AV1 • 11 picture slots • L0 0 bytes • L1 36688896 bytes",
                "1080p60 at 8 Mbps • H.264 • 16 picture slots • estimate unavailable",
                "2160p60 at 40 Mbps • H.264 • 16 picture slots • L0 67108864 bytes • L1 0 bytes",
                "Driver estimates for the decoder heap only. Output textures and process memory are separate.",
            ]
        );
    }

    #[test]
    fn formats_driver_memory_architecture_for_the_sampled_node() {
        for ((uma, coherent), description) in [
            (
                (false, false),
                "discrete • local VRAM • non-local system RAM",
            ),
            ((true, false), "UMA • local system RAM"),
            ((true, true), "cache-coherent UMA • local system RAM"),
            ((false, true), "unavailable"),
        ] {
            let report = describe(Some(Capabilities {
                level: Some("12_2"),
                node_count: 2,
                memory: MemoryArchitecture::from_flags(uma, coherent),
                residency: residency::Outcome::Skipped("DXGI local budget unavailable"),
                matrix: None,
            }));
            let line = format!("D3D12 memory architecture • node 0 • 2 total • {description}");
            assert_eq!(report.lines().nth(1).map(str::trim), Some(line.as_str()));
            assert!(report.contains("D3D12 video decode queries unavailable"));
        }
    }
}
