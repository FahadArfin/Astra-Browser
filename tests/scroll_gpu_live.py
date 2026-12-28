"""Correlate WebView2 wheel scrolling with owned Windows GPU and RAM counters."""

import argparse
import ctypes
import json
from pathlib import Path
from statistics import median
import sys
import time

from feed_pacing_live import wait_for_event
from feed_render import FixtureHandler, OwnedCapture
from ram_delta import WindowsMetrics, runner
from smoke import SmokeFailure, loopback_fixture, win_error
from wheel_live import IsolatedWheel, WM_MOUSEWHEEL


TITLE = "Astra GPU scrolling fixture"
SAMPLE_SECONDS = 1.1
IDLE_SAMPLES = 2
ACTIVE_SAMPLES = 4
PACKETS_PER_SAMPLE = 14
PACKET_DELTA = -60

PAGE = b"""<!doctype html><meta charset="utf-8"><title>Astra GPU scrolling fixture</title>
<link rel="icon" href="data:,">
<style>
body { margin: 0; font: 20px system-ui; color: #fff; background: #122332 }
article { height: 184px; padding: 16px; margin: 12px;
  background: repeating-linear-gradient(130deg, #28637a 0 16px, #153e4f 16px 32px);
  border: 1px solid #6a96a6; border-radius: 16px }
article:nth-child(3n) { background: linear-gradient(42deg, #413170, #12555d, #193443) }
</style>
__ROWS__
<script>
const report = (event, values) => fetch('/progress', {
  method: 'POST', headers: {'Content-Type': 'application/json'},
  body: JSON.stringify({event, ...values}),
});
let start, lastFrame, firstMovement, lastMovement, previousY = 0;
let trusted = 0, hidden = false, finished = false;
const movingGaps = [];
function sample(stamp) {
  if (start === undefined) {
    // Keep the frame callback scheduled during the quiet GPU baseline too.
    lastFrame = stamp;
    requestAnimationFrame(sample);
    return;
  }
  hidden ||= document.visibilityState !== 'visible';
  const y = scrollY;
  if (y > previousY) {
    firstMovement ??= stamp;
    lastMovement = stamp;
    if (lastFrame !== undefined) movingGaps.push(stamp - lastFrame);
  }
  previousY = y;
  lastFrame = stamp;
  if (performance.now() - start < __DURATION__) {
    requestAnimationFrame(sample);
    return;
  }
  finished = true;
  movingGaps.sort((a, b) => a - b);
  report('done', {y, trusted, hidden, moving_frames: movingGaps.length,
    movement_span_ms: lastMovement - firstMovement,
    moving_p95_gap_ms: movingGaps[Math.ceil(movingGaps.length * 0.95) - 1] ?? null});
}
document.addEventListener('visibilitychange', () => {
  if (start !== undefined && !finished) hidden ||= document.visibilityState !== 'visible';
});
addEventListener('wheel', event => {
  if (!event.isTrusted || event.deltaY <= 0 || finished) return;
  ++trusted;
  start ??= performance.now();
}, {passive: true});
requestAnimationFrame(stamp => {
  report('ready', {y: scrollY, viewport: innerHeight,
    visible: document.visibilityState === 'visible'});
  sample(stamp);
});
</script>""".replace(
    b"__ROWS__", b"\n".join(f"<article>Loopback article {i}</article>".encode() for i in range(180)),
).replace(b"__DURATION__", str(int((SAMPLE_SECONDS * ACTIVE_SAMPLES + 0.5) * 1000)).encode())


def sleep_until(deadline):
    time.sleep(max(0, deadline - time.perf_counter()))


