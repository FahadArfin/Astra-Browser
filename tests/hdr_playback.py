"""Play matched 10-bit SDR and PQ AV1 fixtures in the Windows Astra release.

    python -B tests/hdr_playback.py --exe target/release/astra.exe

Add --expect-display high to require a high CSS video-dynamic-range result.
The test verifies encoded color metadata, accelerated playback and live frame
color. It records the decoder's texture selections, frame format when exposed,
CSS capability signals, and private working set. Physical display output
requires a separate measurement.
"""

import argparse
import re
from datetime import datetime, timezone
import json
from pathlib import Path
import shutil
from statistics import median
import subprocess
import sys
import tempfile

import decoder
import playback


WIDTH, HEIGHT, FPS = 1280, 720, 30
COLORS = {
    "sdr": ("bt709", "bt709", "bt709"),
    "pq": ("bt2020", "smpte2084", "bt2020nc"),
}
TRACK_COLORS = {
    "sdr": {"primaries": "BT709", "transfer": "BT709", "matrix": "BT709", "range": "LIMITED"},
    "pq": {"primaries": "BT2020", "transfer": "SMPTEST2084", "matrix": "BT2020_NCL",
           "range": "LIMITED"},
}
FRAME_COLORS = {
    "sdr": {"primaries": "bt709", "transfer": "bt709", "matrix": "bt709", "full_range": False},
    "pq": {"primaries": "bt2020", "transfer": "pq", "matrix": "bt2020-ncl", "full_range": False},
}
TEN_BIT_FRAME_FORMATS = ("I420P10", "I422P10", "I444P10")


def generate(ffmpeg, ffprobe, clip, signal):
    primaries, transfer, matrix = COLORS[signal]
    # Realtime libaom builds can omit the sequence-header color description
    # despite writing the MP4 colr atom. Signal the same tuple in both.
    cp, trc, coeff = {"sdr": (1, 1, 1), "pq": (9, 16, 9)}[signal]
    metadata = f"av1_metadata=color_primaries={cp}:transfer_characteristics={trc}:matrix_coefficients={coeff}:color_range=tv"
    source = f"testsrc2=size={WIDTH}x{HEIGHT}:rate={FPS}:duration=9"
    args = [
        "-hide_banner", "-loglevel", "error", "-nostdin", "-f", "lavfi", "-i", source,
        "-an", "-pix_fmt", "yuv420p10le", "-c:v", "libaom-av1", "-usage", "realtime",
        "-cpu-used", "8", "-threads", "4", "-row-mt", "1", "-g", str(FPS), "-crf", "36", "-b:v", "0",
        "-color_primaries", primaries, "-color_trc", transfer, "-colorspace", matrix,
        "-color_range", "tv", "-bsf:v", metadata, "-movflags", "+faststart+write_colr",
    ]
    subprocess.run([ffmpeg, *args, clip], check=True, timeout=90)
    expected = {
        "codec_name": "av1", "codec_type": "video", "codec_tag_string": "av01",
        "profile": "Main", "width": WIDTH, "height": HEIGHT, "pix_fmt": "yuv420p10le",
        "avg_frame_rate": f"{FPS}/1", "color_primaries": primaries, "color_transfer": transfer,
        "color_space": matrix, "color_range": "tv",
    }
    entries = ",".join(expected)
    streams = json.loads(subprocess.check_output([
        ffprobe, "-v", "error", "-show_entries", f"stream={entries}", "-of", "json", clip,
    ], timeout=10)).get("streams", [])
    # FFprobe builds can omit primaries and transfer in -show_streams.
    # Inspect the encoded AV1 sequence header itself, including every repeated
    # description in the first packet, and reject conflicting container tags.
    trace = subprocess.run([
        ffmpeg, "-hide_banner", "-nostdin", "-i", clip, "-map", "0:v:0", "-frames:v", "1",
        "-c:v", "copy", "-bsf:v", "trace_headers", "-f", "null", "-",
    ], stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, timeout=8, check=True)
    header = {}
    for tag, number in (("color_description_present_flag", 1), ("color_primaries", cp),
                        ("transfer_characteristics", trc), ("matrix_coefficients", coeff)):
        values = re.findall(rf"\b{tag}\s+[01]+\s*=\s*(\d+)", trace.stderr.decode("utf8", "replace"))
        if set(values) != {str(number)}:
            raise decoder.DiagnosticError(f"Generated {signal} AV1 header failed {tag} verification")
        header[tag] = int(values[0])
    mismatch = {key: (wanted, streams[0].get(key)) for key, wanted in expected.items()
                if len(streams) == 1 and streams[0].get(key) != wanted
                and not (key in ("color_primaries", "color_transfer") and key not in streams[0])}
    if len(streams) != 1 or mismatch:
        raise decoder.DiagnosticError(
            f"Generated {signal} fixture did not match its AV1 format. Streams {len(streams)}, expected/actual {mismatch}"
        )
    return {"stream": streams[0], "sequence_header": header, "ffmpeg_args": args, "bytes": clip.stat().st_size,
            "sha256": playback.digest(clip)}


