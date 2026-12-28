# Compare D3D11 and D3D12 video paths on Windows

This opt-in benchmark compares two GStreamer hardware decoders while holding their output format constant. Each run plays a synthetic MP4 in a fresh process. The default clocked sink runs headless and requires NV12 `D3D11Memory`. With a D3D12 decoder and `--native-d3d12`, it requires NV12 `D3D12Memory`. Each buffer must carry a native resource of the chosen API. `--present` selects a native video window using the decoder's API and verifies the renderer on the requested adapter. Both modes explicitly select the hardware decoder and require native texture output.

## Local measurement

GStreamer 1.26.11 on Windows build 26300.0 with AMD Radeon RX 9070 XT and driver 32.0.32031.5009. All four runs used the same adapter LUID (78451). Each clip was 1920 × 1080 at 60 fps with 300 frames. The H.264 pair ran D3D11 first and the AV1 pair ran D3D12 first. Every run reached EOS and delivered all 300 buffers as native D3D11 resources.

| Clip | Decoder | Private working set (MiB) | Private commit (MiB) | Dedicated GPU (MiB) | Shared GPU (MiB) | Combined codec engine | PLAYING request to EOS | First to last buffer |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| H.264 | `d3d11h264dec` | 37.73 | 119.28 | 81.64 | 3.07 | 15.53% | 5.047 s | 4.989 s |
| H.264 | `d3d12h264dec` | 74.54 | 184.27 | 261.44 | 3.77 | 17.80% | 5.054 s | 4.990 s |
| AV1 | `d3d11av1dec` | 36.39 | 134.23 | 105.39 | 3.07 | 11.80% | 5.058 s | 4.990 s |
| AV1 | `d3d12av1dec` | 73.99 | 219.34 | 327.94 | 3.92 | 11.65% | 5.077 s | 4.997 s |

The table shows medians of five samples taken at approximately one-second intervals in each decoder process. The combined codec engine omits unavailable rate samples. Windows did not expose a separate VideoDecode rate. Private working set measures resident private CPU pages. Private commit and the Windows GPU allocation counters describe different resources. The starter sample already includes plugin initialization and stays out of the playback median. The native output check verifies the texture handed to the sink. It does not measure copies, staging or transient allocations inside the decoder. Results cover one short trial per codec and backend on one GPU and driver. They do not cover the browser renderer, Servo/ANGLE texture handoff, site playback, long sessions or native D3D12 presentation.

D3D11 used about 37 MiB less private working set for each clip and lower dedicated GPU memory in both comparisons. The tool uses a separate GStreamer development runtime. Astra ships no D3D12 decoder in its optional player.

## Native D3D12 output

Two additional runs used the same clips and adapter, with H.264 first. Both reached EOS with 300 of 300 NV12 buffers backed by non-null `ID3D12Resource` handles. The benchmark inspected handles without mapping the buffers.

| Clip | Decoder | Private working set (MiB) | Private commit (MiB) | Dedicated GPU (MiB) | Shared GPU (MiB) | Combined codec engine | PLAYING request to EOS | First to last buffer |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| H.264 | `d3d12h264dec` | 60.29 | 141.67 | 216.59 | 2.04 | 17.63% | 5.028 s | 4.984 s |
| AV1 | `d3d12av1dec` | 60.48 | 178.29 | 268.09 | 2.20 | 11.43% | 5.036 s | 4.991 s |

Native D3D12 output lowered private working set by 14.25 MiB for H.264 and 13.51 MiB for AV1 compared with the respective D3D12-to-D3D11 runs. D3D11 decode with D3D11 output had the smallest private working set and dedicated GPU allocation for both clips. These comparisons cover output allocation in the headless harness. They do not exercise an Astra or WebRust2 presentation path.

