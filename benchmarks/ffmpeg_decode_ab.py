"""Compare FFmpeg D3D decode paths with native frames and a paced null sink."""

from __future__ import annotations

import argparse
import hashlib
from itertools import combinations
import json
from pathlib import Path
import re
import statistics
import subprocess
import sys
import time


ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tests"))
from playback import ffmpeg_path
from counters import WindowsMetrics


ORDER = (("h264", "d3d11", 0), ("h264", "d3d12", 0), ("av1", "d3d12", 0), ("av1", "d3d11", 0))
TUNED_ORDER = (("av1", "d3d11", 4), ("av1", "d3d12", 4), ("av1", "vulkan", 4), ("h264", "vulkan", 0))
METRICS = (
    "private_ws_bytes",
    "private_commit_bytes",
    "dedicated_vram_bytes",
    "shared_gpu_memory_bytes",
    "video_codec_percent",
    "video_decode_percent",
)
GPU_INSTANCE = re.compile(r"pid_(\d+)_luid_0x([\da-f]+)_0x([\da-f]+)_phys_(\d+)(?:#\d+)?", re.I)
OUTPUT_VIDEO = re.compile(r"Video: wrapped_avframe, (?:\d+ reference frames?, )?(\w+)(?:\(|,)[^\r\n]*\b1920x1080\b")
INPUT_FRAMES = re.compile(r"Input stream #0:0 \(video\):[^\r\n]*\b(\d+) frames decoded\b")
DECODE_ERRORS = re.compile(r"Input stream #0:0 \(video\):[^\r\n]*\b(\d+) decode errors?\b")
OUTPUT_FRAMES = re.compile(r"Output stream #0:0 \(video\):[^\r\n]*\b(\d+) frames encoded\b")
DEVICE = re.compile(r"\[(D3D1[12]VA) @ [\da-f]+\] \[info\] Using device ([\da-f]+:[\da-f]+) \(([\w .+-]+)\)\.", re.I)
VULKAN_DEVICE = re.compile(r"\[Vulkan @ [\da-f]+\] \[verbose\] Using device: ([\w .+-]+)")


def arguments(codec, pixel_format, adapter, fixture, extra_frames):
    accelerator = "vulkan" if pixel_format == "vulkan" else f"{pixel_format}va"
    return [
        "-hide_banner", "-loglevel", "repeat+level+verbose", "-nostdin", "-nostats",
        "-progress", "pipe:1", "-stats_period", "1", "-xerror",
        "-abort_on", "empty_output+empty_output_stream", "-noauto_conversion_filters",
        "-init_hw_device", f"{accelerator}=decode:{adapter}",
        "-hwaccel", accelerator, "-hwaccel_device", "decode",
        "-hwaccel_output_format", pixel_format,
        "-threads", "1", "-extra_hw_frames", str(extra_frames), "-c:v", codec,
        "-readrate", "1", "-readrate_initial_burst", "0", "-readrate_catchup", "1",
        "-i", str(fixture), "-map", "0:v:0", "-an", "-sn", "-dn",
        "-filter_threads", "1", "-noautoscale", "-fps_mode", "passthrough",
        "-threads:v", "1", "-c:v", "wrapped_avframe", "-pix_fmt", f"+{pixel_format}",
        "-f", "null", "-",
    ]


def adapter_luids(metrics, pid):
    # Use the same PDH collection already acquired by WindowsMetrics.sample().
    rows = metrics._gpu._array("dedicated_vram_bytes") or []
    return sorted({
        (int(instance[2], 16) << 32) | int(instance[3], 16)
        for name, size in rows
        if size is not None and size > 0
        if (instance := GPU_INSTANCE.fullmatch(name)) and int(instance[1]) == pid
    })


