"""Check a visible video beside scrolling content, then two videos in Astra split view.

    python -B tests/multitask.py --exe target/release/astra.exe --out out/multitask

Uses one silent H.264 pattern, distinct player clocks, loopback fixtures and
new disposable Astra jobs. The only input is a click on the owned Split button.
"""

import argparse
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import queue
import secrets
import sys
import tempfile
import threading
import time

import playback
from counters import WindowsMetrics
from runner import Browser, Job, Windows, browser_command, define, wait_for


PAGE = """<!doctype html><meta charset=utf-8><title>Astra split test</title>
<style>
body {margin:0;background:#111;color:#fff;font:24px system-ui}
video {display:block;width:100vw;height:100vh}
article {height:128px;padding:12px;background:#365265}
article:nth-child(even) {background:#253544}
</style>
<body><script type=module>
const kind = "KIND", side = "SIDE";
const post = (stage, value) => fetch(stage+"/"+side, {
    method:"POST", headers:{"Content-Type":"application/json"},body:JSON.stringify(value)
});
const delay = ms => new Promise(resolve => setTimeout(resolve, ms));
const once = (el, type) => new Promise(resolve => el.addEventListener(type, resolve, {once:true}));
let video, callbacks = 0, waiting = 0, hidden = 0, scrolls = 0, moving = true;
async function prepare() {
    while (document.hidden) await once(document, "visibilitychange");
    if (kind === "video") {
        video = document.createElement("video");
        video.muted = true;
        video.playsInline = true;
        document.body.append(video);
        video.addEventListener("waiting", () => waiting++);
        video.src = "CLIP";
        await once(video, "loadedmetadata");
        const sought = once(video, "seeked");
        video.currentTime = side === "left" ? 0.25 : 4.25;
        await sought;
        await video.play();
        video.requestVideoFrameCallback(function frame() {
            callbacks++;
            if (moving) video.requestVideoFrameCallback(frame);
        });
    } else {
        for (let i=1; i<=180; i++) {
            const article = document.createElement("article");
            article.textContent = "Scroll sample "+i;
            document.body.append(article);
        }
        addEventListener("scroll", () => scrolls++);
        requestAnimationFrame(function advance() {
            scrollBy(0, 8);
            if (moving) requestAnimationFrame(advance);
        });
    }
    await delay(500);
}
function sample() {
    const base = {wall_ms:performance.timeOrigin + performance.now(), hidden,
        visible:document.visibilityState==="visible", viewport:[innerWidth,innerHeight]};
    if (!video) return {...base, scrolls, y:scrollY};
    const q = video.getVideoPlaybackQuality();
    const r = video.getBoundingClientRect();
    return {...base, position:video.currentTime, paused:video.paused, callbacks, waiting,
        in_view:r.width>100 && r.height>100 && r.left>=0 && r.top>=0 &&
                r.right<=innerWidth+1 && r.bottom<=innerHeight+1,
        size:[video.videoWidth, video.videoHeight], total:q.totalVideoFrames,
        dropped:q.droppedVideoFrames};
}
async function run() {
    await prepare();
    const ready = await post("ready", {});
    if (!ready.ok) return;
    document.addEventListener("visibilitychange", () => { if (document.hidden) hidden++; });
    const points = [sample()];
    for (let i=0; i<5; i++) {
        await delay(1000);
        points.push(sample());
    }
    moving = false;
    if (video) video.pause();
    await post("done", points);
}
run().catch(() => post("error", {}));
</script>"""