| Clip | Milestone | Private working set (MiB) | Private commit (MiB) | Dedicated GPU (MiB) | Shared GPU (MiB) |
| --- | --- | ---: | ---: | ---: | ---: |
| H.264 | Before GStreamer loads | 13.61 | 15.61 | 0.00 | 0.00 |
| H.264 | After `gst_init` | 17.12 | 19.23 | 0.00 | 0.00 |
| H.264 | Pipeline constructed, before PLAYING | 58.75 | 114.86 | 145.09 | 1.54 |
| H.264 | Playback median | 60.29 | 141.67 | 216.59 | 2.04 |
| AV1 | Before GStreamer loads | 13.93 | 16.25 | 0.00 | 0.00 |
| AV1 | After `gst_init` | 17.56 | 20.11 | 0.00 | 0.00 |
| AV1 | Pipeline constructed, before PLAYING | 58.94 | 115.06 | 145.09 | 1.54 |
| AV1 | Playback median | 60.48 | 178.29 | 268.09 | 2.20 |

The native mode binds only the D3D12 buffer inspection helpers. The installed `gstd3d12.dll` imports `gstd3d11-1.0-0.dll` and Windows `d3d11.dll`. Both dependencies first appeared at the pipeline construction sample and remained loaded at each playback sample. The `gstd3d11.dll` decoder plug-in and `d3d11on12.dll` were absent from the samples. The module snapshots establish presence in the process and do not attribute allocation or show which APIs were called.

The installed `d3d12h264dec` and `d3d12av1dec` advertise NV12 `D3D12Memory` and `D3D11Memory`. Neither factory lists a writable pool size, surface count or allocation option. The D3D12 SDK headers expose buffer pool configuration and allocation parameters for alignment, heap and resource flags, and texture array size. Those are integration interfaces and the benchmark did not change a pool or measure a custom allocation policy.

## Testing a smaller D3D12 plugin

One [local GStreamer build](d3d12/README.md) registered just the AV1 and H.264 decoders, opened one adapter and omitted D3D11 interoperability. It returned native D3D12 resources for all 300 frames in each clip using the same fixtures and adapter. Numbers below are MiB. Each row covers one run with the smaller plugin.

| Clip | Private RAM before playback | Private RAM during playback | Commit | Dedicated GPU | Shared GPU |
|---|---:|---:|---:|---:|---:|
| H.264 | 36.09 | 39.07 | 107.73 | 146.32 | 1.59 |
| AV1 | 36.01 | 38.48 | 142.58 | 196.82 | 1.49 |

Compared with native output on the stock D3D12 plugin, this saved 21.22 MiB on H.264 and 22.00 MiB on AV1. Many details changed together, including compilation, so the two comparisons cannot isolate the contribution of each. Astra would need a native D3D12 presentation path or a separate interop step to render these textures. The experiment is separate from its D3D11 player.

[Direct device construction](DEVICE-MEMORY.md) helps explain the difference. [Separate FFmpeg controls](FFMPEG-DECODE.md) give results and unsuccessful attempts for different implementations, including Vulkan Video.

## What makes startup expensive

