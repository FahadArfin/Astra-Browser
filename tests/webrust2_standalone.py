"""Measure the muted standalone WebRust2 player on an isolated Windows desktop.

    python -B tests/webrust2_standalone.py --exe path/to/webrust2-player.exe ^
        --url https://www.youtube.com/watch?v=8aGhZQkoFbQ --out out/player
"""

import argparse
import ctypes
from ctypes import wintypes as w
import json
import math
import os
from pathlib import Path
import sys
import time

from isolated_desktop import run_on_desktop
from site_efficiency import click_owned_video, measure, player_runtime, public_url, runner


HOST = "webrust2-player.exe"
WINDOW_CLASS = "WebRust2Player"
WINDOW_TITLE = "WebRust2 Player"
PROBE_LIMIT = 128 * 1024


def read_probe(path):
    try:
        with path.open("rb") as stream:
            content = stream.read(PROBE_LIMIT + 1)
    except FileNotFoundError:
        return []
    if len(content) > PROBE_LIMIT:
        raise RuntimeError("The player probe exceeded the evidence size limit")
    # The last write can overlap the read. Interpret complete lines only.
    rows = []
    for line in content.split(b"\n")[:-1]:
        data = json.loads(line)
        counts = ("width", "height", "totalVideoFrames", "droppedVideoFrames")
        if (
            not isinstance(data, dict)
            or type(data.get("playing")) is not bool
            or any(type(data.get(key)) is not int or data[key] < 0 for key in counts)
            or data["droppedVideoFrames"] > data["totalVideoFrames"]
            or type(data.get("currentTime")) not in (int, float)
            or not math.isfinite(data["currentTime"])
            or data["currentTime"] < 0
        ):
            raise RuntimeError("The player emitted an invalid playback probe")
        rows.append({key: data[key] for key in ("playing", "currentTime", *counts)})
    return rows


def verify_playback(samples, *, servo=False):
    result = {"status": "inconclusive", "samples": samples}
    if len(samples) < 2:
        return {**result, "reason": "Two playback observations were unavailable"}
    first, last = samples[0], samples[-1]
    dimensions = first["width"], first["height"]
    if not all(sample["playing"] for sample in samples):
        return {**result, "reason": "Playing was unconfirmed across the sample window"}
    if min(dimensions) <= 0 or any(
        (sample["width"], sample["height"]) != dimensions for sample in samples
    ):
        return {**result, "reason": "Positive video dimensions were unstable or unavailable"}
    for before, after in zip(samples, samples[1:]):
        elapsed = after["currentTime"] - before["currentTime"]
        frames = after["totalVideoFrames"] - before["totalVideoFrames"]
        dropped = after["droppedVideoFrames"] - before["droppedVideoFrames"]
        if elapsed <= 0 or not 0 <= dropped < frames:
            frames_label = "sink frame counters" if servo else "presented frames"
            return {**result, "reason": f"Video time or {frames_label} stopped advancing"}
    total = last["totalVideoFrames"] - first["totalVideoFrames"]
    dropped = last["droppedVideoFrames"] - first["droppedVideoFrames"]
    playback = {
        **result,
        "status": "video_progress_observed",
        "width": dimensions[0],
        "height": dimensions[1],
        "position_delta_seconds": round(last["currentTime"] - first["currentTime"], 3),
        "total_delta": total,
        "dropped_delta": dropped,
    }
    # The native streaming probe supplies its own elapsed clock. Media time
    # can advance at a different rate during live catch-up or playback stalls.
    clock_ms = [sample.get("elapsed_ms") for sample in samples]
    if (
        all(type(stamp) is int and 0 <= stamp < 2**53 for stamp in clock_ms)
        and all(before < after for before, after in zip(clock_ms, clock_ms[1:]))
    ):
        interval = (clock_ms[-1] - clock_ms[0]) / 1000
        playback["probe_interval_seconds"] = interval
        rate_key = "servo_sink_non_dropped_frames_per_second" if servo else "approx_presented_fps"
        playback[rate_key] = round((total - dropped) / interval, 2)
    return playback


def owned_frame(job):
    pid = job.process.pid
    if pid not in job.pids():
        raise RuntimeError("The standalone host exited before measurement completed")
    frames = [
        hwnd for hwnd in job.api.windows({pid})
        if job.api.class_name(hwnd) == WINDOW_CLASS and job.owned_title(hwnd) == WINDOW_TITLE
    ]
    if len(frames) > 1:
        raise RuntimeError("The standalone host opened more than one player window")
    return frames[0] if frames else None


def close_player(job, frame, report):
    if not frame or job.api.pid(frame) != job.process.pid or not job.post_owned(frame, 0x0010):
        return False
    if not runner.wait_for(lambda: not job.pids(), 12):
        return False
    exit_code = w.DWORD()
    get_exit = runner.define(
        ctypes.WinDLL("kernel32", use_last_error=True), "GetExitCodeProcess",
        [w.HANDLE, ctypes.POINTER(w.DWORD)],
    )
    if not get_exit(job.process.process, ctypes.byref(exit_code)):
        raise ctypes.WinError(ctypes.get_last_error())
    report["exit_code"] = exit_code.value
    return exit_code.value == 0