def run(ffmpeg, codec, pixel_format, adapter, fixture, output, expected_luid, extra_frames):
    command = [str(ffmpeg), *arguments(codec, pixel_format, adapter, fixture, extra_frames)]
    samples = []
    log_path = output / f"{codec}-{pixel_format}.private.log"
    progress_path = output / f"{codec}-{pixel_format}.private.progress"
    with WindowsMetrics() as metrics, log_path.open("wb") as log_file, progress_path.open("wb") as progress_file:
        metrics.sample(())
        start = time.perf_counter()
        with subprocess.Popen(command, stdout=progress_file, stderr=log_file) as process:
            try:
                for second in range(1, 10):
                    try:
                        process.wait(timeout=max(0.0, start + second - time.perf_counter()))
                        break
                    except subprocess.TimeoutExpired:
                        sample = metrics.sample({process.pid})
                        sample["adapter_luids"] = adapter_luids(metrics, process.pid)
                        sample["elapsed_s"] = round(time.perf_counter() - start, 3)
                        samples.append(sample)
                exit_code = process.wait(timeout=2)
            except BaseException:
                process.kill()
                process.wait()
                raise
        elapsed = time.perf_counter() - start

    with fixture.open("rb") as file:
        fixture_hash = hashlib.file_digest(file, "sha256").hexdigest()
    record = {
        "codec": codec, "input_sha256": fixture_hash, "adapter_index": adapter,
        "arguments": arguments(codec, pixel_format, adapter, "<fixture>", extra_frames),
        "elapsed_s": round(elapsed, 3), "exit_code": exit_code, "samples": samples,
    }
    return analyze(record, codec, pixel_format, output, expected_luid)


