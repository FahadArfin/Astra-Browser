"""Verify WebView2 viewport updates and sample Astra RAM during live sizing.

    python -B tests/composition_resize_live.py --exe target/release/astra.exe --out out/composition-resize

Use the same loopback workload on each build for a comparison. The sampled
RAM and GPU memory belong to the browser job. Page resize events do not
count native bounds submissions or compositor frames.
"""

import argparse
from concurrent.futures import ThreadPoolExecutor
import ctypes
from ctypes import wintypes
import json
from pathlib import Path
import re
import sys
import time

from isolated_desktop import run_on_desktop
from ram_delta import WindowsMetrics, measure, runner
from smoke import FixtureHandler, loopback_fixture


WM_ENTERSIZEMOVE = 0x0231
WM_EXITSIZEMOVE = 0x0232
TIMEOUT = 5
PAGE = b"""<!doctype html><title>Astra viewport fixture</title>
<link rel="icon" href="data:,">
<style>
body { margin: 0; background: linear-gradient(130deg,#064c4a,#55bdaa); }
main { margin: 10vw; height: 40vh; background: #e7fcf7; transform: translateZ(0); }
</style>
<main></main>
<script>
let sequence = 0;
function publish() {
    navigator.sendBeacon(`/viewport/${++sequence}/${innerWidth}/${innerHeight}/${devicePixelRatio}`);
}
addEventListener('load', publish);
addEventListener('resize', publish);
</script>"""


class ViewportFixture(FixtureHandler):
    def do_POST(self):
        match = re.fullmatch(
            r"/viewport/([0-9]{1,5})/([0-9]{1,5})/([0-9]{1,5})/([0-9]{1,2}(?:\.[0-9]{1,18})?)",
            self.path,
        )
        if match is None:
            self.send_error(404)
            return
        sequence, width, height, scale = match.groups()
        sample = (int(sequence), int(width), int(height), float(scale))
        if not 0.25 <= sample[3] <= 8:
            self.send_error(400)
            return
        with self.server.lock:
            if sample[0] > self.server.viewport[0]:
                self.server.viewport = sample
        self.send_response(204)
        self.end_headers()