def observe(job, frame, args, probe, report):
    report["window"] = {"class": WINDOW_CLASS, "bounds": job.api.bounds(frame)}
    time.sleep(args.settle)
    before = read_probe(probe)
    if args.test_talk:
        def ready():
            rows = read_probe(probe)
            if rows and rows[-1]["playing"]:
                return rows
            if len(rows) >= 2 and all(
                not row["playing"] and row["currentTime"] == 0 and row["width"] > 0 and row["totalVideoFrames"] > 0
                for row in rows[-2:]
            ):
                return rows
            return None

        before = runner.wait_for(ready, 6)
        if not before:
            report["initial"] = read_probe(probe)[-2:]
            raise RuntimeError("Expected a playing video or stationary first frame in the muted YouTube embed")
    if args.test_talk and not before[-1]["playing"]:
        click_owned_video(job, frame)
        report["clicked_play"] = True

        def advancing():
            rows = read_probe(probe)
            return rows if rows and rows[-1]["playing"] else None

        before = runner.wait_for(advancing, 5)
        if not before:
            raise RuntimeError("The requested YouTube test video did not start")
    report["active"] = measure(job, frame, args.seconds, player_host=HOST)
    after = read_probe(probe)
    if after[:len(before)] != before:
        raise RuntimeError("The standalone player probe rewrote earlier observations")
    report["playback"] = verify_playback(after[max(0, len(before) - 1):])
    pids = job.pids()
    images = job.api.image_names(pids)
    verified = (
        job.process.pid in pids
        and pids == job.pids()
        and player_runtime(images, len(pids), HOST)
        and all(row["tree_verified"] for row in report["active"]["samples"])
    )
    report["runtime"] = {"verified": verified, "images_after_sampling": images}
    if not verified:
        raise RuntimeError("The measured job must contain one player host and WebView2")
    if report["active"]["valid_samples"]["private_ws_bytes"] != args.seconds:
        raise RuntimeError("Private working set was unavailable for part of the measured job")
    if report["playback"]["status"] != "video_progress_observed":
        raise RuntimeError(report["playback"]["reason"])


def run(args, report, desktop):
    browser = runner.Browser("Astra", args.exe, report["sha256"][:16])
    runner.verify_profile_policy(browser)
    profile = runner.disposable_profile()
    try:
        for name in ("temp", "local", "roaming", "home"):
            (profile / name).mkdir()
        system_root = Path(os.environ["SystemRoot"])
        env = {
            "SystemRoot": str(system_root),
            "SystemDrive": system_root.drive,
            "WINDIR": str(system_root),
            "PATH": os.pathsep.join(str(path) for path in (system_root / "System32", system_root)),
            "TEMP": str(profile / "temp"),
            "TMP": str(profile / "temp"),
            "APPDATA": str(profile / "roaming"),
            "LOCALAPPDATA": str(profile / "local"),
            "USERPROFILE": str(profile / "home"),
        }
        probe = profile / "playback.jsonl"
        argv = [str(args.exe), "--muted", "--probe", "--report", str(probe), args.url]
        if args.standard_js:
            argv.insert(1, "--standard-js")
        with runner.Job(runner.Windows(), argv, env, desktop=desktop) as job:
            frame = None
            try:
                frame = runner.wait_for(lambda: owned_frame(job), 20)
                if not frame:
                    raise RuntimeError("The owned standalone player window did not open")
                observe(job, frame, args, probe, report)
            finally:
                report["graceful_exit"] = close_player(job, frame, report)
    finally:
        report["profile_removed"] = runner.remove_profile(profile)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--url", type=public_url, required=True)
    parser.add_argument("--out", type=Path, required=True, help="new evidence directory")
    parser.add_argument("--settle", type=int, default=8, help="seconds to wait after window startup")
    parser.add_argument("--seconds", type=int, default=3, help="seconds to sample the owned job")
    parser.add_argument("--test-talk", action="store_true", help="Click the fixed JSConf embed if it awaits activation")
    parser.add_argument("--standard-js", action="store_true", help="Control launch without compact JavaScript")
    args = parser.parse_args()
    if args.test_talk and args.url != "https://www.youtube.com/watch?v=8aGhZQkoFbQ":
        parser.error("--test-talk accepts the fixed JSConf URL only")
    args.exe = args.exe.resolve()
    if sys.platform != "win32" or args.exe.name.lower() != HOST or not args.exe.is_file():
        parser.error("use a built webrust2-player.exe on Windows")
    if not 1 <= args.settle <= 60 or not 1 <= args.seconds <= 60:
        parser.error("--settle and --seconds must be between 1 and 60")
    args.out.mkdir(parents=True, exist_ok=False)
    report = {
        "started_utc": runner.timestamp(),
        "executable": args.exe.name,
        "url": args.url,
        "settle_seconds": args.settle,
        "sample_seconds": args.seconds,
        "isolated_desktop": True,
        "muted_requested": True,
        "compact_js": not args.standard_js,
        "status": "incomplete",
    }
    try:
        with args.exe.open("rb") as executable:
            report["sha256"] = runner.hashlib_file(executable)
        run_on_desktop(lambda desktop: run(args, report, desktop))
        if not report["graceful_exit"]:
            raise RuntimeError("The player job did not close cleanly after WM_CLOSE")
        if not report["profile_removed"]:
            raise RuntimeError("The disposable data directory could not be removed")
        report["status"] = "collected"
    except Exception as error:
        report["error"] = str(error)[:500]
    path = args.out / "report.json"
    path.write_text(json.dumps(report, indent=2, ensure_ascii=True) + "\n", encoding="utf-8")
    print(path, report["status"], report.get("playback", {}).get("status", "inconclusive"))
    return int(report["status"] != "collected")


if __name__ == "__main__":
    sys.exit(main())
