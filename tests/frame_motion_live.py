"""Verify timed native chrome paint on an isolated desktop or the hosted foreground."""

import argparse
from contextlib import contextmanager
import ctypes
from ctypes import wintypes as w
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time

from frame_effects_live import FrameBrowser, FrameProbe, physical_pixels
from frame_motion_samples import solid_color
from isolated_checks import check_desktop
from performance_settings import START_FRESH
from smoke import BitmapHeader, Smoke, SmokeFailure, WM_CLOSE, bind, loopback_fixture, win_error
from wheel_live import IsolatedWheel, WheelInput
from wizard import assert_equal, disposable_workspace


WORKFLOW = "FahadArfin/Astra-Browser/.github/workflows/windows-desktop.yml@refs/heads/main"


def hosted_candidate(exe):
    expected = {
        "ASTRA_DESKTOP_SCOPE": "foreground",
        "GITHUB_ACTIONS": "true",
        "GITHUB_EVENT_NAME": "workflow_dispatch",
        "GITHUB_REF": "refs/heads/main",
        "GITHUB_REPOSITORY": "FahadArfin/Astra-Browser",
        "GITHUB_WORKFLOW_REF": WORKFLOW,
        "RUNNER_ENVIRONMENT": "github-hosted",
        "RUNNER_OS": "Windows",
        "RUNNER_ARCH": "X64",
        "ImageOS": "win22",
    }
    workspace = os.environ.get("GITHUB_WORKSPACE")
    sha = os.environ.get("GITHUB_SHA", "")
    return (
        all(os.environ.get(key) == value for key, value in expected.items())
        and workspace and exe == Path(workspace).resolve() / "candidate" / "astra.exe"
        and re.fullmatch(r"[1-9][0-9]{0,17}", os.environ.get("GITHUB_RUN_ID", "")) is not None
        and re.fullmatch(r"[0-9a-f]{40}", sha) is not None
        and os.environ.get("GITHUB_WORKFLOW_SHA") == sha
        and not any(key in os.environ for key in (
            "ASTRA_DIAGNOSTIC_DESKTOP", "ASTRA_ADDRESS_TEST_STATION", "ASTRA_ADDRESS_TEST_PROFILE",
        ))
    )


@contextmanager
def enabled_hosted_animation(exe, observation):
    """Set the preference around the child lifetime in the disposable runner."""
    from hosted_display import Preferences, Unavailable, restore_if_changed

    if (sys.platform != "win32" or not hosted_candidate(exe)
            or os.environ.get("ASTRA_HOSTED_ENABLE_ANIMATION") != "true"):
        raise Unavailable("Enabling Animation effects requires the opt-in hosted foreground probe")
    version = sys.getwindowsversion()
    if version.platform_version[2] != 20348 or version.product_type != 3:
        raise Unavailable("Enabling Animation effects requires the Windows Server 2022 runner")
    with exe.open("rb") as executable:
        digest = hashlib.file_digest(executable, "sha256").hexdigest()
    if digest != os.environ.get("ASTRA_BUILD_SHA256"):
        raise Unavailable("The selected binary changed after download")
    settings = Preferences()

    def preference():
        return {"animation_effects": settings.animation(), "high_contrast": settings.contrast().enabled}

    previous = preference()
    observation["before"] = previous
    observation["restored"] = False
    if previous["high_contrast"]:
        # This probe changes only the animation setting. Contrast is an
        # independent opt-in case with its own verified restoration path.
        observation.update(after_restore=previous, restored=True)
        raise Unavailable("Animation verification requires high contrast off")

    expected = {"animation_effects": True, "high_contrast": False}
    try:
        if not previous["animation_effects"]:
            settings.set_animation(True)
        observation["active"] = preference()
        if observation["active"] != expected:
            raise Unavailable("Windows readback did not confirm Animation effects were enabled")
        yield
        observation["after_probe"] = preference()
        if observation["after_probe"] != expected:
            raise Unavailable("The Windows appearance preference changed during the foreground probe")
    finally:
        restore_if_changed(settings.animation, settings.set_animation, previous["animation_effects"])
        observation["after_restore"] = preference()
        observation["restored"] = observation["after_restore"] == previous
        if not observation["restored"]:
            raise RuntimeError("Windows did not restore the original appearance preferences")


