"""Compare silent, matching sources. Optionally pair with a software decoder control."""
import argparse
import csv
from datetime import datetime, timezone
import json
from pathlib import Path
import shutil
from statistics import median
import subprocess
import tempfile

import decoder
import playback

ENCODERS = {"av1": "av1_amf", "h264": "h264_amf", "vp9": "libvpx-vp9", "hevc": "hevc_amf"}


def make(ffmpeg, probe, folder, codec, height, duration=9):
    encoder = ENCODERS[codec]
    ext = ".webm" if codec == "vp9" else ".mp4"
    target = folder / (codec + ext)
    source = f"testsrc2=size={height*16//9}x{height}:rate=60:duration={duration}"
    rate = "18M" if height == 2160 else "8M"
    preset = {
        "vp9": ["-deadline", "realtime", "-cpu-used", "8", "-row-mt", "1", "-tile-columns", "2",
                "-threads", "4", "-lag-in-frames", "0", "-minrate", rate],
        "h264": ["-quality", "speed", "-rc", "cbr", "-movflags", "+faststart"],
        "av1": ["-quality", "speed", "-rc", "cbr", "-movflags", "+faststart"],
        "hevc": ["-quality", "speed", "-rc", "cbr", "-tag:v", "hvc1", "-movflags", "+faststart"],
    }[codec]
    args = ["-hide_banner", "-nostdin", "-loglevel", "error", "-f", "lavfi", "-i", source,
            "-an", "-pix_fmt", "yuv420p", "-c:v", encoder, *preset, "-g", "60", "-b:v", rate,
            "-maxrate", rate, "-bufsize", "36M", str(target)]
    subprocess.run([ffmpeg, *args], check=True, timeout=180)
    stream = json.loads(subprocess.check_output([
        probe, "-loglevel", "error", "-select_streams", "v:0", "-show_entries",
        "stream=codec_name,width,height,avg_frame_rate,pix_fmt", "-of", "json", str(target)
    ], timeout=15))["streams"][0]
    if (stream["codec_name"], stream["width"], stream["height"], stream["avg_frame_rate"],
        stream["pix_fmt"]) != (codec, height*16//9, height, "60/1", "yuv420p"):
        raise RuntimeError(f"Unexpected encoded format {stream}")
    return target, dict(stream=stream, sha256=playback.digest(target),
                        bytes=target.stat().st_size, ffmpeg_args=args[:-1])


def summarize(trial):
    row = {key: trial[key] for key in ["codec", "run", "height", "passed"]}
    row["mode"] = trial.get("mode", "auto")
    row["decoder"] = ",".join(str(p.get("kVideoDecoderName")) for p in trial.get("players", []))
    row["texture"] = ",".join(trial.get("decoder_output_tags", []))
    row["error"] = trial.get("error")
    for key in ("private_ws_bytes", "private_commit_bytes", "dedicated_vram_bytes", "shared_gpu_memory_bytes",
                "gpu_percent", "video_codec_percent"):
        values = [s[key] for s in trial["samples"] if s.get(key) is not None]
        row[key] = median(values) if values else None
    for key in ("system_cpu_percent", "startup_drops"):
        row[key] = trial.get(key)
    for key in ("total_frames", "dropped_frames", "waiting_events", "non_dropped_fps"):
        row[key] = trial.get("foreground", {}).get(key)
    return row


def save(out, result):
    (out / "results.json").write_text(json.dumps(result, indent=2), encoding="utf-8")
    rows = [summarize(t) for t in result["runs"]]
    if rows:
        with (out / "samples.csv").open("w", newline="", encoding="utf-8") as file:
            writer = csv.DictWriter(file, fieldnames=list(rows[0]))
            writer.writeheader()
            writer.writerows(rows)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--exe", type=Path, required=True)
    p.add_argument("--out", type=Path, required=True)
    p.add_argument("--height", type=int, default=2160, choices=[1080, 2160])
    p.add_argument("--runs", type=int, default=3)
    p.add_argument("--paired", action="store_true",
                   help="Also test software decoding in separate disposable jobs, alternating order.")
    p.add_argument("--codecs", choices=ENCODERS, nargs="+", default=["av1", "h264", "vp9", "hevc"])
    a = p.parse_args()
    ffmpeg, probe = playback.ffmpeg_path(), shutil.which("ffprobe")
    if not a.exe.is_file() or not ffmpeg or not probe or a.runs < 1:
        p.error("An Astra EXE, FFmpeg with AMF and libvpx, ffprobe, and positive run count are required.")
    a.out.mkdir(parents=True, exist_ok=True)
    exe = a.exe.resolve()
    browser = decoder.Browser("Astra", exe, playback.digest(exe))
    api = decoder.Windows()
    result = dict(utc=datetime.now(timezone.utc).isoformat(), exe_sha256=browser.version,
                  fixtures={}, runs=[], failed_encodes=[])
    with tempfile.TemporaryDirectory(prefix="astra-codecs-") as temp:
        clips = {}
        for codec in dict.fromkeys(a.codecs):
            try:
                clips[codec], result["fixtures"][codec] = make(ffmpeg, probe, Path(temp), codec, a.height)
                print("Verified", codec, result["fixtures"][codec]["bytes"], flush=True)
            except (OSError, RuntimeError, subprocess.SubprocessError, ValueError) as e:
                result["failed_encodes"].append(codec)
                print("Encoder failure", codec, type(e).__name__, flush=True)
        save(a.out, result)
        for run in range(a.runs):
            names = list(clips)
            first = run % max(1, len(names))
            modes = ["auto", "software-control"] if a.paired else ["auto"]
            pairs = [(c, mode) for c in names[first:] + names[:first]
                     for mode in (modes[::-1] if run % 2 else modes)]
            for codec, mode in pairs:
                t = dict(run=run+1, codec=codec, mode=mode, height=a.height, passed=False, samples=[])
                result["runs"].append(t)
                try:
                    decoder.trial(api, browser, clips[codec], t)
                except decoder.DiagnosticError as e:
                    t.update(passed=False, error=str(e))
                except Exception as e:
                    t.update(passed=False, error=type(e).__name__)
                print(codec, mode, run+1, t.get("decoder_output_tags"), t.get("error") or t["passed"], flush=True)
                save(a.out, result)
    return int(bool(result["failed_encodes"]) or any(not t["passed"] for t in result["runs"]))


if __name__ == "__main__":
    raise SystemExit(main())
