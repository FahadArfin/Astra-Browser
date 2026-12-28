"""Measure Astra's live page zoom on a loopback page in a disposable Windows profile."""

import argparse
import ctypes
from ctypes import wintypes
import hashlib
import json
import math
from pathlib import Path
import subprocess
import sys
import tempfile

from features import FeatureRun, VK_ADD
from performance_settings import SETTINGS_TITLE, TAB_CONTROL, TCM_GETCURSEL, WM_COMMAND
from smoke import (
    FixtureHandler,
    SmokeFailure,
    VK_CONTROL,
    WM_GETTEXT,
    WM_SETTEXT,
    bind,
    loopback_fixture,
)
from wizard import IDOK, WM_CHAR, WM_CONTEXTMENU


DEFAULT_ZOOM_EDIT = 117
ZOOM_TOLERANCE = 0.005
DPR_PROBE = b"""
<script>
(() => {
  let previous;
  let revision = 0;
  function report() {
    const ratio = window.devicePixelRatio;
    if (ratio === previous) return;
    previous = ratio;
    fetch(`/zoom-probe/${++revision}/${ratio}`, { cache: "no-store" });
  }
  report();
  addEventListener("resize", report);
  setInterval(report, 100);
})();
</script>
"""


class ZoomFixtureHandler(FixtureHandler):
    def do_GET(self):
        if not self.path.startswith("/zoom-probe/"):
            return super().do_GET()
        try:
            sequence, ratio = self.path.removeprefix("/zoom-probe/").split("/")
            sequence, ratio = int(sequence), float(ratio)
        except ValueError:
            self.send_error(400)
            return
        if sequence <= 0 or not math.isfinite(ratio) or ratio <= 0:
            self.send_error(400)
            return
        with self.server.lock:
            self.server.zoom_samples[sequence] = ratio
        self.send_response(204)
        self.send_header("Cache-Control", "no-store")
        self.end_headers()


class ZoomRun(FeatureRun):
    def set_default_zoom(self):
        self.browser.post(self.frame, WM_CONTEXTMENU, self.frame, -1)
        menu = self.wait(
            "Astra's native menu",
            lambda: next(
                (hwnd for hwnd in self.windows() if self.class_name(hwnd) == "#32768"),
                None,
            ),
        )
        self.browser.post(menu, WM_CHAR, ord("s"), 1)
        dialog = self.dialog(SETTINGS_TITLE)
        self.browser.require_owned(dialog)
        get_control = bind(
            ctypes.WinDLL("user32.dll", use_last_error=True),
            "GetDlgItem",
            wintypes.HWND,
            wintypes.HWND,
            ctypes.c_int,
        )
        tabs = get_control(dialog, TAB_CONTROL)
        if self.scalar(tabs, TCM_GETCURSEL) != 0:
            raise SmokeFailure("Settings did not open on the Appearance tab")
        edit = get_control(dialog, DEFAULT_ZOOM_EDIT)
        if not self.browser.send(
            edit, WM_SETTEXT, 0, ctypes.create_unicode_buffer("125")
        ):
            raise SmokeFailure("Default page zoom rejected the 125 percent input")
        value = ctypes.create_unicode_buffer(32)
        self.browser.send(edit, WM_GETTEXT, len(value), value)
        if value.value != "125":
            raise SmokeFailure(
                f"Default page zoom field contained {value.value!r} instead of '125'"
            )
        self.browser.post(dialog, WM_COMMAND, IDOK)
        self.wait("Settings to close", lambda: dialog not in self.windows())

    def latest_sample(self):
        with self.fixture.lock:
            return max(self.fixture.zoom_samples.items(), default=None)

    def measure(self, name, expected, baseline=None, previous=0):
        def matching_sample():
            sample = self.latest_sample()
            if sample is None or sample[0] <= previous:
                return None
            if (
                baseline is None
                or abs(sample[1] / baseline - expected) <= ZOOM_TOLERANCE
            ):
                return sample
            return None

        sequence, ratio = self.wait(
            f"{name} at {expected:.1%} rendered zoom", matching_sample
        )
        effective = ratio / (baseline if baseline is not None else ratio)
        self.report[name] = {
            "device_pixel_ratio": ratio,
            "effective_zoom_percent": effective * 100,
            "expected_zoom_percent": expected * 100,
        }
        print(f"PASS  {name} at {effective:.1%} rendered zoom", flush=True)
        return sequence, ratio

    def run(self):
        with self.session("live"):
            revision, baseline = self.measure("Initial page", 1)
            self.set_default_zoom()
            revision, _ = self.measure(
                "Settings default zoom", 1.25, baseline, revision
            )
            self.press(VK_ADD, VK_CONTROL)
            revision, _ = self.measure("Ctrl+Plus", 1.375, baseline, revision)
            self.press(ord("0"), VK_CONTROL)
            revision, _ = self.measure("Ctrl+0", 1.25, baseline, revision)
            self.press(0x6D, VK_CONTROL)  # VK_SUBTRACT
            self.measure("Ctrl+Minus", 1.25 / 1.1, baseline, revision)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=Path("out/zoom-live"))
    parser.add_argument("--timeout", type=float, default=5)
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or not args.exe.is_file():
        parser.error("Provide an existing Windows Astra executable")
    if not 0 < args.timeout < float("inf"):
        parser.error("--timeout must be finite and positive")
    args.out.mkdir(parents=True, exist_ok=True)

    with args.exe.open("rb") as executable:
        checksum = hashlib.file_digest(executable, "sha256").hexdigest()
    checks = {}
    failure = None
    with (
        tempfile.TemporaryDirectory(
            prefix="astra-zoom-", ignore_cleanup_errors=True
        ) as profile,
        loopback_fixture() as fixture,
    ):
        fixture.zoom_samples = {}
        fixture.html = fixture.html.replace(b"</body>", DPR_PROBE + b"</body>")
        fixture.RequestHandlerClass = ZoomFixtureHandler
        try:
            test = ZoomRun(args, fixture, Path(profile).resolve())
            checks = test.report
            test.run()
        except (OSError, SmokeFailure, subprocess.SubprocessError) as error:
            failure = str(error)
            print(f"FAIL  {failure}", file=sys.stderr)
        with fixture.lock:
            samples = [value for _, value in sorted(fixture.zoom_samples.items())]

    report = {
        "executable": str(args.exe),
        "sha256": checksum,
        "status": "failed" if failure is not None else "passed",
        "checks": checks,
        "device_pixel_ratio_samples": samples,
        "failure": failure,
    }
    (args.out / "results.json").write_text(
        json.dumps(report, indent=2) + "\n", encoding="utf-8"
    )
    return int(failure is not None)


if __name__ == "__main__":
    sys.exit(main())