class HostedMotionInput(WheelInput):
    def __init__(self):
        super().__init__()
        self.user = ctypes.WinDLL("user32", use_last_error=True)
        self.last_target = None
        gdi = ctypes.WinDLL("gdi32", use_last_error=True)
        self.get_dc = bind(self.user, "GetDC", w.HDC, w.HWND)
        self.release_dc = bind(self.user, "ReleaseDC", ctypes.c_int, w.HWND, w.HDC)
        self.get_pixel = bind(gdi, "GetPixel", w.DWORD, w.HDC, ctypes.c_int, ctypes.c_int)
        self.bitblt = bind(gdi, "BitBlt", w.BOOL, w.HDC, ctypes.c_int, ctypes.c_int,
                          ctypes.c_int, ctypes.c_int, w.HDC, ctypes.c_int, ctypes.c_int, w.DWORD)

    def window_thread(self, browser, window):
        browser.require_owned(window)
        thread = browser.native.window_pid(window, None)
        if not thread:
            raise win_error("GetWindowThreadProcessId")
        return thread

    def move_over(self, probe, point, target):
        probe.browser.require_owned(target)
        if self.foreground() != probe.frame or self.hit(w.POINT(*point)) != target:
            raise SmokeFailure("The owned Astra target is no longer exposed on the foreground desktop")
        if not self.move(*point):
            raise win_error("SetCursorPos for Astra chrome")
        self.last_target = point
        if self.target_point(probe) != point:
            raise SmokeFailure("Windows did not move the pointer to the owned Astra target")

    def target_point(self, probe):
        probe.browser.require_owned(probe.frame)
        point = self.cursor()
        if self.foreground() != probe.frame or self.hit(w.POINT(*point)) not in (probe.edit, probe.frame):
            raise SmokeFailure("Astra lost foreground pointer ownership")
        return point

    @contextmanager
    def color_sampler(self, probe, strips):
        # Capture only the small patch spanned by the selected strips. The
        # foreground check and hit tests keep samples inside owned chrome.
        frame_bounds = probe.title.bounds(probe.frame)
        origin_x, origin_y, _, _ = frame_bounds
        points = [point for strip in strips for point in strip]
        left, top = min(x for x, _ in points), min(y for _, y in points)
        right, bottom = max(x for x, _ in points), max(y for _, y in points)
        width, height = right - left + 1, bottom - top + 1
        corners = [w.POINT(origin_x + x, origin_y + y) for x in (left, right) for y in (top, bottom)]
        offsets = [[4 * ((y - top) * width + x - left) for x, y in strip] for strip in strips]
        byte_count = width * height * 4
        native = probe.browser.native
        screen = self.get_dc(None)
        if not screen:
            raise win_error("GetDC for hosted screen")
        dc = bitmap = previous = None
        try:
            dc = native.create_dc(screen)
            if not dc:
                raise win_error("CreateCompatibleDC for hosted screen sample")
            pixels = ctypes.c_void_p()
            header = BitmapHeader(ctypes.sizeof(BitmapHeader), width, -height, 1, 32)
            bitmap = native.create_dib(dc, ctypes.byref(header), 0, ctypes.byref(pixels), None, 0)
            if not bitmap or not pixels:
                raise win_error("CreateDIBSection for hosted screen sample")
            previous = native.select_object(dc, bitmap)
            if not previous or previous == ctypes.c_void_p(-1).value:
                previous = None
                raise win_error("SelectObject for hosted screen sample")

            def read_dib():
                srccopy = 0x00CC0020
                if not self.bitblt(dc, 0, 0, width, height, screen, origin_x + left, origin_y + top, srccopy):
                    raise win_error("BitBlt for hosted chrome patch")
                if not native.flush():
                    raise win_error("GdiFlush for hosted chrome patch")
                buffer = ctypes.string_at(pixels, byte_count)

                def rgb(offset):
                    blue, green, red = buffer[offset:offset + 3]
                    return red, green, blue

                return [solid_color([rgb(offset) for offset in strip]) for strip in offsets]

            screen_strips = [[(origin_x + x, origin_y + y) for x, y in strip] for strip in strips]

            def read_pixels():
                def rgb(x, y):
                    color = self.get_pixel(screen, x, y)
                    if color == 0xFFFFFFFF:
                        raise OSError("GetPixel could not read the hosted chrome patch")
                    return color & 255, color >> 8 & 255, color >> 16 & 255

                return [solid_color([rgb(x, y) for x, y in strip]) for strip in screen_strips]

            def sample(read):
                if (probe.title.bounds(probe.frame) != frame_bounds
                        or self.foreground() != probe.frame
                        or not all(self.hit(corner) == probe.frame for corner in corners)):
                    raise SmokeFailure("The chrome paint patch is no longer within the exposed owned frame")
                colors = read()
                if self.foreground() != probe.frame:
                    raise SmokeFailure("Astra lost foreground ownership during the screen capture")
                return colors

            def timed_sample(read):
                began = time.perf_counter()
                colors = sample(read)
                return colors, round((time.perf_counter() - began) * 1000, 2)

            capture = {"backend": "BitBlt", "comparison": []}
            read = read_dib
            # A tiny patch can be cheaper to sample directly on systems where
            # BitBlt waits for desktop readback. Keep the same strips and check
            # that direct reads agree with two independent screen snapshots.
            try:
                before, first_ms = timed_sample(read_dib)
                first, second_ms = timed_sample(read_pixels)
                second, third_ms = timed_sample(read_pixels)
                after, fourth_ms = timed_sample(read_dib)
                capture["comparison"] = [
                    {"backend": "BitBlt", "ms": first_ms},
                    {"backend": "GetPixel", "ms": second_ms},
                    {"backend": "GetPixel", "ms": third_ms},
                    {"backend": "BitBlt", "ms": fourth_ms},
                ]
                if (before == first == second == after and any(color is not None for color in before)
                        and max(second_ms, third_ms) < min(8, first_ms, fourth_ms)):
                    read = read_pixels
                    capture["backend"] = "GetPixel"
            except OSError as error:
                capture["comparison_error"] = str(error)

            yield (lambda: sample(read)), capture
        finally:
            if previous:
                native.select_object(dc, previous)
            if bitmap:
                native.delete_object(bitmap)
            if dc:
                native.delete_dc(dc)
            self.release_dc(None, screen)

    def measure(self, probe, report):
        if self.foreground() != probe.frame:
            probe.browser.require_owned(probe.frame)
            self.activate(probe.frame)
        probe.smoke.wait("the owned Astra foreground frame", lambda: self.foreground() == probe.frame)
        original = self.cursor()
        try:
            probe.motion(pointer=self)
        finally:
            if self.last_target is None:
                report["cursor_restored"] = self.cursor() == original
            else:
                report["cursor_restored"] = self.cursor() == self.last_target and bool(self.move(*original))
                report["cursor_restored"] &= self.cursor() == original


