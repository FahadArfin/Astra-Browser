"""Check native address focus with Windows Animation effects already disabled."""

import argparse
from contextlib import contextmanager, nullcontext
import ctypes
from ctypes import wintypes as w
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import time


FIRST_PAINT_MS = 35
OBSERVATION_MS = 110
MAX_SAMPLE_GAP_MS = 40
LIVE_PAINT_WAIT_MS = 17
SRCCOPY = 0x00CC0020


def immediate_change(before, endpoint, samples):
    """Assess an observed border change against independently settled paint."""
    if not before or len(before) != len(endpoint):
        return "Baseline and settled captures did not cover the same border points"
    changed_pixels = sum(
        any(abs(a - b) >= 4 for a, b in zip(left, right))
        for left, right in zip(before, endpoint)
    )
    if changed_pixels < 2:
        return "The border did not show a distinct endpoint at two or more pixels"
    if len(samples) < 4 or samples[-1][0] < OBSERVATION_MS:
        return "The capture did not span the animation interval with at least four samples"
    if samples[0][0] > FIRST_PAINT_MS:
        return "The first capture missed the 35 ms deadline"
    if any(not 0 < following[0] - previous[0] <= MAX_SAMPLE_GAP_MS
           for previous, following in zip(samples, samples[1:])):
        return "Consecutive captures did not resolve the animation interval"
    if any(rgb != endpoint for _, rgb in samples):
        return "A sampled border differed from the settled endpoint"
    return None


def preference(user):
    from appearance_live import HCF_HIGHCONTRASTON, SPI_GETHIGHCONTRAST, HighContrast
    from frame_effects_live import SPI_GETCLIENTAREAANIMATION
    from smoke import bind, win_error

    query = bind(user, "SystemParametersInfoW", w.BOOL, w.UINT, w.UINT, w.LPVOID, w.UINT)
    animation = w.BOOL()
    contrast = HighContrast(size=ctypes.sizeof(HighContrast))
    if not query(SPI_GETCLIENTAREAANIMATION, 0, ctypes.byref(animation), 0):
        raise win_error("SPI_GETCLIENTAREAANIMATION")
    if not query(SPI_GETHIGHCONTRAST, contrast.size, ctypes.byref(contrast), 0):
        raise win_error("SPI_GETHIGHCONTRAST")
    return {"animation_effects": bool(animation.value),
            "high_contrast": bool(contrast.flags & HCF_HIGHCONTRASTON)}


@contextmanager
def client_border_sampler(browser, frame, title, user, points):
    from smoke import BitmapHeader, SmokeFailure, bind, win_error

    left, top = min(x for x, _ in points), min(y for _, y in points)
    right, bottom = max(x for x, _ in points) + 1, max(y for _, y in points) + 1
    client = title.read_client_rect()
    if not (0 <= left < right <= client.right and 0 <= top < bottom <= client.bottom):
        raise SmokeFailure("Address border sample lies outside the owned frame client")
    width, height = right - left, bottom - top
    offsets = [4 * ((y - top) * width + x - left) for x, y in points]
    get_dc = bind(user, "GetDC", w.HDC, w.HWND)
    release_dc = bind(user, "ReleaseDC", ctypes.c_int, w.HWND, w.HDC)
    gdi = ctypes.WinDLL("gdi32", use_last_error=True)
    bitblt = bind(gdi, "BitBlt", w.BOOL, w.HDC, ctypes.c_int, ctypes.c_int,
                  ctypes.c_int, ctypes.c_int, w.HDC, ctypes.c_int, ctypes.c_int, w.DWORD)
    native = browser.native
    browser.require_owned(frame)
    source = get_dc(frame)
    if not source:
        raise win_error("GetDC for Astra's address border")
    dc = bitmap = previous = None
    try:
        dc = native.create_dc(source)
        if not dc:
            raise win_error("CreateCompatibleDC for Astra's address border")
        pixels = ctypes.c_void_p()
        header = BitmapHeader(ctypes.sizeof(BitmapHeader), width, -height, 1, 32)
        bitmap = native.create_dib(dc, ctypes.byref(header), 0, ctypes.byref(pixels), None, 0)
        if not bitmap or not pixels.value:
            raise win_error("CreateDIBSection for Astra's address border")
        previous = native.select_object(dc, bitmap)
        if not previous or previous == ctypes.c_void_p(-1).value:
            previous = None
            raise win_error("SelectObject for Astra's address border")

        def sample():
            browser.require_owned(frame)
            if not bitblt(dc, 0, 0, width, height, source, left, top, SRCCOPY) or not native.flush():
                raise win_error("Read Astra's live address border pixels")
            buffer = ctypes.string_at(pixels, width * height * 4)
            return tuple((buffer[i + 2], buffer[i + 1], buffer[i]) for i in offsets)

        yield sample
    finally:
        if previous:
            native.select_object(dc, previous)
        if bitmap:
            native.delete_object(bitmap)
        if dc:
            native.delete_dc(dc)
        release_dc(frame, source)


