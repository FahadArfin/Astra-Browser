# Direct3D decoder initialization memory probe

Build in an x64 Visual Studio developer shell with the Windows 11 SDK. Keep the build outputs in a scratch directory.

```powershell
cl.exe /nologo /O2 /W4 /WX /std:c++20 /MT /EHsc d3d_decode_overhead.cpp
.\d3d_decode_overhead.exe list
.\d3d_decode_overhead.exe d3d11 00000000:00013273 av1
.\d3d_decode_overhead.exe d3d11-single 00000000:00013273 av1
.\d3d_decode_overhead.exe d3d12 00000000:00013273 av1
.\d3d_decode_overhead.exe d3d12-auto-rate 00000000:00013273 av1
.\d3d_decode_overhead.exe d3d12 00000000:00013273 av1 00000000:0001CB55
```

Use `list` to find the adapter LUIDs for the current Windows session. Each invocation measures a fresh process and accepts `av1` or `h264`. CSV on stdout contains byte counts from `PROCESS_MEMORY_COUNTERS_EX2.PrivateWorkingSetSize` and `.PrivateUsage`, read after 120 ms at each milestone. Stderr contains the adapter identity, decoder capabilities, and D3D12-reported heap sizes. D3D12's L0/L1 heap size estimates and Windows process memory counters have different accounting scopes.

Both paths request feature level 11.0 when creating the hardware device, as the minimum for D3D12 and the requested feature level for D3D11. D3D11 creates its immediate context with the device and requests `D3D11_CREATE_DEVICE_VIDEO_SUPPORT`. The optional D3D11 mode also requests `D3D11_CREATE_DEVICE_SINGLETHREADED`, and the probe calls the API on one thread. Both decode configurations use 1920×1080 NV12. D3D12 specifies 11 AV1 picture-buffer slots or 16 H.264 slots. Explicit and unspecified rate modes use identical capability queries followed by different decoder heap rate hints. The two-adapter mode probes a second video device after creating the primary decoder heap, then samples again after releasing the second device.

The probe initializes the objects without allocating output textures or submitting GPU work. Its stage measurements include runtime and driver allocations triggered during each call. Playback cost also depends on decoder surfaces, resource residency and rendering integration, which this probe does not measure.

## Results for one Radeon RX 9070 XT

Seven fresh processes per AV1 case were launched in rotating order. Median private working set was 12.71 MiB after creating a D3D11 device and 18.17 MiB after creating a D3D12 device. Including decoder setup gave 14.21 MiB and 18.29 MiB, respectively. The D3D12 decode queue and fence added less than 0.1 MiB. The D3D12 heap added 0.01 MiB of resident private memory and 35.08 MiB of private commit. The driver reported zero bytes for the L0 pool and 36,688,896 bytes in L1 for both the explicit 60 fps, 20 Mbps settings and the unspecified 0/0 rate, zero bitrate settings. [Microsoft describes rate-dependent behavior on other adapters](https://learn.microsoft.com/en-us/windows/win32/api/d3d12video/ns-d3d12video-d3d12_video_decoder_heap_desc#remarks).

Creating a second D3D12 device on the other enumerated adapter increased the private working set by a median of 18.96 MiB while that device was held. At 120 ms after release, 1.04 MiB above the previous level remained resident and private commit was 12.80 MiB above it. These changes are specific to this setup. See [actual decoding](D3D-DECODE.md) for the corresponding streaming pipeline measurements.