def exercise(job, server, wheel, report):
    def selected_frame():
        hwnd = job.main_window("Astra")
        return hwnd if hwnd and job.owned_title(hwnd) == f"{TITLE} — Astra" else None

    frame = runner.wait_for(selected_frame, 5)
    if not frame:
        raise SmokeFailure("The disposable Astra frame did not select the loopback page")
    ready = report["ready"] = wait_for_event(job, server, "ready", 3)
    if ready["y"] != 0 or ready["viewport"] <= 0 or not ready["visible"]:
        raise SmokeFailure("The scroll fixture did not start at the top of a visible page")
    browser = OwnedCapture(job)
    wheel.window_thread(browser, frame)
    found = runner.wait_for(lambda: wheel.target(browser, frame), 2)
    if not found:
        raise SmokeFailure("No visible WebView2 render widget covers the pane center")
    target, point = found
    if not all(-32768 <= value <= 32767 for value in (point.x, point.y)):
        raise SmokeFailure("The content point exceeds Win32 wheel-message coordinates")
    target_pid = job.api.pid(target)
    report["wheel_target_class"] = job.api.class_name(target)
    coordinates = ctypes.c_int32(((point.y & 0xFFFF) << 16) | (point.x & 0xFFFF)).value
    delta = (PACKET_DELTA & 0xFFFF) << 16

    time.sleep(0.35)
    pids = job.pids()
    images = {pid: job.api.image_names([pid]) for pid in pids}
    webview_pids = {pid for pid, image in images.items() if image == {"msedgewebview2.exe": 1}}
    if job.process.pid not in pids or target_pid not in pids or not webview_pids or not all(images.values()):
        raise SmokeFailure("The WebView2 window and process sample could not be verified inside the job")
    report["webview2_pids"] = sorted(webview_pids)

    def sample(metrics):
        if job.pids() != pids:
            raise SmokeFailure("The browser job changed before a counter sample")
        row = metrics.sample(pids, graphics_pids=webview_pids)
        if job.pids() != pids:
            raise SmokeFailure("The browser job changed during a counter sample")
        return {key: row[key] for key in (
            "gpu_3d_percent", "private_ws_bytes", "private_ws_processes_sampled",
            "private_commit_bytes", "private_commit_processes_sampled", "process_count",
        )}

    idle = report["idle"] = []
    active = report["scrolling"] = []
    with WindowsMetrics() as metrics:
        sample(metrics)  # Prime rate counters before the first quiet interval.
        for _ in range(IDLE_SAMPLES):
            time.sleep(SAMPLE_SECONDS)
            idle.append(sample(metrics))
        report["wheel_posts"] = 0
        for _ in range(ACTIVE_SAMPLES):
            start = time.perf_counter()
            for packet in range(PACKETS_PER_SAMPLE):
                sleep_until(start + packet * SAMPLE_SECONDS / PACKETS_PER_SAMPLE)
                if job.api.pid(target) != target_pid or not browser.native.visible(target):
                    raise SmokeFailure("The owned render widget changed or stopped being visible")
                if not job.post_owned(target, WM_MOUSEWHEEL, delta, coordinates):
                    raise win_error("PostMessageW(WM_MOUSEWHEEL) to the visible owned widget")
                report["wheel_posts"] += 1
            sleep_until(start + SAMPLE_SECONDS)
            active.append(sample(metrics))

    result = report["sample"] = wait_for_event(job, server, "done", 3)
    if (result["hidden"] or result["y"] < ready["viewport"]
            or result["trusted"] < report["wheel_posts"] // 2
            or not result["movement_span_ms"] or result["movement_span_ms"] < 2500
            or result["moving_frames"] < 12 or result["moving_p95_gap_ms"] is None):
        raise SmokeFailure("The posted fractional wheel stream did not sustain visible page movement")

    quiet_3d = [row["gpu_3d_percent"] for row in idle if row["gpu_3d_percent"] is not None]
    scrolling_3d = [row["gpu_3d_percent"] for row in active if row["gpu_3d_percent"] is not None]
    if not quiet_3d or len(scrolling_3d) < 3:
        raise runner.Unsupported("The driver did not expose enough scoped WebView2 3D engine readings")
    report["idle_median_3d_percent"] = median(quiet_3d)
    report["scrolling_median_3d_percent"] = median(scrolling_3d)
    if report["scrolling_median_3d_percent"] <= report["idle_median_3d_percent"] + 0.01:
        raise SmokeFailure("WebView2 3D engine activity did not rise during the verified wheel stream")


def run(exe, report):
    wheel = IsolatedWheel()
    with exe.open("rb") as stream:
        report["sha256"] = runner.hashlib_file(stream)
    app = runner.Browser("Astra", exe, report["sha256"])
    runner.verify_profile_policy(app)
    profile = runner.disposable_profile()
    try:
        with loopback_fixture() as server:
            origin = f"http://127.0.0.1:{server.server_port}"
            server.RequestHandlerClass = FixtureHandler
            server.events = []
            server.advance = {}
            server.resources = {"/": ("text/html; charset=utf-8", PAGE)}
            argv, env = runner.browser_command(app, profile, [origin + "/"], "fresh")
            env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
                f"--disable-background-networking --proxy-server={origin}"
            )
            with runner.Job(runner.Windows(), argv, env, desktop=wheel.desktop) as job:
                exercise(job, server, wheel, report)
                report["graceful_exit"] = job.graceful_exit("Astra", seconds=3)
                if not report["graceful_exit"]:
                    raise SmokeFailure("The disposable Astra job did not exit gracefully")
    finally:
        report["profile_removed"] = runner.remove_profile(profile, seconds=3)
        if not report["profile_removed"]:
            raise SmokeFailure("The disposable profile could not be removed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    exe = args.exe.resolve()
    if sys.platform != "win32" or not exe.is_file():
        parser.error("Use the isolated Windows desktop runner with an Astra executable")
    args.out.mkdir(parents=True, exist_ok=True)
    report = {
        "scope": "Posted fractional wheel input, visible scroll offsets and page frame callbacks",
        "graphics_scope": "Busiest WDDM 3D engine instance among job-owned WebView2 processes",
        "ram_scope": "Private resident and committed bytes for the disposable browser job",
        "interval_seconds": SAMPLE_SECONDS,
        "packet_delta": PACKET_DELTA,
    }
    try:
        run(exe, report)
        report["status"] = "passed"
    except runner.Unsupported as error:
        report.update(status="unsupported", reason=str(error))
    except (OSError, RuntimeError, KeyError, TypeError, ValueError) as error:
        report.update(status="failed", reason=str(error))
    (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(report["status"].upper(), report.get("reason", "WebView2 3D activity rose during scrolling"))
    return {"passed": 0, "failed": 1, "unsupported": 2}[report["status"]]


if __name__ == "__main__":
    sys.exit(main())
