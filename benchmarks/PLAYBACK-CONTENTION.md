# Local playback beside a bounded Direct3D 11 render

The companion compares the same generated, silent 1080p60 H.264 clip in fresh Astra profiles. One leg plays it by itself. The other starts a headless Direct3D 11 render helper shortly after the first browser sample. The helper draws six blended layers into one 960 × 540 render target for five seconds. It submits at most one frame every 34 ms, waits for each GPU batch to complete, and has no window or swap chain. The harness sends no keyboard or pointer input. It uses a loopback fixture and closes its own browser window after each leg.

Build the helper in a disposable working directory from an x64 Visual Studio Developer PowerShell with the Windows SDK. Set `$repo` to the Astra source directory. Use a fresh evidence directory and a release Astra executable on an otherwise quiet interactive desktop.

```powershell
cl /nologo /std:c++17 /EHsc /W4 /O2 "$repo/benchmarks/d3d_playback_load.cpp" /Fe:d3d_playback_load.exe /link d3d11.lib d3dcompiler.lib
python -B "$repo/tests/playback_contention.py" --exe $astra --load-exe (Resolve-Path ./d3d_playback_load.exe) --out ./playback-pair
```

The test needs FFmpeg with libx264 and the same Python WebSocket dependency as [the decoder diagnostic](../tests/README.md#decoder-comparison). The default is one short screening pair. Use `--pairs 3` to alternate order and report the median paired deltas when all pairs qualify. Keep Astra visible and foreground throughout both legs. The fixture requires the browser's D3D11 platform decoder, delivered 1920 × 1080 video, clean shutdown and matching browser, GPU node, window size and observed background process counts. The loaded leg additionally requires two positive in-window Windows GPU Engine samples with activity from both workloads, with Astra's video engine and the helper's 3D engine attributed to the same adapter LUID and physical node. Coverage varies by driver. Exit code 2 means the requested comparison is incomplete.

Each pair records the frame delivery rate, dropped frames, waiting events, media clock speed, video frame callback p95 interval, job CPU usage, and available video/GPU/VRAM counters. Whole-interval playback measurements can include the render helper's initialization. GPU samples are approximately one second apart. These results describe the bounded generated workload. A game, its swap chain, fullscreen/occlusion, audio, and gameplay input still require a separate authorized test.

[Direct3D 11 query completion documentation](https://learn.microsoft.com/en-us/windows/win32/api/d3d11/nf-d3d11-id3d11devicecontext-getdata)