def exercise(job, metrics, fixture, report):
    api = job.api
    user32 = ctypes.WinDLL("user32", use_last_error=True)
    client_rect = runner.define(
        user32, "GetClientRect", [wintypes.HWND, ctypes.POINTER(wintypes.RECT)],
    )
    frame = runner.wait_for(lambda: job.main_window("Astra"), TIMEOUT)
    if not frame:
        raise RuntimeError("The isolated Astra frame did not open")

    def viewport():
        with fixture.lock:
            return fixture.viewport

    def require_owner():
        if api.pid(frame) != job.process.pid:
            raise RuntimeError("The Astra frame no longer belongs to the disposable process")

    def size(dimensions):
        require_owner()
        if not api.resize(frame, None, 0, 0, *dimensions, 0x0016):
            raise ctypes.WinError(ctypes.get_last_error())

    def client_width():
        require_owner()
        rect = wintypes.RECT()
        if not client_rect(frame, ctypes.byref(rect)):
            raise ctypes.WinError(ctypes.get_last_error())
        return rect.right - rect.left

    def sizing_message(message):
        require_owner()
        result = ctypes.c_size_t()
        if not api.send(frame, message, 0, 0, 0x23, 750, ctypes.byref(result)):
            raise ctypes.WinError(ctypes.get_last_error())

    def await_view(sequence, label, expected=None, width_px=None):
        def current():
            event, width, height, scale = viewport()
            if event <= sequence or min(width, height) <= 0:
                return None
            if expected is not None and (width, height) != expected:
                return None
            if width_px is not None and abs(width * scale - width_px) > max(1, scale):
                return None
            return (event, width, height)

        sample = runner.wait_for(current, TIMEOUT)
        if sample is None:
            target = "a positive viewport"
            if expected is not None:
                target = f"viewport {expected}"
            if width_px is not None:
                target = f"client width {width_px} physical px"
            raise RuntimeError(f"{label} did not reach {target}; observed {viewport()}")
        return sample

    await_view(0, "Initial document")
    sizes = ((980, 670), (830, 580), (650, 520))
    expected = []
    for index, dimensions in enumerate(sizes):
        sequence = viewport()[0]
        size(dimensions)
        # The fresh profile's single horizontal pane fills the client width.
        # A delayed startup beacon can have a newer sequence but the old width.
        expected.append(await_view(sequence, f"Steady size {index}", width_px=client_width())[1:])
    if any(not (a[0] > b[0] and a[1] > b[1]) for a, b in zip(expected, expected[1:])):
        raise RuntimeError(f"The WebView2 viewport did not track window sizes: {expected}")
    report["steady_viewports_css_px"] = expected
    report["memory_before"] = measure(job, metrics, (0.0, 0.10, 0.20))

    sizing_message(WM_ENTERSIZEMOVE)
    try:
        sequence = viewport()[0]
        # Native window calls stay on the isolated desktop thread. Sample the
        # process job on a worker while this thread keeps changing the size.
        size(sizes[1])
        with ThreadPoolExecutor(max_workers=1) as executor:
            samples = executor.submit(measure, job, metrics, (0.0, 0.05, 0.10))
            for index in (2, 1) * 10:
                size(sizes[index])
                time.sleep(0.010)
            report["memory_sizing"] = samples.result()
        # Each endpoint appears only as the final request of its burst.
        size(sizes[0])
        preview = report["preview_viewport"] = await_view(sequence, "Live size burst", expected[0])
        report["preview_page_resize_events"] = preview[0] - sequence

        sequence = viewport()[0]
        for index in (2, 0, 2, 0, 2, 1):
            size(sizes[index])
    finally:
        sizing_message(WM_EXITSIZEMOVE)
    report["final_viewport"] = await_view(sequence, "Final size after drag", expected[1])
    report["memory_after"] = measure(job, metrics, (0.0, 0.10, 0.20))

    sequence = viewport()[0]
    size(sizes[2])
    report["next_resize_viewport"] = await_view(sequence, "Next normal size", expected[2])
    if not job.graceful_exit("Astra"):
        remaining = job.pids()
        report["shutdown"] = {
            "parent_running": job.process.pid in remaining,
            "process_count": len(remaining),
            "window_classes": [api.class_name(hwnd) for hwnd in api.windows(remaining)],
        }
        raise RuntimeError(f"The disposable Astra job did not close cleanly. {report['shutdown']}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    args.exe = args.exe.resolve(strict=True)
    if sys.platform != "win32" or args.exe.name.lower() != "astra.exe" or not args.exe.is_file():
        parser.error("Use an existing Windows Astra executable")
    args.out.mkdir(parents=True, exist_ok=True)
    with args.exe.open("rb") as stream:
        report = {"status": "failed", "exe": str(args.exe), "sha256": runner.hashlib_file(stream)}

    def run(desktop):
        browser = runner.Browser("Astra", args.exe, runner.browser_version(args.exe))
        runner.verify_profile_policy(browser)
        profile = runner.disposable_profile()
        try:
            with WindowsMetrics() as metrics, loopback_fixture() as fixture:
                fixture.html = PAGE
                fixture.RequestHandlerClass = ViewportFixture
                fixture.viewport = (0, 0, 0, 0.0)
                command, env = runner.browser_command(browser, profile, (fixture.url("one"),), "fresh")
                with runner.Job(runner.Windows(), command, env, desktop=desktop) as job:
                    exercise(job, metrics, fixture, report)
        finally:
            report["profile_removed"] = runner.remove_profile(profile)
        if not report["profile_removed"]:
            raise RuntimeError("The disposable profile could not be removed")

    try:
        run_on_desktop(run)
        report["status"] = "passed"
    except (OSError, RuntimeError) as error:
        report["error"] = str(error)
        print(f"FAIL  {error}", file=sys.stderr)
    finally:
        (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
