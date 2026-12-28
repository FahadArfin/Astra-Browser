"""Observe Windows 11 Snap Layouts on an owned Astra frame.

Run only on a dedicated foreground Windows 11 test desktop with Snap windows
and maximize-hover layouts enabled. Use a fresh output directory.

    python -B tests/snap_layout_live.py --interactive --exe dist/astra.exe --out out/snap-layout

The operator opens the flyout and selects a zone. The probe correlates the
maximize hover with a Windows shell popup and checks Win32 arranged state.
"""

import argparse
import ctypes
from ctypes import wintypes as w
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
from types import SimpleNamespace

from smoke import Browser, Native, SmokeFailure, bind, win_error
from snap_flyout import FlyoutProbe
from titlebar import HTMAXBUTTON, TitleBar


class Unverified(RuntimeError):
    pass


class MonitorInfo(ctypes.Structure):
    _fields_ = [("size", w.DWORD), ("monitor", w.RECT), ("work", w.RECT), ("flags", w.DWORD)]


class SnapDesktop:
    def __init__(self):
        user = ctypes.WinDLL("user32", use_last_error=True)
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        dwm = ctypes.WinDLL("dwmapi", use_last_error=True)
        set_dpi = bind(user, "SetThreadDpiAwarenessContext", w.HANDLE, w.HANDLE)
        if not set_dpi(ctypes.c_void_p(-4)):  # Per-monitor aware v2, physical pixels.
            raise win_error("SetThreadDpiAwarenessContext")
        self.thread_id = bind(kernel, "GetCurrentThreadId", w.DWORD)
        self.thread_desktop = bind(user, "GetThreadDesktop", w.HANDLE, w.DWORD)
        self.desktop_info = bind(
            user, "GetUserObjectInformationW", w.BOOL, w.HANDLE, ctypes.c_int,
            w.LPVOID, w.DWORD, ctypes.POINTER(w.DWORD),
        )
        self.foreground = bind(user, "GetForegroundWindow", w.HWND)
        self.cursor = bind(user, "GetCursorPos", w.BOOL, ctypes.POINTER(w.POINT))
        self.window_at = bind(user, "WindowFromPoint", w.HWND, w.POINT)
        self.monitor = bind(user, "MonitorFromWindow", w.HANDLE, w.HWND, w.DWORD)
        self.monitor_info = bind(user, "GetMonitorInfoW", w.BOOL, w.HANDLE, ctypes.POINTER(MonitorInfo))
        self.dwm_attribute = bind(
            dwm, "DwmGetWindowAttribute", ctypes.c_long, w.HWND, w.DWORD, w.LPVOID, w.DWORD,
        )
        try:
            self.arranged = bind(user, "IsWindowArranged", w.BOOL, w.HWND)
        except AttributeError as error:
            raise Unverified("Windows did not expose IsWindowArranged") from error

    def require_input_desktop(self):
        desktop = self.thread_desktop(self.thread_id())
        active = w.BOOL()
        if not desktop or not self.desktop_info(
            desktop, 6, ctypes.byref(active), ctypes.sizeof(active), None,  # UOI_IO
        ):
            raise win_error("GetUserObjectInformationW(UOI_IO)")
        if not active.value:
            raise Unverified("The probe must run on the desktop currently receiving input")

    def monitor_work_area(self, title):
        title.browser.require_owned(title.frame)
        monitor = self.monitor(title.frame, 0)  # MONITOR_DEFAULTTONULL
        info = MonitorInfo(size=ctypes.sizeof(MonitorInfo))
        if not monitor or not self.monitor_info(monitor, ctypes.byref(info)):
            raise win_error("GetMonitorInfoW")
        work = info.work
        return monitor, (work.left, work.top, work.right, work.bottom)

    def visible_bounds(self, title):
        title.browser.require_owned(title.frame)
        rect = w.RECT()
        hr = self.dwm_attribute(
            title.frame, 9, ctypes.byref(rect), ctypes.sizeof(rect),  # DWMWA_EXTENDED_FRAME_BOUNDS
        )
        if hr != 0 or rect.right <= rect.left or rect.bottom <= rect.top:
            raise SmokeFailure(f"DWM did not return visible frame bounds (HRESULT 0x{hr & 0xFFFFFFFF:08x})")
        return rect.left, rect.top, rect.right, rect.bottom

    def pointer(self):
        point = w.POINT()
        if not self.cursor(ctypes.byref(point)):
            raise win_error("GetCursorPos")
        return point

    def pointer_over_maximize(self, title):
        if self.foreground() != title.frame:
            return False
        point = self.pointer()
        return self.window_at(point) == title.frame and title.hit((point.x, point.y)) == HTMAXBUTTON