def stable_range(samples, field):
    observations = {sample[field] for sample in samples}
    if len(samples) != len(decoder.COLOR_PROBE_IDS):
        return "unavailable"
    return observations.pop() if len(observations) == 1 else "changed"


def assess(result, signal, expected_display):
    checks = result.get("checks", {})
    observed_fps = result.get("foreground", {}).get("non_dropped_fps", 0)
    samples = result.get("color_samples", [])
    frames = [sample["frame"] for sample in samples if sample["frame"]["status"] == "observed"]
    timestamps = [frame["timestamp_us"] for frame in frames]
    progressing_frames = (len(frames) == len(decoder.COLOR_PROBE_IDS) and None not in timestamps
                          and timestamps[1] > timestamps[0])
    formats = {frame["format"] for frame in frames}
    result["observed_playback_frame_format"] = formats.pop() if progressing_frames and len(formats) == 1 else None
    result["display_capabilities"] = {field: stable_range(samples, field)
                                      for field in ("display_range", "video_dynamic_range")}
    video_range = result["display_capabilities"]["video_dynamic_range"]
    track = result.get("video_track", {})
    result["reported_track_color_matches_fixture"] = (
        track.get("color") == TRACK_COLORS[signal] if track.get("status") == "reported" else None
    )
    selections = result.get("decoder_format_selections", [])
    result["last_decoder_texture_selection"] = selections[-1] if selections else None

    playback_checks = {
        "foreground_video_progress": checks.get("frames", False) and .9 * FPS <= observed_fps <= 1.1 * FPS,
        "stable_d3d11_platform_decoder": checks.get("stable_d3d11_platform_decoder", False),
        "decode_or_codec_activity": checks.get("decode_or_codec_activity", False),
        "graceful_exit": result.get("graceful_exit", False),
    }
    color_matches = progressing_frames and all(frame["color"] == FRAME_COLORS[signal] for frame in frames)
    result["accelerated_playback_passed"] = "error" not in result and all(playback_checks.values())
    result["decoded_color_playback_passed"] = result["accelerated_playback_passed"] and color_matches
    result["hdr_checks"] = {
        **playback_checks,
        "frame_color_matches_fixture": color_matches,
        "ten_bit_playback_frame": result["observed_playback_frame_format"] in TEN_BIT_FRAME_FORMATS,
        "known_video_dynamic_range": video_range in ("standard", "high"),
    }
    if expected_display is not None:
        result["hdr_checks"]["expected_video_dynamic_range"] = video_range == expected_display
    result["passed"] = "error" not in result and all(result["hdr_checks"].values())

    # WindowsMetrics leaves private working set unavailable if even one job
    # process was missed. Keep the denominator visible in the raw samples.
    complete = [
        sample["private_ws_bytes"] for sample in result["samples"]
        if sample["private_ws_bytes"] is not None
        and sample["private_ws_processes_sampled"] == sample["process_count"]
    ]
    result["private_resident_ram"] = {
        "complete_samples": len(complete), "total_samples": len(result["samples"]),
        "median_bytes": median(complete) if complete else None,
    }


