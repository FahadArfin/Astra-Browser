"""Move playing video between two Windows monitors on a private test desktop."""

import argparse
from datetime import datetime, timezone
import json
from pathlib import Path
import sys
import tempfile
import time

import playback
from compositing_live import session
from decoder import DiagnosticError, require_owned, target
from isolated_desktop import run_on_desktop
from video_switch import MonitorTrip
import runner


MONITOR_COUNT = 80  # SM_CMONITORS, excluding invisible pseudo-monitors.
SIZE = [1920, 1080]
SAMPLE_SECONDS = 1.5
LAYOUTS = ("windowed_1080", "secondary_1080", "returned_1080")

PAGE = b"""<!doctype html><meta charset=utf-8><title>Astra monitor move fixture</title>
<link rel="icon" href="data:,">
<style>body{margin:0;background:#000} video{display:block;width:100vw;height:100vh}</style>
<video muted playsinline preload="none"></video>
<script>
const player = document.querySelector('video');
const identity = crypto.randomUUID();
let frames = 0, frameTime = null, pauses = 0, seeks = 0, hides = 0;
player.addEventListener('pause', () => ++pauses);
player.addEventListener('seeking', () => ++seeks);
document.addEventListener('visibilitychange', () => { if (document.hidden) ++hides; });
player.requestVideoFrameCallback(function presented(_now, frame) {
    ++frames;
    frameTime = frame.mediaTime;
    player.requestVideoFrameCallback(presented);
});
async function playFixture() {
    player.src = 'clip.mp4';
    await player.play();
    return !player.paused;
}
function sampleFixture() {
    return {
        identity, frames, frameTime, pauses, seeks, hides,
        playing: !document.hidden && !player.paused && !player.ended
            && !player.error && player.readyState >= 2,
        size: [player.videoWidth, player.videoHeight],
        position: player.currentTime,
        dropped: player.getVideoPlaybackQuality().droppedVideoFrames,
    };
}
</script>"""


def observe_stage(job, hwnd, trip, stage, sample, previous):
    area = trip.target if stage == "secondary_1080" else trip.source

    def in_place():
        return (job.api.pid(hwnd) == job.process.pid
                and job.api.visible(hwnd) and not job.api.minimized(hwnd)
                and trip.matches(job, hwnd, stage) and job.api.monitor_bounds(hwnd) == area)

    moved = time.monotonic()
    if previous is not None:
        trip.place(job, hwnd, stage)
        if not runner.wait_for(in_place, 3):
            raise DiagnosticError(f"Astra did not move entirely onto the intended monitor in {stage}")
    settled_ms = round((time.monotonic() - moved) * 1000)

    def observe():
        if not in_place():
            raise DiagnosticError(f"The owned Astra window left its intended monitor in {stage}")
        state = sample()
        if not in_place():
            raise DiagnosticError(f"The Astra window moved during the video sample in {stage}")
        return state

    before = observe()
    # Use the last sample on the previous monitor as the continuity baseline.
    original = previous if previous is not None else before
    deadline = time.monotonic() + SAMPLE_SECONDS
    current = before
    while True:
        if (current["identity"] != original["identity"]
                or any(current[key] != original[key] for key in ("pauses", "seeks", "hides"))
                or any(current[key] < original[key] for key in ("frames", "frameTime", "position", "dropped"))):
            raise DiagnosticError(f"The video was replaced or interrupted in {stage}")
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            break
        time.sleep(min(0.2, remaining))
        current = observe()
    frames = current["frames"] - before["frames"]
    media_seconds = current["position"] - before["position"]
    frame_seconds = current["frameTime"] - before["frameTime"]
    if frames < 2 or min(media_seconds, frame_seconds) < 1:
        raise DiagnosticError(f"The fixture's time and video frames did not advance in {stage}")
    return current, {
        "monitor_bounds": area,
        "window_bounds": job.api.bounds(hwnd),
        "window_dpi": trip.dpi(hwnd),
        "settled_ms": settled_ms,
        "frame_callbacks": frames,
        "media_seconds": round(media_seconds, 3),
        "presented_media_seconds": round(frame_seconds, 3),
        "dropped_frames": current["dropped"] - before["dropped"],
    }