@contextmanager
def panes(clip_url, scenario):
    """Hold both ready responses until both visible pages have warmed up."""
    prefix = f"/{secrets.token_hex(16)}/"
    release = threading.Event()
    events = queue.Queue()
    kinds = {"left": "video", "right": "scroll" if scenario == "scroll" else "video"}

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            side = self.path.removeprefix(prefix)
            if not self.path.startswith(prefix) or side not in kinds:
                return self.send_error(404)
            page = PAGE.replace("KIND", kinds[side]).replace("SIDE", side).replace("CLIP", clip_url)
            data = page.encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(data)))
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write(data)
            events.put(("loaded", side, None))

        def do_POST(self):
            stage, _, side = self.path.removeprefix(prefix).partition("/")
            if (self.headers.get("Origin") != origin or not self.path.startswith(prefix)
                    or stage not in {"ready", "done", "error"} or side not in kinds):
                return self.send_error(403)
            length = self.headers.get("Content-Length", "")
            if not length.isdigit() or not 0 < int(length) <= 16384:
                return self.send_error(400)
            try:
                value = json.loads(self.rfile.read(int(length)))
            except ValueError:
                return self.send_error(400)
            events.put((stage, side, value))
            if stage == "ready" and not release.wait(15):
                return self.send_error(408)
            self.send_response(204)
            self.end_headers()

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        origin = f"http://127.0.0.1:{server.server_port}"
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield [origin + prefix + side for side in kinds], events, release
        finally:
            release.set()
            server.shutdown()
            thread.join()


def open_split(job, frame):
    # Match crates/ui/src/layout.rs at the default horizontal toolbar density.
    user = ctypes.WinDLL("user32")
    get_rect = define(user, "GetClientRect", [wintypes.HWND, ctypes.POINTER(wintypes.RECT)])
    get_dpi = define(user, "GetDpiForWindow", [wintypes.HWND], wintypes.UINT)
    rect = wintypes.RECT()
    dpi = get_dpi(frame)
    if not dpi or not get_rect(frame, ctypes.byref(rect)) or rect.right < 790 * dpi / 96:
        raise RuntimeError("Split button is unavailable at this window width and DPI")
    x, y = rect.right - round(133 * dpi / 96), round(66 * dpi / 96)
    for message in (0x201, 0x202):
        if not job.post_owned(frame, message, int(message == 0x201), (y << 16) | x):
            raise RuntimeError("Could not click the owned Astra Split button")


def split_bounds(job, frame):
    """Require two side-by-side visible controllers in this same frame."""
    api = job.api
    if api.pid(frame) != job.process.pid or not api.visible(frame) or api.minimized(frame):
        return None
    boxes = []
    child = None
    while child := api.find_child(frame, child, "Chrome_WidgetWin_0", None):
        if api.pid(child) == job.process.pid and api.visible(child):
            if bounds := api.bounds(child):
                boxes.append(bounds)
    if len(boxes) != 2:
        return None
    left, right = sorted(boxes)
    if (left[0] + left[2] > right[0] or abs(left[1] - right[1]) > 2
            or min(left[2], right[2], left[3], right[3]) < 100):
        return None
    return [left, right]


