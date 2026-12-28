"""Exercise silent, synthetic 60 fps MP4s in the isolated Astra release app."""

from __future__ import annotations

import argparse
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
from datetime import datetime, timezone
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import queue
import re
import secrets
import shutil
import statistics
import subprocess
import sys
import tempfile
import threading
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "benchmarks"))
from counters import WindowsMetrics
from runner import Browser, Job, Windows, browser_command, define


PAGE = b"""<!doctype html><meta charset=utf-8><title>Astra playback check</title>
<style>body {margin:0;background:#111} video {width:100vw;height:100vh}</style>
<video muted playsinline preload=auto src="clip.mp4"></video>
<script>
const v = document.querySelector("video");
const mode = "PLAYBACK_MODE";
let waiting = 0, pauses = 0, seeks = 0;
let hidden = false, measuring = false, previous = 0;
const intervals = [];
const delay = ms => new Promise(resolve => setTimeout(resolve, ms));
v.addEventListener("waiting", () => ++waiting);
v.addEventListener("pause", () => ++pauses);
v.addEventListener("seeking", () => ++seeks);
function report(event, extra = {}) {
    const q = v.getVideoPlaybackQuality();
    return fetch("report", {
        method: "POST", keepalive: true, headers: {"Content-Type": "application/json"},
        body: JSON.stringify({event, wall_ms: performance.now(), position: v.currentTime,
            width: v.videoWidth, height: v.videoHeight, paused: v.paused, waiting, pauses, seeks,
            muted: v.muted,
            activated: navigator.userActivation.hasBeenActive,
            visibility: document.visibilityState, total: q.totalVideoFrames,
            dropped: q.droppedVideoFrames, ...extra})
    });
}
v.addEventListener("error", () => report("error", {code: v.error?.code}));
function frame(now, data) {
    if (measuring) {
        if (previous) intervals.push(data.presentationTime - previous);
        previous = data.presentationTime;
    }
    v.requestVideoFrameCallback(frame);
}
async function run() {
    if (mode !== "autoplay") {
        if (v.readyState < 2) {
            await new Promise(resolve => v.addEventListener("loadeddata", resolve, {once:true}));
        }
        await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
        const clicked = new Promise(resolve => document.addEventListener("click", resolve, {once:true}));
        await report("ready");
        const click = await clicked;
        if (!click.isTrusted || !navigator.userActivation.hasBeenActive) throw Error("Missing activation");
        if (mode === "click-aac") v.muted = false;
    }
    v.requestVideoFrameCallback(frame);
    await v.play();
    await delay(600);
    v.pause();
    const sought = new Promise(resolve => v.addEventListener("seeked", resolve, {once:true}));
    const start = performance.now();
    v.currentTime = 2.375;
    await sought;
    await report("seeked", {latency_ms:performance.now()-start, user_agent:navigator.userAgent});
    await v.play();
    await delay(400);
    measuring = true;
    const begin = report("begin");
    await delay(4000);
    measuring = false;
    await begin;
    document.addEventListener("visibilitychange", async () => {
        if (document.hidden) {
            hidden = true;
            setTimeout(() => { if (document.hidden) report("midpoint"); }, 1400);
            await report("hidden");
        } else if (hidden) {
            await report("shown");
            await delay(1000);
            await report("finish");
            v.pause();
        }
    });
    await report("foreground", {intervals_ms:intervals});
}
run().catch(error => report("error", {code:error.name}));
</script>"""


