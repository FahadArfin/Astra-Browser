"""Exercise native F11, playback transitions, or a two-display round trip.

    python -B tests/video_switch.py --exe target/release/astra.exe --out out/video-switch
    python -B tests/video_switch.py --exe target/release/astra.exe --switch-monitors --out out/video-monitors
"""

import argparse
from contextlib import contextmanager, nullcontext
import ctypes
from ctypes import wintypes
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import queue
import secrets
import shutil
import sys
import tempfile
import threading
import time

import playback
import codec_comparison
from runner import Browser, Job, Windows, browser_command, configure_view, define, wait_for


PAGE = """<!doctype html><meta charset=utf-8><title>Astra playback transitions</title>
<style>body{margin:0;background:black}video{display:block;width:100vw;height:100vh}</style>
<video muted playsinline></video>
<script>
const v = document.querySelector("video");
const delay = ms => new Promise(resolve => setTimeout(resolve, ms));
let waiting = 0, hidden = 0, pauses = 0;
v.onwaiting = () => waiting++;
v.onpause = () => pauses++;
document.onvisibilitychange = () => { if (document.hidden) hidden++; };
async function send(data) {
    const response = await fetch("sample", {method:"POST",
        headers:{"Content-Type":"application/json"}, body:JSON.stringify(data)});
    if (!response.ok) throw Error();
}
function snapshot() {
    const q = v.getVideoPlaybackQuality();
    return {wall_ms:performance.now(), position:v.currentTime, size:[v.videoWidth,v.videoHeight],
        viewport:[innerWidth,innerHeight], paused:v.paused, visible:!document.hidden,
        total:q.totalVideoFrames, dropped:q.droppedVideoFrames, waiting, hidden, pauses};
}
function watchTransition(start) {
    // These are page callback times. They cannot timestamp physical presentation.
    let count = 0, last = start, longestGap = 0, token;
    function frame(now) {
        count++;
        longestGap = Math.max(longestGap, now - last);
        last = now;
        token = v.requestVideoFrameCallback(frame);
    }
    token = v.requestVideoFrameCallback(frame);
    return end => {
        v.cancelVideoFrameCallback(token);
        return {count, longest_callback_free_ms:Math.max(longestGap, end - last)};
    };
}
let finishTransition;
async function measure(stage, {watchNextTransition=false, ...extra}={}) {
    await delay(400);
    const begin = snapshot();
    const transitionCallbacks = finishTransition?.(begin.wall_ms);
    finishTransition = undefined;
    let callbacks = 0, token;
    function frame() { callbacks++; token = v.requestVideoFrameCallback(frame); }
    token = v.requestVideoFrameCallback(frame);
    await delay(2000);
    const end = snapshot();
    v.cancelVideoFrameCallback(token);
    if (watchNextTransition) finishTransition = watchTransition(end.wall_ms);
    // The host acknowledges only after verifying any requested native transition.
    await send({stage, begin, end, callbacks, transition_callbacks:transitionCallbacks, ...extra});
}
async function run() {
    v.src = "LOW_URL";
    if (SWITCH_MONITORS) {
        await v.play();
        await measure("windowed_1080");
        await measure("secondary_1080");
        await measure("returned_1080");
        v.pause();
        return;
    }
    await v.play();
    await measure("windowed_1080", {watchNextTransition:true});
    await measure("fullscreen_1080");
    const switchStart = performance.now();
    v.src = "HIGH_URL";
    await v.play();
    await measure("fullscreen_1440", {switch_ms:performance.now()-switchStart});
    const before = snapshot();
    const sought = new Promise(resolve => v.addEventListener("seeked", resolve, {once:true}));
    v.currentTime = 7.25;
    await sought;
    const after = snapshot();
    await measure("seek_1440", {
        before, after, seek_ms:after.wall_ms-before.wall_ms, watchNextTransition:true,
    });
    await measure("restored_1440");
    v.pause();
}
run().catch(() => {
    finishTransition?.(performance.now());
    return send({stage:"error"});
});
</script>"""


@contextmanager
def fixture(low, high, hold=False, switch_monitors=False):
    prefix = f"/{secrets.token_hex(16)}/"
    page = (PAGE.replace("LOW_URL", low).replace("HIGH_URL", high or low)
            .replace("SWITCH_MONITORS", "true" if switch_monitors else "false").encode())
    if hold:
        page = page.replace(b'restored_1440', b'held_1440')
    events = queue.Queue()

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            if self.path != prefix:
                return self.send_error(404)
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(page)))
            self.end_headers()
            self.wfile.write(page)

        def do_POST(self):
            if self.path != prefix + "sample" or self.headers.get("Origin") != origin:
                return self.send_error(403)
            size = self.headers.get("Content-Length", "")
            if not size.isdigit() or not 0 < int(size) <= 8192:
                return self.send_error(400)
            try:
                data = json.loads(self.rfile.read(int(size)))
            except ValueError:
                return self.send_error(400)
            ack = threading.Event()
            events.put((data, ack))
            self.send_response(204 if ack.wait(8) else 408)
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


