# FFmpeg hardware decode memory control

FFmpeg 9.0 Gyan full build decoded synthetic 1920 × 1080, 60 fps, 300-frame MP4s on an AMD Radeon RX 9070 XT. Both Direct3D backends reported PCI ID `1002:7550`. Every complete run showed WDDM adapter LUID `78451` and used four samples, approximately one second apart, from `benchmarks/counters.py`.

The FFmpeg commands use one decoder and filter thread, disable automatic conversions, require native hardware frames at the `wrapped_avframe` output, and send them to the null muxer. Progress confirms 300 output frames with zero dropped or duplicated frames in each complete run. Decoder logs also show 300 decoded frames and zero decode errors for those runs. Output setup and per-run format are verified from verbose logs. With `-readrate 1`, the first progress update showed about 90 frames and later one-second intervals showed 60–62 frames. The five seconds of media finished in 4.59–4.64 seconds of process wall time. These are paced decode measurements with a startup lead.

| Codec | Decoder API | Extra hardware frames | Private WS (MiB) | Private commit (MiB) | Dedicated GPU (MiB) | Shared GPU (MiB) | Combined codec engine |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| H.264 | D3D11VA | 0 | 26.84 | 117.68 | 88.64 | 4.31 | 16.90% |
| H.264 | D3D12VA | 0 | 47.51 | 194.04 | 146.32 | 18.69 | 19.35% |
| AV1 | D3D11VA | 0 | 20.25 | 124.23 | 113.14 | 4.56 | 11.67% |
| AV1 | D3D11VA | 4 | 20.28 | 124.21 | 113.14 | 4.56 | 12.19% |

For H.264, D3D12VA used 20.67 MiB more private working set and 76.36 MiB more private commit. Dedicated and shared GPU usage were also higher. Private working set measures resident private CPU pages. Private commit and GPU allocation counters track other resources. Windows exposed a combined codec engine for this adapter.

AV1 D3D12VA established `d3d12` output and then logged `No space for new Reference frame!`. It reached 17 frames with zero extra hardware frames and 11 frames with four extra hardware frames. Neither attempt reached the first memory sample.

Both Vulkan Video attempts named the RX 9070 XT and enabled their corresponding Vulkan Video decode extensions. FFmpeg reported `VK_ERROR_OUT_OF_DEVICE_MEMORY` in `vulkan_pool_alloc` while allocating hardware frame memory. Neither run produced a frame or reached the first Windows sample, so adapter LUID and steady memory usage are unavailable. The error identifies the failed allocation. It does not measure total VRAM availability. These FFmpeg commands use Vulkan Video directly. DXVK was outside this measurement.

The experiment covers one short trial per configuration on one machine. It measures the FFmpeg decoder and null-output pipeline, so browser presentation, D3D11 texture interop, and long-running behavior require separate measurements.

## Reproduce

Run from the checkout root with Windows, Python 3.11 or newer, and a trusted FFmpeg build that supports these APIs. `ffmpeg_decode_ab.py` uses the existing playback script's FFmpeg resolver. Generate the [two clips](D3D-DECODE.md#reproduce) first. Replace the example adapter identifier with the LUID of the selected device or omit the identity argument. Use `--ffmpeg` to specify a trusted runtime explicitly and `--fixtures` to supply the directory containing the original synthetic clips. Choose `--adapter` for the desired adapter index and optionally use `--expected-luid` to enforce the measured Windows identity. `--output` chooses the local results directory.

```powershell
python -B benchmarks/ffmpeg_decode_ab.py --expected-luid 78451
python -B benchmarks/ffmpeg_decode_ab.py --expected-luid 78451 --tuned
```

The primary run alternates API order between codecs. The tuned run compares the extra-frame AV1 configurations and checks Vulkan Video for both codecs. A nonzero status indicates that at least one run failed validation. The sanitized `results.json` lists individual results and comparable pairs. `--recheck` recomputes validation from existing captures without launching FFmpeg. Files ending in `.private.log` and `.private.progress` are local captures and may contain machine-specific details.