def exercise(smoke, input_target, report, *, hosted):
    browser = smoke.browser
    setup = browser.dialog("Astra setup")
    input_target.window_thread(browser, setup)
    browser.click_task(setup, START_FRESH)
    (frame,) = smoke.wait("one Astra frame", lambda: smoke.window_count(1))
    smoke.blank_tab(frame)
    probe = FrameProbe(smoke, input_target, frame, report)
    report["dpi"] = probe.title.dpi
    if hosted:
        input_target.measure(probe, report)
    else:
        probe.motion()
    browser.post(frame, WM_CLOSE)
    assert_equal(browser.process.wait(timeout=smoke.args.timeout), 0, "Astra clean exit")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--hosted-foreground", action="store_true")
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or not args.exe.is_file() or args.exe.name.lower() != "astra.exe":
        parser.error("Provide an existing Windows Astra executable")
    if args.hosted_foreground:
        if not hosted_candidate(args.exe):
            parser.error("Foreground pointer input requires the verified candidate on the disposable hosted runner")
    else:
        check_desktop()

    with args.exe.open("rb") as executable:
        digest = hashlib.file_digest(executable, "sha256").hexdigest()
    if args.hosted_foreground and digest != os.environ.get("ASTRA_BUILD_SHA256"):
        parser.error("The selected binary changed after download")
    args.out.mkdir(parents=True, exist_ok=False)
    args.timeout = 8 if args.hosted_foreground else 4
    report = {
        "status": "failed",
        "sha256": digest,
        "scope": "hosted-foreground" if args.hosted_foreground else "non-input-desktop",
    }
    try:
        session = HostedMotionInput() if args.hosted_foreground else IsolatedWheel()
        with physical_pixels(), disposable_workspace() as workspace, loopback_fixture() as server:
            profile = workspace / "data"
            smoke = Smoke(args, profile, server)
            browser = FrameBrowser(args.exe, profile, args.out, server.server_port, args.timeout)
            try:
                smoke.browser = browser
                if not args.hosted_foreground:
                    smoke.native = browser.native = session.native()
                else:
                    smoke.native = browser.native
                exercise(smoke, session, report, hosted=args.hosted_foreground)
            finally:
                browser.cleanup()
        motion = report["motion"]
        if args.hosted_foreground and not report.get("cursor_restored"):
            raise SmokeFailure("The hosted probe could not restore the initial cursor position")
        if motion.get("mode") != "animated":
            report.update(status="unverified", reason="Windows Animation effects must be active with high contrast off")
        elif motion["status"] != "verified":
            report.update(status="unverified", reason="Both native transitions must show repeatable intermediate paint")
        else:
            report["status"] = "passed"
    except (OSError, RuntimeError, subprocess.SubprocessError) as error:
        report["error"] = str(error)
    finally:
        (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print(f"Frame motion {report['status']}", flush=True)
    return {"passed": 0, "failed": 1, "unverified": 2}[report["status"]]


if __name__ == "__main__":
    sys.exit(main())