def wait_for(browser, seconds, observe, failure):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        browser.ensure_running()
        if observation := observe():
            return observation
        time.sleep(0.05)
    raise Unverified(failure)


def owned_frame(browser):
    frames = browser.frames()
    if len(frames) > 1:
        raise SmokeFailure("The disposable Astra process opened more than one frame")
    if frames and browser.address(frames[0]):
        return frames[0]
    return None


def observe_snap(desktop, browser, title, report):
    frame = title.frame
    monitor, work = desktop.monitor_work_area(title)
    left, top, right, bottom = work
    if (
        right - left <= bottom - top
        or right - left < title.px(660)
        or bottom - top < title.px(240)
    ):
        raise Unverified("Use a landscape display with room for two side-by-side Astra windows")
    if title.is_zoomed(frame) or title.is_iconic(frame) or desktop.arranged(frame):
        raise Unverified("The owned Astra frame must begin restored and unsnapped")

    initial = desktop.visible_bounds(title)
    expected = left, top, (left + right) // 2, bottom
    tolerance = title.px(12)
    report.update(
        dpi=title.dpi, work_area=work, initial_bounds=initial, initial_arranged=False, native_arranged=False,
        expected_bounds=expected, tolerance_px=tolerance,
    )
    anchor = title.buttons()["maximize"]
    report["maximize_hit"] = title.expect_hit("owned maximize button", anchor, HTMAXBUTTON)
    flyout = FlyoutProbe(browser.native, desktop, title, anchor)
    report["flyout_candidates"] = []
    print(
        "Within 120 seconds, bring the new Astra window forward by clicking inside it. "
        "Hover over Maximize and keep the Snap Layouts open for a few seconds. "
        "Move into the left pane of the equal-width two-column layout, pause briefly, then click.",
        flush=True,
    )

    hover_started = None
    last_hover = None
    last_flyout_hit = None
    placement_started = None
    observed_bounds = None
    observed_since = None

    def placement():
        nonlocal hover_started, last_hover, last_flyout_hit, placement_started, observed_bounds, observed_since
        now = time.monotonic()
        browser.require_owned(frame)
        if desktop.arranged(frame):
            report["native_arranged"] = True
            bounds = desktop.visible_bounds(title)
            report["last_arranged_bounds"] = bounds
        else:
            placement_started = None
            observed_bounds = None
            if desktop.pointer_over_maximize(title):
                if hover_started is None:
                    hover_started = now
                if now - hover_started >= 0.2:
                    last_hover = now
                    if "foreground_maximize_hover" not in report:
                        if desktop.visible_bounds(title) != initial:
                            raise Unverified("The owned frame moved before its maximize hover")
                        report["foreground_maximize_hover"] = True
            else:
                hover_started = None

            if last_hover is not None:
                match = flyout.read(report["flyout_candidates"], allow_new=now - last_hover <= 1.0)
                if match:
                    last_flyout_hit = now
                    report["flyout"] = match
                    report["pointer_entered_flyout"] = True
            return None

        if placement_started is None:
            if last_flyout_hit is None or now - last_flyout_hit > 1.0:
                raise Unverified("Windows arranged Astra without a recent pointer hit on the Snap Layouts shell popup")
            placement_started = now
        if title.is_iconic(frame) or title.is_zoomed(frame):
            observed_bounds = None
            return None
        if desktop.monitor_work_area(title) != (monitor, work):
            raise Unverified("The monitor or its work area changed during Snap placement")
        if title.get_dpi(frame) != title.dpi:
            raise Unverified("The frame DPI changed during Snap placement")
        if bounds == initial or any(
            abs(actual - target) > tolerance for actual, target in zip(bounds, expected, strict=True)
        ):
            observed_bounds = None
            return None
        if bounds != observed_bounds:
            observed_bounds, observed_since = bounds, now
            return None
        return bounds if now - observed_since >= 0.3 else None

    try:
        report["arranged_bounds"] = wait_for(browser, 120, placement, "Snap Layouts check timed out")
    except Unverified as error:
        if str(error) != "Snap Layouts check timed out":
            raise
        if not report.get("foreground_maximize_hover"):
            raise Unverified("No sustained pointer hover was observed on Astra's maximize button") from None
        if not report["flyout_candidates"]:
            raise Unverified("No Windows shell popup appeared near Astra's maximize button after hover") from None
        if not report.get("pointer_entered_flyout"):
            raise Unverified("The pointer was not observed over a Windows shell popup after hover") from None
        raise Unverified("No stable Windows-arranged left-half placement followed the Snap Layouts flyout") from None
    desktop.require_input_desktop()


