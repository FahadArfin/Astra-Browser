"""Check the native Settings tab across existing Windows display scales."""

import argparse
import ctypes
from ctypes import wintypes as w
import hashlib
import json
from pathlib import Path
import subprocess
import sys

from appearance_live import AppearanceBrowser
from frame_effects_live import physical_pixels
from isolated_checks import check_desktop
from monitor_dpi_live import PER_MONITOR_V2, reference_dpis
from performance_settings import START_FRESH
from settings_tab import (
    RESET_EDITS, SAVE_CHANGES, SETTINGS_CATEGORY_IDS, SETTINGS_SEARCH, discard_settings, get_settings_control,
)
from smoke import Smoke, SmokeFailure, WM_CLOSE, bind, loopback_fixture, win_error
from wheel_live import IsolatedWheel
from wizard import assert_equal, disposable_workspace


PLACEMENT_FLAGS = 0x0015  # SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE
FRAME_WIDTH_DIP, FRAME_HEIGHT_DIP = 980, 690
DEFAULT_ZOOM = 117
PAGE_ZOOM_JUMP = 810
CONTROLS = {
    "category": SETTINGS_CATEGORY_IDS["Appearance"],
    "search": SETTINGS_SEARCH,
    "zoom_jump": PAGE_ZOOM_JUMP,
    "save": SAVE_CHANGES,
    "reset": RESET_EDITS,
}


def monitor_bounds(user):
    bounds = {}
    callback_type = ctypes.WINFUNCTYPE(w.BOOL, w.HANDLE, w.HDC, ctypes.POINTER(w.RECT), w.LPARAM)
    enum = bind(user, "EnumDisplayMonitors", w.BOOL, w.HDC, ctypes.POINTER(w.RECT), callback_type, w.LPARAM)

    @callback_type
    def visit(monitor, _dc, rect, _data):
        area = rect.contents
        bounds[monitor] = (area.left, area.top, area.right, area.bottom)
        return True

    if not enum(None, None, visit, 0):
        raise win_error("EnumDisplayMonitors")
    return bounds


def dimensions(sample):
    yield from sample["client_size"]
    for name in CONTROLS:
        yield from sample["controls"][name]


def has_scaled(baseline, sample):
    scale = sample["dpi"] / baseline["dpi"]
    # Frame chrome and individual control rectangles round independently.
    comparable = zip(dimensions(baseline), dimensions(sample), strict=True)
    if any(abs(after - before * scale) > max(3, before * scale * 0.12) for before, after in comparable):
        return False
    # Ensure a stale frame or tab page fails even when the ratio tolerance
    # covers a small difference between monitor scales.
    for before, after in (
        (baseline["client_size"], sample["client_size"]),
        (baseline["controls"]["category"][2:], sample["controls"]["category"][2:]),
    ):
        changes = [(new - old) * (scale - 1) for old, new in zip(before, after, strict=True)]
        if max(changes) <= 0 or min(changes) < 0:
            return False
    return True


def has_returned(baseline, sample):
    return all(abs(after - before) <= 2
               for before, after in zip(dimensions(baseline), dimensions(sample), strict=True))