class MonitorInfo(ctypes.Structure):
    _fields_ = [("size", wintypes.DWORD), ("monitor", wintypes.RECT),
                ("work", wintypes.RECT), ("flags", wintypes.DWORD)]


def dimensions(rect):
    return rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top


def monitor_bounds(frame):
    user = ctypes.WinDLL("user32")
    nearest = define(user, "MonitorFromWindow", [wintypes.HWND, wintypes.DWORD], wintypes.HANDLE)
    read = define(user, "GetMonitorInfoW", [wintypes.HANDLE, ctypes.POINTER(MonitorInfo)])
    info = MonitorInfo()
    info.size = ctypes.sizeof(info)
    if not read(nearest(frame, 2), ctypes.byref(info)):
        raise RuntimeError("Unable to read the Astra frame's monitor")
    return dimensions(info.monitor)


def centered_on_display(window, area):
    x, y, available_width, available_height = area
    width = min(window[2], available_width * 3 // 4)
    height = min(window[3], available_height * 3 // 4)
    return x + (available_width - width) // 2, y + (available_height - height) // 2, width, height


def contained_in_display(window, area):
    x, y, width, height = window
    left, top, area_width, area_height = area
    return (width > 0 and height > 0 and left <= x < x + width <= left + area_width
            and top <= y < y + height <= top + area_height)


class MonitorTrip:
    def __init__(self, frame, initial):
        user = ctypes.WinDLL("user32")
        self.current = define(user, "MonitorFromWindow", [wintypes.HWND, wintypes.DWORD], wintypes.HANDLE)
        self.dpi = define(user, "GetDpiForWindow", [wintypes.HWND], wintypes.UINT)
        self.zoomed = define(user, "IsZoomed", [wintypes.HWND])
        read = define(user, "GetMonitorInfoW", [wintypes.HANDLE, ctypes.POINTER(MonitorInfo)])
        callback = ctypes.WINFUNCTYPE(
            wintypes.BOOL, wintypes.HANDLE, wintypes.HDC, ctypes.POINTER(wintypes.RECT), wintypes.LPARAM
        )
        enumerate_monitors = define(
            user, "EnumDisplayMonitors", [wintypes.HDC, ctypes.POINTER(wintypes.RECT), callback, wintypes.LPARAM]
        )
        displays = {}

        @callback
        def visit(handle, _dc, _bounds, _data):
            info = MonitorInfo(size=ctypes.sizeof(MonitorInfo))
            if not read(handle, ctypes.byref(info)):
                return False
            displays[handle] = dimensions(info.monitor), dimensions(info.work)
            return True

        if not enumerate_monitors(None, None, visit, 0):
            raise RuntimeError("Unable to enumerate Windows display work areas")
        self.origin = self.current(frame, 0)  # MONITOR_DEFAULTTONULL
        if self.origin not in displays:
            raise RuntimeError("The Astra frame is outside the enumerated Windows displays")
        self.source, _ = displays[self.origin]
        self.destination = min(
            (handle for handle, (bounds, work) in displays.items()
             if handle != self.origin and bounds != self.source and min(work[2:]) > 0),
            key=displays.get, default=None
        )
        self.initial = initial
        if self.destination is not None:
            if self.zoomed(frame) or not contained_in_display(initial, self.source):
                raise RuntimeError("Start with the windowed Astra frame entirely on one display")
            self.target, work = displays[self.destination]
            self.placement = centered_on_display(initial, work)

    def place(self, job, frame, stage):
        bounds = self.placement if stage == "secondary_1080" else self.initial
        flags = 0x4014  # ASYNCWINDOWPOS | NOZORDER | NOACTIVATE
        if job.api.pid(frame) != job.process.pid or not job.api.resize(frame, None, *bounds, flags):
            raise RuntimeError(f"Unable to move the owned Astra frame to {stage}")

    def matches(self, job, frame, stage):
        on_secondary = stage == "secondary_1080"
        handle = self.destination if on_secondary else self.origin
        area = self.target if on_secondary else self.source
        current = job.api.bounds(frame)
        return (current is not None and not self.zoomed(frame) and self.current(frame, 0) == handle
                and contained_in_display(current, area))


def monitor_playback_continued(previous, sample):
    begin = sample["begin"]
    if begin["wall_ms"] <= previous["wall_ms"]:
        return False
    transition = sample["transition"] = playback.interval(previous, begin)
    return (all(point["visible"] and not point["paused"] for point in (previous, begin))
            and .9 <= transition["speed"] <= 1.1
            and 0 <= transition["dropped_frames"] < transition["total_frames"]
            and previous["pauses"] == begin["pauses"] and previous["hidden"] == begin["hidden"])


def evaluate(sample, height, previous):
    begin, end = sample["begin"], sample["end"]
    stats = sample["interval"] = playback.interval(begin, end)
    checks = {
        "intrinsic_size": all(p["size"] == [height * 16 // 9, height] for p in (begin, end)),
        "playing": all(p["visible"] and not p["paused"] for p in (begin, end))
                   and begin["pauses"] == end["pauses"] and begin["hidden"] == end["hidden"],
        "clock": stats["wall_seconds"] >= 1.9 and .9 <= stats["speed"] <= 1.1,
        "frames": (sample["callbacks"] > 1 and 0 <= stats["dropped_frames"] < stats["total_frames"]
                   and 54 <= stats["non_dropped_fps"] <= 66),
    }
    if sample["stage"] in ("fullscreen_1080", "restored_1440", "held_1440"):
        transition = sample["transition"] = playback.interval(previous, begin)
        callback_timing = sample.get("transition_callbacks", {})
        count = callback_timing.get("count")
        gap_ms = callback_timing.get("longest_callback_free_ms")
        elapsed_ms = begin["wall_ms"] - previous["wall_ms"]
        checks["transition_callback_timing"] = (
            type(count) is int and count >= 0 and type(gap_ms) in (int, float)
            and 0 <= gap_ms <= elapsed_ms and (count > 0 or gap_ms == elapsed_ms)
        )
        checks["continued_while_held" if sample["stage"] == "held_1440" else "continued_across_f11"] = (
            transition["media_seconds"] > 0 and transition["total_frames"] > transition["dropped_frames"]
            and previous["pauses"] == begin["pauses"] and previous["hidden"] == begin["hidden"])
    if sample["stage"] == "seek_1440":
        before, after = sample["before"], sample["after"]
        checks["playing_seek"] = (not before["paused"] and not after["paused"]
                                  and after["position"] - before["position"] > 1
                                  and abs(after["position"] - 7.25) < .15
                                  and begin["position"] > after["position"])
    sample["checks"] = checks


def exercise(job, events, report):
    if report["unoccluded"]:
        frame, _, verified = configure_view(job, "Astra", 10, True)
        if not verified:
            raise RuntimeError("Centered topmost placement unavailable")
    else:
        frame = wait_for(lambda: job.main_window("Astra"), 10)
    if not frame or job.api.pid(frame) != job.process.pid:
        raise RuntimeError("No isolated Astra frame")
    edit = job.astra_address(frame)
    initial = job.api.bounds(frame)
    monitor = monitor_bounds(frame)
    report.update(initial_bounds=initial, monitor_bounds=monitor)
    if not initial or initial == monitor or not job.api.visible(edit):
        raise RuntimeError("Expected a windowed starting frame with native address bar")

    def owned_frame(full):
        return (job.api.pid(frame) == job.process.pid and not job.api.minimized(frame)
                and (not report["unoccluded"] or job.api.topmost(frame))
                and job.api.visible(frame) and job.api.pid(edit) == job.process.pid
                and bool(job.api.visible(edit)) != full)

    trip = None
    hold = report["hold_fullscreen"]
    stages = (("windowed_1080", 1080, False), ("fullscreen_1080", 1080, True),
              ("fullscreen_1440", 1440, True), ("seek_1440", 1440, True),
              ("held_1440" if hold else "restored_1440", 1440, hold))
    if report.get("switch_monitors"):
        trip = MonitorTrip(frame, initial)
        if trip.destination is None:
            report.update(status="unverified", reason="A second distinct Windows monitor is required")
            return
        report["display_roundtrip"] = {"origin": trip.source, "secondary": trip.target}
        stages = tuple((stage, 1080, False) for stage in ("windowed_1080", "secondary_1080", "returned_1080"))

    def matches(full, stage):
        return owned_frame(full) and (trip.matches(job, frame, stage) if trip else
                                     job.api.bounds(frame) == (monitor if full else initial))

    previous = None
    for index, (stage, height, full) in enumerate(stages):
        try:
            sample, ack = events.get(timeout=15)
        except queue.Empty:
            raise RuntimeError(f"Timed out waiting for {stage}") from None
        try:
            if sample["stage"] != stage or not matches(full, stage):
                raise RuntimeError(f"Unexpected playback stage or native bounds during {stage}")
            report["stages"].append(sample)
            sample["bounds"] = job.api.bounds(frame)
            sample["foreground"] = job.api.pid(job.api.foreground()) in job.pids()
            sample["topmost"] = job.api.topmost(frame)
            evaluate(sample, height, previous)
            if trip:
                sample["window_dpi"] = trip.dpi(frame)
                if previous is not None:
                    sample["checks"]["continued_across_monitor_move"] = monitor_playback_continued(previous, sample)
            previous = sample["end"]
            if trip and index + 1 < len(stages):
                target_stage, _, _ = stages[index + 1]
                trip.place(job, frame, target_stage)
                if not wait_for(lambda: matches(False, target_stage), 4, .01):
                    raise RuntimeError(f"Astra did not reach {target_stage} during video playback")
            elif not trip and (stage == "windowed_1080" or (stage == "seek_1440" and not hold)):
                start = time.perf_counter()
                job.key(frame, 0x7A)  # F11, sent only to this job's Astra frame.
                if not wait_for(lambda: matches(not full, stage), 4, .01):
                    raise RuntimeError(f"F11 bounds or address-bar transition failed after {stage}")
                sample["f11_ms"] = (time.perf_counter() - start) * 1000
            print(stage, sample["checks"], flush=True)
        finally:
            ack.set()
    report["passed"] = all(all(s["checks"].values()) for s in report["stages"])


def run(args, report):
    api = Windows()
    browser = Browser("Astra", args.exe.resolve(), report["exe_sha256"])
    with tempfile.TemporaryDirectory(prefix="astra-video-switch-") as temp:
        root = Path(temp)
        heights = (1080,) if args.switch_monitors else (1080, 1440)
        if args.codec == "h264":
            clips = [playback.generate(args.ffmpeg, h, root, "autoplay") for h in heights]
        else:
            probe = shutil.which("ffprobe")
            if not probe:
                raise RuntimeError("Missing ffprobe for AMF AV1 verification")
            def generate_av1(height):
                folder = root / str(height)
                folder.mkdir()
                return codec_comparison.make(args.ffmpeg, probe, folder, "av1", height, duration=16)
            clips = [generate_av1(height) for height in heights]
        report["clips"] = [clip[1] for clip in clips]
        high_fixture = nullcontext((None, None)) if args.switch_monitors else playback.fixture(clips[1][0], "autoplay")
        with (playback.fixture(clips[0][0], "autoplay") as (a, _),
              high_fixture as (b, _),
              fixture(a + "clip.mp4", b + "clip.mp4" if b else None,
                      args.hold_fullscreen, args.switch_monitors) as (url, events)):
            argv, env = browser_command(browser, root / "profile", [url], "normal")
            if playback.digest(browser.path) != browser.version:
                raise RuntimeError("Astra executable changed")
            with Job(api, argv, env) as job:
                try:
                    exercise(job, events, report)
                finally:
                    report["graceful_exit"] = job.graceful_exit("Astra")
                if not report["graceful_exit"]:
                    raise RuntimeError("Astra did not exit gracefully")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/video-switch"))
    parser.add_argument("--ffmpeg", type=Path, default=playback.ffmpeg_path())
    parser.add_argument("--codec", choices=["h264", "av1"], default="h264")
    parser.add_argument("--unoccluded", action="store_true",
                        help="Place only the isolated browser window topmost without activation.")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--hold-fullscreen", action="store_true",
                      help="Control trial. Maintain the fullscreen window after seeking.")
    mode.add_argument("--switch-monitors", action="store_true",
                      help="Move the windowed player to a second distinct display and back during 1080p60 playback.")
    args = parser.parse_args()
    if sys.platform != "win32" or not args.exe.is_file() or not args.ffmpeg or not args.ffmpeg.is_file():
        parser.error("Requires Windows, an Astra --exe and FFmpeg with libx264")
    args.out.mkdir(parents=True, exist_ok=True)
    report = {"utc": datetime.now(timezone.utc).isoformat(), "exe_sha256": playback.digest(args.exe),
              "passed": False, "codec": args.codec, "unoccluded": args.unoccluded,
              "hold_fullscreen": args.hold_fullscreen, "switch_monitors": args.switch_monitors, "stages": []}
    try:
        run(args, report)
    except (OSError, RuntimeError) as error:
        report.update(passed=False, error=str(error))
        print(error, file=sys.stderr)
    (args.out / "results.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
    return int(not report["passed"])


if __name__ == "__main__":
    sys.exit(main())
