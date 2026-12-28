"""Verify a generated 720p60 HEVC MP4 in an Astra release on Windows."""

import argparse
from datetime import datetime, timezone
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

import decoder
import playback


WIDTH, HEIGHT, FPS = 1280, 720, 60


def generate_clip(ffmpeg, ffprobe, clip):
    # Allow the shared playback fixture to seek and then observe four seconds.
    source = f"testsrc2=size={WIDTH}x{HEIGHT}:rate={FPS}:duration=9"
    args = [
        "-hide_banner", "-loglevel", "error", "-nostdin", "-f", "lavfi", "-i", source,
        "-an", "-c:v", "libx265", "-preset", "ultrafast", "-profile:v", "main",
        "-pix_fmt", "yuv420p", "-x265-params", "pools=2:frame-threads=1:log-level=error",
        "-g", str(FPS), "-b:v", "3M", "-maxrate", "3M", "-bufsize", "6M",
        "-tag:v", "hvc1", "-movflags", "+faststart",
    ]
    subprocess.run([ffmpeg, *args, clip], check=True, timeout=90)
    expected = {
        "codec_name": "hevc", "codec_type": "video", "codec_tag_string": "hvc1",
        "profile": "Main", "width": WIDTH, "height": HEIGHT, "pix_fmt": "yuv420p",
        "avg_frame_rate": f"{FPS}/1",
    }
    entries = ",".join([*expected, "level"])
    streams = json.loads(subprocess.check_output([
        ffprobe, "-v", "error", "-show_entries", f"stream={entries}", "-of", "json", clip,
    ], timeout=10)).get("streams", [])
    if len(streams) != 1 or any(streams[0].get(k) != v for k, v in expected.items()):
        raise decoder.DiagnosticError("Generated fixture did not match the requested HEVC format")
    return {
        "stream": streams[0], "sha256": playback.digest(clip),
        "bytes": clip.stat().st_size, "ffmpeg_args": args,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/wave15/hevc-live"))
    parser.add_argument("--ffmpeg", type=Path, default=playback.ffmpeg_path())
    parser.add_argument("--ffprobe", type=Path)
    args = parser.parse_args()
    if sys.platform != "win32" or not args.exe.is_file():
        parser.error("Provide an existing Windows Astra release executable")
    if not args.ffmpeg or not args.ffmpeg.is_file():
        parser.error("Provide an existing FFmpeg executable with libx265")
    if args.ffprobe is None:
        sibling = args.ffmpeg.with_name("ffprobe.exe")
        args.ffprobe = sibling if sibling.is_file() else shutil.which("ffprobe")
    if not args.ffprobe or not Path(args.ffprobe).is_file():
        parser.error("Provide an existing ffprobe executable")

    args.out.mkdir(parents=True, exist_ok=True)
    exe = args.exe.resolve()
    browser = decoder.Browser("Astra", exe, playback.digest(exe))
    trial = {"height": HEIGHT, "samples": [], "passed": False}
    report = {
        "utc": datetime.now(timezone.utc).isoformat(), "executable": str(exe),
        "exe_sha256": browser.version, "decoder_trial": trial,
    }
    phase = "fixture generation"
    try:
        with tempfile.TemporaryDirectory(prefix="astra-hevc-clip-") as folder:
            clip = Path(folder) / "hevc.mp4"
            report["fixture"] = generate_clip(args.ffmpeg, args.ffprobe, clip)
            phase = "Astra playback"
            decoder.trial(decoder.Windows(), browser, clip, trial)
    except decoder.DiagnosticError as error:
        report["error"] = {"phase": phase, "message": str(error)}
    except Exception as error:
        # Debug transport errors may carry the private fixture or debugger URL.
        report["error"] = {"phase": phase, "type": type(error).__name__}

    checks = trial.get("checks", {})
    strict_decoder_evidence = trial.pop("passed")
    frames = checks.get("frames", False)
    measured_fps = trial.get("foreground", {}).get("non_dropped_fps")
    players = trial.get("players", [])
    report["observed"] = {
        "hevc_file_playback": frames,
        "near_60_fps": frames and measured_fps is not None and 54 <= measured_fps <= 66,
        "stable_platform_decoder": (
            len(players) == 1 and not players[0].get("changed")
            and players[0].get("kIsPlatformVideoDecoder") is True
        ),
        "stable_d3d11_platform_decoder": checks.get("stable_d3d11_platform_decoder", False),
        "positive_gpu_video_activity": checks.get("decode_or_codec_activity", False),
        "strict_d3d11_evidence": strict_decoder_evidence,
    }
    passed = frames and trial.get("graceful_exit", False) and "error" not in report
    report["passed"] = passed
    result = args.out / "results.json"
    result.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(f"{'PASS' if passed else 'FAIL'} HEVC file playback. Evidence in {result}")
    return int(not passed)


if __name__ == "__main__":
    raise SystemExit(main())