def digest(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def ffmpeg_path():
    if path := shutil.which("ffmpeg"):
        return Path(path)
    packages = Path(os.environ.get("LOCALAPPDATA", "")) / "Microsoft/WinGet/Packages"
    return next(packages.glob("Gyan.FFmpeg_*/ffmpeg-*/bin/ffmpeg.exe"), None)


def generate(ffmpeg, height, folder, mode, *, width=None, bt709_limited=False):
    target = folder / f"{height}.mp4"
    width = height * 16 // 9 if width is None else width
    source = f"testsrc2=s={width}x{height}:r=60:d=16"
    audio = (["-f", "lavfi", "-i", "anullsrc=r=48000:cl=stereo:d=16", "-c:a", "aac"]
             if mode.startswith("click-aac") else ["-an"])
    color = ["-color_primaries", "bt709", "-color_trc", "bt709",
             "-colorspace", "bt709", "-color_range", "tv",
             "-chroma_sample_location", "left",
             "-x264-params", "colorprim=bt709:transfer=bt709:colormatrix=bt709"] if bt709_limited else []
    args = ["-hide_banner", "-loglevel", "error", "-nostdin", "-f", "lavfi", "-i", source,
            *audio, "-c:v", "libx264", "-threads", "4", "-preset", "ultrafast", "-crf", "26",
            "-g", "60", "-pix_fmt", "yuv420p", *color, "-movflags", "+faststart"]
    subprocess.run([ffmpeg, *args, target], check=True, timeout=180)
    return target, {"sha256": digest(target), "bytes": target.stat().st_size, "ffmpeg_args": args}


@contextmanager
def fixture(clip, mode, *, document=None):
    """Serve only this run's fixture and honor Chromium's MP4 byte ranges."""
    prefix = f"/{secrets.token_hex(16)}/"
    events = queue.Queue()
    webm = clip.suffix == ".webm"
    media_path = "clip.webm" if webm else "clip.mp4"
    page = (PAGE if document is None else document).replace(
        b"PLAYBACK_MODE", mode.encode("ascii")
    ).replace(b"clip.mp4", media_path.encode("ascii"))

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            if self.path == prefix:
                self.send_response(200)
                self.send_header("Content-Type", "text/html")
                self.send_header("Content-Length", str(len(page)))
                self.send_header("Cache-Control", "no-store")
                self.end_headers()
                self.wfile.write(page)
                return
            if self.path != prefix + media_path:
                return self.send_error(404)
            size = clip.stat().st_size
            start, end = 0, size - 1
            requested = self.headers.get("Range")
            if requested:
                match = re.fullmatch(r"bytes=(\d+)-(\d*)", requested)
                if not match:
                    return self.send_error(416)
                start, end = int(match[1]), min(end, int(match[2] or end))
                if start > end:
                    return self.send_error(416)
            self.send_response(206 if requested else 200)
            if requested:
                self.send_header("Content-Range", f"bytes {start}-{end}/{size}")
            self.send_header("Accept-Ranges", "bytes")
            self.send_header("Content-Type", "video/webm" if webm else "video/mp4")
            remaining = end - start + 1
            self.send_header("Content-Length", str(remaining))
            self.end_headers()
            try:
                with clip.open("rb") as stream:
                    stream.seek(start)
                    while remaining:
                        chunk = stream.read(min(remaining, 256 * 1024))
                        if not chunk:
                            break
                        self.wfile.write(chunk)
                        remaining -= len(chunk)
            except ConnectionError:
                pass  # A seek may cancel an earlier range request.

        def do_POST(self):
            if self.path != prefix + "report" or self.headers.get("Origin") != origin:
                return self.send_error(403)
            size = self.headers.get("Content-Length", "")
            if not size.isdigit() or not 0 < int(size) <= 65536:
                return self.send_error(400)
            try:
                event = json.loads(self.rfile.read(int(size)))
            except ValueError:
                return self.send_error(400)
            events.put(event)
            self.send_response(204)
            self.end_headers()

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        origin = f"http://127.0.0.1:{server.server_port}"
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield origin + prefix, events
        finally:
            server.shutdown()
            thread.join()


def tab_shortcut(job, key):
    # Post only to this app's main frame. Never synthesize desktop-wide input.
    window = job.main_window("Astra")
    for vk, down in ((0x11, True), (ord(key), True), (ord(key), False), (0x11, False)):
        if not window or not job.post_owned(window, 0x100 if down else 0x101, vk,
                                            1 if down else 0xC0000001):
            raise RuntimeError("Could not send the tab shortcut to the owned Astra window")


def render_widget(job):
    """Locate the visible render widget inside this fresh single-tab job."""
    frame = job.main_window("Astra")
    if not frame or job.api.pid(frame) != job.process.pid:
        raise RuntimeError("Missing playback frame")
    enum = define(ctypes.WinDLL("user32"), "EnumChildWindows",
                  [wintypes.HWND, job.api.callback, wintypes.LPARAM])
    renderers = []

    @job.api.callback
    def visit(hwnd, _):
        if job.api.visible(hwnd) and job.api.class_name(hwnd) == "Chrome_RenderWidgetHostHWND":
            renderers.append(hwnd)
        return True

    enum(frame, visit, 0)
    if len(renderers) != 1:
        raise RuntimeError(f"Expected one owned render widget, found {len(renderers)}")
    return frame, renderers[0]


def click_video(job):
    _, target = render_widget(job)
    # WM_MOUSEMOVE, WM_LBUTTONDOWN, WM_LBUTTONUP. The fixture fills the viewport.
    for message in (0x200, 0x201, 0x202):
        if not job.post_owned(target, message, int(message == 0x201), (64 << 16) | 64):
            raise RuntimeError("Unable to post a click to the owned render widget")


def interval(start, stop):
    seconds = (stop["wall_ms"] - start["wall_ms"]) / 1000
    progress = stop["position"] - start["position"]
    total = stop["total"] - start["total"]
    dropped = stop["dropped"] - start["dropped"]
    return {"wall_seconds": seconds, "media_seconds": progress, "speed": progress / seconds,
            "total_frames": total, "dropped_frames": dropped,
            "non_dropped_fps": (total - dropped) / seconds,
            "waiting_events": stop["waiting"] - start["waiting"]}


def assess(result):
    e = result["events"]
    fg = result["foreground"] = interval(e["begin"], e["foreground"])
    bg = result["hidden"] = interval(e["hidden"], e["shown"])
    restored = result["restored"] = interval(e["shown"], e["finish"])
    gaps = sorted(e["foreground"]["intervals_ms"])
    if gaps:
        fg.update(callback_intervals=len(gaps), median_ms=statistics.median(gaps),
                  p95_ms=gaps[int((len(gaps) - 1) * .95)], max_ms=max(gaps))
    height = result["height"]
    checks = {
        "resolution": all((v["width"], v["height"]) == (height * 16 // 9, height)
                          for name, v in e.items() if name != "ready"),
        "seek": e["seeked"]["paused"] and abs(e["seeked"]["position"] - 2.375) < .05,
        "foreground_clock": fg["wall_seconds"] >= 3.9 and .9 <= fg["speed"] <= 1.1,
        "foreground_frames": (len(gaps) >= 2 and 0 <= fg["dropped_frames"] < fg["total_frames"]
                              and 54 <= fg["non_dropped_fps"] <= 66),
        "visibility": all(v["visibility"] == ("hidden" if name in {"hidden", "midpoint"} else "visible")
                          for name, v in e.items()),
        "interaction": ((result["mode"] == "autoplay" or e["begin"]["activated"])
                        and e["begin"]["muted"] == (result["mode"] != "click-aac")),
        "hidden_clock": bg["wall_seconds"] >= 2.9 and .9 <= bg["speed"] <= 1.1,
        "hidden_continuity": (
            not any(e[phase]["paused"] for phase in ("foreground", "hidden", "shown"))
            and all(e["foreground"][counter] == e["shown"][counter]
                    for counter in ("pauses", "seeks", "waiting"))
        ),
        "hidden_progress": False,
        "restored_playback": restored["media_seconds"] >= .75 and restored["non_dropped_fps"] > 0,
    }
    midpoint = e.get("midpoint")
    # A throttled or missing midpoint leaves continuity unverified. Give each
    # segment enough time to distinguish playback from a near-end timer report.
    if (midpoint and midpoint["wall_ms"] - e["hidden"]["wall_ms"] >= 500
            and e["shown"]["wall_ms"] - midpoint["wall_ms"] >= 500):
        first = interval(e["hidden"], midpoint)
        second = interval(midpoint, e["shown"])
        result["hidden_segments"] = [first, second]
        checks["hidden_progress"] = not midpoint["paused"] and all(
            .9 <= segment["speed"] <= 1.1 for segment in (first, second)
        )
    result["checks"] = checks
    result["passed"] = all(checks.values())


def exercise(job, events, counters, result):
    phase = "startup"
    stages = ["seeked", "begin", "foreground", "hidden", "shown", "finish"]
    if result["mode"] != "autoplay":
        stages.insert(0, "ready")
    expected = iter(stages)
    deadline = time.perf_counter() + 35
    click_deadline = None
    show_at = None
    last_sample = None
    while True:
        now = time.perf_counter()
        if now > deadline:
            raise RuntimeError(f"Fixture timed out after {phase}")
        if click_deadline and phase == "ready" and now > click_deadline:
            raise RuntimeError("The renderer did not acknowledge the click")
        if show_at and now >= show_at:
            tab_shortcut(job, "W")
            show_at = None
        if last_sample is None or now - last_sample[0] >= 1:
            pids = job.pids()
            if job.process.pid not in pids:
                raise RuntimeError("Astra exited before the fixture finished")
            cpu = job.cpu_seconds()
            sample = counters.sample(pids)
            if last_sample:
                sample["cpu_percent"] = (cpu - last_sample[1]) * 100 / (
                    (now - last_sample[0]) * (os.cpu_count() or 1))
            result["samples"].append({"seconds": now - job.started, "after": phase,
                                      "pids": pids, **sample})
            last_sample = now, cpu
        try:
            event = events.get(timeout=.05)
        except queue.Empty:
            continue
        phase = event["event"]
        result["events"][phase] = event
        if phase == "midpoint":
            continue
        if phase != next(expected):
            raise RuntimeError(f"Unexpected event {phase} ({event.get('code')})")
        if phase == "ready":
            click_video(job)
            click_deadline = time.perf_counter() + 5
        elif phase == "foreground":
            tab_shortcut(job, "T")
        elif phase == "hidden":
            show_at = time.perf_counter() + 3
        elif phase == "finish":
            assess(result)
            return


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--ffmpeg", type=Path, default=ffmpeg_path())
    parser.add_argument("--out", type=Path, default=Path("out/playback"))
    parser.add_argument("--heights", type=int, choices=[1080, 1440, 2160], nargs="+",
                        default=[1080, 1440, 2160])
    parser.add_argument("--runs", type=int, default=1)
    parser.add_argument("--mode", choices=["autoplay", "click-muted", "click-aac", "click-aac-muted"],
                        default="autoplay")
    parser.add_argument("--workload", default="Other development workloads unrecorded")
    args = parser.parse_args()
    if sys.platform != "win32" or not args.exe.is_file() or args.runs < 1:
        parser.error("Windows, an Astra --exe and a positive run count are required")
    if not args.ffmpeg or not args.ffmpeg.is_file():
        parser.error("Specify --ffmpeg with a path to FFmpeg including libx264")
    args.out.mkdir(parents=True, exist_ok=True)
    exe = args.exe.resolve()
    browser = Browser("Astra", exe, digest(exe))
    api = Windows()
    version = subprocess.check_output([args.ffmpeg, "-version"], text=True).splitlines()[0]
    report = {"utc": datetime.now(timezone.utc).isoformat(), "exe_sha256": browser.version,
              "ffmpeg": version, "workload": args.workload, "fixtures": {}, "runs": []}
    with tempfile.TemporaryDirectory(prefix="astra-clips-") as clips:
        files = {}
        for height in dict.fromkeys(args.heights):
            files[height], report["fixtures"][height] = generate(args.ffmpeg, height, Path(clips), args.mode)
        for run in range(1, args.runs + 1):
            for height, clip in files.items():
                result = {"height": height, "run": run, "mode": args.mode,
                          "events": {}, "samples": [], "passed": False}
                report["runs"].append(result)
                try:
                    if digest(exe) != browser.version:
                        raise RuntimeError("Astra executable changed during measurement")
                    with tempfile.TemporaryDirectory(prefix="astra-playback-") as profile:
                        with fixture(clip, args.mode) as (url, events), WindowsMetrics() as counters:
                            argv, env = browser_command(browser, Path(profile), [url], "normal")
                            with Job(api, argv, env) as job:
                                try:
                                    exercise(job, events, counters, result)
                                finally:
                                    result["graceful_exit"] = job.graceful_exit("Astra")
                                if not result["graceful_exit"]:
                                    raise RuntimeError("Astra did not exit gracefully")
                except (OSError, RuntimeError) as error:
                    result.update(passed=False, error=str(error))
                print(run, height, result.get("error") or result.get("checks"), flush=True)
                (args.out / "results.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
    print(f"Playback evidence written to {args.out / 'results.json'}")
    return int(any(not result["passed"] for result in report["runs"]))


if __name__ == "__main__":
    sys.exit(main())
