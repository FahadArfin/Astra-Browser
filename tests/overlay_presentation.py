"""Observe hardware overlay presents during synthetic Astra playback on Windows.

    python -B tests/overlay_presentation.py --exe target/release/astra.exe \
        --presentmon C:/tools/PresentMon.exe --out out/overlay-presentation

Use a PresentMon 2.x console executable and an account that can collect ETW.
Only the disposable WebView2 GPU process's aggregate present modes are retained.
"""

import argparse
from collections import Counter
import csv
import json
from pathlib import Path
from queue import Empty
import re
import subprocess
import sys
from urllib.parse import urlsplit
from uuid import uuid4

from media_controls import DIALOG_TEXT, MediaBrowser
import playback
from performance_settings import START_FRESH
from smoke import SmokeFailure, VK_CONTROL, VK_SHIFT
from wizard import disposable_workspace


OVERLAY_MODE = "Hardware Composed: Independent Flip"
PRESENT_TRACE_SECONDS = 3
PAGE = b"""<!doctype html><meta charset=utf-8><title>Astra overlay playback</title>
<style>body {margin:0;background:#111} video {width:100vw;height:100vh}</style>
<video muted autoplay playsinline preload=auto src="clip.mp4"></video>
<script>
const video = document.querySelector("video");
function sample(event) {
    const quality = video.getVideoPlaybackQuality();
    fetch("report", {method: "POST", keepalive: true,
        headers: {"Content-Type": "application/json"},
        body: JSON.stringify({event: event.type, visibility: document.visibilityState,
            paused: video.paused, position: video.currentTime,
            width: video.videoWidth, height: video.videoHeight,
            rendered: quality.totalVideoFrames - quality.droppedVideoFrames})
    });
}
video.addEventListener("timeupdate", sample);
video.addEventListener("error", sample);
document.addEventListener("visibilitychange", sample);
</script>"""


def gpu_pid(browser, frame):
    browser.key(frame, ord("G"), VK_CONTROL, VK_SHIFT)
    dialog = browser.dialog("GPU and memory")
    try:
        snapshot = browser.edit_text(browser.control(dialog, DIALOG_TEXT))
        pids = re.findall(r"^WebView2 GPU \(PID ([1-9]\d*)\)\s", snapshot, re.M)
        if len(pids) != 1:
            raise SmokeFailure("Expected one GPU process for the disposable WebView2 profile")
        return pids[0]
    finally:
        browser.close_statistics(dialog)


def playback_samples(events):
    observed = []
    while True:
        try:
            event = events.get_nowait()
        except Empty:
            return observed
        if event["event"] == "error":
            raise SmokeFailure("The synthetic H.264 fixture reported a playback error")
        observed.append(event)


def capture_presents(presentmon, workspace, pid):
    output = workspace / "webview2-presents.csv"
    session = [presentmon, "--session_name", f"Astra-Overlay-{uuid4().hex}"]
    try:
        capture = subprocess.run(
            [
                *session,
                "--process_id", pid,
                "--timed", str(PRESENT_TRACE_SECONDS),
                "--terminate_after_timed", "--exclude_dropped",
                "--no_track_input", "--no_track_gpu", "--no_console_stats",
                "--output_file", output,
            ],
            capture_output=True, text=True, errors="replace", timeout=12,
            creationflags=subprocess.CREATE_NO_WINDOW,
        )
    except subprocess.TimeoutExpired:
        subprocess.run(
            [*session, "--terminate_existing_session"],
            capture_output=True, timeout=5, creationflags=subprocess.CREATE_NO_WINDOW,
        )
        raise SmokeFailure("PresentMon did not finish its timed recording") from None
    if capture.returncode != 0:
        raise SmokeFailure(f"PresentMon exited with code {capture.returncode}. {capture.stderr.strip()}")

    counts = Counter()
    if not output.is_file():
        return counts
    with output.open(encoding="utf-8-sig", newline="") as stream:
        rows = csv.DictReader(stream)
        if not {"Application", "ProcessID", "PresentMode"}.issubset(rows.fieldnames or ()):
            raise SmokeFailure("PresentMon CSV did not contain process and presentation modes")
        for row in rows:
            application = row["Application"] or ""
            if row["ProcessID"] != pid or application.casefold() != "msedgewebview2.exe":
                raise SmokeFailure("PresentMon returned a row outside the selected WebView2 process")
            if not row["PresentMode"]:
                raise SmokeFailure("PresentMon returned a row without a presentation mode")
            counts[row["PresentMode"]] += 1
    return counts