def analyze(record, codec, pixel_format, output, expected_luid):
    log_path = output / f"{codec}-{pixel_format}.private.log"
    progress_path = output / f"{codec}-{pixel_format}.private.progress"
    log = log_path.read_text(encoding="utf-8", errors="replace")
    progress = {}
    midstream_frames = []
    for line in progress_path.read_text(encoding="utf-8", errors="replace").splitlines():
        key, sep, value = line.partition("=")
        if sep:
            progress[key] = value.strip()
            if key == "progress" and value.strip() == "continue":
                midstream_frames.append(int(progress["frame"]))
    frame_steps = [last - first for first, last in zip(midstream_frames, midstream_frames[1:])]
    input_counts = [int(count) for count in INPUT_FRAMES.findall(log)]
    decode_errors = [int(count) for count in DECODE_ERRORS.findall(log)]
    output_counts = [int(count) for count in OUTPUT_FRAMES.findall(log)]
    samples = record["samples"]
    luids = sorted({luid for sample in samples for luid in sample["adapter_luids"]})
    formats = sorted(set(OUTPUT_VIDEO.findall(log)))
    devices = sorted(set(DEVICE.findall(log)))
    vulkan_devices = sorted(set(VULKAN_DEVICE.findall(log)))
    matching_device_log = (
        len(vulkan_devices) == 1 if pixel_format == "vulkan"
        else len(devices) == 1 and devices[0][0].casefold() == f"{pixel_format}va"
    )
    errors = len(re.findall(r"\[(?:error|fatal|panic)\]", log, re.I))
    conversions = len(re.findall(r"\bhwdownload\b|auto-inserting filter|\bauto_scale_\d+\b", log, re.I))
    medians = {}
    for key in METRICS:
        observed = [sample[key] for sample in samples if sample[key] is not None]
        medians[key] = statistics.median(observed) if observed else None
    checks = {
        "successful_exit": record["exit_code"] == 0 and errors == 0 and decode_errors == [0],
        "native_output": formats == [pixel_format] and conversions == 0,
        "exact_frame_counts": input_counts == [300] and output_counts == [300] and progress.get("frame") == "300",
        "no_drop_or_duplication": progress.get("drop_frames") == "0" and progress.get("dup_frames") == "0",
        "progress_complete": progress.get("progress") == "end",
        "single_adapter": len(luids) == 1 and (expected_luid is None or luids == [expected_luid])
            and matching_device_log,
        "four_memory_samples": sum(sample["private_ws_bytes"] is not None for sample in samples) >= 4,
        # Demux read-rate limits steady input. The first progress update includes a startup lead.
        "midstream_paced": 4.3 <= record["elapsed_s"] <= 6.2 and len(frame_steps) >= 2
            and all(54 <= step <= 66 for step in frame_steps),
    }
    return {
        **record, "pass": all(checks.values()), "checks": checks, "adapter_luids": luids,
        "backend": pixel_format, "extra_hw_frames": int(record["arguments"][record["arguments"].index("-extra_hw_frames") + 1]),
        "devices": [{"api": api, "pci_vendor_device": pci, "name": name} for api, pci, name in devices],
        "vulkan_devices": vulkan_devices,
        "vulkan_video_decode_extension": f"Using device extension VK_KHR_video_decode_{codec}" in log,
        "vulkan_out_of_device_memory": "VK_ERROR_OUT_OF_DEVICE_MEMORY" in log,
        "output_pixel_formats": formats, "progress_frames": midstream_frames, "progress_frame_steps": frame_steps,
        "decoded_frames": input_counts, "encoded_frames": output_counts, "decode_errors": decode_errors,
        "progress": {key: progress.get(key) for key in ("frame", "drop_frames", "dup_frames", "progress", "out_time_us")},
        "error_lines": errors, "conversion_lines": conversions,
        "d3d12_reference_pool_exhausted": "No space for new Reference frame!" in log,
        "median": medians,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ffmpeg", type=Path, default=ffmpeg_path())
    parser.add_argument("--adapter", type=int, default=0)
    parser.add_argument("--expected-luid", type=lambda value: int(value, 0))
    parser.add_argument("--fixtures", type=Path, default=ROOT / "out/d3d-decode-ab")
    parser.add_argument("--output", type=Path, default=ROOT / "out/ffmpeg-decode-ab")
    parser.add_argument("--tuned", action="store_true", help="Compare AV1 with four extra hardware frames and add a Vulkan H.264 control")
    parser.add_argument("--recheck", action="store_true", help="Revalidate existing logs and saved samples with no decode")
    args = parser.parse_args()
    if args.tuned:
        args.output = args.output / "tuned"
    result_path = args.output / "results.json"
    if not args.recheck and args.output.exists() and any(args.output.iterdir()):
        parser.error("Use a fresh directory for FFmpeg reports")
    if args.recheck:
        saved = json.loads(result_path.read_text(encoding="utf-8"))
        report = {"ffmpeg": saved["ffmpeg"], "runs": []}
    else:
        if not args.ffmpeg or not args.ffmpeg.is_file():
            parser.error("Specify a trusted FFmpeg executable with D3D11VA and D3D12VA support")
        if any(not (args.fixtures / f"pattern-{codec}.mp4").is_file() for codec in ("h264", "av1")):
            parser.error("Supply a fixture directory with pattern-h264.mp4 and pattern-av1.mp4")
        args.output.mkdir(exist_ok=True, parents=True)
        version = subprocess.check_output([str(args.ffmpeg), "-version"], text=True).splitlines()[0]
        report = {"ffmpeg": version, "runs": []}
    for index, (codec, pixel_format, extra_frames) in enumerate(TUNED_ORDER if args.tuned else ORDER):
        if args.recheck:
            record = saved["runs"][index]
            if record["arguments"] != arguments(codec, pixel_format, args.adapter, "<fixture>", extra_frames):
                parser.error("The saved run does not match the requested command and adapter")
            result = analyze(record, codec, pixel_format, args.output, args.expected_luid)
        else:
            result = run(args.ffmpeg, codec, pixel_format, args.adapter, args.fixtures / f"pattern-{codec}.mp4",
                         args.output, args.expected_luid, extra_frames)
        report["runs"].append(result)
        failures = [key for key, passed in result["checks"].items() if not passed]
        print(f"{codec} {pixel_format} {failures or 'pass'}", flush=True)
        if not args.recheck:
            result_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    report["comparable_pairs"] = [
        {"codec": left["codec"], "backends": [left["backend"], right["backend"]]}
        for left, right in combinations(report["runs"], 2)
        if left["pass"] and right["pass"] and left["codec"] == right["codec"]
        and left["input_sha256"] == right["input_sha256"] and left["adapter_luids"] == right["adapter_luids"]
        and left["extra_hw_frames"] == right["extra_hw_frames"]
    ]
    report["pass"] = all(result["pass"] for result in report["runs"])
    result_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return 0 if report["pass"] else 1


if __name__ == "__main__":
    sys.exit(main())
