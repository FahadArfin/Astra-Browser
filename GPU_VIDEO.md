# GPU video playback on the Radeon RX 9070 XT

**Keep hardware decoding automatic.** In four paired runs, Astra used 131.6 MiB of private resident RAM for AV1 with GPU decoding and 398.0 MiB with software decoding. The GPU path saved about 266 MiB of RAM and used about 158 MiB more dedicated VRAM. CPU use fell from 8.13% to 1.11% of this PC's total capacity. These short local measurements cover one video window.

## WebRust2 MSE with Astra 0.1.23

The current [short decoder comparison](https://github.com/FahadArfin/Astra-Browser/blob/main/benchmarks/D3D-DECODE.md) uses H.264 and AV1 at 1080p60. Direct D3D12 output reduced the cost of a D3D12 decoder feeding D3D11 textures. D3D11 still had the smallest private working set on the tested RX 9070 XT. See the separate [official player results](https://github.com/FahadArfin/Astra-Browser/blob/main/docs/RAM-AND-VIDEO.md#astra-0119-and-webrust2-mse-018) for the cost of JavaScript, media handling and rendering together.

The [native streaming prerelease](https://github.com/FahadArfin/WebRust2/releases/tag/mse-v0.1.8) decodes supported video through GStreamer D3D11, converts color on the GPU and supplies textures to Servo through ANGLE. Astra enables direct sharing of eligible converter textures under a keyed mutex for focused playback. The player retains the producer buffer until ANGLE releases the frame. Unsupported paths can copy into a shared texture or an ANGLE resource instead. Set `WEBRUST2_ANGLE_CONVERTER_SHARE=0` before launching Astra to compare its owned texture path. On the standalone WebRust2 host, use `WEBRUST2_ANGLE_DIRECT=0` to compare the ANGLE copy fallback. The devices must use a compatible adapter and synchronize access. Presentation textures are reused. A redraw of the same frame generation can reuse the completed texture and skip the transfer. A software or CPU staging path remains possible on a different driver or a page that explicitly requests pixels.

On the Radeon RX 9070 XT, the [Windows release](https://github.com/FahadArfin/WebRust2/actions/runs/52255131820) decoded and presented public YouTube AV1 at 720p and Twitch H.264 at 1080p. The native bridge reported zero presentation readbacks or interop fallbacks in these brief checks. See [system RAM, commit, dedicated and shared GPU memory](https://github.com/FahadArfin/Astra-Browser/blob/main/docs/RAM-AND-VIDEO.md#astra-0119-and-webrust2-mse-018). The older WebView2 results below are a separate set of experiments.

In 0.1.1 a generated clip changed resolution during playback, with 46 GPU handoffs, two new textures and 44 reuses. The [local test fixtures](https://github.com/FahadArfin/WebRust2/tree/mse-v0.1.0/mse/tests) previously verified moving pixels on the 0.1.0 rendering path, typed VP9 and AV1 WebM, 8-bit and 10-bit AV1 in both MP4 and WebM, and media timestamp offsets. A mid-playback resolution change produced 45 GPU handoffs with two presentation textures created and 43 reuses. Ten-bit input is distinct from HDR output. Physical panel HDR and hardware overlay promotion remain unverified.

## Check GPU memory in Astra 0.1.9

The on-demand report shows private resident system RAM by process role and separate GPU allocation counters. It marks partial coverage if Windows omits private working sets. Closing Task Manager releases the process and network samples and retires its GPU counter worker. The on-demand report reads Windows engine utilization first. Adapter enumeration, Direct3D support queries and overlay format checks run on a worker. A separate page probe then checks WebGL 2 and estimates decode support for files and Media Source Extensions. This ordering keeps the diagnostic draw out of the utilization interval. The WebGL check releases its tiny context after the draw.

The report distinguishes desktop composition statistics, the active display signal and format support. A monitor accepting an HDR signal does not establish that a player delivered HDR. Hardware feature levels and overlay support do not identify the renderer selected by a website.

Reopen **Playback statistics** within two minutes to inspect observed resolution shifts and rebuffering. Multiple players can make decoder attribution ambiguous. The aggregate counts distinguish direct binding and copying without assigning a decoder to the wrong player.

Open **Tools → GPU and memory** with **Ctrl+Shift+G**. The first line gives the Windows counter sample for WebView2's GPU process when available. Shared GPU allocations can consume system memory. The later DXGI host budget applies to the Rust shell only. Adapter outputs list general composition and overlay capabilities. A supported capability does not establish that a given video used it.

Astra skips the tab image when it detects a playing, seeking, protected or live-stream video in the top document. A hidden stream can still be paused by the site or runtime. Use a split view or a floating window to keep important playback visible.

Astra stores tab thumbnails as padded 24-bit BGR rows. A 320 × 180 image takes 172,800 bytes, down from 230,400 bytes. Astra requests small compositor previews up to 320 × 192, reuses recently captured images for two seconds and skips capture for private windows and disabled previews. Astra limits preview payloads to 2 MiB by default, 1 MiB in Maximum Memory Savings, 512 KiB at elevated pressure and zero at critical pressure. These limits cover the shell cache and worker payloads. They exclude WebView2 memory, GPU surfaces, image decoder scratch space and an open native hover window.

## Check video overlay promotion

On a dedicated Windows test session with a local, connected display, run the synthetic fixture with Python 3.11 or newer, `websockets` 15 or newer and FFmpeg with libx264. Keep the disposable Astra window in the foreground for the measurement.

```powershell
python tests/video_overlay_live.py --exe <Astra.exe> --ffmpeg <ffmpeg.exe> --out out/video-overlay --visible-display
```

The runner creates a fresh profile and Windows Job Object. It first traces the blank fixture, then plays a single silent, generated 1080p60 H.264 clip from loopback. It uses WebView2's own DevTools endpoint and counts only events from the job's verified WebView2 GPU process. It writes aggregate counts and fixture metadata to `results.json`. Omitting `--visible-display` keeps the fixture on a private Win32 desktop for a diagnostic smoke run with an inconclusive physical presentation result.

Use `--native-fullscreen` to fill the monitor with Astra's F11 mode. Use `--html5-fullscreen` to fullscreen the video element and exercise Astra's page-driven window transition. Both modes default to a display-sized clip. Add `--size WIDTH HEIGHT` to specify the target monitor's physical dimensions. The fullscreen run checks the window bounds, video surface size, and the video element's fullscreen state while sampling. It also restores the original window bounds before closing the fixture. The HTML5 run traces the blank control in the windowed layout, starts playback, then requests fullscreen after the video presents a frame.

`overlay_observed` requires advancing video with a stable D3D11 platform decoder, a clean blank control, and at least two paired overlay-mode readings from the video swap-chain presenter. Chromium emits those readings from `IDXGISwapChainMedia::GetFrameStatisticsMedia` after presenting and uses the same event in its overlay integration test. [Chromium presenter](https://chromium.googlesource.com/chromium/src/+/refs/tags/146.0.7680.168/ui/gl/swap_chain_presenter.cc#1931), [Chromium test](https://chromium.googlesource.com/chromium/src/+/35a0879fa2f18e895be895380f8e9de1a4c4e0f8/content/test/gpu/gpu_tests/trace_integration_test.py#437), [DXGI presentation modes](https://learn.microsoft.com/windows/win32/api/dxgi1_3/ne-dxgi1_3-dxgi_frame_presentation_mode).

The exit code is 0 for observed promotion, 1 for an incomplete run and 2 for composed samples or an inconclusive result. An inconclusive result can reflect unavailable trace instrumentation, display conditions or insufficient evidence. The observation covers the fixture during the measured interval and is specific to the Astra WebView2 path.

## Read your current decoder

Play a video and press **Ctrl+Shift+U**, or open **Shift+Escape**, select its tab and choose **Playback**. Read **Video decoder** and **Video track codecs**. A local 1080p AV1 check on this PC reported **D3D11VideoDecoder**, **AV1** and **NV12, direct texture binding**. The platform flag alone cannot prove a specific hardware path. A page with multiple players or incomplete runtime data can show an unavailable result. The separately listed canPlayType formats describe potential support.

The 4K measurements below are from Astra **0.1.0**. The 0.1.1 check exercised the new live diagnostic. These versions use the same installed WebView2 runtime on this machine.

## What to use

- **Watching video** benefits from hardware decoding. Leave the player free to select among the streams the site actually offers. AV1, VP9 and H.264 all used the Radeon decoder in these tests. There was only a 2.7 MiB spread in median private RAM between the three accelerated formats. Changing the decoder mattered much more than changing the format.
- **Sending video** can benefit from hardware encoding in apps that use it, including supported calls and screen shares. The [RX 9070 XT](https://www.amd.com/en/products/graphics/desktops/radeon/9000-series/amd-radeon-rx-9070XT.html) encoded the local AV1 and H.264 test files through AMD AMF. This does not establish which encoder a website will negotiate for a call. Re-encoding an incoming stream adds work and cannot recover lost picture quality.
- **Ordinary pages** use GPU resources for images, drawing, composition and supported web graphics. A video codec cannot store a live JavaScript heap or the document's interactive state for the browser. For many tabs, load only the selected restored page and reclaim eligible hidden pages. Astra does both. In **Settings → System and performance** try **Maximum Memory Savings** and a **5** minute sleep delay. Under normal pressure eligible pages can enter low-memory mode after about 75 seconds, then suspend after the full delay. Active media, pinned tabs, edited pages and complex applications can remain awake. [WebView2 resource guidance](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/performance)
- **Watching while browsing** works best with the player visible. Use split view or a floating tab and select **Keep awake**. WebView2 or the player can still pause a hidden video. Use **Shift+Escape** to compare private working set, dedicated GPU memory and shared GPU memory.

## Same-file comparison

Each row summarizes four trials of the same executable. Each hardware/software pair played the identical encoded file in two fresh profiles. Test order alternated. Values are medians of each run's median allocations and of each interval's CPU use. Frame counts are totals. Memory is in MiB. CPU is the owned browser job's share of machine capacity over the playback interval.

| Codec | Decoder | Private RAM | Private commit | Dedicated VRAM | Shared GPU | CPU | Delivered fps | Drops / frames |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| AV1 | D3D11 | 131.6 | 329.0 | 297.1 | 7.3 | 1.11% | 59.97 | 0 / 961 |
| AV1 | dav1d software | 398.0 | 757.7 | 139.4 | 39.6 | 8.13% | 59.97 | 1 / 960 |
| VP9 | D3D11 | 128.9 | 299.4 | 274.5 | 6.3 | 1.16% | 60.10 | 0 / 962 |
| VP9 | libvpx software | 249.3 | 489.0 | 145.9 | 39.6 | 6.47% | 59.96 | 0 / 960 |
| H.264 | D3D11 | 129.2 | 388.2 | 330.9 | 7.3 | 1.09% | 59.99 | 0 / 961 |
| H.264 | FFmpeg software | 502.4 | 739.2 | 145.9 | 39.6 | 6.29% | 59.95 | 0 / 960 |

GPU decoding reduced median private working set by **66.9% for AV1**, **48.3% for VP9** and **74.3% for H.264** relative to each software control. The controls kept GPU composition available. Shared GPU memory can use system RAM. The columns have overlapping accounting scopes and should never be added together. The private working set excludes shared pages. The experiment did not measure electrical power.

All 12 automatic trials identified `D3D11VideoDecoder`, the platform flag and NV12 direct texture binding. Windows reported combined VideoCodec engine medians of 28.53% for AV1, 30.72% for VP9 and 28.76% for H.264, versus 0% for each software control. A separate decode-only reading was unavailable. [Chromium's texture selector](https://chromium.googlesource.com/chromium/src.git/%2B/refs/heads/main/media/gpu/windows/d3d11_texture_selector.cc#202) distinguishes binding the decoder output from copying it at that stage. Later composition, overlays and end-to-end zero-copy presentation remain unverified.

## Additional HEVC and format checks

A separate three-run batch using automatic decoding produced the following medians. It used independently encoded files, so its values can differ from those above.

| Codec | Private RAM MiB | Dedicated VRAM MiB | CPU | Delivered fps | Drops during measurement | Drops before measurement per run |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| AV1 | 133.7 | 299.4 | 1.10% | 59.99 | 0 | 9–12 |
| VP9 | 128.4 | 273.1 | 0.90% | 59.99 | 0 | 11–14 |
| H.264 | 130.9 | 331.6 | 1.07% | 59.98 | 0 | 7–12 |
| HEVC | 131.9 | 210.1 | 1.07% | 60.17 | 0 | 0–2 |

HEVC played and reported a platform decoder and combined codec activity. Its decoder was outside the original name list. A repeat identified `VDAVideoDecoder` and no texture binding message. All four HEVC trials failed the strict D3D11 identity check. HEVC availability and licensing can vary by device, runtime and content. The HEVC results do not establish the same D3D11 path as the other three formats.

## Conditions and reproduction

Tested 27 December 2026 on Windows 11 Pro, Ryzen 7 9800X3D, 32 GB RAM, Radeon RX 9070 XT, driver 32.0.32031.5009, WebView2 159.0.4402.78. Astra 0.1.0 executable SHA-256 was `a162f9bc0b64832a5978de0f7ad37c2bdff8a8c8f4b01e9297700cf782316727`.

The local loopback player used a silent moving pattern encoded at 3840 × 2160, 60 fps, 8-bit 4:2:0, with a target rate of 18 Mb/s and a requested 60-frame keyframe interval. The source was scaled into a 1280 × 800 window. The encoders differ in compression efficiency and have no matched-quality guarantee. Each measurement lasted four seconds after startup, a seek and warmup. The paired trials had 7–13 dropped frames per trial before the measurement. No waiting events occurred in the measured intervals. A frame crossing a sampling boundary can take the measured rate slightly above 60 fps. These windows do not establish long-session pacing, HDR, DRM, live 4K delivery or audio synchronization.

In the source checkout see `tests/README.md` for setup and commands. The test uses a loopback diagnostic endpoint in a temporary job. Only the software control gets the [Chromium decode switch](https://chromium.googlesource.com/chromium/src/%2B/317f184e/content/public/common/content_switches.cc). The application ships without decoder overrides or diagnostic ports, consistent with [Microsoft's browser flag guidance](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/webview-features-flags).