def exercise(smoke, isolated, report):
    from frame_effects_live import FrameProbe, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSELEAVE
    from keyboard_nav import GuiThreadInfo
    from performance_settings import START_FRESH
    from smoke import PW_RENDERFULLCONTENT, SmokeFailure, WM_CLOSE, win_error
    from titlebar import packed_point
    from visual import pixel
    from wizard import assert_equal

    browser = smoke.browser
    setup = browser.dialog("Astra setup")
    isolated.window_thread(browser, setup)
    browser.click_task(setup, START_FRESH)
    (frame,) = smoke.wait("one Astra frame", lambda: smoke.window_count(1))
    smoke.blank_tab(frame)
    probe = FrameProbe(smoke, isolated, frame, report)
    layout = smoke.wait("settled native address geometry", probe.state)
    edit = layout["address_edit_in_client"]
    px = probe.title.px
    center_x = edit["left"] + edit["width"] // 2
    center_y = edit["top"] + edit["height"] // 2
    origin_x, origin_y = layout["client_origin_in_capture"]
    gap_x, gap_y = layout["caption_gap_in_capture"]
    address_point = packed_point(center_x, center_y)
    gap_point = packed_point(gap_x - origin_x, gap_y - origin_y)
    # Sample the top border outside the native EDIT. Use a small band around
    # the expected edge for rounding at fractional Windows display scales.
    border_y = center_y - px(34) // 2 - px(1)
    points = [(origin_x + center_x + px(dx), origin_y + border_y + dy)
              for dx in (-8, 0, 8) for dy in range(-2, 3)]
    report["capture_points"] = points
    report["dpi"] = probe.title.dpi

    def click(point):
        probe.command(WM_LBUTTONDOWN, 1, point)
        probe.command(WM_LBUTTONUP, 0, point)

    def focus_is(hwnd):
        info = GuiThreadInfo(size=ctypes.sizeof(GuiThreadInfo))
        if not isolated.gui(probe.thread, ctypes.byref(info)):
            raise win_error("GetGUIThreadInfo for owned Astra frame")
        return info.focus == hwnd and not (info.capture or info.menu_owner or info.move_size)

    def print_sample(flags):
        image = browser.capture(frame, flags, top_height=px(95))
        if not all(0 <= x < image.width and 0 <= y < image.height for x, y in points):
            raise SmokeFailure("Address border sample lies outside the owned frame capture")
        return tuple(pixel(image, x, y) for x, y in points)

    def settled(sample):
        time.sleep(0.15)
        first = sample()
        time.sleep(0.015)
        second = sample()
        if first != second:
            raise SmokeFailure("Two settled address border captures differed")
        return second

    def observe(sample, transitions, live):
        click(address_point)
        smoke.wait("address edit to establish initial focus", lambda: focus_is(probe.edit))
        click(gap_point)
        smoke.wait("keyboard focus on Astra frame", lambda: focus_is(frame))
        unfocused = settled(sample)
        endpoint = unfocused
        focused = None
        for _ in range(2):
            for mode, target, point in (("focus", probe.edit, address_point), ("blur", frame, gap_point)):
                row = {"direction": mode, "baseline": endpoint, "samples": []}
                transitions.append(row)
                began = time.perf_counter()
                click(point)
                if live:
                    # A client DC reads already-painted pixels. Allow about one
                    # frame for WM_PAINT, within the same 35 ms deadline.
                    remaining = began + LIVE_PAINT_WAIT_MS / 1000 - time.perf_counter()
                    if remaining > 0:
                        time.sleep(remaining)
                for _ in range(16):
                    colors = sample()
                    elapsed_ms = (time.perf_counter() - began) * 1000
                    row["samples"].append((elapsed_ms, colors))
                    if elapsed_ms >= OBSERVATION_MS:
                        break
                    time.sleep(0.008)
                assert_equal(focus_is(target), True, f"Native HWND after address {mode}")
                endpoint = settled(sample)
                row["settled"] = endpoint
                reason = immediate_change(row["baseline"], endpoint, row["samples"])
                if reason:
                    raise SmokeFailure(f"Address {mode}: {reason}")
                if mode == "focus" and focused is None:
                    focused = endpoint
                assert_equal(endpoint, focused if mode == "focus" else unfocused,
                             f"Repeated address {mode} endpoint")

    probe.command(WM_MOUSELEAVE)
    report["preference_after_startup"] = preference(isolated.user)
    assert_equal(report["preference_after_startup"], report["preference_before"],
                 "Windows motion preference after startup")
    client_points = [(x - origin_x, y - origin_y) for x, y in points]
    report["attempts"] = []
    verified = False
    for flags in (None, 0, PW_RENDERFULLCONTENT):
        live = flags is None
        attempt = {"capture_source": "owned frame GetDC/BitBlt" if live else "owned PrintWindow", "transitions": []}
        report["attempts"].append(attempt)
        if live:
            sampler = client_border_sampler(browser, frame, probe.title, isolated.user, client_points)
        else:
            attempt["print_window_flags"] = flags
            sampler = nullcontext(lambda: print_sample(flags))
        try:
            with sampler as sample:
                observe(sample, attempt["transitions"], live)
        except (OSError, SmokeFailure) as error:
            attempt["error"] = str(error)
            continue
        attempt["status"] = "verified"
        verified = True
        break

    browser.post(frame, WM_CLOSE)
    assert_equal(browser.process.wait(timeout=smoke.args.timeout), 0, "Astra clean exit")
    report["preference_after"] = preference(isolated.user)
    assert_equal(report["preference_after"], report["preference_before"], "Windows motion preference")
    if not verified:
        raise SmokeFailure("No capture method verified both repeated focus and blur within the timing limits")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    args.exe, args.out = args.exe.resolve(), args.out.resolve()
    if sys.platform != "win32" or not args.exe.is_file() or args.exe.name.lower() != "astra.exe":
        parser.error("Provide an existing Windows Astra executable")

    from frame_effects_live import FrameBrowser, physical_pixels
    from isolated_checks import check_desktop
    from smoke import Smoke, loopback_fixture
    from wheel_live import IsolatedWheel
    from wizard import disposable_workspace

    check_desktop()
    isolated = IsolatedWheel()
    args.out.mkdir(parents=True, exist_ok=False)
    args.timeout = 4
    with args.exe.open("rb") as binary:
        digest = hashlib.file_digest(binary, "sha256").hexdigest()
    report = {"status": "failed", "sha256": digest, "scope": "Owned address border focus and blur"}
    try:
        report["preference_before"] = before = preference(isolated.user)
        if before["animation_effects"] or before["high_contrast"]:
            report.update(status="unverified", reason="Windows Animation effects must already be off "
                          "with high contrast off to isolate the client-area animation preference")
            return 2
        with physical_pixels(), disposable_workspace() as workspace, loopback_fixture() as server:
            profile = workspace / "data"
            smoke = Smoke(args, profile, server)
            browser = FrameBrowser(args.exe, profile, args.out, server.server_port, args.timeout)
            try:
                smoke.browser = browser
                smoke.native = browser.native = isolated.native()
                exercise(smoke, isolated, report)
            finally:
                browser.cleanup()
        report["status"] = "passed"
        return 0
    except (OSError, RuntimeError, subprocess.SubprocessError) as error:
        report["error"] = str(error)
        return 1
    finally:
        (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print(f"Reduced motion {report['status']}", flush=True)


if __name__ == "__main__":
    sys.exit(main())