The stock [GStreamer 1.26.11 plugin](https://github.com/GStreamer/gstreamer/blob/1.26.11/subprojects/gst-plugins-bad/sys/d3d12/plugin.cpp#L96-L165) probes adapters and D3D11 interoperability when registering decoders. Its [device cache](https://github.com/GStreamer/gstreamer/blob/1.26.11/subprojects/gst-plugins-bad/gst-libs/gst/d3d12/gstd3d12device.cpp#L325-L397) retains device resources. Our system exposes two RX 9070 XT adapters. The startup cost cannot be attributed to a single stream's decoded frames.

[DXVK](https://github.com/doitsujin/dxvk/blob/104cf5c72298db77b12e86bb5159b1b6c077c1dc/src/d3d11/d3d11_device.cpp#L3288-L3299) lacks the D3D11 decoder creation path at the reviewed revision. A native Vulkan Video decoder would use different interfaces.

## Reproduce

Use Windows x64, Python 3.11 or newer, a trusted local GStreamer x64 runtime with the D3D11 and D3D12 plugins, and a trusted prebuilt `.registry.bin` in that runtime directory. The registry must be from the same installation and host so its paths and hardware factories resolve. `gst-inspect-1.0` can identify the exact factories available on the machine. Use FFmpeg with `libx264` and `libsvtav1` to create the inputs. The benchmark uses `benchmarks/counters.py` for Windows metrics. It needs no extra Python packages and does not install a runtime or change any application defaults.

Run from the checkout root. Choose a fresh output directory and select a trusted local GStreamer development runtime.

```powershell
$gstRuntime = 'C:/path/to/trusted/gstreamer'
$decodeBench = 'benchmarks/d3d_decode_ab.py'
$abOutput = 'out/d3d-decode-ab'
New-Item -ItemType Directory -Path $abOutput -Force | Out-Null

ffmpeg -hide_banner -loglevel error -nostdin -f lavfi `
  -i 'testsrc2=size=1920x1080:rate=60:duration=5' `
  -c:v libx264 -pix_fmt yuv420p -preset ultrafast -g 60 -bf 2 -threads 2 `
  -an -movflags +faststart "$abOutput/pattern-h264.mp4"

ffmpeg -hide_banner -loglevel error -nostdin -f lavfi `
  -i 'testsrc2=size=1920x1080:rate=60:duration=5' `
  -c:v libsvtav1 -pix_fmt yuv420p -preset 12 -crf 36 -svtav1-params lp=4 -g 60 `
  -an -movflags +faststart "$abOutput/pattern-av1.mp4"

foreach ($factory in 'd3d11h264dec', 'd3d12h264dec', 'd3d12av1dec', 'd3d11av1dec') {
  $codec = if ($factory.Contains('h264')) { 'h264' } else { 'av1' }
  python -B $decodeBench --gst $gstRuntime --decoder $factory `
    --fixture "$abOutput/pattern-$codec.mp4" --output "$abOutput/$factory.json"
  if ($LASTEXITCODE -ne 0) { throw "$factory did not complete the comparison" }
}

foreach ($codec in 'h264', 'av1') {
  $factory = "d3d12${codec}dec"
  python -B $decodeBench --gst $gstRuntime --decoder $factory --native-d3d12 `
    --fixture "$abOutput/pattern-$codec.mp4" --output "$abOutput/native-$codec.json"
  if ($LASTEXITCODE -ne 0) { throw "$factory did not complete the native-output run" }
}
```

The FFmpeg 9.0 build used locally mapped SVT-AV1 preset 12 to 11. A different encoder version may generate different bytes. Both decoders in a pair must use the same file hash. The local H.264 SHA-256 was `e7eb1a8bed65420855f980c39540fb746af05e4c6e864a7b9bb346d9571b1455`. The AV1 SHA-256 was `691813f03db765a6fef16afe29177c743f18ae9a00b957311b280e19bf101d6f`.

Treat a nonzero exit status as an incomplete run. Pair only passing runs with the same adapter, dimensions, frame rate and fixture hash. Track the selected memory type when comparing a native run to a D3D11-output run. JSON reports show the decoder factory, GPU-memory checks, output caps, timing, per-second counters and process module names at each milestone. The fixture path is replaced with `<fixture>` and native errors use numeric codes so the reports can be shared without local paths.

## Compare native window presentation

Use the stock GStreamer 1.26.11 runtime with both `d3d11videosink` and `d3d12videosink`. Run on an interactive desktop. Keep the video windows visible and at their original size. Obtain the decimal `adapter-luid` from `gst-inspect-1.0` for both decoder factories, or use a prior headless report from the same boot. `gst-inspect-1.0` lists optional `deviceN` factories for additional supported adapters. Supply the exact same clip and LUID for both runs.

```powershell
$adapterLuid = [long](Read-Host 'DXGI adapter LUID in decimal')
foreach ($factory in 'd3d11h264dec', 'd3d12h264dec') {
  python -B $decodeBench --gst $gstRuntime --decoder $factory --present `
    --adapter-luid $adapterLuid --fixture "$abOutput/pattern-h264.mp4" `
    --output "$abOutput/present-$factory.json"
  if ($LASTEXITCODE -ne 0) { throw "$factory did not complete native presentation" }
}
```

The test checks that all expected NV12 buffers reach the actual native video sink, the sink renders all frames without reporting drops, and the pipeline reaches EOS. It samples the sink's graphics context LUID independently of the decoder factory's adapter property. It requires a visible, non-minimized window owned by the test process and active render progress across timed samples. Compare passing runs with matching client dimensions as well as matching input and adapter. The sink metrics describe render calls. Confirm displayed frames, presentation mode or overlay promotion separately with a process-scoped DXGI trace. This standalone window comparison measures the native GStreamer path. Browser presentation and its memory costs need their own measurements.