def exercise(job, port, url, report):
    if not runner.wait_for(lambda: job.api.loopback_listener_owned(port, job.pids()), 10):
        raise DiagnosticError("No job-owned IPv4 loopback WebView2 listener appeared")
    endpoint = runner.wait_for(lambda: target(job, port, url), 5)
    hwnd = runner.wait_for(lambda: job.main_window("Astra"), 5)
    if not endpoint or not hwnd or job.api.pid(hwnd) != job.process.pid:
        raise DiagnosticError("The fixture WebView or its job-owned Astra frame was unavailable")
    initial = job.api.bounds(hwnd)
    if initial is None:
        raise DiagnosticError("Could not read the initial Astra window bounds")
    trip = MonitorTrip(hwnd, initial)
    if trip.destination is None:
        raise DiagnosticError("A second distinct monitor is required on the private desktop")

    with session(job, port, endpoint) as page:
        if not runner.wait_for(lambda: page.evaluate("typeof playFixture === 'function'"), 3):
            raise DiagnosticError("The local video fixture did not initialize")
        play = page.call("Runtime.evaluate", {
            "expression": "playFixture()", "returnByValue": True, "awaitPromise": True,
        })
        if play.get("result", {}).get("value") is not True:
            raise DiagnosticError("The synthetic video did not start")

        def playing_state():
            state = page.evaluate("sampleFixture()")
            return (state if state and state["playing"] and state["size"] == SIZE
                    and state["frames"] > 0 and state["frameTime"] is not None else None)

        def sample():
            state = playing_state()
            if state is None:
                raise DiagnosticError("The private desktop did not supply ongoing playing video frames")
            return state

        if not runner.wait_for(playing_state, 3):
            raise DiagnosticError("No visible video frame was observed on the private desktop")
        previous = None
        for stage in LAYOUTS:
            previous, result = observe_stage(job, hwnd, trip, stage, sample, previous)
            report["stages"][stage] = result
        require_owned(job, port)
        if target(job, port, url) != endpoint:
            raise DiagnosticError("The fixture WebView changed during the round trip")


def run(desktop, exe, ffmpeg, report):
    api = runner.Windows()
    count = report["monitor_count"] = api.screen_metric(MONITOR_COUNT)
    if count < 2:
        raise DiagnosticError(f"Two distinct Windows monitors are required. The private desktop sees {count}")
    browser = runner.Browser("Astra", exe, report["exe_sha256"])
    runner.verify_profile_policy(browser)
    profile = runner.disposable_profile()
    try:
        with tempfile.TemporaryDirectory(prefix="astra-monitor-media-") as directory:
            clip, report["fixture"] = playback.generate(ffmpeg, SIZE[1], Path(directory), "autoplay")
            with playback.fixture(clip, "autoplay", document=PAGE) as (url, _):
                port = runner.debug_port()
                argv, env = runner.browser_command(browser, profile, [url], "fresh", port)
                env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] += " --remote-debugging-address=127.0.0.1"
                if playback.digest(exe) != browser.version:
                    raise DiagnosticError("The Astra executable changed before launch")
                with runner.Job(api, argv, env, desktop=desktop) as job:
                    try:
                        exercise(job, port, url, report)
                    finally:
                        report["graceful_exit"] = job.graceful_exit("Astra")
    finally:
        report["profile_removed"] = runner.remove_profile(profile, seconds=3)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--ffmpeg", default=playback.ffmpeg_path(), type=Path)
    parser.add_argument("--out", default=Path("out/video-monitor-move"), type=Path)
    args = parser.parse_args()
    if sys.platform != "win32" or not args.exe.is_file() or args.exe.name.casefold() != "astra.exe":
        parser.error("Use an existing Windows Astra.exe")
    if not args.ffmpeg or not args.ffmpeg.is_file():
        parser.error("Supply --ffmpeg pointing to FFmpeg with libx264")
    exe = args.exe.resolve()
    args.out.mkdir(parents=True, exist_ok=True)
    report = {
        "utc": datetime.now(timezone.utc).isoformat(), "exe_sha256": playback.digest(exe),
        "desktop": "private_desktop", "stages": {}, "passed": False,
        "scope": "Job-owned WebView video frame callbacks and native window geometry",
    }
    try:
        run_on_desktop(lambda desktop: run(desktop, exe, args.ffmpeg.resolve(), report))
        if not (report["graceful_exit"] and report["profile_removed"]):
            raise DiagnosticError("Astra graceful exit or temporary profile removal failed")
        report["passed"] = True
    except DiagnosticError as error:
        report["error"] = str(error)
    except Exception as error:
        # Do not publish temporary paths, endpoints or external command output.
        report["error"] = type(error).__name__
    artifact = args.out / "results.json"
    artifact.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(f"{'PASS' if report['passed'] else 'FAIL'} {report.get('error', 'Two-monitor playback')}. {artifact}")
    return int(not report["passed"])


if __name__ == "__main__":
    sys.exit(main())