class SettingsProbe:
    def __init__(self, browser, isolated, frame, dialog):
        self.browser, self.isolated, self.frame, self.dialog = browser, isolated, frame, dialog
        self.controls = {name: browser.control(dialog, identifier) for name, identifier in CONTROLS.items()}
        user = isolated.user
        self.monitor = bind(user, "MonitorFromWindow", w.HANDLE, w.HWND, w.DWORD)
        self.dpi = bind(user, "GetDpiForWindow", w.UINT, w.HWND)
        self.context = bind(user, "GetWindowDpiAwarenessContext", w.HANDLE, w.HWND)
        self.contexts_equal = bind(user, "AreDpiAwarenessContextsEqual", w.BOOL, w.HANDLE, w.HANDLE)
        self.place = bind(user, "SetWindowPos", w.BOOL, w.HWND, w.HWND, ctypes.c_int, ctypes.c_int,
                          ctypes.c_int, ctypes.c_int, w.UINT)
        self.require_native_tab()

    def require_native_tab(self):
        self.browser.require_owned(self.dialog)
        self.browser.require_owned(self.frame)
        if self.browser.get_parent(self.dialog) != self.frame or not self.browser.is_enabled(self.frame):
            raise SmokeFailure("The Settings tab must be a child of an enabled Astra frame")
        if not self.contexts_equal(self.context(self.dialog), PER_MONITOR_V2):
            raise SmokeFailure("The Settings tab is not per-monitor V2 aware")

    def bounds(self, hwnd):
        self.browser.require_owned(hwnd)
        rect = w.RECT()
        if not self.browser.native.window_rect(hwnd, ctypes.byref(rect)):
            raise win_error("GetWindowRect")
        return rect.left, rect.top, rect.right, rect.bottom

    def move(self, x, y):
        self.require_native_tab()
        if not self.place(self.frame, None, x, y, 0, 0, PLACEMENT_FLAGS):
            raise win_error("SetWindowPos for the Astra frame containing Settings")

    def center_on(self, monitor):
        left, top, right, bottom = monitor
        x, y, end_x, end_y = self.bounds(self.frame)
        self.move((left + right - (end_x - x)) // 2, (top + bottom - (end_y - y)) // 2)

    def wait_for(self, monitor, dpi, row, accept):
        previous = None

        def sample():
            nonlocal previous
            self.require_native_tab()
            current = row["last_observed"] = {
                "on_monitor": self.monitor(self.dialog, 0) == monitor,
                "dpi": self.dpi(self.dialog),
                "window_rect": self.bounds(self.dialog),
                "frame_rect": self.bounds(self.frame),
            }
            if not current["on_monitor"] or current["dpi"] != dpi:
                previous = None
                return None
            self.measure_controls(current)
            complete = current == previous and current["controls_usable"] and accept(current)
            previous = current
            return current if complete else None

        settled = self.browser.wait(f"stable native Settings layout at {dpi} DPI", sample)
        row["settled"] = settled
        return settled

    def measure_controls(self, sample):
        area = w.RECT()
        origin = w.POINT()
        if not self.isolated.client_rect(self.dialog, ctypes.byref(area)):
            raise win_error("GetClientRect for the Settings tab")
        if not self.isolated.to_screen(self.dialog, ctypes.byref(origin)):
            raise win_error("ClientToScreen for the Settings tab")
        width, height = area.right, area.bottom
        sample["client_size"] = (width, height)
        sample["controls"] = controls = {}
        frame_left, frame_top, frame_right, frame_bottom = sample["frame_rect"]
        usable = (frame_left <= origin.x < origin.x + width <= frame_right
                  and frame_top <= origin.y < origin.y + height <= frame_bottom)
        for name, hwnd in self.controls.items():
            left, top, right, bottom = self.bounds(hwnd)
            controls[name] = (left - origin.x, top - origin.y, right - left, bottom - top)
            usable &= (
                self.browser.get_parent(hwnd) == self.dialog and bool(self.browser.native.visible(hwnd))
                and origin.x <= left < right <= origin.x + width
                and origin.y <= top < bottom <= origin.y + height
            )
            center = w.POINT((left + right) // 2, (top + bottom) // 2)
            usable &= self.isolated.child_at_screen_point(self.dialog, center) == hwnd
        sample["controls_usable"] = usable


def exercise(smoke, browser, isolated, report):
    setup = browser.dialog("Astra setup")
    isolated.window_thread(browser, setup)
    browser.click_task(setup, START_FRESH)
    (frame,) = smoke.wait("one owned Astra frame", lambda: smoke.window_count(1))
    isolated.window_thread(browser, frame)
    smoke.blank_tab(frame)
    dpi_for = bind(isolated.user, "GetDpiForWindow", w.UINT, w.HWND)
    place = bind(isolated.user, "SetWindowPos", w.BOOL, w.HWND, w.HWND, ctypes.c_int, ctypes.c_int,
                 ctypes.c_int, ctypes.c_int, w.UINT)
    frame_dpi = dpi_for(frame)
    if not frame_dpi or not place(frame, None, 0, 0, round(FRAME_WIDTH_DIP * frame_dpi / 96),
                                  round(FRAME_HEIGHT_DIP * frame_dpi / 96), 0x0016):
        raise win_error("SetWindowPos for the reference frame size")
    dialog = browser.settings(isolated)
    saved_zoom = browser.edit_text(browser.control(dialog, DEFAULT_ZOOM))
    browser.set_edit(dialog, DEFAULT_ZOOM, str(int(saved_zoom) + 10), "default zoom draft")
    probe = SettingsProbe(browser, isolated, frame, dialog)
    bounds = monitor_bounds(isolated.user)
    references = reference_dpis(isolated.user, bounds)
    origin = probe.monitor(dialog, 0)
    if origin not in references:
        raise SmokeFailure("The Settings tab monitor is missing from the independent Windows enumeration")
    report["monitors"] = [
        {"rect": rect, "effective_dpi": references[monitor], "origin": monitor == origin}
        for monitor, rect in bounds.items()
    ]
    origin_dpi = references[origin]
    report["initial"] = {}
    baseline = probe.wait_for(origin, origin_dpi, report["initial"], lambda _sample: True)
    origin_position = baseline["frame_rect"][:2]
    report["moves"] = moves = []
    for monitor, rect in bounds.items():
        dpi = references[monitor]
        if dpi == origin_dpi:
            continue
        move = {"monitor_rect": rect, "expected_dpi": dpi}
        moves.append(move)
        probe.center_on(rect)
        probe.wait_for(monitor, dpi, move, lambda sample: has_scaled(baseline, sample))
        returned = move["return_to_origin"] = {"monitor_rect": bounds[origin], "expected_dpi": origin_dpi}
        probe.move(*origin_position)
        probe.wait_for(origin, origin_dpi, returned, lambda sample: has_returned(baseline, sample))
    if monitor_bounds(isolated.user) != bounds or reference_dpis(isolated.user, bounds) != references:
        raise SmokeFailure("Windows display topology or effective DPI changed while measuring Settings")
    discard_settings(browser, browser.wait, dialog)
    assert_equal(browser.edit_text(browser.control(dialog, DEFAULT_ZOOM)), saved_zoom, "Default zoom after Reset edits")
    browser.wait("clean Settings to hide Save and Reset", lambda: all(
        not get_settings_control(browser, dialog, control) for control in (SAVE_CHANGES, RESET_EDITS)
    ))
    browser.close_settings(dialog)
    report["reset_and_closed"] = True
    browser.post(frame, WM_CLOSE)
    assert_equal(browser.process.wait(timeout=browser.timeout), 0, "Astra clean exit")
    if not moves:
        report["reason"] = "The isolated desktop has no second monitor at a different effective DPI"
    return "verified" if moves else "unverified"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or not args.exe.is_file() or args.exe.name.lower() != "astra.exe":
        parser.error("Provide an existing Windows Astra executable")
    args.timeout = 4
    check_desktop()
    isolated = IsolatedWheel()
    args.out.mkdir(parents=True, exist_ok=True)
    with args.exe.open("rb") as executable:
        checksum = hashlib.file_digest(executable, "sha256").hexdigest()
    report = {
        "executable": str(args.exe),
        "sha256": checksum,
        "status": "failed",
        "scope": "Native Settings tab and child HWNDs on a non-input desktop, moving the Astra frame between monitors.",
    }
    try:
        with physical_pixels(), disposable_workspace() as workspace, loopback_fixture() as server:
            profile = workspace / "data"
            smoke = Smoke(args, profile, server)
            browser = AppearanceBrowser(args.exe, profile, args.out, server.server_port, args.timeout)
            try:
                smoke.browser = browser
                smoke.native = browser.native = isolated.native()
                status = exercise(smoke, browser, isolated, report)
            finally:
                browser.cleanup()
        report["status"] = status
        print(f"modal_dpi {status}", flush=True)
    except (OSError, RuntimeError, subprocess.SubprocessError) as error:
        report["error"] = str(error)
        print(f"FAIL  {error}", file=sys.stderr)
    finally:
        (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return {"verified": 0, "failed": 1, "unverified": 2}[report["status"]]


if __name__ == "__main__":
    sys.exit(main())
