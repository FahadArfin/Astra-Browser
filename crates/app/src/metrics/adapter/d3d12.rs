//! Query hardware only when the user opens the GPU report. WebView2 selects
//! its own renderer and video decoder in a separate process.
use std::{fmt::Write, mem::size_of, ptr};
use windows::core::{Interface, GUID};
use windows::Win32::Graphics::{
    Direct3D::{
        D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_12_0,
        D3D_FEATURE_LEVEL_12_1, D3D_FEATURE_LEVEL_12_2,
    },
    Direct3D12::{D3D12CreateDevice, ID3D12Device},
    Dxgi::{Common::*, IDXGIAdapter1},
};
use windows::Win32::Media::MediaFoundation::*;

// Older runtimes can reject newer levels. Report only the first level
// confirmed by the runtime and avoid inferring a maximum from failed calls.
const LEVELS: [(D3D_FEATURE_LEVEL, &str); 5] = [
    (D3D_FEATURE_LEVEL_12_2, "12_2"),
    (D3D_FEATURE_LEVEL_12_1, "12_1"),
    (D3D_FEATURE_LEVEL_12_0, "12_0"),
    (D3D_FEATURE_LEVEL_11_1, "11_1"),
    (D3D_FEATURE_LEVEL_11_0, "11_0"),
];

pub(super) fn capability(adapter: &IDXGIAdapter1) -> String {
    for (level, label) in LEVELS {
        // A null output asks for a support check without creating a device.
        // The binding treats S_FALSE (supported) as success. The borrowed
        // adapter stays alive throughout each synchronous query.
        let result =
            unsafe { D3D12CreateDevice::<_, ID3D12Device>(adapter, level, ptr::null_mut()) };
        if result.is_ok() {
            let mut text =
                format!("Direct3D 12 • feature level {label} supported • capability only");
            append_decode(&mut text, adapter, level);
            return text;
        }
    }
    "Direct3D 12 • feature level unavailable".into()
}

// Only the snapshot worker acquires a device, after the memory sample. Release
// it before the D3D11 overlay probe. No queues, decoder heaps or surfaces.
fn video_device(adapter: &IDXGIAdapter1, level: D3D_FEATURE_LEVEL) -> Option<ID3D12VideoDevice> {
    let mut device = None;
    unsafe { D3D12CreateDevice::<_, ID3D12Device>(adapter, level, &mut device) }.ok()?;
    device?.cast().ok()
}

fn append_decode(text: &mut String, adapter: &IDXGIAdapter1, level: D3D_FEATURE_LEVEL) {
    let Some(video) = video_device(adapter, level) else {
        text.push_str("\r\n    D3D12 video decode queries unavailable");
        return;
    };
    let nv12 = [
        ("AV1", D3D12_VIDEO_DECODE_PROFILE_AV1_PROFILE0),
        ("VP9", D3D12_VIDEO_DECODE_PROFILE_VP9),
        ("H.264", D3D12_VIDEO_DECODE_PROFILE_H264),
        ("HEVC", D3D12_VIDEO_DECODE_PROFILE_HEVC_MAIN),
    ];
    let p010 = [
        ("AV1", D3D12_VIDEO_DECODE_PROFILE_AV1_PROFILE0),
        ("VP9", D3D12_VIDEO_DECODE_PROFILE_VP9_10BIT_PROFILE2),
        ("HEVC", D3D12_VIDEO_DECODE_PROFILE_HEVC_MAIN10),
    ];
    text.push_str("\r\n    D3D12 hardware decode • node 0 • playback unverified");
    for (width, height, mbps) in [(1920, 1080, 8), (3840, 2160, 40)] {
        for (label, format, profiles) in [
            ("8-bit NV12", DXGI_FORMAT_NV12, nv12.as_slice()),
            ("10-bit P010", DXGI_FORMAT_P010, p010.as_slice()),
        ] {
            let _ = write!(text, "\r\n    {height}p60 at {mbps} Mbps • {label}");
            for &(codec, profile) in profiles {
                let status = decode(&video, profile, format, width, height, mbps * 1_000_000);
                let _ = write!(text, " • {codec} {status}");
            }
        }
    }
}

fn decode(
    video: &ID3D12VideoDevice,
    profile: GUID,
    format: DXGI_FORMAT,
    width: u32,
    height: u32,
    bitrate: u32,
) -> &'static str {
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
    if result.is_err() {
        "unknown"
    } else if !query
        .SupportFlags
        .contains(D3D12_VIDEO_DECODE_SUPPORT_FLAG_SUPPORTED)
    {
        "no"
    } else if query.DecodeTier == D3D12_VIDEO_DECODE_TIER_NOT_SUPPORTED {
        "unknown"
    } else {
        "yes"
    }
}
