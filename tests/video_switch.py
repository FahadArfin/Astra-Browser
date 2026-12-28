"""Exercise native F11, a 1080p60 to 1440p60 source change and an in-play seek.

    python -B tests/video_switch.py --exe target/release/astra.exe --out out/video-switch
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
async function measure(stage, extra={}) {
    await delay(400);
    let callbacks = 0, token;
    function frame() { callbacks++; token = v.requestVideoFrameCallback(frame); }
    token = v.requestVideoFrameCallback(frame);
    const begin = snapshot();
    await delay(2000);
    const end = snapshot();
    v.cancelVideoFrameCallback(token);
    // The host acknowledges only after verifying any requested native transition.
    await send({stage, begin, end, callbacks, ...extra});
}
async function run() {
    v.src = "LOW_URL";
    await v.play();
    await measure("windowed_1080");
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
    await measure("seek_1440", {before, after, seek_ms:after.wall_ms-before.wall_ms});
    await measure("restored_1440");
    v.pause();
}
run().catch(() => send({stage:"error"}));
</script>"""


@contextmanager
def fixture(low, high, hold=False):
    prefix = f"/{secrets.token_hex(16)}/"
    page = PAGE.replace("LOW_URL", low).replace("HIGH_URL", high).encode()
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


def monitor_bounds(frame):
    class MonitorInfo(ctypes.Structure):
        _fields_ = [("size", wintypes.DWORD), ("monitor", wintypes.RECT),
                    ("work", wintypes.RECT), ("flags", wintypes.DWORD)]

    user = ctypes.WinDLL("user32")
    nearest = define(user, "MonitorFromWindow", [wintypes.HWND, wintypes.DWORD], wintypes.HANDLE)
    read = define(user, "GetMonitorInfoW", [wintypes.HANDLE, ctypes.POINTER(MonitorInfo)])
    info = MonitorInfo()
    info.size = ctypes.sizeof(info)
    if not read(nearest(frame, 2), ctypes.byref(info)):
        raise RuntimeError("Unable to read the Astra frame's monitor")
    r = info.monitor
    return r.left, r.top, r.right - r.left, r.bottom - r.top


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

    def matches(full):
        return (job.api.pid(frame) == job.process.pid and not job.api.minimized(frame)
                and (not report["unoccluded"] or job.api.topmost(frame))
                and job.api.visible(frame) and job.api.pid(edit) == job.process.pid
                and job.api.bounds(frame) == (monitor if full else initial)
                and bool(job.api.visible(edit)) != full)

    hold = report["hold_fullscreen"]
    previous = None
    for stage, height, full in (("windowed_1080", 1080, False), ("fullscreen_1080", 1080, True),
                                ("fullscreen_1440", 1440, True), ("seek_1440", 1440, True),
                                ("held_1440" if hold else "restored_1440", 1440, hold)):
        try:
            sample, ack = events.get(timeout=15)
        except queue.Empty:
            raise RuntimeError(f"Timed out waiting for {stage}") from None
        try:
            if sample["stage"] != stage or not matches(full):
                raise RuntimeError(f"Unexpected playback stage or native bounds during {stage}")
            report["stages"].append(sample)
            sample["bounds"] = job.api.bounds(frame)
            sample["foreground"] = job.api.pid(job.api.foreground()) in job.pids()
            sample["topmost"] = job.api.topmost(frame)
            evaluate(sample, height, previous)
            previous = sample["end"]
            if stage == "windowed_1080" or (stage == "seek_1440" and not hold):
                start = time.perf_counter()
                job.key(frame, 0x7A)  # F11, sent only to this job's Astra frame.
                if not wait_for(lambda: matches(not full), 4, .01):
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
        if args.codec == "h264":
            low, high = [playback.generate(args.ffmpeg, h, root, "autoplay") for h in (1080, 1440)]
        else:
            probe = shutil.which("ffprobe")
            if not probe:
                raise RuntimeError("Missing ffprobe for AMF AV1 verification")
            def generate_av1(height):
                folder = root / str(height)
                folder.mkdir()
                return codec_comparison.make(args.ffmpeg, probe, folder, "av1", height, duration=16)
            low, high = generate_av1(1080), generate_av1(1440)
        report["clips"] = [low[1], high[1]]
        with (playback.fixture(low[0], "autoplay") as (a, _),
              playback.fixture(high[0], "autoplay") as (b, _),
              fixture(a + "clip.mp4", b + "clip.mp4", args.hold_fullscreen) as (url, events)):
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
    parser.add_argument("--hold-fullscreen", action="store_true",
                        help="Control trial. Maintain the fullscreen window after seeking.")
    args = parser.parse_args()
    if sys.platform != "win32" or not args.exe.is_file() or not args.ffmpeg or not args.ffmpeg.is_file():
        parser.error("Requires Windows, an Astra --exe and FFmpeg with libx264")
    args.out.mkdir(parents=True, exist_ok=True)
    report = {"utc": datetime.now(timezone.utc).isoformat(), "exe_sha256": playback.digest(args.exe),
              "passed": False, "codec": args.codec, "unoccluded": args.unoccluded,
              "hold_fullscreen": args.hold_fullscreen, "stages": []}
    try:
        run(args, report)
    except (OSError, RuntimeError) as error:
        report.update(passed=False, error=str(error))
        print(error, file=sys.stderr)
    (args.out / "results.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
    return int(not report["passed"])


if __name__ == "__main__":
    sys.exit(main())