def run(args, report):
    version = sys.getwindowsversion()
    report["windows_build"] = version.platform_version[2]
    if version.product_type != 1 or report["windows_build"] < 22000:
        raise Unverified("A foreground Windows 11 client desktop is required")

    native = Native()
    desktop = SnapDesktop()
    desktop.require_input_desktop()
    if any(os.environ.get(key) for key in (
        "WEBVIEW2_USER_DATA_FOLDER", "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS",
    )):
        raise Unverified("WebView2 environment overrides prevent safe profile isolation")

    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "benchmarks"))
    from runner import Browser as BenchmarkBrowser, Unsupported, verify_profile_policy

    try:
        verify_profile_policy(BenchmarkBrowser("Astra", args.exe, ""))
    except Unsupported as error:
        raise Unverified(str(error)) from error

    with tempfile.TemporaryDirectory(prefix="astra-snap-", ignore_cleanup_errors=True) as profile:
        browser = Browser(native, args.exe, Path(profile), args.out, False,
                          launch_args=("--size", "900x620"))
        try:
            frame = wait_for(browser, 12, lambda: owned_frame(browser), "No owned Astra frame appeared")
            title = TitleBar(SimpleNamespace(browser=browser, native=native), frame)
            observe_snap(desktop, browser, title, report)
        finally:
            browser.cleanup()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--interactive", action="store_true",
                        help="Opt in to a foreground run on a dedicated Windows 11 test desktop")
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if not args.interactive:
        parser.error("Pass --interactive when ready to perform the physical hover and selection")
    if sys.platform != "win32" or not sys.stdin.isatty() or not sys.stdout.isatty():
        parser.error("Use an interactive Windows console")
    if not args.exe.is_file() or args.exe.name.casefold() != "astra.exe":
        parser.error("Provide the executable from an Astra distribution")
    args.out.mkdir(parents=True, exist_ok=False)
    with args.exe.open("rb") as binary:
        report = {"sha256": hashlib.file_digest(binary, "sha256").hexdigest()}
    try:
        run(args, report)
    except (Unverified, KeyboardInterrupt) as error:
        report.update(status="unverified", reason=str(error) or "Operator interrupted the probe")
    except (OSError, SmokeFailure, subprocess.SubprocessError) as error:
        report.update(status="failed", reason=str(error))
    else:
        report["status"] = "passed"
    (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(report, indent=2))
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
