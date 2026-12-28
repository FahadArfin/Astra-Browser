"""Check a visible video beside scrolling content, then two videos in Astra split view.

    python -B tests/multitask.py --exe target/release/astra.exe --out out/multitask

Uses one silent H.264 pattern, distinct player clocks, loopback fixtures and
new disposable Astra jobs. The only input is a click on the owned Split button.
Use --live URL URL to instead check two public Twitch or Kick channel pages
in the same split view. The live check requests muted playback on those pages.
"""

import argparse
from contextlib import closing, contextmanager
import ctypes
from ctypes import wintypes
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import queue
import re
import secrets
import sys
import tempfile
import threading
import time

import playback
from counters import WindowsMetrics
from runner import (
    Browser, Job, Protocol, Windows, browser_command, debug_port, define,
    verify_profile_policy, wait_for,
)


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


LIVE_URL = re.compile(r"https://(?:www\.)?((?:twitch\.tv|kick\.com)/[\w-]+)\/?", re.ASCII)
LIVE_PAGE = """JSON.stringify((() => {
    const route = (location.host.replace(/^www[.]/, '') + location.pathname)
        .replace(/[/]$/, '').toLowerCase();
    if (location.protocol !== 'https:' || location.search || location.hash || route !== EXPECTED)
        return null;
    const video = [...document.querySelectorAll('video')].sort((a, b) =>
        b.videoWidth * b.videoHeight - a.videoWidth * a.videoHeight)[0];
    if (!video) return null;
    if (!video.requestVideoFrameCallback || !video.getVideoPlaybackQuality)
        return {probe_unavailable: true};
    if (PREPARE) {
        video.muted = true;
        if (video.paused && !video.ended) video.play().catch(() => {});
    }
    const probe = Symbol.for('astra.multitask.live');
    if (!video[probe]) {
        const id = (window.__astraMultitaskVideoId ?? 0) + 1;
        window.__astraMultitaskVideoId = id;
        const state = video[probe] = {callbacks: 0, waiting: 0, id,
            source: video.currentSrc, sourceChanges: 0};
        video.addEventListener('waiting', () => state.waiting++);
        video.requestVideoFrameCallback(function frame() {
            state.callbacks++;
            if (video.isConnected) video.requestVideoFrameCallback(frame);
        });
    }
    const state = video[probe];
    if (state.source !== video.currentSrc) {
        state.source = video.currentSrc;
        state.sourceChanges++;
    }
    const {callbacks, waiting, id, sourceChanges} = state;
    const q = video.getVideoPlaybackQuality();
    const r = video.getBoundingClientRect();
    return {wall_ms: performance.timeOrigin + performance.now(), visible: !document.hidden,
        in_view: video.checkVisibility?.({opacityProperty: true, visibilityProperty: true}) !== false &&
                 Math.min(r.right, innerWidth) - Math.max(r.left, 0) > 100 &&
                 Math.min(r.bottom, innerHeight) - Math.max(r.top, 0) > 100,
        live: video.duration === Infinity, muted: video.muted, paused: video.paused || video.ended,
        size: [video.videoWidth, video.videoHeight], position: video.currentTime,
        callbacks, waiting, total: q.totalVideoFrames, dropped: q.droppedVideoFrames,
        id, source_changes: sourceChanges, document_start: performance.timeOrigin};
})())"""


def live_route(url):
    match = LIVE_URL.fullmatch(url)
    return match[1].lower() if match else None


def live_url(value):
    if not live_route(value):
        raise argparse.ArgumentTypeError("use a direct public Twitch or Kick HTTPS channel URL")
    return value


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


def live_ready(point):
    return (point is not None and point["visible"] and point["in_view"] and point["live"]
            and point["muted"] and not point["paused"] and min(point["size"]) > 0)


def assess_live(result):
    pages = result["pages"]
    begin = max(points[0]["wall_ms"] for points in pages.values())
    end = min(points[-1]["wall_ms"] for points in pages.values())
    result["overlap_seconds"] = (end - begin) / 1000
    checks = {"concurrent": result["overlap_seconds"] >= 4.8,
              "foreground": len(result["samples"]) == 6 and all(s["foreground"] for s in result["samples"])}
    for side, points in pages.items():
        checks[f"{side}_live_visible"] = len(points) == 6 and all(live_ready(p) for p in points)
        checks[f"{side}_same_player"] = len({
            (p["document_start"], p["id"], p["source_changes"]) for p in points
        }) == 1
        checks[f"{side}_progress"] = all(
            b["wall_ms"] > a["wall_ms"] and b["callbacks"] > a["callbacks"]
            and 0 <= b["dropped"] - a["dropped"] < b["total"] - a["total"]
            and .75 <= playback.interval(a, b)["speed"] <= 1.25
            for a, b in zip(points, points[1:])
        )
        if checks[f"{side}_progress"] and checks[f"{side}_same_player"]:
            result[side] = playback.interval(points[0], points[-1])
    result["checks"] = checks
    result["passed"] = all(checks.values())