def verify(args, report):
    browser = decoder.Browser("Astra", args.exe, report["exe_sha256"])
    api = decoder.Windows()
    with tempfile.TemporaryDirectory(prefix="astra-hdr-fixtures-") as directory:
        clips = {}
        for signal in COLORS:
            clip = Path(directory) / f"{signal}.mp4"
            report["fixtures"][signal] = generate(args.ffmpeg, args.ffprobe, clip, signal)
            clips[signal] = clip
        for signal, clip in clips.items():
            result = report["runs"][signal] = {"height": HEIGHT, "samples": [], "passed": False}
            try:
                decoder.trial(api, browser, clip, result, report_track_color=True)
            except decoder.DiagnosticError as error:
                result["error"] = str(error)
            except Exception as error:
                # Transport exceptions can carry the private fixture URL.
                result["error"] = type(error).__name__
            assess(result, signal, args.expect_display)

    sdr, pq = (report["runs"][signal] for signal in COLORS)
    sdr_range, pq_range = (run["display_capabilities"]["video_dynamic_range"] for run in (sdr, pq))
    report["stable_video_dynamic_range"] = sdr_range in ("standard", "high") and sdr_range == pq_range
    report["accelerated_playback_passed"] = all(run["accelerated_playback_passed"] for run in (sdr, pq))
    report["decoded_color_playback_passed"] = all(run["decoded_color_playback_passed"] for run in (sdr, pq))
    report["passed"] = sdr["passed"] and pq["passed"] and report["stable_video_dynamic_range"]
    medians = [result["private_resident_ram"]["median_bytes"] for result in (sdr, pq)]
    if report["decoded_color_playback_passed"] and all(value is not None for value in medians):
        report["pq_minus_sdr_median_private_ws_bytes"] = medians[1] - medians[0]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/hdr-playback"))
    parser.add_argument("--ffmpeg", type=Path, default=playback.ffmpeg_path())
    parser.add_argument("--ffprobe", type=Path)
    parser.add_argument("--expect-display", choices=("standard", "high"),
                        help="require the CSS video-dynamic-range capability to match")
    args = parser.parse_args()
    args.exe = args.exe.resolve()
    if sys.platform != "win32" or not args.exe.is_file():
        parser.error("Provide an existing Windows Astra executable")
    if not args.ffmpeg or not args.ffmpeg.is_file():
        parser.error("Provide an FFmpeg executable with libaom-av1")
    if args.ffprobe is None:
        sibling = args.ffmpeg.with_name("ffprobe.exe")
        args.ffprobe = sibling if sibling.is_file() else shutil.which("ffprobe")
    if not args.ffprobe or not Path(args.ffprobe).is_file():
        parser.error("Provide an ffprobe executable")

    args.out.mkdir(parents=True, exist_ok=True)
    report = {
        "utc": datetime.now(timezone.utc).isoformat(), "exe_sha256": playback.digest(args.exe),
        "scope": "Source color, decoder selections, frame metadata and CSS display capabilities",
        "physical_display_output": "unmeasured",
        "expected_display_range": args.expect_display, "passed": False, "fixtures": {}, "runs": {},
    }
    try:
        verify(args, report)
    except decoder.DiagnosticError as error:
        report["error"] = str(error)
    except (OSError, subprocess.SubprocessError, ValueError) as error:
        report["error"] = type(error).__name__
    artifact = args.out / "results.json"
    artifact.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(f"{'PASS' if report.get('decoded_color_playback_passed') else 'FAIL'} paired accelerated AV1 color playback.")
    print(f"{'PASS' if report['passed'] else 'INCOMPLETE'} verified frame format and video-plane capability. "
          f"Evidence in {artifact}")
    return int(not report["passed"])


if __name__ == "__main__":
    raise SystemExit(main())