def run(args, ffmpeg, report):
    with disposable_workspace() as workspace:
        clip, report["fixture"] = playback.generate(ffmpeg, 1080, workspace, "autoplay")
        with playback.fixture(clip, "autoplay", document=PAGE) as (url, events):
            browser = MediaBrowser(
                args.exe, workspace / "data", args.out, urlsplit(url).port, 12,
            )
            try:
                browser.click_task(browser.dialog("Astra setup"), START_FRESH)
                frame = browser.wait(
                    "the Astra frame with a native address edit",
                    lambda: next((window for window in browser.frames() if browser.address(window)), None),
                )
                browser.navigate(frame, url)
                browser.wait("loopback overlay playback", lambda: playback_samples(events))
                pid = gpu_pid(browser, frame)
                # Discard samples taken while the capability dialog covered the clip.
                playback_samples(events)
                before = browser.wait("foreground video before trace", lambda: playback_samples(events))[-1]
                modes = capture_presents(args.presentmon, workspace, pid)
                samples = browser.wait("foreground video after trace", lambda: playback_samples(events))
                after = samples[-1]
                advanced = after["rendered"] - before["rendered"]
                if (
                    any(
                        sample["visibility"] != "visible" or sample["paused"]
                        or (sample["width"], sample["height"]) != (1920, 1080)
                        for sample in [before, *samples]
                    )
                    or after["position"] - before["position"] < PRESENT_TRACE_SECONDS - 0.5
                    or advanced < 30
                ):
                    raise SmokeFailure("The synthetic video did not advance visibly during the trace")
                if gpu_pid(browser, frame) != pid:
                    raise SmokeFailure("The WebView2 GPU process changed during the trace")
            finally:
                browser.cleanup()

    overlay_count = modes[OVERLAY_MODE]
    if overlay_count:
        status = "process_overlay_observed"
    else:
        status = "process_overlay_not_observed" if modes else "no_displayed_presents_captured"
    report.update(
        status=status,
        presentmon_seconds=PRESENT_TRACE_SECONDS,
        webview2_gpu_pid=int(pid),
        displayed_present_modes=dict(modes),
        hardware_overlay_presents=overlay_count,
        fixture_rendered_frames_advanced=advanced,
        scope="Display presents are attributed to the WebView2 GPU process. The video surface is unidentified.",
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--presentmon", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    args.exe, args.presentmon, args.out = (path.resolve() for path in (args.exe, args.presentmon, args.out))
    if sys.platform != "win32" or not args.exe.is_file() or not args.presentmon.is_file():
        parser.error("Run on Windows with existing Astra and PresentMon console executables")
    ffmpeg = playback.ffmpeg_path()
    if ffmpeg is None:
        parser.error("FFmpeg with libx264 is required for the loopback fixture")
    args.out.mkdir(parents=True, exist_ok=True)
    report = {"executable": str(args.exe), "sha256": playback.digest(args.exe)}
    try:
        run(args, ffmpeg, report)
    except (OSError, RuntimeError, UnicodeError, csv.Error, subprocess.SubprocessError) as error:
        report.update(status="failed", error=str(error))
    result = json.dumps(report, indent=2)
    (args.out / "overlay-presentation.json").write_text(result + "\n", encoding="utf-8")
    print(result)
    return int(report["status"] in {"failed", "no_displayed_presents_captured"})


if __name__ == "__main__":
    sys.exit(main())