def measure_live(job, protocol, routes, counters, result):
    frame = wait_for(lambda: job.main_window("Astra"), 10)

    def targets():
        if not protocol.is_owned():
            raise RuntimeError("Debugging listener ownership changed")
        pages = [(live_route(url), tab) for tab, url in protocol.tabs().items()]
        matches = {route: tab for route, tab in pages if route in routes}
        if len(matches) == sum(route in routes for route, _ in pages) == 2:
            return matches
        return None

    matched = wait_for(targets, 15)
    if not frame or not matched:
        raise RuntimeError("Owned Astra frame or two distinct channel targets unconfirmed")
    open_split(job, frame)
    bounds = wait_for(lambda: split_bounds(job, frame), 5)
    if not bounds:
        raise RuntimeError("Two visible, non-overlapping WebView panes unconfirmed")
    result["panes"] = bounds

    def states(prepare):
        if targets() != matched or split_bounds(job, frame) != bounds:
            raise RuntimeError("Visible split view or channel targets changed")
        points = [protocol.evaluate(matched[route], LIVE_PAGE.replace("EXPECTED", json.dumps(route))
                                   .replace("PREPARE", json.dumps(prepare))) for route in routes]
        if any(point and point.get("probe_unavailable") for point in points):
            raise RuntimeError("A live video lacks frame presentation diagnostics")
        return points

    if not wait_for(lambda: all(live_ready(point) for point in states(True)), 20, .5):
        raise RuntimeError("Muted, visible live playback unconfirmed on both channels")
    result["pages"] = {"first": [], "second": []}
    for index in range(6):
        if index:
            time.sleep(1)
        for side, point in zip(result["pages"], states(False)):
            if point is None:
                raise RuntimeError("Media telemetry disappeared during sampling")
            result["pages"][side].append(point)
        result["samples"].append({"foreground": job.api.foreground() == frame,
                                  **counters.sample(job.pids())})
    assess_live(result)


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


def live_trial(api, browser, urls, result):
    with tempfile.TemporaryDirectory(prefix="astra-multitask-live-") as profile:
        port = debug_port()
        argv, env = browser_command(browser, Path(profile), urls, "normal", port)
        env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] += " --remote-debugging-address=127.0.0.1"
        if playback.digest(browser.path) != browser.version:
            raise RuntimeError("Astra executable changed")
        with WindowsMetrics() as counters, Job(api, argv, env) as job:
            try:
                with closing(Protocol(job, "Astra", port, 10)) as protocol:
                    measure_live(job, protocol, [live_route(url) for url in urls], counters, result)
            finally:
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
    parser.add_argument("--live", nargs=2, type=live_url, metavar="CHANNEL_URL",
                        help="check two distinct public Twitch or Kick channels in split view")
    args = parser.parse_args()
    if sys.platform != "win32" or not args.exe.is_file() or args.runs < 1:
        parser.error("Windows, an Astra --exe and a positive run count are required")
    if args.live and len(set(map(live_route, args.live))) != 2:
        parser.error("--live requires two distinct public channels")
    if not args.live and (not args.ffmpeg or not args.ffmpeg.is_file()):
        parser.error("Supply --ffmpeg pointing to FFmpeg with libx264")
    args.out.mkdir(parents=True, exist_ok=True)
    browser = Browser("Astra", args.exe.resolve(), playback.digest(args.exe))
    api = Windows()
    report = {"utc": datetime.now(timezone.utc).isoformat(), "exe_sha256": browser.version, "runs": []}
    with tempfile.TemporaryDirectory(prefix="astra-multitask-media-") as folder:
        if args.live:
            verify_profile_policy(browser)
            report["channels"] = args.live
        else:
            clip, report["fixture"] = playback.generate(args.ffmpeg, args.height, Path(folder), "autoplay")
        for run in range(1, args.runs + 1):
            for scenario in ("live",) if args.live else ("scroll", "dual"):
                result = {"scenario": scenario, "run": run, "samples": [], "pages": {}, "passed": False}
                report["runs"].append(result)
                try:
                    if args.live:
                        live_trial(api, browser, args.live, result)
                    else:
                        result["height"] = args.height
                        trial(api, browser, clip, result)
                except (OSError, RuntimeError) as error:
                    result.update(passed=False, error=str(error))
                print(run, scenario, result.get("error") or result.get("checks"), flush=True)
                (args.out / "results.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
    return int(any(not result["passed"] for result in report["runs"]))


if __name__ == "__main__":
    sys.exit(main())