def assess(result):
    pages = result["pages"]
    checks = {}
    begin = max(points[0]["wall_ms"] for points in pages.values())
    end = min(points[-1]["wall_ms"] for points in pages.values())
    result["overlap_seconds"] = (end - begin) / 1000
    checks["concurrent"] = result["overlap_seconds"] >= 4.8
    height = result["height"]
    for side, points in pages.items():
        pairs = list(zip(points, points[1:]))
        checks[f"{side}_visible"] = len(points) == 6 and all(
            p["visible"] and not p["hidden"] and min(p["viewport"]) > 100 for p in points)
        if side == "right" and result["scenario"] == "scroll":
            result["scroll_px"] = points[-1]["y"] - points[0]["y"]
            checks["continuous_scroll"] = all(b["y"] > a["y"] and b["scrolls"] > a["scrolls"]
                                              for a, b in pairs)
            continue
        stats = playback.interval(points[0], points[-1])
        stats["callbacks"] = points[-1]["callbacks"] - points[0]["callbacks"]
        result[side] = stats
        checks[f"{side}_video"] = all(
            p["size"] == [height * 16 // 9, height] and not p["paused"] and p["in_view"]
            for p in points)
        checks[f"{side}_progress"] = all(
            b["callbacks"] > a["callbacks"] and .9 <= playback.interval(a, b)["speed"] <= 1.1
            for a, b in pairs)
        checks[f"{side}_60fps"] = (0 <= stats["dropped_frames"] < stats["total_frames"]
                                   and 54 <= stats["non_dropped_fps"] <= 66)
    if result["scenario"] == "dual":
        checks["distinct_clocks"] = abs(pages["left"][0]["position"] - pages["right"][0]["position"]) > 1
    result["checks"] = checks
    result["passed"] = all(checks.values())


def measure(job, events, release, counters, result):
    frame = wait_for(lambda: job.main_window("Astra"), 10)
    if not frame:
        raise RuntimeError("No owned Astra frame")
    loaded, ready = set(), set()
    deadline = time.monotonic() + 25
    next_sample = None
    while len(result["pages"]) < 2:
        if time.monotonic() > deadline:
            raise RuntimeError(f"Timed out, loaded={sorted(loaded)}, ready={sorted(ready)}")
        if next_sample is not None and time.monotonic() >= next_sample:
            if split_bounds(job, frame) != result["panes"]:
                raise RuntimeError("Visible split view changed during the sample")
            result["samples"].append({"foreground": job.api.foreground() == frame,
                                      **counters.sample(job.pids())})
            next_sample = time.monotonic() + 1
        try:
            stage, side, data = events.get(timeout=.05)
        except queue.Empty:
            continue
        if stage == "loaded":
            loaded.add(side)
            if len(loaded) == 2:
                open_split(job, frame)
        elif stage == "ready":
            ready.add(side)
            if len(ready) == 2:
                result["panes"] = wait_for(lambda: split_bounds(job, frame), 3)
                if not result["panes"]:
                    raise RuntimeError("Two visible, non-overlapping WebView panes were not observed")
                next_sample = time.monotonic()
                release.set()
        elif stage == "done":
            result["pages"][side] = data
        else:
            raise RuntimeError(f"{side} fixture failed to play")
    if split_bounds(job, frame) != result["panes"]:
        raise RuntimeError("Split view was lost before the sample ended")
    assess(result)


def trial(api, browser, clip, result):
    with tempfile.TemporaryDirectory(prefix="astra-multitask-") as profile:
        with playback.fixture(clip, "autoplay") as (base, _), WindowsMetrics() as counters:
            with panes(base + "clip.mp4", result["scenario"]) as (urls, events, release):
                argv, env = browser_command(browser, Path(profile), urls, "normal")
                if playback.digest(browser.path) != browser.version:
                    raise RuntimeError("Astra executable changed")
                with Job(api, argv, env) as job:
                    try:
                        measure(job, events, release, counters, result)
                    finally:
                        release.set()
                        result["graceful_exit"] = job.graceful_exit("Astra")
                    if not result["graceful_exit"]:
                        raise RuntimeError("Astra failed to exit gracefully")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/multitask"))
    parser.add_argument("--ffmpeg", type=Path, default=playback.ffmpeg_path())
    parser.add_argument("--height", type=int, choices=[1080, 1440, 2160], default=1080)
    parser.add_argument("--runs", type=int, default=1)
    args = parser.parse_args()
    if sys.platform != "win32" or not args.exe.is_file() or args.runs < 1:
        parser.error("Windows, an Astra --exe and a positive run count are required")
    if not args.ffmpeg or not args.ffmpeg.is_file():
        parser.error("Supply --ffmpeg pointing to FFmpeg with libx264")
    args.out.mkdir(parents=True, exist_ok=True)
    browser = Browser("Astra", args.exe.resolve(), playback.digest(args.exe))
    api = Windows()
    report = {"utc": datetime.now(timezone.utc).isoformat(), "exe_sha256": browser.version, "runs": []}
    with tempfile.TemporaryDirectory(prefix="astra-multitask-media-") as folder:
        clip, report["fixture"] = playback.generate(args.ffmpeg, args.height, Path(folder), "autoplay")
        for run in range(1, args.runs + 1):
            for scenario in ("scroll", "dual"):
                result = {"scenario": scenario, "run": run, "height": args.height,
                          "samples": [], "pages": {}, "passed": False}
                report["runs"].append(result)
                try:
                    trial(api, browser, clip, result)
                except (OSError, RuntimeError) as error:
                    result.update(passed=False, error=str(error))
                print(run, scenario, result.get("error") or result.get("checks"), flush=True)
                (args.out / "results.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
    return int(any(not result["passed"] for result in report["runs"]))


if __name__ == "__main__":
    sys.exit(main())
